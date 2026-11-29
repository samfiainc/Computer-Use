import AppKit

let appVersion = "1.0.0"
let protocolVersion = 1
let bundleId = "dev.computer-use.testapp"

/// Launch configuration, from command-line flags (see `usage`).
struct Config {
    enum WindowMode: String { case normal, offscreen, hidden }

    /// Main window content top-left in global points (origin top-left of the main display).
    var origin = NSPoint(x: 40, y: 80)
    var size = NSSize(width: 1100, height: 760)
    var originGiven = false
    var appearance = "light"
    var socketPath = ProcessInfo.processInfo.environment["CU_TESTAPP_SOCKET"] ?? "/tmp/cu-testapp-\(getuid()).sock"
    var noSocket = false
    var windowMode = WindowMode.normal
    var activate = false
    var probe = false
    var logMouseMoves = false
    var fontSize: CGFloat = 13
    var dumpLayout = false

    static let offscreenOrigin = NSPoint(x: -20000, y: 100)

    static let usage = """
    usage: CUTestApp [options]
      --origin X,Y          main window content top-left, global points (default 40,80)
      --size W,H            main window content size (default 1100,760)
      --frame X,Y,W,H       both of the above
      --appearance MODE     light | dark | system (default light)
      --socket PATH         Unix socket path (default $CU_TESTAPP_SOCKET or /tmp/cu-testapp-<uid>.sock)
      --no-socket           do not start the control socket
      --window-mode MODE    normal | offscreen | hidden (default normal)
      --offscreen           same as --window-mode offscreen
      --hidden              same as --window-mode hidden
      --activate            activate the app at launch (default: do not steal focus)
      --probe               start with the latency probe enabled
      --log-mouse-moves     journal mouse_move events (off by default; noisy)
      --font-size N         point size for all control text (default 13)
      --dump-layout         print the layout JSON (see layout.json) and exit
      --help                print this help
    """

    static func parse(_ args: [String]) throws -> Config {
        var c = Config()
        var i = 0
        func value() throws -> String {
            i += 1
            guard i < args.count else { throw ConfigError("missing value for \(args[i - 1])") }
            return args[i]
        }
        func numbers(_ s: String, _ n: Int) throws -> [CGFloat] {
            let parts = s.split(separator: ",").map { Double($0.trimmingCharacters(in: .whitespaces)) }
            guard parts.count == n, parts.allSatisfy({ $0 != nil }) else {
                throw ConfigError("expected \(n) comma-separated numbers, got \(s)")
            }
            return parts.map { CGFloat($0!) }
        }
        while i < args.count {
            let a = args[i]
            switch a {
            case "--origin":
                let v = try numbers(try value(), 2)
                c.origin = NSPoint(x: v[0], y: v[1]); c.originGiven = true
            case "--size":
                let v = try numbers(try value(), 2)
                c.size = NSSize(width: v[0], height: v[1])
            case "--frame":
                let v = try numbers(try value(), 4)
                c.origin = NSPoint(x: v[0], y: v[1]); c.originGiven = true
                c.size = NSSize(width: v[2], height: v[3])
            case "--appearance":
                c.appearance = try value()
                guard ["light", "dark", "system"].contains(c.appearance) else {
                    throw ConfigError("bad --appearance \(c.appearance)")
                }
            case "--socket": c.socketPath = try value()
            case "--no-socket": c.noSocket = true
            case "--window-mode":
                let v = try value()
                guard let m = WindowMode(rawValue: v) else { throw ConfigError("bad --window-mode \(v)") }
                c.windowMode = m
            case "--offscreen": c.windowMode = .offscreen
            case "--hidden": c.windowMode = .hidden
            case "--activate": c.activate = true
            case "--probe": c.probe = true
            case "--log-mouse-moves": c.logMouseMoves = true
            case "--font-size":
                guard let f = Double(try value()), f > 4, f < 72 else { throw ConfigError("bad --font-size") }
                c.fontSize = CGFloat(f)
            case "--dump-layout": c.dumpLayout = true
            case "--help", "-h":
                print(usage); exit(0)
            default:
                if a.hasPrefix("-psn_") { break }
                // AppKit/NSUserDefaults style "-Key value" arguments are left to the system.
                if a.hasPrefix("-") && !a.hasPrefix("--") { i += 1; break }
                throw ConfigError("unknown argument \(a)")
            }
            i += 1
        }
        if c.windowMode == .offscreen && !c.originGiven { c.origin = offscreenOrigin }
        return c
    }

    /// The launch-time content rect of the main window, global top-left coordinates.
    var contentRect: NSRect { NSRect(origin: origin, size: size) }
}

struct ConfigError: Error, CustomStringConvertible {
    let description: String
    init(_ s: String) { description = s }
}
