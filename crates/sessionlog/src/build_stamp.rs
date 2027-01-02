//! What build a binary is: the stamp its build script baked into its bytes, findable without
//! running it. The daemon, the bridge and the head compare their own stamp with a file's, and one
//! reader keeps the marker and its parse the same for all three.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What a build stamp is embedded with. Bracketed and closed by `];` so the marker's own literal in
/// this file's source is not read as a record.
pub const MARK: &[u8] = b"LETIBOT_BUILD_STAMP=[";

/// Bytes kept between two reads, so a record split across them is still whole.
const OVERLAP: usize = 160;

/// What the last scan found, and the file's identity when it found it: `dev`, `ino`, length and
/// mtime. The scan reads a whole binary, so it happens once per VERSION of each file, never once
/// per caller; the identity is only a cache key, never the verdict.
type Ident = (u64, u64, u64, u128);

fn ident(path: &Path) -> Option<Ident> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((m.dev(), m.ino(), m.len(), mtime))
}

/// The stamp at `path`, scanned once per version of that file.
pub fn stamp_of_path(path: &Path) -> Option<String> {
    static LAST: Mutex<Option<(PathBuf, Ident, Option<String>)>> = Mutex::new(None);
    let key = ident(path)?;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((seen, was, stamp)) = last.as_ref()
        && seen == path
        && *was == key
    {
        return stamp.clone();
    }
    let stamp = stamp_of_file(path);
    *last = Some((path.to_path_buf(), key, stamp.clone()));
    stamp
}

/// The stamp a file carries, read in chunks so a large binary is not held in memory to find one
/// line of text. `None` when the file is gone or says two different things about itself.
pub fn stamp_of_file(path: &Path) -> Option<String> {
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
        // A record split across two reads is one record: keep the tail that could begin it.
        if carry.len() > OVERLAP {
            let cut = carry.len() - OVERLAP;
            carry.drain(..cut);
        }
    }
}

/// The one stamp in `bytes`, or `None` when there is none or they disagree.
pub fn stamp_in(bytes: &[u8]) -> Option<String> {
    let mut seen: Option<String> = None;
    fold_stamps(bytes, &mut seen).then_some(seen).flatten()
}

/// Fold every well-formed stamp in `bytes` into `seen`; `false` when two of them disagree. ALL of
/// them or none: a binary can carry a stamp-shaped literal of its own, and a file that says two
/// things about itself is one nobody can judge.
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

/// Whether a value could be a stamp: `v<version>+<commit>`, printable and short. A marker that is
/// not followed by one is somebody's source code, not a record.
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

/// The `harnessd` a start from this environment would run: `$LETIBOT_BIN/harnessd` when the
/// launcher exported one, else the file beside this executable, else the first on `PATH`. `None`
/// when none of those is a file.
pub fn installed_harnessd() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LETIBOT_BIN").filter(|d| !d.is_empty()) {
        let p = PathBuf::from(dir).join("harnessd");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join("harnessd");
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|d| d.join("harnessd"))
            .find(|p| p.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_found_between_whatever_bytes_surround_it() {
        let mut file = b"\x7fELF\0\0 padding".to_vec();
        file.extend_from_slice(b"LETIBOT_BUILD_STAMP=[v1.2.3+abcdef];");
        file.extend_from_slice(b"\0 trailer \xff");
        assert_eq!(stamp_in(&file).as_deref(), Some("v1.2.3+abcdef"));
        assert_eq!(stamp_in(MARK), None);
        assert_eq!(stamp_in(b"LETIBOT_BUILD_STAMP=[not a stamp];"), None);
    }

    #[test]
    fn a_file_that_says_two_things_about_itself_has_no_stamp() {
        let mut two = b"LETIBOT_BUILD_STAMP=[v1.0.0+aaaa];".to_vec();
        two.extend_from_slice(b"\0LETIBOT_BUILD_STAMP=[v1.0.1+bbbb];\0");
        assert_eq!(stamp_in(&two), None);
        let mut same = b"LETIBOT_BUILD_STAMP=[v1.0.0+aaaa];".to_vec();
        same.extend_from_slice(b"LETIBOT_BUILD_STAMP=[v1.0.0+aaaa];");
        assert_eq!(stamp_in(&same).as_deref(), Some("v1.0.0+aaaa"));
    }

    #[test]
    fn a_record_past_the_first_chunk_is_still_read() {
        let dir = std::env::temp_dir().join(format!("lb-build-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bin");
        let mut bytes = vec![b'x'; (1 << 20) - 8];
        bytes.extend_from_slice(b"LETIBOT_BUILD_STAMP=[v1.0.0+aaaa];");
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(stamp_of_path(&file).as_deref(), Some("v1.0.0+aaaa"));
        assert_eq!(stamp_of_file(&file).as_deref(), Some("v1.0.0+aaaa"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
