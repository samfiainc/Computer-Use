import AppKit
import QuartzCore

class FlippedView: NSView {
    override var isFlipped: Bool { true }
}

/// Main window content view. It takes first responder at launch/reset so no control starts
/// focused, and swallows unhandled keys (no beep) while still supporting Tab navigation.
final class RootView: FlippedView {
    override var acceptsFirstResponder: Bool { true }
    override func keyDown(with event: NSEvent) { interpretKeyEvents([event]) }
    override func keyUp(with event: NSEvent) {}
    override func insertText(_ insertString: Any) {}
    override func doCommand(by selector: Selector) {
        switch selector {
        case #selector(insertTab(_:)): window?.selectNextKeyView(nil)
        case #selector(insertBacktab(_:)): window?.selectPreviousKeyView(nil)
        default: break
        }
    }
}

/// Text settings that must not depend on the user's preferences.
func makeDeterministic(_ t: NSTextView) {
    t.isAutomaticQuoteSubstitutionEnabled = false
    t.isAutomaticDashSubstitutionEnabled = false
    t.isAutomaticTextReplacementEnabled = false
    t.isAutomaticSpellingCorrectionEnabled = false
    t.isContinuousSpellCheckingEnabled = false
    t.isGrammarCheckingEnabled = false
    t.isAutomaticLinkDetectionEnabled = false
    t.isAutomaticDataDetectionEnabled = false
    t.isAutomaticTextCompletionEnabled = false
    t.smartInsertDeleteEnabled = false
    t.inlinePredictionType = .no
    if #available(macOS 15.0, *) { t.writingToolsBehavior = .none }
}

/// Every fixture window. Reports focus changes, never constrains its frame (so tests can place
/// it anywhere, including off-screen), and uses a field editor with substitutions disabled.
final class JournalWindow: NSWindow {
    var name = "other"
    private var lastFocus: String?? = .none
    private lazy var editor: NSTextView = {
        let t = NSTextView()
        t.isFieldEditor = true
        makeDeterministic(t)
        return t
    }()

    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }

    override func fieldEditor(_ createFlag: Bool, for object: Any?) -> NSText? {
        // Only the fixture's own AppKit text fields get the deterministic editor; secure fields
        // and SwiftUI's text fields need their own field-editor classes.
        guard let v = object as? NSTextField, !(v is NSSecureTextField), Registry.shared.id(of: v) != nil else {
            return super.fieldEditor(createFlag, for: object)
        }
        return editor
    }

    override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
        let ok = super.makeFirstResponder(responder)
        if ok { noteFocus() }
        return ok
    }

    func noteFocus() {
        let id = Registry.shared.id(ofResponder: firstResponder)
        if case .some(let prev) = lastFocus, prev == id { return }
        lastFocus = .some(id)
        Journal.shared.log("focus", ["window": name, "id": JSON.opt(id),
                                     "responder": firstResponder.map { String(describing: type(of: $0)) } ?? NSNull()])
    }

    func forgetFocus() { lastFocus = .none }
}

/// sRGB colour plus the hex string documented in layout.json.
struct FixedColor {
    let hex: String
    let color: NSColor
    init(_ hex: String) {
        self.hex = hex
        let v = UInt32(hex.dropFirst(), radix: 16) ?? 0
        color = NSColor(srgbRed: CGFloat((v >> 16) & 0xFF) / 255, green: CGFloat((v >> 8) & 0xFF) / 255,
                        blue: CGFloat(v & 0xFF) / 255, alpha: 1)
    }
}

func drawCentered(_ s: String, in r: NSRect, font: NSFont, color: NSColor = .black) {
    let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
    let size = (s as NSString).size(withAttributes: attrs)
    (s as NSString).draw(at: NSPoint(x: r.midX - size.width / 2, y: r.midY - size.height / 2), withAttributes: attrs)
}

/// Custom-drawn view with no accessibility at all: known text and coloured targets at known
/// coordinates, for OCR and pixel-matching paths. Colours ignore the appearance setting.
final class CanvasView: NSView {
    struct Item {
        let name: String
        let kind: String // "text" | "rect" | "circle"
        let rect: NSRect
        let color: FixedColor
        let text: String?
        let font: NSFont?
    }

