//! Append-only JSONL audit log of every requested action and what the guard did with it.
//!
//! One line per record. Typed text is replaced by its length and a keyed hash unless
//! [`AuditOptions::redact_text`] is turned off; screenshots are never written, only the fact
//! that one was taken and how many regions were blacked out.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use cu_core::{Error, Pid, Point, Result};
use serde::{Deserialize, Serialize};

use crate::policy::AuditOptions;

/// What happened to a requested action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Passed the policy and was handed to the backend.
    Allowed,
    /// Needed confirmation, the confirmer approved, and it was handed to the backend.
    Confirmed,
    /// Refused by the policy, a limit, or a failed target lookup.
    Denied,
    /// Needed confirmation and the confirmer said no.
    Refused,
    /// Would have been performed, but the guard is in dry-run mode.
    DryRun,
    /// Refused because the kill switch is tripped; also the record written when it trips.
    Aborted,
}

impl Outcome {
    /// True when the action reached the backend.
    pub fn performed(self) -> bool {
        matches!(self, Outcome::Allowed | Outcome::Confirmed)
    }
}

/// Typed text as it appears in the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDigest<'a> {
    /// Length in characters.
    pub len: usize,
    /// Keyed 64-bit hash, hex. The key lives only in the memory of the process that wrote the
    /// log, so equal hashes mean equal text *within one session* and the text cannot be
    /// recovered by guessing offline.
    pub hash: Cow<'a, str>,
    /// The text itself; present only when redaction is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Cow<'a, str>>,
}

// serde hands `skip_serializing_if` a reference to the field, hence `&Cow`.
#[allow(clippy::ptr_arg)]
fn no_points(points: &Cow<'_, [Point]>) -> bool {
    points.is_empty()
}

/// One line of the audit log. Borrowed when writing, owned (`'static`) when read back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord<'a> {
    /// Position in this session's log, starting at 1. Assigned by [`AuditLog::append`].
    #[serde(default)]
    pub seq: u64,
    /// Random id of the writing session, so tooling can separate runs sharing a file.
    #[serde(default)]
    pub session: u32,
    /// Wall-clock time, milliseconds since the Unix epoch. Assigned by [`AuditLog::append`].
    #[serde(default)]
    pub ts_ms: u64,
    /// Operation name: `click`, `type_text`, `launch`, `capture`, `abort`, ...
    pub action: Cow<'a, str>,
    pub outcome: Outcome,
    /// Why it was denied, needed confirmation, or was aborted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Cow<'a, str>>,
    /// Pointer positions the action touches (a drag lists its whole path).
    #[serde(default, skip_serializing_if = "no_points")]
    pub points: Cow<'a, [Point]>,
    /// Typed text or a set value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextDigest<'a>>,
    /// Key or chord, e.g. `cmd+c`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Cow<'a, str>>,
    /// Element handle for element actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<Cow<'a, str>>,
    /// Other argument: the accessibility action name, app to launch, URL to open, pid, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<Pid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Cow<'a, str>>,
    /// Accessibility role of the targeted / focused element, when it was looked up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Cow<'a, str>>,
    /// Time the guard spent deciding, in nanoseconds (includes target lookups and any wait
    /// for human confirmation).
    #[serde(default)]
    pub check_ns: u64,
    /// Time the backend spent performing the action, in microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_us: Option<u64>,
    /// The backend's error, if the action was performed and failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Cow<'a, str>>,
}

impl<'a> AuditRecord<'a> {
    pub fn new(action: impl Into<Cow<'a, str>>, outcome: Outcome) -> Self {
        Self {
            seq: 0,
            session: 0,
            ts_ms: 0,
            action: action.into(),
            outcome,
            reason: None,
            points: Cow::Borrowed(&[]),
            text: None,
            key: None,
            element: None,
            subject: None,
            pid: None,
            app: None,
            bundle_id: None,
            window_id: None,
            window: None,
            role: None,
            check_ns: 0,
            exec_us: None,
            error: None,
        }
    }
}

