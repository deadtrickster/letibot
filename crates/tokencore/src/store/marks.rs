//! What one session's requests have learned about pictures: the bytes a provider refused, and the
//! models that take text only. `todo`'s class - mutable metadata about a conversation, riding no
//! chain - and on disk so a restart does not earn the same 400 again.

use rusqlite::{OptionalExtension, params};

use super::{Result, Store};

pub const MARKS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS session_marks (
    session_id  TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
    marks_json  TEXT NOT NULL,   -- the provider crate's own shape; the store keeps it opaque
    updated_ms  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS session_selection (
    session_id     TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
    rev            INTEGER NOT NULL,
    selection_json TEXT,         -- a head's TSelection, opaque here; NULL once cleared
    by_head        TEXT NOT NULL,
    updated_ms     INTEGER NOT NULL
);
"#;

/// A session's shared selection as the store holds it: the rev every write bumps, the heads'
/// own JSON (`None` once cleared) and the head identity that wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSelection {
    pub rev: u64,
    pub json: Option<String>,
    pub by: String,
}

/// A write that named a rev the store has moved past. Carries what is stored now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleSelection(pub StoredSelection);

impl Store {
    /// The marks this session's row carries, as the text the provider crate wrote, or `None` for a
    /// session that has learned nothing yet.
    pub fn session_marks(&self, session_id: &str) -> Result<Option<String>> {
        Ok(self
            .at("session_marks")
            .query_row(
                "SELECT marks_json FROM session_marks WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Replace this session's marks whole. One row per session rather than a row per mark, because
    /// the set is small, bounded and always written as what it is now.
    pub fn set_session_marks(&self, session_id: &str, marks_json: &str) -> Result<()> {
        self.exec(
            "INSERT INTO session_marks (session_id, marks_json, updated_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET marks_json = ?2, updated_ms = ?3",
            params![session_id, marks_json, super::now_ms()],
        )?;
        Ok(())
    }

    /// The session's selection, or rev 0 with nothing when no head has written one.
    pub fn session_selection(&self, session_id: &str) -> Result<StoredSelection> {
        let row = self
            .at("session_selection")
            .query_row(
                "SELECT rev, selection_json, by_head FROM session_selection WHERE session_id = ?1",
                params![session_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match row {
            Some((rev, json, by)) => StoredSelection {
                rev: rev.max(0) as u64,
                json,
                by,
            },
            None => StoredSelection {
                rev: 0,
                json: None,
                by: String::new(),
            },
        })
    }

    /// Replace the selection whole and bump its rev. `base_rev` is optimistic: a write naming a
    /// rev that is not the stored one is refused with what is stored, never merged.
    pub fn set_session_selection(
        &self,
        session_id: &str,
        base_rev: Option<u64>,
        json: Option<&str>,
        by: &str,
    ) -> Result<std::result::Result<StoredSelection, StaleSelection>> {
        self.write_tx_at("session_selection", |tx| {
            let now: Option<i64> = tx
                .query_row(
                    "SELECT rev FROM session_selection WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let now = now.unwrap_or(0).max(0) as u64;
            if base_rev.is_some_and(|b| b != now) {
                let (json, by): (Option<String>, String) = tx
                    .query_row(
                        "SELECT selection_json, by_head FROM session_selection WHERE session_id = ?1",
                        params![session_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .unwrap_or((None, String::new()));
                return Ok(Err(StaleSelection(StoredSelection { rev: now, json, by })));
            }
            let rev = now + 1;
            tx.execute(
                "INSERT INTO session_selection (session_id, rev, selection_json, by_head, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(session_id) DO UPDATE SET
                    rev = ?2, selection_json = ?3, by_head = ?4, updated_ms = ?5",
                params![session_id, rev as i64, json, by, super::now_ms()],
            )?;
            Ok(Ok(StoredSelection {
                rev,
                json: json.map(str::to_string),
                by: by.to_string(),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SessionRecord;

    fn a_store_with_one_session() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.put_session(&SessionRecord {
            id: "sess-marks".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
        s
    }

    /// The marks go with the session and come back as they were written, replaced whole on the
    /// second write: a set half-old and half-new would withhold a picture the retry has since
    /// learned to send.
    #[test]
    fn a_sessions_marks_are_written_replaced_and_read_back() {
        let s = a_store_with_one_session();
        assert_eq!(s.session_marks("sess-marks").unwrap(), None);
        s.set_session_marks("sess-marks", r#"{"pictures":[["k","no"]],"models":[]}"#)
            .unwrap();
        assert_eq!(
            s.session_marks("sess-marks").unwrap().as_deref(),
            Some(r#"{"pictures":[["k","no"]],"models":[]}"#)
        );
        s.set_session_marks("sess-marks", "{}").unwrap();
        assert_eq!(
            s.session_marks("sess-marks").unwrap().as_deref(),
            Some("{}")
        );
        assert_eq!(s.session_marks("another-session").unwrap(), None);
    }

    /// Every write bumps the rev, a stale rev is refused with what is stored, and no rev at all
    /// writes over whatever is there.
    #[test]
    fn a_selection_write_is_refused_on_a_stale_rev() {
        let s = a_store_with_one_session();
        let empty = s.session_selection("sess-marks").unwrap();
        assert_eq!((empty.rev, empty.json), (0, None));
        let one = s
            .set_session_selection("sess-marks", Some(0), Some("{\"a\":1}"), "tui")
            .unwrap()
            .unwrap();
        assert_eq!(one.rev, 1);
        let stale = s
            .set_session_selection("sess-marks", Some(0), Some("{}"), "librechat:x")
            .unwrap()
            .unwrap_err();
        assert_eq!(stale.0, one);
        let two = s
            .set_session_selection("sess-marks", None, None, "librechat:x")
            .unwrap()
            .unwrap();
        assert_eq!((two.rev, two.json.as_deref()), (2, None));
        assert_eq!(s.session_selection("sess-marks").unwrap(), two);
        assert!(
            s.set_session_selection("sess-marks", Some(5), None, "tui")
                .unwrap()
                .is_err()
        );
    }
}
