//! Whether the executable this daemon runs has been replaced on disk. A rebuild leaves a running
//! daemon on the old, deleted file, and macOS rescans the new one at every code-signing check of
//! the process, so an idle daemon leaves and the next start runs the new build.
//!
//! [`updated`] is the stricter question the re-exec asks: whether the file now carries another
//! BUILD, read from its bytes the way `crates/bridge/src/exe_stamp.rs` reads them. A reinstall of
//! the same commit is a new inode and no reason to restart a session.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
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
            dev: m.dev(),
            ino: m.ino(),
            path,
        })
    }

    fn replaced(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|m| m.dev() != self.dev || m.ino() != self.ino)
    }
}

fn stamp() -> Option<&'static Stamp> {
    static STAMP: OnceLock<Option<Stamp>> = OnceLock::new();
    STAMP
        .get_or_init(|| Stamp::of(std::env::current_exe().ok()?))
        .as_ref()
}

/// Taken at the daemon's start, so a later [`replaced`] compares against the file it was run from.
pub fn take() {
    let _ = stamp();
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

const MARK: &[u8] = b"LETIBOT_BUILD_STAMP=[";

/// Bytes kept between two reads, so a record split across them is still whole.
const OVERLAP: usize = 160;

/// This build's stamp, read back out of [`RECORD`]: the parser proves itself, and the record is
/// referenced so the linker keeps it in the binary a later build reads.
pub fn mine() -> &'static str {
    static MINE: OnceLock<String> = OnceLock::new();
    MINE.get_or_init(|| {
        stamp_in(RECORD.as_bytes()).unwrap_or_else(|| env!("LETIBOT_BUILD_STAMP").to_string())
    })
}

/// The build now installed at the path this daemon started from, when it is not this one. A file
/// that is missing, carries no stamp or two different ones is no answer.
pub fn updated() -> Option<String> {
    let s = stamp()?;
    let theirs = stamp_of_path(&s.path)?;
    (theirs != mine()).then_some(theirs)
}

/// The path this daemon was started from, as taken at start.
pub fn path() -> Option<PathBuf> {
    stamp().map(|s| s.path.clone())
}

type Ident = (u64, u64, u64, i64);

/// The stamp at `path`, scanned once per version of the file: the scan reads the whole binary.
pub fn stamp_of_path(path: &Path) -> Option<String> {
    static LAST: Mutex<Option<(PathBuf, Ident, Option<String>)>> = Mutex::new(None);
    let m = std::fs::metadata(path).ok()?;
    let key = (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime_nsec() + m.mtime() * 1_000_000_000,
    );
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, seen, stamp)) = last.as_ref()
        && p == path
        && *seen == key
    {
        return stamp.clone();
    }
    let stamp = stamp_of_file(path);
    *last = Some((path.to_path_buf(), key, stamp.clone()));
    stamp
}

fn stamp_of_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut carry: Vec<u8> = Vec::new();
    let mut seen: Option<String> = None;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            return seen;
        }
        carry.extend_from_slice(&buf[..n]);
        if !fold_stamps(&carry, &mut seen) {
            return None;
        }
        if carry.len() > OVERLAP {
            let cut = carry.len() - OVERLAP;
            carry.drain(..cut);
        }
    }
}

/// Every well-formed stamp in `bytes` into `seen`; `false` when two disagree.
fn fold_stamps(bytes: &[u8], seen: &mut Option<String>) -> bool {
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], MARK) {
        let start = from + at + MARK.len();
        if let Some(end) = find(&bytes[start..], b"];")
            && let Some(stamp) = plausible(&bytes[start..start + end])
        {
            match seen {
                Some(prev) if *prev != stamp => return false,
                Some(_) => {}
                None => *seen = Some(stamp),
            }
        }
        from = start;
    }
    true
}

fn stamp_in(bytes: &[u8]) -> Option<String> {
    let mut seen = None;
    fold_stamps(bytes, &mut seen).then_some(seen).flatten()
}

/// `v<version>+<commit>`, printable and short.
fn plausible(value: &[u8]) -> Option<String> {
    if value.is_empty() || value.len() > 96 {
        return None;
    }
    let text = std::str::from_utf8(value).ok()?;
    let printable = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_'));
    let (version, commit) = text.split_once('+')?;
    (printable && !version.is_empty() && !commit.is_empty()).then(|| text.to_string())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_builds_record_reads_back_and_another_build_is_told_apart() {
        assert_eq!(mine(), env!("LETIBOT_BUILD_STAMP"));
        let dir =
            letibot_testenv::temp_dir().join(format!("exe-stamp-build-{}", std::process::id()));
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
        let dir = letibot_testenv::temp_dir().join(format!("exe-stamp-{}", std::process::id()));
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