struct Writer {
    file: File,
    /// Bytes in the live file, including those still pending.
    size: u64,
    seq: u64,
    /// Scratch space for encoding one record.
    buf: Vec<u8>,
    /// Encoded records not yet written (only used with `buffer_bytes`).
    pending: Vec<u8>,
    last_error: Option<String>,
    /// Device and inode of the open file, to notice it being deleted or replaced.
    identity: Option<(u64, u64)>,
}

impl Writer {
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            self.file.write_all(&self.pending)?;
            self.pending.clear();
        }
        Ok(())
    }
}

/// Writer for the audit log. Cheap to share behind an `Arc`; appends are serialized by an
/// internal lock and each record is written with a single `write` call, so concurrent
/// processes appending to the same file do not interleave lines.
pub struct AuditLog {
    path: PathBuf,
    options: AuditOptions,
    key: RandomState,
    session: u32,
    failed: AtomicBool,
    writer: Mutex<Writer>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog").field("path", &self.path).field("failed", &self.has_failed()).finish()
    }
}

fn open_append(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The log names apps, windows and URLs: readable by the owner only.
        options.mode(0o600);
    }
    options.open(path)
}

/// Device and inode of a file (Unix only).
fn identity(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn rotated(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

impl AuditLog {
    /// Open (creating if needed) the log at `path`, appending to whatever is already there.
    /// `options.path` is ignored in favour of `path`.
    pub fn open(path: impl Into<PathBuf>, options: &AuditOptions) -> Result<Self> {
        let path = path.into();
        let file = open_append(&path)?;
        let meta = file.metadata()?;
        let size = meta.len();
        let key = RandomState::new();
        let session = key.hash_one((std::process::id(), SystemTime::now())) as u32;
        Ok(Self {
            options: AuditOptions { path: Some(path.clone()), ..options.clone() },
            path,
            key,
            session,
            failed: AtomicBool::new(false),
            writer: Mutex::new(Writer {
                file,
                size,
                seq: 0,
                buf: Vec::with_capacity(512),
                pending: Vec::new(),
                last_error: None,
                identity: identity(&meta),
            }),
        })
    }

    /// Open the log named by `options.path`, or `None` when no path is configured.
    pub fn from_options(options: &AuditOptions) -> Result<Option<Self>> {
        options.path.as_ref().map(|path| Self::open(path, options)).transpose()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn options(&self) -> &AuditOptions {
        &self.options
    }

    /// The id stamped on every record this instance writes.
    pub fn session(&self) -> u32 {
        self.session
    }

    /// The loggable form of typed text: length and keyed hash, plus the text itself only when
    /// `redact_text` is off.
    pub fn digest<'t>(&self, text: &'t str) -> TextDigest<'t> {
        TextDigest {
            len: text.chars().count(),
            hash: Cow::Owned(format!("{:016x}", self.key.hash_one(text))),
            text: (!self.options.redact_text).then_some(Cow::Borrowed(text)),
        }
    }

    /// The loggable form of an open target: with `redact_urls`, everything from the first `?`
    /// or `#` is dropped, as are credentials before an `@` in the host part.
    pub fn loggable_url<'t>(&self, target: &'t str) -> Cow<'t, str> {
        if !self.options.redact_urls {
            return Cow::Borrowed(target);
        }
        let end = target.find(['?', '#']).unwrap_or(target.len());
        let kept = &target[..end];
        let credentials = kept.find("://").and_then(|scheme_end| {
            let host_start = scheme_end + 3;
            // The authority ends where browsers end it — `\` included, which they read as `/`
            // — so `https://evil.test\@good.test/` keeps its real host `evil.test` in the log
            // instead of being shown as `https://good.test/`.
            let host_end = kept[host_start..].find(['/', '\\']).map_or(kept.len(), |i| host_start + i);
            kept[host_start..host_end].rfind('@').map(|at| (host_start, host_start + at + 1))
        });
        match credentials {
            Some((from, to)) => Cow::Owned(format!("{}{}", &kept[..from], &kept[to..])),
            None => Cow::Borrowed(kept),
        }
    }

    /// True once a write has failed. With [`AuditOptions::required`] the guard then refuses
    /// further actions.
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// The most recent write error, if any.
    pub fn last_error(&self) -> Option<String> {
        self.lock().last_error.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Append one record, filling in `seq`, `session` and `ts_ms`. A successful write clears a
    /// previous failure.
    pub fn append(&self, record: &mut AuditRecord<'_>) -> Result<()> {
        let mut writer = self.lock();
        // Only a record that reaches the file now needs the file checked; one that will just
        // join the in-memory batch is checked when the batch is written.
        let batch = self.options.buffer_bytes;
        let buffered_only = batch != 0 && record.outcome.performed() && writer.pending.len() + 1024 < batch;
        let checked = if buffered_only { Ok(()) } else { self.check_identity(&mut writer) };
        let result = checked.and_then(|()| self.write(&mut writer, record));
        match &result {
            Ok(()) => {
                if writer.last_error.take().is_some() {
                    self.failed.store(false, Ordering::Relaxed);
                }
            }
            Err(e) => {
                writer.last_error = Some(e.to_string());
                self.failed.store(true, Ordering::Relaxed);
            }
        }
        result
    }

    fn write(&self, writer: &mut Writer, record: &mut AuditRecord<'_>) -> Result<()> {
        record.seq = writer.seq + 1;
        record.session = self.session;
        record.ts_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let mut buf = std::mem::take(&mut writer.buf);
        buf.clear();
        let encoded = serde_json::to_writer(&mut buf, record)
            .map_err(|e| Error::other(format!("cannot encode audit record: {e}")));
        buf.push(b'\n');
        let result = encoded.and_then(|()| {
            let max = self.options.max_bytes;
            if max != 0 && writer.size != 0 && writer.size + buf.len() as u64 > max {
                self.rotate(writer)?;
            }
            let batch = self.options.buffer_bytes;
            if batch != 0 && record.outcome.performed() || !writer.pending.is_empty() {
                writer.pending.extend_from_slice(&buf);
                if !record.outcome.performed() || writer.pending.len() >= batch {
                    writer.flush()?;
                }
            } else {
                writer.file.write_all(&buf)?;
            }
            writer.size += buf.len() as u64;
            writer.seq = record.seq;
            Ok(())
        });
        writer.buf = buf;
        result
    }

    /// With `detect_tampering`: if the path no longer names the open file (deleted, renamed,
    /// replaced), reopen it and start it with an `audit_gap` record saying so.
    fn check_identity(&self, writer: &mut Writer) -> Result<()> {
        if !self.options.detect_tampering {
            return Ok(());
        }
        let Some(expected) = writer.identity else { return Ok(()) };
        let found = match std::fs::metadata(&self.path) {
            Ok(meta) => identity(&meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if found == Some(expected) {
            return Ok(());
        }
        let what = if found.is_none() { "deleted or renamed" } else { "replaced by another file" };
        // Whatever is still buffered can only go to the old file now.
        let lost = writer.pending.len();
        let _ = writer.flush();
        writer.file = open_append(&self.path)?;
        let meta = writer.file.metadata()?;
        writer.size = meta.len();
        writer.identity = identity(&meta);
        let mut gap = AuditRecord::new("audit_gap", Outcome::Denied);
        let mut reason = format!("the audit log file was {what} while in use; reopened");
        if lost > 0 {
            reason.push_str(&format!(" ({lost} buffered bytes went to the old file)"));
        }
        gap.reason = Some(Cow::Owned(reason));
        self.write(writer, &mut gap)
    }

    fn rotate(&self, writer: &mut Writer) -> Result<()> {
        writer.flush()?;
        let keep = self.options.max_files;
        if keep == 0 {
            // Nothing is kept: start the file over.
            drop(OpenOptions::new().write(true).truncate(true).open(&self.path)?);
            writer.file = open_append(&self.path)?;
        } else {
            let _ = std::fs::remove_file(rotated(&self.path, keep));
            for n in (1..keep).rev() {
                let from = rotated(&self.path, n);
                if from.exists() {
                    std::fs::rename(&from, rotated(&self.path, n + 1))?;
                }
            }
            std::fs::rename(&self.path, rotated(&self.path, 1))?;
            writer.file = open_append(&self.path)?;
        }
        writer.size = 0;
        writer.identity = writer.file.metadata().ok().as_ref().and_then(identity);
        Ok(())
    }

    /// After a failed write, try to get the log going again by appending an `audit_gap`
    /// record that names the failure. Returns `true` when the log is healthy afterwards.
    pub fn recover(&self) -> bool {
        let Some(error) = self.last_error() else { return true };
        let mut record = AuditRecord::new("audit_gap", Outcome::Denied);
        record.reason = Some(Cow::Owned(format!("one or more records were lost: {error}")));
        self.append(&mut record).is_ok()
    }

    /// Write out any records still buffered in memory (see [`AuditOptions::buffer_bytes`]).
    pub fn flush(&self) -> Result<()> {
        Ok(self.lock().flush()?)
    }

    /// Flush, then force file contents to stable storage (`fsync`). Appends are not synced
    /// individually.
    pub fn sync(&self) -> Result<()> {
        let mut writer = self.lock();
        writer.flush()?;
        Ok(writer.file.sync_data()?)
    }
}

impl Drop for AuditLog {
    fn drop(&mut self) {
        let _ = self.lock().flush();
    }
}

/// Iterates the records of one log file. A line that fails to parse yields an `Err` naming the
/// line and iteration continues, so one damaged line does not hide the rest.
pub struct AuditReader {
    path: PathBuf,
    lines: std::io::Lines<BufReader<File>>,
    line: u64,
}

impl AuditReader {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let lines = BufReader::new(File::open(&path)?).lines();
        Ok(Self { path, lines, line: 0 })
    }

    /// The live file and its rotated predecessors that exist, oldest first.
    pub fn files(path: impl AsRef<Path>) -> Vec<PathBuf> {
        let path = path.as_ref();
        let mut files: Vec<PathBuf> = (1u32..).map(|n| rotated(path, n)).take_while(|p| p.exists()).collect();
        files.reverse();
        if path.exists() {
            files.push(path.to_path_buf());
        }
        files
    }

    /// Every record of a log including rotated files, oldest first.
    pub fn open_all(path: impl AsRef<Path>) -> Result<impl Iterator<Item = Result<AuditRecord<'static>>>> {
        let readers = Self::files(path).into_iter().map(AuditReader::open).collect::<Result<Vec<_>>>()?;
        Ok(readers.into_iter().flatten())
    }
}

