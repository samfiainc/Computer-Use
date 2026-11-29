// A cu-daemon client for Go in one file, using only the standard library.
//
//	go run client.go [socket-path]              # a short tour of the daemon
//	go run client.go --selftest socket-path     # exercises the protocol (used by the tests)
//
// It speaks the JSON encoding of the protocol (../PROTOCOL.md): every method, pipelining,
// cancellation, subscriptions and events, inline frames and uploads, and TCP with a token.
// Copy the Daemon type into your program; main() below is only the demo and self-test.
//
// Limits compared with the Rust and Python clients, because the standard library lacks the
// system calls: frames travel inline (no shm_open), and the daemon's identity is checked from
// the socket file's owner and directory permissions rather than from peer credentials.
package main

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"sort"
	"sync"
	"syscall"
	"time"
)

const (
	magic        = 0xC5
	jsonEncoding = 1
	headerLen    = 12
)

var capabilities = []string{"events", "batch", "cancel", "ocr", "kill_switch",
	"release_all", "element_pid", "app_visibility", "act_and_observe"}

var gated = map[string]string{
	"release_all": "release_all", "element_pid": "element_pid",
	"hide": "app_visibility", "unhide": "app_visibility", "act_and_observe": "act_and_observe",
}

// DaemonError is an `error` reply or a `fatal`; Code is the stable part.
type DaemonError struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

func (e *DaemonError) Error() string { return e.Code + ": " + e.Message }

// Message is one frame from the daemon: the decoded JSON and the blob, if any.
type Message struct {
	Fields map[string]json.RawMessage
	Blob   []byte
}

func (m Message) str(key string) string {
	var s string
	_ = json.Unmarshal(m.Fields[key], &s)
	return s
}

// Result decodes the reply's `result` into v.
func (m Message) Result(v any) error { return json.Unmarshal(m.Fields["result"], v) }

// Daemon is one connection. Safe for concurrent use: a reader goroutine routes replies to
// their callers and events to the Events channel.
type Daemon struct {
	conn         net.Conn
	writeMu      sync.Mutex
	mu           sync.Mutex
	nextID       uint64
	waiters      map[uint64]chan Message
	closed       error
	Hello        map[string]json.RawMessage
	Capabilities map[string]bool
	// Events receives event messages (frames, focus, kill switch, shutdown). Buffered;
	// events are dropped if nobody reads and the buffer is full.
	Events chan Message
}

// DefaultSocketPath mirrors the daemon's own choice.
func DefaultSocketPath() string {
	if p := os.Getenv("CU_DAEMON_SOCKET"); p != "" {
		return p
	}
	var candidates []string
	if d := os.Getenv("XDG_RUNTIME_DIR"); d != "" {
		candidates = append(candidates, filepath.Join(d, "cu", "daemon.sock"))
	}
	if h := os.Getenv("HOME"); h != "" {
		candidates = append(candidates, filepath.Join(h, ".cu", "run", "daemon.sock"))
	}
	for _, p := range candidates {
		if len(p) <= 103 {
			return p
		}
	}
	return fmt.Sprintf("/tmp/cu-%d/daemon.sock", os.Geteuid())
}

// checkSocketOwner refuses a socket another user could have planted.
func checkSocketOwner(path string) error {
	uid := uint32(os.Geteuid())
	sock, err := os.Lstat(path)
	if err != nil {
		return err
	}
	dir, err := os.Lstat(filepath.Dir(path))
	if err != nil {
		return err
	}
	ss, ok1 := sock.Sys().(*syscall.Stat_t)
	ds, ok2 := dir.Sys().(*syscall.Stat_t)
	if !ok1 || !ok2 {
		return nil
	}
	sticky := dir.Mode()&os.ModeSticky != 0
	dirOK := dir.IsDir() && (ds.Uid == uid || (ds.Uid == 0 && sticky))
	if ss.Uid != uid || !dirOK || (ds.Uid == uid && dir.Mode().Perm()&0o022 != 0) {
		return fmt.Errorf("%s is not a private socket of this user", path)
	}
	return nil
}

// Dial connects to the Unix socket at path ("" for the default), or to a TCP address when
// tcp is non-empty (then token is required), and completes the handshake.
func Dial(path, tcp, token string) (*Daemon, error) {
	var conn net.Conn
	var err error
	if tcp != "" {
		conn, err = net.DialTimeout("tcp", tcp, 5*time.Second)
	} else {
		if path == "" {
			path = DefaultSocketPath()
		}
		if err = checkSocketOwner(path); err != nil {
			return nil, err
		}
		conn, err = net.DialTimeout("unix", path, 5*time.Second)
	}
	if err != nil {
		return nil, err
	}
	d := &Daemon{conn: conn, waiters: map[uint64]chan Message{}, Events: make(chan Message, 256)}
	hello := map[string]any{"type": "hello", "protocol_min": 1, "protocol_max": 1,
		"client": "go-example", "capabilities": capabilities}
	if token != "" {
		hello["token"] = token
	}
	first := make(chan Message, 1)
	d.waiters[0] = first
	go d.readLoop()
	if err := d.send(hello, nil); err != nil {
		conn.Close()
		return nil, err
	}
	m := <-first
	if m.str("type") != "hello_ok" {
		conn.Close()
		return nil, decodeError(m)
	}
	d.Hello = m.Fields
	var caps []string
	_ = json.Unmarshal(m.Fields["capabilities"], &caps)
	d.Capabilities = map[string]bool{}
	for _, c := range caps {
		d.Capabilities[c] = true
	}
	return d, nil
}

