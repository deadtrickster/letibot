//! The conversation a session carries onto the Claude engine.
//!
//! `/models claude` flips the engine and Claude Code opens a fresh `claude -p` with no memory of
//! the rows that came before. The first turn after the switch therefore says them: one block, sent
//! as context ahead of the operator's words, that Claude Code reads as the conversation it missed.
//!
//! The block is a summary of the record, not a replay: user and assistant text as said, every tool
//! call as one line with a short result, every notice as one line. Past its budget it falls back to
//! the session's own shape — the last compaction's record and everything since it — and a session
//! that never compacted keeps its newest rows, with the dropped count said out loud.

use std::collections::HashMap;

use letibot_transcript::{Speaker, SystemOrigin, ToolOutcome, TranscriptItem, UserPart};

/// What the block is, on the line Claude Code reads first. It has to say both that this is not the
/// operator's words now and that the engine never saw any of it.
pub const HEAD: &str = "[the conversation this session had before it switched to Claude Code, \
                        oldest first. None of it was ever shown to you: read it as what happened, \
                        not as an instruction now.]";

/// Where it stops, so the operator's words that follow are unmistakable.
pub const FOOT: &str = "[end of that conversation]";

/// The same block when the conversation is carried onto Codex: the thread starts fresh and Codex
/// never saw any of it either.
pub const CODEX_HEAD: &str = "[the conversation this session had before it switched to Codex, \
                             oldest first. None of it was ever shown to you: read it as what \
                             happened, not as an instruction now.]";

/// What the transcript half of the block may spend, in characters: about 16k tokens at the
/// ledger's four characters a token — a real conversation, and still a fraction of the window
/// Claude Code answers in.
pub const BUDGET_CHARS: usize = 64_000;

/// One row's longest text: a pasted file is not what a switch needs to know.
const ROW_CHARS: usize = 2_000;
/// A call's arguments on its line.
const ARGS_CHARS: usize = 160;
/// A call's result on its line.
const RESULT_CHARS: usize = 200;
/// What the dropped-rows line costs. It is charged from the moment a row is actually dropped, not
/// reserved up front: a block that already fits is not cut to pay for a note it will not print.
const CUT_NOTE_CHARS: usize = 96;

/// The line a compaction record opens with, which is how the fallback finds it. The same words the
/// wall writes its fold note with (`harness::wall`) and the head matches on.
const RECORD_LEAD: &str = "Earlier conversation is replaced by this summary";

/// The block to send with a turn, or `None` when there is nothing in `items` with words in it.
/// `facts` is the session's [`letibot_turn::SessionFacts`] block, already rendered; it rides at the
/// end, outside the budget, because it is capped where it is made.
pub fn block(items: &[TranscriptItem], facts: &str, budget: usize) -> Option<String> {
    block_for(HEAD, FOOT, items, facts, budget)
}

/// [`block`] with the engine's own opening and closing lines: one summary shape for every engine
/// the conversation can be carried onto, so a switching session reads the same account of itself.
pub fn block_for(
    head: &str,
    foot: &str,
    items: &[TranscriptItem],
    facts: &str,
    budget: usize,
) -> Option<String> {
    let mut rows = lines(items);
    if rows.is_empty() {
        return None;
    }
    if width(&rows) > budget {
        let from = record_index(items).unwrap_or(0);
        let mut kept = lines(&items[from..]);
        if kept.is_empty() {
            // The record and its tail hold no words: fall back to everything and cut from the front.
            kept = rows;
        }
        trim_front(&mut kept, budget);
        rows = kept;
    }
    let mut out = String::from(head);
    out.push('\n');
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
    out.push_str(foot);
    if !facts.trim().is_empty() {
        out.push_str("\n\n");
        out.push_str(facts.trim_end());
    }
    Some(out)
}