    static let background = FixedColor("#FFFFFF")
    private(set) var items: [Item] = []
    var clicks = 0
    var lastHit: String?

    override init(frame: NSRect) {
        super.init(frame: frame)
        func text(_ name: String, _ s: String, _ font: NSFont, _ at: NSPoint) {
            let size = (s as NSString).size(withAttributes: [.font: font])
            let r = NSRect(origin: at, size: NSSize(width: ceil(size.width), height: ceil(size.height)))
            items.append(Item(name: name, kind: "text", rect: r, color: FixedColor("#000000"), text: s, font: font))
        }
        let mono = NSFont(name: "Menlo-Bold", size: 20) ?? .monospacedSystemFont(ofSize: 20, weight: .bold)
        let mono2 = NSFont(name: "Menlo-Regular", size: 16) ?? .monospacedSystemFont(ofSize: 16, weight: .regular)
        let helv = NSFont(name: "Helvetica", size: 24) ?? .systemFont(ofSize: 24)
        text("text_title", "CU TESTAPP CANVAS", mono, NSPoint(x: 12, y: 10))
        text("text_digits", "0123456789 ABCDEFGHIJ", mono2, NSPoint(x: 12, y: 42))
        items.append(Item(name: "target_red", kind: "rect", rect: NSRect(x: 12, y: 80, width: 60, height: 60),
                          color: FixedColor("#FF0000"), text: nil, font: nil))
        items.append(Item(name: "target_green", kind: "rect", rect: NSRect(x: 84, y: 80, width: 60, height: 60),
                          color: FixedColor("#00FF00"), text: nil, font: nil))
        items.append(Item(name: "target_blue", kind: "rect", rect: NSRect(x: 156, y: 80, width: 60, height: 60),
                          color: FixedColor("#0000FF"), text: nil, font: nil))
        items.append(Item(name: "target_yellow", kind: "circle", rect: NSRect(x: 228, y: 80, width: 60, height: 60),
                          color: FixedColor("#FFFF00"), text: nil, font: nil))
        items.append(Item(name: "target_small", kind: "rect", rect: NSRect(x: 300, y: 80, width: 16, height: 16),
                          color: FixedColor("#FF00FF"), text: nil, font: nil))
        text("text_hello", "Hello, OCR!", helv, NSPoint(x: 12, y: 160))
    }

    required init?(coder: NSCoder) { fatalError("unused") }

    override var isFlipped: Bool { true }
    override func isAccessibilityElement() -> Bool { false }
    override func accessibilityChildren() -> [Any]? { nil }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        Self.background.color.setFill()
        bounds.fill()
        NSColor.black.setStroke()
        NSBezierPath(rect: bounds.insetBy(dx: 0.5, dy: 0.5)).stroke()
        for it in items {
            switch it.kind {
            case "text":
                (it.text! as NSString).draw(at: it.rect.origin, withAttributes: [.font: it.font!, .foregroundColor: it.color.color])
            case "circle":
                it.color.color.setFill(); NSBezierPath(ovalIn: it.rect).fill()
            default:
                it.color.color.setFill(); it.rect.fill()
            }
        }
    }

    func hit(_ p: NSPoint) -> String? {
        for it in items.reversed() where it.kind != "text" {
            if it.kind == "circle" {
                let r = it.rect.width / 2
                if hypot(p.x - it.rect.midX, p.y - it.rect.midY) <= r { return it.name }
            } else if it.rect.contains(p) {
                return it.name
            }
        }
        return nil
    }

    override func mouseDown(with event: NSEvent) {
        let p = convert(event.locationInWindow, from: nil)
        clicks += 1
        lastHit = hit(p)
        Journal.shared.log("canvas_click", ["id": "canvas", "x": JSON.num(p.x), "y": JSON.num(p.y),
                                            "hit": JSON.opt(lastHit), "clicks": event.clickCount])
    }
}