func decodeError(m Message) error {
	e := &DaemonError{Code: "io", Message: "connection closed"}
	if raw, ok := m.Fields["error"]; ok {
		_ = json.Unmarshal(raw, e)
	}
	return e
}

// Close ends the connection.
func (d *Daemon) Close() error { return d.conn.Close() }

func (d *Daemon) send(message any, blob []byte) error {
	payload, err := json.Marshal(message)
	if err != nil {
		return err
	}
	frame := make([]byte, headerLen, headerLen+len(payload)+len(blob))
	frame[0], frame[1] = magic, jsonEncoding
	binary.LittleEndian.PutUint32(frame[4:], uint32(len(payload)))
	binary.LittleEndian.PutUint32(frame[8:], uint32(len(blob)))
	frame = append(append(frame, payload...), blob...)
	d.writeMu.Lock()
	defer d.writeMu.Unlock()
	_, err = d.conn.Write(frame)
	return err
}

func (d *Daemon) readLoop() {
	header := make([]byte, headerLen)
	fail := func(err error) {
		d.mu.Lock()
		d.closed = err
		for id, w := range d.waiters {
			w <- Message{Fields: map[string]json.RawMessage{}}
			delete(d.waiters, id)
		}
		d.mu.Unlock()
		close(d.Events)
	}
	for {
		if _, err := io.ReadFull(d.conn, header); err != nil {
			fail(err)
			return
		}
		if header[0] != magic || header[1] != jsonEncoding {
			fail(errors.New("unexpected frame header"))
			return
		}
		body := make([]byte, binary.LittleEndian.Uint32(header[4:])+binary.LittleEndian.Uint32(header[8:]))
		if _, err := io.ReadFull(d.conn, body); err != nil {
			fail(err)
			return
		}
		payloadLen := binary.LittleEndian.Uint32(header[4:])
		m := Message{Fields: map[string]json.RawMessage{}}
		if err := json.Unmarshal(body[:payloadLen], &m.Fields); err != nil {
			fail(err)
			return
		}
		if len(body) > int(payloadLen) {
			m.Blob = body[payloadLen:]
		}
		switch m.str("type") {
		case "event":
			select {
			case d.Events <- m:
			default:
			}
		case "hello_ok", "fatal":
			d.mu.Lock()
			if w, ok := d.waiters[0]; ok {
				delete(d.waiters, 0)
				w <- m
			}
			d.mu.Unlock()
		default:
			var id uint64
			_ = json.Unmarshal(m.Fields["id"], &id)
			d.mu.Lock()
			if w, ok := d.waiters[id]; ok {
				delete(d.waiters, id)
				w <- m
			}
			d.mu.Unlock()
		}
	}
}

// Submit sends a request without waiting; returns its id and a channel for the reply.
func (d *Daemon) Submit(method string, params any, blob []byte) (uint64, <-chan Message, error) {
	if cap, ok := gated[method]; ok && !d.Capabilities[cap] {
		return 0, nil, &DaemonError{Code: "unsupported", Message: method + " needs the capability " + cap}
	}
	d.mu.Lock()
	if d.closed != nil {
		d.mu.Unlock()
		return 0, nil, d.closed
	}
	d.nextID++
	id := d.nextID
	ch := make(chan Message, 1)
	d.waiters[id] = ch
	d.mu.Unlock()
	msg := map[string]any{"type": "request", "id": id, "method": method}
	if params != nil {
		msg["params"] = params
	}
	return id, ch, d.send(msg, blob)
}

// Wait turns a reply into its message or a DaemonError.
func Wait(ch <-chan Message) (Message, error) {
	m := <-ch
	switch m.str("type") {
	case "response":
		return m, nil
	default:
		return m, decodeError(m)
	}
}

// Call performs one request and decodes its result into out (which may be nil).
func (d *Daemon) Call(method string, params any, out any) error {
	_, ch, err := d.Submit(method, params, nil)
	if err != nil {
		return err
	}
	m, err := Wait(ch)
	if err != nil || out == nil {
		return err
	}
	return m.Result(out)
}

// Cancel asks the daemon to abandon request id.
func (d *Daemon) Cancel(id uint64) error {
	return d.send(map[string]any{"type": "cancel", "id": id}, nil)
}

// Screenshot captures with inline pixels (BGRA, info["stride"] bytes per row).
func (d *Daemon) Screenshot() (map[string]any, []byte, error) {
	_, ch, err := d.Submit("capture", map[string]any{"transport": "inline"}, nil)
	if err != nil {
		return nil, nil, err
	}
	m, err := Wait(ch)
	if err != nil {
		return nil, nil, err
	}
	var info map[string]any
	err = m.Result(&info)
	return info, m.Blob, err
}

