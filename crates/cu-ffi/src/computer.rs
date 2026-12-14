//! The computer handle: constructors for each backend, version queries and mock controls.

use std::ffi::c_char;

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Backend, Modifiers, MouseButton, Result, TextRegion, Tree};
use serde_json::{json, Value};

use crate::error::{cu_status_t, guard, invalid};
use crate::memory::{
    borrow, check_out, destroy, handle_out, impl_handle, init_out, json_out, opt_str_arg, parse_json, str_arg,
};
use crate::screen::cu_frame_t;

/// Version of this C ABI. Bumped only when an existing function, struct or constant changes
/// incompatibly; additions keep the number. Compare with `cu_abi_version()` at load time.
pub const CU_ABI_VERSION: u32 = 1;

/// Which backend a computer handle drives: one of the `CU_BACKEND_*` values.
pub type cu_backend_kind_t = u32;
/// The real machine, in-process.
pub const CU_BACKEND_SYSTEM: cu_backend_kind_t = 0;
/// An in-memory fake computer that records input instead of sending it.
pub const CU_BACKEND_MOCK: cu_backend_kind_t = 1;
/// A `cu-daemon` process reached over a local socket or TCP.
pub const CU_BACKEND_DAEMON: cu_backend_kind_t = 2;

pub(crate) struct Computer {
    pub(crate) backend: Backend,
    pub(crate) kind: cu_backend_kind_t,
    mock: Option<MockComputer>,
    #[cfg(any(unix, windows))]
    pub(crate) daemon: Option<std::sync::Arc<cu_daemon::Client>>,
}

impl Computer {
    fn mock(&self) -> Result<&MockComputer> {
        self.mock.as_ref().ok_or_else(|| invalid("this computer is not a mock backend"))
    }
}

/// A computer to observe and control. Created by `cu_computer_create_*`, released with
/// `cu_computer_destroy`.
///
/// Thread-safety: fully thread-safe. Any number of threads may call any function on the same
/// handle at once; the only rule is that `cu_computer_destroy` must not run while another
/// call on that handle is in progress. Frames, trees and other objects obtained from a
/// computer own their data and may outlive it.
pub struct cu_computer_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_computer_t, Computer, 0x4355_434f);

/// Borrow the computer behind a handle.
///
/// # Safety
/// `computer` must be NULL or a live `cu_computer_t`.
pub(crate) unsafe fn computer<'a>(computer: *const cu_computer_t) -> Result<&'a Computer> {
    // SAFETY: forwarded contract.
    unsafe { borrow(computer) }
}

#[cfg(feature = "system")]
fn system_backend() -> Result<Backend> {
    computer_use::system_backend()
}

#[cfg(not(feature = "system"))]
fn system_backend() -> Result<Backend> {
    Err(cu_core::Error::Unsupported("built without the `system` feature; no real backend".into()))
}

/// The ABI version this library was built with (`CU_ABI_VERSION` of its header).
///
/// Thread-safe; never fails. A mismatch with the `CU_ABI_VERSION` you compiled against means
/// the header and the library are from incompatible releases.
#[no_mangle]
pub extern "C" fn cu_abi_version() -> u32 {
    CU_ABI_VERSION
}

/// The library's semantic version, e.g. `"0.1.0"`.
///
/// Ownership: static string; never free it. Thread-safe; never fails.
#[no_mangle]
pub extern "C" fn cu_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

/// Create a computer backed by the real machine (macOS only).
///
/// Cheap: starts no capture stream and shows no permission dialog. Missing permissions surface
/// later as `CU_ERR_PERMISSION_DENIED` from the calls that need them. Returns
/// `CU_ERR_UNSUPPORTED` on other platforms or when the library was built without the `system`
/// feature.
///
/// Ownership: on success `*out` receives a new handle the caller must pass to
/// `cu_computer_destroy`; on failure `*out` is NULL. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_create_system(out: *mut *mut cu_computer_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer.
        unsafe { init_out(out, "out") }?;
        let backend = system_backend()?;
        let value = Computer {
            backend,
            kind: CU_BACKEND_SYSTEM,
            mock: None,
            #[cfg(any(unix, windows))]
            daemon: None,
        };
        // SAFETY: `out` was checked above.
        unsafe { handle_out(out, value) }
    })
}

