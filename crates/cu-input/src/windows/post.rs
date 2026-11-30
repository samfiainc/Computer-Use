//! Background delivery: post planned window messages ([`crate::win::post`]) to a target's
//! windows. See that module for what this can and cannot do.

use cu_core::{Error, Pid, Point, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, EnumWindows, GetAncestor, GetClassLongPtrW, GetGUIThreadInfo, GetWindow,
    GetWindowThreadProcessId, IsChild, IsWindow, IsWindowVisible, PostMessageW, CS_DBLCLKS, CWP_SKIPDISABLED,
    CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, GA_ROOT, GCL_STYLE, GUITHREADINFO, GW_OWNER,
};

use crate::win::coords::ScreenMap;
use crate::win::post::{dblclk_to_down, make_lparam, Lparam, MsgTarget, PostedMessage};

/// A `WindowId` on Windows is the window's `HWND` value.
pub fn hwnd_from_id(id: u32) -> HWND {
    HWND(id as usize as *mut _)
}

struct FindMain {
    pid: u32,
    found: HWND,
}

unsafe extern "system" fn find_main(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
    // SAFETY: `data` points at the FindMain owned by `main_window` for the enumeration's
    // duration, on this thread.
    let st = unsafe { &mut *(data.0 as *mut FindMain) };
    let mut pid = 0u32;
    // SAFETY: plain calls on a window handle from the enumeration.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null());
        if pid == st.pid && IsWindowVisible(hwnd).as_bool() && !owned {
            st.found = hwnd;
            return false.into();
        }
    }
    true.into()
}

/// The first visible, unowned top-level window of `pid` (z-order), if any.
pub fn main_window(pid: Pid) -> Option<HWND> {
    let mut st = FindMain { pid: u32::try_from(pid).ok()?, found: HWND::default() };
    // SAFETY: the callback only touches `st` through the pointer passed as lParam.
    unsafe {
        let _ = EnumWindows(Some(find_main), LPARAM(&mut st as *mut _ as isize));
    }
    (!st.found.0.is_null()).then_some(st.found)
}

fn alive(hwnd: HWND) -> bool {
    // SAFETY: plain call.
    !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// The window with keyboard focus in `top`'s thread if it belongs to `top`, else `top`.
fn focus_of(top: HWND) -> HWND {
    // SAFETY: plain calls; `info` is properly sized.
    unsafe {
        let tid = GetWindowThreadProcessId(top, None);
        let mut info =
            GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut info).is_ok() {
            let f = info.hwndFocus;
            if !f.0.is_null() && (f == top || IsChild(top, f).as_bool()) {
                return f;
            }
        }
    }
    top
}

/// The deepest visible, enabled child of `top` under physical screen point `p`.
fn child_at(top: HWND, p: (i32, i32)) -> HWND {
    let mut current = top;
    for _ in 0..32 {
        let mut pt = POINT { x: p.0, y: p.1 };
        // SAFETY: plain calls on live window handles; `pt` is a valid in/out point.
        let child = unsafe {
            let _ = ScreenToClient(current, &mut pt);
            ChildWindowFromPointEx(current, pt, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT)
        };
        if child.0.is_null() || child == current {
            break;
        }
        current = child;
    }
    current
}

fn client_lparam(hwnd: HWND, p: (i32, i32)) -> isize {
    let mut pt = POINT { x: p.0, y: p.1 };
    // SAFETY: valid window and point.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    make_lparam(pt.x, pt.y)
}

/// Post `msgs` to the windows of `top`. Fails with `PermissionDenied` when UIPI refuses
/// (access denied), `NotFound` when the window is gone.
pub fn post_all(top: HWND, msgs: &[PostedMessage], screen: &ScreenMap) -> Result<()> {
    if !alive(top) {
        return Err(Error::NotFound(format!(
            "background target window {:#x} no longer exists",
            top.0 as usize
        )));
    }
    // SAFETY: plain call.
    let root = unsafe { GetAncestor(top, GA_ROOT) };
    let root = if root.0.is_null() { top } else { root };
    for m in msgs {
        let physical = |p: Point| screen.to_physical(p);
        let hwnd = match m.to {
            MsgTarget::Focus => focus_of(root),
            MsgTarget::Under(p) => child_at(root, physical(p)),
        };
        let lparam = match m.lparam {
            Lparam::Value(v) => v,
            Lparam::Client(p) => client_lparam(hwnd, physical(p)),
            Lparam::Screen(p) => {
                let (x, y) = physical(p);
                make_lparam(x, y)
            }
        };
        let mut msg = m.msg;
        if dblclk_to_down(msg) != msg {
            // SAFETY: plain call on a live window.
            let style = unsafe { GetClassLongPtrW(hwnd, GCL_STYLE) } as u32;
            if style & CS_DBLCLKS.0 == 0 {
                msg = dblclk_to_down(msg);
            }
        }
        // SAFETY: posting to a window handle; the message carries only integers.
        if let Err(e) = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(m.wparam), LPARAM(lparam)) } {
            // ERROR_ACCESS_DENIED (5): UIPI.
            if e.code().0 as u32 == 0x8007_0005 {
                return Err(super::security::uipi_error(super::security::window_pid(hwnd)));
            }
            return Err(Error::platform(e.code().0, format!("PostMessageW({msg:#x}): {}", e.message())));
        }
    }
    Ok(())
}
