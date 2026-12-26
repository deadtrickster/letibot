//! Rolling compaction's chunk records: one row per summarised chunk of a transcript, frozen once
//! written. The segment a composed base carries is `rendered`, byte for byte.

use rusqlite::params;

use super::{Result, Store};

pub const FOLD_CHUNK_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS fold_chunk (
    transcript_id    TEXT NOT NULL,
    item_from        INTEGER NOT NULL,
    item_to          INTEGER NOT NULL,
    session_id       TEXT NOT NULL,
    part             INTEGER NOT NULL,  -- the segment's number in its lead
    ledger_hash      TEXT NOT NULL,     -- the chunk's items, so a renumbered range is not reused
    state            TEXT NOT NULL,     -- written | refused
    summary_text     TEXT NOT NULL DEFAULT '',
    rendered         TEXT NOT NULL DEFAULT '',
    render_hash      TEXT NOT NULL DEFAULT '',
    chunk_tokens     INTEGER NOT NULL DEFAULT 0,
    fidelity         TEXT NOT NULL DEFAULT '',
    door             TEXT NOT NULL DEFAULT '',
    model            TEXT NOT NULL DEFAULT '',
    prompt_tokens    INTEGER NOT NULL DEFAULT 0,
    cached_tokens    INTEGER NOT NULL DEFAULT 0,
    generated_tokens INTEGER NOT NULL DEFAULT 0,
    wall_ms          INTEGER NOT NULL DEFAULT 0,
    preempted        INTEGER NOT NULL DEFAULT 0,
    attempts         INTEGER NOT NULL DEFAULT 0,
    created_ms       INTEGER NOT NULL,
    PRIMARY KEY (transcript_id, item_from)
);
CREATE INDEX IF NOT EXISTS fold_chunk_by_session ON fold_chunk (session_id, created_ms);
"#;

/// One chunk record as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoldChunk {
    pub transcript_id: String,
    pub item_from: u64,
    pub item_to: u64,
    pub session_id: String,
    pub part: u64,
    pub ledger_hash: String,
    pub state: String,
    pub summary_text: String,
    pub rendered: String,
    pub render_hash: String,
    pub chunk_tokens: u64,
    pub fidelity: String,
    pub door: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub generated_tokens: u64,
    pub wall_ms: u64,
    pub preempted: u64,
    pub attempts: u64,
    pub created_ms: i64,
}

impl Store {
    /// Write a chunk record. A refused chunk may be written again later; a written one is final,
    /// so a second write of a `written` row changes nothing.
    pub fn put_fold_chunk(&self, c: &FoldChunk) -> Result<()> {
        self.exec(
            "INSERT INTO fold_chunk (transcript_id, item_from, item_to, session_id, part,
                 ledger_hash, state, summary_text, rendered, render_hash, chunk_tokens, fidelity,
                 door, model, prompt_tokens, cached_tokens, generated_tokens, wall_ms, preempted,
                 attempts, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21)
             ON CONFLICT(transcript_id, item_from) DO UPDATE SET
                 item_to = excluded.item_to, part = excluded.part,
                 ledger_hash = excluded.ledger_hash, state = excluded.state,
                 summary_text = excluded.summary_text, rendered = excluded.rendered,
                 render_hash = excluded.render_hash, chunk_tokens = excluded.chunk_tokens,
                 fidelity = excluded.fidelity, door = excluded.door, model = excluded.model,
                 prompt_tokens = excluded.prompt_tokens, cached_tokens = excluded.cached_tokens,
                 generated_tokens = excluded.generated_tokens, wall_ms = excluded.wall_ms,
                 preempted = excluded.preempted, attempts = excluded.attempts,
                 created_ms = excluded.created_ms
             WHERE fold_chunk.state <> 'written'",
            params![
                c.transcript_id,
                c.item_from as i64,
                c.item_to as i64,
                c.session_id,
                c.part as i64,
                c.ledger_hash,
                c.state,
                c.summary_text,
                c.rendered,
                c.render_hash,
                c.chunk_tokens as i64,
                c.fidelity,
                c.door,
                c.model,
                c.prompt_tokens as i64,
                c.cached_tokens as i64,
                c.generated_tokens as i64,
                c.wall_ms as i64,
                c.preempted as i64,
                c.attempts as i64,
                c.created_ms,
            ],
        )?;
        Ok(())
    }

    /// A transcript's chunk records, in item order.
    pub fn fold_chunks(&self, transcript_id: &str) -> Result<Vec<FoldChunk>> {
        let conn = self.at("fold_chunk");
        let mut stmt = conn.prepare(
            "SELECT transcript_id, item_from, item_to, session_id, part, ledger_hash, state,
                    summary_text, rendered, render_hash, chunk_tokens, fidelity, door, model,
                    prompt_tokens, cached_tokens, generated_tokens, wall_ms, preempted, attempts,
                    created_ms
               FROM fold_chunk WHERE transcript_id = ?1 ORDER BY item_from",
        )?;
        let rows = stmt.query_map([transcript_id], |r| {
            Ok(FoldChunk {
                transcript_id: r.get(0)?,
                item_from: r.get::<_, i64>(1)? as u64,
                item_to: r.get::<_, i64>(2)? as u64,
                session_id: r.get(3)?,
                part: r.get::<_, i64>(4)? as u64,
                ledger_hash: r.get(5)?,
                state: r.get(6)?,
                summary_text: r.get(7)?,
                rendered: r.get(8)?,
                render_hash: r.get(9)?,
                chunk_tokens: r.get::<_, i64>(10)? as u64,
                fidelity: r.get(11)?,
                door: r.get(12)?,
                model: r.get(13)?,
                prompt_tokens: r.get::<_, i64>(14)? as u64,
                cached_tokens: r.get::<_, i64>(15)? as u64,
                generated_tokens: r.get::<_, i64>(16)? as u64,
                wall_ms: r.get::<_, i64>(17)? as u64,
                preempted: r.get::<_, i64>(18)? as u64,
                attempts: r.get::<_, i64>(19)? as u64,
                created_ms: r.get(20)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_chunk_is_frozen_and_a_refused_one_is_retried() {
        let s = Store::open_in_memory().unwrap();
        let row = |state: &str, rendered: &str| FoldChunk {
            transcript_id: "t".into(),
            item_from: 3,
            item_to: 9,
            session_id: "s".into(),
            part: 1,
            state: state.into(),
            rendered: rendered.into(),
            ..Default::default()
        };
        s.put_fold_chunk(&row("refused", "")).unwrap();
        s.put_fold_chunk(&row("written", "first")).unwrap();
        s.put_fold_chunk(&row("written", "second")).unwrap();
        let got = s.fold_chunks("t").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, "written");
        assert_eq!(got[0].rendered, "first", "a written segment never changes");
        assert!(s.fold_chunks("other").unwrap().is_empty());
    }
}
