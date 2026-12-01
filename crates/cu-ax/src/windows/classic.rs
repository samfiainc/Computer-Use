//! Classic Win32 windows read without UI Automation (see [`crate::uia::classic`]).
//!
//! UI Automation reads a window's child windows through its HWND and MSAA proxies at about
//! 1.5 ms per child on a CI runner; a 600-button dialog takes 0.9 s. Most of that is the
//! proxies' bookkeeping, not facts Win32 cannot give directly. So for a window whose children
//! are plain child windows ([`container`]):
//!
//! * leaf controls that [`crate::uia::classic`] reproduces exactly (`Button`, `Static`,
//!   single-line `Edit`) are built from Win32 calls: a few cross-process messages each
//!   (two `WM_GETOBJECT` probes, `WM_GETTEXT`, `BM_GETCHECK` for check boxes and radio
//!   buttons), about 0.1 ms;
//! * self-contained system controls (list boxes, multi-line edits, list views…) are read by
//!   UI Automation, one round trip each, and nested classic windows the same way as their
//!   parent;
//! * the non-client elements UI Automation lists after the child windows (title bar, menu
//!   bar) are found by hit-testing their own rectangles, since asking a window for its last
//!   child makes UI Automation visit every child first.
//!
//! Anything this module is not sure about falls back to UI Automation, so the tree is the one
//! UI Automation would have produced.

use std::time::Duration;

use ::windows::core::Interface;
use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use ::windows::Win32::UI::Accessibility::{IAccessible, ObjectFromLresult, UiaRootObjectId};
use ::windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetDlgCtrlID, GetGUIThreadInfo, GetMenu, GetMenuBarInfo, GetTitleBarInfo,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, RealGetWindowClassW,
    SendMessageTimeoutW, WindowFromPoint, BM_GETCHECK, GA_ROOT, GUITHREADINFO, GWL_STYLE, GW_CHILD,
    GW_HWNDNEXT, GW_HWNDPREV, MENUBARINFO, OBJID_CLIENT, OBJID_MENU, SMTO_ABORTIFHUNG, TITLEBARINFO,
    WM_GETOBJECT, WM_GETTEXT, WM_GETTEXTLENGTH,
};
use cu_core::{Pid, Rect};

use crate::uia::classic::{self as model, Label, Leaf, LeafInfo};
use crate::uia::UiaProps;

/// What Win32 says about one window.
#[derive(Debug, Clone)]
pub struct Window {
    pub hwnd: HWND,
    pub class: String,
    pub real_class: String,
    pub style: u32,
}

impl Window {
    pub fn of(hwnd: HWND) -> Self {
        let mut class = [0u16; 256];
        let mut real = [0u16; 256];
        // SAFETY: plain Win32 reads into locals; any handle value is accepted.
        let (n, r, style) = unsafe {
            (
                GetClassNameW(hwnd, &mut class).max(0) as usize,
                RealGetWindowClassW(hwnd, &mut real) as usize,
                GetWindowLongW(hwnd, GWL_STYLE) as u32,
            )
        };
        Window {
            hwnd,
            class: String::from_utf16_lossy(&class[..n]),
            real_class: String::from_utf16_lossy(&real[..r.min(real.len())]),
            style,
        }
    }

    fn visible(&self) -> bool {
        self.style & model::WS_VISIBLE != 0
    }
}

/// A window's direct child windows in z-order (the order UI Automation lists them in).
pub fn children(hwnd: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    // SAFETY: plain Win32 navigation; a null result ends the list.
    unsafe {
        let mut child = GetWindow(hwnd, GW_CHILD).unwrap_or_default();
        while !child.0.is_null() {
            out.push(child);
            child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    out
}

fn has_children(hwnd: HWND) -> bool {
    // SAFETY: plain Win32 navigation.
    unsafe { GetWindow(hwnd, GW_CHILD) }.is_ok_and(|h| !h.0.is_null())
}

fn pid_of(hwnd: HWND) -> Pid {
    let mut pid = 0u32;
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid as Pid
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize, timeout: Duration) -> Option<usize> {
    let mut result = 0usize;
    let ms = timeout.as_millis().clamp(1, u128::from(u32::MAX)) as u32;
    // SAFETY: the messages sent here carry no pointers except `WM_GETTEXT`'s buffer, which
    // the caller keeps alive for the call (the system marshals it across processes).
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_ABORTIFHUNG,
            ms,
            Some(&mut result),
        )
    };
    (ok.0 != 0).then_some(result)
}