/// Starts a drag carrying a fixed string when dragged at least 3 points.
final class DragSourceView: NSView, NSDraggingSource {
    static let payload = "cu-testapp-payload"
    static let fill = FixedColor("#FF9500")
    var drags = 0
    var label = "Drag Me"
    var font = NSFont.systemFont(ofSize: 13)
    private var downEvent: NSEvent?

    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        Self.fill.color.setFill(); bounds.fill()
        drawCentered(label, in: bounds, font: font)
    }

    override func mouseDown(with event: NSEvent) { downEvent = event }
    override func mouseUp(with event: NSEvent) { downEvent = nil }

    override func mouseDragged(with event: NSEvent) {
        guard let down = downEvent else { return }
        let a = down.locationInWindow, b = event.locationInWindow
        guard hypot(b.x - a.x, b.y - a.y) >= 3 else { return }
        downEvent = nil
        let item = NSPasteboardItem()
        item.setString(Self.payload, forType: .string)
        let dragItem = NSDraggingItem(pasteboardWriter: item)
        dragItem.setDraggingFrame(bounds, contents: snapshot())
        drags += 1
        Journal.shared.log("drag_begin", ["id": "drag_source", "value": Self.payload])
        beginDraggingSession(with: [dragItem], event: down, source: self)
    }

    private func snapshot() -> NSImage {
        let img = NSImage(size: bounds.size)
        if let rep = bitmapImageRepForCachingDisplay(in: bounds) {
            cacheDisplay(in: bounds, to: rep)
            img.addRepresentation(rep)
        }
        return img
    }

    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        .copy
    }

    func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        let g = Geo.flip(screenPoint)
        Journal.shared.log("drag_end", ["id": "drag_source", "operation": operation.isEmpty ? "none" : "copy",
                                        "gx": JSON.num(g.x), "gy": JSON.num(g.y)])
    }
}

/// Accepts string drops; remembers the last payload.
final class DropTargetView: NSView {
    static let fill = FixedColor("#5AC8FA")
    static let highlight = FixedColor("#007AFF")
    var drops = 0
    var lastDrop: String?
    var highlighted = false { didSet { needsDisplay = true } }
    var font = NSFont.systemFont(ofSize: 13)

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.string])
    }

    required init?(coder: NSCoder) { fatalError("unused") }
    override var isFlipped: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        (highlighted ? Self.highlight : Self.fill).color.setFill(); bounds.fill()
        drawCentered(lastDrop.map { "Dropped: \($0)" } ?? "Drop Here", in: bounds, font: font)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        highlighted = true
        Journal.shared.log("drag_enter", ["id": "drop_target"])
        return .copy
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { .copy }

    override func draggingExited(_ sender: NSDraggingInfo?) {
        highlighted = false
        Journal.shared.log("drag_exit", ["id": "drop_target"])
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        highlighted = false
        let s = sender.draggingPasteboard.string(forType: .string) ?? ""
        drops += 1
        lastDrop = s
        needsDisplay = true
        Journal.shared.log("drop", ["id": "drop_target", "value": s, "drops": drops])
        return true
    }

    override func concludeDragOperation(_ sender: NSDraggingInfo?) { highlighted = false }
}

/// A plain area whose context menu is the fixture's context menu.
final class ContextTargetView: NSView {
    static let fill = FixedColor("#AF52DE")
    var font = NSFont.systemFont(ofSize: 13)
    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func draw(_ dirtyRect: NSRect) {
        Self.fill.color.setFill(); bounds.fill()
        drawCentered("Right-click for menu", in: bounds, font: font, color: .white)
    }
}

/// Tall/wide document for `scroll_view`: 100-point bands labelled with their y offset.
final class ScrollCanvasView: FlippedView {
    static let bandA = FixedColor("#F2F2F2")
    static let bandB = FixedColor("#D9D9D9")
    private let font = NSFont(name: "Menlo-Regular", size: 14) ?? .monospacedSystemFont(ofSize: 14, weight: .regular)

    override func draw(_ dirtyRect: NSRect) {
        var y: CGFloat = 0
        var i = 0
        while y < bounds.height {
            let band = NSRect(x: 0, y: y, width: bounds.width, height: 100)
            if band.intersects(dirtyRect) {
                (i % 2 == 0 ? Self.bandA : Self.bandB).color.setFill(); band.fill()
                let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.black]
                ("Y=\(Int(y))" as NSString).draw(at: NSPoint(x: 8, y: y + 8), withAttributes: attrs)
                ("X=400 Y=\(Int(y))" as NSString).draw(at: NSPoint(x: 400, y: y + 8), withAttributes: attrs)
            }
            y += 100; i += 1
        }
    }
}

