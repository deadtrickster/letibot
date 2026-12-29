//! When each board row last changed: its status, its waits or its `when`. A board is one JSON blob
//! replaced whole, so the time lives beside it in `changed_json`, a map from a row's words (its one
//! key) to unix ms, kept by the write and read back complete.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};

use super::{Result, Store, TodoItem, TodoNeed, now_ms};

/// A board's per-row change times, by the row's exact `content`.
pub type RowChanged = BTreeMap<String, u64>;

/// The two tables a board lives in and the column each is keyed by.
const TABLES: [(&str, &str); 2] = [("todo", "session_id"), ("seat_todo", "seat")];

/// A row with no recorded change: its newest dated wait, else when its board was written.
pub fn backfill(row: &TodoItem, board_ms: u64) -> u64 {
    row.needs
        .iter()
        .filter_map(|n| match n {
            TodoNeed::External { since_ms, .. } => *since_ms,
            _ => None,
        })
        .max()
        .unwrap_or(board_ms)
}

/// Every row's time: the recorded one, else [`backfill`]. A row an older writer added has none.
pub fn complete(rows: &[TodoItem], map: &RowChanged, board_ms: u64) -> RowChanged {
    rows.iter()
        .map(|r| {
            let at = map
                .get(&r.content)
                .copied()
                .unwrap_or_else(|| backfill(r, board_ms));
            (r.content.clone(), at)
        })
        .collect()
}

/// The map a write leaves: a row whose status, waits and `when` are as before keeps its time,
/// any other row changed `now`.
pub fn stamp(
    old_rows: &[TodoItem],
    old: &RowChanged,
    old_board_ms: u64,
    new_rows: &[TodoItem],
    now: u64,
) -> RowChanged {
    let old = complete(old_rows, old, old_board_ms);
    new_rows
        .iter()
        .map(|r| {
            let same = old_rows
                .iter()
                .find(|o| o.content == r.content)
                .filter(|o| o.status == r.status && o.needs == r.needs && o.when == r.when);
            let at = same
                .and_then(|_| old.get(&r.content).copied())
                .unwrap_or(now);
            (r.content.clone(), at)
        })
        .collect()
}

fn parse_map(json: &str) -> RowChanged {
    serde_json::from_str(json).unwrap_or_default()
}

