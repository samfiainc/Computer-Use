//! UI Automation tree-read speed matrix (Windows only; meant for the throwaway CI runner).
//!
//! ```text
//! cargo run --release -p cu-ax --example uia_speed            # every target, every strategy
//! cargo run --release -p cu-ax --example uia_speed -- --host  # just host the fixture window
//! ```
//!
//! Times one snapshot of several windows with this crate's backend and with raw UI Automation
//! strategies (cache-request shapes, views, element modes, client options) and plain Win32
//! enumeration, so each candidate speed-up is measured against the same windows:
//!
//! * a 600-button Win32 window owned by this process (another thread) and by a child process,
//! * Notepad, an Explorer folder window, the taskbar and an Edge page when the runner has them.
//!
//! It launches applications (Notepad, Explorer, Edge) and creates windows, so it must only run
//! on a disposable machine: it refuses to start unless `CU_LIVE_TESTS=1`. It never sends input.
//! Results go to stdout, to `uia_speed.md` next to the executable and, as a markdown table,
//! to `$GITHUB_STEP_SUMMARY` when that is set.

#[cfg(not(windows))]
fn main() {
    eprintln!("uia_speed runs on Windows only");
}

#[cfg(windows)]
fn main() {
    if std::env::var("CU_LIVE_TESTS").as_deref() != Ok("1") {
        eprintln!("uia_speed launches applications; it runs only with CU_LIVE_TESTS=1 (CI runners)");
        std::process::exit(2);
    }
    if std::env::args().any(|a| a == "--host") {
        speed::host();
    } else {
        speed::run();
    }
}

#[cfg(windows)]
mod speed {
    use std::fmt::Write as _;
    use std::io::{BufRead, Write as _};
    use std::time::{Duration, Instant};

