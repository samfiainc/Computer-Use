//! On-disk layouts.
//!
//! **Directory layout** (streamable, easy to inspect with standard tools):
//!
//! ```text
//! run/
//!   events.jsonl          header line, then one event per line
//!   frames/<hash>.<ext>   one encoded blob per unique frame (ext names the codec, e.g. .qoi)
//!   trees/<hash>.json     one blob per unique accessibility tree
//! ```
//!
//! **Packed layout** (one append-only file, e.g. `run.cutraj`): the 8-byte magic
//! `CUTRAJ\0\x01` followed by chunks `tag:u8 | len:u32le | payload | check:u32le`, where `check` is
//! the low 32 bits of XXH3-64 over tag, len, and payload. Tags: `H` header JSON, `E` event JSON,
//! `F` frame blob (`hash:16 | name_len:u8 | codec name | bytes`), `T` tree blob (`hash:16 | json`).
//!
//! Both layouts are written strictly append-only, so a crash leaves a valid prefix; readers
//! recover everything up to the first damaged record and report what was lost.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::codec::Codecs;
use crate::error::{RecordError, Result};
use crate::fsio;
use crate::hash::{checksum, ContentHash};

pub(crate) const MAGIC: &[u8; 8] = b"CUTRAJ\0\x01";
pub(crate) const EVENTS_FILE: &str = "events.jsonl";
const TAG_HEADER: u8 = b'H';
const TAG_EVENT: u8 = b'E';
const TAG_FRAME: u8 = b'F';
const TAG_TREE: u8 = b'T';

/// Where a trajectory is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sink {
    /// Directory layout at this path (created if missing). On Unix, directories it creates are
    /// `0700` and files `0600`; a symlink at `events.jsonl` is refused, not followed.
    Dir(PathBuf),
    /// Packed single-file layout at this path (truncated if it exists; created `0600` on Unix).
    Packed(PathBuf),
    /// Keep everything in memory; the finished [`Trajectory`](crate::Trajectory) is returned
    /// by [`Recorder::finish`](crate::Recorder::finish).
    Memory,
}

/// Append-only destination for header, events, and blobs.
pub(crate) trait StoreWriter: Send {
    fn header(&mut self, json: &[u8]) -> io::Result<()>;
    fn event(&mut self, json: &[u8]) -> io::Result<()>;
    fn frame_blob(&mut self, hash: ContentHash, codec: &str, ext: &str, bytes: &[u8]) -> io::Result<()>;
    fn tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    /// Flush and return the in-memory data, for [`Sink::Memory`].
    fn finish(self: Box<Self>) -> io::Result<Option<Arc<MemData>>>;
}

pub(crate) fn open_writer(sink: &Sink) -> io::Result<Box<dyn StoreWriter>> {
    Ok(match sink {
        Sink::Dir(p) => Box::new(DirWriter::create(p)?),
        Sink::Packed(p) => Box::new(PackedWriter::create(p)?),
        Sink::Memory => Box::new(MemWriter::default()),
    })
}

// ---------------------------------------------------------------- directory

struct DirWriter {
    root: PathBuf,
    events: BufWriter<File>,
}

impl DirWriter {
    fn create(root: &Path) -> io::Result<Self> {
        // Owner-only: frames are screenshots, trees and events carry what was on screen.
        fsio::create_dir_all_private(&root.join("frames"))?;
        fsio::create_dir_all_private(&root.join("trees"))?;
        let events = BufWriter::with_capacity(64 * 1024, fsio::create_owned(&root.join(EVENTS_FILE))?);
        Ok(DirWriter { root: root.to_path_buf(), events })
    }

    /// Write via a temp file and rename, so a crash never leaves a truncated blob under its
    /// final name.
    fn put(&self, rel: PathBuf, bytes: &[u8]) -> io::Result<()> {
        let path = self.root.join(rel);
        if path.exists() {
            return Ok(());
        }
        let tmp = path.with_extension("tmp");
        // Never write through something already sitting at the temporary name (a leftover from
        // a crash, or a planted symlink): remove it, then insist on creating the file.
        let _ = fs::remove_file(&tmp);
        let mut f = fsio::create_new_private(&tmp)?;
        f.write_all(bytes)?;
        drop(f);
        fs::rename(tmp, path)
    }
}

