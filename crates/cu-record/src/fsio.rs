//! Creating the files and directories trajectories and reports are written to.
//!
//! Recordings hold screen contents, accessibility trees and (unless redacted) typed text, so on
//! Unix everything is created owner-only: directories `0700`, files `0600` (the umask can only
//! tighten that). Existing directories are left as they are. Elsewhere the platform default
//! applies.
//!
//! Two kinds of file are distinguished:
//!
//! * names this crate picks inside a directory it writes (`events.jsonl`, `report.md`,
//!   thumbnails, OSWorld screenshots): a symlink planted at such a name is refused rather than
//!   followed, and an existing file is tightened to `0600` before it is refilled;
//! * a path the caller named (a packed trajectory, a viewer page): followed like any shell
//!   redirect would (so `/dev/stdout` works), created `0600` when new, permissions of an
//!   existing file left alone.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

/// `mkdir -p` with owner-only permissions for every directory it creates.
pub(crate) fn create_dir_all_private(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn private_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

/// Create or truncate a file whose name this crate chose. Refuses to follow a symlink at
/// `path`, and makes an existing file owner-only (best effort: a file someone else owns keeps
/// its mode).
pub(crate) fn create_owned(path: &Path) -> io::Result<File> {
    let mut o = private_options();
    o.create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW);
    let f = o.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if f.metadata().is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
    }
    Ok(f)
}

/// [`create_owned`], then write `bytes`.
pub(crate) fn write_owned(path: &Path, bytes: &[u8]) -> io::Result<()> {
    io::Write::write_all(&mut create_owned(path)?, bytes)
}

/// Create a file that must not exist yet (no symlink, no leftover), owner-only.
pub(crate) fn create_new_private(path: &Path) -> io::Result<File> {
    private_options().create_new(true).open(path)
}

/// Create or truncate a file at a path the caller chose: owner-only when new.
pub(crate) fn create_user(path: &Path) -> io::Result<File> {
    private_options().create(true).truncate(true).open(path)
}

/// [`create_user`], then write `bytes`.
pub(crate) fn write_user(path: &Path, bytes: &[u8]) -> io::Result<()> {
    io::Write::write_all(&mut create_user(path)?, bytes)
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// A fresh, empty directory under the system temp dir, removed on drop.
    pub(crate) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("cu-record-{tag}-{}-{nonce}", std::process::id()));
            fs::create_dir(&dir).expect("fresh temp dir");
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn modes_and_symlinks() {
        let t = TempDir::new("fsio");
        let nested = t.0.join("a/b");
        create_dir_all_private(&nested).unwrap();
        assert_eq!((mode(&t.0.join("a")), mode(&nested)), (0o700, 0o700));

        let owned = nested.join("events.jsonl");
        fs::write(&owned, b"old").unwrap();
        fs::set_permissions(&owned, fs::Permissions::from_mode(0o644)).unwrap();
        write_owned(&owned, b"new").unwrap();
        assert_eq!((mode(&owned), fs::read(&owned).unwrap()), (0o600, b"new".to_vec()));

        // A symlink at a name we choose is refused and its target left untouched.
        let victim = t.0.join("victim");
        fs::write(&victim, b"keep").unwrap();
        let link = nested.join("report.md");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(create_owned(&link).is_err());
        assert!(create_new_private(&link).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep");

        let user = t.0.join("view.html");
        write_user(&user, b"<html>").unwrap();
        assert_eq!(mode(&user), 0o600);
    }

    fn record(sink: crate::Sink) {
        use cu_core::mock::MockComputer;
        let mock = MockComputer::new();
        mock.set_frame(MockComputer::test_pattern(16, 10, MockComputer::DISPLAY));
        let (b, rec) =
            crate::RecordingBackend::wrap(mock.backend(), sink, crate::RecordOptions::default()).unwrap();
        b.screenshot().unwrap();
        b.accessibility.tree(&cu_core::TreeOptions::default()).unwrap();
        rec.finish().unwrap();
    }

    /// Every file and directory a recording creates is owner-only.
    fn assert_private_tree(path: &Path) {
        let m = mode(path);
        if path.is_dir() {
            assert_eq!(m, 0o700, "{}", path.display());
            for e in fs::read_dir(path).unwrap() {
                assert_private_tree(&e.unwrap().path());
            }
        } else {
            assert_eq!(m, 0o600, "{}", path.display());
        }
    }

    #[test]
    fn recordings_are_owner_only() {
        let t = TempDir::new("sink-modes");
        let dir = t.0.join("nested/run");
        record(crate::Sink::Dir(dir.clone()));
        assert!(fs::read_dir(dir.join("frames")).unwrap().count() > 0);
        assert_private_tree(&t.0.join("nested"));

        let packed = t.0.join("deeper/run.cutraj");
        record(crate::Sink::Packed(packed.clone()));
        assert_private_tree(&t.0.join("deeper"));
        let traj = crate::Trajectory::open(&packed).unwrap();

        // Reports, exports and the viewer carry screenshots too.
        let opts = crate::ReportOptions { thumbnails: true, ..Default::default() };
        traj.write_markdown_report(t.0.join("out/md"), &opts).unwrap();
        crate::osworld::export_osworld(&traj, t.0.join("out/osworld"), &Default::default()).unwrap();
        traj.write_viewer(t.0.join("out/view.html"), &Default::default()).unwrap();
        assert_private_tree(&t.0.join("out"));

        // A symlink planted at events.jsonl is not written through.
        let victim = t.0.join("victim");
        fs::write(&victim, b"keep").unwrap();
        let planted = t.0.join("planted");
        fs::create_dir(&planted).unwrap();
        std::os::unix::fs::symlink(&victim, planted.join("events.jsonl")).unwrap();
        let mock = cu_core::mock::MockComputer::new();
        let wrapped = crate::RecordingBackend::wrap(
            mock.backend(),
            crate::Sink::Dir(planted),
            crate::RecordOptions::default(),
        );
        assert!(wrapped.is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
    }
}
