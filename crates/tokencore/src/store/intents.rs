//! What a person or a model asked for and the daemon has not yet carried out: one row per intent,
//! written when it is issued and marked delivered in the SAME commit as the row its recipient reads
//! (`Store::append_items_delivering`). A daemon that dies between the issue and the delivery leaves
//! the row open, and the next one delivers it; one that dies inside the commit writes neither.

use rusqlite::params;

use super::{Result, Store};

pub const INTENTS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS pending_intent (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id   TEXT NOT NULL,   -- the recipient: a session's id (a child's handle is one)
    kind         TEXT NOT NULL,   -- message | model_switch | mode_switch
    coalesce     TEXT NOT NULL DEFAULT '',  -- the group a later intent of this kind joins or replaces
    payload      TEXT NOT NULL,   -- JSON, by kind
    from_who     TEXT NOT NULL,   -- who issued it
    issued_ms    INTEGER NOT NULL,
    closed_ms    INTEGER,         -- NULL while open: when it left the open set, however it left
    note         TEXT NOT NULL DEFAULT ''   -- how it left, when not by delivery; empty is delivered
);

CREATE INDEX IF NOT EXISTS pending_intent_open ON pending_intent (session_id, closed_ms);
"#;

const COLUMNS: &str =
    "id, session_id, kind, coalesce, payload, from_who, issued_ms, closed_ms, note";

/// An open-intent read; `{GROUP}` becomes the coalesce clause or nothing.
const OPEN_IN: &str = "SELECT {COLUMNS} FROM pending_intent \
     WHERE session_id = ?1 AND kind = ?2 AND closed_ms IS NULL {GROUP} ORDER BY id";

fn open_in(group: &str) -> String {
    OPEN_IN
        .replace("{COLUMNS}", COLUMNS)
        .replace("{GROUP}", group)
}

/// The kinds one table holds. A word on disk and an enum here, so a typo is a compile error. A kind
/// this build does not know is left in the table unread, so a newer daemon's row survives an older one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentKind {
    /// Something said to the session: delivered as one row after what it is reading.
    Message,
    /// A `/models X` waiting for the turn in flight to end.
    ModelSwitch,
    /// A `/mode X` waiting for the round in flight to end.
    ModeSwitch,
}

impl IntentKind {
    pub const ALL: [IntentKind; 3] = [
        IntentKind::Message,
        IntentKind::ModelSwitch,
        IntentKind::ModeSwitch,
    ];

    pub const fn word(self) -> &'static str {
        match self {
            IntentKind::Message => "message",
            IntentKind::ModelSwitch => "model_switch",
            IntentKind::ModeSwitch => "mode_switch",
        }
    }

    /// The kind a row's word names; `None` for a word this build does not know.
    pub fn of(word: &str) -> Option<IntentKind> {
        IntentKind::ALL.into_iter().find(|k| k.word() == word)
    }
}

/// One intent as it is issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIntent<'a> {
    pub session_id: &'a str,
    pub kind: IntentKind,
    pub coalesce: &'a str,
    /// JSON, by kind.
    pub payload: &'a str,
    pub from_who: &'a str,
    pub issued_ms: u64,
}

/// What becomes of the group's open rows when a new intent arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// They stay, and are delivered together with the new one, in order (messages).
    Coalesce,
    /// The new one takes their place, and each is closed naming it (a setting: last wins).
    Replace,
}

/// What [`Store::put_intent`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub id: i64,
    /// The open rows the new one replaced, oldest first: the sentence that names them reads this.
    pub replaced: Vec<Intent>,
}

/// One stored intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub id: i64,
    pub session_id: String,
    /// The word as stored; [`IntentKind::of`] says whether this build knows it.
    pub kind: String,
    pub coalesce: String,
    pub payload: String,
    pub from_who: String,
    pub issued_ms: u64,
    /// When the row left the open set - by delivery (the mark, `note` empty), or by a drop or a
    /// replacement (`note` says which). `None` while it is open.
    pub closed_ms: Option<u64>,
    pub note: String,
}

impl Intent {
    /// Still owed to its recipient.
    pub fn is_open(&self) -> bool {
        self.closed_ms.is_none()
    }

    /// Carried out: the mark is written and nothing says otherwise. A dropped or replaced row is
    /// closed too, and is not this.
    pub fn delivered(&self) -> bool {
        self.closed_ms.is_some() && self.note.is_empty()
    }
}

/// The ids of `rows`, in order: what a caller hands to the sentence that counts or names them.
pub fn ids_of(rows: &[Intent]) -> Vec<i64> {
    rows.iter().map(|r| r.id).collect()
}

