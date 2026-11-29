// A cu-daemon client for Node.js in one file, with no dependencies.
//
// Node runs TypeScript directly (type stripping, Node >= 22.18 / 23.6):
//
//     node client.ts [socket-path]              # a short tour of the daemon
//     node client.ts --selftest socket-path     # exercises the protocol (used by the tests)
//
// It speaks the JSON encoding of the protocol (../PROTOCOL.md): every method, pipelining,
// cancellation, subscriptions and events, inline frames and uploads, and TCP with a token.
//
// Limits compared with the Rust and Python clients, both due to Node lacking the system calls
// without a native addon:
// * Frames always travel inline (Node cannot shm_open); a 16 MB frame costs a socket copy.
// * The daemon's identity is checked from the socket file (owner and directory permissions)
//   rather than from peer credentials, which Node cannot read.
//
//     const d = await Daemon.connect();
//     await d.call("click", { at: { x: 320, y: 415 } });
//     const { info, pixels } = await d.screenshot();

import * as fs from "node:fs";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";

const MAGIC = 0xc5;
const JSON_ENCODING = 1;
const HEADER = 12;
const CAPABILITIES = [
  "events", "batch", "cancel", "ocr", "kill_switch",
  "release_all", "element_pid", "app_visibility", "act_and_observe", "screen_permission",
  "permissions",
];
const GATED: Record<string, string> = {
  release_all: "release_all",
  element_pid: "element_pid",
  hide: "app_visibility",
  unhide: "app_visibility",
  act_and_observe: "act_and_observe",
  screen_permission: "screen_permission",
  permissions: "permissions",
};

type Json = any;

export interface Message {
  message: Json;
  blob: Buffer | null;
}

export class DaemonError extends Error {
  code: string;
  error: Json;
  constructor(error: Json) {
    super(`${error.code}: ${error.message}`);
    this.code = error.code;
    this.error = error;
  }
}

export function defaultSocketPath(): string {
  const env = process.env;
  if (env.CU_DAEMON_SOCKET) return env.CU_DAEMON_SOCKET;
  const candidates: string[] = [];
  if (env.XDG_RUNTIME_DIR) candidates.push(path.join(env.XDG_RUNTIME_DIR, "cu", "daemon.sock"));
  if (env.HOME) candidates.push(path.join(env.HOME, ".cu", "run", "daemon.sock"));
  for (const p of candidates) if (Buffer.byteLength(p) <= 103) return p;
  return `/tmp/cu-${process.geteuid?.() ?? os.userInfo().uid}/daemon.sock`;
}

/** Refuse a socket that another user could have planted (see the header comment). */
function checkSocketOwner(socketPath: string): void {
  const uid = process.geteuid?.();
  if (uid === undefined) return;
  const sock = fs.lstatSync(socketPath);
  const dir = fs.lstatSync(path.dirname(socketPath));
  const dirOk = dir.isDirectory() && (dir.uid === uid || (dir.uid === 0 && (dir.mode & 0o1000) !== 0));
  if (sock.uid !== uid || !dirOk || (dir.uid === uid && (dir.mode & 0o022) !== 0)) {
    throw new Error(`${socketPath} is not a private socket of this user`);
  }
}

export class Daemon {
  private sock: net.Socket;
  private buffer: Buffer = Buffer.alloc(0);
  private waiters = new Map<number, (m: Message) => void>();
  private eventWaiters: ((m: Message | null) => void)[] = [];
  private closedError: Error | null = null;
  private nextId = 0;
  readonly events: Message[] = [];
  hello: Json = null;
  capabilities = new Set<string>();

  private constructor(sock: net.Socket) {
    this.sock = sock;
    sock.setNoDelay?.(true);
    sock.on("data", (chunk: Buffer) => this.onData(chunk));
    sock.on("close", () => this.fail(new Error("the daemon closed the connection")));
    sock.on("error", (e: Error) => this.fail(e));
  }

  /** Connect to the Unix socket (default) or, with `tcp`, to host:port with a token. */
  static async connect(
    options: { path?: string; tcp?: { host: string; port: number }; token?: string } = {},
  ): Promise<Daemon> {
    let sock: net.Socket;
    if (options.tcp) {
      sock = net.createConnection(options.tcp.port, options.tcp.host);
    } else {
      const p = options.path ?? defaultSocketPath();
      checkSocketOwner(p);
      sock = net.createConnection({ path: p });
    }
    await new Promise<void>((resolve, reject) => {
      sock.once("connect", resolve);
      sock.once("error", reject);
    });
    const d = new Daemon(sock);
    const hello: Json = { type: "hello", protocol_min: 1, protocol_max: 1, client: "node-example", capabilities: CAPABILITIES };
    if (options.token !== undefined) hello.token = options.token;
    d.send(hello);
    const first = await d.nextRaw(0);
    if (first.message.type !== "hello_ok") throw new DaemonError(first.message.error);
    d.hello = first.message;
    d.capabilities = new Set(first.message.capabilities);
    return d;
  }

