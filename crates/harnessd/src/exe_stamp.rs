//! Whether the executable this daemon runs has been replaced on disk. A rebuild leaves a running
//! daemon on the old, deleted file, and macOS rescans the new one at every code-signing check of
//! the process, so an idle daemon leaves and the next start runs the new build.
//!
//! [`updated`] is the stricter question the re-exec asks: whether the file a fresh start would run
//! carries another BUILD, read from its bytes by `letibot_sessionlog::build_stamp`. A reinstall of
//! the same commit is a new inode and no reason to restart a session.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// How often an idle daemon looks.
pub const CHECK: Duration = Duration::from_secs(30);

struct Stamp {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Stamp {
    fn of(path: PathBuf) -> Option<Stamp> {
        let m = std::fs::metadata(&path).ok()?;
        Some(Stamp {
            path,
            dev: m.dev(),
            ino: m.ino(),
        })
    }

    fn replaced(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|m| m.dev() != self.dev || m.ino() != self.ino)
    }
}

fn stamp() -> Option<&'static Stamp> {
    static STAMP: OnceLock<Option<Stamp>> = OnceLock::new();
    STAMP
        .get_or_init(|| Stamp::of(letibot_paths::own_exe()?))
        .as_ref()
}

/// Taken at the daemon's start, so a later [`replaced`] compares against the file it was run from.
pub fn take() {
    let _ = stamp();
}

/// The paths a harnessd a fresh start would run can stand at, most authoritative first: the one
/// this environment would start (`$LETIBOT_BIN`, then beside this executable, then `PATH`), then
/// the file this daemon runs. A daemon started from a checkout's target still watches the install.
fn candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(p) = letibot_sessionlog::build_stamp::installed_harnessd() {
        push(p);
    }
    if let Some(own) = path() {
        push(own);
    }
    out
}

/// The executable's path when a different file now stands there. A missing file is a build in
/// progress, not a replacement.
pub fn replaced() -> Option<PathBuf> {
    let s = stamp()?;
    s.replaced().then(|| s.path.clone())
}

/// The record this binary carries, findable in its bytes without running it. Bracketed and closed
/// by `];` so the marker's own literal below is not read as a record.
pub const RECORD: &str = concat!("LETIBOT_BUILD_STAMP=[", env!("LETIBOT_BUILD_STAMP"), "];");

/// This build's stamp, read back out of [`RECORD`]: the parser proves itself, and the record is
/// referenced so the linker keeps it in the binary a later build reads.
pub fn mine() -> &'static str {
    static MINE: OnceLock<String> = OnceLock::new();
    MINE.get_or_init(|| {
        letibot_sessionlog::build_stamp::stamp_in(RECORD.as_bytes())
            .unwrap_or_else(|| env!("LETIBOT_BUILD_STAMP").to_string())
    })
}

/// The path and the build standing there, when the binary a fresh start would run is not this one:
/// the first candidate whose file carries another stamp. A file that is missing or carries no
/// stamp is no answer.
pub fn updated() -> Option<(PathBuf, String)> {
    for path in candidates() {
        let Some(theirs) = stamp_of_path(&path) else {
            continue;
        };
        if theirs != mine() {
            return Some((path, theirs));
        }
    }
    None
}

/// The path this daemon was started from, as taken at start.
pub fn path() -> Option<PathBuf> {
    stamp().map(|s| s.path.clone())
}

/// The stamp at `path`, scanned once per version of the file.
pub fn stamp_of_path(path: &Path) -> Option<String> {
    letibot_sessionlog::build_stamp::stamp_of_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_builds_record_reads_back_and_another_build_is_told_apart() {
        assert_eq!(mine(), env!("LETIBOT_BUILD_STAMP"));
        let dir = std::env::temp_dir().join(format!("exe-stamp-build-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let bin = dir.join("bin");
        let mut bytes = vec![b'x'; (1 << 20) - 8];
        bytes.extend_from_slice(RECORD.as_bytes());
        std::fs::write(&bin, &bytes).expect("write");
        assert_eq!(
            stamp_of_path(&bin).as_deref(),
            Some(mine()),
            "split across reads"
        );
        let next = dir.join("next");
        std::fs::write(&next, b"\0LETIBOT_BUILD_STAMP=[v9.9.9+feedface];\0").expect("write");
        std::fs::rename(&next, &bin).expect("rename");
        assert_eq!(stamp_of_path(&bin).as_deref(), Some("v9.9.9+feedface"));
        std::fs::write(&bin, b"no stamp").expect("write");
        assert_eq!(
            stamp_of_path(&bin),
            None,
            "a file with no stamp is no answer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_running_test_binary_is_not_replaced() {
        take();
        assert_eq!(replaced(), None);
    }

    #[test]
    fn a_file_renamed_over_is_replaced_and_a_missing_one_is_not() {
        let dir = std::env::temp_dir().join(format!("exe-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let bin = dir.join("bin");
        std::fs::write(&bin, "old").expect("write");
        let s = Stamp::of(bin.clone()).expect("stamped");
        // A running daemon maps its executable, so the old inode stays allocated and a new file
        // cannot reuse its number. Holding it open does the same here.
        let _running = std::fs::File::open(&bin).expect("open");
        assert!(!s.replaced(), "the same file");
        std::fs::remove_file(&bin).expect("rm");
        assert!(!s.replaced(), "a build in progress");
        let next = dir.join("next");
        std::fs::write(&next, "new").expect("write");
        std::fs::rename(&next, &bin).expect("rename");
        assert!(s.replaced(), "a new file at the path");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