impl Store {
    /// Replace a board whole and move its change times with it, in one transaction.
    pub(super) fn put_board(
        &self,
        table: &str,
        col: &str,
        key: &str,
        todos: &[TodoItem],
    ) -> Result<()> {
        let now = now_ms();
        let todos_json = serde_json::to_string(todos)?;
        self.write_tx_at(table, |tx| {
            let prev: Option<(String, String, i64)> = tx
                .query_row(
                    &format!(
                        "SELECT todos_json, changed_json, updated_ms FROM {table} WHERE {col} = ?1"
                    ),
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let changed = match &prev {
                Some((rows, map, at)) => {
                    let old_rows: Vec<TodoItem> = serde_json::from_str(rows).unwrap_or_default();
                    let at = u64::try_from(*at).unwrap_or(0);
                    stamp(&old_rows, &parse_map(map), at, todos, now as u64)
                }
                None => stamp(&[], &RowChanged::new(), 0, todos, now as u64),
            };
            tx.execute(
                &format!(
                    "INSERT INTO {table} ({col}, todos_json, updated_ms, changed_json)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT({col}) DO UPDATE SET
                       todos_json = ?2, updated_ms = ?3, changed_json = ?4"
                ),
                params![key, todos_json, now, serde_json::to_string(&changed)?],
            )?;
            Ok(())
        })
    }

    /// A board's per-row change times, complete; empty for a board never written.
    fn board_changed(&self, table: &str, col: &str, key: &str) -> Result<RowChanged> {
        let row: Option<(String, String, i64)> = self
            .at(table)
            .query_row(
                &format!(
                    "SELECT todos_json, changed_json, updated_ms FROM {table} WHERE {col} = ?1"
                ),
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((rows, map, at)) = row else {
            return Ok(RowChanged::new());
        };
        let rows: Vec<TodoItem> = serde_json::from_str(&rows)?;
        Ok(complete(
            &rows,
            &parse_map(&map),
            u64::try_from(at).unwrap_or(0),
        ))
    }

    /// When each row of a session's board last changed.
    pub fn todos_changed(&self, session_id: &str) -> Result<RowChanged> {
        self.board_changed("todo", "session_id", session_id)
    }

    /// When each row of a seat's board last changed.
    pub fn seat_todos_changed(&self, seat: &str) -> Result<RowChanged> {
        self.board_changed("seat_todo", "seat", seat)
    }

    /// Every seat board's per-row change times, by handle.
    pub fn seat_boards_changed(&self) -> Result<Vec<(String, RowChanged)>> {
        let conn = self.at("seat_todo");
        let mut st = conn.prepare(
            "SELECT seat, todos_json, changed_json, updated_ms FROM seat_todo ORDER BY seat",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seat, todos, map, at) = row?;
            let todos: Vec<TodoItem> = serde_json::from_str(&todos)?;
            let at = u64::try_from(at).unwrap_or(0);
            out.push((seat, complete(&todos, &parse_map(&map), at)));
        }
        Ok(out)
    }

    /// v78: `changed_json` on both board tables, filled per row by [`backfill`]. Guarded by the
    /// table, which a split file may not hold, and by the column, so an interrupted arm reruns.
    pub(super) fn add_row_changed(&self) -> Result<()> {
        for (table, col) in TABLES {
            if !self.probe_with(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                &[&table],
            )? {
                continue;
            }
            self.add_missing(table, &[("changed_json", "TEXT NOT NULL DEFAULT '{}'")])?;
            let rows: Vec<(String, String, String, i64)> = {
                let conn = self.conn();
                let mut st = conn.prepare(&format!(
                    "SELECT {col}, todos_json, changed_json, updated_ms FROM {table}"
                ))?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (key, todos, map, at) in rows {
                let Ok(todos) = serde_json::from_str::<Vec<TodoItem>>(&todos) else {
                    continue;
                };
                let filled = complete(&todos, &parse_map(&map), u64::try_from(at).unwrap_or(0));
                self.conn().execute(
                    &format!("UPDATE {table} SET changed_json = ?2 WHERE {col} = ?1"),
                    params![key, serde_json::to_string(&filled)?],
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{TodoBy, TodoStatus};

    fn row(content: &str, status: TodoStatus, needs: Vec<TodoNeed>) -> TodoItem {
        TodoItem {
            content: content.into(),
            status,
            by: TodoBy::Model,
            when: None,
            needs,
            priority: None,
            raised_by: None,
        }
    }

    fn external(since: u64) -> TodoNeed {
        TodoNeed::External {
            what: "review".into(),
            since_ms: Some(since),
        }
    }

    /// A row keeps its time while its status and waits stay; a moved, rewaited or new row is now.
    #[test]
    fn a_row_changes_when_its_status_or_waits_do() {
        let old = vec![
            row("same", TodoStatus::Pending, vec![]),
            row("moved", TodoStatus::Pending, vec![]),
            row("rewaited", TodoStatus::Pending, vec![]),
        ];
        let map: RowChanged = [("same".into(), 10), ("moved".into(), 10)].into();
        let new = vec![
            row("same", TodoStatus::Pending, vec![]),
            row("moved", TodoStatus::Completed, vec![]),
            row("rewaited", TodoStatus::Pending, vec![external(5)]),
            row("new", TodoStatus::Pending, vec![]),
        ];
        let out = stamp(&old, &map, 7, &new, 99);
        assert_eq!(out["same"], 10);
        assert_eq!(out["moved"], 99);
        assert_eq!(out["rewaited"], 99);
        assert_eq!(out["new"], 99);
        // An unchanged row the map never held takes the backfill, not now.
        let kept = stamp(&old, &RowChanged::new(), 7, &old, 99);
        assert_eq!(kept["rewaited"], 7);
    }

    /// The backfill is the newest dated wait, else the board's write time.
    #[test]
    fn a_row_with_no_time_reads_its_newest_wait_or_the_board_write() {
        let waited = row("w", TodoStatus::Pending, vec![external(3), external(8)]);
        assert_eq!(backfill(&waited, 100), 8);
        assert_eq!(backfill(&row("p", TodoStatus::Pending, vec![]), 100), 100);
    }

    /// The store keeps a row's time across a rewrite that leaves it alone and moves it on a change.
    #[test]
    fn the_store_keeps_an_untouched_rows_time_across_writes() {
        let s = Store::open_in_memory().unwrap();
        let a = row("a", TodoStatus::Pending, vec![]);
        let b = row("b", TodoStatus::Pending, vec![]);
        s.put_seat_todos("cc@p", &[a.clone(), b.clone()]).unwrap();
        s.connection()
            .execute(
                "UPDATE seat_todo SET changed_json = '{\"a\":5,\"b\":5}' WHERE seat = 'cc@p'",
                [],
            )
            .unwrap();
        let mut b2 = b.clone();
        b2.status = TodoStatus::InProgress;
        let before = now_ms() as u64;
        s.put_seat_todos("cc@p", &[a.clone(), b2]).unwrap();
        let got = s.seat_todos_changed("cc@p").unwrap();
        assert_eq!(got["a"], 5, "untouched");
        assert!(got["b"] >= before, "moved to in_progress: {}", got["b"]);
        assert_eq!(s.seat_boards_changed().unwrap(), vec![("cc@p".into(), got)]);
        assert!(s.seat_todos_changed("cc@none").unwrap().is_empty());
    }

    /// A v77 store gains the column on both tables, each row filled from its newest dated wait or
    /// the board's write time; an old writer's row with no entry reads its backfill too.
    #[test]
    fn a_v77_store_gains_row_change_times_backfilled() {
        let path = std::env::temp_dir().join(format!(
            "letibot-row-changed-{}-{}.db",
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
        let rows = vec![
            row("waits", TodoStatus::Pending, vec![external(1_000)]),
            row("plain", TodoStatus::Pending, vec![]),
        ];
        {
            let s = Store::open(&path).unwrap();
            s.put_seat_todos("cc@p", &rows).unwrap();
        }
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "ALTER TABLE seat_todo DROP COLUMN changed_json;
                 ALTER TABLE todo DROP COLUMN changed_json;
                 UPDATE seat_todo SET updated_ms = 2000;
                 UPDATE schema_version SET version = 77;",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let stored: String = s
            .connection()
            .query_row(
                "SELECT changed_json FROM seat_todo WHERE seat = 'cc@p'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            parse_map(&stored),
            [("waits".into(), 1_000), ("plain".into(), 2_000)].into(),
            "the migration wrote the backfill"
        );
        // A todo table took the column as well.
        assert!(
            s.probe("SELECT 1 FROM pragma_table_info('todo') WHERE name = 'changed_json'")
                .unwrap()
        );
    }
}
