//! A Claude Code seat's todo board (`docs/seat-todo.md`). `todo`'s class - mutable metadata about a
//! conversation, replaced whole, riding no chain - with a `seat` where that table has a
//! `session_id`: the seat is not a session, so this table has no foreign key and no cascade.

use rusqlite::{OptionalExtension, params};

use super::{Result, Store, TodoItem};

pub const SEAT_TODO_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS seat_todo (
    seat        TEXT PRIMARY KEY,
    todos_json  TEXT NOT NULL,   -- JSON array of {content, status, by, needs}
    updated_ms  INTEGER NOT NULL,
    changed_json TEXT NOT NULL DEFAULT '{}'   -- {content: unix ms} each row last changed
);
"#;

/// A seat's background jobs: `job`'s class keyed by `seat`, since a seat is not a session and has no
/// row for a foreign key. Upserted per handle, as a job has one state at a time. `start` is
/// `/proc/<pid>/stat`'s `starttime`, the half of a pid that survives reuse.
pub const SEAT_JOB_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS seat_job (
    seat       TEXT NOT NULL,
    handle     TEXT NOT NULL,
    command    TEXT NOT NULL,
    cwd        TEXT NOT NULL,
    name       TEXT NOT NULL DEFAULT '',
    pid        INTEGER NOT NULL DEFAULT 0,
    start      INTEGER NOT NULL DEFAULT 0,
    log        TEXT NOT NULL DEFAULT '',
    state      TEXT NOT NULL,
    started_ms INTEGER NOT NULL,
    ended_ms   INTEGER NOT NULL DEFAULT 0,
    elapsed_ms INTEGER NOT NULL DEFAULT 0,
    produced   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (seat, handle)
);
"#;

/// One job a seat started, as the store keeps it. `state` is the listing's own word - `running`
/// until the process ends, then what it ended with (`exited 0`, `killed`, `lost`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SeatJob {
    pub handle: String,
    /// The argv, as one line, for a reader: the row the seat asked for.
    pub command: String,
    pub cwd: String,
    /// The short name the seat gave it, or nothing.
    pub name: String,
    pub pid: u32,
    /// `/proc/<pid>/stat`'s `starttime`: a pid with another start time is another process.
    pub start: u64,
    /// Where its output went.
    pub log: String,
    pub state: String,
    pub started_ms: i64,
    /// When it ended, and how long it ran - zero while it has not.
    pub ended_ms: i64,
    pub elapsed_ms: u64,
    /// Bytes it wrote, read at settlement.
    pub produced: u64,
}

/// A seat job's command line as a reader may see it: every `NAME=value` token is masked to
/// `NAME=***` - the name is shown, the value never is - and nothing else in the line is touched,
/// because an argument is what was run. `env SSH_AUTH_SOCK=/… ssh -A …` is the case this exists
/// for: a value printed to a chat, a head and a log is a value given away.
pub fn masked_command(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while !rest.is_empty() {
        let ws = rest.len() - rest.trim_start().len();
        out.push_str(&rest[..ws]);
        rest = &rest[ws..];
        if rest.is_empty() {
            break;
        }
        let end = token_end(rest);
        let (token, tail) = rest.split_at(end);
        out.push_str(&mask_token(token));
        rest = tail;
    }
    out
}

/// One whitespace-delimited token's end, a quoted value kept whole so a space inside it does not
/// split the assignment in two.
fn token_end(s: &str) -> usize {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => return i,
            None => {}
        }
    }
    s.len()
}

/// `NAME=value` with an environment-shaped name masked to `NAME=***`; anything else - a bare word,
/// `--flag=value`, `a=b=c` with a name that is not one - is left as it was written.
fn mask_token(token: &str) -> String {
    let Some((name, _)) = token.split_once('=') else {
        return token.to_string();
    };
    let mut chars = name.chars();
    let named = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if named {
        format!("{name}=***")
    } else {
        token.to_string()
    }
}

