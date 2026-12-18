//! The pane board: the packages this bridge holds, the seat's todo rows and the followed
//! transcript, published to a FILE that the plugin's panes read.
//!
//! Until R400 the panes asked for each of those themselves, every five seconds, with
//! `leticode_list` / `leticode_status` / `todos` / `leticode_transcript` calls made over the seat's
//! own MCP connection. The engine reports a plugin's MCP call back into the session, so a seat that
//! had called nothing received a stream of background task completions it never asked for - about a
//! minute of them, for an hour, for a session that had closed hours earlier and answered "no
//! session … is held by this bridge". The followed id lived only in the plugin's own atom, and
//! nothing there dropped it: the branch meant to "say so once" wrote an error and kept polling.
//!
//! So the polling belongs HERE, where the state already is: the bridge folds what the panes show
//! into one small document and writes it, and a pane refresh is a file read. Two rules the fold
//! enforces, neither of which the plugin could enforce on itself:
//!
//! 1. **Only what this bridge holds is polled.** The session list is [`Bridge::list`], so a session
//!    that ended or was dropped is not in the board and is not asked for anything.
//! 2. **A follow that names a session nobody holds is said once and deleted.** The follow request is
//!    a file the plugin writes; the bridge removes it the first time it finds the session gone, so
//!    the stale id cannot outlive the session, a reconnect, or the pane.
//!
//! The plugin finds its board by listing [`dir`] and matching the `cwd` each file names, and the
//! bridge finds its follow requests the same way: one directory and two suffixes are the whole
//! contract, so no key rule is computed twice in two languages.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

pub mod conversation;

/// How often the bridge republishes, while a client is attached. The panes' own cadence before
/// R400; what changes is that a tick costs the seat nothing.
pub const PUBLISH_MS: u64 = 5_000;

/// The suffix of the document a pane reads, and of the request a pane writes. A pane lists the
/// directory and keeps the file whose `cwd` is its own.
pub const BOARD_SUFFIX: &str = ".board.json";
pub const FOLLOW_SUFFIX: &str = ".follow.json";

/// Rows of transcript one fold reads, and how far back a new follow starts - the pane's own
/// numbers, moved to where the read happens. A new follow starts near the END of what the ring
/// holds: whoever clicked a package's name wants the last exchange, not row 0 of a long session.
pub const BATCH_ROWS: u64 = 12;
pub const START_ROWS: u64 = 40;

/// Where the boards and follows live: `<data dir>/panes`. The plugin already reads a directory of
/// JSON the bridge's siblings write (`remote-runs/`), so this is the same shape, not a new one.
pub fn dir() -> PathBuf {
    letibot_paths::data_dir()
        .unwrap_or_else(|| PathBuf::from(".").join("letibot"))
        .join("panes")
}

/// A file name for a folder. The rule is Rust's own and nothing else has to reproduce it: a reader
/// that lists the directory matches on the `cwd` field inside instead.
pub fn slug(cwd: &Path) -> String {
    let s = cwd.display().to_string();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(if c.is_ascii_alphanumeric() { c } else { '-' });
    }
    while out.len() > 1 && out.ends_with('-') {
        out.pop();
    }
    out
}

pub fn board_file(dir: &Path, cwd: &Path) -> PathBuf {
    dir.join(format!("{}{BOARD_SUFFIX}", slug(cwd)))
}

pub fn follow_file(dir: &Path, cwd: &Path) -> PathBuf {
    dir.join(format!("{}{FOLLOW_SUFFIX}", slug(cwd)))
}

/// What the board is built from. A trait so the poll list and its drop rules - the part that was
/// wrong - have one home a test can drive without a daemon, and the bridge is the only real reader.
pub trait Read {
    /// The folder this bridge serves: a follow request for another folder is not this board's.
    fn cwd(&self) -> PathBuf;
    /// The sessions this bridge holds, as `leticode_list` rows. A session that ended or was dropped
    /// is not here, which is the whole of rule 1.
    fn held(&self) -> Vec<Value>;
    /// The fold for one held session, or `None` when it is no longer held.
    fn status(&self, session: &str) -> Option<Value>;
    /// The followed session's transcript rows from `since`, at most `limit` of them, or `None`
    /// when it is no longer held.
    fn transcript(&self, session: &str, since: u64, limit: u64) -> Option<Value>;
    /// The seat's own board, as the `todos` tool answers it.
    fn todos(&self) -> Value;
}

