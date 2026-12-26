//! Invariant 1: nothing multi-megabyte ever enters the history. Every tool result is bounded at write
//! in BYTES by the same cap its tool renders under, through the one `stored_output` seam, and the
//! full output goes to the session's spill store with a pointer the model can follow.

use letibot_tokencore::Vocab;
use letibot_tools::spill::{SpillContext, Spiller, admit, stored_cap};
use letibot_transcript::{SystemOrigin, TranscriptItem};

use super::Harness;
use super::wall::counted;

/// What the next request will actually SEND for one row, in ledger tokens: the item as it will be
/// sent, never the stored row's count when the payload it was counted from is bigger than the cap
/// its tool renders under. A provider door renders items to text and carries the capped form; a local
/// door sends the ledger's own tokens, which ARE the prompt, so its count stands.
pub(crate) fn sent_row_tokens(
    vocab: &Vocab,
    item: &TranscriptItem,
    stored: u64,
    metered: bool,
) -> u64 {
    if !metered {
        return stored;
    }
    let TranscriptItem::ToolResult { name, payload, .. } = item else {
        return stored;
    };
    let cap = letibot_transcript::stored::cap_for(name);
    if payload.len() <= cap {
        return stored;
    }
    sent_payload_tokens(vocab, payload, cap)
}

/// What a payload costs the next request under `cap`: the bounded form tokenized with the session's
/// own vocabulary, or the payload itself when it is already inside the cap.
pub(crate) fn sent_payload_tokens(vocab: &Vocab, payload: &str, cap: usize) -> u64 {
    if payload.len() <= cap {
        return counted(vocab, payload);
    }
    let zero = "0".repeat(16);
    match letibot_transcript::stored::bounded_form(payload, cap, &zero) {
        Some(form) => counted(vocab, &form),
        None => counted(vocab, payload),
    }
}

/// The per-row sent sizes for a session, aligned with its rows.
pub(crate) fn sent_sizes_of(
    vocab: &Vocab,
    session: &letibot_turn::Session,
    metered: bool,
) -> Vec<u64> {
    session
        .ledger
        .rows()
        .iter()
        .enumerate()
        .map(|(at, row)| {
            let stored = u64::from(row.tok_len);
            match session.items.get(at) {
                Some(item) => sent_row_tokens(vocab, item, stored, metered),
                None => stored,
            }
        })
        .collect()
}

/// The whole prompt as the next request will send it, in ledger tokens.
pub(crate) fn sent_len_of(vocab: &Vocab, session: &letibot_turn::Session, metered: bool) -> u64 {
    sent_len_up_to(vocab, session, metered, session.ledger.rows().len())
}

/// The sent prompt length before the last `rows_before` rows were appended.
pub(crate) fn sent_len_up_to(
    vocab: &Vocab,
    session: &letibot_turn::Session,
    metered: bool,
    rows_before: usize,
) -> u64 {
    let mut total = u64::from(session.ledger.prefix_len()) + session.late_tokens().len() as u64;
    for (at, row) in session.ledger.rows().iter().enumerate().take(rows_before) {
        let stored = u64::from(row.tok_len);
        total += match session.items.get(at) {
            Some(item) => sent_row_tokens(vocab, item, stored, metered),
            None => stored,
        };
    }
    total
}

impl Harness {
    /// The per-row sent sizes, aligned with the session's rows: what the next request will carry for
    /// each one. The stored count stands for every row inside its cap, so only an over-cap body pays
    /// to be shaped and tokenized.
    pub(crate) fn sent_sizes(&self) -> Vec<u64> {
        sent_sizes_of(self.engine.vocab(), &self.session, self.provider.is_some())
    }

    /// The whole prompt as the next request will actually send it, in ledger tokens: the prefix, the
    /// late block and every row sized as sent.
    pub(crate) fn sent_len(&self) -> u64 {
        sent_len_of(self.engine.vocab(), &self.session, self.provider.is_some())
    }

    /// [`Harness::sent_len`] for the prompt as it stood before the last `rows_before` rows were
    /// appended - the anchor a measurement was taken at.
    pub(crate) fn sent_len_at(&self, rows_before: usize) -> u64 {
        sent_len_up_to(
            self.engine.vocab(),
            &self.session,
            self.provider.is_some(),
            rows_before,
        )
    }

    /// The prompt split into the six parts the compaction row's `sent_after` is summed from, on the
    /// same basis [`Harness::sent_len`] uses: `system`, `tools` and `template` split the stable
    /// prefix, `summary` is the leading run of `Update` system rows (0 when none) and `tail` the rest,
    /// and `late` is the late block. The six sum to [`Harness::sent_len`] exactly.
    pub(crate) fn sent_parts(&self) -> crate::instruments::SentParts {
        let vocab = self.engine.vocab();
        let prefix = u64::from(self.session.ledger.prefix_len());
        let system = counted(vocab, &self.prefix.system);
        let tools = counted(vocab, &self.prefix.tools_json.join("\n"));
        let template = prefix.saturating_sub(system).saturating_sub(tools);
        let lead = self
            .session
            .items
            .iter()
            .take_while(|item| {
                matches!(
                    item,
                    TranscriptItem::System {
                        origin: SystemOrigin::Update,
                        ..
                    }
                )
            })
            .count();
        // Per-row sent sizes, not the stored counts: a capped tool result costs the next request
        // the capped form, which is what `sent_len` counted too.
        let sizes = self.sent_sizes();
        let summary: u64 = sizes.iter().take(lead).sum();
        let tail: u64 = sizes.iter().skip(lead).sum();
        crate::instruments::SentParts {
            system,
            tools,
            template,
            summary,
            tail,
            late: self.session.late_tokens().len() as u64,
        }
    }