impl Store {
    /// The seat's board as it was last written - empty for a seat that never wrote one, which is
    /// the same state as a board it left empty.
    pub fn seat_todos(&self, seat: &str) -> Result<Vec<TodoItem>> {
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT todos_json FROM seat_todo WHERE seat = ?1",
                params![seat],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json
            .map(|j| serde_json::from_str(&j))
            .transpose()?
            .unwrap_or_default())
    }

    /// Replace the seat's board whole, for `put_todos`' reason: a board is what it is now, not a
    /// sequence of edits.
    pub fn put_seat_todos(&self, seat: &str, todos: &[TodoItem]) -> Result<()> {
        self.put_board("seat_todo", "seat", seat, todos)
    }

    /// File the board written under `from` under `to`, and only when `to` has none: a seat that has
    /// changed the name it writes by is one board, and the one it wrote before is not lost. `false`
    /// when there was nothing under `from`, or `to` already had a board of its own.
    pub fn move_seat_board(&self, from: &str, to: &str) -> Result<bool> {
        if from == to || self.seat_board(to)?.is_some() {
            return Ok(false);
        }
        let moved = self.exec(
            "UPDATE seat_todo SET seat = ?2 WHERE seat = ?1
             AND NOT EXISTS (SELECT 1 FROM seat_todo WHERE seat = ?2)",
            params![from, to],
        )?;
        Ok(moved > 0)
    }

    /// The seat's board as a ROW that is there, not `[]` for a seat that never wrote one: another
    /// board's `todo` wait is freed by a row it names being gone, so a seat with no board must not
    /// read as a seat whose board is empty.
    pub fn seat_board(&self, seat: &str) -> Result<Option<Vec<TodoItem>>> {
        let exists: Option<i64> = self
            .conn()
            .query_row(
                "SELECT 1 FROM seat_todo WHERE seat = ?1",
                params![seat],
                |r| r.get(0),
            )
            .optional()?;
        match exists {
            Some(_) => self.seat_todos(seat).map(Some),
            None => Ok(None),
        }
    }

    /// Every seat's board, by handle, for a head's pane: a seat is not a session, so this is the
    /// only read that finds one. A row per seat, in the handles' own order, each with its edges.
    pub fn seat_boards(&self) -> Result<Vec<(String, Vec<TodoItem>)>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT seat, todos_json FROM seat_todo ORDER BY seat")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (seat, json) = row?;
            out.push((seat, serde_json::from_str(&json)?));
        }
        Ok(out)
    }

    /// When each seat's board was last written, by handle.
    pub fn seat_boards_updated(&self) -> Result<Vec<(String, u64)>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT seat, updated_ms FROM seat_todo ORDER BY seat")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (seat, at) = row?;
            out.push((seat, u64::try_from(at).unwrap_or(0)));
        }
        Ok(out)
    }

    /// Every job this seat has recorded, oldest first. A `running` row of a bridge that died with
    /// the job still up is kept as it was written: the store says what happened, and the process
    /// table says whether it still runs.
    pub fn seat_jobs(&self, seat: &str) -> Result<Vec<SeatJob>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT handle, command, cwd, name, pid, start, log, state, started_ms, ended_ms,
                    elapsed_ms, produced
               FROM seat_job WHERE seat = ?1 ORDER BY started_ms, handle",
        )?;
        let rows = st.query_map(params![seat], |r| {
            Ok(SeatJob {
                handle: r.get(0)?,
                command: r.get(1)?,
                cwd: r.get(2)?,
                name: r.get(3)?,
                pid: r.get::<_, i64>(4)? as u32,
                start: r.get::<_, i64>(5)? as u64,
                log: r.get(6)?,
                state: r.get(7)?,
                started_ms: r.get(8)?,
                ended_ms: r.get(9)?,
                elapsed_ms: r.get::<_, i64>(10)? as u64,
                produced: r.get::<_, i64>(11)? as u64,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Write one job's row, replacing that handle's last one: [`Store::put_job`]'s contract, one
    /// table over.
    pub fn put_seat_job(&self, seat: &str, job: &SeatJob) -> Result<()> {
        self.exec(
            "INSERT INTO seat_job
               (seat, handle, command, cwd, name, pid, start, log, state, started_ms, ended_ms,
                elapsed_ms, produced)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(seat, handle) DO UPDATE SET
               command = ?3, cwd = ?4, name = ?5, pid = ?6, start = ?7, log = ?8, state = ?9,
               started_ms = ?10, ended_ms = ?11, elapsed_ms = ?12, produced = ?13",
            params![
                seat,
                job.handle,
                job.command,
                job.cwd,
                job.name,
                job.pid as i64,
                job.start as i64,
                job.log,
                job.state,
                job.started_ms,
                job.ended_ms,
                job.elapsed_ms as i64,
                job.produced as i64
            ],
        )?;
        Ok(())
    }

    /// File every job recorded under `from` under `to`, and only where `to` holds no row for that
    /// handle: a seat whose key moved keeps the jobs it started before - the one row a reader
    /// names - and takes no row another seat already wrote under the new key.
    pub fn move_seat_jobs(&self, from: &str, to: &str) -> Result<usize> {
        if from == to || from.is_empty() || to.is_empty() {
            return Ok(0);
        }
        Ok(self.exec(
            "UPDATE seat_job SET seat = ?2
              WHERE seat = ?1
                AND NOT EXISTS (SELECT 1 FROM seat_job AS t WHERE t.seat = ?2 AND t.handle = seat_job.handle)",
            params![from, to],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{TodoBy, TodoNeed, TodoStatus};

    fn row(content: &str) -> TodoItem {
        TodoItem {
            content: content.into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: vec![TodoNeed::Child {
                id: "s-package".into(),
            }],
            priority: None,
            raised_by: None,
        }
    }

    /// A seat's rows go in and come back with their edges, replaced whole: the wait on a package is
    /// half of what a board IS, and a restart that lost it would silent the row.
    #[test]
    fn a_seats_rows_are_written_replaced_and_read_back() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.seat_todos("cc@proj").unwrap().is_empty());
        let row = row("collect the package");
        s.put_seat_todos("cc@proj", std::slice::from_ref(&row))
            .unwrap();
        assert_eq!(s.seat_todos("cc@proj").unwrap(), vec![row.clone()]);
        assert!(
            s.seat_todos("cc@other").unwrap().is_empty(),
            "a seat's board is its own"
        );
        // Two seats, two boards: the primary key is the handle and not one shared row.
        s.put_seat_todos("cc@other", std::slice::from_ref(&row))
            .unwrap();
        assert_eq!(s.seat_todos("cc@proj").unwrap().len(), 1);
        s.put_seat_todos("cc@proj", &[]).unwrap();
        assert!(s.seat_todos("cc@proj").unwrap().is_empty());
        assert_eq!(
            s.seat_todos("cc@other").unwrap().len(),
            1,
            "one seat's write never reaches another's board"
        );
    }

    /// A seat that starts writing under another name - its id instead of the handle it speaks as -
    /// keeps the board it wrote, and never takes one another seat already has.
    #[test]
    fn a_board_moves_to_the_name_its_seat_writes_under_now() {
        let s = Store::open_in_memory().unwrap();
        let row = row("collect the package");
        s.put_seat_todos("cc@proj", std::slice::from_ref(&row))
            .unwrap();
        assert!(s.move_seat_board("cc@proj", "lab2x1/cc-1").unwrap());
        assert_eq!(
            s.seat_board("lab2x1/cc-1").unwrap(),
            Some(vec![row.clone()])
        );
        assert_eq!(
            s.seat_board("cc@proj").unwrap(),
            None,
            "the old key is gone"
        );
        // Nothing to move, so nothing happens; and a key that already has a board is not taken.
        assert!(!s.move_seat_board("cc@proj", "lab2x1/cc-1").unwrap());
        s.put_seat_todos("cc@other", std::slice::from_ref(&row))
            .unwrap();
        s.put_seat_todos("lab2x1/cc-2", &[]).unwrap();
        assert!(!s.move_seat_board("cc@other", "lab2x1/cc-2").unwrap());
        assert_eq!(s.seat_todos("cc@other").unwrap().len(), 1, "not moved");
    }

    /// Every seat's board comes back by handle, so a head that asks once draws all of them: the
    /// board the seat wrote, with its edges, and nothing invented for a seat that wrote none.
    #[test]
    fn the_seats_boards_are_listed_by_handle() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.seat_boards().unwrap().is_empty(), "no seat, no board");
        s.put_seat_todos("cc@proj", std::slice::from_ref(&row("collect")))
            .unwrap();
        s.put_seat_todos("cc@other", std::slice::from_ref(&row("wait for CI")))
            .unwrap();
        let boards = s.seat_boards().unwrap();
        let names: Vec<&str> = boards.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(names, vec!["cc@other", "cc@proj"], "one row per seat");
        assert_eq!(
            boards[1].1,
            vec![row("collect")],
            "the rows keep the wait on the package"
        );
    }

    /// A store from before v41 gains the table on its next open, and a seat's rows written into it
    /// are read back by another connection: the restart a bridge takes between two MCP runs.
    #[test]
    fn a_v40_store_gains_the_seat_table_and_keeps_a_seats_rows() {
        let path = std::env::temp_dir().join(format!(
            "letibot-seat-todo-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _clean = Clean(path.clone());
        {
            let s = Store::open(&path).unwrap();
            s.put_seat_todos("cc@proj", &[row("keep me")]).unwrap();
        }
        {
            // Back to a store that predates the table, the way one on disk from an older bridge is.
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute("DROP TABLE seat_todo", []).unwrap();
            c.execute("UPDATE schema_version SET version = 40", [])
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert!(
            s.seat_todos("cc@proj").unwrap().is_empty(),
            "the table came back, empty"
        );
        s.put_seat_todos("cc@proj", &[row("keep me")]).unwrap();
        let next_bridge = Store::open_private(&path).unwrap();
        assert_eq!(
            next_bridge.seat_todos("cc@proj").unwrap(),
            vec![row("keep me")],
            "a connection of its own - the next bridge - reads what was written"
        );
    }

    fn job(handle: &str, state: &str) -> SeatJob {
        SeatJob {
            handle: handle.into(),
            command: "scripts/correctness_gate.sh --ratchet 0".into(),
            cwd: "/w".into(),
            name: "gate".into(),
            pid: 4242,
            start: 991177,
            log: "/run/letibot/gate.log".into(),
            state: state.into(),
            started_ms: 1_700_000_000_000,
            ended_ms: 0,
            elapsed_ms: 0,
            produced: 0,
        }
    }

    /// A seat's own jobs are written and read back, and a settlement is the same row moved: one
    /// state at a time, the pid's start time kept beside it so a reused pid is not this job.
    #[test]
    fn a_seats_jobs_are_written_and_their_settlement_is_the_same_row() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.seat_jobs("cc@proj").unwrap().is_empty());
        s.put_seat_job("cc@proj", &job("j9", "running")).unwrap();
        assert_eq!(s.seat_jobs("cc@proj").unwrap(), vec![job("j9", "running")]);
        assert!(
            s.seat_jobs("cc@other").unwrap().is_empty(),
            "a seat's jobs are its own"
        );
        let mut ended = job("j9", "exited 0");
        ended.ended_ms = 1_700_000_000_500;
        ended.elapsed_ms = 500;
        ended.produced = 42;
        s.put_seat_job("cc@proj", &ended).unwrap();
        assert_eq!(
            s.seat_jobs("cc@proj").unwrap(),
            vec![ended],
            "one row per handle, moved - not a second job"
        );
    }

    /// A v41 store, without this table, gains it on its next open, and the
    /// next bridge reads what was written into it.
    #[test]
    fn a_v41_store_gains_the_seat_job_table() {
        let path = std::env::temp_dir().join(format!(
            "letibot-seat-job-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _clean = Clean(path.clone());
        {
            let s = Store::open(&path).unwrap();
            s.put_seat_job("cc@proj", &job("j9", "running")).unwrap();
        }
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute("DROP TABLE seat_job", []).unwrap();
            c.execute("UPDATE schema_version SET version = 41", [])
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert!(
            s.seat_jobs("cc@proj").unwrap().is_empty(),
            "the table came back, empty"
        );
        s.put_seat_job("cc@proj", &job("j9", "running")).unwrap();
        let next_bridge = Store::open_private(&path).unwrap();
        assert_eq!(
            next_bridge.seat_jobs("cc@proj").unwrap(),
            vec![job("j9", "running")],
            "a connection of its own - the next bridge - reads what was written"
        );
    }

    /// The jobs a seat recorded under its handle move to the key it writes under now - its stable
    /// seat id, the one its board is under - and a handle the new key already holds is not taken.
    #[test]
    fn a_seats_jobs_move_to_the_key_its_seat_writes_under_now() {
        let s = Store::open_in_memory().unwrap();
        s.put_seat_job("cc@proj", &job("j9", "running")).unwrap();
        s.put_seat_job("cc@proj", &job("j10", "exited 0")).unwrap();
        assert_eq!(s.move_seat_jobs("cc@proj", "lab2x1/cc-1").unwrap(), 2);
        assert!(
            s.seat_jobs("cc@proj").unwrap().is_empty(),
            "the old key is gone"
        );
        let moved = s.seat_jobs("lab2x1/cc-1").unwrap();
        let mut handles: Vec<&str> = moved.iter().map(|j| j.handle.as_str()).collect();
        handles.sort_unstable();
        assert_eq!(
            handles,
            vec!["j10", "j9"],
            "both jobs came along, under the new key"
        );
        // Nothing to move, so nothing happens; and a handle the new key already has is kept as it is.
        assert_eq!(s.move_seat_jobs("cc@proj", "lab2x1/cc-1").unwrap(), 0);
        s.put_seat_job("cc@other", &job("j9", "running")).unwrap();
        s.put_seat_job("lab2x1/cc-2", &job("j9", "exited 0"))
            .unwrap();
        assert_eq!(s.move_seat_jobs("cc@other", "lab2x1/cc-2").unwrap(), 0);
        assert_eq!(
            s.seat_jobs("lab2x1/cc-2").unwrap(),
            vec![job("j9", "exited 0")],
            "the row another seat already wrote under the new key stays"
        );
        assert_eq!(
            s.seat_jobs("cc@other").unwrap(),
            vec![job("j9", "running")],
            "and the row it did not move is not lost"
        );
    }

    /// A command line shows the environment's NAMES and never its values: every `NAME=value` token
    /// is `NAME=***`, and an argument that is not an assignment is what was run.
    #[test]
    fn a_command_line_shows_env_names_and_never_their_values() {
        assert_eq!(
            masked_command(
                "env SSH_AUTH_SOCK=/home/dead/.ssh/agent.sock ssh -A lab1x2 nice -n 10 \
                 ~/pull-from-lu3.sh"
            ),
            "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh"
        );
        assert_eq!(
            masked_command("FOO=1 BAR=baz cmd --flag=value --path=/a/b"),
            "FOO=*** BAR=*** cmd --flag=value --path=/a/b"
        );
        assert_eq!(
            masked_command("FOO=\"two words\" cmd"),
            "FOO=*** cmd",
            "a quoted value with a space in it is one assignment"
        );
        assert_eq!(
            masked_command("bash -c sleep 110; exec x.sh"),
            "bash -c sleep 110; exec x.sh"
        );
        assert_eq!(masked_command(""), "");
        assert_eq!(masked_command("  leading  spaces  "), "  leading  spaces  ");
    }
}