impl Store {
    /// Write one intent, durable from here. With [`Join::Replace`] the group's open rows are closed
    /// in the same transaction, each naming the row that took its place.
    pub fn put_intent(&self, n: &NewIntent<'_>, join: Join, now_ms: u64) -> Result<Put> {
        self.write_tx_at("pending_intent", |tx| {
            let replaced = match join {
                Join::Coalesce => Vec::new(),
                Join::Replace => open_intents_in(tx, n.session_id, n.kind, Some(n.coalesce))?,
            };
            tx.execute(
                "INSERT INTO pending_intent (session_id, kind, coalesce, payload, from_who, \
                 issued_ms, closed_ms, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, '')",
                params![
                    n.session_id,
                    n.kind.word(),
                    n.coalesce,
                    n.payload,
                    n.from_who,
                    n.issued_ms as i64
                ],
            )?;
            let id = tx.last_insert_rowid();
            close_in(tx, &replaced, now_ms, &format!("replaced by #{id}"))?;
            // As stored, so the caller's sentence reads what the table now says.
            let replaced = replaced
                .into_iter()
                .map(|mut r| {
                    r.closed_ms = Some(now_ms);
                    r.note = format!("replaced by #{id}");
                    r
                })
                .collect();
            Ok(Put { id, replaced })
        })
    }

