//! An in-process AppKit window used as a real accessibility target by the `inprocess` test, the
//! `snapshot` bench and the `fixture_probe` example.
//!
//! The window is fully transparent, ignores the mouse, is ordered to the back and never becomes
//! key; the process uses the accessory activation policy and is never activated. Nothing here
//! touches another application.
#![allow(dead_code)] // each user of this module exercises a different part of it

use std::cell::Cell;
use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSMenu, NSMenuItem,
    NSPopover, NSPopoverBehavior, NSScrollView, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTextField, NSView, NSViewController, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRunLoop};
use objc2_foundation::{NSInteger, NSObjectProtocol, NSPoint, NSRect, NSRectEdge, NSSize, NSString};

pub const TITLE: &str = "cu-ax fixture";
pub const SHEET_TITLE: &str = "cu-ax sheet";

/// What to put in the fixture window besides the basic controls.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layout {
    /// Small static texts laid out in a grid inside the window ("label 0", "label 1", …).
    pub labels: usize,
    /// Rows of a two-column table in a scroll view (0 = no table). Row `i` reads
    /// "row i" / "value i".
    pub table_rows: usize,
    /// Static texts ("scrolled 0", …) stacked in a scroll view 200 points high, so all but a
    /// dozen are clipped. A second, nested scroll view inside it holds "nested 0" … "nested 59".
    pub scrolled_labels: usize,
    /// Install a main menu: "File" (New, Open, Close) and "Edit" (Copy, Paste).
    pub menu: bool,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; this class adds no ivars that need
    // dropping and is only used on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CuAxFixtureRows"]
    #[ivars = Cell<isize>]
    struct Rows;

    unsafe impl NSObjectProtocol for Rows {}

    unsafe impl NSTableViewDataSource for Rows {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> NSInteger {
            self.ivars().get()
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn object_value(
            &self,
            _table: &NSTableView,
            column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<AnyObject>> {
            let name = column.map_or_else(String::new, |c| c.identifier().to_string());
            Some(Retained::into_super(Retained::into_super(NSString::from_str(&format!("{name} {row}")))))
        }
    }
);

impl Rows {
    fn new(mtm: MainThreadMarker, count: isize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(count));
        // SAFETY: plain `-[NSObject init]` on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

extern "C" {
    /// Public AppKit API: tell assistive clients that something about `element` changed.
    fn NSAccessibilityPostNotification(element: &AnyObject, notification: &NSString);

    /// AppKit's own constructor for the `AXUIElementRef` of an object in this process (+1).
    /// Private, but all it is used for here is reaching the fixture window when the
    /// application element does not list it (AppKit lists no windows while the screen is
    /// locked or the displays are asleep).
    fn NSAccessibilityCreateAXUIElementRef(object: &AnyObject) -> *const c_void;
}

/// The fixture window; closed when dropped.
pub struct Fixture {
    mtm: MainThreadMarker,
    pub window: Retained<NSWindow>,
    /// The window's `CGWindowID`.
    pub window_number: u32,
    pub ok: Retained<NSButton>,
    pub field: Retained<NSTextField>,
    pub table: Option<Retained<NSTableView>>,
    rows: Option<Retained<Rows>>,
    sheet: Option<Retained<NSWindow>>,
    popover: Option<Retained<NSPopover>>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn label(mtm: MainThreadMarker, text: &str, frame: NSRect) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFrame(frame);
    label
}

/// Let the main run loop turn for a moment (layout, notification delivery).
pub fn pump(seconds: f64) {
    // SAFETY: the mode constant is an immutable framework global.
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, seconds, false);
}

fn transparent_window(mtm: MainThreadMarker, frame: NSRect, title: &str) -> Retained<NSWindow> {
    // SAFETY: standard NSWindow designated initialiser on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: we keep our own strong reference, so AppKit must not release on close.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
    window.setAlphaValue(0.0);
    window.setIgnoresMouseEvents(true);
    window
}

impl Fixture {
    /// Build an 800x600 window at (200, 200) holding an "OK" button, an "Enable" checkbox, a
    /// text field containing "hello", a label placed far outside the window ("far away"), and
    /// `labels` small static texts ("label 0", "label 1", …).
    pub fn build(mtm: MainThreadMarker, labels: usize) -> Self {
        Self::build_with(mtm, Layout { labels, ..Layout::default() })
    }

    /// Like [`build`](Self::build), plus whatever else `layout` asks for.
    pub fn build_with(mtm: MainThreadMarker, layout: Layout) -> Self {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        // AppKit only starts answering accessibility requests once launching has finished.
        app.finishLaunching();

        let window = transparent_window(mtm, rect(200.0, 200.0, 800.0, 600.0), TITLE);
        let content = window.contentView().expect("content view");

        // SAFETY (both factory calls): no target and no action, on the main thread.
        let ok =
            unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str("OK"), None, None, mtm) };
        ok.setFrame(rect(20.0, 20.0, 100.0, 30.0));
        let checkbox = unsafe {
            NSButton::checkboxWithTitle_target_action(&NSString::from_str("Enable"), None, None, mtm)
        };
        checkbox.setFrame(rect(140.0, 20.0, 120.0, 30.0));
        let field = NSTextField::textFieldWithString(&NSString::from_str("hello"), mtm);
        field.setFrame(rect(280.0, 20.0, 200.0, 24.0));
        let far_away = label(mtm, "far away", rect(5000.0, 5000.0, 80.0, 16.0));
        for view in [&**ok as &NSView, &**checkbox, &**field, &**far_away] {
            content.addSubview(view);
        }
        for i in 0..layout.labels {
            let frame = rect(10.0 + (i % 30) as f64 * 26.0, 70.0 + (i / 30) as f64 * 10.0, 25.0, 9.0);
            content.addSubview(&label(mtm, &format!("label {i}"), frame));
        }

        let mut table = None;
        let mut rows = None;
        if layout.table_rows > 0 {
            let source = Rows::new(mtm, layout.table_rows as isize);
            let view = NSTableView::initWithFrame(NSTableView::alloc(mtm), rect(0.0, 0.0, 300.0, 200.0));
            for name in ["row", "value"] {
                let column =
                    NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str(name));
                column.setWidth(140.0);
                view.addTableColumn(&column);
            }
            // SAFETY: the data source implements the two required methods and is kept alive
            // by the fixture for as long as the table.
            unsafe { view.setDataSource(Some(ProtocolObject::from_ref(&*source))) };
            let scroll =
                NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(20.0, 360.0, 300.0, 200.0));
            scroll.setHasVerticalScroller(true);
            scroll.setDocumentView(Some(&view));
            content.addSubview(&scroll);
            view.reloadData();
            table = Some(view);
            rows = Some(source);
        }

        if layout.scrolled_labels > 0 {
            let height = (layout.scrolled_labels as f64 * 16.0).max(400.0) + 220.0;
            let document = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 280.0, height));
            // The document is not flipped, so the scroll view opens on its bottom 200 points:
            // the first half-dozen labels sit there, above the nested scroll view (4..104).
            for i in 0..layout.scrolled_labels {
                let frame = rect(4.0, 110.0 + i as f64 * 16.0, 200.0, 15.0);
                document.addSubview(&label(mtm, &format!("scrolled {i}"), frame));
            }
            // A scroll view inside the scroll view, itself showing only part of its content.
            let inner_document =
                NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 180.0, 60.0 * 16.0));
            for i in 0..60 {
                let frame = rect(4.0, i as f64 * 16.0, 150.0, 15.0);
                inner_document.addSubview(&label(mtm, &format!("nested {i}"), frame));
            }
            let inner = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(4.0, 4.0, 200.0, 100.0));
            inner.setHasVerticalScroller(true);
            inner.setDocumentView(Some(&inner_document));
            document.addSubview(&inner);

            let scroll =
                NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(400.0, 360.0, 300.0, 200.0));
            scroll.setHasVerticalScroller(true);
            scroll.setDocumentView(Some(&document));
            content.addSubview(&scroll);
        }

        if layout.menu {
            let bar = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Main"));
            for (title, items) in [("File", &["New", "Open", "Close"][..]), ("Edit", &["Copy", "Paste"][..])]
            {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
                for item in items {
                    menu.addItem(&menu_item(mtm, item));
                }
                let holder = menu_item(mtm, title);
                holder.setSubmenu(Some(&menu));
                bar.addItem(&holder);
            }
            app.setMainMenu(Some(&bar));
        }

        window.orderBack(None);
        pump(0.05);
        let window_number = window.windowNumber() as u32;
        Self { mtm, window, window_number, ok, field, table, rows, sheet: None, popover: None }
    }

    /// A retained `AXUIElementRef` for the fixture window, straight from AppKit. The caller
    /// owns the reference (the tests simply leak it).
    pub fn window_element(&self) -> *const c_void {
        // SAFETY: the window is a live AppKit object on the main thread.
        unsafe { NSAccessibilityCreateAXUIElementRef(&self.window) }
    }

    /// Rename an item of the "Edit" menu installed by [`Layout::menu`]. Returns whether the
    /// item was found. AppKit posts no accessibility notification for this; see
    /// [`post_notification`](Self::post_notification).
    pub fn rename_edit_item(&self, from: &str, to: &str) -> bool {
        let app = NSApplication::sharedApplication(self.mtm);
        let item = app
            .mainMenu()
            .and_then(|bar| bar.itemWithTitle(&NSString::from_str("Edit")))
            .and_then(|edit| edit.submenu())
            .and_then(|menu| menu.itemWithTitle(&NSString::from_str(from)));
        match item {
            Some(item) => {
                item.setTitle(&NSString::from_str(to));
                true
            }
            None => false,
        }
    }

    /// Post an accessibility notification the way an application does (the public
    /// `NSAccessibilityPostNotification`): about the application itself (`None`), the menu bar
    /// (`Some("")`) or the menu with that title, as installed by [`Layout::menu`]. Returns
    /// whether the target exists.
    pub fn post_notification(&self, menu: Option<&str>, notification: &str) -> bool {
        let app = NSApplication::sharedApplication(self.mtm);
        let name = NSString::from_str(notification);
        let target = match menu {
            None => {
                // SAFETY: the application object is a live accessibility element.
                unsafe { NSAccessibilityPostNotification(&app, &name) };
                return true;
            }
            Some("") => app.mainMenu(),
            Some(title) => app
                .mainMenu()
                .and_then(|bar| bar.itemWithTitle(&NSString::from_str(title)))
                .and_then(|item| item.submenu()),
        };
        match target {
            Some(menu) => {
                // SAFETY: a live NSMenu, which AppKit maps to its AXMenuBar / AXMenu element.
                unsafe { NSAccessibilityPostNotification(&menu, &name) };
                true
            }
            None => false,
        }
    }

    /// Change the number of rows the table's data source reports and reload the table.
    pub fn set_table_rows(&self, count: usize) {
        if let (Some(rows), Some(table)) = (&self.rows, &self.table) {
            rows.ivars().set(count as isize);
            table.reloadData();
        }
    }

    /// Add a static text to the window's content view.
    pub fn add_label(&self, text: &str, x: f64, y: f64) -> Retained<NSTextField> {
        let label = label(self.mtm, text, rect(x, y, 120.0, 16.0));
        self.window.contentView().expect("content view").addSubview(&label);
        label
    }

    /// Attach a transparent sheet (wider than it needs to be, holding a "Sheet OK" button) to
    /// the window.
    pub fn show_sheet(&mut self) {
        let sheet = transparent_window(self.mtm, rect(0.0, 0.0, 500.0, 160.0), SHEET_TITLE);
        // SAFETY: no target and no action, on the main thread.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str("Sheet OK"), None, None, self.mtm)
        };
        button.setFrame(rect(20.0, 20.0, 120.0, 30.0));
        sheet.contentView().expect("content view").addSubview(&button);
        self.window.beginSheet_completionHandler(&sheet, None);
        sheet.setAlphaValue(0.0);
        self.sheet = Some(sheet);
        pump(0.6);
    }

    pub fn end_sheet(&mut self) {
        if let Some(sheet) = self.sheet.take() {
            self.window.endSheet(&sheet);
            sheet.orderOut(None);
            pump(0.6);
        }
    }

    /// Show a popover holding a "Popover OK" button beside the OK button. The popover's window
    /// is made transparent as soon as it exists.
    pub fn show_popover(&mut self) {
        let controller = NSViewController::new(self.mtm);
        let view = NSView::initWithFrame(NSView::alloc(self.mtm), rect(0.0, 0.0, 200.0, 80.0));
        // SAFETY: no target and no action, on the main thread.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str("Popover OK"), None, None, self.mtm)
        };
        button.setFrame(rect(20.0, 20.0, 140.0, 30.0));
        view.addSubview(&button);
        controller.setView(&view);
        let popover = NSPopover::new(self.mtm);
        popover.setContentViewController(Some(&controller));
        popover.setContentSize(NSSize::new(200.0, 80.0));
        popover.setAnimates(false);
        popover.setBehavior(NSPopoverBehavior::ApplicationDefined);
        popover.showRelativeToRect_ofView_preferredEdge(self.ok.bounds(), &self.ok, NSRectEdge::MaxX);
        if let Some(window) = view.window() {
            window.setAlphaValue(0.0);
            window.setIgnoresMouseEvents(true);
        }
        self.popover = Some(popover);
        pump(0.2);
    }

    pub fn close_popover(&mut self) {
        if let Some(popover) = self.popover.take() {
            popover.close();
            pump(0.2);
        }
    }
}

fn menu_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
    // SAFETY: no action selector; the key equivalent is an empty string.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.close_popover();
        self.end_sheet();
        self.window.orderOut(None);
        self.window.close();
    }
}
