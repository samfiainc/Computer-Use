//! The optional layers and frontends — safety, recording, daemon, MCP, agent — over the mock.

// Which of these each module uses depends on the enabled features.
#![allow(unused_imports, dead_code)]

#[cfg(all(feature = "daemon", any(unix, windows)))]
mod common;

use computer_use::core::mock::{InputEvent, MockComputer};
use computer_use::{Computer, Error, Point};

const OK: &str = r#"button[title="OK"]"#;

#[cfg(feature = "safety")]
mod safety {
    use super::*;
    use computer_use::safety::{AbortHandle, ConfirmRequest, Policy};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn policy_blocks_before_anything_reaches_the_machine() {
        let computer = Computer::builder().mock().guarded().build().unwrap();
        let mock = computer.mock_computer().unwrap().clone();
        assert!(computer.is_guarded());
        assert!(computer.guard().is_some());

        computer.click(OK).unwrap();
        assert_eq!(mock.take_events().len(), 3);

        let err = computer.key("cmd+q").unwrap_err();
        assert!(matches!(&err, Error::Blocked(m) if m.contains("cmd+q")), "{err}");
        assert!(computer_use::explain(&err).contains("safety policy"));
        // Quitting apps is off in the default policy.
        assert!(matches!(computer.quit("MockApp"), Err(Error::Blocked(_))));
        assert!(mock.take_events().is_empty());
        assert_eq!(computer.guard().unwrap().stats().denied, 2);
    }

    #[test]
    fn regions_and_text_limits_from_a_policy_file() {
        let policy = Policy::from_toml_str(
            "[[regions.deny]]\nx = 0.0\ny = 0.0\nwidth = 1280.0\nheight = 30.0\n\n[limits]\nmax_text_len = 5\n",
        )
        .unwrap();
        let computer = Computer::builder().mock().policy(policy).build().unwrap();
        assert!(matches!(computer.click((100.0, 10.0)), Err(Error::Blocked(_))));
        assert!(computer.click((100.0, 100.0)).is_ok());
        assert!(matches!(computer.type_text("far too long"), Err(Error::Blocked(_))));
        assert!(computer.type_text("short").is_ok());
        // Reading is unaffected.
        assert!(computer.find(OK).is_ok());
        assert!(computer.screenshot().is_ok());
    }

    #[test]
    fn kill_switch_stops_everything() {
        let handle = AbortHandle::new();
        let computer = Computer::builder().mock().abort_handle(handle.clone()).build().unwrap();
        let mock = computer.mock_computer().unwrap().clone();
        assert!(computer.is_guarded(), "a kill switch implies a guard");
        computer.click(OK).unwrap();
        mock.take_events();

        assert!(computer.abort("user took over"));
        assert!(handle.is_aborted());
        assert_eq!(computer.abort_handle().unwrap().reason().as_deref(), Some("user took over"));
        assert!(computer.click(OK).is_err());
        assert!(computer.type_text("x").is_err());
        assert!(mock
            .take_events()
            .iter()
            .all(|e| !matches!(e, InputEvent::TypeText(_) | InputEvent::MouseDown { .. })));

        handle.reset();
        computer.click(OK).unwrap();
    }

    #[cfg(feature = "wait")]
    #[test]
    fn kill_switch_cancels_waits() {
        use std::time::{Duration, Instant};
        let computer = Computer::builder().mock().guarded().build().unwrap();
        let handle = computer.abort_handle().unwrap();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            handle.abort("user took over");
        });
        let start = Instant::now();
        let options = computer_use::wait::WaitOptions::timeout(Duration::from_secs(30));
        let result =
            computer.waiter().wait_until("something that never happens", |_| Ok(None::<()>), &options);
        stopper.join().unwrap();
        assert!(matches!(result, Err(Error::Cancelled(_))), "{:?}", result.map(|w| w.polls));
        assert!(start.elapsed() < Duration::from_secs(10));
        // A settle under a tripped switch reports "not settled" instead of waiting.
        assert!(!computer.settle().unwrap().settled);
    }

    #[test]
    fn dry_run_validates_but_performs_nothing() {
        let computer = Computer::builder().mock().dry_run(true).build().unwrap();
        computer.click(OK).unwrap();
        computer.type_text("hello").unwrap();
        assert!(matches!(computer.key("cmd+q"), Err(Error::Blocked(_))), "still validated");
        assert!(computer.mock_computer().unwrap().events().is_empty());
        assert!(computer.guard().unwrap().is_dry_run());
    }

    #[test]
    fn confirmer_decides_sensitive_actions() {
        // A password field: the default policy asks for confirmation before typing into it.
        fn secure_mock() -> MockComputer {
            let mock = MockComputer::new();
            let mut tree = computer_use::core::Accessibility::tree(&mock, &Default::default()).unwrap();
            let field = &mut tree.root.children[0].children[0];
            field.subrole = Some("AXSecureTextField".into());
            field.focused = true;
            mock.set_tree(tree);
            mock
        }

        let refused = Computer::builder().mock_with(secure_mock()).guarded().build().unwrap();
        assert!(matches!(refused.type_text("hunter2"), Err(Error::Blocked(_))), "no confirmer refuses");

        let asked = Arc::new(AtomicU32::new(0));
        let counter = asked.clone();
        let approved = Computer::builder()
            .mock_with(secure_mock())
            .confirm_with(move |_: &ConfirmRequest<'_>| {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            })
            .build()
            .unwrap();
        approved.type_text("hunter2").unwrap();
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        assert_eq!(approved.guard().unwrap().stats().confirmed, 1);
    }
}