// NextEvent returns the next event, or false after the timeout.
func (d *Daemon) NextEvent(timeout time.Duration) (Message, bool) {
	select {
	case m, ok := <-d.Events:
		return m, ok
	case <-time.After(timeout):
		return Message{}, false
	}
}

type point struct {
	X float64 `json:"x"`
	Y float64 `json:"y"`
}

func selftest(path, tcp, token string) (map[string]any, error) {
	r := map[string]any{}
	d, err := Dial(path, "", "")
	if err != nil {
		return nil, err
	}
	defer d.Close()
	var caps []string
	for c := range d.Capabilities {
		caps = append(caps, c)
	}
	sort.Strings(caps)
	r["capabilities"] = caps
	var version struct{ Version string }
	if err := d.Call("version", nil, &version); err != nil {
		return nil, err
	}
	r["version"] = version.Version
	var cursor point
	if err := d.Call("cursor_position", nil, &cursor); err != nil {
		return nil, err
	}
	r["cursor"] = cursor
	var pid *int
	if err := d.Call("element_pid", map[string]any{"id": "mock:ok"}, &pid); err != nil {
		return nil, err
	}
	r["element_pid"] = pid
	if err := d.Call("click", map[string]any{"at": point{5, 6}}, nil); err != nil {
		return nil, err
	}
	if err := d.Call("type_text", map[string]any{"text": "from go"}, nil); err != nil {
		return nil, err
	}
	var batch struct{ Completed int }
	actions := []any{map[string]any{"type": "key", "chord": "cmd+a"}, map[string]any{"type": "press", "element": "gone"}}
	if err := d.Call("batch", map[string]any{"actions": actions}, &batch); err != nil {
		return nil, err
	}
	r["batch"] = batch.Completed
	info, pixels, err := d.Screenshot()
	if err != nil {
		return nil, err
	}
	r["frame"] = []any{info["width"], info["height"], len(pixels), pixels[:4]}
	var text []struct{ Text string }
	if err := d.Call("recognize", map[string]any{"source": map[string]any{"capture": map[string]any{}}}, &text); err != nil {
		return nil, err
	}
	r["ocr"] = text[0].Text
	err = d.Call("element", map[string]any{"id": "nope"}, nil)
	var de *DaemonError
	if errors.As(err, &de) {
		r["error"] = de.Code
	}
	err = d.Call("teleport", nil, nil)
	if errors.As(err, &de) {
		r["invalid_request"] = de.Code
	}
	// Pipelining: several requests in flight, answered in order.
	var chans []<-chan Message
	for i := 0; i < 50; i++ {
		_, ch, err := d.Submit("ping", nil, nil)
		if err != nil {
			return nil, err
		}
		chans = append(chans, ch)
	}
	ok := 0
	for _, ch := range chans {
		if _, err := Wait(ch); err == nil {
			ok++
		}
	}
	r["pipelined"] = ok
	// Cancellation.
	id, ch, err := d.Submit("perform", map[string]any{"action": map[string]any{"type": "wait", "ms": 30000}}, nil)
	if err != nil {
		return nil, err
	}
	started := time.Now()
	_ = d.Cancel(id)
	_, err = Wait(ch)
	if errors.As(err, &de) {
		r["cancelled"] = []any{de.Code, time.Since(started) < 5*time.Second}
	}
	// Events.
	var sub struct{ Subscription uint64 }
	if err := d.Call("subscribe", map[string]any{"topics": []string{"focus"}, "interval_ms": 5}, &sub); err != nil {
		return nil, err
	}
	if ev, ok := d.NextEvent(5 * time.Second); ok {
		var subID uint64
		_ = json.Unmarshal(ev.Fields["subscription"], &subID)
		r["event"] = []any{ev.str("event"), subID == sub.Subscription}
	}
	if err := d.Call("unsubscribe", map[string]any{"subscription": sub.Subscription}, nil); err != nil {
		return nil, err
	}
	if tcp != "" {
		t, err := Dial("", tcp, token)
		if err != nil {
			return nil, err
		}
		_, pixels, err := t.Screenshot()
		if err != nil {
			return nil, err
		}
		r["tcp"] = []any{t.Capabilities["shm"], len(pixels)}
		t.Close()
		if _, err := Dial("", tcp, "wrong"); errors.As(err, &de) {
			r["tcp_bad_token"] = de.Code
		}
	}
	return r, nil
}

func main() {
	args := os.Args[1:]
	if len(args) > 0 && args[0] == "--selftest" {
		var tcp, token string
		if len(args) > 3 {
			tcp, token = "127.0.0.1:"+args[2], args[3]
		}
		r, err := selftest(args[1], tcp, token)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		out, _ := json.Marshal(r)
		fmt.Println(string(out))
		return
	}
	path := ""
	if len(args) > 0 {
		path = args[0]
	}
	d, err := Dial(path, "", "")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer d.Close()
	var windows []struct{ Title string }
	if err := d.Call("windows", nil, &windows); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	out, _ := json.Marshal(map[string]any{"server": d.Hello["server"], "windows": windows})
	fmt.Println(string(out))
}