/// One bridge's pane state: the cursor into the followed transcript, and the follow it has already
/// said goodbye to. Kept here rather than in the file so a pass is asked for a session at most once
/// per change of it.
pub struct Polls {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// What the last pass read the transcript of.
    following: Option<String>,
    /// How far into it that read had got. `None` is "not positioned yet": the first read of a
    /// follow this pass has just found starts from the end of the ring instead of from row 0.
    cursor: Option<u64>,
    /// The follow already reported as ended. Cleared when the request goes away, so a later follow
    /// of the same id - a real one, by a person - is answered again.
    said_gone: Option<String>,
    /// The conversation folded from the rows read so far, kept here so the pane never appends the
    /// same board batch twice.
    conversation: conversation::Conversation,
}

impl Polls {
    pub fn new() -> Polls {
        Polls::default()
    }

    /// Fold one board and write it. Returns what was written, which is what a test reads.
    ///
    /// `now_ms` is the caller's clock, so a test fixes the timestamp instead of racing it.
    pub fn publish(&self, src: &dyn Read, at: &Path, now_ms: u64) -> Value {
        let cwd = src.cwd();
        let held = src.held();
        let mut sessions = Vec::with_capacity(held.len());
        for row in held.iter() {
            let mut row = row.clone();
            let session = row["session"].as_str().unwrap_or_default().to_string();
            // A closed session is listed (the pane shows what finished) and asked for NOTHING:
            // there is no head to ask, and asking is how a seat got a failure per dead id per tick.
            if !is_closed(&row)
                && let Some(status) = src.status(&session)
            {
                row["status"] = status;
            }
            sessions.push(row);
        }

        let mut board = json!({
            "cwd": cwd.display().to_string(),
            "at": now_ms,
            "handle": crate::rooms::printed_handle(),
            "sessions": sessions,
            "todos": src.todos(),
        });

        // The follow: the plugin's request, honoured only while the session is held and open.
        let request = read_follow(&at.join(follow_file_name(&cwd)), cwd.as_path());
        // Decided under the lock, acted on after it: the mutex is not held across a filesystem call,
        // and a guard dropped in one arm must not be dropped a second time at the end.
        let drop_request = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match request {
                Some(want) => {
                    if inner.following.as_deref() != Some(want.as_str()) {
                        inner.following = Some(want.clone());
                        inner.cursor = None;
                        inner.conversation.reset();
                    }
                    let open = held
                        .iter()
                        .any(|r| r["session"].as_str() == Some(want.as_str()) && !is_closed(r));
                    if open {
                        inner.said_gone = None;
                        // One probe of how many rows the ring holds, once per follow; every pass
                        // after it reads from the cursor the last read left.
                        if inner.cursor.is_none() {
                            let total = src
                                .transcript(&want, 0, 1)
                                .and_then(|p| p["rows_total"].as_u64())
                                .unwrap_or(0);
                            inner.cursor = Some(total.saturating_sub(START_ROWS));
                        }
                        let since = inner.cursor.unwrap_or(0);
                        match src.transcript(&want, since, BATCH_ROWS) {
                            Some(rows) => {
                                inner.cursor = Some(rows["next"].as_u64().unwrap_or(since));
                                if let Some(raw) = rows["rows"].as_array() {
                                    inner.conversation.apply(raw);
                                }
                                board["conversation"] = inner.conversation.to_json();
                                board["transcript"] = rows;
                            }
                            // Refused between the list and the read: the row stays as it was and the
                            // next pass sees it gone from the list. Said in the board, not as an error.
                            None => {
                                board["said"] = json!(format!(
                                    "`{want}` was held when this pass started and is not now"
                                ));
                            }
                        }
                        false
                    } else if inner.said_gone.as_deref() != Some(want.as_str()) {
                        // Once. Then the request is deleted, so the id is not in anyone's poll list -
                        // not the bridge's, and not the plugin's, which clears its own on this word.
                        inner.said_gone = Some(want.clone());
                        inner.following = None;
                        inner.cursor = None;
                        inner.conversation.reset();
                        board["unfollowed"] = json!(want);
                        true
                    } else {
                        // Already said, and the request is still there: poll nothing, say nothing.
                        inner.following = None;
                        inner.cursor = None;
                        inner.conversation.reset();
                        false
                    }
                }
                None => {
                    // No request: nothing to fold and nothing to say. Forgetting the cursor here is
                    // what lets a later follow of the same id - a real one, by a person - start over.
                    inner.following = None;
                    inner.cursor = None;
                    inner.said_gone = None;
                    inner.conversation.reset();
                    false
                }
            }
        };
        if drop_request {
            let _ = std::fs::remove_file(at.join(follow_file_name(&cwd)));
        }