/// Whether a window answers accessibility requests itself (an MSAA server or a UI Automation
/// provider of its own), as UI Automation finds out: `Some(false)` means only the built-in
/// proxies serve it, `None` that it did not answer in time.
fn serves_itself(hwnd: HWND, timeout: Duration) -> Option<bool> {
    let client = send(hwnd, WM_GETOBJECT, 0, OBJID_CLIENT.0 as isize, timeout)?;
    if client != 0 {
        // Take the object the window handed out, or it stays alive in its process.
        let mut object = std::ptr::null_mut();
        // SAFETY: `client` is the window's `WM_GETOBJECT` answer, consumed exactly once.
        if unsafe { ObjectFromLresult(LRESULT(client as isize), &IAccessible::IID, WPARAM(0), &mut object) }
            .is_ok()
        {
            // SAFETY: an owned `IAccessible` reference from `ObjectFromLresult`.
            drop(unsafe { IAccessible::from_raw(object) });
        }
        return Some(true);
    }
    let provider = send(hwnd, WM_GETOBJECT, 0, UiaRootObjectId as isize, timeout)?;
    Some(provider != 0)
}

/// A window's text (`WM_GETTEXT`): one message for the usual short text, three for long text.
fn text(hwnd: HWND, timeout: Duration) -> Option<String> {
    let mut buffer = [0u16; 256];
    let copied = send(hwnd, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as isize, timeout)?;
    if copied + 1 < buffer.len() {
        return Some(String::from_utf16_lossy(&buffer[..copied]));
    }
    let len = send(hwnd, WM_GETTEXTLENGTH, 0, 0, timeout)?;
    if len > 1 << 20 {
        return None;
    }
    let mut buffer = vec![0u16; len + 1];
    let copied = send(hwnd, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as isize, timeout)?;
    Some(String::from_utf16_lossy(&buffer[..copied.min(len)]))
}

fn rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(Rect::new(
        f64::from(r.left),
        f64::from(r.top),
        f64::from(r.right - r.left),
        f64::from(r.bottom - r.top),
    ))
}

/// The window with the foreground thread's keyboard focus (what `HasKeyboardFocus` reports).
pub fn focus() -> isize {
    let mut info =
        GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: a properly sized GUITHREADINFO; thread 0 is the foreground thread.
    match unsafe { GetGUIThreadInfo(0, &mut info) } {
        Ok(()) => info.hwndFocus.0 as isize,
        Err(_) => 0,
    }
}

/// System control classes whose UI Automation children are not simply their child windows.
fn system_control(class: &str) -> bool {
    const EXACT: &[&str] = &[
        "Button",
        "Static",
        "Edit",
        "ComboBox",
        "ComboLBox",
        "ListBox",
        "ScrollBar",
        "MDIClient",
        "#32768",
        "#32769",
    ];
    const PREFIXES: &[&str] = &[
        "Sys",
        "msctls_",
        "RichEdit",
        "RICHEDIT",
        "ToolbarWindow32",
        "ReBarWindow32",
        "tooltips_class32",
        "NativeHWNDHost",
        "DirectUIHWND",
        "Chrome_",
        "Windows.UI.",
        "HwndWrapper",
        "WindowsForms",
    ];
    EXACT.contains(&class) || PREFIXES.iter().any(|p| class.starts_with(p))
}

