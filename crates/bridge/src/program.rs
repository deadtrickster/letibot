//! What this seat's program says about itself: the Program Status Protocol records its proxy
//! published to the file in `LETIBOT_PROGRAM_STATUS` (`letibot_tools::exec::program_pty`).
//!
//! A bridge is the program's child, so it inherits the variable and reads the file - no socket and
//! no probe of its own. The proxy rewrites the file whole on every change, so one read is one
//! snapshot, and the proxy's pid in it says a snapshot is a live program's and not a crash's.

use std::path::{Path, PathBuf};

use letibot_room::seat::{Pending, PendingKind};
use letibot_tools::exec::program_pty::program_status::{Kind, Record, State};

/// The file a program's proxy publishes to. The proxy writes it; this seat reads it.
pub const STATUS_ENV: &str = letibot_tools::exec::program_pty::STATUS_ENV;

/// Where the proxies publish: under the letibot data directory, beside the rooms' marks.
pub fn status_dir() -> PathBuf {
    crate::rooms::data_dir().join("program-status")
}

/// One snapshot of a program's root record and its live children.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgramStatus {
    /// The proxy that wrote it. Gone, the snapshot is a crash's leftover.
    pub pid: u32,
    /// `idle`, `working`, `done`, `blocked`, `error` or `clear`.
    pub state: String,
    pub kind: String,
    pub msg: String,
    pub app: String,
    /// When the root's state last changed: the turn's start or its end.
    pub since_ms: u64,
    pub at_ms: u64,
    pub children: Vec<ProgramChild>,
}

/// A child record: a subagent or a nested program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgramChild {
    pub id: String,
    pub state: String,
    pub title: String,
    pub msg: String,
}

impl ProgramStatus {
    /// This seat's own program, when it has a proxy and the proxy is still there.
    pub fn of_this_seat() -> Option<ProgramStatus> {
        let path = std::env::var_os(STATUS_ENV)?;
        let status = ProgramStatus::read(Path::new(&path))?;
        status.alive().then_some(status)
    }

    /// The snapshot at `path`, `None` when there is none or it does not parse: a file being written
    /// by a proxy is never half-read, but a hand-edited or older one can be anything.
    pub fn read(path: &Path) -> Option<ProgramStatus> {
        let text = std::fs::read_to_string(path).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        ProgramStatus::from_json(&value)
    }