/// A blob file extension that is safe to splice into a path: short, ASCII alphanumeric. Codec
/// names come from encoder implementations and, when re-saving, from the file being read, so
/// anything else (separators, dots, `..`) is replaced rather than trusted.
pub(crate) fn safe_extension(ext: &str) -> &str {
    let ok = !ext.is_empty()
        && ext.len() <= 16
        && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && ext != "tmp"
        && ext != "json";
    if ok {
        ext
    } else {
        "bin"
    }
}

impl StoreWriter for DirWriter {
    fn header(&mut self, json: &[u8]) -> io::Result<()> {
        self.event(json)
    }

    fn event(&mut self, json: &[u8]) -> io::Result<()> {
        self.events.write_all(json)?;
        self.events.write_all(b"\n")
    }

    fn frame_blob(&mut self, hash: ContentHash, _codec: &str, ext: &str, bytes: &[u8]) -> io::Result<()> {
        self.put(PathBuf::from("frames").join(format!("{hash}.{}", safe_extension(ext))), bytes)
    }

    fn tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> io::Result<()> {
        self.put(PathBuf::from("trees").join(format!("{hash}.json")), json)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.events.flush()
    }

    fn finish(mut self: Box<Self>) -> io::Result<Option<Arc<MemData>>> {
        self.events.flush()?;
        self.events.get_ref().sync_data()?;
        Ok(None)
    }
}

// ---------------------------------------------------------------- packed

struct PackedWriter {
    out: BufWriter<File>,
}

impl PackedWriter {
    fn create(path: &Path) -> io::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fsio::create_dir_all_private(dir)?;
        }
        let mut out = BufWriter::with_capacity(256 * 1024, fsio::create_user(path)?);
        out.write_all(MAGIC)?;
        Ok(PackedWriter { out })
    }

    fn chunk(&mut self, tag: u8, parts: &[&[u8]]) -> io::Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let len = u32::try_from(len).map_err(|_| io::Error::other("chunk larger than 4 GiB"))?;
        let head = [&[tag][..], &len.to_le_bytes()].concat();
        let mut all: Vec<&[u8]> = vec![&head];
        all.extend_from_slice(parts);
        let check = checksum(&all);
        for p in all {
            self.out.write_all(p)?;
        }
        self.out.write_all(&check.to_le_bytes())
    }
}

impl StoreWriter for PackedWriter {
    fn header(&mut self, json: &[u8]) -> io::Result<()> {
        self.chunk(TAG_HEADER, &[json])
    }

    fn event(&mut self, json: &[u8]) -> io::Result<()> {
        self.chunk(TAG_EVENT, &[json])
    }

    fn frame_blob(&mut self, hash: ContentHash, codec: &str, _ext: &str, bytes: &[u8]) -> io::Result<()> {
        let name = codec.as_bytes();
        let name_len = u8::try_from(name.len()).map_err(|_| io::Error::other("codec name too long"))?;
        self.chunk(TAG_FRAME, &[&hash.to_bytes(), &[name_len], name, bytes])
    }

    fn tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> io::Result<()> {
        self.chunk(TAG_TREE, &[&hash.to_bytes(), json])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    fn finish(mut self: Box<Self>) -> io::Result<Option<Arc<MemData>>> {
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        Ok(None)
    }
}

// ---------------------------------------------------------------- memory

/// Blobs and lines held in memory (the [`Sink::Memory`] layout and edited trajectories).
#[derive(Debug, Default)]
pub(crate) struct MemData {
    pub header: Option<Vec<u8>>,
    pub events: Vec<Vec<u8>>,
    pub frames: HashMap<ContentHash, (String, Arc<[u8]>)>,
    pub trees: HashMap<ContentHash, Arc<[u8]>>,
}

#[derive(Default)]
struct MemWriter {
    data: MemData,
}

impl StoreWriter for MemWriter {
    fn header(&mut self, json: &[u8]) -> io::Result<()> {
        self.data.header = Some(json.to_vec());
        Ok(())
    }

    fn event(&mut self, json: &[u8]) -> io::Result<()> {
        self.data.events.push(json.to_vec());
        Ok(())
    }

    fn frame_blob(&mut self, hash: ContentHash, codec: &str, _ext: &str, bytes: &[u8]) -> io::Result<()> {
        self.data.frames.entry(hash).or_insert_with(|| (codec.to_string(), bytes.into()));
        Ok(())
    }