/// The non-client elements of a top-level window that UI Automation lists after its child
/// windows, in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonClient {
    /// A title bar (and with it the system menu and caption buttons).
    pub title_bar: bool,
    /// A menu bar.
    pub menu_bar: bool,
}

/// System control classes whose UI Automation subtree is their own window's: read through
/// UI Automation with one round trip each when they are children of a classic window.
fn self_contained(class: &str) -> bool {
    const CLASSES: &[&str] = &[
        "Button",
        "Static",
        "Edit",
        "ComboBox",
        "ListBox",
        "ScrollBar",
        "msctls_statusbar32",
        "msctls_progress32",
        "msctls_trackbar32",
        "msctls_updown32",
        "SysListView32",
        "SysTreeView32",
        "SysTabControl32",
        "SysHeader32",
        "SysLink",
        "SysDateTimePick32",
        "SysMonthCal32",
        "SysIPAddress32",
        "ToolbarWindow32",
        "RichEdit20W",
        "RICHEDIT50W",
    ];
    CLASSES.contains(&class)
}

/// How a classic window's children are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildPlan {
    /// Built from Win32 (if [`leaf`] agrees; else read through UI Automation).
    Leaf,
    /// A system control, read whole through UI Automation.
    System,
    /// A nested classic window, listed the same way.
    Nested,
}

/// The plan for one visible child window, from Win32 styles and classes alone, or `None`
/// when the child makes its parent unsuitable (an application-defined window that is not a
/// classic container itself: it may host UI Automation fragments of its own).
pub fn child_plan(child: &Window, timeout: Duration, depth: u32) -> Option<ChildPlan> {
    if model::leaf_kind(&child.class, &child.real_class, child.style).is_some() && !has_children(child.hwnd) {
        return Some(ChildPlan::Leaf);
    }
    if child.class == child.real_class && self_contained(&child.class) {
        return Some(ChildPlan::System);
    }
    (depth < 4 && container_at(child, false, timeout, depth + 1).is_some()).then_some(ChildPlan::Nested)
}

/// Whether a window's UI Automation children can be listed from its child windows, and
/// which non-client elements follow them. It must be an application-defined (or dialog)
/// class served only by the built-in proxies, without scroll bars; a child window also
/// without caption or system menu (it then has no non-client elements), a top-level window
/// visible, not minimised, with a full caption whose title bar (and menu bar) can be
/// hit-tested. Every visible child must be a classic leaf, a self-contained system control or
/// such a window itself, and there must be enough leaves to repay the extra round trips (one
/// per other child, two per non-client part): otherwise one UI Automation subtree read is
/// faster.
pub fn container(window: &Window, top_level: bool, timeout: Duration) -> Option<NonClient> {
    container_at(window, top_level, timeout, 0)
}

/// [`container`] for a child window, judged as part of its parent's read.
pub fn nested(window: &Window, timeout: Duration) -> Option<NonClient> {
    container_at(window, false, timeout, 1)
}

fn container_at(window: &Window, top_level: bool, timeout: Duration, depth: u32) -> Option<NonClient> {
    let style = window.style;
    if !window.visible()
        || system_control(&window.class)
        || system_control(&window.real_class)
        || style & (model::WS_VSCROLL | model::WS_HSCROLL) != 0
    {
        return None;
    }
    let non_client = if top_level {
        // SAFETY: plain Win32 reads.
        let (iconic, menu) = unsafe { (IsIconic(window.hwnd).as_bool(), !GetMenu(window.hwnd).0.is_null()) };
        if iconic || style & model::WS_CAPTION != model::WS_CAPTION {
            return None;
        }
        title_bar_point(window.hwnd)?;
        if menu {
            menu_bar_point(window.hwnd)?;
        }
        NonClient { title_bar: true, menu_bar: menu }
    } else {
        if style & (model::WS_CAPTION | model::WS_SYSMENU) != 0 {
            return None;
        }
        NonClient { title_bar: false, menu_bar: false }
    };
    let (mut leaves, mut others) = (0usize, 0usize);
    for child in children(window.hwnd) {
        let child = Window::of(child);
        if !child.visible() {
            continue;
        }
        match child_plan(&child, timeout, depth)? {
            ChildPlan::Leaf => leaves += 1,
            ChildPlan::System | ChildPlan::Nested => others += 1,
        }
    }
    let round_trips = 1 + others + 2 * (usize::from(non_client.title_bar) + usize::from(non_client.menu_bar));
    // Nested windows are judged as part of their parent's read, which already pays for them.
    if leaves == 0 || (depth == 0 && (leaves < 8 || leaves < 2 * round_trips)) {
        return None;
    }
    match serves_itself(window.hwnd, timeout) {
        Some(false) => Some(non_client),
        _ => None,
    }
}

