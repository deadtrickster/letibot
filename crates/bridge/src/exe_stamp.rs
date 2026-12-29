//! Whether the file this bridge was started from is a DIFFERENT BUILD from the one now installed
//! at its path. Claude Code keeps one `letibot-mcp` for a conversation, so an install leaves it
//! running the old build against newer daemons, and nothing else says so.
//!
//! What is compared is the build stamp the binary carries - the version and the commit `build.rs`
//! baked in - and not the file's inode. An install of the SAME commit hands every Claude seat a
//! new file with the same stamp, and there is nothing to restart for.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// What a build stamp is embedded with. A stamp is read back out of another copy of this binary
/// WITHOUT running it, so it has to be findable in the file's bytes: the marker, the value, and
/// `];` to close it - a terminator is what tells the real record from the marker's own literal in
/// this file's code.
const MARK: &[u8] = b"LETIBOT_BUILD_STAMP=[";

/// The record this binary carries: `LETIBOT_BUILD_STAMP=[v0.9.22+5ec7e66f...];`. Bracket the value
/// and the parse below finds it; write it any other way and every install looks like a new build.
pub const RECORD: &str = concat!("LETIBOT_BUILD_STAMP=[", env!("LETIBOT_BUILD_STAMP"), "];");

/// Bytes kept between two reads of a file, so a record that straddles them is still whole.
const OVERLAP: usize = 160;

/// This build's own stamp, read back out of the record it carries - so the parser proves itself on
/// every start, and a stamp that cannot be read is this build's own bug rather than the file's.
pub fn mine() -> &'static str {
    static MINE: OnceLock<String> = OnceLock::new();
    MINE.get_or_init(|| {
        stamp_in(RECORD.as_bytes()).unwrap_or_else(|| env!("LETIBOT_BUILD_STAMP").to_string())
    })
}

/// The executable's path, taken when the bridge is made so a later check asks about the file this
/// process was run from.
fn path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| std::env::current_exe().ok()).as_ref()
}

/// Taken when the bridge is made, so a later check compares against the file it was run from.
pub fn take() {
    let _ = path();
    let _ = mine();
    let _ = watch();
}

/// How often a running bridge looks at its installed file: one `stat`, and a read only when the
/// file's identity changed.
pub const EVERY: Duration = Duration::from_secs(60);

/// Poll the watch for as long as the client is here, and push the notice down the channel when this
/// seat's channel is live. Without a channel the next tool result carries it instead.
pub fn tell(tx: std::sync::mpsc::Sender<Value>, seat: &str) {
    let channel = crate::channel::live();
    let w = watch();
    loop {
        w.poll(EVERY);
        if channel && let Some(text) = w.take_notice() {
            eprintln!("letibot-mcp: {text}");
            if tx.send(crate::seat::notice(seat, "update", &text)).is_err() {
                return;
            }
        }
        std::thread::sleep(EVERY);
    }
}

/// This process's watch on its own executable.
pub fn watch() -> &'static Watch {
    static WATCH: OnceLock<Watch> = OnceLock::new();
    WATCH.get_or_init(|| Watch::at(path().cloned(), mine()))
}

/// A bridge whose executable may be replaced under it. An MCP stdio server cannot exec itself
/// without breaking its client's session, so the most it does is say so: once to its seat, and on
/// every status it reports.
pub struct Watch {
    path: Option<PathBuf>,
    ours: String,
    state: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    checked: Option<Instant>,
    /// The other build installed at the path, once one was seen.
    newer: Option<String>,
    /// The build the seat was last told about, so a second deploy is told again.
    told: Option<String>,
}

