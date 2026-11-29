//! `run` scripts and the stdin session, through the built binary on the mock computer.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

use common::*;
use serde_json::{json, Value};

#[test]
fn script_file_in_every_step_form() {
    let dir = temp_dir("script");
    let script = write(
        &dir,
        "s.cu",
        r#"# a comment, then each step form
move 10 20
{"type": "click", "at": {"x": 1, "y": 2}, "id": "act"}
{"cmd": "key", "args": ["cmd+a"], "id": 3}
["type", "hi"]
tree --format compact
click-element 2
{"type": "set_value", "element": 1, "value": "via index"}
"#,
    );
    let v = mock_json(&["run", script.to_str().unwrap()]);
    let r = &v["result"];
    assert_eq!((r["total"].clone(), r["ran"].clone(), r["failed"].clone()), (json!(7), json!(7), json!(0)));
    let steps = r["steps"].as_array().unwrap();
    assert_eq!(steps[0]["id"], 1);
    assert_eq!(steps[1]["id"], "act");
    assert_eq!(steps[2]["id"], 3);
    assert!(events(&steps[1]).contains("MouseDown { at: Point { x: 1.0, y: 2.0 }"));
    assert_eq!(events(&steps[5]), "ElementAction { id: ElementId(\"mock:ok\"), action: \"AXPress\" }");
    assert_eq!(events(&steps[6]), "SetValue { id: ElementId(\"mock:field\"), value: \"via index\" }");

    // Text mode prints each step's text output.
    let o = mock(&["run", script.to_str().unwrap()]);
    assert_eq!(code(&o), 0);
    assert!(stdout(&o).contains("2\tbutton\tOK"), "{}", stdout(&o));

    // A JSON array script.
    let array = write(&dir, "s.json", r#"[{"type":"wait","ms":0}, "displays", ["apps"]]"#);
    assert_eq!(mock_json(&["run", array.to_str().unwrap()])["result"]["ran"], 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn script_failures_stop_unless_keep_going() {
    let dir = temp_dir("fail");
    let script = write(&dir, "f.cu", "move 1 1\nfind slider\nmove 2 2\n");
    let o = mock(&["--json", "run", script.to_str().unwrap()]);
    assert_eq!(code(&o), 3, "not_found from the failing step");
    let v = json_of(&o);
    assert_eq!(v["ok"], false);
    assert_eq!(v["result"]["ran"], 2);
    assert_eq!(v["result"]["steps"][1]["error"]["code"], "not_found");

    let o = mock(&["--json", "run", "--keep-going", script.to_str().unwrap()]);
    assert_eq!(code(&o), 3);
    let v = json_of(&o);
    assert_eq!((v["result"]["ran"].clone(), v["result"]["failed"].clone()), (json!(3), json!(1)));

    let o = mock(&["run", script.to_str().unwrap()]);
    assert_eq!(code(&o), 3);
    assert!(stderr(&o).contains("no element matches"), "{}", stderr(&o));

    let bad = write(&dir, "bad.cu", "move 1 1\ntype 'unterminated\n");
    let o = mock(&["run", bad.to_str().unwrap()]);
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("line 2"));
    let nested = write(&dir, "nested.cu", "run other.cu\n");
    assert_eq!(code(&mock(&["run", nested.to_str().unwrap()])), 2);
    let _ = std::fs::remove_dir_all(dir);
}

struct Session {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Session {
    fn start(extra: &[&str]) -> Session {
        let mut child = command()
            .arg("--mock")
            .args(extra)
            .arg("session")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Session { child, stdin, stdout }
    }

    /// Send one line and read exactly one answer: proves the process answers as it goes.
    fn ask(&mut self, line: &str) -> Value {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut answer = String::new();
        self.stdout.read_line(&mut answer).unwrap();
        serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer:?}"))
    }

    fn close(self) -> std::process::ExitStatus {
        drop(self.stdin);
        let mut child = self.child;
        child.wait().unwrap()
    }
}

#[test]
fn stdin_session_answers_each_step_and_keeps_state() {
    let mut s = Session::start(&[]);
    let v = s.ask("displays");
    assert_eq!(
        (v["ok"].clone(), v["id"].clone(), v["command"].clone()),
        (json!(true), json!(1), json!("displays"))
    );
    // Comments and blank lines are skipped without an answer.
    writeln!(s.stdin, "# nothing\n").unwrap();
    let v = s.ask(r#"{"cmd": "tree", "id": "t"}"#);
    assert_eq!(v["id"], "t");
    assert!(v["result"]["text"].as_str().unwrap().contains("[2] button \"OK\""));
    // Mark indices resolve against the session's last observation.
    let v = s.ask(r#"{"type": "press", "element": 2}"#);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(events(&v), "ElementAction { id: ElementId(\"mock:ok\"), action: \"AXPress\" }");
    // State persists in the backend too: the mock's field keeps its value between steps.
    s.ask("set-value textfield remembered");
    let v = s.ask("find textfield");
    assert_eq!(v["result"]["matches"][0]["label"], "Name");
    let v = s.ask(r#"["tree", "--format", "raw"]"#);
    let field = &v["result"]["root"]["children"][0]["children"][0];
    assert_eq!(field["value"], "remembered");
    // Errors are answers, not crashes.
    let v = s.ask("find slider");
    assert_eq!((v["ok"].clone(), v["error"]["code"].clone()), (json!(false), json!("not_found")));
    let v = s.ask("{oops");
    assert_eq!(v["error"]["code"], "invalid_argument");
    let v = s.ask("mcp");
    assert_eq!(v["error"]["code"], "invalid_argument");
    // Screenshots come back as base64 in the answer.
    let v = s.ask("screenshot --max-dim 16");
    assert!(v["result"]["base64"].as_str().unwrap().starts_with("iVBOR"));
    let v = s.ask("help click");
    assert!(v["result"]["help"].as_str().unwrap().contains("--double"));
    assert_eq!(s.ask("version")["result"]["name"], "cu");
    assert!(s.close().success());
}

#[test]
fn session_ends_on_exit() {
    let mut s = Session::start(&["--json"]);
    assert_eq!(s.ask("apps")["ok"], true);
    writeln!(s.stdin, "exit").unwrap();
    s.stdin.flush().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut s.stdout, &mut rest).unwrap();
    assert_eq!(rest, "", "nothing after exit");
    assert!(s.close().success());
}

#[test]
fn steps_settle_and_observe() {
    // Per step: flags on a command line, keys on an action object.
    let input = concat!(
        "click 1 2 --settle\n",
        "{\"type\":\"click\",\"at\":{\"x\":3,\"y\":4},\"observe\":\"tree\",\"id\":\"a\"}\n",
        "{\"type\":\"key\",\"chord\":\"return\",\"settle\":true}\n",
        "move 1 1\n",
    );
    let answers = session(&["session"], input);
    assert_eq!(answers.len(), 4);
    assert_eq!(answers[0]["result"]["settle"]["effect"], "no_change");
    assert_eq!(answers[1]["id"], "a");
    assert_eq!(answers[1]["result"]["observation"]["mode"], "tree");
    assert_eq!(answers[2]["result"]["changed"], false);
    assert!(answers[3]["result"].get("settle").is_none(), "{}", answers[3]);

    // Session-wide: `session --observe diff` applies to acting steps only, and a step can opt out.
    let input =
        "tree\nclick-element 2\nmove 1 1 --observe none\n{\"type\":\"wait\",\"ms\":0,\"observe\":\"none\"}\n";
    let answers = session(&["session", "--observe", "diff", "--settle-timeout", "1000"], input);
    assert!(answers[0]["result"].get("settle").is_none());
    assert_eq!(answers[1]["result"]["observation"]["mode"], "diff");
    assert_eq!(answers[1]["result"]["observation"]["empty"], true);
    assert!(answers[2]["result"].get("settle").is_none(), "{}", answers[2]);
    assert!(answers[3]["result"].get("settle").is_none(), "{}", answers[3]);

    // And in a script file.
    let dir = temp_dir("settle-script");
    let script = write(&dir, "s.cu", "click 340 415\ntype hello\n");
    let v = mock_json(&["run", script.to_str().unwrap(), "--settle"]);
    assert_eq!(v["result"]["steps"][0]["result"]["settle"]["nothing_changed"], true);
    assert_eq!(v["result"]["steps"][1]["result"]["settle"]["effect"], "no_change");
    let o = mock(&["run", script.to_str().unwrap(), "--settle"]);
    assert_eq!(stdout(&o).matches("nothing changed").count(), 2, "{}", stdout(&o));
    let _ = std::fs::remove_dir_all(dir);
}

/// Run `cu --mock <args>` with `input` on stdin and return one JSON answer per output line.
fn session(args: &[&str], input: &str) -> Vec<Value> {
    let mut child = command()
        .arg("--mock")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    BufReader::new(&out.stdout[..]).lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect()
}