    fn tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> io::Result<()> {
        self.data.trees.entry(hash).or_insert_with(|| json.into());
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<Option<Arc<MemData>>> {
        Ok(Some(Arc::new(self.data)))
    }
}

// ---------------------------------------------------------------- reading

/// Read access to stored blobs.
pub(crate) trait BlobSource: Send + Sync + std::fmt::Debug {
    /// `None` when this source does not hold the blob. Returns the codec name and bytes.
    fn frame(&self, hash: &ContentHash) -> Option<Result<(String, Arc<[u8]>)>>;
    fn tree(&self, hash: &ContentHash) -> Option<Result<Arc<[u8]>>>;
    fn has_frame(&self, hash: &ContentHash) -> bool;
    fn has_tree(&self, hash: &ContentHash) -> bool;
}

impl BlobSource for MemData {
    fn frame(&self, hash: &ContentHash) -> Option<Result<(String, Arc<[u8]>)>> {
        self.frames.get(hash).map(|(c, b)| Ok((c.clone(), b.clone())))
    }

    fn tree(&self, hash: &ContentHash) -> Option<Result<Arc<[u8]>>> {
        self.trees.get(hash).map(|b| Ok(b.clone()))
    }

    fn has_frame(&self, hash: &ContentHash) -> bool {
        self.frames.contains_key(hash)
    }

    fn has_tree(&self, hash: &ContentHash) -> bool {
        self.trees.contains_key(hash)
    }
}

/// What a reader had to skip or could not find.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The final record was cut off mid-write (typical after a crash or kill).
    pub truncated_tail: bool,
    /// 1-based line numbers (directory layout) or byte offsets (packed) of records that failed
    /// to parse or checksum and were skipped.
    pub skipped: Vec<u64>,
    /// Bytes after the last readable packed chunk that could not be interpreted.
    pub unreadable_bytes: u64,
    /// Whether the trajectory ends with an `end` event (i.e. the recorder finished cleanly).
    pub clean_end: bool,
}

impl Recovery {
    /// True when nothing was lost.
    pub fn is_clean(&self) -> bool {
        !self.truncated_tail && self.skipped.is_empty() && self.unreadable_bytes == 0
    }
}

/// Raw records read from disk, before event parsing.
pub(crate) struct RawTrajectory {
    pub header: Vec<u8>,
    /// (position for error reporting, json bytes)
    pub events: Vec<(u64, Vec<u8>)>,
    pub blobs: Arc<dyn BlobSource>,
    pub recovery: Recovery,
}

pub(crate) fn read_path(path: &Path, codecs: &Codecs) -> Result<RawTrajectory> {
    if path.is_dir() {
        return read_dir(path, &path.join(EVENTS_FILE), codecs);
    }
    let mut magic = [0u8; 8];
    let n = open_regular(path)?.read(&mut magic)?;
    if n == 8 && &magic == MAGIC {
        read_packed(path)
    } else if n > 0 && magic[0] == b'{' {
        let root = path.parent().unwrap_or(Path::new("."));
        read_dir(root, path, codecs)
    } else {
        Err(RecordError::NotATrajectory(format!("{} has no trajectory header", path.display())))
    }
}

/// Largest blob a reader will load: generous for a real frame or tree, small enough that a
/// hostile or mis-linked file cannot exhaust memory.
pub(crate) const MAX_BLOB_BYTES: u64 = 1 << 30;

/// Open `path` only if it is a regular file (FIFOs would block, devices never end).
fn open_regular(path: &Path) -> Result<File> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(RecordError::NotATrajectory(format!("{} is not a regular file", path.display())));
    }
    Ok(File::open(path)?)
}

/// Read a blob that was indexed as a regular, non-symlink file, enforcing the size cap.
fn read_blob_file(path: &Path) -> Result<Arc<[u8]>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(RecordError::Corrupt(format!("{} is not a regular file", path.display())));
    }
    if meta.len() > MAX_BLOB_BYTES {
        return Err(RecordError::Corrupt(format!(
            "{} is larger than {MAX_BLOB_BYTES} bytes",
            path.display()
        )));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    File::open(path)?.take(MAX_BLOB_BYTES).read_to_end(&mut buf)?;
    Ok(buf.into())
}

