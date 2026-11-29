import AppKit

final class AppDelegate: NSObject, NSApplicationDelegate {
    let config: Config
    let ui: TestUI
    var server: ControlServer?
    private var sigSources: [DispatchSourceSignal] = []

    init(config: Config, ui: TestUI) {
        self.config = config
        self.ui = ui
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        ui.presentMain()
        if config.activate { NSApp.activate() }
        if !config.noSocket {
            let s = ControlServer(path: config.socketPath, ui: ui)
            do {
                try s.start()
                server = s
            } catch {
                FileHandle.standardError.write(Data("CUTestApp: \(error)\n".utf8))
                exit(70)
            }
        }
        for sig in [SIGTERM, SIGINT] {
            signal(sig, SIG_IGN)
            let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            src.setEventHandler { [weak self] in
                self?.server?.stop()
                exit(0)
            }
            src.resume()
            sigSources.append(src)
        }
        let nc = NotificationCenter.default
        nc.addObserver(forName: NSWindow.didBecomeKeyNotification, object: nil, queue: .main) { n in
            Journal.shared.log("window_key", ["window": JSON.opt(WindowNames.name(n.object as? NSWindow)), "key": true])
        }
        nc.addObserver(forName: NSWindow.didResignKeyNotification, object: nil, queue: .main) { n in
            Journal.shared.log("window_key", ["window": JSON.opt(WindowNames.name(n.object as? NSWindow)), "key": false])
        }
        nc.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { _ in
            Journal.shared.log("app_active", ["active": true])
        }
        nc.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { _ in
            Journal.shared.log("app_active", ["active": false])
        }
        Journal.shared.log("launch", ["pid": Int(getpid()), "window_mode": config.windowMode.rawValue,
                                      "socket": config.noSocket ? NSNull() : config.socketPath,
                                      "content_frame": JSON.rect(config.contentRect)])
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool { true }

    func applicationWillTerminate(_ notification: Notification) {
        server?.stop()
    }
}

let config: Config
do {
    config = try Config.parse(Array(CommandLine.arguments.dropFirst()))
} catch {
    FileHandle.standardError.write(Data("CUTestApp: \(error)\n\n\(Config.usage)\n".utf8))
    exit(64)
}

// Deterministic behaviour regardless of the user's defaults.
UserDefaults.standard.register(defaults: [
    "NSQuitAlwaysKeepsWindows": false,
    "NSAutomaticWindowAnimationsEnabled": false,
    "NSScrollAnimationEnabled": false,
    "NSUseAnimatedFocusRing": false,
])
NSWindow.allowsAutomaticWindowTabbing = false

let app = JournalApplication.shared
app.setActivationPolicy(config.windowMode == .normal ? .regular : .accessory)
switch config.appearance {
case "light": app.appearance = NSAppearance(named: .aqua)
case "dark": app.appearance = NSAppearance(named: .darkAqua)
default: break
}

let ui = TestUI(config: config)
ui.build()

if config.dumpLayout {
    print(JSON.encode(ui.layout(), pretty: true))
    exit(0)
}

let delegate = AppDelegate(config: config, ui: ui)
app.delegate = delegate
app.run()