        let file = at.join(board_file_name(&cwd));
        if let Err(why) = write_json(&file, &board) {
            // A board that could not be written is a pane that keeps its last answer, which is
            // worse than a stale one only if nobody says why: the caller's stderr says it.
            eprintln!("letibot-mcp: the pane board could not be written to {file:?}: {why}");
        }
        board
    }
}

impl Default for Polls {
    fn default() -> Self {
        Polls {
            inner: Mutex::new(Inner::default()),
        }
    }
}

fn board_file_name(cwd: &Path) -> String {
    format!("{}{BOARD_SUFFIX}", slug(cwd))
}

fn follow_file_name(cwd: &Path) -> String {
    format!("{}{FOLLOW_SUFFIX}", slug(cwd))
}

/// Whether a listing row names a session whose connection ended. `leticode_list` writes `closed`
/// as `null` or the daemon's reason for the goodbye; a row spelled with a `true` means the same.
/// Either way there is nothing behind it to ask, and asking is the flood R400 was.
fn is_closed(row: &Value) -> bool {
    matches!(row["closed"].as_bool(), Some(true)) || row["closed"].as_str().is_some()
}

/// The plugin's follow request: `{ "cwd": …, "session": … }`. A file that does not parse, or names
/// another folder, is not this board's follow - and is left alone for the folder it belongs to.
fn read_follow(file: &Path, cwd: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let got: Value = serde_json::from_str(&text).ok()?;
    let named = got["cwd"].as_str()?;
    if !same_folder(named, cwd) {
        return None;
    }
    let session = got["session"].as_str()?;
    (!session.is_empty()).then(|| session.to_string())
}

/// The same folder at both spellings: the pane asks the shell where it is and the bridge asks the
/// process, which agree unless one of them resolved a symlink the other kept.
fn same_folder(named: &str, cwd: &Path) -> bool {
    let other = Path::new(named);
    if other == cwd {
        return true;
    }
    // Two folders that both exist can be one folder by another spelling; two that do not exist are
    // not, which is why the pair is matched rather than compared as errors.
    match (other.canonicalize(), cwd.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Write-and-rename, so a pane that reads while this is happening sees the old board or the new
/// one, never half of either.
fn write_json(file: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap_or_default())?;
    std::fs::rename(&tmp, file)
}

// ---------------------------------------------------------------------------------------------
// The bridge as a reader. Every one of these is what the tool of the same name already answered;
// what changed is who asks, and how often.
impl Read for crate::tools::Bridge {
    fn cwd(&self) -> PathBuf {
        crate::rooms::cwd()
    }

    fn held(&self) -> Vec<Value> {
        // `list` re-derives the seat's holds from the store, which is what a reconnected bridge
        // needs; it is the same call the plugin made on this cadence, now made once.
        self.list()["sessions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn status(&self, session: &str) -> Option<Value> {
        self.status(session).ok()
    }

    fn transcript(&self, session: &str, since: u64, limit: u64) -> Option<Value> {
        // Reasoning rides the pane's read so the conversation can count thinking lines.
        self.transcript(session, Some(since), Some(limit), true)
            .ok()
    }

    fn todos(&self) -> Value {
        self.seat()
            .map(|s| s.board_json())
            .unwrap_or_else(|why| json!({ "rows": [], "said": why }))
    }
}

/// The publisher a bridge runs for its client's life: fold, write, wait. It ends when `done` does,
/// which is the signal the stdio writer thread ends on too - so a seat that goes away leaves no
/// thread behind it asking a daemon anything.
pub fn serve<R: Read>(polls: &Polls, src: &R, at: &Path, done: &AtomicBool) {
    while !done.load(Ordering::SeqCst) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        polls.publish(src, at, now);
        // Slept in small steps: a stop is answered in a fifth of a second, not a whole tick later.
        let step = Duration::from_millis(200);
        let mut waited = 0;
        while waited < PUBLISH_MS && !done.load(Ordering::SeqCst) {
            std::thread::sleep(step);
            waited += step.as_millis() as u64;
        }
    }
}

#[cfg(test)]
mod tests;