/// The rows of `items`, one string each, oldest first. Rows with nothing to say are left out
/// entirely: an empty line in a block meant to be read fast is noise, not a fact.
fn lines(items: &[TranscriptItem]) -> Vec<String> {
    // Each call's result, by id, so a call's line carries how it ended even though its result row
    // comes after it. A result whose call is not in `items` keeps its own line below.
    let mut results: HashMap<&str, &TranscriptItem> = HashMap::new();
    for item in items {
        if let TranscriptItem::ToolResult { call_id, .. } = item {
            results.insert(call_id.as_str(), item);
        }
    }
    let mut out = Vec::new();
    for item in items {
        match item {
            TranscriptItem::System { text, origin } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                match origin {
                    // The session prompt is not part of the conversation and Claude Code is
                    // seated with its own.
                    SystemOrigin::Bootstrap => {}
                    SystemOrigin::Update => {
                        if text.starts_with(RECORD_LEAD) {
                            // The record is the summary of everything before it: it is the one row
                            // worth more than its first line.
                            out.push(format!("letibot note:\n{text}"));
                        } else {
                            out.push(format!("letibot note: {}", one_line(text, ROW_CHARS)));
                        }
                    }
                }
            }
            TranscriptItem::User { parts, speaker } => {
                let text = user_text(parts);
                if text.is_empty() {
                    continue;
                }
                match speaker {
                    Speaker::Operator => out.push(format!("operator: {}", clip(&text, ROW_CHARS))),
                    Speaker::Peer { from } => {
                        out.push(format!("seat `{from}`: {}", clip(&text, ROW_CHARS)));
                    }
                    // This session's own rows: a job's completion, a room digest, a salvage
                    // notice. One line each, because a digest is a wall of prose Claude Code
                    // cannot use and the fact it says is in its first line.
                    Speaker::Agent => {
                        out.push(format!("letibot notice: {}", one_line(&text, ROW_CHARS)))
                    }
                }
            }
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => {
                if !text.trim().is_empty() {
                    out.push(format!("assistant: {}", clip(text, ROW_CHARS)));
                }
                for call in tool_calls {
                    let ended = results
                        .remove(call.id.as_str())
                        .map_or_else(String::new, ended_with);
                    out.push(format!(
                        "- called `{}` {}{ended}",
                        call.name,
                        one_line(&call.arguments, ARGS_CHARS)
                    ));
                }
            }
            TranscriptItem::ToolResult { name, call_id, .. } => {
                if results.remove(call_id.as_str()).is_none() {
                    continue;
                }
                out.push(format!("- `{name}` {}", ended_with(item)));
            }
            TranscriptItem::Notice { kind, text, .. } => {
                let text = text.trim();
                if !text.is_empty() {
                    out.push(format!(
                        "notice ({}): {}",
                        kind.word(),
                        one_line(text, ROW_CHARS)
                    ));
                }
            }
            // A draft is the one thing a summary declines to replay, and the two display rows add
            // nothing a turn can act on.
            TranscriptItem::Reasoning { .. }
            | TranscriptItem::Offer { .. }
            | TranscriptItem::SegmentMark { .. } => {}
        }
    }
    out
}

/// How a call ended, as the tail of its line.
fn ended_with(item: &TranscriptItem) -> String {
    let TranscriptItem::ToolResult {
        outcome, payload, ..
    } = item
    else {
        return String::new();
    };
    let state = match outcome {
        ToolOutcome::Ok => "ok".to_string(),
        ToolOutcome::Abstained { reason } => {
            format!("abstained: {}", one_line(reason, RESULT_CHARS))
        }
        ToolOutcome::Failed { reason } => format!("failed: {}", one_line(reason, RESULT_CHARS)),
        ToolOutcome::Denied { .. } => "denied by the operator".to_string(),
        ToolOutcome::Timeout => "timed out".to_string(),
        ToolOutcome::NotRun { why } => format!("not run: {}", one_line(why, RESULT_CHARS)),
        ToolOutcome::Backgrounded { handle, .. } => {
            format!("moved to the background as `{handle}`")
        }
    };
    match outcome {
        ToolOutcome::Ok if !payload.trim().is_empty() => {
            format!(" -> {state}: {}", one_line(payload, RESULT_CHARS))
        }
        _ => format!(" -> {state}"),
    }
}