/// Create a fake computer: one 1280x800 @2x display, one app ("MockApp") with a window
/// holding a text field and an OK button. Input is recorded, not sent anywhere; inspect it
/// with `cu_mock_take_events_json`. Use it to test your integration without touching a machine.
///
/// Ownership: `*out` receives a new handle for `cu_computer_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_create_mock(out: *mut *mut cu_computer_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer.
        unsafe { init_out(out, "out") }?;
        let mock = MockComputer::new();
        let value = Computer {
            backend: mock.backend(),
            kind: CU_BACKEND_MOCK,
            mock: Some(mock),
            #[cfg(any(unix, windows))]
            daemon: None,
        };
        // SAFETY: `out` was checked above.
        unsafe { handle_out(out, value) }
    })
}

#[cfg(any(unix, windows))]
fn daemon_computer(client: cu_daemon::Client) -> Computer {
    let client = std::sync::Arc::new(client);
    Computer { backend: client.backend(), kind: CU_BACKEND_DAEMON, mock: None, daemon: Some(client) }
}

/// Connect to a running `cu-daemon` over its Unix socket and drive the machine through it.
///
/// `socket_path` is UTF-8; NULL selects the default path (the `CU_DAEMON_SOCKET` environment
/// variable, else the per-user default). Frames arrive through shared memory where possible.
/// Fails with `CU_ERR_IO` when no daemon is listening, `CU_ERR_UNSUPPORTED` off Unix.
///
/// Ownership: `socket_path` is borrowed for the call. `*out` receives a new handle for
/// `cu_computer_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_create_daemon(
    socket_path: *const c_char,
    out: *mut *mut cu_computer_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer / a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let path = unsafe { opt_str_arg(socket_path, "socket_path") }?;
        #[cfg(any(unix, windows))]
        {
            let client = match path {
                Some(path) => cu_daemon::Client::connect(path)?,
                None => cu_daemon::Client::connect_default()?,
            };
            // SAFETY: `out` was checked above.
            unsafe { handle_out(out, daemon_computer(client)) }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(cu_core::Error::Unsupported(
                "the daemon client needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
            ))
        }
    })
}

/// Connect to a `cu-daemon` that has its TCP listener enabled.
///
/// `address` is `"ip:port"` (e.g. `"127.0.0.1:7878"`); `token` is the daemon's access token.
///
/// Ownership: both strings are borrowed for the call. `*out` receives a new handle for
/// `cu_computer_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_create_daemon_tcp(
    address: *const c_char,
    token: *const c_char,
    out: *mut *mut cu_computer_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or valid storage / NUL-terminated strings.
        unsafe { init_out(out, "out") }?;
        let address = unsafe { str_arg(address, "address") }?;
        let token = unsafe { str_arg(token, "token") }?;
        #[cfg(any(unix, windows))]
        {
            let addr: std::net::SocketAddr =
                address.parse().map_err(|e| invalid(format!("`address` {address:?} is not ip:port: {e}")))?;
            let client = cu_daemon::Client::connect_tcp(addr, token)?;
            // SAFETY: `out` was checked above.
            unsafe { handle_out(out, daemon_computer(client)) }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (address, token);
            Err(cu_core::Error::Unsupported(
                "the daemon client needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
            ))
        }
    })
}

/// Destroy a computer handle. NULL is ignored.
///
/// Keys or buttons you pressed with `cu_key_down` / `cu_mouse_down` and never released are not
/// released for you: call `cu_release_all` first if that may be the case.
/// Ownership: consumes the handle; using it afterwards is undefined behaviour. Must not race
/// with any other call on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_destroy(computer: *mut cu_computer_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(computer) }
}

/// Which backend `computer` drives (`CU_BACKEND_*`), written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_kind(
    computer: *const cu_computer_t,
    out: *mut cu_backend_kind_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let c = unsafe { self::computer(computer) }?;
        unsafe { out.write(c.kind) };
        Ok(())
    })
}

