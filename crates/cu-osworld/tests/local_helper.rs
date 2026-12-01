#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use cu_osworld::guest::{Guest, HELPER_SOURCE};
use serde_json::{json, Value};

#[test]
fn serve_mode_keeps_running_after_operation_errors() {
    let python = std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .args(["-u", "-c", HELPER_SOURCE, "--serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("python3 is required to test the embedded helper");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    for _ in 0..2 {
        writeln!(stdin, "{{\"ops\":[{{\"op\":\"does_not_exist\"}}]}}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply[0]["kind"], "invalid_argument");
    }
    assert!(child.try_wait().unwrap().is_none());
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn serve_mode_keeps_python_stdout_noise_off_the_protocol() {
    let source = HELPER_SOURCE.replace(
        "if __name__ == \"__main__\":",
        "OPS[\"noisy_test\"] = lambda op: print(\"library noise\")\n\nif __name__ == \"__main__\":",
    );
    let python = std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .args(["-u", "-c", &source, "--serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("python3 is required to test the embedded helper");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{{\"ops\":[{{\"op\":\"noisy_test\"}}]}}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!([{"ok": true, "result": null}]));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn local_ping_does_not_require_input_or_accessibility_packages() {
    let source = HELPER_SOURCE.replace(
        "if __name__ == \"__main__\":",
        r#"LOCAL_SERVE = True
os.environ["DISPLAY"] = ":test"
xdisplay = lambda: type("D", (), {"screen": lambda self: type("S", (), {"width_in_pixels": 640, "height_in_pixels": 480})()})()
if __name__ == "__main__":"#,
    );
    let mut child = Command::new(std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into()))
        .args(["-u", "-c", &source, "--serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("configured Python is required to test the embedded helper");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{{\"ops\":[{{\"op\":\"ping\"}}]}}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply[0]["ok"], true);
    assert_eq!(reply[0]["result"]["width"], 640);
    assert_eq!(reply[0]["result"]["height"], 480);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn local_input_safety_uses_failsafe_and_releases_only_our_held_inputs() {
    let mut setup = r###"
import types
LOCAL_SERVE = True
class FakePyAutoGUI:
    def __init__(self): self.calls = []
    def keyDown(self, key): self.calls.append(("keyDown", key))
    def keyUp(self, key): self.calls.append(("keyUp", key, self.FAILSAFE))
    def mouseDown(self, *args, **kwargs): self.calls.append(("mouseDown", kwargs.get("button")))
    def mouseUp(self, *args, **kwargs): self.calls.append(("mouseUp", kwargs.get("button"), self.FAILSAFE))
fake_pag = FakePyAutoGUI()
fake_pag.__path__ = []
fake_pag.FAILSAFE = None
fake_pag.PAUSE = None
sys.modules["pyautogui"] = fake_pag
x11 = types.ModuleType("pyautogui._pyautogui_x11")
x11.keyboardMapping = {"a": 38}
fake_pag._pyautogui_x11 = x11
sys.modules["pyautogui._pyautogui_x11"] = x11
xdisplay = lambda: (_ for _ in ()).throw(AssertionError("release_all queried global X state"))
list_windows = lambda: []
os.kill = lambda *args: (_ for _ in ()).throw(AssertionError("local quit signalled a process"))
def test_local_safety(op):
    p = pag()
    run_event(["key_down", "a", []])
    run_event(["down", 1, 2, "left", []])
    run_event(["release_all"])
    errors = []
    for pid in (4242, 0):
        try: op_quit({"pid": pid})
        except OpError as e: errors.append(e.kind)
    return {"failsafe": p.FAILSAFE, "pause": p.PAUSE, "calls": p.calls,
            "held_keys": sorted(_held_keys), "held_buttons": sorted(_held_buttons), "quit_errors": errors}
OPS["test_local_safety"] = test_local_safety
"###
    .to_owned();
    setup.push_str("\nif __name__ == \"__main__\":");
    let marker = "if __name__ == \"__main__\":";
    let main_guard = HELPER_SOURCE.rfind(marker).expect("helper has a final main guard");
    let source =
        format!("{}{}{}", &HELPER_SOURCE[..main_guard], setup, &HELPER_SOURCE[main_guard + marker.len()..]);
    let python = std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .args(["-u", "-c", &source, "--serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{{\"ops\":[{{\"op\":\"test_local_safety\"}}]}}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let result = &serde_json::from_str::<Value>(&line).unwrap()[0]["result"];
    assert_eq!(result["failsafe"], true);
    assert_eq!(result["pause"], 0);
    assert_eq!(
        result["calls"],
        json!([["keyDown", "a"], ["mouseDown", "left"], ["mouseUp", "left", false], ["keyUp", "a", false]])
    );
    assert_eq!(result["failsafe"], true, "failsafe is restored after release cleanup");
    assert_eq!(result["held_keys"], json!([]));
    assert_eq!(result["held_buttons"], json!([]));
    assert_eq!(result["quit_errors"], json!(["not_found", "invalid_argument"]));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn local_guest_reuses_one_helper_for_concurrent_calls() {
    let guest = match Guest::local() {
        Ok(guest) => Arc::new(guest),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("DISPLAY")
                    || message.contains("dependencies")
                    || message.contains("python3"),
                "unexpected local startup error: {message}"
            );
            return;
        }
    };
    assert!(guest.is_local());

    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..4)
            .map(|_| {
                let guest = guest.clone();
                scope.spawn(move || guest.call_one(json!({ "op": "ping" })).unwrap()["pid"].as_u64().unwrap())
            })
            .collect();
        let pids: Vec<_> = calls.into_iter().map(|call| call.join().unwrap()).collect();
        assert!(pids.iter().all(|pid| *pid == pids[0]));
    });
}
