import AppKit

/// NSApplication subclass that journals every input event as it is dequeued — including the
/// ones consumed by nested tracking loops (a button's mouse-up, slider drags), which local
/// event monitors never see.
final class JournalApplication: NSApplication {
    override func nextEvent(matching mask: NSEvent.EventTypeMask, until expiration: Date?,
                            inMode mode: RunLoop.Mode, dequeue deqFlag: Bool) -> NSEvent? {
        let e = super.nextEvent(matching: mask, until: expiration, inMode: mode, dequeue: deqFlag)
        if deqFlag, let e { InputRecorder.shared.record(e) }
        return e
    }
}

final class InputRecorder {
    static let shared = InputRecorder()
    var logMouseMoves = false
    weak var probe: ProbeView?

    func record(_ e: NSEvent) {
        let type: String
        switch e.type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown: type = "mouse_down"
        case .leftMouseUp, .rightMouseUp, .otherMouseUp: type = "mouse_up"
        case .leftMouseDragged, .rightMouseDragged, .otherMouseDragged: type = "mouse_drag"
        case .mouseMoved: type = "mouse_move"
        case .scrollWheel: type = "scroll"
        case .keyDown: type = "key_down"
        case .keyUp: type = "key_up"
        case .flagsChanged: type = "flags_changed"
        default: return
        }
        let eventNs = Clock.ns(fromUptime: e.timestamp)
        var seq: UInt64?
        if type != "mouse_move" || logMouseMoves {
            seq = Journal.shared.log(type, fields(for: e, type: type, eventNs: eventNs))
        }
        if let probe, probe.enabled, e.window === probe.window || e.window == nil {
            probe.flip(source: "input", eventType: type, eventSeq: seq, eventNs: eventNs)
        }
    }

    private func fields(for e: NSEvent, type: String, eventNs: UInt64) -> [String: Any] {
        var f: [String: Any] = ["event_ts_ns": eventNs, "mods": modifiersJSON(e.modifierFlags)]
        if let w = e.window { f["window"] = WindowNames.name(w) }
        switch e.type {
        case .keyDown, .keyUp:
            f["keycode"] = Int(e.keyCode)
            f["chars"] = e.characters ?? ""
            f["chars_ignoring_mods"] = e.charactersIgnoringModifiers ?? ""
            f["repeat"] = e.isARepeat
            f["target"] = JSON.opt(Registry.shared.id(ofResponder: e.window?.firstResponder ?? NSApp.keyWindow?.firstResponder))
        case .flagsChanged:
            f["keycode"] = Int(e.keyCode)
        default:
            addLocation(e, &f)
            if e.type == .scrollWheel {
                f["dx"] = JSON.num(e.scrollingDeltaX)
                f["dy"] = JSON.num(e.scrollingDeltaY)
                f["precise"] = e.hasPreciseScrollingDeltas
                f["phase"] = phaseName(e.phase)
                f["momentum_phase"] = phaseName(e.momentumPhase)
                f["inverted"] = e.isDirectionInvertedFromDevice
            } else {
                f["button"] = buttonJSON(e.buttonNumber)
                if type == "mouse_down" || type == "mouse_up" { f["clicks"] = e.clickCount }
            }
        }
        return f
    }

    private func addLocation(_ e: NSEvent, _ f: inout [String: Any]) {
        if let w = e.window {
            let p = e.locationInWindow
            let local = Geo.contentPoint(w, windowPoint: p)
            f["x"] = JSON.num(local.x)
            f["y"] = JSON.num(local.y)
            let g = Geo.flip(w.convertPoint(toScreen: p))
            f["gx"] = JSON.num(g.x)
            f["gy"] = JSON.num(g.y)
            f["target"] = JSON.opt(hitId(w, windowPoint: p))
        } else if let cg = e.cgEvent {
            f["gx"] = JSON.num(cg.location.x)
            f["gy"] = JSON.num(cg.location.y)
        }
    }

    /// Registered control under a window-coordinate point.
    func hitId(_ w: NSWindow, windowPoint p: NSPoint) -> String? {
        guard let cv = w.contentView else { return nil }
        let inSuper = cv.superview?.convert(p, from: nil) ?? p
        return Registry.shared.owningId(of: cv.hitTest(inSuper))
    }

    private func phaseName(_ p: NSEvent.Phase) -> String {
        if p.isEmpty { return "none" }
        if p.contains(.mayBegin) { return "may_begin" }
        if p.contains(.began) { return "began" }
        if p.contains(.stationary) { return "stationary" }
        if p.contains(.changed) { return "changed" }
        if p.contains(.ended) { return "ended" }
        if p.contains(.cancelled) { return "cancelled" }
        return "other"
    }
}