/// Whether text recognition is available on `computer`, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_computer_has_ocr(computer: *const cu_computer_t, out: *mut bool) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let c = unsafe { self::computer(computer) }?;
        unsafe { out.write(c.backend.ocr.is_some()) };
        Ok(())
    })
}

fn button_name(b: MouseButton) -> Value {
    match b {
        MouseButton::Left => json!("left"),
        MouseButton::Right => json!("right"),
        MouseButton::Middle => json!("middle"),
        MouseButton::Other(n) => json!(n),
    }
}

fn modifiers_json(m: Modifiers) -> Value {
    serde_json::to_value(m).unwrap_or(Value::Null)
}

/// The flat JSON shape `cu_mock_take_events_json` has always produced. `InputEvent` now
/// derives `Serialize`, but as `{"event":..,"data":..}`, which is not this published shape, so
/// the conversion stays; `cu_mock_events_json` exposes the serde form.
pub(crate) fn event_json(event: &InputEvent) -> Value {
    match event {
        InputEvent::MouseMove(p) => json!({"type": "mouse_move", "x": p.x, "y": p.y}),
        InputEvent::MouseDown { at, button, click_count, modifiers } => json!({
            "type": "mouse_down", "x": at.x, "y": at.y, "button": button_name(*button),
            "click_count": click_count, "modifiers": modifiers_json(*modifiers),
        }),
        InputEvent::MouseUp { at, button, click_count, modifiers } => json!({
            "type": "mouse_up", "x": at.x, "y": at.y, "button": button_name(*button),
            "click_count": click_count, "modifiers": modifiers_json(*modifiers),
        }),
        InputEvent::MouseDrag { to, button } => {
            json!({"type": "mouse_drag", "x": to.x, "y": to.y, "button": button_name(*button)})
        }
        InputEvent::Scroll { at, dx, dy } => json!({"type": "scroll", "at": at, "dx": dx, "dy": dy}),
        InputEvent::KeyDown { key, modifiers } => {
            json!({"type": "key_down", "key": key, "modifiers": modifiers_json(*modifiers)})
        }
        InputEvent::KeyUp { key, modifiers } => {
            json!({"type": "key_up", "key": key, "modifiers": modifiers_json(*modifiers)})
        }
        InputEvent::TypeText(text) => json!({"type": "type_text", "text": text}),
        InputEvent::ElementAction { id, action } => {
            json!({"type": "element_action", "element": id, "action": action})
        }
        InputEvent::SetValue { id, value } => json!({"type": "set_value", "element": id, "value": value}),
        InputEvent::Focus(id) => json!({"type": "focus", "element": id}),
        InputEvent::Launch(app) => json!({"type": "launch", "app": app}),
        InputEvent::Activate(pid) => json!({"type": "activate", "pid": pid}),
        InputEvent::Quit(pid) => json!({"type": "quit", "pid": pid}),
        InputEvent::FocusWindow(id) => json!({"type": "focus_window", "window": id}),
        InputEvent::Open(target) => json!({"type": "open", "target": target}),
        _ => json!({ "type": "unknown" }),
    }
}

/// Mock only: number of input events recorded so far, written to `*out`.
///
/// Returns `CU_ERR_INVALID_ARGUMENT` if `computer` is not a mock. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_event_count(computer: *const cu_computer_t, out: *mut usize) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let mock = unsafe { self::computer(computer) }?.mock()?;
        unsafe { out.write(mock.events().len()) };
        Ok(())
    })
}

/// Mock only: remove and return every recorded input event, oldest first, as a JSON array of
/// objects such as `{"type":"mouse_down","x":10.0,"y":20.0,"button":"left","click_count":1,
/// "modifiers":{}}` or `{"type":"type_text","text":"hi"}`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_take_events_json(
    computer: *const cu_computer_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let mock = unsafe { self::computer(computer) }?.mock()?;
        let events: Vec<Value> = mock.take_events().iter().map(event_json).collect();
        unsafe { json_out(out, &events) }
    })
}