impl Iterator for AuditReader {
    type Item = Result<AuditRecord<'static>>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let line = match self.lines.next()? {
                Ok(line) => line,
                Err(e) => return Some(Err(e.into())),
            };
            self.line += 1;
            if line.trim().is_empty() {
                continue;
            }
            return Some(serde_json::from_str(&line).map_err(|e| {
                Error::other(format!("{}:{}: invalid audit record: {e}", self.path.display(), self.line))
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;

    fn options() -> AuditOptions {
        AuditOptions::default()
    }

    #[test]
    fn records_round_trip() {
        let path = temp_dir("audit-roundtrip").join("audit.jsonl");
        let log = AuditLog::open(&path, &options()).unwrap();
        let points = [Point::new(1.0, 2.0), Point::new(3.5, 4.0)];
        let mut click = AuditRecord::new("drag", Outcome::Allowed);
        click.points = Cow::Borrowed(&points);
        click.pid = Some(42);
        click.app = Some("Safari".into());
        click.bundle_id = Some("com.apple.Safari".into());
        click.window_id = Some(7);
        click.window = Some("Start \"Page\"\n".into());
        click.check_ns = 850;
        click.exec_us = Some(120);
        log.append(&mut click).unwrap();
        let mut denied = AuditRecord::new("key", Outcome::Denied);
        denied.key = Some("cmd+q".into());
        denied.reason = Some("key chord cmd+q is denied".into());
        log.append(&mut denied).unwrap();
        assert_eq!((click.seq, denied.seq), (1, 2));
        assert_eq!(click.session, log.session());
        assert!(click.ts_ms > 1_600_000_000_000);

        let read: Vec<_> = AuditReader::open(&path).unwrap().collect::<Result<_>>().unwrap();
        assert_eq!(read, [click, denied]);
        // One compact JSON object per line, optional fields omitted.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        let second: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(second["outcome"], "denied");
        assert!(
            second.get("points").is_none() && second.get("text").is_none() && second.get("app").is_none()
        );
    }

    #[test]
    fn typed_text_is_redacted_by_default() {
        let dir = temp_dir("audit-redact");
        let secret = "hunter2-correct-horse";
        let log = AuditLog::open(dir.join("a.jsonl"), &options()).unwrap();
        let digest = log.digest(secret);
        assert_eq!(digest.len, 21);
        assert_eq!(digest.hash.len(), 16);
        assert_eq!(digest.text, None);
        // Same text, same hash within a session; different text, different hash.
        assert_eq!(log.digest(secret).hash, digest.hash);
        assert_ne!(log.digest("hunter3-correct-horse").hash, digest.hash);
        assert_eq!(log.digest("née").len, 3);
        let mut record = AuditRecord::new("type_text", Outcome::Allowed);
        record.text = Some(digest.clone());
        log.append(&mut record).unwrap();
        let raw = std::fs::read_to_string(log.path()).unwrap();
        assert!(!raw.contains("hunter2"), "{raw}");
        assert!(raw.contains(&*digest.hash));

        // A different log instance uses a different key, so hashes cannot be matched across
        // sessions or precomputed.
        let other = AuditLog::open(dir.join("b.jsonl"), &options()).unwrap();
        assert_ne!(other.digest(secret).hash, digest.hash);

        // Opting out of redaction records the text.
        let plain =
            AuditLog::open(dir.join("c.jsonl"), &AuditOptions { redact_text: false, ..options() }).unwrap();
        let mut record = AuditRecord::new("type_text", Outcome::Allowed);
        record.text = Some(plain.digest(secret));
        plain.append(&mut record).unwrap();
        assert!(std::fs::read_to_string(plain.path()).unwrap().contains(secret));
    }

    #[test]
    fn urls_lose_queries_and_credentials() {
        let dir = temp_dir("audit-urls");
        let log = AuditLog::open(dir.join("a.jsonl"), &options()).unwrap();
        let cases = [
            ("https://example.com/reset?token=abc123#frag", "https://example.com/reset"),
            ("https://example.com/#access_token=abc", "https://example.com/"),
            ("https://user:pw@example.com/path", "https://example.com/path"),
            ("https://user:pw@example.com", "https://example.com"),
            ("https://example.com/a@b", "https://example.com/a@b"),
            ("mailto:someone@example.com?subject=hi", "mailto:someone@example.com"),
            ("/Users/someone/file.txt", "/Users/someone/file.txt"),
        ];
        for (input, want) in cases {
            assert_eq!(log.loggable_url(input), want, "{input}");
        }
        let raw =
            AuditLog::open(dir.join("b.jsonl"), &AuditOptions { redact_urls: false, ..options() }).unwrap();
        assert_eq!(raw.loggable_url("https://example.com/?q=1"), "https://example.com/?q=1");
    }

    /// The audit log's credential stripping and the policy's URL parser (`url::split`) are two
    /// readings of the same target: the logged form must name the host the policy judged (or,
    /// for a target the policy refused as malformed, not parse to some other host).
    #[test]
    fn logged_urls_keep_the_host_the_policy_judged() {
        let dir = temp_dir("audit-url-hosts");
        let log = AuditLog::open(dir.join("a.jsonl"), &options()).unwrap();
        let targets = [
            "https://good.test/path",
            "https://user:pw@good.test/path",
            "https://user:p@ss@good.test/",
            "https://evil.test\\@good.test/",
            "https://evil.test\\\\@good.test/x",
            "https://good.test#@evil.test",
            "https://good.test?@evil.test",
            "https://good.test/@evil.test",
            "https://u@good.test:443@evil.test/",
            "http://[::1]@evil.test/",
            "ftp://anon@files.test/pub",
            "wss://tok@sock.test",
            "custom://user@host.test/x",
            "mailto:someone@example.com",
        ];
        for target in targets {
            let logged = log.loggable_url(target);
            let judged = crate::url::split(target).ok().and_then(|t| t.host.map(|h| h.into_owned()));
            let seen = crate::url::split(&logged).ok().and_then(|t| t.host.map(|h| h.into_owned()));
            match &judged {
                Some(_) => assert_eq!(seen, judged, "{target} logged as {logged}"),
                None => assert_eq!(seen, None, "{target} (refused by the policy) logged as {logged}"),
            }
        }
    }

    #[test]
    fn rotates_by_size_and_reads_back_in_order() {
        let path = temp_dir("audit-rotate").join("audit.jsonl");
        let opts = AuditOptions { max_bytes: 600, max_files: 2, ..options() };
        let log = AuditLog::open(&path, &opts).unwrap();
        for i in 0..40 {
            let mut record = AuditRecord::new("click", Outcome::Allowed);
            record.subject = Some(Cow::Owned(format!("record-{i:02}")));
            log.append(&mut record).unwrap();
        }
        let files = AuditReader::files(&path);
        assert_eq!(files, [rotated(&path, 2), rotated(&path, 1), path.clone()]);
        assert!(!rotated(&path, 3).exists());
        for file in &files {
            let len = std::fs::metadata(file).unwrap().len();
            assert!(len > 0 && len <= 600, "{}: {len}", file.display());
        }
        let seqs: Vec<u64> = AuditReader::open_all(&path).unwrap().map(|r| r.unwrap().seq).collect();
        // Older files were discarded, what remains is contiguous and ends at the last record.
        assert!(seqs.len() < 40 && seqs.len() >= 3, "{seqs:?}");
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
        assert_eq!(seqs.last(), Some(&40));

        // max_files = 0 keeps only the live file.
        let path = temp_dir("audit-rotate0").join("audit.jsonl");
        let log = AuditLog::open(&path, &AuditOptions { max_bytes: 400, max_files: 0, ..options() }).unwrap();
        for _ in 0..20 {
            log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        }
        assert_eq!(AuditReader::files(&path), std::slice::from_ref(&path));
        assert!(std::fs::metadata(&path).unwrap().len() <= 400);
        assert_eq!(AuditReader::open(&path).unwrap().last().unwrap().unwrap().seq, 20);
    }

    #[test]
    fn appends_to_existing_log_and_survives_bad_lines() {
        let path = temp_dir("audit-append").join("audit.jsonl");
        {
            let log = AuditLog::open(&path, &options()).unwrap();
            log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
            log.sync().unwrap();
        }
        // A torn write from a crashed process, then a new session.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"seq\":2,\"act\n\n")
            .unwrap();
        let log = AuditLog::open(&path, &options()).unwrap();
        log.append(&mut AuditRecord::new("key", Outcome::DryRun)).unwrap();

        let results: Vec<_> = AuditReader::open(&path).unwrap().collect();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].as_ref().unwrap().action, "click");
        let err = results[1].as_ref().unwrap_err().to_string();
        assert!(err.contains(":2: invalid audit record"), "{err}");
        let last = results[2].as_ref().unwrap();
        assert_eq!((last.action.as_ref(), last.outcome, last.seq), ("key", Outcome::DryRun, 1));
        assert_ne!(last.session, results[0].as_ref().unwrap().session);
        assert!(AuditReader::open(path.with_extension("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn log_is_private_and_write_failures_are_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("audit-perms");
        let path = dir.join("audit.jsonl");
        let log = AuditLog::open(&path, &AuditOptions { max_bytes: 1, ..options() }).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        assert!(!log.has_failed());
        // Rotation needs to rename inside the directory; make that impossible.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = log.append(&mut AuditRecord::new("click", Outcome::Allowed));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        if failed.is_ok() {
            // Running as root: permissions do not bind, nothing to assert.
            return;
        }
        assert!(log.has_failed());
        assert!(log.last_error().is_some());
        assert!(log.recover());
        assert!(!log.has_failed());
        assert_eq!(log.last_error(), None);
        assert!(log.recover(), "recovering a healthy log is a no-op");
        let records: Vec<_> = AuditReader::open_all(&path).unwrap().map(|r| r.unwrap()).collect();
        let gap = records.last().unwrap();
        assert_eq!(gap.action, "audit_gap");
        assert!(gap.reason.as_deref().unwrap().starts_with("one or more records were lost: "));
    }

    #[test]
    fn buffered_mode_batches_performed_actions_only() {
        let path = temp_dir("audit-buffered").join("audit.jsonl");
        let opts = AuditOptions { buffer_bytes: 4096, ..options() };
        let lines = |path: &Path| std::fs::read_to_string(path).unwrap().lines().count();
        let log = AuditLog::open(&path, &opts).unwrap();
        for _ in 0..5 {
            log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        }
        assert_eq!(lines(&path), 0, "performed actions wait in memory");
        // A refusal is written at once and takes the backlog with it, in order.
        log.append(&mut AuditRecord::new("key", Outcome::Denied)).unwrap();
        assert_eq!(lines(&path), 6);
        log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        assert_eq!(lines(&path), 6);
        log.flush().unwrap();
        assert_eq!(lines(&path), 7);
        // The buffer empties itself once it is full ...
        for _ in 0..190 {
            log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        }
        let written = lines(&path);
        assert!(written > 7 && written < 197, "{written}");
        // ... and when the log is dropped.
        drop(log);
        assert_eq!(lines(&path), 197);
        let seqs: Vec<u64> = AuditReader::open(&path).unwrap().map(|r| r.unwrap().seq).collect();
        assert_eq!(seqs, (1..=197).collect::<Vec<_>>());

        // Rotation keeps buffered records in the right file and order.
        let path = temp_dir("audit-buffered-rotate").join("audit.jsonl");
        let log =
            AuditLog::open(&path, &AuditOptions { buffer_bytes: 300, max_bytes: 1000, ..options() }).unwrap();
        for _ in 0..60 {
            log.append(&mut AuditRecord::new("click", Outcome::Allowed)).unwrap();
        }
        drop(log);
        let seqs: Vec<u64> = AuditReader::open_all(&path).unwrap().map(|r| r.unwrap().seq).collect();
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
        assert_eq!(seqs.last(), Some(&60));
        assert!(AuditReader::files(&path).iter().all(|f| std::fs::metadata(f).unwrap().len() <= 1000));
    }

    #[test]
    fn from_options_respects_missing_path() {
        assert!(AuditLog::from_options(&options()).unwrap().is_none());
        let path = temp_dir("audit-from-options").join("x.jsonl");
        let log =
            AuditLog::from_options(&AuditOptions { path: Some(path.clone()), ..options() }).unwrap().unwrap();
        assert_eq!(log.path(), path);
        assert!(Outcome::Confirmed.performed() && !Outcome::DryRun.performed());
    }
}
