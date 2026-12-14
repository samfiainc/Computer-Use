//! Native macOS speech-recognition helper process.
//!
//! The helper owns microphone access and emits line-oriented transcript events. Starting this
//! adapter is explicit; constructing it does not access audio hardware.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::{Error, Result};

/// One event from the native speech recognizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechEvent {
    Ready,
    Started,
    Partial(String),
    Final(String),
    Error(String),
}

/// Running speech helper. Dropping it terminates recognition and the microphone stream.
pub struct SpeechTranscriber {
    child: Option<Child>,
    worker: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
}

impl SpeechTranscriber {
    /// Start the compiled `native/speech.swift` helper and dispatch its events from a reader thread.
    pub fn start(path: &Path, callback: impl Fn(SpeechEvent) + Send + 'static) -> Result<Self> {
        Self::start_with_hints(path, &[], callback)
    }

    /// Like [`start`](Self::start), biasing recognition toward `hints` such as installed app
    /// names. At most 100 hints are used.
    pub fn start_with_hints(
        path: &Path,
        hints: &[&str],
        callback: impl Fn(SpeechEvent) + Send + 'static,
    ) -> Result<Self> {
        let hints: Vec<&str> = hints.iter().copied().filter(|hint| !hint.contains(',')).take(100).collect();
        let mut child = Command::new(path)
            .env("SKYDIVE_SPEECH_HINTS", hints.join(","))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                Error::Provider(format!("failed to start speech helper {}: {error}", path.display()))
            })?;
        let stdout =
            child.stdout.take().ok_or_else(|| Error::Provider("speech helper has no stdout".into()))?;
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker = std::thread::Builder::new().name("cu-skydive-speech".into()).spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if worker_stopped.load(Ordering::Acquire) {
                    break;
                }
                match line {
                    Ok(line) => callback(parse_event(&line)),
                    Err(error) => {
                        callback(SpeechEvent::Error(format!("speech helper output failed: {error}")));
                        break;
                    }
                }
            }
        })?;
        Ok(Self { child: Some(child), worker: Some(worker), stopped })
    }

    /// Stop recognition without waiting for another utterance.
    pub fn stop(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for SpeechTranscriber {
    fn drop(&mut self) {
        self.stop();
    }
}

fn parse_event(line: &str) -> SpeechEvent {
    if line == "READY" {
        SpeechEvent::Ready
    } else if line == "START" {
        SpeechEvent::Started
    } else if let Some(text) = line.strip_prefix("PARTIAL ") {
        SpeechEvent::Partial(text.into())
    } else if let Some(text) = line.strip_prefix("FINAL ") {
        SpeechEvent::Final(text.into())
    } else if let Some(message) = line.strip_prefix("ERROR ") {
        SpeechEvent::Error(message.into())
    } else {
        SpeechEvent::Error(format!("unrecognized speech helper event: {line}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_helper_protocol() {
        assert_eq!(parse_event("READY"), SpeechEvent::Ready);
        assert_eq!(parse_event("START"), SpeechEvent::Started);
        assert_eq!(parse_event("PARTIAL click save"), SpeechEvent::Partial("click save".into()));
        assert_eq!(parse_event("FINAL click save"), SpeechEvent::Final("click save".into()));
        assert!(matches!(parse_event("garbage"), SpeechEvent::Error(_)));
    }
}
