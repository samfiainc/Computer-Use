import AppKit

/// Unix-domain-socket control server. Protocol: one JSON object per line in each direction;
/// see PROTOCOL.md.
final class ControlServer {
    let path: String
    let ui: TestUI
    private var listenFd: Int32 = -1

    init(path: String, ui: TestUI) {
        self.path = path
        self.ui = ui
    }

    func start() throws {
        signal(SIGPIPE, SIG_IGN)
        var addr = sockaddr_un()
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: addr.sun_path) else {
            throw ConfigError("socket path too long (\(bytes.count) bytes, max 103): \(path)")
        }
        addr.sun_family = sa_family_t(AF_UNIX)
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw ConfigError("socket(): \(String(cString: strerror(errno)))") }
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        guard r == 0 else {
            close(fd)
            throw ConfigError("bind(\(path)): \(String(cString: strerror(errno)))")
        }
        chmod(path, 0o600)
        guard listen(fd, 16) == 0 else {
            close(fd)
            throw ConfigError("listen(): \(String(cString: strerror(errno)))")
        }
        listenFd = fd
        let t = Thread { [unowned self] in self.acceptLoop() }
        t.name = "cu-testapp.accept"
        t.start()
    }

    func stop() {
        if listenFd >= 0 { close(listenFd); listenFd = -1 }
        unlink(path)
    }

    private func acceptLoop() {
        while listenFd >= 0 {
            let c = accept(listenFd, nil, nil)
            if c < 0 {
                if errno == EINTR { continue }
                return
            }
            var one: Int32 = 1
            setsockopt(c, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
            let t = Thread { [unowned self] in Connection(fd: c, server: self).run() }
            t.name = "cu-testapp.conn"
            t.start()
        }
    }

    /// Runs `body` on the main thread and waits up to `timeout` seconds for it.
    func onMain<T>(_ body: @escaping () -> T, timeout: TimeInterval = 10) -> T? {
        let box = Box<T>()
        let sem = DispatchSemaphore(value: 0)
        DispatchQueue.main.async {
            box.v = body()
            sem.signal()
        }
        return sem.wait(timeout: .now() + timeout) == .timedOut ? nil : box.v
    }

    // MARK: - Commands

    enum Reply {
        case json([String: Any])
        case raw(String)
        case subscribe(since: UInt64, filter: JournalFilter)
    }

    static func error(_ msg: String) -> Reply { .json(["ok": false, "error": msg]) }

    func handle(_ req: [String: Any]) -> Reply {
        guard let cmd = req["cmd"] as? String else { return Self.error("missing \"cmd\"") }
        let since = (req["since"] as? NSNumber)?.uint64Value ?? 0
        switch cmd {
        case "ping":
            return .json(["ok": true, "pid": Int(getpid()), "version": appVersion, "protocol": protocolVersion,
                          "bundle_id": bundleId, "socket": path, "window_mode": ui.config.windowMode.rawValue,
                          "last_seq": Journal.shared.lastSeq, "t_ns": Clock.monoNs()])

        case "read":
            let limit = (req["limit"] as? NSNumber)?.intValue ?? 10_000
            let r = Journal.shared.read(since: since, limit: max(0, limit), filter: JournalFilter(req))
            return .raw("{\"ok\":true,\"last_seq\":\(r.lastSeq),\"dropped\":\(r.dropped),\"more\":\(r.more),\"events\":["
                + r.lines.joined(separator: ",") + "]}")

        case "clear":
            return .json(["ok": true, "cleared": Journal.shared.clear(), "last_seq": Journal.shared.lastSeq])

        case "reset":
            let clear = req["clear_journal"] as? Bool ?? true
            guard let seq = onMain({ () -> UInt64 in
                self.ui.reset(clearJournal: clear)
                return Journal.shared.lastSeq
            }) else { return Self.error("main thread busy") }
            return .json(["ok": true, "last_seq": seq])

        case "query":
            guard let id = req["id"] as? String else { return Self.error("query needs \"id\"") }
            let r: [String: Any]?? = onMain {
                guard let c = Registry.shared.control(id) else { return nil }
                return self.ui.describe(c)
            }
            guard let found = r else { return Self.error("main thread busy") }
            guard var d = found else { return Self.error("unknown id \(id)") }
            d["ok"] = true
            return .json(d)

        case "query_all":
            let kind = req["kind"] as? String
            let container = req["container"] as? String
            guard let list = onMain({
                Registry.shared.controls
                    .filter { (kind == nil || $0.kind == kind) && (container == nil || $0.container == container) }
                    .map { self.ui.describe($0) }
            }) else { return Self.error("main thread busy") }
            return .json(["ok": true, "controls": list])

        case "layout":
            guard let l = onMain({ self.ui.layout() }) else { return Self.error("main thread busy") }
            return .json(["ok": true, "layout": l])

        case "window_info":
            guard let info = onMain({ () -> [String: Any] in
                let screens = NSScreen.screens.map { s -> [String: Any] in
                    ["frame": JSON.rect(Geo.flip(s.frame)), "visible_frame": JSON.rect(Geo.flip(s.visibleFrame)),
                     "scale": JSON.num(s.backingScaleFactor), "name": s.localizedName]
                }
                return ["ok": true, "pid": Int(getpid()), "active": NSApp.isActive, "windows": self.ui.allWindowInfo(),
                        "screens": screens, "main_screen_height": JSON.num(Geo.mainScreenHeight),
                        "appearance": NSApp.effectiveAppearance.name.rawValue]
            }) else { return Self.error("main thread busy") }
            return .json(info)

        case "set_frame":
            let name = req["window"] as? String ?? "main"
            guard let x = (req["x"] as? NSNumber)?.doubleValue, let y = (req["y"] as? NSNumber)?.doubleValue,
                  let w = (req["width"] as? NSNumber)?.doubleValue, let h = (req["height"] as? NSNumber)?.doubleValue,
                  w > 0, h > 0
            else { return Self.error("set_frame needs numeric x, y, width>0, height>0") }
            let of = req["of"] as? String ?? "content"
            guard of == "content" || of == "window" else { return Self.error("\"of\" must be content or window") }
            let r: [String: Any]?? = onMain {
                guard let win = self.ui.window(named: name) else { return nil }
                let rect = NSRect(x: x, y: y, width: w, height: h)
                if of == "content" { Geo.setContentRect(win, rect) } else { win.setFrame(Geo.flip(rect), display: true) }
                return self.ui.windowInfo(win, name)
            }
            guard let found = r else { return Self.error("main thread busy") }
            guard var d = found else { return Self.error("unknown window \(name) (main, second, sheet)") }
            d["ok"] = true
            return .json(d)

        case "row_frame":
            guard let id = req["id"] as? String, let row = (req["row"] as? NSNumber)?.intValue else {
                return Self.error("row_frame needs \"id\" (table|outline) and \"row\"")
            }
            guard let found = onMain({ self.ui.rowFrame(id, row) }) else { return Self.error("main thread busy") }
            guard var d = found else { return Self.error("no row \(row) in \(id)") }
            d["ok"] = true
            return .json(d)

        case "hit_test":
            let name = req["window"] as? String ?? "main"
            guard let x = (req["x"] as? NSNumber)?.doubleValue, let y = (req["y"] as? NSNumber)?.doubleValue else {
                return Self.error("hit_test needs numeric x, y (content coordinates)")
            }
            let r: Any?? = onMain {
                guard let win = self.ui.window(named: name) else { return nil }
                return JSON.opt(InputRecorder.shared.hitId(win, windowPoint: Geo.windowPoint(win, contentPoint: NSPoint(x: x, y: y))))
            }
            guard let found = r else { return Self.error("main thread busy") }
            guard let id = found else { return Self.error("unknown window \(name)") }
            return .json(["ok": true, "id": id])

        case "open":
            guard let what = req["what"] as? String else { return Self.error("open needs \"what\"") }
            guard let status = onMain({ () -> String in
                let e: TestUI.PanelError?
                switch what {
                case "sheet": e = self.ui.showSheet()
                case "alert": e = self.ui.showAlert()
                case "popover": e = self.ui.showPopover()
                case "second": e = self.ui.showSecond()
                default: return "unknown \"what\" \(what) (sheet, alert, popover, second)"
                }
                return e?.description ?? ""
            }) else { return Self.error("main thread busy") }
            return status.isEmpty ? .json(["ok": true]) : Self.error(status)

        case "probe":
            guard let on = req["enabled"] as? Bool else { return Self.error("probe needs boolean \"enabled\"") }
            guard onMain({ self.ui.setProbe(on, log: true) }) != nil else { return Self.error("main thread busy") }
            return .json(["ok": true, "enabled": on])

        case "probe_flip":
            let t = Clock.monoNs()
            guard let r = onMain({ () -> [String: Any] in
                guard self.ui.probe.enabled else { return ["ok": false, "error": "probe is disabled"] }
                self.ui.probe.flip(source: "command", eventType: nil, eventSeq: nil, eventNs: t)
                return ["ok": true, "flip": self.ui.probe.flips, "color": ProbeView.colorNames[self.ui.probe.index],
                        "requested_ns": t]
            }) else { return Self.error("main thread busy") }
            return .json(r)

        case "wait":
            let timeout = (req["timeout_ms"] as? NSNumber)?.doubleValue ?? 5000
            var cursor = since
            let found = Journal.shared.next(after: &cursor, filter: JournalFilter(req), limit: 1,
                                            deadline: Date(timeIntervalSinceNow: timeout / 1000))
            guard let e = found.first else { return Self.error("timeout") }
            return .raw("{\"ok\":true,\"event\":\(e.line)}")

        case "subscribe":
            let start = (req["since"] as? NSNumber)?.uint64Value ?? Journal.shared.lastSeq
            return .subscribe(since: start, filter: JournalFilter(req))

        case "quit":
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { NSApp.terminate(nil) }
            return .json(["ok": true])

        default:
            return Self.error("unknown cmd \(cmd)")
        }
    }
}