#[cfg(feature = "record")]
mod record {
    use super::*;
    use computer_use::record::{ReplayBackend, ReplayOptions, Sink};
    use std::sync::Arc;

    #[test]
    fn records_and_replays_a_session() {
        let computer = Computer::builder().mock().record_to(Sink::Memory).build().unwrap();
        assert!(computer.is_recording());
        computer.reasoning("Press OK.");
        computer.note("starting");
        computer.click((340.0, 415.0)).unwrap();
        computer.type_text("hi").unwrap();
        assert_eq!(computer.with_recorder(|r| r.is_active()), Some(true));

        let summary = computer.finish_recording().unwrap().expect("was recording");
        let trajectory = Arc::new(summary.trajectory.expect("memory sink returns the trajectory"));
        assert!(!computer.is_recording());
        assert!(computer.finish_recording().unwrap().is_none());
        assert!(computer.with_recorder(|_| ()).is_none());
        computer.note("ignored once finished");
        computer.click((1.0, 1.0)).unwrap(); // still works, no longer written

        let report = trajectory.to_markdown(&Default::default());
        assert!(report.contains("Press OK.") && report.contains("click at (340, 415)"), "{report}");

        // Serve the trajectory back as a computer: the same actions match, offline.
        let (replay, handle) = ReplayBackend::serve(trajectory, ReplayOptions::strict());
        let replayed = Computer::from_backend(replay);
        replayed.click((340.0, 415.0)).unwrap();
        replayed.type_text("hi").unwrap();
        assert!(handle.report().is_exact());
    }