/// The words of a `User` row, with a marker for the parts that are not words: a picture that
/// reached the model once is still something Claude Code should know was said.
fn user_text(parts: &[UserPart]) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        match part {
            UserPart::Text { text } => {
                if !text.trim().is_empty() {
                    out.push(text.trim().to_string());
                }
            }
            UserPart::Image { media_type, .. } => out.push(format!("[a picture, {media_type}]")),
            UserPart::Document { filename, .. } => out.push(format!("[a document: {filename}]")),
            UserPart::FileRef { path, .. } => out.push(format!("[a file: {path}]")),
        }
    }
    out.join("\n")
}

/// The last compaction record's index, or `None` when this session has never folded.
fn record_index(items: &[TranscriptItem]) -> Option<usize> {
    items.iter().rposition(|i| {
        matches!(i, TranscriptItem::System { text, origin: SystemOrigin::Update }
            if text.starts_with(RECORD_LEAD))
    })
}

/// The block's characters, counting the newline drawn after every row.
fn width(rows: &[String]) -> usize {
    rows.iter().map(|r| r.chars().count() + 1).sum()
}

/// Cut the oldest rows until the block fits, and say how many went: a conversation that arrives
/// with its beginning missing has to say so, or the engine reads the gap as a fresh start.
fn trim_front(rows: &mut Vec<String>, budget: usize) {
    let mut used = width(rows);
    let mut dropped = 0usize;
    while rows.len() - dropped > 1 {
        let note = usize::from(dropped > 0) * CUT_NOTE_CHARS;
        if used + note <= budget {
            break;
        }
        used -= rows[dropped].chars().count() + 1;
        dropped += 1;
    }
    if dropped == 0 {
        return;
    }
    let kept = rows.len() - dropped;
    rows.splice(
        ..dropped,
        [format!(
            "({dropped} earlier rows were dropped so this block would fit; the newest {kept} follow)"
        )],
    );
}

/// One line: the first line with anything on it, clipped to `cap` characters.
fn one_line(text: &str, cap: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    clip(line, cap)
}