  close(): void {
    this.sock.destroy();
  }

  private fail(e: Error): void {
    if (this.closedError) return;
    this.closedError = e;
    for (const w of this.waiters.values()) w({ message: { type: "fatal", error: { code: "io", message: e.message } }, blob: null });
    this.waiters.clear();
    for (const w of this.eventWaiters) w(null);
    this.eventWaiters = [];
  }

  // -- framing --------------------------------------------------------------------------

  send(message: Json, blob: Buffer = Buffer.alloc(0)): void {
    const payload = Buffer.from(JSON.stringify(message));
    const header = Buffer.alloc(HEADER);
    header.writeUInt8(MAGIC, 0);
    header.writeUInt8(JSON_ENCODING, 1);
    header.writeUInt32LE(payload.length, 4);
    header.writeUInt32LE(blob.length, 8);
    this.sock.write(blob.length ? Buffer.concat([header, payload, blob]) : Buffer.concat([header, payload]));
  }

  private onData(chunk: Buffer): void {
    this.buffer = this.buffer.length ? Buffer.concat([this.buffer, chunk]) : chunk;
    while (this.buffer.length >= HEADER) {
      if (this.buffer[0] !== MAGIC || this.buffer[1] !== JSON_ENCODING) {
        this.fail(new Error("unexpected frame header"));
        this.sock.destroy();
        return;
      }
      const payloadLen = this.buffer.readUInt32LE(4);
      const blobLen = this.buffer.readUInt32LE(8);
      const total = HEADER + payloadLen + blobLen;
      if (this.buffer.length < total) return;
      const message = JSON.parse(this.buffer.subarray(HEADER, HEADER + payloadLen).toString("utf8"));
      const blob = blobLen ? Buffer.from(this.buffer.subarray(HEADER + payloadLen, total)) : null;
      this.buffer = this.buffer.subarray(total);
      this.dispatch({ message, blob });
    }
  }

  private dispatch(m: Message): void {
    const { message } = m;
    if (message.type === "event") {
      const w = this.eventWaiters.shift();
      if (w) w(m);
      else this.events.push(m);
      return;
    }
    const key = message.type === "hello_ok" || message.type === "fatal" ? (this.waiters.has(0) ? 0 : -1) : message.id;
    const w = this.waiters.get(key);
    if (w) {
      this.waiters.delete(key);
      w(m);
    } else if (message.type === "fatal") {
      this.fail(new DaemonError(message.error));
    }
  }

  private nextRaw(id: number): Promise<Message> {
    if (this.closedError) return Promise.reject(this.closedError);
    return new Promise((resolve) => this.waiters.set(id, resolve));
  }

  // -- requests -------------------------------------------------------------------------

  /** Send a request without waiting for it; returns its id and a promise of the reply. */
  submit(method: string, params?: Json, blob?: Buffer): { id: number; reply: Promise<Message> } {
    const cap = GATED[method];
    if (cap && !this.capabilities.has(cap)) {
      const error = new DaemonError({ code: "unsupported", message: `${method} needs the capability ${cap}` });
      return { id: 0, reply: Promise.reject(error) };
    }
    const id = ++this.nextId;
    const message: Json = { type: "request", id, method };
    if (params !== undefined) message.params = params;
    const reply = this.nextRaw(id).then((m) => {
      if (m.message.type === "error" || m.message.type === "fatal") throw new DaemonError(m.message.error);
      return m;
    });
    this.send(message, blob);
    return { id, reply };
  }

  /** The `result` of a call. */
  async call(method: string, params?: Json): Promise<Json> {
    return (await this.submit(method, params).reply).message.result;
  }

  cancel(id: number): void {
    this.send({ type: "cancel", id });
  }

  /** Several calls in one write; resolves to their raw replies in order. */
  async pipeline(calls: [string, Json][]): Promise<Json[]> {
    const pending = calls.map(([m, p]) => this.submit(m, p).reply.then((r) => r.message, (e) => ({ type: "error", error: e.error })));
    return Promise.all(pending);
  }

  // -- events ---------------------------------------------------------------------------

  async subscribe(topics: string[], intervalMs = 0, transport = "auto"): Promise<number> {
    return (await this.call("subscribe", { topics, interval_ms: intervalMs, transport })).subscription;
  }

  /** The next event, or null after `timeoutMs`. */
  nextEvent(timeoutMs: number): Promise<Message | null> {
    const queued = this.events.shift();
    if (queued) return Promise.resolve(queued);
    if (this.closedError) return Promise.resolve(null);
    return new Promise((resolve) => {
      const waiter = (m: Message | null) => {
        clearTimeout(timer);
        resolve(m);
      };
      const timer = setTimeout(() => {
        this.eventWaiters = this.eventWaiters.filter((w) => w !== waiter);
        resolve(null);
      }, timeoutMs);
      this.eventWaiters.push(waiter);
    });
  }