    /// The open intents of `session_id`'s `kind`, every group, in the order they were issued.
    pub fn open_intents(&self, session_id: &str, kind: IntentKind) -> Result<Vec<Intent>> {
        let conn = self.at("pending_intent");
        let mut st = conn.prepare(&open_in(""))?;
        let rows = st.query_map(params![session_id, kind.word()], intent_of)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Every intent of `session_id` whose kind this build knows, open or not, oldest first.
    pub fn intents_of(&self, session_id: &str) -> Result<Vec<Intent>> {
        let conn = self.at("pending_intent");
        let mut st = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM pending_intent WHERE session_id = ?1 ORDER BY id"
        ))?;
        let rows = st.query_map(params![session_id], intent_of)?;
        let mut out = Vec::new();
        for row in rows {
            let row: Intent = row?;
            if IntentKind::of(&row.kind).is_some() {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Close `session_id`'s open intents of `kind` without delivering them, each with `note`: a
    /// child withdrawn before it starts takes its messages with it. Answers them, oldest first.
    pub fn drop_open_intents(
        &self,
        session_id: &str,
        kind: IntentKind,
        note: &str,
        now_ms: u64,
    ) -> Result<Vec<Intent>> {
        self.write_tx_at("pending_intent", |tx| {
            let open = open_intents_in(tx, session_id, kind, None)?;
            close_in(tx, &open, now_ms, note)?;
            Ok(open)
        })
    }

    /// Close the named intents without delivering them, each with `note`, where they are still
    /// open: the switch that was called off, replaced or refused. Answers how many were open.
    pub fn close_intents(&self, ids: &[i64], note: &str, now_ms: u64) -> Result<usize> {
        self.write_tx_at("pending_intent", |tx| {
            let mut n = 0;
            for id in ids {
                n += tx.execute(
                    "UPDATE pending_intent SET closed_ms = ?2, note = ?3 WHERE id = ?1 AND closed_ms IS NULL",
                    params![id, now_ms as i64, note],
                )?;
            }
            Ok(n)
        })
    }

    /// Mark `ids` delivered where no row of theirs carries the mark: a setting's apply, whose effect
    /// is a row of its own elsewhere. Answers how many were open.
    pub fn deliver_intents(&self, ids: &[i64], now_ms: u64) -> Result<usize> {
        self.write_tx_at("pending_intent", |tx| {
            let mut n = 0;
            for id in ids {
                n += tx.execute(
                    "UPDATE pending_intent SET closed_ms = ?2 WHERE id = ?1 AND closed_ms IS NULL",
                    params![id, now_ms as i64],
                )?;
            }
            Ok(n)
        })
    }

    /// Forget `session_id`'s closed intents older than `before_ms`. The table is a queue and not a
    /// record: what was delivered is in the transcript, and what was replaced is named by the row
    /// that replaced it.
    pub fn prune_intents(&self, session_id: &str, before_ms: u64) -> Result<usize> {
        self.write_tx_at("pending_intent", |tx| {
            Ok(tx.execute(
                "DELETE FROM pending_intent \
                 WHERE session_id = ?1 AND closed_ms IS NOT NULL AND closed_ms < ?2",
                params![session_id, before_ms as i64],
            )?)
        })
    }

    /// The mark half of [`Store::append_items_delivering`]: on the transaction that just stored rows
    /// `[from, to)` by `seq`, every intent whose row is among them is delivered, in this commit.
    pub(super) fn deliver_intents_in(
        tx: &rusqlite::Transaction<'_>,
        marks: &[(u32, i64)],
        from: u32,
        to: u32,
        now_ms: u64,
    ) -> Result<()> {
        for (seq, id) in marks {
            if *seq >= from && *seq < to {
                tx.execute(
                    "UPDATE pending_intent SET closed_ms = ?2 WHERE id = ?1 AND closed_ms IS NULL",
                    params![id, now_ms as i64],
                )?;
            }
        }
        Ok(())
    }
}

/// The open intents of one kind inside a transaction; `coalesce` narrows to one group.
fn open_intents_in(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    kind: IntentKind,
    coalesce: Option<&str>,
) -> Result<Vec<Intent>> {
    let group = coalesce.map_or(String::new(), |_| "AND coalesce = ?3".to_string());
    let mut st = tx.prepare(&open_in(&group))?;
    let rows = match coalesce {
        Some(c) => st.query_map(params![session_id, kind.word(), c], intent_of)?,
        None => st.query_map(params![session_id, kind.word()], intent_of)?,
    };
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Close `rows` with `note`, in the caller's transaction.
fn close_in(
    tx: &rusqlite::Transaction<'_>,
    rows: &[Intent],
    now_ms: u64,
    note: &str,
) -> Result<()> {
    for row in rows {
        tx.execute(
            "UPDATE pending_intent SET closed_ms = ?2, note = ?3 WHERE id = ?1 AND closed_ms IS NULL",
            params![row.id, now_ms as i64, note],
        )?;
    }
    Ok(())
}

fn intent_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Intent> {
    Ok(Intent {
        id: r.get(0)?,
        session_id: r.get(1)?,
        kind: r.get(2)?,
        coalesce: r.get(3)?,
        payload: r.get(4)?,
        from_who: r.get(5)?,
        issued_ms: r.get::<_, i64>(6)?.max(0) as u64,
        closed_ms: r.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
        note: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::TokenLedger;
    use crate::store::Landing;
    use letibot_transcript::{Speaker, TranscriptItem, UserPart};

    fn put(s: &Store, sid: &str, payload: &str, join: Join) -> Put {
        s.put_intent(
            &NewIntent {
                session_id: sid,
                kind: IntentKind::Message,
                coalesce: "",
                payload,
                from_who: "s-parent",
                issued_ms: 10,
            },
            join,
            10,
        )
        .unwrap()
    }

    #[test]
    fn messages_coalesce_and_a_replacement_names_what_it_replaced() {
        let s = Store::open_in_memory().unwrap();
        let a = put(&s, "s-child", "\"one\"", Join::Coalesce);
        let b = put(&s, "s-child", "\"two\"", Join::Coalesce);
        assert_eq!(
            ids_of(&s.open_intents("s-child", IntentKind::Message).unwrap()),
            vec![a.id, b.id],
            "open, in the order issued"
        );
        assert!(
            s.open_intents("s-other", IntentKind::Message)
                .unwrap()
                .is_empty()
        );
        assert!(
            s.open_intents("s-child", IntentKind::ModeSwitch)
                .unwrap()
                .is_empty(),
            "a kind is not read as another"
        );

        let switch = |target: &'static str, at: u64| -> NewIntent<'static> {
            NewIntent {
                session_id: "s-root",
                kind: IntentKind::ModelSwitch,
                coalesce: "model",
                payload: target,
                from_who: "operator",
                issued_ms: at,
            }
        };
        let x = s
            .put_intent(&switch("\"x\"", 20), Join::Replace, 20)
            .unwrap();
        let y = s
            .put_intent(&switch("\"y\"", 21), Join::Replace, 21)
            .unwrap();
        assert!(x.replaced.is_empty());
        assert_eq!(
            ids_of(&y.replaced),
            vec![x.id],
            "the pending switch is named by its replacement"
        );
        assert_eq!(y.replaced[0].note, format!("replaced by #{}", y.id));
        assert!(y.replaced[0].closed_ms.is_some() && !y.replaced[0].delivered());
        let open = s.open_intents("s-root", IntentKind::ModelSwitch).unwrap();
        assert_eq!(
            (open.len(), open[0].payload.as_str()),
            (1, "\"y\""),
            "last wins"
        );
        for k in [IntentKind::Message, IntentKind::ModeSwitch] {
            assert_eq!(IntentKind::of(k.word()), Some(k));
        }
        assert_eq!(IntentKind::of("a_new_kind"), None);

        assert_eq!(s.deliver_intents(&[a.id, b.id, 999], 30).unwrap(), 2);
        assert!(
            s.open_intents("s-child", IntentKind::Message)
                .unwrap()
                .is_empty()
        );
        assert!(
            s.intents_of("s-child")
                .unwrap()
                .iter()
                .all(|i| i.delivered() && !i.is_open()),
            "both carried out, and marked as such"
        );
        assert_eq!(
            s.deliver_intents(&[a.id], 31).unwrap(),
            0,
            "nothing is delivered twice"
        );
        assert_eq!(s.prune_intents("s-child", 40).unwrap(), 2);
        assert!(s.intents_of("s-child").unwrap().is_empty());
        assert_eq!(
            s.intents_of("s-root").unwrap().len(),
            2,
            "the recent ones stay"
        );
    }

    #[test]
    fn a_dropped_groups_messages_are_closed_with_the_note_and_an_unknown_kind_is_left_alone() {
        let s = Store::open_in_memory().unwrap();
        put(&s, "s-queued", "\"held\"", Join::Coalesce);
        let dropped = s
            .drop_open_intents(
                "s-queued",
                IntentKind::Message,
                "dropped with the child",
                50,
            )
            .unwrap();
        assert_eq!(dropped.len(), 1);
        assert!(
            dropped[0].is_open(),
            "handed back as it was: still open when it was read"
        );
        let all = s.intents_of("s-queued").unwrap();
        assert_eq!(all[0].note, "dropped with the child");
        assert!(
            all[0].closed_ms.is_some() && !all[0].delivered(),
            "closed by the drop, and NOT delivered: {all:?}"
        );
        assert!(
            s.drop_open_intents("s-queued", IntentKind::Message, "again", 51)
                .unwrap()
                .is_empty()
        );

        s.connection_of("pending_intent")
            .execute(
                "INSERT INTO pending_intent (session_id, kind, coalesce, payload, from_who, issued_ms) \
                 VALUES ('s-queued', 'a_new_kind', '', '{}', 'm', 1)",
                [],
            )
            .unwrap();
        assert_eq!(
            s.intents_of("s-queued").unwrap().len(),
            1,
            "a kind this build does not know is not read as one of its own"
        );
    }

    #[test]
    fn the_mark_rides_the_commit_that_stores_its_row() {
        let s = Store::open_in_memory().unwrap();
        let tokens = vec![1u32, 2, 3, 4];
        let p = crate::store::StablePrefixRecord {
            dialect_sha: "aa".repeat(32),
            system: "you are a harness".into(),
            tools_json: vec![r#"{"name":"read"}"#.into()],
            h_init: crate::ledger::hash_tokens(&tokens),
            tokens: tokens.clone(),
            vocab_source: "/models/x.gguf".into(),
            effort: None,
        };
        let prefix_id = s.put_stable_prefix(&p).unwrap();
        s.put_session(&crate::store::SessionRecord {
            id: "s-mark".into(),
            title: Some("t".into()),
            model_id: "qwen".into(),
            dialect_sha: p.dialect_sha.clone(),
            workspace_root: "/w".into(),
            owner: "deadtrickster".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
        let tr = "s-mark#t0";
        s.put_transcript(tr, "s-mark", &prefix_id).unwrap();
        let item = TranscriptItem::User {
            speaker: Speaker::Agent,
            parts: vec![UserPart::Text {
                text: "a message".into(),
            }],
        };
        let mut ledger = TokenLedger::new(tr, &p.tokens).unwrap();
        let row = ledger.append("m-1", &tokens).unwrap().clone();
        let first = put(&s, "s-mark", "\"m\"", Join::Coalesce);
        s.append_items_delivering(
            tr,
            0,
            [(&item, &row, tokens.as_slice())],
            Landing {
                marks: &[(0, first.id)],
                mark_ms: 60,
                ..Landing::default()
            },
        )
        .unwrap();
        let all = s.intents_of("s-mark").unwrap();
        assert!(
            all[0].delivered(),
            "stored and marked in one commit: {all:?}"
        );
        assert_eq!(s.item_count(tr).unwrap(), 1);

        // A mark whose row is not in the run stays open: the row was never stored.
        let row2 = ledger.append("m-2", &tokens).unwrap().clone();
        let other = put(&s, "s-mark", "\"later\"", Join::Coalesce);
        s.append_items_delivering(
            tr,
            1,
            [(&item, &row2, tokens.as_slice())],
            Landing {
                marks: &[(7, other.id)],
                mark_ms: 61,
                ..Landing::default()
            },
        )
        .unwrap();
        assert_eq!(
            s.open_intents("s-mark", IntentKind::Message).unwrap()[0].id,
            other.id
        );
    }
}