/// Latency probe: while enabled, every input event (and every `probe_flip` command) advances
/// the fill colour through `colors`, and once the new colour has been drawn a `probe` journal
/// record reports the event time, draw time and the next display-link vsync.
final class ProbeView: NSView {
    static let colors = [FixedColor("#FF0000"), FixedColor("#00FF00"), FixedColor("#0000FF"), FixedColor("#FFFFFF")]
    static let colorNames = ["red", "green", "blue", "white"]
    static let idle = FixedColor("#808080")

    var enabled = false { didSet { needsDisplay = true } }
    private(set) var index = 0
    private(set) var flips = 0

    private struct Pending {
        var flip: Int
        var color: Int
        var source: String
        var eventType: String?
        var eventSeq: UInt64?
        var eventNs: UInt64
        var recvNs: UInt64
        var drawNs: UInt64 = 0
    }
    private var pending: Pending?
    private var drawn: [Pending] = []
    private var link: CADisplayLink?
    private var fallback: Timer?

    override var isFlipped: Bool { true }
    override var wantsUpdateLayer: Bool { false }

    func resetState() {
        index = 0; flips = 0; pending = nil; drawn.removeAll()
        link?.isPaused = true
        fallback?.invalidate(); fallback = nil
        needsDisplay = true
    }

    /// Advance the colour. `eventNs` is the triggering event's timestamp (uptime ns).
    func flip(source: String, eventType: String?, eventSeq: UInt64?, eventNs: UInt64) {
        guard enabled else { return }
        let now = Clock.monoNs()
        if let p = pending { // superseded before it was drawn
            Journal.shared.log("probe", ["id": "probe", "flip": p.flip, "coalesced": true, "source": p.source,
                                         "event_ts_ns": p.eventNs, "recv_ns": p.recvNs])
        }
        index = (index + 1) % Self.colors.count
        flips += 1
        pending = Pending(flip: flips, color: index, source: source, eventType: eventType, eventSeq: eventSeq,
                          eventNs: eventNs == 0 ? now : eventNs, recvNs: now)
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        (enabled ? Self.colors[index] : Self.idle).color.setFill()
        bounds.fill()
        guard var p = pending else { return }
        pending = nil
        p.drawNs = Clock.monoNs()
        drawn.append(p)
        awaitVsync()
    }

    private func awaitVsync() {
        if link == nil {
            let l = displayLink(target: self, selector: #selector(tick(_:)))
            l.add(to: .main, forMode: .common)
            link = l
        }
        link?.isPaused = false
        if fallback == nil {
            // Off-screen windows may never get display-link callbacks; report without vsync.
            fallback = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: false) { [weak self] _ in
                self?.fallback = nil
                self?.report(vsync: nil, target: nil)
            }
            RunLoop.main.add(fallback!, forMode: .common)
        }
    }

    @objc private func tick(_ l: CADisplayLink) {
        report(vsync: Clock.ns(fromUptime: l.timestamp), target: Clock.ns(fromUptime: l.targetTimestamp))
    }

    private func report(vsync: UInt64?, target: UInt64?) {
        link?.isPaused = true
        fallback?.invalidate(); fallback = nil
        for p in drawn {
            var f: [String: Any] = [
                "id": "probe", "flip": p.flip, "color": Self.colorNames[p.color], "color_hex": Self.colors[p.color].hex,
                "source": p.source, "event_ts_ns": p.eventNs, "recv_ns": p.recvNs, "draw_ns": p.drawNs,
                "event_to_draw_ns": p.drawNs >= p.eventNs ? p.drawNs - p.eventNs : 0,
                "vsync_ns": JSON.opt(vsync), "target_ns": JSON.opt(target),
            ]
            if let t = p.eventType { f["event_type"] = t }
            if let s = p.eventSeq { f["event_seq"] = s }
            Journal.shared.log("probe", f)
        }
        drawn.removeAll()
    }
}