    use cu_ax::uia::{property, ELEMENT_PROPERTIES, PROPERTY_NAMES};
    use cu_ax::{AxBackend, AxConfig};
    use cu_core::{Accessibility, TreeOptions, TreeTarget, WindowId};
    use windows::core::{w, Interface as _, BOOL, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// One measured configuration.
    struct Row {
        target: String,
        strategy: String,
        count: usize,
        best: Duration,
    }

    #[derive(Default)]
    struct Report {
        rows: Vec<Row>,
        notes: Vec<String>,
        /// Free-form markdown appended after the table.
        raw: String,
    }

    impl Report {
        fn add(&mut self, target: &str, strategy: &str, result: Option<(usize, Duration)>) {
            match result {
                Some((count, best)) => {
                    let per = per_element(best, count);
                    println!(
                        "{target:<28} {strategy:<44} {count:>6} el {:>10.2} ms {per:>8.1} us/el",
                        ms(best)
                    );
                    self.rows.push(Row { target: target.into(), strategy: strategy.into(), count, best });
                }
                None => {
                    println!("{target:<28} {strategy:<44} failed");
                    self.notes.push(format!("{target}: {strategy} failed"));
                }
            }
        }

        fn note(&mut self, line: String) {
            println!("{line}");
            self.notes.push(line);
        }

        fn markdown(&self, group: &str) -> String {
            let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
            let mut out = format!("### cu-ax UIA tree-read speed: {group} ({profile} build)\n\n");
            out.push_str(
                "| target | strategy | elements | best ms | µs/element |\n|---|---|---:|---:|---:|\n",
            );
            for r in &self.rows {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {:.2} | {:.1} |",
                    r.target,
                    r.strategy,
                    r.count,
                    ms(r.best),
                    per_element(r.best, r.count)
                );
            }
            if !self.notes.is_empty() {
                out.push('\n');
                for n in &self.notes {
                    let _ = writeln!(out, "- {n}");
                }
            }
            out.push_str(&self.raw);
            out.push('\n');
            out
        }
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    fn per_element(d: Duration, count: usize) -> f64 {
        d.as_secs_f64() * 1e6 / count.max(1) as f64
    }

    /// Best time of `f` over up to `n` runs (fewer when a run is slow), with the count it saw.
    /// Runs per configuration (the best is kept).
    const N: usize = 3;

    fn best(n: usize, mut f: impl FnMut() -> Option<usize>) -> Option<(usize, Duration)> {
        let budget = Instant::now() + Duration::from_secs(4);
        let mut out: Option<(usize, Duration)> = None;
        for i in 0..n {
            let started = Instant::now();
            let count = f()?;
            let took = started.elapsed();
            if out.is_none_or(|(_, b)| took < b) {
                out = Some((count, took));
            }
            if i >= 1 && Instant::now() > budget {
                break;
            }
        }
        out
    }

    // ---- the fixture window -------------------------------------------------------------

    unsafe extern "system" fn fixture_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_DESTROY {
            // SAFETY: called on the window's own thread.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        // SAFETY: default handling for everything else.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// The live tests' fixture: "Save", an edit, "Agree" and 600 buttons, pumped on a thread of
    /// its own. Returns the top-level window.
    fn fixture(zoo: bool) -> HWND {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: plain window creation and a message loop on this thread; every pointer
            // argument is a static wide string or a local.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap();
                let class = WNDCLASSW {
                    lpfnWndProc: Some(fixture_proc),
                    hInstance: instance.into(),
                    lpszClassName: w!("CuAxSpeed"),
                    ..Default::default()
                };
                RegisterClassW(&class);
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("CuAxSpeed"),
                    if zoo { w!("cu-ax zoo") } else { w!("cu-ax speed") },
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    40,
                    40,
                    1300,
                    950,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
                .unwrap();
                let make = |parent: HWND, class: PCWSTR, text: PCWSTR, style: u32, id: usize, x, y, w, h| {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        text,
                        WS_CHILD | WINDOW_STYLE(style),
                        x,
                        y,
                        w,
                        h,
                        Some(parent),
                        Some(HMENU(id as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .unwrap_or_default()
                };
                let shown = (WS_VISIBLE | WS_TABSTOP).0;
                let child = |class: PCWSTR, text: PCWSTR, style: i32, id: usize, x, y, w, h| {
                    make(hwnd, class, text, shown | style as u32, id, x, y, w, h)
                };
                if zoo {
                    // One of each classic control kind the Win32 fast path must reproduce.
                    let b = |s: i32| s;
                    child(w!("BUTTON"), w!("&Save"), b(BS_DEFPUSHBUTTON), 1, 10, 10, 100, 30);
                    child(w!("BUTTON"), w!("Push"), b(BS_PUSHBUTTON), 2, 120, 10, 100, 30);
                    child(
                        w!("BUTTON"),
                        w!("Off"),
                        b(BS_PUSHBUTTON) | WS_DISABLED.0 as i32,
                        3,
                        230,
                        10,
                        100,
                        30,
                    );
                    let check = child(w!("BUTTON"), w!("Agree"), b(BS_AUTOCHECKBOX), 4, 340, 10, 100, 30);
                    SendMessageW(check, BM_SETCHECK, Some(WPARAM(1)), None);
                    child(w!("BUTTON"), w!("Tri"), b(BS_AUTO3STATE), 5, 450, 10, 100, 30);
                    let radio = child(
                        w!("BUTTON"),
                        w!("One"),
                        b(BS_AUTORADIOBUTTON | WS_GROUP.0 as i32),
                        6,
                        10,
                        50,
                        100,
                        30,
                    );
                    SendMessageW(radio, BM_SETCHECK, Some(WPARAM(1)), None);
                    child(w!("BUTTON"), w!("Two"), b(BS_AUTORADIOBUTTON), 7, 120, 50, 100, 30);
                    child(w!("BUTTON"), w!("Group"), b(BS_GROUPBOX), 8, 230, 50, 200, 60);
                    child(w!("STATIC"), w!("Label:"), 0, 9, 10, 90, 100, 20);
                    child(w!("EDIT"), w!("hello"), ES_AUTOHSCROLL | WS_BORDER.0 as i32, 10, 10, 120, 150, 24);
                    child(w!("EDIT"), w!("secret"), ES_PASSWORD | WS_BORDER.0 as i32, 11, 170, 120, 150, 24);
                    child(w!("EDIT"), w!("fixed"), ES_READONLY | WS_BORDER.0 as i32, 12, 330, 120, 150, 24);
                    child(
                        w!("EDIT"),
                        w!("line one\r\nline two"),
                        ES_MULTILINE | ES_WANTRETURN | WS_VSCROLL.0 as i32 | WS_BORDER.0 as i32,
                        13,
                        10,
                        150,
                        200,
                        60,
                    );
                    let combo = child(w!("COMBOBOX"), w!(""), CBS_DROPDOWNLIST, 14, 220, 150, 150, 200);
                    for item in [w!("alpha"), w!("beta")] {
                        SendMessageW(combo, CB_ADDSTRING, None, Some(LPARAM(item.0 as isize)));
                    }
                    SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(0)), None);
                    let list =
                        child(w!("LISTBOX"), w!(""), LBS_NOTIFY | WS_BORDER.0 as i32, 15, 380, 150, 120, 80);
                    for item in [w!("first"), w!("second"), w!("third")] {
                        SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(item.0 as isize)));
                    }
                    make(hwnd, w!("BUTTON"), w!("Hidden"), BS_PUSHBUTTON as u32, 16, 10, 220, 100, 30);
                    child(w!("BUTTON"), w!("Far"), BS_PUSHBUTTON, 17, 5000, 10, 100, 30);
                    let panel = child(w!("CuAxSpeed"), w!("panel"), 0, 18, 10, 260, 300, 100);
                    make(panel, w!("BUTTON"), w!("Inner"), shown | BS_PUSHBUTTON as u32, 19, 10, 10, 100, 30);
                    make(panel, w!("STATIC"), w!("Inner label"), shown, 20, 120, 10, 100, 20);
                } else {
                    child(w!("BUTTON"), w!("Save"), BS_PUSHBUTTON, 1, 10, 10, 100, 30);
                    child(w!("EDIT"), w!(""), ES_AUTOHSCROLL | WS_BORDER.0 as i32, 2, 120, 10, 200, 30);
                    child(w!("BUTTON"), w!("Agree"), BS_AUTOCHECKBOX, 3, 330, 10, 120, 30);
                    for i in 0..600usize {
                        let (x, y) = (10 + (i % 30) as i32 * 42, 50 + (i / 30) as i32 * 42);
                        child(w!("BUTTON"), w!("B"), BS_PUSHBUTTON, 100 + i, x, y, 40, 40);
                    }
                }
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                tx.send(hwnd.0 as usize).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let hwnd = rx.recv_timeout(Duration::from_secs(10)).expect("fixture window");
        std::thread::sleep(Duration::from_millis(300));
        HWND(hwnd as *mut _)
    }