fn read_dir(root: &Path, events_path: &Path, codecs: &Codecs) -> Result<RawTrajectory> {
    let mut reader = BufReader::with_capacity(256 * 1024, open_regular(events_path)?);
    let mut recovery = Recovery::default();
    let mut header = None;
    let mut events = Vec::new();
    let mut line = Vec::new();
    let mut lineno = 0u64;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        lineno += 1;
        let complete = line.last() == Some(&b'\n');
        if complete {
            line.pop();
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if !complete {
            // A line without its newline was being written when the process died. Keep it only
            // if it happens to be complete JSON.
            if serde_json::from_slice::<serde::de::IgnoredAny>(&line).is_err() {
                recovery.truncated_tail = true;
                break;
            }
        }
        if header.is_none() {
            header = Some(line.clone());
        } else {
            events.push((lineno, line.clone()));
        }
    }
    let header =
        header.ok_or_else(|| RecordError::NotATrajectory(format!("{} is empty", events_path.display())))?;
    let blobs = Arc::new(DirBlobs::index(root, codecs)?);
    Ok(RawTrajectory { header, events, blobs, recovery })
}

#[derive(Debug)]
struct DirBlobs {
    frames: HashMap<ContentHash, (PathBuf, String)>,
    trees: HashMap<ContentHash, PathBuf>,
}

impl DirBlobs {
    fn index(root: &Path, codecs: &Codecs) -> Result<Self> {
        let mut frames = HashMap::new();
        let mut trees = HashMap::new();
        let scan = |dir: &Path, f: &mut dyn FnMut(ContentHash, &str, PathBuf)| -> Result<()> {
            let entries = match fs::read_dir(dir) {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let entry = entry?;
                // Only regular files: a symlink here could point at any file the reader can
                // open (or at a device that never ends), and blobs are never written as links.
                if !entry.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let path = entry.path();
                let (Some(stem), Some(ext)) =
                    (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|s| s.to_str()))
                else {
                    continue;
                };
                if let Ok(hash) = stem.parse::<ContentHash>() {
                    let ext = ext.to_string();
                    f(hash, &ext, path);
                }
            }
            Ok(())
        };
        scan(&root.join("frames"), &mut |hash, ext, path| {
            if ext != "tmp" {
                let codec =
                    codecs.by_extension(ext).map_or_else(|| ext.to_string(), |c| c.name().to_string());
                frames.insert(hash, (path, codec));
            }
        })?;
        scan(&root.join("trees"), &mut |hash, ext, path| {
            if ext == "json" {
                trees.insert(hash, path);
            }
        })?;
        Ok(DirBlobs { frames, trees })
    }
}

impl BlobSource for DirBlobs {
    fn frame(&self, hash: &ContentHash) -> Option<Result<(String, Arc<[u8]>)>> {
        let (path, codec) = self.frames.get(hash)?;
        Some(read_blob_file(path).map(|b| (codec.clone(), b)))
    }

    fn tree(&self, hash: &ContentHash) -> Option<Result<Arc<[u8]>>> {
        let path = self.trees.get(hash)?;
        Some(read_blob_file(path))
    }

    fn has_frame(&self, hash: &ContentHash) -> bool {
        self.frames.contains_key(hash)
    }

    fn has_tree(&self, hash: &ContentHash) -> bool {
        self.trees.contains_key(hash)
    }
}

#[derive(Debug)]
struct PackedBlobs {
    file: Mutex<File>,
    /// hash -> (chunk offset, payload length, codec, bytes before the encoded frame)
    frames: HashMap<ContentHash, (u64, u32, String, usize)>,
    trees: HashMap<ContentHash, (u64, u32)>,
}

impl PackedBlobs {
    /// Read and verify a whole chunk, returning its payload.
    fn chunk(&self, offset: u64, len: u32) -> Result<Vec<u8>> {
        if u64::from(len) > MAX_BLOB_BYTES {
            return Err(RecordError::Corrupt(format!(
                "chunk at byte {offset} is larger than {MAX_BLOB_BYTES} bytes"
            )));
        }
        let mut buf = vec![0u8; 5 + len as usize + 4];
        {
            let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
            f.seek(SeekFrom::Start(offset))?;
            f.read_exact(&mut buf)?;
        }
        let (body, check) = buf.split_at(5 + len as usize);
        if checksum(&[body]).to_le_bytes() != check {
            return Err(RecordError::Corrupt(format!("checksum mismatch in chunk at byte {offset}")));
        }
        buf.truncate(5 + len as usize);
        buf.drain(..5);
        Ok(buf)
    }
}

