import AppKit
import SwiftUI

/// Builds and owns every window, control and menu of the fixture.
final class TestUI: NSObject, NSWindowDelegate, NSTextFieldDelegate, NSTextViewDelegate, NSTabViewDelegate,
    NSMenuDelegate, NSPopoverDelegate {
    let config: Config
    let font: NSFont

    static let secondOffset = NSPoint(x: 700, y: 100)
    static let secondSize = NSSize(width: 400, height: 300)
    static let sheetSize = NSSize(width: 360, height: 150)
    static let popoverSize = NSSize(width: 240, height: 96)

    private(set) var mainWindow: JournalWindow!
    private(set) var root: RootView!
    private(set) var sheet: JournalWindow!
    private var sheetRoot: FlippedView!
    private var sheetText: NSTextField!
    private(set) var popover: NSPopover!
    private var popoverRoot: FlippedView!
    private(set) var secondWindow: JournalWindow!
    let swiftModel = SwiftUIModel()
    private(set) var alert: NSAlert?

    private(set) var probe: ProbeView!
    private var probeToggle: NSButton!
    private(set) var canvas: CanvasView!
    private var dragSource: DragSourceView!
    private var dropTarget: DropTargetView!
    private var tabView: NSTabView!
    private(set) var table: NSTableView!
    private var tableCtl: TableController!
    private(set) var outline: NSOutlineView!
    private var outlineCtl: OutlineController!
    private var scrollView: NSScrollView!
    private var textView: NSTextView!
    private var logView: NSTextView!
    private var openPopoverButton: NSButton!
    private var contextMenu: NSMenu!
    private var menuNames: [ObjectIdentifier: String] = [:]
    private var toggleItem: NSMenuItem!

    /// Bumped by reset so completion handlers of sheets/alerts closed by reset stay quiet.
    private var generation = 0

    private let logLock = NSLock()
    private var pendingLog: [String] = []
    private var logFlushScheduled = false
    private var logLines: [String] = []
    private static let logPaneLines = 200

    init(config: Config) {
        self.config = config
        font = .systemFont(ofSize: config.fontSize)
        super.init()
    }

    var hidden: Bool { config.windowMode == .hidden }

    // MARK: - Building

    func build() {
        WindowNames.resolver = { [unowned self] w in
            if let jw = w as? JournalWindow { return jw.name }
            if let a = self.alert, w === a.window { return "alert" }
            if w === self.popoverRoot.window { return "popover" }
            return "other"
        }
        Journal.shared.suppressed = true
        buildMainWindow()
        buildSheet()
        buildPopover()
        buildSecondWindow()
        buildMenus()
        for c in Registry.shared.controls { c.initialValue = c.value() }
        Journal.shared.suppressed = false
        Journal.shared.observer = { [weak self] e in self?.journalAppended(e) }
        InputRecorder.shared.probe = probe
        InputRecorder.shared.logMouseMoves = config.logMouseMoves
        setProbe(config.probe, log: false)
    }

    @discardableResult
    private func add<V: NSView>(_ v: V, _ id: String, _ kind: String, _ role: String, _ frame: NSRect?,
                                in parent: NSView? = nil, root: NSView? = nil, container: String = "main",
                                tab: String? = nil, ax: Bool = true, behavior: String,
                                value: @escaping () -> Any, reset: @escaping () -> Void = {},
                                extra: (() -> [String: Any])? = nil, onAction: (() -> Void)? = nil) -> V {
        if let frame {
            v.frame = frame
            (parent ?? self.root).addSubview(v)
        }
        if let ctl = v as? NSPopUpButton { ctl.font = font }
        if let ctl = v as? NSSegmentedControl { ctl.font = font }
        let c = Control(id: id, kind: kind, role: role, container: container, behavior: behavior)
        c.view = v
        c.root = root ?? self.root
        c.tab = tab
        c.value = value
        c.reset = reset
        c.extra = extra
        c.onAction = onAction
        Registry.shared.add(c, setAXIdentifier: ax)
        return v
    }

    private func button(_ title: String) -> NSButton {
        let b = NSButton(title: title, target: self, action: #selector(act(_:)))
        b.bezelStyle = .push
        b.font = font
        return b
    }

    private func checkbox(_ title: String) -> NSButton {
        let b = NSButton(checkboxWithTitle: title, target: self, action: #selector(act(_:)))
        b.font = font
        return b
    }

    private func radio(_ title: String) -> NSButton {
        let b = NSButton(radioButtonWithTitle: title, target: self, action: #selector(act(_:)))
        b.font = font
        return b
    }

    private func label(_ s: String) -> NSTextField {
        let l = NSTextField(labelWithString: s)
        l.font = font
        return l
    }

    private func textField(_ secure: Bool, placeholder: String) -> NSTextField {
        let f: NSTextField = secure ? NSSecureTextField(frame: .zero) : NSTextField(frame: .zero)
        f.placeholderString = placeholder
        f.font = font
        f.delegate = self
        f.target = self
        f.action = #selector(act(_:))
        f.isAutomaticTextCompletionEnabled = false
        f.cell?.sendsActionOnEndEditing = false
        return f
    }

    private func scrollTextView(editable: Bool, textFont: NSFont) -> (NSScrollView, NSTextView) {
        let sv = NSTextView.scrollableTextView()
        sv.automaticallyAdjustsContentInsets = false
        sv.scrollerStyle = .overlay
        sv.borderType = .bezelBorder
        let tv = sv.documentView as! NSTextView
        tv.isRichText = false
        tv.font = textFont
        tv.isEditable = editable
        tv.allowsUndo = editable
        makeDeterministic(tv)
        return (sv, tv)
    }

    private func axGroup(_ v: NSView, _ label: String) {
        v.setAccessibilityElement(true)
        v.setAccessibilityRole(.group)
        v.setAccessibilityLabel(label)
    }

    private func buildMainWindow() {
        let w = JournalWindow(contentRect: NSRect(origin: .zero, size: config.size),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable],
                              backing: .buffered, defer: false)
        w.name = "main"
        w.title = "CU Test App"
        w.isReleasedWhenClosed = false
        w.isRestorable = false
        w.animationBehavior = .none
        w.tabbingMode = .disallowed
        w.delegate = self
        w.setAccessibilityIdentifier("main_window")
        root = RootView(frame: NSRect(origin: .zero, size: config.size))
        w.contentView = root
        w.initialFirstResponder = root
        mainWindow = w
        cloak(w)
        Geo.setContentRect(w, config.contentRect)

        // Column 1: buttons and text.
        let pushLabel = label("Pushed: 0")
        add(button("Push Me"), "push_button", "push_button", "AXButton", NSRect(x: 20, y: 20, width: 120, height: 32),
            behavior: "Push button. Each press: value (press count) +1, push_count_label updates, journals action.",
            value: { Registry.shared.count("push_button") },
            onAction: { pushLabel.stringValue = "Pushed: \(Registry.shared.count("push_button"))" })
        add(pushLabel, "push_count_label", "label", "AXStaticText", NSRect(x: 150, y: 26, width: 180, height: 20),
            behavior: "Shows \"Pushed: N\".", value: { pushLabel.stringValue },
            reset: { pushLabel.stringValue = "Pushed: 0" })
        let check = checkbox("Check Me")
        add(check, "checkbox", "checkbox", "AXCheckBox", NSRect(x: 20, y: 64, width: 160, height: 20),
            behavior: "Checkbox, initially off. Click toggles; value bool; journals action.",
            value: { check.state == .on }, reset: { check.state = .off })
        let disabled = button("Disabled")
        disabled.isEnabled = false
        add(disabled, "disabled_button", "push_button", "AXButton", NSRect(x: 200, y: 58, width: 120, height: 32),
            behavior: "Always disabled push button; clicks must produce no action.",
            value: { Registry.shared.count("disabled_button") })
        let radios = [("radio_a", "Radio A"), ("radio_b", "Radio B"), ("radio_c", "Radio C")].enumerated().map { i, r -> NSButton in
            let b = radio(r.1)
            b.state = i == 0 ? .on : .off
            add(b, r.0, "radio", "AXRadioButton", NSRect(x: 20, y: 96 + CGFloat(i) * 24, width: 140, height: 20),
                behavior: "Radio button in an exclusive group (A initially selected). value bool; journals action.",
                value: { b.state == .on }, reset: { b.state = i == 0 ? .on : .off })
            return b
        }
        _ = radios
        let popup = NSPopUpButton(frame: .zero, pullsDown: false)
        popup.addItems(withTitles: ["Alpha", "Beta", "Gamma", "Delta"])
        popup.target = self
        popup.action = #selector(act(_:))
        popup.menu?.delegate = self
        menuNames[ObjectIdentifier(popup.menu!)] = "popup"
        add(popup, "popup", "popup", "AXPopUpButton", NSRect(x: 20, y: 176, width: 180, height: 26),
            behavior: "Pop-up button Alpha/Beta/Gamma/Delta (Alpha initially). value = selected title.",
            value: { JSON.opt(popup.titleOfSelectedItem) }, reset: { popup.selectItem(at: 0) },
            extra: { ["index": popup.indexOfSelectedItem] })
        let seg = NSSegmentedControl(labels: ["One", "Two", "Three"], trackingMode: .selectOne,
                                     target: self, action: #selector(act(_:)))
        seg.selectedSegment = 0
        add(seg, "segmented", "segmented", "AXRadioGroup", NSRect(x: 20, y: 214, width: 240, height: 24),
            behavior: "Segmented control One/Two/Three, select-one, One initially. value = selected index.",
            value: { seg.selectedSegment }, reset: { seg.selectedSegment = 0 },
            extra: { ["label": seg.selectedSegment >= 0 ? seg.label(forSegment: seg.selectedSegment) ?? "" : NSNull()] })
        let tf = textField(false, placeholder: "Text field")
        add(tf, "text_field", "text_field", "AXTextField", NSRect(x: 20, y: 254, width: 320, height: 24),
            behavior: "Single-line text field, initially empty. Each edit journals text_change; Return journals action.",
            value: { tf.stringValue }, reset: { tf.stringValue = "" })
        let sf = textField(true, placeholder: "Password")
        add(sf, "secure_field", "secure_field", "AXTextField", NSRect(x: 20, y: 288, width: 320, height: 24),
            behavior: "Secure text field (subrole AXSecureTextField), initially empty. Journals text_change with the plain value.",
            value: { sf.stringValue }, reset: { sf.stringValue = "" })
        let (tvScroll, tv) = scrollTextView(editable: true, textFont: font)
        textView = tv
        tv.delegate = self
        add(tvScroll, "text_view_scroll", "scroll_view", "AXScrollArea", NSRect(x: 20, y: 322, width: 320, height: 110),
            behavior: "Scroll view hosting text_view.", value: { NSNull() })
        add(tv, "text_view", "text_view", "AXTextArea", nil,
            behavior: "Multi-line plain-text view, initially empty. Each edit journals text_change with the full text.",
            value: { tv.string },
            reset: { tv.string = ""; tv.undoManager?.removeAllActions(); tv.scroll(.zero) })
        let sliderLabel = label("50")
        let slider = NSSlider(value: 50, minValue: 0, maxValue: 100, target: self, action: #selector(act(_:)))
        slider.isContinuous = true
        add(slider, "slider", "slider", "AXSlider", NSRect(x: 20, y: 446, width: 240, height: 24),
            behavior: "Horizontal slider 0...100, initial 50, continuous. value double; journals action on every change.",
            value: { slider.doubleValue }, reset: { slider.doubleValue = 50 },
            onAction: { sliderLabel.stringValue = "\(Int(slider.doubleValue.rounded()))" })
        add(sliderLabel, "slider_label", "label", "AXStaticText", NSRect(x: 270, y: 448, width: 70, height: 20),
            behavior: "Slider value rounded to an integer.", value: { sliderLabel.stringValue },
            reset: { sliderLabel.stringValue = "50" })
        let stepperLabel = label("0")
        let stepper = NSStepper(frame: .zero)
        stepper.minValue = 0; stepper.maxValue = 10; stepper.increment = 1; stepper.valueWraps = false
        stepper.integerValue = 0
        stepper.target = self; stepper.action = #selector(act(_:))
        add(stepper, "stepper", "stepper", "AXIncrementor", NSRect(x: 20, y: 482, width: 19, height: 28),
            behavior: "Stepper 0...10 step 1, initial 0, no wrap. value int; journals action.",
            value: { stepper.integerValue }, reset: { stepper.integerValue = 0 },
            onAction: { stepperLabel.stringValue = "\(stepper.integerValue)" })
        add(stepperLabel, "stepper_label", "label", "AXStaticText", NSRect(x: 50, y: 486, width: 80, height: 20),
            behavior: "Stepper value.", value: { stepperLabel.stringValue }, reset: { stepperLabel.stringValue = "0" })
        buildTabView()

        // Column 2: lists and scrolling.
        buildTable()
        buildOutline()
        let sv = NSScrollView(frame: .zero)
        sv.automaticallyAdjustsContentInsets = false
        sv.scrollerStyle = .overlay
        sv.hasVerticalScroller = true
        sv.hasHorizontalScroller = true
        sv.borderType = .bezelBorder
        let doc = ScrollCanvasView(frame: NSRect(x: 0, y: 0, width: 600, height: 2000))
        sv.documentView = doc
        scrollView = sv
        add(sv, "scroll_view", "scroll_view", "AXScrollArea", NSRect(x: 360, y: 444, width: 360, height: 296),
            behavior: "Scroll view over a 600x2000 canvas of 100-pt bands labelled \"Y=<offset>\". value = scroll offset {x,y}.",
            value: { ["x": JSON.num(sv.contentView.bounds.minX), "y": JSON.num(sv.contentView.bounds.minY)] },
            reset: { sv.contentView.scroll(to: .zero); sv.reflectScrolledClipView(sv.contentView) },
            extra: { ["document_size": ["width": 600, "height": 2000]] })
        add(button("Bottom Button"), "scroll_bottom_button", "push_button", "AXButton",
            NSRect(x: 20, y: 1900, width: 180, height: 32), in: doc,
            behavior: "Push button at document (20,1900) inside scroll_view; must be scrolled into view. value = press count.",
            value: { Registry.shared.count("scroll_bottom_button") })

        // Column 3: custom views, panels, log.
        dragSource = DragSourceView(frame: .zero)
        dragSource.font = font
        axGroup(dragSource, "Drag Me")
        add(dragSource, "drag_source", "drag_source", "AXGroup", NSRect(x: 740, y: 20, width: 160, height: 80),
            behavior: "Drag source: dragging >=3 pt starts a copy drag of the string \"cu-testapp-payload\". value = drags started.",
            value: { [unowned self] in self.dragSource.drags }, reset: { [unowned self] in self.dragSource.drags = 0 })
        dropTarget = DropTargetView(frame: .zero)
        dropTarget.font = font
        axGroup(dropTarget, "Drop Here")
        add(dropTarget, "drop_target", "drop_target", "AXGroup", NSRect(x: 920, y: 20, width: 160, height: 80),
            behavior: "Drop target for strings; journals drag_enter/drag_exit/drop. value = last dropped string or null.",
            value: { [unowned self] in JSON.opt(self.dropTarget.lastDrop) },
            reset: { [unowned self] in self.dropTarget.lastDrop = nil; self.dropTarget.drops = 0; self.dropTarget.needsDisplay = true },
            extra: { [unowned self] in ["drops": self.dropTarget.drops] })
        canvas = CanvasView(frame: .zero)
        add(canvas, "canvas", "canvas", "none", NSRect(x: 740, y: 112, width: 340, height: 220), ax: false,
            behavior: "Custom-drawn, NOT accessible. Fixed text and coloured targets (see canvas_items). Clicks journal canvas_click with the hit target. value = click count.",
            value: { [unowned self] in self.canvas.clicks },
            reset: { [unowned self] in self.canvas.clicks = 0; self.canvas.lastHit = nil },
            extra: { [unowned self] in ["last_hit": JSON.opt(self.canvas.lastHit)] })
        probe = ProbeView(frame: .zero)
        axGroup(probe, "Latency probe")
        add(probe, "probe", "probe", "AXGroup", NSRect(x: 740, y: 344, width: 100, height: 100),
            behavior: "Latency probe. Grey (#808080) when off; when on, every input event or probe_flip cycles red/green/blue/white and journals a probe record.",
            value: { [unowned self] in ["enabled": self.probe.enabled, "flips": self.probe.flips,
                                        "color": self.probe.enabled ? ProbeView.colorNames[self.probe.index] : "idle"] },
            reset: { [unowned self] in self.probe.resetState() })
        probeToggle = checkbox("Latency probe")
        add(probeToggle, "probe_toggle", "checkbox", "AXCheckBox", NSRect(x: 856, y: 344, width: 224, height: 20),
            behavior: "Enables/disables latency probe mode. value bool.",
            value: { [unowned self] in self.probeToggle.state == .on },
            onAction: { [unowned self] in self.setProbe(self.probeToggle.state == .on, log: true) })
        add(button("Show Sheet…"), "open_sheet_button", "push_button", "AXButton", NSRect(x: 740, y: 456, width: 160, height: 32),
            behavior: "Opens the sheet on the main window. value = press count.",
            value: { Registry.shared.count("open_sheet_button") }, onAction: { [unowned self] in self.showSheet() })
        add(button("Show Alert…"), "open_alert_button", "push_button", "AXButton", NSRect(x: 920, y: 456, width: 160, height: 32),
            behavior: "Opens the alert (as a sheet). value = press count.",
            value: { Registry.shared.count("open_alert_button") }, onAction: { [unowned self] in self.showAlert() })
        openPopoverButton = button("Show Popover")
        add(openPopoverButton, "open_popover_button", "push_button", "AXButton", NSRect(x: 740, y: 496, width: 160, height: 32),
            behavior: "Shows the popover below this button. value = press count.",
            value: { Registry.shared.count("open_popover_button") }, onAction: { [unowned self] in self.showPopover() })
        add(button("Open Window"), "open_window_button", "push_button", "AXButton", NSRect(x: 920, y: 496, width: 160, height: 32),
            behavior: "Opens the second (SwiftUI) window. value = press count.",
            value: { Registry.shared.count("open_window_button") }, onAction: { [unowned self] in self.showSecond() })
        let ctx = ContextTargetView(frame: .zero)
        ctx.font = font
        axGroup(ctx, "Context menu target")
        contextMenu = buildContextMenu()
        ctx.menu = contextMenu
        add(ctx, "context_target", "context_target", "AXGroup", NSRect(x: 740, y: 536, width: 340, height: 44),
            behavior: "Right-click (or ctrl-click) opens the context menu (ctx_* items). value = context items chosen.",
            value: { Registry.shared.count("context_target") })
        let (logScroll, lv) = scrollTextView(editable: false,
                                             textFont: NSFont(name: "Menlo-Regular", size: 9) ?? .monospacedSystemFont(ofSize: 9, weight: .regular))
        logView = lv
        add(logScroll, "log_scroll", "scroll_view", "AXScrollArea", NSRect(x: 740, y: 592, width: 340, height: 148),
            behavior: "Scroll view hosting log_view.", value: { NSNull() })
        add(lv, "log_view", "log_view", "AXTextArea", nil,
            behavior: "Read-only pane showing the last 200 journal lines (refreshed every 100 ms; frozen while the probe is on). value = null; extra.lines = lines shown.",
            value: { NSNull() }, extra: { [unowned self] in ["lines": self.logLines.count] })
    }

    private func buildTabView() {
        let tv = NSTabView(frame: .zero)
        tv.font = font
        tv.delegate = self
        tabView = tv
        let specs: [(String, String)] = [("first", "First"), ("second", "Second"), ("third", "Third")]
        var contents: [NSView] = []
        for (ident, title) in specs {
            let item = NSTabViewItem(identifier: ident)
            item.label = title
            let content = FlippedView(frame: NSRect(x: 0, y: 0, width: 300, height: 160))
            item.view = content
            tv.addTabViewItem(item)
            contents.append(content)
        }
        add(tv, "tab_view", "tab_view", "AXTabGroup", NSRect(x: 20, y: 520, width: 320, height: 220),
            behavior: "Tab view with tabs First/Second/Third (identifiers first/second/third). value = selected tab identifier.",
            value: { JSON.opt(tv.selectedTabViewItem?.identifier as? String) },
            reset: { tv.selectTabViewItem(at: 0) })
        let l = label("First tab content")
        add(l, "tab1_label", "label", "AXStaticText", NSRect(x: 16, y: 16, width: 260, height: 20), in: contents[0],
            tab: "first", behavior: "Static text in tab First.", value: { l.stringValue })
        add(button("Tab Two Button"), "tab2_button", "push_button", "AXButton", NSRect(x: 16, y: 16, width: 160, height: 32),
            in: contents[1], tab: "second", behavior: "Push button in tab Second. value = press count.",
            value: { Registry.shared.count("tab2_button") })
        let c = checkbox("Tab Three Check")
        add(c, "tab3_checkbox", "checkbox", "AXCheckBox", NSRect(x: 16, y: 16, width: 200, height: 20), in: contents[2],
            tab: "third", behavior: "Checkbox in tab Third, initially off. value bool.",
            value: { c.state == .on }, reset: { c.state = .off })
    }

    private func listScroll() -> NSScrollView {
        let sv = NSScrollView(frame: .zero)
        sv.automaticallyAdjustsContentInsets = false
        sv.scrollerStyle = .overlay
        sv.hasVerticalScroller = true
        sv.borderType = .bezelBorder
        return sv
    }

    private func buildTable() {
        tableCtl = TableController(font: font)
        let sv = listScroll()
        let tv = NSTableView(frame: NSRect(x: 0, y: 0, width: 340, height: 200))
        tv.style = .plain
        tv.rowHeight = TableController.rowHeight
        tv.intercellSpacing = .zero
        tv.usesAutomaticRowHeights = false
        tv.allowsMultipleSelection = false
        tv.allowsEmptySelection = true
        tv.columnAutoresizingStyle = .noColumnAutoresizing
        for (ident, title, width) in [("index", "#", CGFloat(60)), ("name", "Name", CGFloat(276))] {
            let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(ident))
            col.title = title
            col.width = width
            col.resizingMask = []
            tv.addTableColumn(col)
        }
        tv.headerView = NSTableHeaderView(frame: NSRect(x: 0, y: 0, width: 336, height: TableController.headerHeight))
        tv.dataSource = tableCtl
        tv.delegate = tableCtl
        tv.target = tableCtl
        tv.doubleAction = #selector(TableController.doubleClicked(_:))
        sv.documentView = tv
        table = tv
        add(sv, "table_scroll", "scroll_view", "AXScrollArea", NSRect(x: 360, y: 20, width: 360, height: 200),
            behavior: "Scroll view hosting table (24-pt header, then 20-pt rows).", value: { NSNull() })
        add(tv, "table", "table", "AXTable", nil,
            behavior: "Table, 100 rows (\"#\" = row index, \"Name\" = \"Row N\"), 20-pt rows, single selection, initially none. value = selected row or -1; journals action on selection, table_double_click on double-click. Use row_frame for exact row rects.",
            value: { tv.selectedRow },
            reset: { tv.deselectAll(nil); tv.scrollRowToVisible(0) },
            extra: { ["rows": TableController.rowCount, "row_height": TableController.rowHeight,
                      "first_visible_row": tv.rows(in: tv.visibleRect).location] })
    }

    private func buildOutline() {
        outlineCtl = OutlineController(font: font)
        let sv = listScroll()
        let ov = NSOutlineView(frame: NSRect(x: 0, y: 0, width: 340, height: 200))
        ov.style = .plain
        ov.rowHeight = TableController.rowHeight
        ov.intercellSpacing = .zero
        ov.usesAutomaticRowHeights = false
        ov.indentationPerLevel = 16
        ov.autoresizesOutlineColumn = false
        let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("name"))
        col.title = "Name"
        col.width = 336
        ov.addTableColumn(col)
        ov.outlineTableColumn = col
        ov.headerView = nil
        ov.dataSource = outlineCtl
        ov.delegate = outlineCtl
        sv.documentView = ov
        outline = ov
        add(sv, "outline_scroll", "scroll_view", "AXScrollArea", NSRect(x: 360, y: 232, width: 360, height: 200),
            behavior: "Scroll view hosting outline (no header).", value: { NSNull() })
        add(ov, "outline", "outline", "AXOutline", nil,
            behavior: "Outline: 20 groups \"Group G\", each with \"Item G.0\"...\"Item G.3\"; Item G.0 has leaves \"Leaf G.0.0\"/\"Leaf G.0.1\". All collapsed initially. value = selected path (\"Group 1/Item 1.2\") or null; journals action, outline_expand, outline_collapse.",
            value: { JSON.opt((ov.item(atRow: ov.selectedRow) as? OutlineNode)?.path) },
            reset: { ov.deselectAll(nil); ov.collapseItem(nil, collapseChildren: true); ov.scrollRowToVisible(0) },
            extra: { [unowned self] in ["rows": ov.numberOfRows, "expanded": self.outlineCtl.expanded(ov)] })
    }

    private func buildSheet() {
        let w = JournalWindow(contentRect: NSRect(origin: .zero, size: Self.sheetSize), styleMask: [.titled],
                              backing: .buffered, defer: false)
        w.name = "sheet"
        w.isReleasedWhenClosed = false
        w.isRestorable = false
        w.setAccessibilityIdentifier("sheet_window")
        sheetRoot = FlippedView(frame: NSRect(origin: .zero, size: Self.sheetSize))
        w.contentView = sheetRoot
        cloak(w)
        sheet = w
        let l = label("Enter a value:")
        add(l, "sheet_label", "label", "AXStaticText", NSRect(x: 20, y: 20, width: 320, height: 20), in: sheetRoot,
            root: sheetRoot, container: "sheet", behavior: "Static text in the sheet.", value: { l.stringValue })
        let tf = textField(false, placeholder: "Sheet value")
        sheetText = tf
        add(tf, "sheet_text_field", "text_field", "AXTextField", NSRect(x: 20, y: 48, width: 320, height: 24),
            in: sheetRoot, root: sheetRoot, container: "sheet",
            behavior: "Text field in the sheet (focused when the sheet opens). Journals text_change.",
            value: { tf.stringValue }, reset: { tf.stringValue = "" })
        let cancel = button("Cancel")
        cancel.keyEquivalent = "\u{1b}"
        add(cancel, "sheet_cancel", "push_button", "AXButton", NSRect(x: 150, y: 100, width: 90, height: 32),
            in: sheetRoot, root: sheetRoot, container: "sheet",
            behavior: "Closes the sheet with result \"cancel\" (Escape). value = press count.",
            value: { Registry.shared.count("sheet_cancel") },
            onAction: { [unowned self] in self.mainWindow.endSheet(self.sheet, returnCode: .cancel) })
        let ok = button("OK")
        ok.keyEquivalent = "\r"
        add(ok, "sheet_ok", "push_button", "AXButton", NSRect(x: 250, y: 100, width: 90, height: 32),
            in: sheetRoot, root: sheetRoot, container: "sheet",
            behavior: "Closes the sheet with result \"ok\" (Return, default button). value = press count.",
            value: { Registry.shared.count("sheet_ok") },
            onAction: { [unowned self] in self.mainWindow.endSheet(self.sheet, returnCode: .OK) })
        w.initialFirstResponder = tf
    }

    private func buildPopover() {
        popoverRoot = FlippedView(frame: NSRect(origin: .zero, size: Self.popoverSize))
        let vc = NSViewController()
        vc.view = popoverRoot
        let p = NSPopover()
        p.contentViewController = vc
        p.contentSize = Self.popoverSize
        p.behavior = .transient
        p.animates = false
        p.delegate = self
        popover = p
        let l = label("Popover content")
        add(l, "popover_label", "label", "AXStaticText", NSRect(x: 16, y: 16, width: 208, height: 20), in: popoverRoot,
            root: popoverRoot, container: "popover", behavior: "Static text in the popover.", value: { l.stringValue })
        add(button("Popover Action"), "popover_button", "push_button", "AXButton", NSRect(x: 16, y: 48, width: 140, height: 32),
            in: popoverRoot, root: popoverRoot, container: "popover",
            behavior: "Push button in the popover. value = press count.",
            value: { Registry.shared.count("popover_button") })
    }

    private func buildSecondWindow() {
        let w = JournalWindow(contentRect: NSRect(origin: .zero, size: Self.secondSize),
                              styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
        w.name = "second"
        w.title = "Second Window"
        w.isReleasedWhenClosed = false
        w.isRestorable = false
        w.animationBehavior = .none
        w.tabbingMode = .disallowed
        w.delegate = self
        w.setAccessibilityIdentifier("second_window")
        w.contentView = NSHostingView(rootView: SecondWindowView(model: swiftModel, fontSize: config.fontSize))
        secondWindow = w
        cloak(w)
        let o = config.origin
        Geo.setContentRect(w, NSRect(origin: NSPoint(x: o.x + Self.secondOffset.x, y: o.y + Self.secondOffset.y),
                                     size: Self.secondSize))
        for spec in SwiftUIModel.frames {
            let c = Control(id: spec.id, kind: spec.kind, role: spec.role, container: "second", behavior: spec.behavior)
            c.specFrame = spec.frame
            c.value = { [unowned self] in self.swiftModel.value(of: spec.id) }
            Registry.shared.add(c)
        }
    }

    // MARK: - Menus

    private func menu(_ title: String, _ name: String? = nil) -> NSMenu {
        let m = NSMenu(title: title)
        m.delegate = self
        menuNames[ObjectIdentifier(m)] = name ?? title
        return m
    }

    @discardableResult
    private func item(_ m: NSMenu, _ title: String, _ id: String, _ key: String = "", _ mods: NSEvent.ModifierFlags = .command,
                      action: Selector? = #selector(menuAction(_:)), toSelf: Bool = true, behavior: String) -> NSMenuItem {
        let it = NSMenuItem(title: title, action: action, keyEquivalent: key)
        it.keyEquivalentModifierMask = key.isEmpty ? [] : mods
        if toSelf && action != nil { it.target = self }
        it.identifier = NSUserInterfaceItemIdentifier(id)
        m.addItem(it)
        let c = Control(id: id, kind: "menu_item", role: "AXMenuItem", container: "menu", behavior: behavior)
        c.menuItem = it
        c.value = { it.state == .on }
        c.extra = { [unowned self] in
            it.menu?.update()
            return ["path": self.path(of: it), "key_equivalent": key.isEmpty ? NSNull() : chordString(key, mods),
                    "enabled": it.isEnabled]
        }
        Registry.shared.add(c)
        return it
    }

    private func submenu(_ parent: NSMenu, _ title: String, _ id: String, _ sub: NSMenu) {
        let it = item(parent, title, id, action: nil, behavior: "Submenu \"\(title)\".")
        it.submenu = sub
    }

    /// Titles from the top-level menu down to `item`.
    func path(of item: NSMenuItem) -> [String] {
        var titles = [item.title]
        var m = item.menu
        while let cur = m, let sup = cur.supermenu {
            if let owner = sup.items.first(where: { $0.submenu === cur }) { titles.insert(owner.title, at: 0) }
            m = sup
        }
        if let cur = m, cur !== NSApp.mainMenu, let name = menuNames[ObjectIdentifier(cur)] { titles.insert(name, at: 0) }
        return titles
    }

    private func rootMenuName(_ item: NSMenuItem) -> String {
        var m = item.menu
        while let sup = m?.supermenu { m = sup }
        guard let m else { return "other" }
        if m === NSApp.mainMenu { return "main" }
        return menuNames[ObjectIdentifier(m)] ?? "other"
    }

    private func buildMenus() {
        let main = NSMenu(title: "Main")
        let app = menu("CUTestApp")
        item(app, "About CUTestApp", "menu_about", behavior: "Journals the menu selection only (no panel).")
        app.addItem(.separator())
        item(app, "Hide CUTestApp", "menu_hide", "h", action: #selector(NSApplication.hide(_:)), toSelf: false,
             behavior: "Standard Hide.")
        item(app, "Quit CUTestApp", "menu_quit", "q", action: #selector(NSApplication.terminate(_:)), toSelf: false,
             behavior: "Quits the app.")
        let file = menu("File")
        item(file, "New Window", "menu_new_window", "n", behavior: "Opens the second window.")
        item(file, "Close Window", "menu_close_window", "w", action: #selector(NSWindow.performClose(_:)), toSelf: false,
             behavior: "Closes the key window.")
        let edit = menu("Edit")
        item(edit, "Undo", "menu_undo", "z", action: Selector(("undo:")), toSelf: false, behavior: "Standard Undo.")
        item(edit, "Redo", "menu_redo", "z", [.command, .shift], action: Selector(("redo:")), toSelf: false,
             behavior: "Standard Redo.")
        edit.addItem(.separator())
        item(edit, "Cut", "menu_cut", "x", action: #selector(NSText.cut(_:)), toSelf: false, behavior: "Standard Cut.")
        item(edit, "Copy", "menu_copy", "c", action: #selector(NSText.copy(_:)), toSelf: false, behavior: "Standard Copy.")
        item(edit, "Paste", "menu_paste", "v", action: #selector(NSText.paste(_:)), toSelf: false, behavior: "Standard Paste.")
        item(edit, "Select All", "menu_select_all", "a", action: #selector(NSText.selectAll(_:)), toSelf: false,
             behavior: "Standard Select All.")
        let test = menu("Test")
        item(test, "Action One", "menu_action_one", "1", behavior: "Journals the menu selection only.")
        item(test, "Action Two", "menu_action_two", "k", [.command, .shift], behavior: "Journals the menu selection only.")
        item(test, "Option Action", "menu_option_action", "o", [.command, .option], behavior: "Journals the menu selection only.")
        test.addItem(.separator())
        let nested = menu("Nested")
        item(nested, "Level 2 Item", "menu_level2", "l", [.command, .option], behavior: "Journals the menu selection only.")
        let deeper = menu("Deeper")
        item(deeper, "Level 3 Item", "menu_level3", "3", [.command, .control], behavior: "Journals the menu selection only.")
        submenu(nested, "Deeper", "menu_deeper", deeper)
        submenu(test, "Nested", "menu_nested", nested)
        test.addItem(.separator())
        toggleItem = item(test, "Toggle Item", "menu_toggle", "t", behavior: "Toggles its checkmark; value = checked.")
        item(test, "Disabled Item", "menu_disabled", action: nil, behavior: "Always disabled.")
        test.addItem(.separator())
        item(test, "Show Sheet", "menu_show_sheet", "s", [.command, .shift], behavior: "Opens the sheet.")
        item(test, "Show Alert", "menu_show_alert", "a", [.command, .shift], behavior: "Opens the alert.")
        item(test, "Show Popover", "menu_show_popover", "p", [.command, .shift], behavior: "Shows the popover.")
        item(test, "Toggle Latency Probe", "menu_probe", "l", [.command, .shift], behavior: "Toggles latency probe mode.")
        item(test, "Reset UI", "menu_reset", "r", [.command, .shift], behavior: "Same as the reset command.")
        let window = menu("Window")
        item(window, "Minimize", "menu_minimize", "m", action: #selector(NSWindow.performMiniaturize(_:)), toSelf: false,
             behavior: "Minimizes the key window.")
        item(window, "Bring All to Front", "menu_bring_all", action: #selector(NSApplication.arrangeInFront(_:)),
             toSelf: false, behavior: "Standard.")
        for (title, sub) in [("CUTestApp", app), ("File", file), ("Edit", edit), ("Test", test), ("Window", window)] {
            let top = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            top.submenu = sub
            main.addItem(top)
        }
        NSApp.mainMenu = main
        NSApp.windowsMenu = window
        NotificationCenter.default.addObserver(self, selector: #selector(menuDidSend(_:)),
                                               name: NSMenu.didSendActionNotification, object: nil)
    }

    private func buildContextMenu() -> NSMenu {
        let m = menu("Context", "context")
        item(m, "Context Alpha", "ctx_alpha", behavior: "Context menu item; journals menu.")
        item(m, "Context Beta", "ctx_beta", behavior: "Context menu item; journals menu.")
        let more = menu("More", "context")
        item(more, "Context Gamma", "ctx_gamma", behavior: "Nested context menu item; journals menu.")
        submenu(m, "More", "ctx_more", more)
        return m
    }

    @objc func menuDidSend(_ n: Notification) {
        guard let it = n.userInfo?["MenuItem"] as? NSMenuItem else { return }
        Journal.shared.log("menu", ["id": JSON.opt(it.identifier?.rawValue), "title": it.title, "path": path(of: it),
                                    "menu": rootMenuName(it)])
    }

    @objc func menuAction(_ sender: NSMenuItem) {
        guard let id = sender.identifier?.rawValue else { return }
        if id.hasPrefix("ctx_") { Registry.shared.bump("context_target") }
        switch id {
        case "menu_new_window": showSecond()
        case "menu_toggle": sender.state = sender.state == .on ? .off : .on
        case "menu_show_sheet": showSheet()
        case "menu_show_alert": showAlert()
        case "menu_show_popover": showPopover()
        case "menu_probe": setProbe(!probe.enabled, log: true)
        case "menu_reset": DispatchQueue.main.async { self.reset(clearJournal: true) }
        default: break
        }
    }

    func menuWillOpen(_ menu: NSMenu) {
        Journal.shared.log("menu_open", ["menu": menuNames[ObjectIdentifier(menu)] ?? menu.title])
    }

    func menuDidClose(_ menu: NSMenu) {
        Journal.shared.log("menu_close", ["menu": menuNames[ObjectIdentifier(menu)] ?? menu.title])
    }

    // MARK: - Actions and delegates

    @objc func act(_ sender: Any) {
        guard let v = sender as? NSView, let id = Registry.shared.id(of: v), let c = Registry.shared.control(id) else { return }
        if c.kind == "push_button" { Registry.shared.bump(id) }
        Journal.shared.log("action", ["id": id, "value": c.value()])
        c.onAction?()
    }

    func controlTextDidChange(_ obj: Notification) {
        guard let f = obj.object as? NSTextField, let id = Registry.shared.id(of: f) else { return }
        Journal.shared.log("text_change", ["id": id, "value": f.stringValue])
    }

    func controlTextDidEndEditing(_ obj: Notification) {
        guard let f = obj.object as? NSTextField, let id = Registry.shared.id(of: f) else { return }
        Journal.shared.log("text_commit", ["id": id, "value": f.stringValue])
    }

    func textDidChange(_ notification: Notification) {
        guard let tv = notification.object as? NSTextView, tv === textView else { return }
        Journal.shared.log("text_change", ["id": "text_view", "value": tv.string])
    }

    func tabView(_ tabView: NSTabView, didSelect tabViewItem: NSTabViewItem?) {
        Journal.shared.log("action", ["id": "tab_view", "value": JSON.opt(tabViewItem?.identifier as? String)])
    }

    func popoverDidShow(_ notification: Notification) { Journal.shared.log("popover_open", ["id": "popover"]) }
    func popoverDidClose(_ notification: Notification) { Journal.shared.log("popover_close", ["id": "popover"]) }

    func windowWillClose(_ notification: Notification) {
        guard let w = notification.object as? JournalWindow else { return }
        Journal.shared.log("window_close", ["window": w.name])
    }

    func windowDidMove(_ notification: Notification) { logFrame(notification, "window_move") }
    func windowDidResize(_ notification: Notification) { logFrame(notification, "window_resize") }

    private func logFrame(_ n: Notification, _ type: String) {
        guard let w = n.object as? JournalWindow else { return }
        Journal.shared.log(type, ["window": w.name, "content_frame": JSON.rect(Geo.contentRect(of: w))])
    }

    // MARK: - Panels

    enum PanelError: Error, CustomStringConvertible {
        case hidden, busy
        var description: String {
            switch self {
            case .hidden: return "windows are never shown in hidden mode"
            case .busy: return "the main window already has a sheet"
            }
        }
    }

    @discardableResult
    func showSheet() -> PanelError? {
        if hidden { return .hidden }
        if mainWindow.attachedSheet != nil { return .busy }
        placeSheet(sheet)
        let gen = generation
        Journal.shared.log("sheet_open", ["id": "sheet"])
        mainWindow.beginSheet(sheet) { [unowned self] resp in
            guard gen == self.generation else { return }
            let result = resp == .OK ? "ok" : resp == .cancel ? "cancel" : "abort"
            Journal.shared.log("sheet_close", ["id": "sheet", "result": result, "value": self.sheetText.stringValue])
        }
        return nil
    }

    @discardableResult
    func showAlert() -> PanelError? {
        if hidden { return .hidden }
        if mainWindow.attachedSheet != nil { return .busy }
        let a = NSAlert()
        a.messageText = "Test Alert"
        a.informativeText = "This is a deterministic alert."
        a.alertStyle = .warning
        for (title, id) in [("OK", "alert_ok"), ("Cancel", "alert_cancel"), ("Other", "alert_other")] {
            let b = a.addButton(withTitle: title)
            b.identifier = NSUserInterfaceItemIdentifier(id)
            b.setAccessibilityIdentifier(id)
        }
        a.window.setAccessibilityIdentifier("alert_window")
        alert = a
        a.layout()
        cloak(a.window)
        placeSheet(a.window)
        let gen = generation
        Journal.shared.log("alert_open", ["id": "alert"])
        a.beginSheetModal(for: mainWindow) { [unowned self] resp in
            guard gen == self.generation else { return }
            self.alert = nil
            let result: String
            switch resp {
            case .alertFirstButtonReturn: result = "ok"
            case .alertSecondButtonReturn: result = "cancel"
            case .alertThirdButtonReturn: result = "other"
            default: result = "abort"
            }
            Journal.shared.log("alert_close", ["id": "alert", "result": result])
        }
        return nil
    }

    /// Offscreen mode: macOS 14+ WindowServer keeps part of every ordered-in window on a
    /// display no matter what frame is requested, so windows are also made fully transparent
    /// and click-through. They are still ordered in, laid out, drawn and composited.
    private func cloak(_ w: NSWindow) {
        guard config.windowMode == .offscreen else { return }
        w.alphaValue = 0
        w.ignoresMouseEvents = true
        w.hasShadow = false
    }

    /// Puts a sheet window where AppKit will attach it (top-centre of the main window's content)
    /// before it is shown, so it never flashes up at a default position — this matters in
    /// offscreen mode.
    private func placeSheet(_ w: NSWindow) {
        let c = Geo.contentRect(of: mainWindow)
        let size = w.frame.size
        w.setFrame(Geo.flip(NSRect(x: c.midX - size.width / 2, y: c.minY, width: size.width, height: size.height)),
                   display: false)
    }

    @discardableResult
    func showPopover() -> PanelError? {
        if hidden { return .hidden }
        if !popover.isShown {
            popover.show(relativeTo: openPopoverButton.bounds, of: openPopoverButton, preferredEdge: .maxY)
            if let w = popoverRoot.window { cloak(w) }
        }
        return nil
    }

    @discardableResult
    func showSecond() -> PanelError? {
        if hidden { return .hidden }
        let o = Geo.contentRect(of: mainWindow).origin
        Geo.setContentRect(secondWindow, NSRect(origin: NSPoint(x: o.x + Self.secondOffset.x, y: o.y + Self.secondOffset.y),
                                                size: Self.secondSize))
        if !secondWindow.isVisible {
            if NSApp.isActive { secondWindow.makeKeyAndOrderFront(nil) } else { secondWindow.orderFront(nil) }
            Journal.shared.log("window_open", ["window": "second"])
        }
        return nil
    }

    // MARK: - Probe

    func setProbe(_ on: Bool, log: Bool) {
        if on && !probe.enabled { probe.resetState() }
        probe.enabled = on
        probeToggle.state = on ? .on : .off
        mainWindow.acceptsMouseMovedEvents = on || config.logMouseMoves
        if log { Journal.shared.log("probe_mode", ["id": "probe", "enabled": on]) }
    }

    // MARK: - Window placement

    /// Shows the main window as the launch mode requires (never activates unless asked).
    func presentMain() {
        switch config.windowMode {
        case .hidden: break
        case .normal: mainWindow.makeKeyAndOrderFront(nil)
        case .offscreen: mainWindow.orderFront(nil)
        }
        _ = mainWindow.makeFirstResponder(root)
    }

    // MARK: - Reset

    /// Restores every window and control to its launch state.
    func reset(clearJournal: Bool) {
        let j = Journal.shared
        j.suppressed = true
        generation += 1
        if popover.isShown { popover.close() }
        if let a = alert { mainWindow.endSheet(a.window, returnCode: .abort); alert = nil }
        if let s = mainWindow.attachedSheet { mainWindow.endSheet(s, returnCode: .abort) }
        sheet.orderOut(nil)
        secondWindow.orderOut(nil)
        if secondWindow.isMiniaturized { secondWindow.deminiaturize(nil); secondWindow.orderOut(nil) }
        if mainWindow.isMiniaturized { mainWindow.deminiaturize(nil) }
        _ = mainWindow.makeFirstResponder(root)
        _ = sheet.makeFirstResponder(nil)
        for c in Registry.shared.controls { c.reset() }
        Registry.shared.counters.removeAll()
        swiftModel.reset()
        toggleItem.state = .off
        setProbe(config.probe, log: false)
        probe.resetState()
        Geo.setContentRect(mainWindow, config.contentRect)
        if config.windowMode != .hidden && !mainWindow.isVisible { presentMain() }
        logLock.lock(); pendingLog.removeAll(); logLock.unlock()
        logLines.removeAll()
        logView.string = ""
        mainWindow.forgetFocus(); secondWindow.forgetFocus(); sheet.forgetFocus()
        if clearJournal { j.clear() }
        j.suppressed = false
        j.log("reset", ["cleared": clearJournal])
    }

    // MARK: - Log pane

    private func journalAppended(_ e: JournalEntry) {
        logLock.lock()
        pendingLog.append(e.line)
        let schedule = !logFlushScheduled
        logFlushScheduled = true
        logLock.unlock()
        if schedule {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.flushLog() }
        }
    }

    private func flushLog() {
        logLock.lock()
        let lines = pendingLog
        pendingLog.removeAll()
        logFlushScheduled = false
        logLock.unlock()
        if probe.enabled || lines.isEmpty { return }
        logLines.append(contentsOf: lines)
        if logLines.count > Self.logPaneLines { logLines.removeFirst(logLines.count - Self.logPaneLines) }
        logView.string = logLines.joined(separator: "\n")
        logView.scrollToEndOfDocument(nil)
    }

    // MARK: - Introspection

    func window(named name: String) -> JournalWindow? {
        switch name {
        case "main": return mainWindow
        case "second": return secondWindow
        case "sheet": return sheet
        default: return nil
        }
    }

    func windowName(of c: Control) -> String {
        switch c.container {
        case "main", "sheet", "second", "popover", "menu": return c.container
        default: return "main"
        }
    }

    /// Live state of one control, as returned by the `query` command.
    func describe(_ c: Control) -> [String: Any] {
        var d: [String: Any] = ["id": c.id, "kind": c.kind, "role": c.role, "container": c.container,
                                "window": windowName(of: c), "value": c.value()]
        let local = c.localFrame
        var screen: NSRect?
        var visible = false
        var enabled = true
        var focused = false
        if let v = c.view {
            if local != nil { screen = Geo.screenRect(of: v) }
            visible = v.window?.isVisible == true && !v.isHiddenOrHasHiddenAncestor && local != nil && !v.visibleRect.isEmpty
            if let ctl = v as? NSControl { enabled = ctl.isEnabled }
            if let w = v.window { focused = w.isKeyWindow && Registry.shared.id(ofResponder: w.firstResponder) == c.id }
        } else if let f = c.specFrame, c.container == "second" {
            let o = Geo.contentRect(of: secondWindow).origin
            screen = f.offsetBy(dx: o.x, dy: o.y)
            visible = secondWindow.isVisible
        } else if let it = c.menuItem {
            it.menu?.update()
            enabled = it.isEnabled
        }
        d["frame"] = JSON.rect(local)
        d["screen_frame"] = JSON.rect(screen)
        d["visible"] = visible
        d["enabled"] = enabled
        d["focused"] = focused
        if let t = c.tab { d["tab"] = t }
        if let e = c.extra?() { d["extra"] = e }
        return d
    }

    func windowInfo(_ w: NSWindow, _ name: String) -> [String: Any] {
        ["name": name, "title": w.title, "number": w.windowNumber, "frame": JSON.rect(Geo.flip(w.frame)),
         "content_frame": JSON.rect(Geo.contentRect(of: w)), "visible": w.isVisible, "key": w.isKeyWindow,
         "main": w.isMainWindow, "miniaturized": w.isMiniaturized,
         "occluded": !w.occlusionState.contains(.visible)]
    }

    func allWindowInfo() -> [[String: Any]] {
        var out = [windowInfo(mainWindow, "main"), windowInfo(secondWindow, "second"), windowInfo(sheet, "sheet")]
        if let a = alert { out.append(windowInfo(a.window, "alert")) }
        if popover.isShown, let pw = popoverRoot.window { out.append(windowInfo(pw, "popover")) }
        return out
    }

    /// Exact rect of a table/outline row, for clicking rows without guessing.
    func rowFrame(_ id: String, _ row: Int) -> [String: Any]? {
        let tv: NSTableView? = id == "table" ? table : id == "outline" ? outline : nil
        guard let tv, row >= 0, row < tv.numberOfRows else { return nil }
        let r = tv.rect(ofRow: row)
        let inRoot = tv.convert(r, to: root)
        let screen = tv.window.map { Geo.flip($0.convertToScreen(tv.convert(r, to: nil))) }
        let visible = tv.visibleRect.intersection(r).height >= r.height - 0.5
        return ["frame": JSON.rect(inRoot), "screen_frame": JSON.rect(screen), "fully_visible": visible]
    }

    /// The static description of the fixture written to layout.json.
    func layout() -> [String: Any] {
        let j = Journal.shared
        let wasSuppressed = j.suppressed
        j.suppressed = true
        defer { j.suppressed = wasSuppressed }
        var tabFrames: [String: NSRect] = [:]
        let selected = tabView.selectedTabViewItem
        for item in tabView.tabViewItems {
            tabView.selectTabViewItem(item)
            for c in Registry.shared.controls where c.tab == item.identifier as? String {
                tabFrames[c.id] = c.localFrame
            }
        }
        if let selected { tabView.selectTabViewItem(selected) }

        var controls: [[String: Any]] = []
        var menus: [[String: Any]] = []
        for c in Registry.shared.controls {
            if c.kind == "menu_item" {
                var m: [String: Any] = ["id": c.id, "behavior": c.behavior]
                if let e = c.extra?() {
                    m["path"] = e["path"]
                    m["key_equivalent"] = e["key_equivalent"]
                }
                menus.append(m)
                continue
            }
            var d: [String: Any] = ["id": c.id, "kind": c.kind, "role": c.role, "container": c.container,
                                    "frame": JSON.rect(tabFrames[c.id] ?? c.localFrame), "initial_value": c.initialValue,
                                    "behavior": c.behavior, "accessible": c.id != "canvas"]
            if let t = c.tab { d["tab"] = t }
            controls.append(d)
        }
        let cf = canvas.frame
        let canvasItems: [[String: Any]] = canvas.items.map { it in
            var d: [String: Any] = ["name": it.name, "kind": it.kind, "rect": JSON.rect(it.rect),
                                    "rect_in_window": JSON.rect(it.rect.offsetBy(dx: cf.minX, dy: cf.minY)),
                                    "color": it.color.hex]
            if let t = it.text { d["text"] = t }
            if let f = it.font { d["font"] = ["name": f.fontName, "size": JSON.num(f.pointSize)] }
            return d
        }
        let defaults = Config()
        return [
            "app": ["name": "CUTestApp", "bundle_id": bundleId, "version": appVersion, "protocol_version": protocolVersion],
            "coordinates": "Points. Each frame is relative to its container's content area, origin top-left, y down. Global = container content origin + frame.",
            "windows": [
                "main": ["title": "CU Test App", "ax_identifier": "main_window",
                         "default_content_origin": ["x": JSON.num(defaults.origin.x), "y": JSON.num(defaults.origin.y)],
                         "content_size": ["width": JSON.num(defaults.size.width), "height": JSON.num(defaults.size.height)]],
                "second": ["title": "Second Window", "ax_identifier": "second_window",
                           "content_offset_from_main": ["x": JSON.num(Self.secondOffset.x), "y": JSON.num(Self.secondOffset.y)],
                           "content_size": ["width": JSON.num(Self.secondSize.width), "height": JSON.num(Self.secondSize.height)]],
                "sheet": ["ax_identifier": "sheet_window", "attached_to": "main",
                          "content_size": ["width": JSON.num(Self.sheetSize.width), "height": JSON.num(Self.sheetSize.height)]],
                "popover": ["anchor": "open_popover_button", "behavior": "transient",
                            "content_size": ["width": JSON.num(Self.popoverSize.width), "height": JSON.num(Self.popoverSize.height)]],
                "alert": ["ax_identifier": "alert_window", "attached_to": "main", "message": "Test Alert",
                          "buttons": [["id": "alert_ok", "title": "OK", "result": "ok"],
                                      ["id": "alert_cancel", "title": "Cancel", "result": "cancel"],
                                      ["id": "alert_other", "title": "Other", "result": "other"]]],
            ],
            "controls": controls,
            "menus": menus,
            "canvas_items": canvasItems,
            "probe": ["idle_color": ProbeView.idle.hex,
                      "colors": zip(ProbeView.colorNames, ProbeView.colors).map { ["name": $0, "hex": $1.hex] }],
        ]
    }
}