    /// `--host`: show the fixture, print its handle, live until stdin closes.
    pub fn host() {
        let hwnd = fixture(std::env::args().any(|a| a == "--zoo"));
        println!("CU_AX_HWND={}", hwnd.0 as usize);
        let _ = std::io::stdout().flush();
        let mut sink = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut sink);
    }

    // ---- raw UI Automation strategies ---------------------------------------------------

    struct Raw {
        automation: IUIAutomation,
        control_view: IUIAutomationCondition,
        raw_view: IUIAutomationCondition,
        true_condition: IUIAutomationCondition,
    }

    fn automation() -> windows::core::Result<IUIAutomation> {
        // SAFETY: COM is initialised (MTA) on this thread; documented client class.
        unsafe {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(two) = automation.cast::<IUIAutomation2>() {
                let _ = two.SetConnectionTimeout(10_000);
                let _ = two.SetTransactionTimeout(10_000);
            }
            Ok(automation)
        }
    }

    impl Raw {
        fn new(automation: IUIAutomation) -> windows::core::Result<Self> {
            // SAFETY: plain COM calls on a live interface.
            unsafe {
                Ok(Self {
                    control_view: automation.ControlViewCondition()?,
                    raw_view: automation.RawViewCondition()?,
                    true_condition: automation.CreateTrueCondition()?,
                    automation,
                })
            }
        }

        fn request(
            &self,
            properties: &[i32],
            scope: TreeScope,
            filter: &IUIAutomationCondition,
            mode: AutomationElementMode,
        ) -> windows::core::Result<IUIAutomationCacheRequest> {
            // SAFETY: plain COM calls on live interfaces.
            unsafe {
                let request = self.automation.CreateCacheRequest()?;
                for &p in properties {
                    request.AddProperty(UIA_PROPERTY_ID(p))?;
                }
                request.SetTreeScope(scope)?;
                request.SetTreeFilter(filter)?;
                request.SetAutomationElementMode(mode)?;
                Ok(request)
            }
        }

        /// `BuildUpdatedCache(Subtree)` on the window; counts the cached tree and reads every
        /// requested property of every element from the cache.
        fn subtree(
            &self,
            hwnd: HWND,
            request: &IUIAutomationCacheRequest,
            properties: &[i32],
        ) -> Option<usize> {
            // SAFETY: plain COM calls on live interfaces.
            unsafe {
                let window = self.automation.ElementFromHandle(hwnd).ok()?;
                let root = window.BuildUpdatedCache(request).ok()?;
                Some(touch_tree(&root, properties))
            }
        }

        /// `FindAllBuildCache(Subtree, condition)` with an element-scope request: a flat array.
        fn find_all(
            &self,
            hwnd: HWND,
            condition: &IUIAutomationCondition,
            request: &IUIAutomationCacheRequest,
            properties: &[i32],
        ) -> Option<usize> {
            // SAFETY: plain COM calls on live interfaces; indices are within the length.
            unsafe {
                let window = self.automation.ElementFromHandle(hwnd).ok()?;
                let found = window.FindAllBuildCache(TreeScope_Subtree, condition, request).ok()?;
                let n = found.Length().ok()?;
                for i in 0..n {
                    if let Ok(e) = found.GetElement(i) {
                        touch(&e, properties);
                    }
                }
                Some(n as usize + 1)
            }
        }
    }

    fn touch(element: &IUIAutomationElement, properties: &[i32]) {
        for &p in properties {
            // SAFETY: reads the in-process cache.
            let v = unsafe { element.GetCachedPropertyValue(UIA_PROPERTY_ID(p)) };
            std::hint::black_box(v.ok());
        }
    }

    fn touch_tree(element: &IUIAutomationElement, properties: &[i32]) -> usize {
        touch(element, properties);
        // SAFETY: plain COM calls on the cached array; indices are within its length.
        unsafe {
            let Ok(children) = element.GetCachedChildren() else { return 1 };
            let n = children.Length().unwrap_or(0);
            let mut count = 1;
            for i in 0..n {
                if let Ok(child) = children.GetElement(i) {
                    count += touch_tree(&child, properties);
                }
            }
            count
        }
    }

    // ---- plain Win32 ----------------------------------------------------------------------

    unsafe extern "system" fn read_child(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut usize` passed by `win32_children`, alive for the call.
        let count = unsafe { &mut *(data.0 as *mut usize) };
        let mut class = [0u16; 64];
        let mut text = [0u16; 256];
        let mut rect = RECT::default();
        // SAFETY: plain Win32 reads into locals.
        unsafe {
            let n = GetClassNameW(hwnd, &mut class);
            let t = GetWindowTextW(hwnd, &mut text);
            let _ = GetWindowRect(hwnd, &mut rect);
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            let visible = IsWindowVisible(hwnd).as_bool();
            let checked = if class[..n.max(0) as usize] == [66u16, 85, 84, 84, 79, 78] {
                SendMessageW(hwnd, BM_GETCHECK, None, None).0
            } else {
                0
            };
            std::hint::black_box((t, style, visible, checked, rect));
        }
        *count += 1;
        true.into()
    }

    /// Every descendant window with class, text, rectangle, style, visibility and (buttons)
    /// check state: what the MSAA proxy derives a classic control's properties from.
    fn win32_children(hwnd: HWND) -> Option<usize> {
        let mut count = 0usize;
        // SAFETY: the callback only touches `count` through the pointer, synchronously.
        unsafe {
            let _ = EnumChildWindows(Some(hwnd), Some(read_child), LPARAM(&mut count as *mut usize as isize));
        }
        Some(count + 1)
    }

    // ---- targets --------------------------------------------------------------------------

    struct Target {
        name: String,
        hwnd: HWND,
        win32: bool,
    }

    fn find_window(class: PCWSTR, wait: Duration) -> Option<HWND> {
        let until = Instant::now() + wait;
        loop {
            // SAFETY: plain Win32 call with a static wide string.
            if let Ok(h) = unsafe { FindWindowW(class, PCWSTR::null()) } {
                if !h.0.is_null() {
                    return Some(h);
                }
            }
            if Instant::now() > until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    struct TitleSearch {
        needle: Vec<u16>,
        found: Option<HWND>,
    }

    unsafe extern "system" fn match_title(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut TitleSearch` passed by `window_titled`.
        let search = unsafe { &mut *(data.0 as *mut TitleSearch) };
        let mut text = [0u16; 512];
        // SAFETY: plain Win32 reads into a local.
        let n = unsafe { GetWindowTextW(hwnd, &mut text) }.max(0) as usize;
        if unsafe { IsWindowVisible(hwnd) }.as_bool()
            && text[..n].windows(search.needle.len()).any(|w| w == search.needle)
        {
            search.found = Some(hwnd);
            return false.into();
        }
        true.into()
    }

    fn window_titled(needle: &str, wait: Duration) -> Option<HWND> {
        let until = Instant::now() + wait;
        loop {
            let mut search = TitleSearch { needle: needle.encode_utf16().collect(), found: None };
            // SAFETY: the callback only touches `search` through the pointer, synchronously.
            unsafe {
                let _ = EnumWindows(Some(match_title), LPARAM(&mut search as *mut TitleSearch as isize));
            }
            if search.found.is_some() || Instant::now() > until {
                return search.found;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    // ---- the run --------------------------------------------------------------------------

    const MINIMAL: &[i32] = &[
        property::RUNTIME_ID,
        property::CONTROL_TYPE,
        property::NAME,
        property::BOUNDING_RECTANGLE,
        property::IS_ENABLED,
        property::IS_OFFSCREEN,
    ];

    fn backend_read(hwnd: HWND, whole: bool) -> Option<(usize, Duration)> {
        backend_read_with(hwnd, whole, true)
    }

    fn backend_read_with(hwnd: HWND, whole: bool, win32: bool) -> Option<(usize, Duration)> {
        let backend = AxBackend::with_config(AxConfig { whole_subtree: Some(whole), ..Default::default() })
            .with_win32_controls(win32);
        let options = TreeOptions {
            target: TreeTarget::Window(WindowId(hwnd.0 as usize as u32)),
            visible_only: false,
            ..TreeOptions::default()
        };
        let _ = backend.tree(&options);
        best(N, || backend.tree(&options).ok().map(|t| t.root.count()))
    }

    /// A new backend's first snapshot of the window (nothing remembered).
    fn backend_first(hwnd: HWND) -> Option<(usize, Duration)> {
        let options = TreeOptions {
            target: TreeTarget::Window(WindowId(hwnd.0 as usize as u32)),
            visible_only: false,
            ..TreeOptions::default()
        };
        best(N, || {
            let backend =
                AxBackend::with_config(AxConfig { whole_subtree: Some(true), ..Default::default() });
            backend.tree(&options).ok().map(|t| t.root.count())
        })
    }

    fn measure(report: &mut Report, raw: &Raw, target: &Target) {
        let name = target.name.as_str();
        let hwnd = target.hwnd;
        report.add(name, "cu-ax backend, whole subtree", backend_read(hwnd, true));
        report.add(name, "cu-ax backend, level by level", backend_read(hwnd, false));
        report.add(
            name,
            "cu-ax backend, whole subtree, Win32 fast path off",
            backend_read_with(hwnd, true, false),
        );
        let full = ELEMENT_PROPERTIES;
        let none = AutomationElementMode_None;
        let fullm = AutomationElementMode_Full;
        let n = N;
        let shapes: &[(&str, &[i32], &IUIAutomationCondition, AutomationElementMode)] = &[
            ("raw: subtree, 32 props, control view", full, &raw.control_view, fullm),
            ("raw: subtree, 32 props, control view, mode None", full, &raw.control_view, none),
            ("raw: subtree, 6 props, control view", MINIMAL, &raw.control_view, fullm),
            ("raw: subtree, 6 props, mode None", MINIMAL, &raw.control_view, none),
            ("raw: subtree, 32 props, raw view", full, &raw.raw_view, fullm),
            ("raw: subtree, RuntimeId only, control view", &[property::RUNTIME_ID], &raw.control_view, fullm),
        ];
        for &(label, props, filter, mode) in shapes {
            let Ok(request) = raw.request(props, TreeScope_Subtree, filter, mode) else {
                report.add(name, label, None);
                continue;
            };
            report.add(name, label, best(n, || raw.subtree(hwnd, &request, props)));
        }
        if let Ok(request) = raw.request(full, TreeScope_Element, &raw.control_view, fullm) {
            report.add(
                name,
                "raw: FindAllBuildCache(Subtree, True), 32 props",
                best(n, || raw.find_all(hwnd, &raw.true_condition, &request, full)),
            );
        }
        // Server-side pruning: only on-screen elements.
        // SAFETY: plain COM calls on live interfaces.
        let onscreen = unsafe {
            raw.automation
                .CreatePropertyCondition(
                    UIA_IsOffscreenPropertyId,
                    &windows::Win32::System::Variant::VARIANT::from(false),
                )
                .and_then(|c| raw.automation.CreateAndCondition(&c, &raw.control_view))
        };
        if let Ok(onscreen) = onscreen {
            if let Ok(request) = raw.request(full, TreeScope_Subtree, &onscreen, fullm) {
                report.add(
                    name,
                    "raw: subtree, 32 props, IsOffscreen=false filter",
                    best(n, || raw.subtree(hwnd, &request, full)),
                );
            }
        }
        if target.win32 {
            report.add(
                name,
                "win32: EnumChildWindows + text/class/rect/style",
                best(n, || win32_children(hwnd)),
            );
        }
    }

    /// What each property adds to a whole-subtree read over RuntimeId + ControlType.
    fn properties(report: &mut Report, raw: &Raw, target: &Target) {
        let base = [property::RUNTIME_ID, property::CONTROL_TYPE];
        let read = |props: &[i32]| {
            let request =
                raw.request(props, TreeScope_Subtree, &raw.control_view, AutomationElementMode_Full).ok()?;
            best(2, || raw.subtree(target.hwnd, &request, props))
        };
        let Some((count, base_time)) = read(&base) else { return };
        let mut costs = Vec::new();
        for &p in ELEMENT_PROPERTIES {
            if base.contains(&p) {
                continue;
            }
            let props = [base[0], base[1], p];
            if let Some((_, t)) = read(&props) {
                let extra = t.as_secs_f64() - base_time.as_secs_f64();
                costs.push((extra * 1e6 / count.max(1) as f64, p));
            }
        }
        costs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let name_of = |p: i32| PROPERTY_NAMES.iter().find(|(id, _)| *id == p).map_or("?", |(_, n)| n);
        let line: Vec<String> = costs.iter().map(|(us, p)| format!("{}={us:.1}", name_of(*p))).collect();
        report.note(format!(
            "{}: base (RuntimeId+ControlType) {:.1} us/el over {count} el; marginal us/el per property: {}",
            target.name,
            per_element(base_time, count),
            line.join(", ")
        ));
    }

    fn client_costs(report: &mut Report) {
        let created = best(20, || {
            let a = automation().ok()?;
            let raw = Raw::new(a).ok()?;
            raw.request(ELEMENT_PROPERTIES, TreeScope_Subtree, &raw.control_view, AutomationElementMode_Full)
                .ok()?;
            Some(1)
        });
        if let Some((_, t)) = created {
            report.note(format!(
                "creating IUIAutomation + conditions + a 32-property cache request: {:.1} us",
                t.as_secs_f64() * 1e6
            ));
        }
    }

    fn spawn_host(zoo: bool) -> Option<(std::process::Child, HWND)> {
        let mut host = std::process::Command::new(std::env::current_exe().ok()?)
            .arg("--host")
            .args(zoo.then_some("--zoo"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        let stdout = host.stdout.take()?;
        let line = std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find(|l| l.starts_with("CU_AX_HWND="))?;
        let hwnd: usize = line["CU_AX_HWND=".len()..].trim().parse().ok()?;
        std::thread::sleep(Duration::from_millis(300));
        Some((host, HWND(hwnd as *mut _)))
    }

    /// What one invocation measures (`--only <group>`; everything without it).
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Group {
        All,
        /// The backend alone on the other-process fixture (a debug-versus-release comparison).
        Backend,
        /// Every strategy on both fixtures.
        Fixtures,
        /// Per-property marginal costs on the other-process fixture.
        Properties,
        /// Notepad, Explorer, the taskbar and Edge.
        Apps,
        /// Per-property marginal costs on Explorer and Edge.
        NativeProperties,
        /// The fixed costs of a snapshot besides the subtree read.
        Phases,
        /// The zoo of classic controls: every UIA property beside the Win32 view.
        Zoo,
        /// What a Win32 fast path would still ask UI Automation.
        NonClient,
    }

    fn group() -> Group {
        let args: Vec<String> = std::env::args().collect();
        let at = args.iter().position(|a| a == "--only");
        match at.and_then(|i| args.get(i + 1)).map(String::as_str) {
            Some("backend") => Group::Backend,
            Some("fixtures") => Group::Fixtures,
            Some("properties") => Group::Properties,
            Some("apps") => Group::Apps,
            Some("native-properties") => Group::NativeProperties,
            Some("phases") => Group::Phases,
            Some("zoo") => Group::Zoo,
            Some("nonclient") => Group::NonClient,
            _ => Group::All,
        }
    }

    pub fn run() {
        // SAFETY: joining the MTA on this thread for the life of the process.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let group = group();
        let mut report = Report::default();
        let Ok(raw) = automation().and_then(Raw::new) else {
            eprintln!("no UI Automation client");
            std::process::exit(1);
        };
        let wants = |g: Group| group == Group::All || group == g;
        if wants(Group::Fixtures) {
            client_costs(&mut report);
            let own = fixture(false);
            let target = Target { name: "600 buttons, this process".into(), hwnd: own, win32: true };
            measure(&mut report, &raw, &target);
        }
        let host = (wants(Group::Fixtures) || wants(Group::Backend) || wants(Group::Properties))
            .then(|| spawn_host(false))
            .flatten();
        if let Some((_, hwnd)) = &host {
            let target = Target { name: "600 buttons, other process".into(), hwnd: *hwnd, win32: true };
            if group == Group::Backend {
                report.add(&target.name, "cu-ax backend, whole subtree", backend_read(*hwnd, true));
                report.add(
                    &target.name,
                    "cu-ax backend, Win32 fast path off",
                    backend_read_with(*hwnd, true, false),
                );
            }
            if wants(Group::Fixtures) {
                measure(&mut report, &raw, &target);
                exclusions(&mut report, &raw, &target);
                tuned_client(&mut report, &target);
            }
            if wants(Group::Properties) {
                properties(&mut report, &raw, &target);
            }
        }
        if wants(Group::Apps) {
            apps(&mut report, &raw);
        }
        if wants(Group::NativeProperties) {
            native_properties(&mut report, &raw);
        }
        if wants(Group::Phases) {
            phases(&mut report, &raw);
        }
        if wants(Group::Zoo) {
            zoo(&mut report, &raw);
        }
        if wants(Group::NonClient) {
            nonclient(&mut report, &raw);
        }
        if let Some((mut host, _)) = host {
            drop(host.stdin.take());
            let _ = host.kill();
            let _ = host.wait();
        }
        for hwnd in OPENED.lock().map(|l| l.clone()).unwrap_or_default() {
            close(HWND(hwnd as *mut _));
        }
        let markdown = report.markdown(group_name(group));
        if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") {
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(path) {
                let _ = f.write_all(markdown.as_bytes());
            }
        }
        // Also next to the executable (`target/<profile>/examples/`), for the live test to show.
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_owned())) {
            let _ = std::fs::write(dir.join(format!("uia_speed-{}.md", group_name(group))), &markdown);
        }
        println!("\n{markdown}");
    }

    fn group_name(group: Group) -> &'static str {
        match group {
            Group::All => "all",
            Group::Backend => "backend",
            Group::Fixtures => "fixtures",
            Group::Properties => "properties",
            Group::Apps => "apps",
            Group::NativeProperties => "native-properties",
            Group::Phases => "phases",
            Group::Zoo => "zoo",
            Group::NonClient => "nonclient",
        }
    }

    /// Client options: no event coalescing, no connection recovery.
    fn tuned_client(report: &mut Report, target: &Target) {
        let Ok(six) = automation().and_then(|a| a.cast::<IUIAutomation6>()) else {
            report.note("IUIAutomation6: not available".into());
            return;
        };
        // SAFETY: plain COM calls on a live interface.
        unsafe {
            let _ = six.SetCoalesceEvents(CoalesceEventsOptions_Disabled);
            let _ = six.SetConnectionRecoveryBehavior(ConnectionRecoveryBehaviorOptions_Disabled);
        }
        let Ok(tuned) = six.cast::<IUIAutomation>().and_then(Raw::new) else { return };
        if let Ok(request) = tuned.request(
            ELEMENT_PROPERTIES,
            TreeScope_Subtree,
            &tuned.control_view,
            AutomationElementMode_Full,
        ) {
            report.add(
                &target.name,
                "raw: subtree, 32 props, coalescing + recovery off",
                best(N, || tuned.subtree(target.hwnd, &request, ELEMENT_PROPERTIES)),
            );
        }
    }

    /// Windows of applications this run opened, closed when it ends.
    static OPENED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

    fn opened(hwnd: Option<HWND>) -> Option<HWND> {
        if let (Some(h), Ok(mut list)) = (hwnd, OPENED.lock()) {
            list.push(h.0 as usize);
        }
        hwnd
    }

    /// Ask a window this run opened to close, so it does not cover later tests' windows.
    fn close(hwnd: HWND) {
        // SAFETY: posting a close request to a window; any handle value is accepted.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    fn notepad(launched: &mut Vec<std::process::Child>) -> Option<HWND> {
        if let Ok(child) = std::process::Command::new("notepad.exe").spawn() {
            launched.push(child);
        }
        opened(find_window(w!("Notepad"), Duration::from_secs(10)))
    }

    fn explorer() -> Option<HWND> {
        let _ = std::process::Command::new("explorer.exe").arg(r"C:\Windows").spawn();
        let hwnd = opened(find_window(w!("CabinetWClass"), Duration::from_secs(15)))?;
        std::thread::sleep(Duration::from_secs(2));
        Some(hwnd)
    }

    fn apps(report: &mut Report, raw: &Raw) {
        let mut launched = Vec::new();
        match notepad(&mut launched) {
            Some(hwnd) => measure(report, raw, &Target { name: "Notepad".into(), hwnd, win32: true }),
            None => report.note("Notepad: no window".into()),
        }
        match explorer() {
            Some(hwnd) => {
                measure(report, raw, &Target { name: "Explorer C:\\Windows".into(), hwnd, win32: false })
            }
            None => report.note("Explorer: no folder window".into()),
        }
        match find_window(w!("Shell_TrayWnd"), Duration::from_secs(1)) {
            Some(hwnd) => measure(report, raw, &Target { name: "taskbar".into(), hwnd, win32: false }),
            None => report.note("taskbar: none".into()),
        }
        match edge(report, &mut launched) {
            Some(hwnd) => {
                measure(report, raw, &Target { name: "Edge, 400-control page".into(), hwnd, win32: false })
            }
            None => report.note("Edge: no window".into()),
        }
        for mut child in launched {
            let _ = child.kill();
        }
    }

    /// Per-property marginal costs on native UIA providers (Explorer, Edge).
    fn native_properties(report: &mut Report, raw: &Raw) {
        let mut launched = Vec::new();
        if let Some(hwnd) = explorer() {
            properties(report, raw, &Target { name: "Explorer C:\\Windows".into(), hwnd, win32: false });
        }
        if let Some(hwnd) = edge(report, &mut launched) {
            properties(report, raw, &Target { name: "Edge, 400-control page".into(), hwnd, win32: false });
        }
        for mut child in launched {
            let _ = child.kill();
        }
    }

    /// Where a backend snapshot's time goes besides the subtree read itself.
    fn phases(report: &mut Report, raw: &Raw) {
        let mut launched = Vec::new();
        let mut targets = Vec::new();
        if let Some((host, hwnd)) = spawn_host(true) {
            targets.push(("zoo, other process".to_owned(), hwnd));
            launched.push(host);
        }
        if let Some(hwnd) = notepad(&mut launched) {
            targets.push(("Notepad".to_owned(), hwnd));
        }
        if let Some(hwnd) = edge(report, &mut launched) {
            targets.push(("Edge, 400-control page".to_owned(), hwnd));
        }
        // SAFETY: plain COM call.
        let Ok(root) = (unsafe { raw.automation.GetRootElement() }) else { return };
        let identity = [
            property::RUNTIME_ID,
            property::PROCESS_ID,
            property::CONTROL_TYPE,
            property::NATIVE_WINDOW_HANDLE,
        ];
        let Ok(identity_request) =
            raw.request(&identity, TreeScope_Element, &raw.control_view, AutomationElementMode_Full)
        else {
            return;
        };
        let Ok(element_request) =
            raw.request(ELEMENT_PROPERTIES, TreeScope_Element, &raw.control_view, AutomationElementMode_Full)
        else {
            return;
        };
        let Ok(subtree_request) =
            raw.request(ELEMENT_PROPERTIES, TreeScope_Subtree, &raw.control_view, AutomationElementMode_Full)
        else {
            return;
        };
        let Ok(rid_none) = raw.request(
            &[property::RUNTIME_ID],
            TreeScope_Element,
            &raw.true_condition,
            AutomationElementMode_None,
        ) else {
            return;
        };
        for (name, hwnd) in targets {
            let mut pid = 0u32;
            // SAFETY: out-pointer to a local.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            let variant = windows::Win32::System::Variant::VARIANT::from(pid as i32);
            // SAFETY (all closures): plain COM calls on live interfaces.
            let by_pid = unsafe { raw.automation.CreatePropertyCondition(UIA_ProcessIdPropertyId, &variant) };
            let Ok(by_pid) = by_pid else { continue };
            let Ok(pid_and_control) =
                (unsafe { raw.automation.CreateAndCondition(&by_pid, &raw.control_view) })
            else {
                continue;
            };
            report.add(
                &name,
                "phase: ElementFromHandleBuildCache, 32 props",
                best(N, || unsafe {
                    raw.automation.ElementFromHandleBuildCache(hwnd, &element_request).ok().map(|_| 1)
                }),
            );
            report.add(
                &name,
                "phase: desktop children of pid, control view (windows_of)",
                best(N, || unsafe {
                    let found = root
                        .FindAllBuildCache(TreeScope_Children, &pid_and_control, &identity_request)
                        .ok()?;
                    found.Length().ok().map(|n| n as usize)
                }),
            );
            report.add(
                &name,
                "phase: desktop children of pid, pid condition only",
                best(N, || unsafe {
                    let found =
                        root.FindAllBuildCache(TreeScope_Children, &by_pid, &identity_request).ok()?;
                    found.Length().ok().map(|n| n as usize)
                }),
            );
            report.add(
                &name,
                "phase: all desktop children, RuntimeId, mode None",
                best(N, || unsafe {
                    let found =
                        root.FindAllBuildCache(TreeScope_Children, &raw.true_condition, &rid_none).ok()?;
                    found.Length().ok().map(|n| n as usize)
                }),
            );
            report.add(
                &name,
                "phase: subtree read, 32 props",
                best(N, || raw.subtree(hwnd, &subtree_request, ELEMENT_PROPERTIES)),
            );
            report.add(&name, "phase: cu-ax backend, whole subtree", backend_read(hwnd, true));
            report.add(
                &name,
                "phase: cu-ax backend, Win32 fast path off",
                backend_read_with(hwnd, true, false),
            );
            report.add(&name, "phase: cu-ax backend, whole subtree, first snapshot", backend_first(hwnd));
        }
        for mut child in launched {
            let _ = child.kill();
        }
    }

    /// Exclusion conditions: does leaving HWND-backed classic controls out of a request avoid
    /// their cost (so a Win32 fast path could supply them)?
    fn exclusions(report: &mut Report, raw: &Raw, target: &Target) {
        // SAFETY (all): plain COM calls on live interfaces.
        let conditions = unsafe {
            let a = &raw.automation;
            let button = a.CreatePropertyCondition(
                UIA_ClassNamePropertyId,
                &windows::Win32::System::Variant::VARIANT::from("Button"),
            );
            let no_hwnd = a.CreatePropertyCondition(
                UIA_NativeWindowHandlePropertyId,
                &windows::Win32::System::Variant::VARIANT::from(0i32),
            );
            let not_button = button
                .and_then(|b| a.CreateNotCondition(&b))
                .and_then(|n| a.CreateAndCondition(&n, &raw.control_view));
            let no_hwnd = no_hwnd.and_then(|n| a.CreateAndCondition(&n, &raw.control_view));
            [
                ("raw: subtree, control view AND ClassName != Button", not_button),
                ("raw: subtree, control view AND NativeWindowHandle == 0", no_hwnd),
            ]
        };
        for (label, condition) in conditions {
            let Ok(condition) = condition else { continue };
            if let Ok(request) =
                raw.request(ELEMENT_PROPERTIES, TreeScope_Subtree, &condition, AutomationElementMode_Full)
            {
                report.add(
                    &target.name,
                    label,
                    best(N, || raw.subtree(target.hwnd, &request, ELEMENT_PROPERTIES)),
                );
            }
        }
        if let Ok(request) = raw.request(
            &[property::RUNTIME_ID],
            TreeScope_Children,
            &raw.control_view,
            AutomationElementMode_None,
        ) {
            report.add(
                &target.name,
                "raw: children only, RuntimeId, mode None",
                best(N, || raw.subtree(target.hwnd, &request, &[property::RUNTIME_ID])),
            );
        }
    }

    fn decode(v: &windows::Win32::System::Variant::VARIANT) -> String {
        use windows::Win32::System::Variant::{
            VT_ARRAY, VT_BOOL, VT_BSTR, VT_EMPTY, VT_I4, VT_R8, VT_UNKNOWN,
        };
        // SAFETY: each union field is read only when `vt` says it holds that type.
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            let vt = inner.vt;
            if vt == VT_BSTR {
                format!("{:?}", inner.Anonymous.bstrVal.to_string())
            } else if vt == VT_BOOL {
                (inner.Anonymous.boolVal.0 != 0).to_string()
            } else if vt == VT_I4 {
                inner.Anonymous.lVal.to_string()
            } else if vt == VT_R8 {
                inner.Anonymous.dblVal.to_string()
            } else if vt == VT_EMPTY {
                "empty".into()
            } else if vt == VT_UNKNOWN {
                "unknown(not supported)".into()
            } else if vt.0 & VT_ARRAY.0 != 0 {
                let a = inner.Anonymous.parray;
                match a.as_ref() {
                    Some(a) if a.cDims == 1 && !a.pvData.is_null() && (vt.0 & !VT_ARRAY.0) == VT_I4.0 => {
                        let s = std::slice::from_raw_parts(
                            a.pvData as *const i32,
                            a.rgsabound[0].cElements as usize,
                        );
                        format!("{s:?}")
                    }
                    Some(a) if a.cDims == 1 && !a.pvData.is_null() && (vt.0 & !VT_ARRAY.0) == VT_R8.0 => {
                        let s = std::slice::from_raw_parts(
                            a.pvData as *const f64,
                            a.rgsabound[0].cElements as usize,
                        );
                        format!("{s:?}")
                    }
                    _ => format!("array vt={:#x}", vt.0),
                }
            } else {
                format!("vt={}", vt.0)
            }
        }
    }

    fn dump_element(out: &mut String, element: &IUIAutomationElement, depth: usize) {
        let name_of = |p: i32| PROPERTY_NAMES.iter().find(|(id, _)| *id == p).map_or("?", |(_, n)| n);
        let mut fields = Vec::new();
        let mut hwnd = 0isize;
        for &p in ELEMENT_PROPERTIES {
            // SAFETY: reads the in-process cache.
            let v = unsafe { element.GetCachedPropertyValue(UIA_PROPERTY_ID(p)) };
            let text = v.map(|v| decode(&v)).unwrap_or_else(|e| format!("err {:#x}", e.code().0));
            if p == property::NATIVE_WINDOW_HANDLE {
                hwnd = text.parse().unwrap_or(0);
            }
            fields.push(format!("{}={text}", name_of(p)));
        }
        let mut win32 = String::new();
        if hwnd != 0 {
            let h = HWND(hwnd as *mut _);
            let mut class = [0u16; 128];
            let mut text = [0u16; 256];
            let mut rect = RECT::default();
            // SAFETY: plain Win32 reads into locals.
            unsafe {
                let n = GetClassNameW(h, &mut class).max(0) as usize;
                let t = GetWindowTextW(h, &mut text).max(0) as usize;
                let _ = GetWindowRect(h, &mut rect);
                win32 = format!(
                    " || win32 class={:?} text={:?} style={:#x} exstyle={:#x} id={} rect=({},{},{},{})",
                    String::from_utf16_lossy(&class[..n]),
                    String::from_utf16_lossy(&text[..t]),
                    GetWindowLongW(h, GWL_STYLE) as u32,
                    GetWindowLongW(h, GWL_EXSTYLE) as u32,
                    GetDlgCtrlID(h),
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom
                );
            }
        }
        let _ = writeln!(out, "{}- {}{win32}", "  ".repeat(depth), fields.join(" "));
        // SAFETY: plain COM calls on the cached array; indices are within its length.
        unsafe {
            if let Ok(children) = element.GetCachedChildren() {
                for i in 0..children.Length().unwrap_or(0) {
                    if let Ok(child) = children.GetElement(i) {
                        dump_element(out, &child, depth + 1);
                    }
                }
            }
        }
    }

    /// Every property UI Automation reports for the zoo's classic controls, beside what Win32
    /// says about each window: the reference a Win32 fast path must reproduce.
    fn zoo(report: &mut Report, raw: &Raw) {
        let Some((mut host, hwnd)) = spawn_host(true) else {
            report.note("zoo: no host".into());
            return;
        };
        let mut out = String::from("\n```text\n");
        if let Ok(request) =
            raw.request(ELEMENT_PROPERTIES, TreeScope_Subtree, &raw.control_view, AutomationElementMode_Full)
        {
            // SAFETY: plain COM calls on live interfaces.
            if let Ok(root) =
                unsafe { raw.automation.ElementFromHandle(hwnd).and_then(|w| w.BuildUpdatedCache(&request)) }
            {
                dump_element(&mut out, &root, 0);
            }
        }
        out.push_str("```\n");
        report.raw.push_str(&out);
        let target = Target { name: "zoo, other process".into(), hwnd, win32: true };
        report.add(&target.name, "cu-ax backend, whole subtree", backend_read(hwnd, true));
        report.add(
            &target.name,
            "win32: EnumChildWindows + text/class/rect/style",
            best(N, || win32_children(hwnd)),
        );
        drop(host.stdin.take());
        let _ = host.kill();
        let _ = host.wait();
    }

    /// What a Win32 fast path would still have to ask UI Automation: a window's non-client
    /// children (title bar, menu bar, scroll bars) through the control-view walker, starting
    /// from the last child, and the two `WM_GETOBJECT` probes that tell whether a window has a
    /// provider of its own.
    fn nonclient(report: &mut Report, raw: &Raw) {
        let mut launched = Vec::new();
        let mut targets = Vec::new();
        let mut hosts = Vec::new();
        for zoo in [false, true] {
            if let Some((host, hwnd)) = spawn_host(zoo) {
                targets.push((
                    if zoo { "zoo, other process" } else { "600 buttons, other process" }.to_owned(),
                    hwnd,
                ));
                hosts.push(host);
            }
        }
        if let Some(hwnd) = notepad(&mut launched) {
            targets.push(("Notepad".to_owned(), hwnd));
        }
        let Ok(request) =
            raw.request(ELEMENT_PROPERTIES, TreeScope_Subtree, &raw.control_view, AutomationElementMode_Full)
        else {
            return;
        };
        // SAFETY: plain COM call.
        let Ok(walker) = (unsafe { raw.automation.ControlViewWalker() }) else { return };
        for (name, hwnd) in &targets {
            let started = Instant::now();
            let mut chain = Vec::new();
            // SAFETY (block): plain COM calls on live interfaces.
            unsafe {
                if let Ok(window) = raw.automation.ElementFromHandle(*hwnd) {
                    let first = Instant::now();
                    let mut current = walker.GetLastChildElementBuildCache(&window, &request).ok();
                    chain.push(format!("last child in {:.2} ms", ms(first.elapsed())));
                    while let Some(e) = current.take() {
                        let ct = e.CachedControlType().map(|c| c.0).unwrap_or(0);
                        let aid = e.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default();
                        let nwh = e.CachedNativeWindowHandle().map(|h| h.0 as usize).unwrap_or(0);
                        let n = touch_tree(&e, &[]);
                        chain.push(format!("{ct}/{aid:?}/hwnd={nwh}/{n} el"));
                        if nwh != 0 || chain.len() > 8 {
                            break;
                        }
                        let step = Instant::now();
                        current = walker.GetPreviousSiblingElementBuildCache(&e, &request).ok();
                        chain.push(format!("prev in {:.2} ms", ms(step.elapsed())));
                    }
                }
            }
            report.note(format!(
                "{name}: non-client via walker in {:.2} ms: {}",
                ms(started.elapsed()),
                chain.join(" -> ")
            ));
            // The provider probes, on every child window.
            let mut children = Vec::new();
            // SAFETY: plain Win32 calls.
            unsafe {
                let mut child = GetWindow(*hwnd, GW_CHILD).unwrap_or_default();
                while !child.0.is_null() {
                    children.push(child);
                    child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                }
            }
            let mut nonzero = 0;
            let probes = best(N, || {
                for &child in &children {
                    for object in [-4isize, -25] {
                        let mut result = 0usize;
                        // SAFETY: a system message with no pointers, with a timeout.
                        unsafe {
                            SendMessageTimeoutW(
                                child,
                                WM_GETOBJECT,
                                WPARAM(0),
                                LPARAM(object),
                                SMTO_ABORTIFHUNG,
                                500,
                                Some(&mut result),
                            );
                        }
                        if result != 0 {
                            nonzero += 1;
                        }
                    }
                }
                Some(children.len())
            });
            report.add(name, "probe: WM_GETOBJECT client + UIA root, per child window", probes);
            if nonzero > 0 {
                report.note(format!("{name}: {nonzero} probe answers were non-zero"));
            }
        }
        // Notepad's tree, for the order of client and non-client children.
        if let Some((_, hwnd)) = targets.iter().find(|(n, _)| n == "Notepad") {
            let mut out = String::from("\nNotepad:\n```text\n");
            // SAFETY: plain COM calls on live interfaces.
            if let Ok(root) =
                unsafe { raw.automation.ElementFromHandle(*hwnd).and_then(|w| w.BuildUpdatedCache(&request)) }
            {
                dump_element(&mut out, &root, 0);
            }
            out.push_str("```\n");
            report.raw.push_str(&out);
        }
        for mut host in hosts {
            drop(host.stdin.take());
            let _ = host.kill();
            let _ = host.wait();
        }
        for mut child in launched {
            let _ = child.kill();
        }
    }

    fn edge(report: &mut Report, launched: &mut Vec<std::process::Child>) -> Option<HWND> {
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ];
        let Some(exe) = candidates.iter().find(|p| std::path::Path::new(p).exists()) else {
            report.note("Edge: not installed".into());
            return None;
        };
        if let Some(hwnd) = window_titled("cuaxspeed", Duration::ZERO) {
            return Some(hwnd);
        }
        let mut page = String::from("data:text/html,<title>cuaxspeed</title>");
        for i in 0..200 {
            let _ = write!(page, "<button>b{i}</button><a href='%23{i}'>l{i}</a> ");
        }
        let profile = std::env::temp_dir().join("cu-ax-speed-edge");
        let child = std::process::Command::new(exe)
            .args(["--no-first-run", "--no-default-browser-check", "--new-window"])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(page)
            .spawn();
        match child {
            Ok(c) => launched.push(c),
            Err(e) => {
                report.note(format!("Edge: launch failed: {e}"));
                return None;
            }
        }
        let hwnd = opened(window_titled("cuaxspeed", Duration::from_secs(30)))?;
        // Chromium builds its accessibility tree once a client asks: ask, then let it settle.
        let _ = backend_read(hwnd, true);
        std::thread::sleep(Duration::from_secs(3));
        Some(hwnd)
    }
}