    #[test]
    fn records_to_a_directory() {
        let dir = std::env::temp_dir().join(format!("computer-use-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let computer = Computer::builder().mock().record_to(Sink::Dir(dir.clone())).build().unwrap();
        computer.key("return").unwrap();
        let summary = computer.finish_recording().unwrap().unwrap();
        assert!(summary.trajectory.is_none());
        assert!(dir.join("events.jsonl").exists());
        let loaded = computer_use::record::Trajectory::open(&dir).unwrap();
        assert!(loaded.to_markdown(&Default::default()).contains("key return"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "safety")]
    #[test]
    fn recording_shows_what_the_policy_refused() {
        let computer = Computer::builder().mock().guarded().record_to(Sink::Memory).build().unwrap();
        assert!(computer.key("cmd+q").is_err());
        let trajectory = computer.finish_recording().unwrap().unwrap().trajectory.unwrap();
        let report = trajectory.to_markdown(&Default::default());
        assert!(report.contains("key cmd+q") && report.contains("blocked"), "{report}");
    }
}

#[cfg(all(feature = "daemon", any(unix, windows)))]
mod daemon {
    use super::*;
    use crate::common::PrivateSocketDir;
    use computer_use::daemon::ServerConfig;
    use computer_use::{Mode, PermissionScope};

    #[test]
    fn serve_and_connect() {
        let socket_dir = PrivateSocketDir::new("layers");
        let socket = socket_dir.socket();
        let host = Computer::mock();
        let mock = host.mock_computer().unwrap().clone();
        let running = host.daemon_server(ServerConfig::at(&socket)).unwrap().spawn();

        let client = Computer::builder().daemon_at(&socket).build().unwrap();
        assert_eq!(client.mode(), Mode::Daemon);
        assert!(client.daemon_client().is_some());
        assert!(client.mock_computer().is_none() && client.system().is_none());
        assert_eq!(client.permissions().scope, PermissionScope::Delegated);
        assert!(client.permissions().can_read_ui());

        // The whole facade works across the socket.
        let shot = client.screenshot().unwrap();
        assert_eq!((shot.frame.width, shot.frame.height), (2560, 1600));
        client.click(OK).unwrap();
        client.type_text("over the wire").unwrap();
        let seen = client.observe();
        client
            .click_mark(seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")).unwrap().index)
            .unwrap();
        assert_eq!(client.find_text("OK").unwrap().unwrap().point, Point::new(340.0, 415.0));
        assert_eq!(client.frontmost_app().unwrap().name, "MockApp");

        let events = mock.events();
        assert!(events.contains(&InputEvent::MouseMove(Point::new(340.0, 415.0))));
        assert!(events.contains(&InputEvent::TypeText("over the wire".into())));
        assert!(events.iter().any(|e| matches!(e, InputEvent::ElementAction { .. })));

        // The daemon's kill switch stops this client and every other one.
        mock.take_events();
        assert!(client.abort("user took over"));
        assert!(client.click(OK).is_err());
        assert!(client.type_text("ignored").is_err());
        assert!(!mock
            .events()
            .iter()
            .any(|e| matches!(e, InputEvent::TypeText(_) | InputEvent::MouseDown { .. })));
        assert!(running.handle().kill_switch_engaged());

        drop(client);
        running.stop().unwrap();
    }

    #[test]
    fn a_missing_daemon_is_a_clear_error() {
        let socket_dir = PrivateSocketDir::new("absent");
        let socket = socket_dir.socket();
        let err = Computer::builder().daemon_at(&socket).build().unwrap_err();
        assert!(!err.to_string().is_empty());
    }
}

#[cfg(feature = "mcp")]
mod mcp {
    use super::*;

    #[test]
    fn mcp_server_drives_the_same_backend() {
        let computer = Computer::mock();
        let server = computer.mcp_server(computer_use::mcp::Config::default());
        assert!(!server.tool_names().is_empty());
        let reply = server
            .connection()
            .handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
            )
            .expect("initialize is answered");
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["id"], 1);
        assert!(reply["result"]["capabilities"]["tools"].is_object(), "{reply}");
    }
}

#[cfg(feature = "agent")]
mod agent {
    use super::*;
    use computer_use::agent::{
        anthropic, AgentError, ExecutorConfig, ModelClient, ModelTurn, StopReason, ToolCall, TurnInput,
        TurnStop, Usage,
    };

    fn click(x: u32, y: u32) -> ToolCall {
        let call: anthropic::ToolUse = serde_json::from_value(serde_json::json!({
            "type": "tool_use", "id": "toolu_1", "name": "left_click",
            "toolset_name": "computer", "input": {"coordinate": [x, y]}
        }))
        .unwrap();
        ToolCall::Anthropic(call)
    }

    #[test]
    fn executor_runs_provider_tool_calls() {
        let computer = Computer::mock();
        let mut executor = computer.executor(ExecutorConfig::default());
        let outputs = executor.execute_batch(&[click(340, 415)]);
        assert!(!outputs[0].is_error(), "{:?}", outputs[0].error);
        let events = computer.mock_computer().unwrap().events();
        assert!(events.iter().any(|e| matches!(e, InputEvent::MouseDown { .. })), "{events:?}");
    }

    struct Scripted(u32);

    impl ModelClient for Scripted {
        fn send(&mut self, _input: TurnInput) -> Result<ModelTurn, AgentError> {
            self.0 += 1;
            let first = self.0 == 1;
            Ok(ModelTurn {
                text: if first { "clicking".into() } else { "done".into() },
                calls: if first { vec![click(340, 415)] } else { Vec::new() },
                usage: Usage::default(),
                stop: if first { TurnStop::ToolUse } else { TurnStop::EndTurn },
                raw: serde_json::Value::Null,
            })
        }
    }

    #[test]
    fn agent_loop_runs_to_completion() {
        let computer = Computer::mock();
        let outcome = computer.agent(Scripted(0)).run("Click OK.").unwrap();
        assert_eq!(outcome.stop, StopReason::Completed);
        assert_eq!((outcome.steps, outcome.final_text.as_str()), (2, "done"));
        assert!(!computer.mock_computer().unwrap().events().is_empty());
    }
}

#[test]
fn layers_are_absent_unless_asked_for() {
    let computer = Computer::mock();
    assert!(!computer.is_guarded());
    assert!(!computer.is_recording());
    assert!(MockComputer::new().events().is_empty());
}