private final class Box<T> { var v: T? }

/// One client connection: reads request lines, writes response lines, in order.
private final class Connection {
    let fd: Int32
    unowned let server: ControlServer
    private var buffer = Data()
    private static let maxLine = 1 << 20

    init(fd: Int32, server: ControlServer) {
        self.fd = fd
        self.server = server
    }

    func run() {
        defer { close(fd) }
        var chunk = [UInt8](repeating: 0, count: 65536)
        while true {
            let n = chunk.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { return }
            buffer.append(chunk, count: n)
            while let nl = buffer.firstIndex(of: 0x0A) {
                let line = buffer[buffer.startIndex..<nl]
                buffer.removeSubrange(buffer.startIndex...nl)
                if line.allSatisfy({ $0 == 0x20 || $0 == 0x0D || $0 == 0x09 }) { continue }
                if !process(Data(line)) { return }
            }
            if buffer.count > Self.maxLine {
                _ = send(JSON.encode(["ok": false, "error": "request line too long"]))
                return
            }
        }
    }

    /// Returns false when the connection should end.
    private func process(_ line: Data) -> Bool {
        guard let req = JSON.decodeObject(line) else {
            return send(JSON.encode(["ok": false, "error": "request is not a JSON object"]))
        }
        let reqId = req["req_id"]
        switch server.handle(req) {
        case .json(var obj):
            if let reqId { obj["req_id"] = reqId }
            return send(JSON.encode(obj))
        case .raw(let s):
            if let reqId {
                let tag = JSON.encode(["req_id": reqId])
                return send("{" + tag.dropFirst().dropLast() + "," + s.dropFirst())
            }
            return send(s)
        case .subscribe(let since, let filter):
            var head: [String: Any] = ["ok": true, "subscribed": true, "since": since]
            if let reqId { head["req_id"] = reqId }
            guard send(JSON.encode(head)) else { return false }
            var cursor = since
            while true {
                let batch = Journal.shared.next(after: &cursor, filter: filter, limit: 1000,
                                                deadline: Date(timeIntervalSinceNow: 1))
                if batch.isEmpty {
                    if peerClosed() { return false }
                    continue
                }
                guard send(batch.map(\.line).joined(separator: "\n")) else { return false }
            }
        }
    }

    private func peerClosed() -> Bool {
        var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
        guard poll(&p, 1, 0) > 0 else { return false }
        var b: UInt8 = 0
        return recv(fd, &b, 1, MSG_PEEK | MSG_DONTWAIT) == 0
    }

    private func send(_ s: String) -> Bool {
        var data = Array(s.utf8)
        data.append(0x0A)
        var off = 0
        while off < data.count {
            let n = data.withUnsafeBytes { write(fd, $0.baseAddress! + off, data.count - off) }
            if n < 0 {
                if errno == EINTR { continue }
                return false
            }
            off += n
        }
        return true
    }
}