impl Watch {
    pub fn at(path: Option<PathBuf>, ours: &str) -> Watch {
        Watch {
            path,
            ours: ours.to_string(),
            state: Mutex::new(Seen::default()),
        }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Look at the installed file, at most once per `every`. A missing or unreadable file keeps
    /// the last verdict: an install in progress is not a reason to change it.
    pub fn poll(&self, every: Duration) -> Option<String> {
        let mut seen = self.seen();
        if seen.checked.is_some_and(|at| at.elapsed() < every) {
            return seen.newer.clone();
        }
        seen.checked = Some(Instant::now());
        if let Some(theirs) = self.path.as_deref().and_then(stamp_of_path) {
            seen.newer = (theirs != self.ours).then_some(theirs);
        }
        seen.newer.clone()
    }

    /// The build installed over this one, as last polled.
    pub fn newer(&self) -> Option<String> {
        self.seen().newer.clone()
    }

    /// The sentence for this seat, once per installed build.
    pub fn take_notice(&self) -> Option<String> {
        let mut seen = self.seen();
        let newer = seen.newer.clone()?;
        if seen.told.as_ref() == Some(&newer) {
            return None;
        }
        seen.told = Some(newer.clone());
        Some(format!(
            "letibot-mcp was updated to {newer}; reconnect /mcp to load it (this bridge runs {}).",
            self.ours
        ))
    }

    /// What a status reports about this bridge: its build, and whether another is installed.
    pub fn status(&self) -> Value {
        let newer = self.newer();
        json!({ "build": self.ours, "stale": newer.is_some(), "installed": newer })
    }

    /// The build and the stale flag, as a seat frame carries them.
    pub fn build_and_stale(&self) -> (String, bool) {
        (self.ours.clone(), self.newer().is_some())
    }
}

/// The refusal for a bridge whose executable is now a different build. A file that is missing is a
/// build in progress, and a file with no stamp in it is one this build cannot compare itself to:
/// neither is a reason to send a person to `/mcp`.
pub fn refuse_if_replaced() -> Result<(), String> {
    let Some(path) = path() else { return Ok(()) };
    let Some(theirs) = stamp_of_path(path) else {
        return Ok(());
    };
    let ours = mine();
    if theirs == ours {
        return Ok(());
    }
    Err(crate::known_issue::append(
        "bridge_stale",
        format!(
            "this letibot-mcp is build {ours} and the build installed at {} is {theirs}, so it may \
             not speak to the daemons that build starts. Restart the MCP server to pick up build \
             {theirs}: in Claude Code, `/mcp`, then reconnect letibot. Nothing was started or attached.",
            path.display()
        ),
    ))
}

/// What the last scan found, and the file's own identity when it found it: `dev`, `ino`, length and
/// mtime. A `leticode_*` call asks this on every start and attach, and the file is a binary of tens
/// of megabytes in a release and gigabytes in a test tree - so the scan happens once per FILE, not
/// once per call. The inode is only ever a key for this cache; it is never the verdict.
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

/// The stamp at `path`, read once per version of that file.
pub(crate) fn stamp_of_path(path: &Path) -> Option<String> {
    static LAST: std::sync::Mutex<Option<(Ident, Option<String>)>> = std::sync::Mutex::new(None);
    let key = ident(path)?;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((seen, stamp)) = last.as_ref()
        && *seen == key
    {
        return stamp.clone();
    }
    let stamp = stamp_of_file(path);
    *last = Some((key, stamp.clone()));
    stamp
}

/// The stamp a file carries, read in chunks so a large binary is not held in memory to find one
/// line of text. `None` when the file is gone or says two different things about itself.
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
        // A record split across two reads is one record: keep the tail that could begin it.
        if carry.len() > OVERLAP {
            let cut = carry.len() - OVERLAP;
            carry.drain(..cut);
        }
    }
}

/// Fold every well-formed stamp in `bytes` into `seen`; `false` when two of them disagree.
///
/// The rule is ALL of them or none: a binary can carry a stamp-shaped literal of its own - a
/// fixture, a resource, this file's own test - and a file that says two things about itself is one
/// this build cannot judge. That is not a stale bridge, and a person is not sent to `/mcp` for it.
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

/// The one stamp in `bytes`, or `None` when there is none or they disagree.
fn stamp_in(bytes: &[u8]) -> Option<String> {
    let mut seen: Option<String> = None;
    fold_stamps(bytes, &mut seen).then_some(seen).flatten()
}