/// A leaf control's properties, or `None` when it is not one this module reproduces (or it
/// did not answer in time): UI Automation then reads it.
pub fn leaf(window: &Window, pid: Pid, focus: isize, timeout: Duration) -> Option<UiaProps> {
    let kind = model::leaf_kind(&window.class, &window.real_class, window.style)?;
    if has_children(window.hwnd) || pid_of(window.hwnd) != pid {
        return None;
    }
    let label_text;
    let label = match kind {
        Leaf::Edit { .. } => {
            // SAFETY: plain Win32 navigation.
            let previous = unsafe { GetWindow(window.hwnd, GW_HWNDPREV) }.ok().filter(|h| !h.0.is_null())?;
            let previous = Window::of(previous);
            match model::leaf_kind(&previous.class, &previous.real_class, previous.style)? {
                Leaf::Text { prefix } if previous.visible() => {
                    label_text = text(previous.hwnd, timeout)?;
                    Some(Label::Static { text: &label_text, prefix })
                }
                Leaf::Edit { .. } => Some(Label::NotALabel),
                _ => return None,
            }
        }
        _ => None,
    };
    if serves_itself(window.hwnd, timeout)? {
        return None;
    }
    let check =
        if kind.needs_check() { Some(send(window.hwnd, BM_GETCHECK, 0, 0, timeout)? as i32) } else { None };
    let text = text(window.hwnd, timeout)?;
    let info = LeafInfo {
        text: &text,
        // SAFETY: plain Win32 read.
        id: unsafe { GetDlgCtrlID(window.hwnd) },
        rect: rect(window.hwnd)?,
        style: window.style,
        focused: window.hwnd.0 as isize == focus,
        check,
        label,
    };
    model::leaf_props(kind, &info)
}

/// The point to hit-test for a top-level window's title bar, if that point shows the window.
pub fn title_bar_point(hwnd: HWND) -> Option<POINT> {
    let mut info = TITLEBARINFO { cbSize: std::mem::size_of::<TITLEBARINFO>() as u32, ..Default::default() };
    // SAFETY: a properly sized TITLEBARINFO.
    unsafe { GetTitleBarInfo(hwnd, &mut info) }.ok()?;
    shows(hwnd, info.rcTitleBar)
}

/// The point to hit-test for a top-level window's menu bar (its first item), if that point
/// shows the window.
pub fn menu_bar_point(hwnd: HWND) -> Option<POINT> {
    let mut info = MENUBARINFO { cbSize: std::mem::size_of::<MENUBARINFO>() as u32, ..Default::default() };
    // SAFETY: a properly sized MENUBARINFO.
    unsafe { GetMenuBarInfo(hwnd, OBJID_MENU, 1, &mut info) }.ok()?;
    shows(hwnd, info.rcBar)
}

fn shows(hwnd: HWND, r: RECT) -> Option<POINT> {
    if r.right - r.left < 4 || r.bottom - r.top < 4 {
        return None;
    }
    let point = POINT { x: r.left + (r.right - r.left) / 2, y: r.top + (r.bottom - r.top) / 2 };
    // SAFETY: plain Win32 hit-test and navigation.
    let root = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
    (root == hwnd).then_some(point)
}