    /// The fold's own per-item sizes, for the planner: the CLIPPED history the fold will read, so a
    /// body over the fold ceiling costs its stub and a provider's capped body costs the capped form.
    /// Never the stored row's count for a body that was clipped or capped.
    pub(crate) fn fold_sizes(&self, items: &[TranscriptItem]) -> Vec<u64> {
        let vocab = self.engine.vocab();
        let rows = self.session.ledger.rows();
        items
            .iter()
            .enumerate()
            .map(|(at, item)| {
                let stored = rows.get(at).map_or(0, |r| u64::from(r.tok_len));
                let clipped = match (self.session.items.get(at), item) {
                    (
                        Some(TranscriptItem::ToolResult { payload: was, .. }),
                        TranscriptItem::ToolResult { payload: now, .. },
                    ) => was != now,
                    _ => false,
                };
                if clipped {
                    return match item {
                        TranscriptItem::ToolResult { payload, .. } => counted(vocab, payload),
                        _ => stored,
                    };
                }
                match item {
                    TranscriptItem::ToolResult { name, payload, .. }
                        if payload.len() > letibot_transcript::stored::cap_for(name) =>
                    {
                        counted(vocab, payload)
                    }
                    _ => stored,
                }
            })
            .collect()
    }
}

/// The byte cap one tool's stored row is held to: the same byte cap the tool renders under, so the
/// write path and the request path cannot disagree about what "too big" means. A tool the generic
/// cap leaves alone (it bounds itself) still falls under the stored ceiling.
pub(crate) fn cap_of(spiller: &Spiller, tool: &str, bytes: usize) -> usize {
    let args = serde_json::Value::Null;
    let ctx = SpillContext {
        tool,
        args: &args,
        bytes,
    };
    stored_cap(spiller.budget.max_inline_bytes(&ctx))
}

/// The same item with its tool result bounded at write, or `None` when the payload is already its
/// bounded form. Binary output never inlines, progress redraws collapse to their last state, and a
/// text body keeps a head and a tail around a seam naming where the whole of it is.
pub(crate) fn bound_item(spiller: &Spiller, item: &TranscriptItem) -> Option<TranscriptItem> {
    let TranscriptItem::ToolResult {
        call_id,
        name,
        outcome,
        payload,
        edits,
        origin,
        media,
        blobs,
        ran_ms,
        decision,
    } = item
    else {
        return None;
    };
    let cap = cap_of(spiller, name, payload.len());
    let out = admit(payload, media.as_ref(), name, cap, &*spiller.store);
    if out.payload == *payload && out.blobs.is_empty() && out.media == *media {
        return None;
    }
    let mut refs = blobs.clone();
    refs.extend(
        out.blobs
            .into_iter()
            .filter(|b| !blobs.iter().any(|r| r.id == b.id)),
    );
    Some(TranscriptItem::ToolResult {
        call_id: call_id.clone(),
        name: name.clone(),
        outcome: outcome.clone(),
        payload: out.payload,
        edits: edits.clone(),
        origin: origin.clone(),
        media: out.media,
        blobs: refs,
        ran_ms: *ran_ms,
        decision: decision.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tools::spill::{MemoryStore, OutputCap, Spiller};

    fn spiller() -> Spiller {
        Spiller::new(Box::new(OutputCap::default()), Box::new(MemoryStore::new()))
    }

    fn tool_result(payload: &str) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: payload.into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        }
    }

    /// A single 16 MB line — the measured case — is bounded in bytes at write, and the whole of it
    /// stays reachable by the pointer the row carries.
    #[test]
    fn a_megabyte_tool_result_is_bounded_at_write_and_points_at_the_whole() {
        let s = spiller();
        let line = "x".repeat(16 * 1024 * 1024);
        let item = tool_result(&line);
        let bounded = bound_item(&s, &item).expect("a 16 MB body is not its bounded form");
        let TranscriptItem::ToolResult { payload, .. } = &bounded else {
            panic!("the item stays a tool result");
        };
        assert!(
            payload.len() <= cap_of(&s, "bash", line.len()),
            "{} bytes in the row",
            payload.len()
        );
        assert!(payload.contains("read_blob id="), "no pointer in the row");
        let hash = letibot_transcript::stored::content_hash(line.as_bytes());
        assert_eq!(
            s.store
                .get(&hash, None)
                .expect("the whole body is in the store"),
            line.as_bytes()
        );
        // A body already inside the cap is left exactly as the tool wrote it.
        assert!(bound_item(&s, &tool_result("small output")).is_none());
    }

    /// Binary output never inlines; progress output collapses to its last state.
    #[test]
    fn binary_and_progress_never_enter_the_row_whole() {
        let s = spiller();
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(std::iter::repeat_n(0u8, 4_000));
        let png = String::from_utf8_lossy(&bytes).into_owned();
        let bounded = bound_item(&s, &tool_result(&png)).expect("binary never inlines");
        let TranscriptItem::ToolResult { payload, .. } = &bounded else {
            panic!("the item stays a tool result");
        };
        assert!(
            payload.starts_with("[binary output: image/png, "),
            "{payload}"
        );
        let mut frames = String::new();
        for i in 0..5_000 {
            frames.push_str(&format!("\rframe={i}"));
        }
        frames.push_str("\rdone\n");
        let bounded = bound_item(&s, &tool_result(&frames)).expect("progress collapses");
        let TranscriptItem::ToolResult { payload, .. } = &bounded else {
            panic!("the item stays a tool result");
        };
        assert!(payload.starts_with("done"), "{payload}");
        assert!(payload.len() < 200, "{}", payload.len());
    }
}
