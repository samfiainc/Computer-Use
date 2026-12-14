//! Native macOS speech-recognition helper process.
//!
//! The helper owns microphone access and emits line-oriented transcript events. Starting this
//! adapter is explicit; constructing it does not access audio hardware.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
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
    /// The helper switched endpointing mode (`dictation` or `command`).
    Mode(String),
    Error(String),
}

/// Running speech helper. Dropping it terminates recognition and the microphone stream.
pub struct SpeechTranscriber {
    child: Option<Child>,
    stdin: Arc<std::sync::Mutex<Option<ChildStdin>>>,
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                Error::Provider(format!("failed to start speech helper {}: {error}", path.display()))
            })?;
        let stdout =
            child.stdout.take().ok_or_else(|| Error::Provider("speech helper has no stdout".into()))?;
        let stdin = Arc::new(std::sync::Mutex::new(child.stdin.take()));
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
        Ok(Self { child: Some(child), stdin, worker: Some(worker), stopped })
    }

    /// Switch endpointing: dictation allows long pauses, adds punctuation, and accepts up to a
    /// minute of speech; command mode ends quickly for snappy commands.
    pub fn set_dictation(&self, on: bool) {
        self.mode_handle().set_dictation(on);
    }

    /// A cloneable handle for switching modes from the event callback.
    pub fn mode_handle(&self) -> SpeechModeHandle {
        SpeechModeHandle { stdin: Arc::clone(&self.stdin) }
    }

    /// Stop recognition without waiting for another utterance.
    pub fn stop(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        *self.stdin.lock().unwrap_or_else(|p| p.into_inner()) = None;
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

/// Switches the helper between command and dictation endpointing. Cheap to clone.
#[derive(Clone)]
pub struct SpeechModeHandle {
    stdin: Arc<std::sync::Mutex<Option<ChildStdin>>>,
}

impl SpeechModeHandle {
    /// See [`SpeechTranscriber::set_dictation`].
    pub fn set_dictation(&self, on: bool) {
        if let Some(stdin) = self.stdin.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            let line: &[u8] = if on { b"MODE dictation\n" } else { b"MODE command\n" };
            let _ = stdin.write_all(line).and_then(|()| stdin.flush());
        }
    }
}

/// Joins fragments of one spoken request that the endpointer split at a pause.
///
/// "Can you" … "open the settings" arrives as two finals. Short fragments that obviously
/// continue (ending in "can you", "the", "and", or bare fillers like "OK") are held and
/// prefixed to the next final, if it arrives within [`UtteranceJoiner::WINDOW`].
#[derive(Debug, Default)]
pub struct UtteranceJoiner {
    held: Option<(String, std::time::Instant)>,
}

const DANGLING: &[&str] = &[
    "open", "up", "launch", "start", "go", "to", "the", "a", "an", "and", "or", "can", "could", "would",
    "will", "you", "for", "with", "on", "in", "of", "my", "into", "search", "type", "click", "switch",
    "find", "show", "close", "quit", "is", "um", "uh", "like", "then", "hey", "so", "what", "how", "about",
    "at", "from", "new", "pull", "bring", "move", "put", "make", "draw", "please", "this", "that", "it",
];
const FILLERS: &[&str] = &["ok", "okay", "so", "um", "uh", "right", "hmm", "well", "alright", "and", "hey"];

impl UtteranceJoiner {
    /// How long a held fragment waits for its continuation.
    pub const WINDOW: std::time::Duration = std::time::Duration::from_secs(6);

    /// Returns the request to submit now, or `None` while holding an incomplete fragment.
    pub fn on_final(&mut self, text: &str, now: std::time::Instant) -> Option<String> {
        let text = text.trim();
        let combined = match self.held.take() {
            Some((held, at)) if now.duration_since(at) <= Self::WINDOW => format!("{held} {text}"),
            _ => text.to_owned(),
        };
        if Self::incomplete(&combined) {
            self.held = Some((combined, now));
            return None;
        }
        Some(combined)
    }

    /// The fragment currently held, for display.
    pub fn held(&self) -> Option<&str> {
        self.held.as_ref().map(|(text, _)| text.as_str())
    }

    fn incomplete(text: &str) -> bool {
        let words: Vec<String> = text
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
            .filter(|w| !w.is_empty())
            .collect();
        let Some(last) = words.last() else { return true };
        if words.iter().all(|w| FILLERS.contains(&w.as_str())) {
            return true;
        }
        // Longer requests that happen to end on "it" or "this" are usually complete.
        words.len() <= 4
            && DANGLING.contains(&last.as_str())
            && !matches!(last.as_str(), "it" | "this" | "that" | "up" | "please")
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
    } else if let Some(mode) = line.strip_prefix("MODE ") {
        SpeechEvent::Mode(mode.into())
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
    fn joins_fragments_split_at_pauses() {
        let now = std::time::Instant::now();
        let mut joiner = UtteranceJoiner::default();
        assert_eq!(joiner.on_final("Can you", now), None);
        assert_eq!(joiner.held(), Some("Can you"));
        assert_eq!(joiner.on_final("open the settings", now).as_deref(), Some("Can you open the settings"));
        assert_eq!(joiner.on_final("OK", now), None);
        assert_eq!(joiner.on_final("Right", now), None);
        assert_eq!(joiner.on_final("draw a circle", now).as_deref(), Some("OK Right draw a circle"));
        assert_eq!(joiner.on_final("yeah", now).as_deref(), Some("yeah"));
        assert_eq!(joiner.on_final("open chrome", now).as_deref(), Some("open chrome"));
        assert_eq!(joiner.on_final("close it", now).as_deref(), Some("close it"));
        assert_eq!(joiner.on_final("Can you make a", now), None);
        let later = now + UtteranceJoiner::WINDOW + std::time::Duration::from_secs(1);
        assert_eq!(
            joiner.on_final("search for cats", later).as_deref(),
            Some("search for cats"),
            "stale fragments are dropped"
        );
        assert_eq!(
            joiner.on_final("I was thinking we should move the meeting to", now).as_deref(),
            Some("I was thinking we should move the meeting to")
        );
    }

    #[test]
    fn parses_helper_protocol() {
        assert_eq!(parse_event("READY"), SpeechEvent::Ready);
        assert_eq!(parse_event("START"), SpeechEvent::Started);
        assert_eq!(parse_event("PARTIAL click save"), SpeechEvent::Partial("click save".into()));
        assert_eq!(parse_event("FINAL click save"), SpeechEvent::Final("click save".into()));
        assert_eq!(parse_event("MODE dictation"), SpeechEvent::Mode("dictation".into()));
        assert!(matches!(parse_event("garbage"), SpeechEvent::Error(_)));
    }
}