impl BlobSource for PackedBlobs {
    fn frame(&self, hash: &ContentHash) -> Option<Result<(String, Arc<[u8]>)>> {
        let (offset, len, codec, skip) = self.frames.get(hash)?;
        Some(self.chunk(*offset, *len).and_then(|p| match p.get(*skip..) {
            Some(body) => Ok((codec.clone(), body.into())),
            None => Err(RecordError::Corrupt(format!("frame chunk at byte {offset} is too short"))),
        }))
    }

    fn tree(&self, hash: &ContentHash) -> Option<Result<Arc<[u8]>>> {
        let (offset, len) = self.trees.get(hash)?;
        Some(self.chunk(*offset, *len).and_then(|p| match p.get(16..) {
            Some(body) => Ok(body.into()),
            None => Err(RecordError::Corrupt(format!("tree chunk at byte {offset} is too short"))),
        }))
    }

    fn has_frame(&self, hash: &ContentHash) -> bool {
        self.frames.contains_key(hash)
    }

    fn has_tree(&self, hash: &ContentHash) -> bool {
        self.trees.contains_key(hash)
    }
}

fn read_packed(path: &Path) -> Result<RawTrajectory> {
    let file = open_regular(path)?;
    let total = file.metadata()?.len();
    let mut r = BufReader::with_capacity(256 * 1024, file);
    r.seek(SeekFrom::Start(MAGIC.len() as u64))?;
    let mut pos = MAGIC.len() as u64;
    let mut recovery = Recovery::default();
    let mut header = None;
    let mut events = Vec::new();
    let mut frames = HashMap::new();
    let mut trees = HashMap::new();
    loop {
        if pos == total {
            break;
        }
        if total - pos < 9 {
            recovery.truncated_tail = true;
            break;
        }
        let mut head = [0u8; 5];
        r.read_exact(&mut head)?;
        let tag = head[0];
        let len = u32::from_le_bytes(head[1..5].try_into().expect("4 bytes"));
        let chunk_len = 5 + u64::from(len) + 4;
        if !matches!(tag, TAG_HEADER | TAG_EVENT | TAG_FRAME | TAG_TREE) {
            recovery.unreadable_bytes = total - pos;
            break;
        }
        if pos + chunk_len > total {
            recovery.truncated_tail = true;
            break;
        }
        match tag {
            TAG_HEADER | TAG_EVENT => {
                let mut payload = vec![0u8; len as usize + 4];
                r.read_exact(&mut payload)?;
                let check = payload.split_off(len as usize);
                if checksum(&[&head, &payload]).to_le_bytes()[..] != check[..] {
                    recovery.skipped.push(pos);
                } else if tag == TAG_HEADER && header.is_none() {
                    header = Some(payload);
                } else if tag == TAG_EVENT {
                    events.push((pos, payload));
                }
            }
            _ => {
                // Index blobs without reading their bodies; checksums are verified on access.
                let mut prefix = [0u8; 17];
                if len < 17 && tag == TAG_FRAME || len < 16 {
                    recovery.skipped.push(pos);
                    r.seek_relative(i64::from(len) + 4)?;
                } else if tag == TAG_FRAME {
                    r.read_exact(&mut prefix)?;
                    let hash = ContentHash::from_bytes(prefix[..16].try_into().expect("16 bytes"));
                    let name_len = prefix[16] as usize;
                    let mut name = vec![0u8; name_len.min(len as usize - 17)];
                    r.read_exact(&mut name)?;
                    // A codec name that overruns the chunk or is not UTF-8 marks a damaged or
                    // hostile chunk; skip it rather than guess where the pixels start.
                    match String::from_utf8(name) {
                        Ok(codec) if codec.len() == name_len => {
                            frames.insert(hash, (pos, len, codec, 17 + name_len));
                        }
                        _ => recovery.skipped.push(pos),
                    }
                    r.seek_relative(i64::from(len) - 17 - name_len.min(len as usize - 17) as i64 + 4)?;
                } else {
                    r.read_exact(&mut prefix[..16])?;
                    let hash = ContentHash::from_bytes(prefix[..16].try_into().expect("16 bytes"));
                    trees.insert(hash, (pos, len));
                    r.seek_relative(i64::from(len) - 16 + 4)?;
                }
            }
        }
        pos += chunk_len;
    }
    let header = header.ok_or_else(|| {
        RecordError::NotATrajectory(format!("{} has no readable header chunk", path.display()))
    })?;
    let blobs = Arc::new(PackedBlobs { file: Mutex::new(File::open(path)?), frames, trees });
    Ok(RawTrajectory { header, events, blobs, recovery })
}