    pub fn from_json(value: &serde_json::Value) -> Option<ProgramStatus> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let state = text("state");
        if state.is_empty() {
            return None;
        }
        let children = value
            .get("children")
            .and_then(|v| v.as_array())
            .map(|rows| {
                rows.iter()
                    .map(|row| ProgramChild {
                        id: text_of(row, "id"),
                        state: text_of(row, "state"),
                        title: text_of(row, "title"),
                        msg: text_of(row, "msg"),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(ProgramStatus {
            pid: value.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            state,
            kind: text("kind"),
            msg: text("msg"),
            app: text("app"),
            since_ms: value.get("since_ms").and_then(|v| v.as_u64()).unwrap_or(0),
            at_ms: value.get("at_ms").and_then(|v| v.as_u64()).unwrap_or(0),
            children,
        })
    }

    /// The proxy that wrote it is running: `kill(pid, 0)` asks the kernel and signals nothing.
    pub fn alive(&self) -> bool {
        self.pid != 0 && unsafe { libc::kill(self.pid as libc::pid_t, 0) } == 0
    }

    /// A state to say: `clear` is a program that has said nothing and is not to be named.
    pub fn speaks(&self) -> bool {
        !self.state.is_empty() && self.state != "clear"
    }

    /// Parked on a person: a permission card or a question in its own terminal.
    pub fn blocked(&self) -> bool {
        self.state == "blocked"
    }

    /// The record as the terminal crate draws it, so the roster and the pane say the same words.
    pub fn record(&self) -> Record {
        Record {
            id: None,
            state: State::of(&self.state).unwrap_or(State::Clear),
            kind: Kind::of(&self.kind),
            progress: None,
            app: (!self.app.is_empty()).then(|| self.app.clone()),
            title: None,
            msg: (!self.msg.is_empty()).then(|| self.msg.clone()),
        }
    }

    /// One line for a roster row: `working`, `blocked: permission · approve Write: src/lib.rs`.
    pub fn line(&self) -> String {
        self.record().line()
    }

    /// What the seat waits on, when it is blocked in its terminal: an approval or a question.
    pub fn pending(&self) -> Option<Pending> {
        if !self.blocked() {
            return None;
        }
        let kind = match self.kind.as_str() {
            "permission" => PendingKind::Approval,
            "question" => PendingKind::Question,
            _ => PendingKind::Other,
        };
        Some(Pending::new(kind, "", "program-status"))
    }
}

fn text_of(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// The frame that tells the room what this seat is on, with the program's own record when its
/// terminal asked: its state, and for a blocked one the pending ask that makes the seat wait on a
/// person rather than look busy. `None` is a seat whose program was never asked.
pub fn seat_frame_of(
    folder: &Path,
    task: &str,
    program: Option<&ProgramStatus>,
) -> serde_json::Value {
    let root = crate::diff::git(folder, &["rev-parse", "--show-toplevel"])
        .unwrap_or_else(|| folder.display().to_string());
    let (repo, branch) = crate::rooms::checkout_of(folder);
    let (build, stale) = crate::exe_stamp::watch().build_and_stale();
    let mut working = serde_json::Map::new();
    working.insert("row".into(), serde_json::json!(task));
    working.insert("repo".into(), serde_json::json!(repo));
    working.insert("branch".into(), serde_json::json!(branch));
    working.insert("build".into(), serde_json::json!(build));
    working.insert("stale".into(), serde_json::json!(stale));
    let mut facts = serde_json::Map::new();
    if let Some(p) = program.filter(|p| p.speaks()) {
        working.insert("program".into(), serde_json::json!(p.line()));
        if let Some(pending) = p.pending() {
            facts.insert("pending".into(), serde_json::json!([pending]));
        }
        // The program's own clock: a turn is in flight from `working` or `blocked`, and an idle
        // seat has been idle since the program said so. A daemon's own clock wins when it has one.
        match p.state.as_str() {
            "working" | "blocked" => {
                facts.insert("turn_since_ms".into(), serde_json::json!(p.since_ms));
            }
            "idle" | "done" | "error" => {
                facts.insert("idle_since_ms".into(), serde_json::json!(p.since_ms));
            }
            _ => {}
        }
    }
    facts.insert("working".into(), serde_json::Value::Object(working));
    serde_json::json!({
        "type": "seat",
        "root": root,
        "facts": serde_json::Value::Object(facts),
    })
}

/// The line a seat last said about its program: what the bridge compares to say a change at once
/// instead of on its slow poll.
pub fn said_line() -> Option<String> {
    ProgramStatus::of_this_seat().map(|p| p.line())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blocked program is a seat that waits on a person, and the line says what it waits on; an
    /// idle one says it is idle, and a `clear` one says nothing at all.
    #[test]
    fn a_blocked_program_makes_the_seat_wait_and_its_line_names_the_ask() {
        let blocked = ProgramStatus::from_json(&serde_json::json!({
            "pid": std::process::id(),
            "state": "blocked",
            "kind": "permission",
            "msg": "approve Write: src/lib.rs",
            "app": "claude-code",
            "since_ms": 1700,
            "at_ms": 1900,
            "children": [],
        }))
        .expect("a snapshot");
        assert_eq!(
            blocked.line(),
            "blocked: permission \u{b7} approve Write: src/lib.rs"
        );
        assert_eq!(
            blocked.pending(),
            Some(Pending::new(PendingKind::Approval, "", "program-status"))
        );
        assert!(blocked.alive());
        let frame = seat_frame_of(Path::new("/tmp"), "the row", Some(&blocked));
        assert_eq!(frame["type"], "seat");
        assert_eq!(frame["facts"]["working"]["program"], blocked.line());
        assert_eq!(frame["facts"]["pending"][0]["kind"], "approval");
        assert_eq!(frame["facts"]["pending"][0]["ask"], "program-status");
        assert_eq!(frame["facts"]["turn_since_ms"], 1700);

        let idle = ProgramStatus::from_json(&serde_json::json!({
            "pid": std::process::id(), "state": "idle", "since_ms": 1500, "children": [],
        }))
        .expect("a snapshot");
        let frame = seat_frame_of(Path::new("/tmp"), "", Some(&idle));
        assert_eq!(frame["facts"]["working"]["program"], "idle");
        assert!(frame["facts"].get("pending").is_none());
        assert_eq!(frame["facts"]["idle_since_ms"], 1500);

        let clear = ProgramStatus::from_json(&serde_json::json!({ "pid": 1, "state": "clear" }))
            .expect("a snapshot");
        assert!(!clear.speaks());
        let frame = seat_frame_of(Path::new("/tmp"), "", Some(&clear));
        assert!(frame["facts"]["working"].get("program").is_none());
        assert!(frame["facts"].get("idle_since_ms").is_none());

        // A proxy that is gone leaves a snapshot that is no fact about a live seat.
        let gone = ProgramStatus {
            pid: 0,
            state: "working".into(),
            ..ProgramStatus::default()
        };
        assert!(!gone.alive());
    }
}