  // -- frames ---------------------------------------------------------------------------

  /** A capture with its pixels (BGRA, `info.stride` bytes per row). Always inline. */
  async screenshot(options: Json = {}): Promise<{ info: Json; pixels: Buffer }> {
    const r = await this.submit("capture", { options, transport: "inline" }).reply;
    return { info: r.message.result, pixels: r.blob ?? Buffer.alloc(0) };
  }

  async actAndObserve(actions: Json[], until?: Json, timeoutMs = 0): Promise<{ observation: Json; pixels: Buffer | null }> {
    const params: Json = { actions, timeout_ms: timeoutMs, capture: {}, transport: "inline" };
    if (until) params.until = until;
    const r = await this.submit("act_and_observe", params).reply;
    return { observation: r.message.result, pixels: r.blob };
  }

  /** OCR of pixels this process holds, uploaded as the request's blob. */
  async recognizePixels(info: Json, pixels: Buffer): Promise<Json> {
    const frame = { ...info, data: { inline: { len: pixels.length } } };
    return (await this.submit("recognize", { source: { inline: frame } }, pixels).reply).message.result;
  }
}

async function selftest(socketPath: string, tcpPort?: number, token?: string): Promise<Json> {
  const r: Json = {};
  const d = await Daemon.connect({ path: socketPath });
  r.capabilities = [...d.capabilities].sort();
  r.version = (await d.call("version")).version;
  r.cursor = await d.call("cursor_position");
  r.tree = (await d.call("tree", { options: { max_depth: 2 } })).app_name;
  r.element_pid = await d.call("element_pid", { id: "mock:ok" });
  await d.call("click", { at: { x: 5, y: 6 } });
  await d.call("type_text", { text: "from node" });
  await d.call("release_all");
  r.batch = (await d.call("batch", { actions: [{ type: "key", chord: "cmd+a" }, { type: "press", element: "gone" }] })).completed;
  const { info, pixels } = await d.screenshot();
  r.frame = [info.width, info.height, pixels.length, [...pixels.subarray(0, 4)]];
  const obs = await d.actAndObserve([{ type: "scroll", dy: 1 }], { type: "frame_stable", quiet_ms: 10 }, 2000);
  r.observe = [obs.observation.batch.completed, obs.observation.wait.met, obs.pixels?.length ?? 0];
  r.ocr = (await d.call("recognize", { source: { capture: {} } })).map((t: Json) => t.text);
  r.ocr_upload = (await d.recognizePixels({ ...info, width: 2, height: 2, stride: 8 }, Buffer.alloc(16))).map((t: Json) => t.text);
  try {
    await d.call("element", { id: "nope" });
  } catch (e) {
    r.error = (e as DaemonError).code;
  }
  r.pipelined = (await d.pipeline([["ping", {}], ["teleport", {}], ["cursor_position", {}]])).map((m: Json) => m.kind ?? m.error.code);
  const wait = d.submit("perform", { action: { type: "wait", ms: 30000 } });
  const started = Date.now();
  d.cancel(wait.id);
  try {
    await wait.reply;
  } catch (e) {
    r.cancelled = [(e as DaemonError).code, Date.now() - started < 5000];
  }
  const sub = await d.subscribe(["focus"], 5);
  const event = await d.nextEvent(5000);
  r.event = [event?.message.event, event?.message.subscription === sub, event?.message.seq];
  await d.call("unsubscribe", { subscription: sub });
  d.close();
  if (tcpPort) {
    const t = await Daemon.connect({ tcp: { host: "127.0.0.1", port: tcpPort }, token });
    r.tcp = [t.capabilities.has("shm"), (await t.screenshot()).pixels.length];
    t.close();
    try {
      await Daemon.connect({ tcp: { host: "127.0.0.1", port: tcpPort }, token: "wrong" });
    } catch (e) {
      r.tcp_bad_token = (e as DaemonError).code;
    }
  }
  return r;
}

async function tour(socketPath?: string): Promise<Json> {
  const d = await Daemon.connect({ path: socketPath });
  const report: Json = { server: d.hello.server, version: (await d.call("version")).version };
  report.displays = (await d.call("displays")).length;
  report.windows = (await d.call("windows")).map((w: Json) => w.title);
  d.close();
  return report;
}

const args = process.argv.slice(2);
if (args[0] === "--selftest") {
  selftest(args[1], args[2] ? Number(args[2]) : undefined, args[3]).then(
    (r) => console.log(JSON.stringify(r)),
    (e) => {
      console.error(e);
      process.exit(1);
    },
  );
} else if (process.argv[1] && process.argv[1].endsWith("client.ts")) {
  tour(args[0]).then((r) => console.log(JSON.stringify(r)), (e) => {
    console.error(e);
    process.exit(1);
  });
}