/// Whether a value could be a stamp: `v<version>+<commit>`, printable and short. A marker that is
/// not followed by one is this file's own code, not a record.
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

    /// The record the binary carries parses back into the stamp `build.rs` baked in - the parser's
    /// own self-check, and the thing every comparison below rests on.
    #[test]
    fn this_builds_own_record_reads_back_as_its_stamp() {
        assert_eq!(mine(), env!("LETIBOT_BUILD_STAMP"));
        assert!(!mine().is_empty(), "a stamp is never empty");
    }

    /// Findable in a file's bytes with anything around it, which is what finding it in a binary
    /// comes down to.
    #[test]
    fn a_record_is_found_between_whatever_bytes_surround_it() {
        let mut file = b"\x7fELF\0\0\0 padding".to_vec();
        file.extend_from_slice(RECORD.as_bytes());
        file.extend_from_slice(b"\0\0 trailer \xff");
        assert_eq!(stamp_in(&file).as_deref(), Some(mine()));
        // And the marker's own literal - no terminator, no value - is not a record.
        assert_eq!(stamp_in(MARK), None);
        assert_eq!(stamp_in(b"LETIBOT_BUILD_STAMP=[not a stamp];"), None);
        assert_eq!(stamp_in(b"a binary with no stamp in it"), None);
    }

    /// Two records that disagree are no answer at all, and the same record twice is one answer.
    #[test]
    fn a_file_that_says_two_things_about_itself_has_no_stamp() {
        let mut two = RECORD.as_bytes().to_vec();
        two.extend_from_slice(
            b"\0LETIBOT_BUILD_STAMP=[v0.0.0+0123456789abcdef0123456789abcdef01234567];\0",
        );
        assert_eq!(
            stamp_in(&two),
            None,
            "a file this build cannot judge is not a stale one"
        );
        let mut same = RECORD.as_bytes().to_vec();
        same.extend_from_slice(RECORD.as_bytes());
        assert_eq!(stamp_in(&same).as_deref(), Some(mine()));
    }

    fn binary_stamped(stamp: &str) -> Vec<u8> {
        let mut bytes = b"\x7fELF\0 code ".to_vec();
        bytes.extend_from_slice(format!("LETIBOT_BUILD_STAMP=[{stamp}];").as_bytes());
        bytes.extend_from_slice(b"\0 trailer");
        bytes
    }

    /// A deploy renames a new build over the path: the watch sees it on its next poll, tells the
    /// seat once per build, and reports `stale` from then on. A same-build reinstall is not stale.
    #[test]
    fn a_build_swapped_in_under_the_bridge_is_told_once_and_reported_stale() {
        let dir = std::env::temp_dir().join(format!("exe-stamp-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let exe = dir.join("letibot-mcp");
        let swap = |stamp: &str| {
            let next = dir.join("letibot-mcp.new");
            std::fs::write(&next, binary_stamped(stamp)).expect("write");
            std::fs::rename(&next, &exe).expect("rename");
        };
        swap("v1.0.0+aaaa");
        let w = Watch::at(Some(exe.clone()), "v1.0.0+aaaa");
        assert_eq!(w.poll(Duration::ZERO), None);
        assert_eq!(w.take_notice(), None);
        assert_eq!(w.status()["stale"], false);

        // The same build reinstalled is a new file with nothing to reload.
        swap("v1.0.0+aaaa");
        assert_eq!(w.poll(Duration::ZERO), None);

        swap("v1.0.1+bbbb");
        // Inside the window the file is not looked at.
        assert_eq!(w.poll(Duration::from_secs(3600)), None);
        assert_eq!(w.poll(Duration::ZERO).as_deref(), Some("v1.0.1+bbbb"));
        let told = w.take_notice().expect("told once");
        assert!(told.contains("updated to v1.0.1+bbbb"), "{told}");
        assert!(told.contains("reconnect /mcp to load it"), "{told}");
        assert_eq!(w.take_notice(), None, "and only once");
        assert_eq!(
            w.status(),
            json!({"build": "v1.0.0+aaaa", "stale": true, "installed": "v1.0.1+bbbb"})
        );
        assert_eq!(w.build_and_stale(), ("v1.0.0+aaaa".to_string(), true));

        // Mid-install the path is gone: the verdict stands.
        std::fs::remove_file(&exe).expect("rm");
        assert_eq!(w.poll(Duration::ZERO).as_deref(), Some("v1.0.1+bbbb"));

        // A second deploy is a second notice.
        swap("v1.0.2+cccc");
        assert_eq!(w.poll(Duration::ZERO).as_deref(), Some("v1.0.2+cccc"));
        assert!(w.take_notice().is_some_and(|t| t.contains("v1.0.2+cccc")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A record that straddles two reads is still one record: `stamp_of_file` reads in chunks.
    #[test]
    fn a_stamp_found_across_two_reads_is_one_stamp() {
        let dir = std::env::temp_dir().join(format!("exe-stamp-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("bin");
        // A megabyte first, so the record lands past the reader's first chunk.
        let mut bytes = vec![b'x'; (1 << 20) - 8];
        bytes.extend_from_slice(RECORD.as_bytes());
        std::fs::write(&file, &bytes).expect("write");
        assert_eq!(stamp_of_file(&file).as_deref(), Some(mine()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
