import AppKit

/// Global coordinate conversions. Global = points, origin top-left of the main display, y down
/// (the `cu_core` convention). AppKit screen coordinates have their origin bottom-left.
enum Geo {
    static var mainScreenHeight: CGFloat { NSScreen.screens.first?.frame.height ?? 0 }

    /// AppKit screen rect -> global rect (and back: the transform is its own inverse).
    static func flip(_ r: NSRect) -> NSRect {
        NSRect(x: r.minX, y: mainScreenHeight - r.maxY, width: r.width, height: r.height)
    }

    static func flip(_ p: NSPoint) -> NSPoint { NSPoint(x: p.x, y: mainScreenHeight - p.y) }

    static func contentRect(of w: NSWindow) -> NSRect { flip(w.contentRect(forFrameRect: w.frame)) }

    /// Moves/resizes a window so its content rect is `r` (global coordinates).
    static func setContentRect(_ w: NSWindow, _ r: NSRect) {
        w.setFrame(w.frameRect(forContentRect: flip(r)), display: true)
    }

    /// `v`'s bounds in `root`'s coordinates with a top-left origin.
    static func rect(of v: NSView, in root: NSView) -> NSRect {
        var r = v.convert(v.bounds, to: root)
        if !root.isFlipped { r.origin.y = root.bounds.height - r.maxY }
        return r
    }

    /// `v`'s bounds in global coordinates, or nil if it is not in a window.
    static func screenRect(of v: NSView) -> NSRect? {
        guard let w = v.window else { return nil }
        return flip(w.convertToScreen(v.convert(v.bounds, to: nil)))
    }

    /// A point given in a window's content coordinates (top-left origin) -> window coordinates.
    static func windowPoint(_ w: NSWindow, contentPoint p: NSPoint) -> NSPoint {
        guard let cv = w.contentView else { return p }
        return NSPoint(x: cv.frame.minX + p.x, y: cv.frame.maxY - p.y)
    }

    /// A window-coordinate point -> the window's content coordinates (top-left origin).
    static func contentPoint(_ w: NSWindow, windowPoint p: NSPoint) -> NSPoint {
        guard let cv = w.contentView else { return p }
        return NSPoint(x: p.x - cv.frame.minX, y: cv.frame.maxY - p.y)
    }
}

/// One addressable thing in the fixture: a view with an accessibility identifier, a SwiftUI
/// element, or a menu item.
final class Control {
    let id: String
    /// Widget kind (`push_button`, `checkbox`, `table`, ...).
    let kind: String
    /// Expected accessibility role.
    let role: String
    /// Which window/container `frame` is relative to: main, sheet, popover, second, menu.
    let container: String
    let behavior: String
    /// Tab identifier when the control lives inside a tab of `tab_view`.
    var tab: String?
    weak var view: NSView?
    /// Root view `frame` is measured against (top-left origin).
    weak var root: NSView?
    /// Fixed container-local frame for elements without an NSView (SwiftUI).
    var specFrame: NSRect?
    var value: () -> Any = { NSNull() }
    var reset: () -> Void = {}
    var extra: (() -> [String: Any])?
    var onAction: (() -> Void)?
    var initialValue: Any = NSNull()
    var menuItem: NSMenuItem?

    init(id: String, kind: String, role: String, container: String, behavior: String) {
        self.id = id; self.kind = kind; self.role = role; self.container = container; self.behavior = behavior
    }

    /// Frame relative to the container's content top-left, if currently computable.
    var localFrame: NSRect? {
        if let specFrame { return specFrame }
        guard let v = view, let root, v === root || v.isDescendant(of: root) else { return nil }
        return Geo.rect(of: v, in: root)
    }
}

final class Registry {
    static let shared = Registry()

    private(set) var controls: [Control] = []
    private var byId: [String: Control] = [:]
    private var byView: [ObjectIdentifier: String] = [:]
    /// Press counts for buttons and other counter-valued controls.
    var counters: [String: Int] = [:]

    func add(_ c: Control, setAXIdentifier: Bool = true) {
        precondition(byId[c.id] == nil, "duplicate control id \(c.id)")
        controls.append(c)
        byId[c.id] = c
        if let v = c.view {
            byView[ObjectIdentifier(v)] = c.id
            v.identifier = NSUserInterfaceItemIdentifier(c.id)
            if setAXIdentifier { v.setAccessibilityIdentifier(c.id) }
        }
    }

    func control(_ id: String) -> Control? { byId[id] }

    func id(of view: NSView) -> String? { byView[ObjectIdentifier(view)] }

    /// Nearest registered view at or above `view`.
    func owningId(of view: NSView?) -> String? {
        var v = view
        while let cur = v {
            if let id = byView[ObjectIdentifier(cur)] { return id }
            v = cur.superview
        }
        return nil
    }

    /// The registered control a responder stands for (field editors map to their text field).
    func id(ofResponder r: NSResponder?) -> String? {
        if let tv = r as? NSTextView, tv.isFieldEditor, let owner = tv.delegate as? NSView {
            return owningId(of: owner)
        }
        return owningId(of: r as? NSView)
    }

    func count(_ id: String) -> Int { counters[id] ?? 0 }

    @discardableResult
    func bump(_ id: String) -> Int {
        let n = count(id) + 1
        counters[id] = n
        return n
    }
}

/// Window naming used in journal records and protocol responses.
enum WindowNames {
    static var resolver: ((NSWindow) -> String)?
    static func name(_ w: NSWindow?) -> String? {
        guard let w else { return nil }
        return resolver?(w) ?? "other"
    }
}

/// `cu_core::Modifiers` shape: only the flags that are set appear.
func modifiersJSON(_ f: NSEvent.ModifierFlags) -> [String: Any] {
    var m: [String: Any] = [:]
    if f.contains(.command) { m["cmd"] = true }
    if f.contains(.shift) { m["shift"] = true }
    if f.contains(.option) { m["alt"] = true }
    if f.contains(.control) { m["ctrl"] = true }
    if f.contains(.function) { m["fn"] = true }
    if f.contains(.capsLock) { m["caps_lock"] = true }
    return m
}

/// `cu_core::MouseButton` shape: "left" | "right" | "middle" | {"other": n}.
func buttonJSON(_ n: Int) -> Any {
    switch n {
    case 0: return "left"
    case 1: return "right"
    case 2: return "middle"
    default: return ["other": n]
    }
}

/// `cu_core::KeyChord` display form, e.g. `ctrl+alt+shift+cmd+a`.
func chordString(_ key: String, _ mask: NSEvent.ModifierFlags) -> String {
    var s = ""
    if mask.contains(.control) { s += "ctrl+" }
    if mask.contains(.option) { s += "alt+" }
    if mask.contains(.shift) { s += "shift+" }
    if mask.contains(.command) { s += "cmd+" }
    return s + key.lowercased()
}