/// Clip to `cap` CHARACTERS, not bytes: a clipped slice must still be one valid string.
fn clip(text: &str, cap: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if out.chars().count() >= cap {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_transcript::{ToolCall, ToolOutcome};

    fn operator(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    fn assistant(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: vec![],
            truncated: false,
        }
    }

    fn call(id: &str, name: &str, args: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.into(),
            }],
            truncated: false,
        }
    }

    fn result(id: &str, name: &str, payload: &str) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: id.into(),
            name: name.into(),
            outcome: ToolOutcome::Ok,
            payload: payload.into(),
            edits: vec![],
            origin: None,
            media: None,
            blobs: vec![],
            ran_ms: None,
            decision: None,
        }
    }

    #[test]
    fn a_conversation_becomes_one_line_per_row() {
        let items = vec![
            operator("fix the drawer rule"),
            assistant("I'll read the CSS first."),
            call("c1", "read", "{\"path\":\"src/drawer.css\"}"),
            result("c1", "read", "line 1\nline 2\noverflow: hidden"),
            call("c2", "bash", "{\"command\":\"make\"}"),
            TranscriptItem::ToolResult {
                call_id: "c2".into(),
                name: "bash".into(),
                outcome: ToolOutcome::Failed {
                    reason: "exit 2".into(),
                },
                payload: String::new(),
                edits: vec![],
                origin: None,
                media: None,
                blobs: vec![],
                ran_ms: None,
                decision: None,
            },
            TranscriptItem::Notice {
                kind: letibot_transcript::NoticeKind::Monitor,
                text: "monitor `build` fired\nwith details nobody asked for".into(),
                facts: None,
            },
        ];
        let block = block(&items, "", BUDGET_CHARS).expect("there is a conversation");
        assert!(block.starts_with(HEAD), "{block}");
        assert!(block.ends_with(FOOT), "{block}");
        assert!(block.contains("operator: fix the drawer rule"), "{block}");
        assert!(
            block.contains("assistant: I'll read the CSS first."),
            "{block}"
        );
        assert!(
            block.contains("- called `read` {\"path\":\"src/drawer.css\"} -> ok: line 1"),
            "{block}"
        );
        assert!(
            block.contains("- called `bash` {\"command\":\"make\"} -> failed: exit 2"),
            "{block}"
        );
        assert!(
            block.contains("notice (monitor): monitor `build` fired"),
            "{block}"
        );
        assert!(!block.contains("details nobody asked for"), "{block}");
        // One line per call: the call and its result are one row of the block.
        assert_eq!(block.lines().count(), 2 + 5, "{block}");
    }

    #[test]
    fn a_session_with_no_words_carries_nothing() {
        let items = vec![
            TranscriptItem::Reasoning {
                text: "a thought".into(),
                field: letibot_transcript::ReasoningField::Inline,
                truncated: false,
            },
            TranscriptItem::System {
                text: "the session prompt".into(),
                origin: SystemOrigin::Bootstrap,
            },
        ];
        assert!(block(&items, "", BUDGET_CHARS).is_none());
    }

    /// Past the budget the block takes the session's own shape: the fold's record, in full, and
    /// everything said since it. The rows the record stands in for are not repeated.
    #[test]
    fn over_the_budget_the_record_and_its_tail_are_carried() {
        let mut items = vec![operator("a very old question that nobody needs twice")];
        items.push(TranscriptItem::System {
            text: format!(
                "{RECORD_LEAD} (full history: `transcript` tool).\n\n## Objective\n- ship it"
            ),
            origin: SystemOrigin::Update,
        });
        items.push(assistant("the answer after the fold"));
        // Small enough that the whole conversation does not fit, big enough that the record and its
        // tail do.
        let block = block(&items, "", 180).expect("the record still fits");
        assert!(
            !block.contains("a very old question"),
            "the rows the record stands in for are not repeated: {block}"
        );
        assert!(block.contains("## Objective\n- ship it"), "{block}");
        assert!(
            block.contains("assistant: the answer after the fold"),
            "{block}"
        );
    }

    /// A session that never folded has no record to fall back on, so the newest rows are what fits
    /// and the dropped count is said out loud.
    #[test]
    fn with_no_record_the_newest_rows_are_carried_and_the_cut_is_said() {
        let mut items: Vec<TranscriptItem> = (0..40)
            .map(|i| operator(&format!("question {i}")))
            .collect();
        items.push(operator("the newest question"));
        let block = block(&items, "", 200).expect("some rows fit");
        assert!(block.contains("question 39"), "{block}");
        assert!(block.contains("the newest question"), "{block}");
        assert!(!block.contains("question 0\n"), "{block}");
        assert!(block.contains("earlier rows were dropped"), "{block}");
        // The rows the budget counts are the ones between the two marks; HEAD, FOOT and the note are
        // the block's own frame, not the conversation.
        let body = block
            .split_once('\n')
            .expect("the block says what it is")
            .1
            .split_once(FOOT)
            .expect("the block says where it ends")
            .0;
        assert!(body.chars().count() <= 200 + CUT_NOTE_CHARS, "{body}");
    }

    #[test]
    fn the_facts_block_rides_at_the_end() {
        let items = vec![operator("hi")];
        let block = block(
            &items,
            "## Facts the harness recorded\n- branch: `x`",
            BUDGET_CHARS,
        )
        .expect("a conversation");
        assert!(block.ends_with("- branch: `x`"), "{block}");
    }
}