/// Mock only: discard every recorded input event (cheaper than `cu_mock_take_events_json`
/// when the events are not needed). Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_clear_events(computer: *const cu_computer_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle.
        unsafe { self::computer(computer) }?.mock()?.clear_events();
        Ok(())
    })
}

/// Mock only: the recorded input events in their canonical shape — exactly the serde form of
/// `cu_core::mock::InputEvent`, which the Python and Node bindings also expose and the
/// conformance vectors compare: `[{"event":"mouse_move","data":{"x":10.0,"y":20.0}},
/// {"event":"mouse_down","data":{"at":{"x":10.0,"y":20.0},"button":"left","click_count":1,
/// "modifiers":{}}},{"event":"type_text","data":"hi"}]`. With `take` non-zero the events are
/// removed as well. (`cu_mock_take_events_json` keeps its older flat shape.)
///
/// `take` is a flag byte: 0 is false, any other value is true (a C `bool` converts as usual).
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_events_json(
    computer: *const cu_computer_t,
    take: u8,
    out: *mut *mut c_char,
) -> cu_status_t {
    let take = take != 0;
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let mock = unsafe { self::computer(computer) }?.mock()?;
        let events = if take { mock.take_events() } else { mock.events() };
        unsafe { json_out(out, &cu_bridge::canonical_events(&events)) }
    })
}

/// Mock only: how many times `cu_release_all` (or a `release_all` from any other path) has
/// run on this computer, written to `*out`. Kept apart from the event log so exact
/// event-sequence checks are not disturbed by cleanup calls. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_release_all_count(
    computer: *const cu_computer_t,
    out: *mut u64,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let count = unsafe { self::computer(computer) }?.mock()?.release_all_count();
        unsafe { out.write(count) };
        Ok(())
    })
}

/// Mock only: simulate the Accessibility permission being granted (`trusted` non-zero) or
/// revoked (0), to exercise `CU_ERR_PERMISSION_DENIED` handling. `trusted` is a flag byte: any
/// non-zero value is true (a C `bool` converts as usual). Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_set_trusted(computer: *const cu_computer_t, trusted: u8) -> cu_status_t {
    let trusted = trusted != 0;
    guard(|| {
        // SAFETY: the caller passes a live handle.
        unsafe { self::computer(computer) }?.mock()?.set_trusted(trusted);
        Ok(())
    })
}

/// Mock only: replace the accessibility tree with `tree_json`, in the format `cu_tree_json`
/// produces (`{"pid":1,"app_name":"App","root":{"id":"e1","role":"AXWindow","children":[...]}}`).
///
/// Ownership: `tree_json` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_set_tree_json(
    computer: *const cu_computer_t,
    tree_json: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let mock = unsafe { self::computer(computer) }?.mock()?;
        let tree: Tree = parse_json(unsafe { str_arg(tree_json, "tree_json") }?, "tree_json")?;
        mock.set_tree(tree);
        Ok(())
    })
}

/// Mock only: replace what OCR "finds" with `regions_json`, an array of
/// `{"text":"OK","bounds":{"x":0,"y":0,"width":10,"height":10},"confidence":1.0}`.
///
/// Ownership: `regions_json` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_set_text_json(
    computer: *const cu_computer_t,
    regions_json: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let mock = unsafe { self::computer(computer) }?.mock()?;
        let regions: Vec<TextRegion> =
            parse_json(unsafe { str_arg(regions_json, "regions_json") }?, "regions_json")?;
        mock.set_text(regions);
        Ok(())
    })
}

/// Mock only: make every later capture return the pixels of `frame`.
///
/// Ownership: `frame` is borrowed; the mock shares its pixel buffer, so the handle can be
/// destroyed right after the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mock_set_frame(
    computer: *const cu_computer_t,
    frame: *const cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes live handles.
        let mock = unsafe { self::computer(computer) }?.mock()?;
        mock.set_frame(unsafe { borrow(frame) }?.clone());
        Ok(())
    })
}
