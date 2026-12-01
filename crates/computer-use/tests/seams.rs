//! The smaller seams between the layers: recording privacy, daemon push notifications.

// Which of these each module uses depends on the enabled features.
#![allow(unused_imports, dead_code)]

#[cfg(all(feature = "daemon", feature = "wait", unix))]
mod common;

use std::time::{Duration, Instant};

use computer_use::core::mock::MockComputer;
use computer_use::Computer;

#[cfg(feature = "record")]
mod record {
    use super::*;
    use computer_use::record::{RecordOptions, Redaction, Sink};

    fn recorded(computer: Computer) -> String {
        computer.type_text("hunter2").unwrap();
        computer.set_value(r#"textfield[description="Name"]"#, "Ada Lovelace").unwrap();
        computer.click((340.0, 415.0)).unwrap();
        let summary = computer.finish_recording().unwrap().unwrap();
        summary.trajectory.unwrap().to_markdown(&Default::default())
    }

    #[test]
    fn recordings_are_private_unless_text_is_explicitly_kept() {
        // The default: what was typed and set is stored as hashes.
        let private = recorded(Computer::builder().mock().record_to(Sink::Memory).build().unwrap());
        assert!(!private.contains("hunter2") && !private.contains("Ada Lovelace"), "{private}");
        assert!(private.contains("click at (340, 415)"), "{private}");

        // Opting in keeps it, for recordings that must be re-executable.
        let kept =
            recorded(Computer::builder().mock().record_to(Sink::Memory).keep_text(true).build().unwrap());
        assert!(kept.contains("hunter2") && kept.contains("Ada Lovelace"), "{kept}");

        // The switch wins over options that say otherwise, in both directions.
        let options = RecordOptions { redaction: Redaction::keep_text(), ..RecordOptions::default() };
        let forced = recorded(
            Computer::builder()
                .mock()
                .record_with(Sink::Memory, options.clone())
                .keep_text(false)
                .build()
                .unwrap(),
        );
        assert!(!forced.contains("hunter2"), "{forced}");
        // Left unset, the options stand as given.
        let as_given =
            recorded(Computer::builder().mock().record_with(Sink::Memory, options).build().unwrap());
        assert!(as_given.contains("hunter2"), "{as_given}");
    }
}

#[cfg(all(feature = "daemon", feature = "wait", unix))]
mod daemon {
    use super::*;
    use computer_use::core::AppInfo;
    use computer_use::daemon::proto::{Event, Subscribe, Topic};
    use computer_use::daemon::ServerConfig;
    use computer_use::wait::ChangeKind;

    fn app(pid: i32, name: &str) -> AppInfo {
        AppInfo {
            pid,
            name: name.into(),
            bundle_id: Some(format!("test.{name}")),
            path: None,
            active: false,
            hidden: false,
        }
    }

    #[test]
    fn a_hosted_daemon_hears_about_changes_at_once() {
        let socket_dir = crate::common::PrivateSocketDir::new("push");
        let socket = socket_dir.socket();
        let host = Computer::mock();
        let mock = host.mock_computer().unwrap().clone();
        let running = host.daemon_server(ServerConfig::at(&socket)).unwrap().spawn();
        let client = Computer::builder().daemon_at(&socket).build().unwrap();

        // A subscription that polls once a minute: anything sooner was pushed.
        let mut request = Subscribe::new(vec![Topic::Apps]);
        request.interval_ms = 60_000;
        let mut events = client.daemon_client().unwrap().subscribe(request).unwrap();
        // Let the subscription take its first look at the app list.
        while events.recv_timeout(Duration::from_millis(300)).unwrap().is_some() {}

        let mut apps = host.apps().unwrap();
        let pid = MockComputer::PID + 1;
        apps.push(app(pid, "Launched"));
        mock.set_apps(apps);
        let started = Instant::now();
        host.change_feed().push(ChangeKind::Apps);

        let mut launched = None;
        while launched.is_none() && started.elapsed() < Duration::from_secs(20) {
            if let Some(notification) = events.recv_timeout(Duration::from_secs(1)).unwrap() {
                if let Event::AppLaunched { app } = notification.event {
                    launched = Some(app);
                }
            }
        }
        let launched = launched.expect("the launch was pushed to the subscriber");
        assert_eq!((launched.pid, launched.name.as_str()), (pid, "Launched"));
        assert!(started.elapsed() < Duration::from_secs(20), "long before the next poll");
        assert_eq!(running.handle().stats().events_sent, 1);
        assert_eq!(host.event_status().app_events, 1);

        drop(events);
        drop(client);
        running.stop().unwrap();
        // A stopped server is forgotten; pushing on is harmless.
        host.change_feed().push(ChangeKind::Apps);
        host.change_feed().push(ChangeKind::Screen);
    }
}
