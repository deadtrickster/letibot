//! Compaction is one more turn: the ledger's whole token region is the prompt, so appending the
//! instruction as a [`TranscriptItem`] asks for the summary over a prefix the server holds.
//! [`CompactionOutcome`] carries the measured reuse.

//! The log is the truth; the KV cache is a per-slot, evictable optimisation. A local miss costs
//! minutes and a cloud miss cents, and a cloud provider takes messages, so `plan_overrun` branches on
//! the backend. Building the new base is not here: it needs the store, which this module lacks.

use letibot_dialect::StablePrefix;
use letibot_transcript::{Speaker, SystemOrigin, TranscriptItem, UserPart};

use crate::engine::{Session, TurnEngine, TurnFailure, TurnOk};
use crate::events::{DeltaTarget, EventSink, NullSink, TurnEvent};
use crate::fidelity::{Facts, Fidelity};
use crate::length::{ContextLengthRefusal, EmptyReason, SalvageBudget};
use crate::prefix::PrefixWitness;

/// The compaction turn's instruction, on both the local and the remote path, because it is the
/// record's own words and a provider must be asked the same thing a local model is.
pub const SUMMARY_INSTRUCTION: &str = "\
The conversation above is what this record stands in for: it is what a reader will \
have instead of it, and anything you do not carry into it is lost. Write the record \
in exactly these sections, in this order, and keep every one of them even when it is \
empty:\n\
## Objective\n\
- one or two brief sentences: what the operator is trying to accomplish\n\
## Important Details\n\
- constraints, preferences, decisions and why they were taken, facts and assumptions, \
numbers still needed — or \"(none)\"\n\
## Work State\n\
### Completed\n\
- finished work, verified facts, changes made; otherwise \"(none)\"\n\
### Active\n\
- current work, partial changes, what is being investigated; otherwise \"(none)\"\n\
### Blocked\n\
- blockers, failing commands, unknowns; otherwise \"(none)\"\n\
## Next Move\n\
1. the immediate concrete action, or \"(none)\"\n\
2. the next action if known, or \"(none)\"\n\
## Relevant Files\n\
- file or directory path: why it matters, or \"(none)\"\n\
Rules: terse bullets, not prose paragraphs. Drop tool output bodies and reasoning. \
Write the state of the work, not its history: no log of the commands that ran - name a \
command only when the next step needs it. \
Preserve exact file paths, symbols, commands, error strings, URLs and identifiers \
where you know them. If you read or were sent an IMAGE, say so and say what was in it \
— the picture itself does not survive this record and cannot be looked at again, so \
what you saw is the only thing that can be carried. Do not call tools. Do not write \
about this record or about the conversation being shortened. Answer with the record \
and nothing else.";

/// The sections [`SUMMARY_INSTRUCTION`] promises, in order, as a list a test can
/// hold that text to.
pub const SUMMARY_SECTIONS: [&str; 8] = [
    "## Objective",
    "## Important Details",
    "## Work State",
    "### Completed",
    "### Active",
    "### Blocked",
    "## Next Move",
    "## Relevant Files",
];

/// What is appended when the summary turn stops inside its own reasoning and says nothing: the
/// record has to say why there is no summary rather than leave a gap.
pub const UNFINISHED_REASONING_NOTICE: &str = "\
Your reply ended inside reasoning with no output. Write the summary now.";

/// What is appended when the summary turn proposed tool calls instead of a record: the one more
/// chance a fold gets before the caller's refusal, spent on an explicit word rather than on the same
/// ask again.
pub const TOOL_CALLS_NOT_A_RECORD: &str = "\
Your reply proposed tool call(s) instead of the record. A summary is a record, not an action: \
answer with the record and nothing else. Do not call tools.";

/// How much of the room a record may claim, in per-mille of `window - prefix - headroom`.
/// A stated fraction sizes the record, because the model's guess produced a tiny one. At 150
/// the record takes 15% of the room.
pub const SUMMARY_FIDELITY_PER_MILLE: u64 = 150;

/// How much of the record's room its pins may take, in per-mille: a quarter, so the record still has
/// room to say what it did while `AGENTS.md` is carried verbatim (`pinned_tokens`).
pub const PINNED_PER_MILLE: u64 = 250;

/// The most a record may be, whatever the window: a record is the state of the work, and a window of
/// a million tokens at [`SUMMARY_FIDELITY_PER_MILLE`] asked for a history of every command instead.
pub const MAX_SUMMARY_TOKENS: u64 = 12_000;

/// The least a budget may be, so a small window still buys a record that can enumerate something.
/// Never above what the summary turn can actually write - see [`summary_budget`].
pub const MIN_SUMMARY_TOKENS: u64 = 2_000;

/// What the ask itself costs in the summary turn's room: the instruction is appended after the
/// conversation and competes with the record for the window. An allowance, since the ask is
/// not tokenized until appended; 2k against about 700 errs toward a record that fits.
pub const ASK_ROOM: u64 = 2_000;

/// Characters per token, for the one line that tells a model its room in characters: a model
/// cannot count tokens and can count lines.
pub const CHARS_PER_TOKEN: u64 = 4;

/// How long a summary turn may go without a progress event before the next one is published
/// whatever its stride: a stream that writes a few characters a second published every 32 deltas
/// left a head's spinner and clock standing still for twelve seconds (lead 61), which reads as a
/// freeze.
pub const PROGRESS_EVERY_MS: u64 = 2_000;

/// The characters of the summary carried on [`TurnEvent::CompactionProgress`] - the END of what the
/// half has written, which is what a reader who asks *written where* wants to see. 2,000 is about
/// twenty-five wrapped rows at a terminal's width, three screenfuls of the popup that draws it, and
/// it is a bounded fraction of a record: `MAX_SUMMARY_TOKENS` at [`CHARS_PER_TOKEN`] is 48,000
/// characters, so the tail is at most a twenty-fourth of one - against a copy of the whole buffer
/// in every attached head's retained log, per publish, for text nobody reads faster than it arrives.
pub const SUMMARY_TAIL_CHARS: usize = 2_000;

/// The room a summary gets, in LEDGER tokens, and which bound chose it. A struct rather than one
/// number because the sentence the operator reads has to be able to say WHY the record was as big
/// as it was, and "the ratio said so" and "the turn had no more room" are different answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryBudget {
    /// `window - prefix - headroom`: what the conversation leaves to share between the record and
    /// the span the session continues on.
    pub room: u64,
    /// `room × SUMMARY_FIDELITY_PER_MILLE`: what the ratio alone would allow.
    pub share: u64,
    /// `window - resident`: what the summary turn can actually write, since its prompt is the
    /// whole conversation and the generation has to fit beside it.
    pub writable: u64,
    /// What the record may fill: the smaller of the two, floored at [`MIN_SUMMARY_TOKENS`].
    pub tokens: u64,
    /// Which bound chose `tokens`: `room` when the ratio bound it, `turn` when the turn's own free
    /// room did.
    pub by: &'static str,
}

impl SummaryBudget {
    /// The room in characters, for the instruction's own sentence.
    pub fn chars(&self) -> u64 {
        self.tokens * CHARS_PER_TOKEN
    }

    /// The room in lines of about 120 characters, which is the unit a model can act on.
    pub fn lines(&self) -> u64 {
        self.chars() / 120
    }

    /// How much of the budget a record of `chars` characters used, in per cent. Zero when there is
    /// no budget to speak of.
    pub fn used_per_cent(&self, chars: usize) -> u64 {
        let budget = self.chars();
        if budget == 0 {
            return 0;
        }
        ((chars as u64) * 100 / budget).min(100)
    }

    /// The clause a report carries: what the record was allowed, and what bound that.
    pub fn said(&self) -> String {
        match self.by {
            "turn" => format!(
                "the record was allowed {} of {} ledger tokens - every token the summary turn \
                 had left after its own ask",
                self.tokens, self.room
            ),
            "cap" => format!(
                "the record was allowed {} of {} ledger tokens - the cap on any record, which \
                 is the state of the work and not its history",
                self.tokens, self.room
            ),
            _ => format!(
                "the record was allowed {} of {} ledger tokens, {} per mille of the room the \
                 conversation leaves",
                self.tokens, self.room, SUMMARY_FIDELITY_PER_MILLE
            ),
        }
    }

    /// What a compaction may spend keeping text verbatim (`pinned_tokens`): a stated share of
    /// the record's own room, since a pin competes with the record for the same window.
    pub fn pinned(&self) -> u64 {
        self.tokens * PINNED_PER_MILLE / 1_000
    }
}

/// The budget for one compaction of a session at `resident` ledger tokens, all in the ledger's
/// unit (`Config::planning_window`). A compaction fires at the wall, so the turn's free room
/// bounds the record as well as the ratio. The smaller wins, and the report says which.
pub fn summary_budget(
    window: u64,
    prefix_tokens: u64,
    headroom: u64,
    resident: u64,
) -> SummaryBudget {
    let room = window
        .saturating_sub(prefix_tokens)
        .saturating_sub(headroom);
    let share =
        ((room as u128 * SUMMARY_FIDELITY_PER_MILLE as u128) / 1_000).min(u64::MAX as u128) as u64;
    let writable = window.saturating_sub(resident);
    let for_the_record = writable.saturating_sub(ASK_ROOM);
    let tokens = share
        .min(for_the_record)
        .min(MAX_SUMMARY_TOKENS)
        .max(MIN_SUMMARY_TOKENS.min(for_the_record));
    let by = if tokens == MAX_SUMMARY_TOKENS && share > MAX_SUMMARY_TOKENS {
        "cap"
    } else if tokens == share {
        "room"
    } else {
        "turn"
    };
    SummaryBudget {
        room,
        share,
        writable,
        tokens,
        by,
    }
}

/// The words a verbatim tail will carry, for the fidelity gate. A tool call is included by
/// its argument text, where the path or command lives, so the tail is not re-asked for
/// something already in the base.
pub fn carried_text(items: &[TranscriptItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            TranscriptItem::User { parts, .. } => {
                for part in parts {
                    if let UserPart::Text { text } = part {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
            }
            // A delivery is a message the tail carries too, and one it does not mention is a tail
            // the gate reads as having lost the news it holds.
            TranscriptItem::Notice { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => {
                out.push_str(text);
                out.push('\n');
                for call in tool_calls {
                    out.push_str(&call.arguments);
                    out.push('\n');
                }
            }
            TranscriptItem::ToolResult { payload, .. } => {
                out.push_str(payload);
                out.push('\n');
            }
            TranscriptItem::Reasoning { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}

/// One section of the record: the heading, and the line saying what goes under it. [`SECTIONS`] is
/// the order the record keeps them in, which is the order every instruction asks for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// The heading, spelled as the instruction and the record spell it.
    pub heading: &'static str,
    /// What belongs under it, or `None` for a heading whose children carry their own asks.
    pub ask: Option<&'static str>,
}

/// The record's sections, as data: what [`summary_instruction`] asks for, what a `compact_` layer
/// chooses among, and what a test holds both texts to.
pub const SECTIONS: [Section; 8] = [
    Section {
        heading: "## Objective",
        ask: Some("- one or two sentences: what the operator is trying to accomplish"),
    },
    Section {
        heading: "## Important Details",
        ask: Some(
            "- one line per thing that constrains the work: a preference, a decision and why it was \
             taken, a number still needed, an assumption",
        ),
    },
    Section {
        heading: "## Work State",
        ask: None,
    },
    Section {
        heading: "### Completed",
        ask: Some("- one line per finished piece of work, verified fact or change made"),
    },
    Section {
        heading: "### Active",
        ask: Some("- one line per thing in progress or being investigated"),
    },
    Section {
        heading: "### Blocked",
        ask: Some("- one line per blocker, failing command or unknown"),
    },
    Section {
        heading: "## Next Move",
        ask: Some(
            "- one numbered line per next action, most immediate first, with the exact command \
             when the action is one",
        ),
    },
    Section {
        heading: "## Relevant Files",
        ask: Some(
            "- one line per file the conversation created, changed, read for what it said, or was \
             sent: its exact path, then why it matters",
        ),
    },
];

/// The rules the record is written by, after its sections: the order is the instruction's.
pub const RULES: [&str; 6] = [
    "- One line per thing. A file, a decision, an open question: each gets its own line.",
    "- Never write \"various\", \"and others\" or \"etc.\"; never fold a group of items into one \
     entry; never drop an item for being small. A reader who has your record and nothing else cannot \
     recover what you did not write.",
    "- Exact strings for exact things: file paths, symbols, commands, error strings, URLs and \
     identifiers, spelled as they appeared.",
    "- Write the state of the work, not its history. Drop tool output bodies, reasoning and the log \
     of commands that ran; carry what was concluded, what failed and what is left.",
    "- If you read or were sent an IMAGE, say so and say what was in it: the picture does not survive \
     this record.",
    "- Do not call tools. Do not write about this record or about the conversation being shortened.",
];

/// Why the record exists - the first thing every instruction says.
pub const RECORD_LEAD: &str = "The conversation above is what this record stands in for: it is what a \
     reader will have instead of it, and anything you do not carry into it is lost.";

/// What introduces the sections.
pub const SECTIONS_LEAD: &str = "Write the record in exactly these sections, in this order, and keep \
     every one of them even when it is empty:";

/// What introduces the rules.
pub const RULES_LEAD: &str = "Rules, and the second one is what a record this size gets wrong:";

/// What introduces text a session pinned: it is the record's, and not a thing to summarise.
pub const PINNED_LEAD: &str = "The session pinned the following. Each is part of the record: carry \
     it verbatim under its own heading, and do not summarise it.";

/// The instruction's last line.
pub const INSTRUCTION_TAIL: &str = "Answer with the record and nothing else.";

/// The template a record is written on, as a `compact_` layer may choose it: the headings it keeps,
/// a sentence of its own, and what the session pinned verbatim. [`Template::default`] is the
/// harness's own, byte for byte, which is what a session with no layer on the stack gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Template {
    /// The headings to keep. Empty is every one of [`SECTIONS`]; a heading [`SECTIONS`] does not
    /// have renders nothing, and `compact::Answer::validate` is what refuses it at the hook.
    pub sections: Vec<String>,
    /// A layer's own sentence, after the rules.
    pub extra: Option<String>,
    /// What is carried verbatim: the name it is pinned under, and its text.
    pub pinned: Vec<(String, String)>,
}

impl Template {
    /// The sections this template keeps, in [`SECTIONS`]' order.
    pub fn keeps(&self) -> Vec<Section> {
        SECTIONS
            .iter()
            .copied()
            .filter(|s| self.sections.is_empty() || self.sections.iter().any(|h| h == s.heading))
            .collect()
    }

    /// The headings this template keeps, which is what a `compact_` layer is handed to choose among.
    pub fn headings() -> Vec<String> {
        SECTIONS.iter().map(|s| s.heading.to_string()).collect()
    }
}

/// The instruction for a record of `budget`, on the template a caller chose: the harness's own
/// template rendered from [`SECTIONS`] and [`RULES`], with the layer's sentence and the session's
/// pins after them. One renderer, so a chosen template and the default cannot drift apart.
pub fn instruction_with(budget: &SummaryBudget, template: &Template) -> String {
    let mut out = String::new();
    out.push_str(RECORD_LEAD);
    out.push_str(&format!(
        "\nYou have room for up to about {tokens} tokens - roughly {chars} characters, or {lines} \
         lines at 120 characters. Spend it on the state of the work: a record that drops a decision, \
         an open item or a file that matters will be sent back to be written again.\n",
        tokens = budget.tokens,
        chars = budget.chars(),
        lines = budget.lines(),
    ));
    out.push_str(SECTIONS_LEAD);
    for section in template.keeps() {
        out.push('\n');
        out.push_str(section.heading);
        if let Some(ask) = section.ask {
            out.push('\n');
            out.push_str(ask);
        }
    }
    out.push('\n');
    out.push_str(RULES_LEAD);
    for rule in RULES {
        out.push('\n');
        out.push_str(rule);
    }
    if let Some(extra) = template.extra.as_deref().map(str::trim)
        && !extra.is_empty()
    {
        out.push('\n');
        out.push_str(extra);
    }
    if !template.pinned.is_empty() {
        out.push('\n');
        out.push_str(PINNED_LEAD);
        for (name, text) in &template.pinned {
            out.push_str(&format!("\n## pinned: {name}\n{}", text.trim_end()));
        }
    }
    out.push('\n');
    out.push_str(INSTRUCTION_TAIL);
    out
}

/// The instruction for a record that has a size, which is almost every compaction.
/// [`SUMMARY_INSTRUCTION`] stays for the overrun halves, whose budget is `WRITE_ROOM`. One test
/// holds the two to the same sections (`the_two_instructions_ask_for_the_same_sections`).
pub fn summary_instruction(budget: &SummaryBudget) -> String {
    instruction_with(budget, &Template::default())
}

#[cfg(test)]
mod the_record_has_a_size {
    use super::*;

    /// A real session, in ledger units: a 1,440,006-token window, a
    /// 9,103-token prompt, a headroom of a sixteenth of it, and 1,352,917 tokens resident when the
    /// compaction fired. The record it produced was 2,250 tokens.
    fn the_measured_session() -> SummaryBudget {
        summary_budget(1_440_006, 9_103, 90_000, 1_352_917)
    }

    /// The size is a stated fraction of the room and not the model's guess: the same three numbers
    /// any reader can recompute from the report.
    #[test]
    fn the_budget_is_a_stated_fraction_of_the_room() {
        let b = the_measured_session();
        assert_eq!(b.room, 1_340_903, "window - prefix - headroom");
        assert_eq!(b.share, 1_340_903 * 150 / 1_000);
        assert_eq!(
            (b.share * 1_000 / b.room).abs_diff(SUMMARY_FIDELITY_PER_MILLE),
            1,
            "the ratio is the ratio, to the last per mille an integer division can keep: {}",
            b.share
        );
    }

    /// The template is data now (`SECTIONS`, `RULES`, the three leads): this is the instruction as it
    /// was written out longhand, and the renderer must still produce it byte for byte. A prompt that
    /// moved is every session's compaction changed.
    #[test]
    fn the_template_as_data_renders_what_the_longhand_did() {
        fn longhand(budget: &SummaryBudget) -> String {
            format!(
                "\
The conversation above is what this record stands in for: it is what a reader will have \
instead of it, and anything you do not carry into it is lost.
\
You have room for up to about {tokens} tokens - roughly {chars} characters, or {lines} lines at \
120 characters. Spend it on the state of the work: a record that drops a decision, an open item \
or a file that matters will be sent back to be written again.
\
Write the record in exactly these sections, in this order, and keep every one of them even when \
it is empty:
\
## Objective
\
- one or two sentences: what the operator is trying to accomplish
\
## Important Details
\
- one line per thing that constrains the work: a preference, a decision and why it was taken, a \
number still needed, an assumption
\
## Work State
\
### Completed
\
- one line per finished piece of work, verified fact or change made
\
### Active
\
- one line per thing in progress or being investigated
\
### Blocked
\
- one line per blocker, failing command or unknown
\
## Next Move
\
- one numbered line per next action, most immediate first, with the exact command when the \
action is one
\
## Relevant Files
\
- one line per file the conversation created, changed, read for what it said, or was sent: its \
exact path, then why it matters
\
Rules, and the second one is what a record this size gets wrong:
\
- One line per thing. A file, a decision, an open question: each gets its own line.
\
- Never write \"various\", \"and others\" or \"etc.\"; never fold a group of items into one \
entry; never drop an item for being small. A reader who has your record and nothing else cannot \
recover what you did not write.
\
- Exact strings for exact things: file paths, symbols, commands, error strings, URLs and \
identifiers, spelled as they appeared.
\
- Write the state of the work, not its history. Drop tool output bodies, reasoning and the log \
of commands that ran; carry what was concluded, what failed and what is left.
\
- If you read or were sent an IMAGE, say so and say what was in it: the picture does not survive \
this record.
\
- Do not call tools. Do not write about this record or about the conversation being shortened.
\
Answer with the record and nothing else.",
                tokens = budget.tokens,
                chars = budget.chars(),
                lines = budget.lines(),
            )
        }
        assert_eq!(
            summary_instruction(&the_measured_session()),
            longhand(&the_measured_session())
        );
    }

    /// A chosen template keeps only the headings it named, in the record's own order, and a layer's
    /// sentence and the pins come after the rules: one renderer, three answers.
    #[test]
    fn a_layer_chooses_the_headings_the_sentence_and_the_pins() {
        let b = the_measured_session();
        let full = summary_instruction(&b);
        let chosen = instruction_with(
            &b,
            &Template {
                sections: vec!["## Next Move".to_string()],
                extra: Some("  Name the branch you will commit to.  ".to_string()),
                pinned: vec![(
                    "agents_md".to_string(),
                    "# the project\nrun the gate".to_string(),
                )],
            },
        );
        assert!(chosen.contains("## Next Move"), "{chosen}");
        for gone in ["## Objective", "## Important Details", "### Completed"] {
            assert!(!chosen.contains(gone), "{gone} was not chosen: {chosen}");
        }
        assert!(
            chosen.contains("Name the branch you will commit to."),
            "{chosen}"
        );
        assert!(
            chosen.find("Do not call tools").expect("the rules")
                < chosen.find("Name the branch").expect("the sentence"),
            "a layer adds to the harness's rules rather than replacing them: {chosen}"
        );
        assert!(
            chosen.contains("## pinned: agents_md\n# the project\nrun the gate"),
            "{chosen}"
        );
        assert!(chosen.ends_with(INSTRUCTION_TAIL), "{chosen}");
        // Every heading [`SECTIONS`] names is what the native text asks for, and `headings()` is
        // what a `compact_` layer is handed to choose among.
        assert_eq!(Template::headings().len(), SECTIONS.len());
        for heading in Template::headings() {
            assert!(full.contains(&heading), "{heading} in {full}");
        }
        // The pins get a stated share of the record's room, never all of it.
        assert_eq!(b.pinned(), b.tokens / 4);
    }

    /// The measured record was a fraction of what it was allowed, and at the wall the bound is the
    /// turn's own free room rather than the ratio - a 200k generation does not fit in 87k.
    #[test]
    fn the_record_that_was_produced_is_a_fraction_of_what_it_was_allowed() {
        let b = the_measured_session();
        assert_eq!(b.writable, 1_440_006 - 1_352_917);
        assert!(
            b.writable - ASK_ROOM > MAX_SUMMARY_TOKENS,
            "the turn had room for more"
        );
        assert_eq!(b.tokens, MAX_SUMMARY_TOKENS, "the cap bound it");
        assert_eq!(b.by, "cap");
        assert!(b.said().contains("the cap on any record"), "{}", b.said());
        assert!(
            b.tokens > 2_250 * 5,
            "{} against the 2,250 it wrote",
            b.tokens
        );
    }

    /// And the point of the ratio: the new base is a small part of the window, so the session has
    /// most of its span before it has to compact again.
    #[test]
    fn the_session_keeps_most_of_its_window_for_working() {
        let b = the_measured_session();
        let base = 9_103 + b.tokens;
        assert!(
            base * 100 / 1_440_006 < 10,
            "a new base of {base} of 1,440,006"
        );
    }

    /// Two bounds, and both are real: the ratio on a session that compacts with room to spare, the
    /// turn's own free room on one that compacts at the wall.
    #[test]
    fn which_bound_chose_the_budget() {
        let early = summary_budget(1_000_000, 10_000, 62_500, 100_000);
        assert_eq!(early.room, 927_500);
        assert_eq!(
            early.tokens, MAX_SUMMARY_TOKENS,
            "a million-token window is capped"
        );
        assert_eq!(early.by, "cap");

        let small = summary_budget(64_000, 4_000, 4_000, 10_000);
        assert_eq!(small.tokens, 56_000 * 150 / 1_000);
        assert_eq!(small.by, "room");
        assert!(small.said().contains("150 per mille"), "{}", small.said());

        let wall = summary_budget(262_144, 6_880, 16_384, 250_000);
        assert_eq!(wall.tokens, 262_144 - 250_000 - ASK_ROOM);
        assert_eq!(wall.by, "turn");
        assert!(
            wall.said().contains("had left after its own ask"),
            "{}",
            wall.said()
        );
    }

    /// A small window still buys a record: the floor sits under the ratio, and never above what the
    /// turn has left once its own ask is paid for.
    #[test]
    fn the_floor_buys_a_record_on_a_small_window() {
        let b = summary_budget(12_000, 1_000, 2_048, 9_000);
        assert_eq!(b.share, 1_342, "under the floor");
        assert_eq!(b.tokens, 1_000, "what the window has left, less the ask");
        assert!(b.tokens <= b.writable, "{} of {}", b.tokens, b.writable);

        // And with room to spare, the floor is the least it ever gets.
        let roomy = summary_budget(12_000, 1_000, 2_048, 5_000);
        assert_eq!(roomy.tokens, MIN_SUMMARY_TOKENS);
    }

    /// Whatever the inputs, a budget never asks for a token the window has not got: a prompt larger
    /// than the window, a resident past it, and nothing at all are all arithmetic, not panics.
    #[test]
    fn a_budget_never_exceeds_what_the_turn_can_write() {
        for (window, prefix, headroom, resident) in [
            (262_144, 6_880, 16_384, 250_000),
            (8_192, 8_000, 2_048, 8_192),
            (0, 0, 0, 0),
            (1_000, 10_000, 500, 2_000),
            (1_440_006, 9_103, 90_000, 1_352_917),
        ] {
            let b = summary_budget(window, prefix, headroom, resident);
            assert!(
                b.tokens <= b.writable,
                "{window}/{prefix}/{headroom}/{resident}: {} > {}",
                b.tokens,
                b.writable
            );
            assert!(b.tokens <= window, "{window}: {} tokens", b.tokens);
            assert!(
                b.tokens <= b.writable.saturating_sub(ASK_ROOM),
                "{window}: a record that does not fit beside its own ask"
            );
        }
    }

    /// The instruction carries the number, and it does not carry the word that did the damage:
    /// *"write a compact factual record"* is what produced 2,250 tokens for 3,590 rows.
    #[test]
    fn the_instruction_states_the_budget_and_asks_for_every_line() {
        let b = the_measured_session();
        let text = summary_instruction(&b);
        assert!(
            text.contains(&b.tokens.to_string()),
            "the number the model is measured against: {}",
            b.tokens
        );
        assert!(
            text.contains(&b.lines().to_string()),
            "and the unit it can act on"
        );
        assert!(
            !text.to_lowercase().contains("compact"),
            "R22: the word was doing damage no number beside it undoes"
        );
        assert!(text.contains("One line per thing"));
        assert!(text.contains("Never write \"various\""));
        // The ask is a string literal with line continuations, which is exactly where a newline goes
        // missing: every heading starts a LINE, and no continuation backslash survives into it.
        assert!(
            text.contains("\n## Relevant Files\n"),
            "a heading has to start its own line: {text}"
        );
        assert!(!text.contains('\\'), "a continuation in the text: {text}");
    }

    /// A section is a question, and an absent section is a question nobody was asked
    /// (`docs/compaction.md`) - so the budgeted instruction asks every one of them.
    #[test]
    fn the_budgeted_instruction_keeps_every_section() {
        let text = summary_instruction(&the_measured_session());
        for section in SUMMARY_SECTIONS {
            assert!(text.contains(section), "the instruction lost {section}");
        }
    }

    /// Two texts - the overrun halves keep the older one - and the sections are the part a
    /// reader depends on, so one test holds the pair together.
    #[test]
    fn the_two_instructions_ask_for_the_same_sections() {
        let budgeted = summary_instruction(&the_measured_session());
        for section in SUMMARY_SECTIONS {
            assert!(
                SUMMARY_INSTRUCTION.contains(section),
                "the overrun instruction lost {section}"
            );
            assert!(
                budgeted.contains(section),
                "the budgeted one lost {section}"
            );
        }
        for text in [SUMMARY_INSTRUCTION, budgeted.as_str()] {
            assert!(text.contains("Do not call tools"));
            assert!(text.contains("IMAGE"));
        }
    }

    /// How much of its room a record used, which is the other half of "sized to what it holds": a
    /// record at 11% of a 348k-character allowance is not the 600:1 record this entry is about.
    #[test]
    fn how_much_of_the_budget_a_record_used() {
        let b = the_measured_session();
        assert_eq!(b.chars(), b.tokens * 4);
        assert_eq!(b.used_per_cent(2_250 * 4), 18);
        assert_eq!(
            b.used_per_cent(b.chars() as usize * 2),
            100,
            "capped, never 200"
        );
    }
}

/// What a length-finished summary turn spent before it wrote, in the tokens the turn measured:
/// everything it generated, less the share its own text accounts for at [`CHARS_PER_TOKEN`]. An
/// estimate, said as one wherever it is printed, because the wire reports one number for the
/// thinking and the record together.
pub fn reasoning_spent(generated: u64, wrote_chars: usize) -> u64 {
    generated.saturating_sub(wrote_chars as u64 / CHARS_PER_TOKEN)
}

/// What the model is told when its record was cut at the door's length limit: the retry gets a cap
/// that pays for the thinking as well as the record, and the reason is in the words.
pub const CUT_RECORD_NOTICE: &str = "\
 Your reply was cut off at the model's length limit before the record ended. Write the whole \
record now.";

/// A length-finished attempt, as the ladder and the refusal read it: the turn's id, the tokens it
/// generated, the characters of record it wrote, and the words this KIND of cut owes the model.
/// `None` for anything that is not a finish on the length limit - an endpoint's refusal is the retry
/// ladder's, not this one's.
struct Cut {
    turn_id: String,
    generated: u64,
    /// Characters of record: zero when the reply had none, which is its own kind of cut.
    wrote: usize,
    notice: &'static str,
}

fn length_finish(run: &Result<TurnOk, TurnFailure>) -> Option<Cut> {
    match run {
        Ok(ok) if ok.truncated => Some(Cut {
            turn_id: ok.turn_id.clone(),
            generated: ok.metrics.predicted_tokens,
            wrote: harvest(&ok.items).summary.len(),
            notice: CUT_RECORD_NOTICE,
        }),
        Ok(_) => None,
        Err(TurnFailure::UnfinishedReasoning { turn_id, metrics }) => Some(Cut {
            turn_id: turn_id.clone(),
            generated: metrics.predicted_tokens,
            wrote: 0,
            notice: UNFINISHED_REASONING_NOTICE,
        }),
        Err(TurnFailure::EmptyLength {
            turn_id,
            reason,
            metrics,
        }) => Some(Cut {
            turn_id: turn_id.clone(),
            generated: metrics.predicted_tokens,
            wrote: 0,
            notice: empty_length_notice(*reason),
        }),
        // The salvage budget's own word, which carries no figures: a third attempt after two cuts.
        Err(TurnFailure::SalvageExhausted { turn_id, .. }) => Some(Cut {
            turn_id: turn_id.clone(),
            generated: 0,
            wrote: 0,
            notice: CUT_RECORD_NOTICE,
        }),
        Err(_) => None,
    }
}

/// What is appended when the summary turn spends its whole output on reasoning and
/// nothing was kept: the answer this turn owes is the summary.
fn empty_length_notice(_reason: EmptyReason) -> &'static str {
    "Your reply was all reasoning and nothing was kept. Write the summary now."
}

/// What a compaction turn leaves behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOutcome {
    pub turn_id: String,
    /// The summary text, verbatim as the model wrote it. Nothing here has edited
    /// it; the caller builds the new base from it.
    pub summary: String,
    /// Tool calls the summary turn proposed. A summary turn has no business
    /// calling tools; surfaced rather than swallowed, and a caller that is about
    /// to trust the summary should refuse on a non-zero count.
    pub tool_calls: usize,
    /// The model ran out of room before it finished the summary. Surfaced rather than refused: a
    /// session that cannot summarise must still be told why.
    pub truncated: bool,
    /// `cached_tokens` from the turn's metrics: how much of the prefix the server says it reused.
    /// Disclosed rather than acted on, because it is the server's claim.
    pub cached_tokens: u64,
    /// What the prefix invariant permitted the server to reuse: the previous
    /// turn's prompt plus its committed generation. The gap to `cached_tokens` is
    /// the server's, not ours - the prompts are proven identical over the span.
    pub reusable: u64,
    /// Tokens the summary turn generated - reasoning included. The summary's own
    /// size in the new base is at most the visible part of this.
    pub generated_tokens: u64,
    /// The room this record was given, when the compaction had a size at all: `None` on the
    /// overrun halves.
    pub budget: Option<SummaryBudget>,
    /// What the record kept of what the conversation held, measured against the structure of the
    /// transcript. `None` when nothing was measured - the overrun halves, and any compaction that
    /// never got as far as a record.
    pub fidelity: Option<Fidelity>,
}

/// What a record is asked for, when it has a size: the budget it may fill, and the text of
/// whatever the compaction carries verbatim beside it - the tail's items are in the new base, so a
/// fact they hold is not a fact the record dropped, and the gate must not re-ask for it.
pub struct SummaryAsk<'a> {
    pub budget: SummaryBudget,
    /// The verbatim tail, as the words it will be carried as: what the new base holds beside the
    /// record, so a fact in it is not one the record dropped. Empty when the rule allowed no tail.
    pub carried: &'a str,
    /// The template a `compact_` layer chose, or `None` for the harness's own - which is what the
    /// re-seat's summary asks with, since a re-seat is not a compaction.
    pub template: Option<&'a Template>,
}

/// Who answers a summary turn. The engine knows no provider unless given one, and a metered
/// session's summary sent to the local model overflows its context.
pub enum Answerer<'a> {
    /// The daemon's own endpoint, for a session that runs there anyway.
    Local,
    /// [`Answerer::Local`] with the live session's tier-3 late items, carried by a harness whose
    /// fold runs in a scratch session: the scratch opens on the prefix alone and would otherwise
    /// diverge from the cached turn right after the tool schemas.
    LocalWithLate { late: Vec<TranscriptItem> },
    /// The session's provider, with the prefix's system prompt and its tools. The tools are part of
    /// the cached prefix, so dropping them would read the whole history cold. They do not provoke a
    /// `reasoning_content` demand. Sizing the span to fit is `plan_overrun`'s job.
    Provider {
        backend: &'a dyn letibot_backend::MessagesBackend,
        system: &'a str,
        tools_json: &'a [String],
    },
}

impl Answerer<'_> {
    /// Take one attempt at the summary. `max_output_tokens` is the door's own cap for this attempt
    /// (see [`summary_output_tokens`]); the local `/completion` path has no cap field to send -
    /// its lead closes the reasoning block, which is what keeps the record in its room.
    fn run(
        &self,
        engine: &mut TurnEngine,
        session: &mut Session,
        sink: &mut dyn EventSink,
        max_output_tokens: Option<u32>,
    ) -> Result<TurnOk, TurnFailure> {
        match self {
            Answerer::Local | Answerer::LocalWithLate { .. } => engine.run_turn(session, sink),
            Answerer::Provider {
                backend,
                system,
                tools_json,
            } => engine.run_turn_messages(
                session,
                sink,
                &mut crate::steering::NoSteering,
                *backend,
                system,
                // The same prefix every other turn sends: a different one turns the
                // summary into a cold prefill on the largest conversation in the
                // session.
                tools_json,
                max_output_tokens,
            ),
        }
    }
}

/// Run the compaction turn: append the instruction as a system update and take the turn that
/// answers it. A fold that fails leaves the transcript where it found it. `ask` sizes the
/// record: the budget and the measured tail. `None` is the overrun path and the tests.
#[allow(clippy::too_many_arguments)] // the ask is the caller's fact and does not belong to the engine
pub fn run_compaction(
    engine: &mut TurnEngine,
    session: &mut Session,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    ladder: &mut letibot_http::retry::Ladder,
    ask: Option<&SummaryAsk<'_>>,
) -> Result<CompactionOutcome, TurnFailure> {
    // The facts are read BEFORE the instruction lands: the instruction is not part of what the
    // conversation held, and a record measured against its own ask would always name the ask.
    let facts = ask.map(|_| {
        let mut facts = Facts::of(&session.items);
        // What the model reads besides the items: an identifier it copied from there is not new.
        for item in session.late_items() {
            facts.hold_item(item);
        }
        match answerer {
            Answerer::Provider { system, .. } => facts.hold(system),
            Answerer::LocalWithLate { late } => late.iter().for_each(|i| facts.hold_item(i)),
            Answerer::Local => {}
        }
        facts
    });
    let mark = session.items.len();
    let out = compact_turn(engine, session, sink, answerer, ladder, ask, facts);
    if engine.cancel_requested() {
        undo_failed_fold(session, mark);
        return Err(TurnFailure::Cancelled);
    }
    if out.is_err() {
        undo_failed_fold(session, mark);
    }
    out
}

/// [`run_compaction`] with its stream shown as the compaction's progress line, never typed out as a
/// turn: only [`TurnEvent::CompactionProgress`] reaches `sink`. Also returns what its rounds cost,
/// which the caller reports since no ending carries it.
pub fn run_compaction_as_progress(
    engine: &mut TurnEngine,
    session: &mut Session,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    ladder: &mut letibot_http::retry::Ladder,
    ask: Option<&SummaryAsk<'_>>,
    // The session's last measured `(ledger, model)` pair (`Config::scale()`): what makes the line's
    // size the MODEL's count before the fold's own round reports it.
    measured: Option<(u64, u64)>,
) -> Result<(CompactionOutcome, Option<u64>), TurnFailure> {
    let mut progress = CompactionSink::new(sink, 1, 1, session.ledger.len() as u64, measured);
    progress.publish();
    let out = run_compaction(engine, session, &mut progress, answerer, ladder, ask)?;
    progress.publish();
    Ok((out, progress.cost_micros))
}

/// Undo what a fold appended that did not become a record: the instruction, and the notices a
/// salvage wrote. The ledger is FORKED rather than truncated, because the region is append-only and
/// it must stay as long as the items: a longer ledger pairs later rows with the wrong item.
fn undo_failed_fold(session: &mut Session, mark: usize) -> bool {
    if session.items.len() <= mark {
        return true;
    }
    match session.ledger.fork(&session.transcript_id, mark) {
        Ok(ledger) => {
            session.items.truncate(mark);
            session.ledger = ledger;
            true
        }
        // The rows stay, and it is said: worse than the record, and still better than a
        // transcript whose two halves have stopped being the same list.
        Err(e) => {
            eprintln!(
                "letibot: a summary turn was not rolled back ({e}); its {} item(s) stay in the \
                 transcript",
                session.items.len() - mark
            );
            false
        }
    }
}

/// Take back a summary turn the caller REFUSED - it proposed tool calls, so it is not a record -
/// and the witness that turn left, which names a prompt the ledger no longer holds. A refusal is
/// not a failure the turn crate can see, so this is the caller's call, once, for both its doors.
pub fn undo_refused_summary(session: &mut Session, mark: usize, witness: Option<PrefixWitness>) {
    if undo_failed_fold(session, mark) {
        session.restore_witness(witness);
    }
}

#[allow(clippy::too_many_arguments)] // the ask and its facts are the caller's, as above
fn compact_turn(
    engine: &mut TurnEngine,
    session: &mut Session,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    ladder: &mut letibot_http::retry::Ladder,
    ask: Option<&SummaryAsk<'_>>,
    facts: Option<Facts>,
) -> Result<CompactionOutcome, TurnFailure> {
    let instruction = TranscriptItem::System {
        text: match ask {
            Some(a) => match a.template {
                Some(template) => instruction_with(&a.budget, template),
                None => summary_instruction(&a.budget),
            },
            None => SUMMARY_INSTRUCTION.to_string(),
        },
        origin: SystemOrigin::Update,
    };
    session
        .append_items(engine, &[instruction], sink)
        .map_err(TurnFailure::from)?;

    // A user item, not a system update: this is the harness talking to the model
    // mid-compaction, and a system message at the end of a request is the shape a provider
    let mut reasked = false;
    // A reply that ended normally with no text is asked once more, as a cut one is.
    let mut empty_asked = false;
    // A reply that proposed tool calls is asked once more too: an agentic model with its tools in
    // the cached prefix can read "write the record" as work, and refusing that answer loses the
    // whole generation and the fold. The second such answer is the caller's refusal.
    let mut calls_asked = false;
    // The summary turn's own ladder. A record the length limit cut is retried ONCE, with a cap that
    // also pays for the thinking the first attempt spent, and then refused with the numbers: looping
    // to the session's salvage cap spent four attempts on one record and failed the fold anyway
    // (measured: "4 consecutive length salvages; the cap is spent"). The session's own streak is not
    // this turn's and neither grows nor is spent by it.
    let mut cap = summary_output_tokens(ask.map(|a| &a.budget));
    let first_cap = cap;
    let mut retried = false;
    // The first cut's own measurement, because the attempt that spends the budget's last salvage
    // carries no figures at all - and a refusal that says "0 tokens" is not a diagnosis.
    let mut spent: Option<(u64, usize)> = None;
    // Where the turn's own rows begin: the instruction is this fold's and stays, everything after it
    // is an attempt's and is taken back when the attempt is cut.
    let mut from = session.items.len();
    // A whole record that was sent back for its gaps, and where its rows end. The second ask can
    // only improve on it: an answer that is not a record leaves this one standing.
    let mut held: Option<(TurnOk, Harvest, Option<Fidelity>, usize)> = None;
    let was_salvage = engine.salvage;
    engine.salvage = SalvageBudget::new(1);
    let template = ask.and_then(|a| a.template).cloned().unwrap_or_default();
    let asked_chars = ask.map_or(WRITE_ROOM * CHARS_PER_TOKEN, |a| a.budget.chars());
    // A door whose thinking switch is rendered by its template would send the summary a prompt
    // whose head differs from the conversation's, and its prefix cache would reuse none of it: the
    // record is then written after thinking, which the cap already pays for.
    let reshapes = matches!(answerer, Answerer::Provider { backend, .. } if backend.thinking_off_reshapes_the_prompt());
    let turned = engine.without_reasoning_if(
        !reshapes,
        |engine| -> Result<(TurnOk, Harvest, Option<Fidelity>), TurnFailure> {
            loop {
                let mut heard = ThoughtHeard::over(&mut *sink);
                let run = answerer.run(engine, session, &mut heard, Some(cap));
                let thought = heard.thought;
                if engine.cancel_requested() {
                    return Err(TurnFailure::Cancelled);
                }
                if let Some(cut) = length_finish(&run) {
                    let (generated, wrote) = match cut.generated + cut.wrote as u64 {
                        0 => spent.unwrap_or((0, 0)),
                        _ => (cut.generated, cut.wrote),
                    };
                    let reasoning = reasoning_spent(generated, wrote);
                    // A third attempt would spend the room the same way, and a record cut in half
                    // is not the record the conversation is folded onto.
                    if retried {
                        return Err(TurnFailure::SummaryCutOff {
                            turn_id: cut.turn_id,
                            cap: first_cap,
                            raised: cap,
                            generated,
                            reasoning,
                            wrote,
                            asked: asked_chars,
                        });
                    }
                    retried = true;
                    spent = Some((generated, wrote));
                    // The rows the cut attempt committed are taken back, so the retry reads as one
                    // attempt and the fork measures one record. A ledger that will not fork says so
                    // itself and the retry goes on: the alternative is no record at all.
                    undo_failed_fold(session, from);
                    // The retry buys the thinking the first attempt already spent out of the same
                    // cap, so what it writes is not what the thought left over.
                    cap = cap.saturating_add(reasoning.min(u64::from(u32::MAX)) as u32);
                    append_salvage_notice(session, engine, sink, cut.notice)?;
                    continue;
                }
                match run {
                    Ok(ok) => {
                        let mut record = harvest(&ok.items);
                        record.or_from_thought(&ok.items, &template);
                        // Tool calls are the caller's refusal, with its own witness: only a reply
                        // that was thinking alone is asked again.
                        if record.summary.trim().is_empty()
                            && record.tool_calls == 0
                            && !empty_asked
                            && held.is_none()
                        {
                            empty_asked = true;
                            eprintln!("letibot: {}", no_text_said(&ok));
                            undo_failed_fold(session, from);
                            append_salvage_notice(
                                session,
                                engine,
                                sink,
                                empty_length_notice(EmptyReason::ReasoningOnly),
                            )?;
                            continue;
                        }
                        // A record that proposed calls is not a record either: asked once more, with
                        // the attempt's rows taken back so the retry carries none of them.
                        if record.tool_calls > 0 && !calls_asked && held.is_none() {
                            calls_asked = true;
                            undo_failed_fold(session, from);
                            append_salvage_notice(session, engine, sink, TOOL_CALLS_NOT_A_RECORD)?;
                            continue;
                        }
                        let fidelity = match (ask, facts.as_ref()) {
                            (Some(a), Some(f)) => {
                                Some(f.measure(&format!("{}\n{}", record.summary, a.carried)))
                            }
                            _ => None,
                        };
                        // Asked once. A record that dropped most of what the conversation held is sent back with the
                        // gap named; if the second answer is thin too, that is the answer.
                        if !reasked
                            && let Some(f) = &fidelity
                            && let Some(gap) = f.ask_again()
                        {
                            reasked = true;
                            if record.is_a_record() {
                                held = Some((ok, record, fidelity, session.items.len()));
                            }
                            append_salvage_notice(session, engine, sink, &gap)?;
                            from = session.items.len();
                            continue;
                        }
                        break Ok((ok, record, fidelity));
                    }
                    // An endpoint that failed is the retry policy's, not the salvage's: safe here for the
                    // same reason the summary path is.
                    Err(TurnFailure::Http(e)) => match ladder.failed(&e) {
                        // The wait is the policy's own, bounded by its longest step; the
                        // alternative is a summary turn nobody tried twice.
                        Some(wait) => std::thread::sleep(wait),
                        None => return Err(TurnFailure::Http(e)),
                    },
                    // A guard trip commits nothing, so the log is the only place its thought is read.
                    Err(TurnFailure::Guard { turn_id, trip }) => {
                        if !thought.is_empty() {
                            eprintln!("letibot: {}", guard_said(trip.code, &thought, &template));
                        }
                        return Err(TurnFailure::Guard { turn_id, trip });
                    }
                    // Everything that is not a length finish: a spent budget, a
                    // stream that broke. Propagating is honest - a compaction that did not run must
                    // say so.
                    Err(e) => return Err(e),
                }
            }
        },
    );
    engine.salvage = was_salvage;
    let (ok, record, fidelity) = match (turned, held) {
        (Err(TurnFailure::Cancelled), _) => return Err(TurnFailure::Cancelled),
        (Ok(second), Some(_)) if second.1.is_a_record() => second,
        (second, Some((ok, record, fidelity, end))) => {
            let why = match second {
                Ok((ok, record, _)) if record.tool_calls == 0 => no_text_said(&ok),
                Ok((_, record, _)) => format!("it proposed {} tool call(s)", record.tool_calls),
                Err(e) => e.to_string(),
            };
            eprintln!(
                "letibot: the second ask for a fuller record gave none ({why}); the first record \
                 is kept"
            );
            undo_failed_fold(session, end);
            (ok, record, fidelity)
        }
        (turned, None) => turned?,
    };

    let Harvest {
        summary,
        tool_calls,
        truncated,
        ..
    } = record;
    let reusable = match &ok.metrics.prefix_check {
        crate::prefix::PrefixCheck::Held {
            expected_cached_min,
            ..
        } => *expected_cached_min,
        // FirstTurn and Skipped both mean nobody measured a reuse: a session
        // with no previous turn has nothing to reuse, and a skipped check is
        // reported as a zero, never as a pass.
        _ => 0,
    };
    Ok(CompactionOutcome {
        turn_id: ok.turn_id,
        summary,
        tool_calls,
        truncated,
        cached_tokens: ok.metrics.cached_tokens,
        reusable,
        generated_tokens: ok.metrics.predicted_tokens,
        budget: ask.map(|a| a.budget),
        fidelity,
    })
}

/// What a summary turn produced, read off its items: a free function because it is the part
/// worth testing without a model.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Harvest {
    pub summary: String,
    pub tool_calls: usize,
    pub truncated: bool,
    /// How many whole units the span lost before this record was asked for, and the bytes of body
    /// they cost: what the summariser was never shown, and so what the record cannot name.
    pub evicted: usize,
    pub gone: usize,
    /// The units themselves, in the order the eviction spent them. The caller writes their map into
    /// the new base and lets `recall` reach their bodies, so it needs these and not a count.
    pub units: Vec<crate::evict::Unit>,
    /// The prompt this pass was sent, as the ledger counts it and as the door did: what a rolling
    /// fold plans its next pass by. `None` when the door reported no count.
    pub door_count: Option<(u64, u64)>,
}

impl Harvest {
    /// Whether this answer can stand in for the conversation: it has text and asked for no work.
    fn is_a_record(&self) -> bool {
        self.tool_calls == 0 && !self.summary.trim().is_empty()
    }

    /// An answer with no text whose thought holds the record: the record is taken from there. A
    /// thinking model can write the whole of it before it closes the thought, and then stop.
    fn or_from_thought(&mut self, items: &[TranscriptItem], template: &Template) {
        if self.tool_calls > 0 || !self.summary.trim().is_empty() {
            return;
        }
        let thought = thought_of(items);
        if let Some(record) = folds_record_in(&thought, template) {
            eprintln!(
                "letibot: a summary turn answered in its thought: {} of its {} character(s) are \
                 the record",
                record.chars().count(),
                thought.chars().count()
            );
            self.summary = record;
        }
    }
}

/// The record of a fold on `template` that `thought` holds.
fn folds_record_in(thought: &str, template: &Template) -> Option<String> {
    let sections = template.keeps();
    // An empty section is allowed; a record of mostly headings is an outline.
    let least = sections.len() / 2 + 1;
    record_in_thought(thought, &sections, &template.pinned, least)
}

fn thought_of(items: &[TranscriptItem]) -> String {
    let thoughts: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    thoughts.join("\n\n")
}

/// The last complete record in a thought: every heading of `sections`, in order, from the first to
/// the end of the last one's list, with at least `least` of them written. A draft a later one
/// replaced, a bare outline, the instruction quoted back and the deliberation around the record
/// are not it.
pub(crate) fn record_in_thought(
    thought: &str,
    sections: &[Section],
    pinned: &[(String, String)],
    least: usize,
) -> Option<String> {
    let lines: Vec<&str> = thought.lines().collect();
    let first = heading_name(sections.first()?.heading)?;
    let is = |line: &str, want: &str| {
        heading_name(line).is_some_and(|name| name.eq_ignore_ascii_case(want))
    };
    let starts: Vec<usize> = (0..lines.len()).filter(|i| is(lines[*i], &first)).collect();
    starts.iter().enumerate().rev().find_map(|(n, start)| {
        let end = starts.get(n + 1).copied().unwrap_or(lines.len());
        complete_record(&lines[*start..end], sections, pinned, least)
    })
}

/// `lines` as one record, cut where its last section ends, or `None` when a section is missing.
fn complete_record(
    lines: &[&str],
    sections: &[Section],
    pinned: &[(String, String)],
    least: usize,
) -> Option<String> {
    let heading_at = |from: usize, want: &str| {
        (from..lines.len())
            .find(|i| heading_name(lines[*i]).is_some_and(|name| name.eq_ignore_ascii_case(want)))
    };
    let mut at = 0;
    let mut written = 0;
    for section in sections {
        at = heading_at(at, &heading_name(section.heading)?)? + 1;
        let body = lines[at..]
            .iter()
            .take_while(|l| heading_name(l).is_none())
            .map(|l| l.trim())
            .find(|l| !l.is_empty());
        if body.is_some_and(|l| section.ask.is_none_or(|ask| !ask.starts_with(l))) {
            written += 1;
        }
    }
    if written < least {
        return None;
    }
    // What the session pinned follows the sections verbatim, so nothing in it marks an end.
    for (name, _) in pinned {
        at = heading_at(at, &format!("pinned: {name}"))? + 1;
    }
    let mut end = lines.len();
    if pinned.is_empty() {
        for i in at..lines.len() {
            let line = lines[i];
            let prose = !line.starts_with([' ', '\t']) && !is_list_line(line);
            let after_a_gap = lines[i - 1].trim().is_empty();
            if heading_name(line).is_some()
                || is_closing_tag(line)
                || (!line.trim().is_empty() && after_a_gap && prose)
            {
                end = i;
                break;
            }
        }
    }
    Some(lines[..end].join("\n").trim_end().to_string())
}

/// `</parameter>`, `</output>`: the end of a wrapper darwin never opened, not a line of the record.
fn is_closing_tag(line: &str) -> bool {
    line.trim()
        .strip_prefix("</")
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|name| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn is_list_line(line: &str) -> bool {
    line.starts_with(['-', '*', '+', '`', '|'])
        || line
            .split_once(['.', ')'])
            .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod a_record_written_in_the_thought {
    use super::*;

    /// The shape darwin sent: no lead-in, every heading, nothing after the last list.
    const RECORD: &str = "## Objective\n- One fix, one package: a package seat and the seat that \
        started it must reach each other\n\n## Important Details\n- Brief: `gap-followups.md`\n\n\
        ## Work State\n\n### Completed\n- the resolver\n\n### Active\n- the check on xmg\n\n\
        ### Blocked\n- (none)\n\n## Next Move\n1. read the verdict\n2. push\n\n\
        ## Relevant Files\n- `docs/room.md`: the two sections\n  and their tests\n\n\
        - `roster.rs`: the starter";

    fn taken(thought: &str) -> Option<String> {
        taken_on(thought, &Template::default())
    }

    fn taken_on(thought: &str, template: &Template) -> Option<String> {
        let mut answer = Harvest::default();
        let items = [TranscriptItem::Reasoning {
            text: thought.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        }];
        answer.or_from_thought(&items, template);
        (!answer.summary.is_empty()).then_some(answer.summary)
    }

    #[test]
    fn a_thought_that_is_the_record_is_taken_whole() {
        assert_eq!(taken(&format!("{RECORD}\n")).as_deref(), Some(RECORD));
    }

    #[test]
    fn the_deliberation_around_it_stays_out() {
        for after in [
            "\n\nThat covers it. Now write it out.",
            "\n## Check\n- all there",
            "\n</parameter>\n</function>\n</tool_call>",
            "\n</output>",
        ] {
            let thought = format!("I need the sections. Let me draft.\n\n{RECORD}{after}");
            assert_eq!(taken(&thought).as_deref(), Some(RECORD), "{after}");
        }
    }

    /// The loop alone fills the guard's span, so the line reaches back past it.
    #[test]
    fn a_guarded_thought_is_told_with_what_came_before_its_loop() {
        let looped = " record.\n- `q`.\n- Nothing.\n- End.\n- `q`.\n- End of".repeat(21);
        let mut inner = crate::events::RecordingSink::new();
        let mut heard = ThoughtHeard::over(&mut inner);
        for text in [RECORD, looped.as_str()] {
            heard.emit(TurnEvent::Delta {
                turn_id: "t".into(),
                target: DeltaTarget::Reasoning,
                text: text.into(),
            });
        }
        let said = guard_said("repetition_collapse", &heard.thought, &Template::default());
        assert!(said.contains("a whole record is in it"), "{said}");
        assert!(said.contains("`roster.rs`: the starter record."), "{said}");
        assert_eq!(inner.events.len(), 2, "every event is passed on");
        let said = guard_said("repetition_collapse", &looped, &Template::default());
        assert!(said.contains("no whole record is in it"), "{said}");
    }

    #[test]
    fn the_last_complete_draft_wins() {
        let first = RECORD.replace("the resolver", "an early draft");
        assert_eq!(
            taken(&format!("{first}\n\nAgain:\n\n{RECORD}")).as_deref(),
            Some(RECORD)
        );
        let begun = format!("{RECORD}\n\nAgain:\n\n## Objective\n- One fix");
        assert_eq!(taken(&begun).as_deref(), Some(RECORD));
    }

    #[test]
    fn a_part_an_outline_and_the_instruction_are_not_records() {
        let cut = RECORD.split("## Next Move").next().unwrap();
        assert_eq!(taken(cut), None);
        assert_eq!(taken(&SUMMARY_SECTIONS.join("\n")), None);
        let budget = summary_budget(262_144, 6_880, 16_384, 200_000);
        assert_eq!(taken(&summary_instruction(&budget)), None);
        assert_eq!(taken("I should call `read` first."), None);
    }

    #[test]
    fn a_templates_own_headings_and_pins_are_what_is_asked_for() {
        let template = Template {
            sections: vec!["## Objective".into(), "## Next Move".into()],
            pinned: vec![("rules".into(), "Be terse.".into())],
            ..Template::default()
        };
        let whole = "## Objective\n- a\n## Next Move\n1. b\n## pinned: rules\nBe terse.\n\n\
                     And exact.";
        assert_eq!(taken_on(whole, &template).as_deref(), Some(whole));
        assert_eq!(
            taken_on("## Objective\n- a\n## Next Move\n1. b", &template),
            None
        );
    }
}

/// Passes every event on and keeps the thought as it streams: a stopped turn commits no rows.
struct ThoughtHeard<'a> {
    inner: &'a mut dyn EventSink,
    thought: String,
}

impl<'a> ThoughtHeard<'a> {
    fn over(inner: &'a mut dyn EventSink) -> Self {
        ThoughtHeard {
            inner,
            thought: String::new(),
        }
    }
}

impl EventSink for ThoughtHeard<'_> {
    fn emit(&mut self, event: TurnEvent) {
        if let TurnEvent::Delta {
            target: DeltaTarget::Reasoning,
            text,
            ..
        } = &event
        {
            self.thought.push_str(text);
        }
        self.inner.emit(event);
    }
}

/// Twice what the text guard needs to call a loop, so the log shows what came before one too.
const GUARDED_TAIL: usize = 2 * crate::guards::TEXT_REPEAT_MIN_SPAN;

/// How a summary turn a guard stopped is told in the daemon's log.
fn guard_said(code: &str, thought: &str, template: &Template) -> String {
    let chars = thought.chars().count();
    let end: String = thought
        .chars()
        .skip(chars.saturating_sub(GUARDED_TAIL))
        .collect();
    let holds = match folds_record_in(thought, template) {
        Some(_) => "a whole record is in it",
        None => "no whole record is in it",
    };
    format!(
        "a summary turn was stopped by `{code}`: {chars} character(s) of thinking, {holds}, \
         ending {end:?}"
    )
}

/// How an answer without a record is told in the daemon's log: its rows are taken back, so this
/// line is all that is left to say what the model wrote instead.
fn no_text_said(ok: &TurnOk) -> String {
    let thought = thought_of(&ok.items);
    let chars = thought.chars().count();
    let end: String = thought.chars().skip(chars.saturating_sub(200)).collect();
    format!(
        "a summary turn answered with no text: {} token(s), {chars} character(s) of thinking, \
         ending {end:?}",
        ok.metrics.predicted_tokens
    )
}

pub fn harvest(items: &[TranscriptItem]) -> Harvest {
    let mut h = Harvest::default();
    for item in items {
        if let TranscriptItem::Assistant {
            text,
            tool_calls,
            truncated,
            ..
        } = item
        {
            h.summary.push_str(text);
            h.tool_calls += tool_calls.len();
            // ANY truncated part truncates the whole: the summary is the
            // concatenation, so a cut in the middle is a cut in the result.
            h.truncated |= *truncated;
        }
    }
    h
}

#[cfg(test)]
mod harvesting_a_summary {
    use super::*;

    fn assistant(text: &str, truncated: bool) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: vec![],
            truncated,
        }
    }

    #[test]
    fn a_whole_summary_is_not_marked_cut() {
        let h = harvest(&[assistant("# Session Record\n…complete…", false)]);
        assert!(!h.truncated);
        assert_eq!(h.tool_calls, 0);
        assert!(h.summary.contains("complete"));
    }

    /// The measured case: the model ran out of room mid-expression.
    #[test]
    fn a_summary_that_ran_out_of_room_is_marked_cut() {
        let h = harvest(&[assistant(
            "…`super::quarantine(call_id, &page.final_url, &page",
            true,
        )]);
        assert!(
            h.truncated,
            "the flag the engine stamped must survive the harvest"
        );
    }

    /// One cut part cuts the whole, because the summary is their concatenation.
    #[test]
    fn a_cut_anywhere_cuts_the_result() {
        let h = harvest(&[assistant("first ", false), assistant("second", true)]);
        assert!(h.truncated);
        assert_eq!(h.summary, "first second");
    }
}

/// Append one salvage notice as a user item: what this crate owes is the transcript row, and a
/// user row is the only one a later turn is sure to read.
fn append_salvage_notice(
    session: &mut Session,
    engine: &TurnEngine,
    sink: &mut dyn EventSink,
    text: &str,
) -> Result<(), TurnFailure> {
    let item = TranscriptItem::User {
        // `Agent`, not the operator: the trail that says so is harnessd's, but the ROW
        // is what a head draws, and a notice drawn as the operator's words is a lie.
        speaker: letibot_transcript::Speaker::Agent,
        parts: vec![UserPart::Text { text: text.into() }],
    };
    session
        .append_items(engine, &[item], sink)
        .map_err(TurnFailure::from)
}

/// How a conversation that arrived over the budget gets compacted. The ordinary path appends the
/// instruction and takes a summary turn; this is the one that has to cut first, because the
/// conversation does not fit the window it must be summarised in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrunPlan {
    /// There is room to summarise in place; use the ordinary path.
    NotOverrun,
    /// Cut here: `cut` is the largest prefix one summary turn can be asked about and `tail_from`
    /// where the newest items that fit one window begin. The fold itself is a [`RollingPlan`],
    /// which reads everything between them as well.
    Cut {
        cut: usize,
        tail_from: usize,
        old_tokens: u64,
        tail_tokens: u64,
    },
    /// Even an empty conversation does not leave room to write a summary, so no
    /// cut can help: the prefix itself is too big for the window.
    Hopeless { prefix_tokens: u64, window: u64 },
}

/// What a summary turn may spend on THINKING before it writes a word, in the door's own tokens,
/// when the door cannot be told not to think or ignores the word it was told. The record's budget
/// cannot buy this: a thinking door spends its cap on the thought first and the record is what is
/// left of it, which is how a fold came back 8,251 characters into a 48,000-character allowance.
/// Eight thousand is a stated allowance rather than a measurement - the wire reports one number for
/// the thought and the record together - and it is the size of the room those cut folds stopped in:
/// a 262,144-token window with 249,413 resident left about 12,700 tokens for both.
pub const SUMMARY_REASONING_TOKENS: u64 = 8_000;

/// The `max_tokens` a summary turn is SENT, in the door's own tokens: the record it was asked for
/// plus [`SUMMARY_REASONING_TOKENS`], so `reasoning + record` fits inside one cap instead of
/// `reasoning` eating the record's. Stated here and nowhere else: a budget in one place is the
/// only kind a caller cannot forget to send.
///
/// `None` is the overrun halves, whose record is sized by [`WRITE_ROOM`] rather than by a
/// [`SummaryBudget`]. The record's budget is in the LEDGER's unit, which over-counts the door's
/// for a model whose tokens are not bytes, so sending it as the cap errs toward room - the
/// direction that costs a longer generation and never a cut record.
pub fn summary_output_tokens(budget: Option<&SummaryBudget>) -> u32 {
    let record = budget.map_or(WRITE_ROOM, |b| b.tokens);
    record
        .saturating_add(SUMMARY_REASONING_TOKENS)
        .min(u64::from(u32::MAX)) as u32
}

/// The most room the in-place summary needs: the instruction plus the record. Not the trigger's
/// headroom, because the summary is a turn of its own.
pub const MIN_SUMMARY_ROOM: u64 = 8_192;

/// Room a scratchpad summary turn is given to write in, when planning the halves.
/// Generous on purpose: the failure avoided is a half that runs out, and erring wide
/// only costs a smaller tail.
pub const WRITE_ROOM: u64 = 16_384;

/// Slack on top, so a cut that only just works is not chosen. "with some margin".
const CUT_MARGIN: u64 = 8_192;

/// The least of a new base that may be a verbatim tail, and the most: both ends are real
/// configurations, and a tail outside them is a base that cannot be planned against.
pub const MIN_TAIL_TOKENS: u64 = 2_000;
pub const MAX_TAIL_TOKENS: u64 = 15_000;

/// The budget for a REMOTE model's verbatim tail: a quarter of the window, clamped. `window` is in
/// the model's own tokens, so the budget is too.
pub fn tail_budget(window: u64) -> u64 {
    (window / 4).clamp(MIN_TAIL_TOKENS, MAX_TAIL_TOKENS)
}

/// How much of its window a LOCAL model's verbatim tail takes, in per-mille. The record's own share
/// ([`SUMMARY_FIDELITY_PER_MILLE`]) on purpose: one number for the two things a fold leaves behind.
/// Fifteen per cent of a 262,144-token window is 39,322 tokens, which is two or three exchanges of a
/// coding session - enough that the model does not re-read its files to find where it was.
pub const LOCAL_TAIL_PER_MILLE: u64 = 150;

/// How much of its window a SELF-HOSTED door's verbatim tail takes, in per-mille, when neither the
/// door nor the session names a share. Smaller than the own server's, and the reason is what a fold
/// costs on each door kind: both bases are cold (the record's new bytes sit directly after the
/// system prefix, so a positional prefix cache can reuse the prefix and nothing behind the record),
/// so the tail is bought with PREFILL SECONDS on hardware the operator runs. Forty per mille still
/// holds the two or three exchanges that tell the model where it was.
pub const SELF_HOSTED_TAIL_PER_MILLE: u64 = 40;

/// A LOCAL model's verbatim tail: [`LOCAL_TAIL_PER_MILLE`] of its window, less what the prefix, a
/// record ([`MAX_SUMMARY_TOKENS`]) and a turn's room take - `headroom`, and never less than
/// [`WRITE_ROOM`], so the next summary can be written in place. `None` when there is no window to size
/// a tail to, or when that leaves under [`MIN_TAIL_TOKENS`]: such a window carries the record alone.
/// No clamp above: the window is the server's `n_ctx`, whose cache is allocated whole whatever the
/// base holds, so the tail costs no VRAM - only the room the session has to work in before the next fold.
pub fn local_tail_budget(window: Option<u64>, prefix_tokens: u64, headroom: u64) -> Option<u64> {
    tail_budget_with_share(window, prefix_tokens, headroom, LOCAL_TAIL_PER_MILLE)
}

/// [`local_tail_budget`] with the share named: a door the operator runs may be told, per door and
/// per session, how much of its window the tail is worth (`[compaction] tail_share`,
/// `[provider.<name>] tail_share`). The arithmetic is one: the share, less what the prefix, a
/// record and a turn's room take, and nothing at all under [`MIN_TAIL_TOKENS`].
pub fn tail_budget_with_share(
    window: Option<u64>,
    prefix_tokens: u64,
    headroom: u64,
    per_mille: u64,
) -> Option<u64> {
    let window = window?;
    let share = (window as u128 * per_mille as u128 / 1_000).min(u64::MAX as u128) as u64;
    let room = window
        .saturating_sub(prefix_tokens)
        .saturating_sub(MAX_SUMMARY_TOKENS)
        .saturating_sub(headroom.max(WRITE_ROOM));
    let budget = share.min(room);
    (budget >= MIN_TAIL_TOKENS).then_some(budget)
}

/// Why a local model's compaction carries no tail when its rule allowed none: there is no window to
/// size one to, or the window there is cannot hold all four. The caller knows which, by the window.
pub fn local_no_tail_because(window: Option<u64>) -> &'static str {
    if window.is_some() {
        "window_too_small"
    } else {
        "no_window"
    }
}

/// Where a compaction's verbatim tail starts, and whether it starts at an exchange boundary: a
/// tail that opens mid-exchange is what makes a summary unreadable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailPlan {
    /// Nothing is carried verbatim: the rule allowed no budget, an empty history, or a single
    /// item larger than the whole budget.
    None,
    /// Whole exchanges, from `from` to the end of the history.
    Whole {
        from: usize,
        tokens: u64,
        exchanges: usize,
    },
    /// The tail begins inside the newest exchange, because that exchange alone is
    /// larger than the budget. `dropped` items of it were left out.
    Split {
        from: usize,
        tokens: u64,
        dropped: usize,
    },
}

impl TailPlan {
    /// Where the tail starts, or `None`. Both arms carry the same field so a
    /// caller does not have to match twice to slice the history.
    pub fn from(&self) -> Option<usize> {
        match *self {
            TailPlan::None => None,
            TailPlan::Whole { from, .. } | TailPlan::Split { from, .. } => Some(from),
        }
    }

    pub fn tokens(&self) -> u64 {
        match *self {
            TailPlan::None => 0,
            TailPlan::Whole { tokens, .. } | TailPlan::Split { tokens, .. } => tokens,
        }
    }

    /// What the fork must say about the tail, or `None` when there is nothing to
    /// disclose.
    pub fn split(&self) -> Option<TailSplit> {
        match *self {
            TailPlan::Split { dropped, .. } => Some(TailSplit { dropped }),
            _ => None,
        }
    }
}

/// The tail did not start where the conversation did. One number, because there is one thing to
/// tell a reader: how much of the front was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailSplit {
    /// Items of the newest exchange that were left out of the tail.
    pub dropped: usize,
}

/// The verbatim tail a compaction carries, under the budget its rule gave it - [`tail_budget`] for a
/// remote model, [`local_tail_budget`] for a local one - and only for a model on the far side of a
/// bill was it ever sized by opencode's clamp. A zero budget carries nothing.
/// The arithmetic is testable without a window and a backend.
pub fn plan_tail(items: &[TranscriptItem], item_tokens: &[u64], budget: u64) -> TailPlan {
    let n = items.len().min(item_tokens.len());
    if n == 0 || budget == 0 {
        return TailPlan::None;
    }
    // Where an exchange can begin: the first item, and every user item after it. The
    // first is a boundary by construction, so a history with no user item at all still
    // has something to plan against.
    let mut starts: Vec<usize> = vec![0];
    for (i, item) in items.iter().enumerate().take(n).skip(1) {
        // A delivery opens a turn the same way a prompt does: it is a message the model is handed,
        // so a tail may begin there and must not begin in the middle of what follows it.
        if matches!(
            item,
            TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
        ) {
            starts.push(i);
        }
    }

    // The MOST RECENT whole exchanges that fit, newest first.
    let mut from = n;
    let mut acc = 0u64;
    let mut exchanges = 0usize;
    for &start in starts.iter().rev() {
        let size: u64 = item_tokens[start..from].iter().sum();
        if acc + size > budget {
            break;
        }
        acc += size;
        from = start;
        exchanges += 1;
    }
    if exchanges > 0 {
        return TailPlan::Whole {
            from,
            tokens: acc,
            exchanges,
        };
    }

    // Not even the newest exchange fits whole. Take its tail and say that is what
    // happened: carrying nothing here would drop the exchange the session is
    // actually in, which is the one thing a verbatim tail exists for.
    let last = *starts.last().expect("`starts` always holds 0");
    let mut from = n;
    let mut acc = 0u64;
    while from > last {
        let next = acc + item_tokens[from - 1];
        if next > budget {
            break;
        }
        acc = next;
        from -= 1;
    }
    if from == n {
        // One item larger than the whole budget: nothing can be carried without
        // cutting an item in half, which this engine never does.
        return TailPlan::None;
    }
    TailPlan::Split {
        from,
        tokens: acc,
        dropped: from - last,
    }
}

/// How many rows a fork on `summary` would drop with nothing standing in for them: `Some` when the
/// summary is empty and the fork carries fewer rows than the session holds.
pub fn dropped_for_nothing(summary: &str, carried: usize, held: usize) -> Option<usize> {
    (summary.trim().is_empty() && carried < held).then(|| held - carried)
}

/// `at` moved back so the tail never opens on a result whose call is on the other side: a
/// result without its call is a row the model cannot read, and some providers refuse it.
pub fn whole_calls_from(items: &[TranscriptItem], mut at: usize) -> usize {
    if at >= items.len() {
        return at;
    }
    // Back over the results to the call that asked for them...
    while at > 0 && matches!(items[at], TranscriptItem::ToolResult { .. }) {
        at -= 1;
    }
    // ...and over the reasoning that led to the call, which is one message with it.
    if matches!(items[at], TranscriptItem::Assistant { .. }) {
        while at > 0 && matches!(items[at - 1], TranscriptItem::Reasoning { .. }) {
            at -= 1;
        }
    }
    at
}

/// What must be disclosed about a tail the caller placed itself, rather than one `plan_tail`
/// chose: a placed tail has no plan behind it, and the report must say so.
pub fn tail_split_of(items: &[TranscriptItem], from: usize) -> Option<TailSplit> {
    if from == 0 || from >= items.len() {
        return None;
    }
    if matches!(
        items[from],
        TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
    ) {
        return None;
    }
    let mut start = from;
    while start > 0
        && !matches!(
            items[start],
            TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
        )
    {
        start -= 1;
    }
    Some(TailSplit {
        dropped: from - start,
    })
}

/// The sections the wire carries, in wire order: the template's leaves. Seven of the template's
/// eight are here, and the eighth is the record itself.
pub const WIRE_SECTIONS: [&str; 7] = [
    "Objective",
    "Important Details",
    "Completed",
    "Active",
    "Blocked",
    "Next Move",
    "Relevant Files",
];

/// Split a summary the model wrote into the sections the template asked for. A heading is a line
/// of the template's own text, so a model that renames one loses that section rather than the
/// summary.
pub fn parse_summary_sections(summary: &str) -> Vec<(String, String)> {
    // Every heading line, at any level, so a body stops at the next one whatever
    // level it is: `## Work State` followed immediately by `### Completed` gives the
    // parent no body at all, which is what it has.
    let mut found: Vec<(usize, String)> = Vec::new();
    for (i, line) in summary.lines().enumerate() {
        let Some(name) = heading_name(line) else {
            continue;
        };
        found.push((i, name));
    }
    let lines: Vec<&str> = summary.lines().collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for (n, (start, name)) in found.iter().enumerate() {
        let end = found.get(n + 1).map(|(i, _)| *i).unwrap_or(lines.len());
        let Some(want) = WIRE_SECTIONS.iter().find(|w| w.eq_ignore_ascii_case(name)) else {
            continue;
        };
        let body = lines[start + 1..end].join("\n");
        out.push(((*want).to_string(), body.trim().to_string()));
    }
    // In the template's order, not the model's: the wire is where that is decided
    // rather than left to each head.
    let mut ordered: Vec<(String, String)> = Vec::new();
    for want in WIRE_SECTIONS {
        if let Some((_, body)) = out.iter().find(|(n, _)| n == want) {
            ordered.push((want.to_string(), body.clone()));
        }
    }
    ordered
}

/// The section name a line is a heading for, or `None`.
fn heading_name(line: &str) -> Option<String> {
    let t = line.trim_start();
    let hashes = t.len() - t.trim_start_matches('#').len();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = t[hashes..].strip_prefix(' ')?;
    let rest = rest.trim().trim_end_matches('#').trim();
    let rest = rest.trim_matches('*').trim();
    if rest.is_empty() {
        return None;
    }
    // Any heading, known or not: an unknown one still ends the section before it.
    // A model that invents `## Also` must not have its body swallowed into
    // `Important Details`.
    Some(rest.to_string())
}

/// Why a compaction's tail is what it is, for a report's `tail.because`: one way to be non-empty
/// and four to be empty, and a reader acts differently on each. `local_model` is gone: a local
/// model carries a tail since [`local_tail_budget`], and when its window allows none the reason says so.
pub const TAIL_BECAUSE: [&str; 5] = [
    "budget",
    "window_too_small",
    "no_window",
    "nothing_fits",
    "no_turns",
];

/// The `because` for a plan. `rule_refused` is the local rule's own reason when it allowed no
/// budget at all ([`local_no_tail_because`]); a plan made under a budget answers for itself.
pub fn tail_because(
    plan: &TailPlan,
    had_history: bool,
    rule_refused: Option<&'static str>,
) -> &'static str {
    match plan {
        TailPlan::Whole { .. } | TailPlan::Split { .. } => "budget",
        TailPlan::None if !had_history => "no_turns",
        TailPlan::None => rule_refused.unwrap_or("nothing_fits"),
    }
}

pub fn plan_overrun(item_tokens: &[u64], prefix_tokens: u64, window: u64) -> OverrunPlan {
    plan_overrun_beside(item_tokens, prefix_tokens, window, 0)
}

/// [`plan_overrun`] for a summary turn that also thinks: `thinking` is the room its thought takes
/// beside the record, in the same unit as the window. A fold in place that leaves the thought no
/// room is cut off before it writes a word.
pub fn plan_overrun_beside(
    item_tokens: &[u64],
    prefix_tokens: u64,
    window: u64,
    thinking: u64,
) -> OverrunPlan {
    let resident = prefix_tokens + item_tokens.iter().sum::<u64>();
    if resident + MIN_SUMMARY_ROOM + thinking <= window {
        return OverrunPlan::NotOverrun;
    }
    plan_cut(item_tokens, prefix_tokens, window)
}

/// `plan_overrun`'s cut without its size test: the sliced fold, asked for by name. `plan_overrun`
/// decides whether to fold at all, and this is the fold.
pub fn plan_cut(item_tokens: &[u64], prefix_tokens: u64, window: u64) -> OverrunPlan {
    if prefix_tokens + WRITE_ROOM + CUT_MARGIN >= window {
        return OverrunPlan::Hopeless {
            prefix_tokens,
            window,
        };
    }

    // The largest prefix of the history that still leaves room to write about it.
    let budget = window - WRITE_ROOM - CUT_MARGIN;
    let mut acc = prefix_tokens;
    let mut cut = 0usize;
    for (i, t) in item_tokens.iter().enumerate() {
        if acc + t > budget {
            cut = i;
            break;
        }
        acc += t;
        cut = i + 1;
    }

    // A single item larger than the whole budget cannot be cut around: summarise
    // everything before it and let it be the tail on its own, rather than
    // refusing and leaving the session stuck.
    if cut == 0 {
        cut = 1.min(item_tokens.len());
    }

    // The tail reaches back PAST the cut, deliberately (see `OverrunPlan::Cut`), but by
    // a third of the old half at most: reaching back as far as the budget allowed made
    // both halves the same conversation summarised twice, at twice the cost.
    let tail_budget = window - WRITE_ROOM - CUT_MARGIN - prefix_tokens;
    let overlap_cap = cut / 3;
    let floor = cut.saturating_sub(overlap_cap);
    let mut tail_acc = 0u64;
    let mut tail_from = item_tokens.len();
    while tail_from > floor {
        let next = tail_acc + item_tokens[tail_from - 1];
        if next > tail_budget {
            break;
        }
        tail_acc = next;
        tail_from -= 1;
    }
    // Only reachable through `plan_cut` (a history that fits whole, so `cut` took all of
    // it): the second half must read something.
    if tail_from == item_tokens.len() && cut == item_tokens.len() && cut > 0 {
        tail_from -= 1;
    }

    OverrunPlan::Cut {
        cut,
        tail_from,
        old_tokens: item_tokens[..cut].iter().sum(),
        tail_tokens: item_tokens[tail_from..].iter().sum(),
    }
}

/// The room one pass holds back for the record it carries in, in ledger units: the most a record
/// may be (`MAX_SUMMARY_TOKENS`). It errs low on purpose, because reserving the worst case would
/// double the passes; a record that outgrew it fails a pass and loses nothing.
pub const CARRY_ROOM: u64 = MAX_SUMMARY_TOKENS;

/// One pass of a rolling fold: the slice of the history that pass is sent, as a range of items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldPass {
    /// The first item this pass reads.
    pub from: usize,
    /// One past the last item it reads.
    pub to: usize,
}

/// A history read in as many passes as its window needs, oldest first. Every pass is sent the
/// record the one before it wrote, in front of its own slice, so each item is read exactly once
/// and the last pass's answer stands for all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollingPlan {
    passes: Vec<FoldPass>,
}

impl RollingPlan {
    /// The passes, oldest first. Contiguous and covering: pass `i + 1` begins where pass `i` ended.
    pub fn passes(&self) -> &[FoldPass] {
        &self.passes
    }

    /// How many passes, in the unit the progress line carries.
    pub fn n(&self) -> u64 {
        self.passes.len() as u64
    }

    /// Does this plan read every one of `len` items, once each, oldest first? The one property the
    /// whole shape is for, asked in one place so a caller and a test ask the same question.
    pub fn reads_every_item(&self, len: usize) -> bool {
        let mut at = 0usize;
        for p in &self.passes {
            if p.from != at || p.to <= p.from {
                return false;
            }
            at = p.to;
        }
        at == len
    }
}

/// The `max_tokens` a rolling pass is sent: the record it may write - no larger than the one the
/// next pass is given room to carry in ([`CARRY_ROOM`]) - plus the thinking allowance every summary
/// turn's cap carries. A pass whose record outgrew [`CARRY_ROOM`] would be handed to the next pass
/// in a room that cannot hold it, and the room below would be a bound on the wrong number.
pub fn rolling_output_tokens() -> u32 {
    CARRY_ROOM
        .saturating_add(SUMMARY_REASONING_TOKENS)
        .min(u64::from(u32::MAX)) as u32
}

/// The token room one pass may spend on its slice, with the ledger counted one for one as the door
/// counts it ([`RollingDoor::slice_room`] is the same arithmetic in the door's own units): the
/// window, less the prompt, less [`pass_reserve`] - the record carried in, the ask that goes after
/// the slice, and the `max_tokens` the pass's own record is written in. All four are sent in one
/// request, and a door refuses one whose prompt and cap together outgrow its window while a local
/// server cuts the record short at `n_ctx`. `None` when the prompt leaves no room for a slice at
/// all, which is a fold no plan can make.
pub fn rolling_room(window: u64, prefix_tokens: u64) -> Option<u64> {
    window
        .checked_sub(prefix_tokens)?
        .checked_sub(pass_reserve(window))
        .filter(|room| *room > 0)
}

/// Where a fold may cut the history: `0`, `items.len()`, and every position [`whole_calls_from`]
/// leaves alone. A call, the results it asked for and the reasoning that led to it are one message
/// to a model; a provider repairs a seam through them by dropping the orphan result, so a body that
/// opens a pass is a body neither pass reads. A pass therefore begins and ends at a seam.
pub fn fold_seams(items: &[TranscriptItem]) -> Vec<usize> {
    let mut seams = vec![0usize];
    for at in 1..items.len() {
        if whole_calls_from(items, at) == at {
            seams.push(at);
        }
    }
    if !items.is_empty() {
        seams.push(items.len());
    }
    seams
}

/// The plan for a history that must be read in passes, made once from a window in the ledger's
/// units: every item, oldest first, each pass sized by [`rolling_room`] and cut only at a
/// [`fold_seams`] seam. A caller that knows the DOOR's window rather than the ledger's plans each
/// pass as it goes ([`fold_rolling`]), so the estimate the fold opens with is corrected by the
/// first count the door itself gives.
pub fn plan_rolling(
    items: &[TranscriptItem],
    item_tokens: &[u64],
    prefix_tokens: u64,
    window: u64,
) -> Option<RollingPlan> {
    let room = rolling_room(window, prefix_tokens)?;
    // One cost per item: a shorter list would be a plan over a history nobody measured.
    if items.len() != item_tokens.len() || item_tokens.is_empty() {
        return None;
    }
    let seams = fold_seams(items);
    let mut passes: Vec<FoldPass> = Vec::new();
    let mut start = 0usize;
    while start + 1 < seams.len() {
        let (pass, next) = plan_from(&seams, item_tokens, start, room);
        passes.push(pass);
        start = next;
    }
    let plan = RollingPlan { passes };
    plan.reads_every_item(item_tokens.len()).then_some(plan)
}

/// One pass from `seams[start]`: whole groups while they fit `room` ledger units, and the first
/// group whatever it costs. `end > start` is what guarantees progress, so a call with more results
/// than the room cannot stall the fold. Answers the pass and the seam the next one starts at.
pub(crate) fn plan_from(
    seams: &[usize],
    item_tokens: &[u64],
    start: usize,
    room: u64,
) -> (FoldPass, usize) {
    let mut acc = 0u64;
    let mut end = start;
    while end + 1 < seams.len() {
        let group: u64 = item_tokens[seams[end]..seams[end + 1]].iter().sum();
        let next = acc.saturating_add(group);
        if next > room && end > start {
            break;
        }
        acc = next;
        end += 1;
        if acc >= room {
            break;
        }
    }
    (
        FoldPass {
            from: seams[start],
            to: seams[end],
        },
        end,
    )
}

#[cfg(test)]
mod the_tail_and_the_template {
    use super::*;
    use letibot_transcript::UserPart;

    fn user(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    fn answered(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: vec![],
            truncated: false,
        }
    }

    /// A delivery, as a wake writes it: the harness telling the session what it learned.
    fn notice(text: &str) -> TranscriptItem {
        TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: text.into(),
            facts: None,
        }
    }

    /// Three exchanges of two items each: `u a u a u a`.
    fn three_exchanges() -> Vec<TranscriptItem> {
        vec![
            user("one"),
            answered("one"),
            user("two"),
            answered("two"),
            user("three"),
            answered("three"),
        ]
    }

    /// Every compaction carries a tail, sized by who answers: a remote model's quarter clamped to
    /// opencode's bounds, a local model's share of its own window - fifteen per cent of a 262,144-token
    /// window, unclamped above, because the window is the `n_ctx` whose cache is already allocated.
    #[test]
    fn both_kinds_of_compaction_carry_a_tail_under_their_own_rule() {
        let items = three_exchanges();
        let tokens = vec![10u64; 6];
        let local =
            local_tail_budget(Some(262_144), 6_880, 16_384).expect("the window allows a tail");
        assert_eq!(
            local,
            262_144 * LOCAL_TAIL_PER_MILLE / 1_000,
            "fifteen per cent, nothing taken off"
        );
        assert!(matches!(
            plan_tail(&items, &tokens, local),
            TailPlan::Whole { .. }
        ));
        // The remote rule is the one it was.
        assert_eq!(tail_budget(262_144), MAX_TAIL_TOKENS);
        assert!(matches!(
            plan_tail(&items, &tokens, tail_budget(262_144)),
            TailPlan::Whole { .. }
        ));
    }

    /// A door the operator runs carries a smaller tail than the daemon's own server, and a named
    /// share is honoured whole: the two numbers the operator's measured fold is about - 15% of a
    /// 262,144-token window put 39,322 tokens of tail through a COLD prefill of 25 s.
    #[test]
    fn a_self_hosted_doors_tail_is_the_share_it_is_given() {
        let w = 262_144u64;
        let named = tail_budget_with_share(Some(w), 6_880, 16_384, SELF_HOSTED_TAIL_PER_MILLE)
            .expect("this window allows a tail");
        let own = tail_budget_with_share(Some(w), 6_880, 16_384, LOCAL_TAIL_PER_MILLE)
            .expect("this window allows a tail");
        assert_eq!(named, w * SELF_HOSTED_TAIL_PER_MILLE / 1_000);
        assert_eq!(own, w * LOCAL_TAIL_PER_MILLE / 1_000);
        assert!(
            named < own,
            "a door the operator runs carries less: {named} against {own} tokens"
        );
        // And a share the window cannot hold still answers `None` rather than an invented floor: the
        // record alone is the base then, which is the same answer `local_tail_budget` gives.
        assert_eq!(tail_budget_with_share(Some(32_768), 6_880, 2_048, 40), None);
        // A share of nothing is a window with no tail at all, and not a panic.
        assert_eq!(tail_budget_with_share(None, 6_880, 16_384, 40), None);
    }

    /// What 15 per cent of a 262,144-token window is, and what it costs: 39,321 tokens of base the
    /// session works on top of, in KV the window already holds (`qwen4exp` is 27 KiB a token at f16,
    /// 6.75 GiB for the window, allocated whole whatever the base holds) - room between folds, not VRAM.
    #[test]
    fn the_local_tail_is_a_share_of_the_window_and_the_room_it_leaves_is_stated() {
        let w = 262_144u64;
        let b = local_tail_budget(Some(w), 6_880, 16_384).unwrap();
        assert_eq!(b, 39_321);
        assert!(
            (b * 1_000 / w).abs_diff(LOCAL_TAIL_PER_MILLE) <= 1,
            "the ratio is the ratio, to the last per mille an integer division can keep: {}",
            b * 1_000 / w
        );
        // The base after a fold, against the window: prefix, a record at the cap, the tail.
        let base = 6_880 + MAX_SUMMARY_TOKENS + b;
        assert!(base + 16_384 < w);
        assert!(
            (w - base - 16_384) * 100 / w >= 70,
            "the session keeps at least 70 per cent of its window to work in: {} left",
            w - base - 16_384
        );
    }

    /// A window that cannot hold the prefix, a record, the tail and a turn's room carries the record
    /// alone - and says which of the two it was: a window too small, or none reported at all.
    #[test]
    fn a_window_too_small_or_unknown_carries_no_local_tail_and_says_which() {
        assert_eq!(local_tail_budget(None, 6_880, 16_384), None);
        assert_eq!(local_no_tail_because(None), "no_window");
        // 32k: fifteen per cent is 4,915, but the record's 12k and the write room leave 2496 under nothing.
        assert_eq!(
            local_tail_budget(Some(32_768), 6_880, 2_048),
            None,
            "prefix + record + WRITE_ROOM alone is 35,264"
        );
        assert_eq!(local_no_tail_because(Some(32_768)), "window_too_small");
        // The same window with the record's cap not binding is still refused: WRITE_ROOM is reserved.
        // And a window that only just clears the floor gets exactly the floor, never a tail under it.
        let just = 6_880 + MAX_SUMMARY_TOKENS + WRITE_ROOM + MIN_TAIL_TOKENS;
        assert_eq!(
            local_tail_budget(Some(just), 6_880, 2_048),
            Some(MIN_TAIL_TOKENS)
        );
        assert_eq!(local_tail_budget(Some(just - 1), 6_880, 2_048), None);
        // A headroom past WRITE_ROOM is reserved in full: a million-token window keeps 62,500 for a turn.
        assert_eq!(
            local_tail_budget(Some(1_048_576), 6_880, 62_500),
            Some(1_048_576 * 150 / 1_000)
        );
        // The share arithmetic cannot overflow: a window at the sentinel the harness plans against
        // yields its own fifteen per cent, computed wide rather than wrapping.
        assert_eq!(
            local_tail_budget(Some(u64::MAX), 6_880, 16_384),
            Some((u64::MAX as u128 * LOCAL_TAIL_PER_MILLE as u128 / 1_000) as u64)
        );
    }

    /// The tail is whole exchanges when whole exchanges fit, newest first, and the
    /// count is reported so the fork can say how many were carried.
    #[test]
    fn a_remote_tail_is_whole_exchanges_starting_at_an_exchange() {
        let items = three_exchanges();
        let tokens = vec![10u64; 6];
        // 2000 is the floor of the clamp, so every one of the three fits.
        let TailPlan::Whole {
            from,
            tokens: carried,
            exchanges,
        } = plan_tail(&items, &tokens, 2_000)
        else {
            panic!("three small exchanges fit the whole budget")
        };
        assert_eq!(from, 0);
        assert_eq!(carried, 60);
        assert_eq!(exchanges, 3);

        // A budget of 45 takes the newest exchange and the one before it, and
        // stops: 60 would be all three.
        let TailPlan::Whole {
            from, exchanges, ..
        } = plan_tail(&items, &tokens, 45)
        else {
            panic!("two exchanges of 20 fit 45")
        };
        assert_eq!(from, 2, "exchange three and exchange two, not one");
        assert_eq!(exchanges, 2);
    }

    /// A tail that starts mid-exchange says so. This is the one big read that
    /// filled the window: the exchange the session is actually in is larger than
    /// the whole budget, and dropping it would drop the only part worth keeping.
    #[test]
    fn a_newest_exchange_too_big_to_keep_whole_starts_mid_exchange() {
        let items = three_exchanges();
        let tokens = vec![10, 10, 10, 10, 700, 500];
        let plan = plan_tail(&items, &tokens, 1_000);
        let TailPlan::Split {
            from,
            tokens: carried,
            dropped,
        } = plan
        else {
            panic!("the newest exchange is 1200 of a 1000 budget: only a part fits")
        };
        assert_eq!(from, 5, "the last item of the last exchange");
        assert_eq!(carried, 500);
        assert_eq!(dropped, 1, "one item of that exchange was left out");
        assert_eq!(plan.split(), Some(TailSplit { dropped: 1 }));
        assert_eq!(plan.from(), Some(5));
        assert_eq!(plan.tokens(), 500);
    }

    /// Nothing fits when a single item is larger than the whole budget: the engine
    /// never cuts an item in half, so there is no tail rather than a broken one.
    #[test]
    fn an_item_larger_than_the_budget_leaves_no_tail() {
        assert_eq!(
            plan_tail(&three_exchanges(), &[10, 10, 10, 10, 10, 9_000], 1_000),
            TailPlan::None
        );
    }

    /// A history with no exchange boundary at all still has the start of the
    /// history as a boundary, and a history with nothing in it has none.
    #[test]
    fn an_empty_history_and_one_without_a_user_item() {
        assert_eq!(plan_tail(&[], &[], 15_000), TailPlan::None);
        let no_boundary = vec![answered("a"), answered("b")];
        assert_eq!(
            plan_tail(&no_boundary, &[10, 10], 15_000),
            TailPlan::Whole {
                from: 0,
                tokens: 20,
                exchanges: 1
            },
            "item zero is a boundary: there is nothing before it to dangle off"
        );
    }

    /// The budget is opencode's clamp, in our units, and both ends bind.
    #[test]
    fn the_budget_is_a_quarter_of_the_window_clamped() {
        assert_eq!(
            tail_budget(262_144),
            MAX_TAIL_TOKENS,
            "65536 clamps to 15000"
        );
        assert_eq!(tail_budget(32_768), 8_192, "no clamp applies in the middle");
        assert_eq!(tail_budget(4_096), MIN_TAIL_TOKENS, "1024 floors at 2000");
    }

    /// A delivery opens a turn, so a tail may begin at one. A monitor's firing is a message the
    /// model is handed, exactly as a prompt is; a plan that could not start there would drop the
    /// turn the session is inside, and one that started inside it would carry half an exchange.
    #[test]
    fn a_tail_may_begin_at_a_notice_and_carries_its_words() {
        let items = vec![
            user("one"),
            answered("one"),
            notice("[monitor] `pr-watch` fired: the pull request was merged."),
            answered("the review is booked"),
        ];
        let tokens = vec![10u64, 10, 10, 10];
        assert_eq!(
            plan_tail(&items, &tokens, 20),
            TailPlan::Whole {
                from: 2,
                tokens: 20,
                exchanges: 1
            },
            "the notice's turn is a whole exchange"
        );
        assert!(
            carried_text(&items[2..]).contains("pull request was merged"),
            "and the tail says it carries the delivery's words"
        );
    }

    /// The template's sections are a contract with the next reader: a section dropped
    /// from the instruction stops being a question asked, so the list is checked
    /// against the bytes.
    #[test]
    fn the_instruction_keeps_asking_every_section() {
        for section in SUMMARY_SECTIONS {
            assert!(
                SUMMARY_INSTRUCTION.contains(section),
                "the instruction no longer asks for `{section}`"
            );
        }
        // In the order the reader expects them, and the sub-sections after their
        // parent - a template that reordered itself would still contain every string
        // above.
        let mut at = 0usize;
        for section in SUMMARY_SECTIONS {
            let found = SUMMARY_INSTRUCTION[at..]
                .find(section)
                .unwrap_or_else(|| panic!("`{section}` is out of order"));
            at += found + section.len();
        }
        assert!(
            SUMMARY_INSTRUCTION.contains("keep every one of them even when it is empty"),
            "an empty section is the fact that nothing was said, so it is kept"
        );
        assert!(
            SUMMARY_INSTRUCTION.contains("anything you do not carry into it is lost"),
            "the loss is stated to the model rather than left to be assumed"
        );
        // An image is the one fact the record cannot leave behind: everything else can be
        // looked at again, but a picture is bytes the summary replaces, so what the model
        // saw is all that survives.
        assert!(
            SUMMARY_INSTRUCTION.contains("If you read or were sent an IMAGE, say so"),
            "the record is not asked to carry what an image showed, and the image does not survive it"
        );
        assert!(
            SUMMARY_INSTRUCTION.contains("Do not call tools"),
            "the harness refuses a fork whose summary turn proposed a call; the \
             instruction is what makes that refusal rare rather than a trap"
        );
    }
    /// The record split into the template's sections, with the two absences kept apart: a heading
    /// with words, a heading the model omitted, and a heading the template never asked for.
    #[test]
    fn the_record_splits_into_the_sections_it_was_asked_for() {
        // Written with `Blocked` BEFORE `Active`, which is the other order, and with
        // `Blocked` empty - so the two things this test is about are both exercised.
        let summary = "## Objective\n\nFix the stale echoes.\n\n## Work State\n\n### \
                       Completed\n\n- the rule\n\n### Blocked\n\n### Active\n\n- \
                       measuring\n\n## Next Move\n\n1. push";
        let got = parse_summary_sections(summary);
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["Objective", "Completed", "Active", "Blocked", "Next Move"],
            "in the template's order — which is NOT the order the model wrote them in — \
             and only the headings it wrote at all"
        );
        let body = |n: &str| -> String {
            got.iter()
                .find(|(name, _)| name == n)
                .unwrap_or_else(|| panic!("no `{n}` section"))
                .1
                .clone()
        };
        assert_eq!(body("Objective"), "Fix the stale echoes.");
        assert_eq!(body("Completed"), "- the rule");
        // Written and empty - *nothing is blocked*.
        assert_eq!(body("Blocked"), "");
        // Never written - *nobody said*. Two facts, two shapes.
        assert!(!names.contains(&"Important Details") && !names.contains(&"Relevant Files"));
        // `Work State` is a grouping heading: its own body is never returned, because
        // a head drawing it would print *nothing here* about a heading that was never
        // a question.
        assert!(!names.contains(&"Work State"));
    }

    /// A model that ignored the template gets an empty list, not a guess: an unknown
    /// heading still ends the section before it, so a model that invents `## Also` must
    /// not have its words swallowed into `Important Details`.
    #[test]
    fn headings_the_template_does_not_know_stay_out_and_still_end_a_section() {
        assert!(parse_summary_sections("just some prose\nand more").is_empty());
        let got = parse_summary_sections("## Objective\n\n- a\n\n## Also\n\n- b");
        assert_eq!(got, vec![("Objective".to_string(), "- a".to_string())]);
        // A heading at any level ends the body, including one deeper than its parent.
        let deep =
            parse_summary_sections("## Next Move\n\n1. ship\n\n#### Relevant Files\n\n- a.rs");
        assert_eq!(
            deep,
            vec![
                ("Next Move".to_string(), "1. ship".to_string()),
                ("Relevant Files".to_string(), "- a.rs".to_string()),
            ]
        );
    }

    /// The parse is case-insensitive and trimmed, because a model that writes
    /// `## objective` has still answered the question the section asks; refusing it
    /// would turn a formatting habit into a lost fact.
    #[test]
    fn a_heading_is_recognised_whatever_case_or_emphasis_it_carries() {
        assert_eq!(
            parse_summary_sections("## objective\n\n- a"),
            vec![("Objective".to_string(), "- a".to_string())]
        );
        assert_eq!(
            parse_summary_sections("## **Relevant Files**\n\n- a.rs"),
            vec![("Relevant Files".to_string(), "- a.rs".to_string())]
        );
        // And the names that come out are the DAEMON's spelling, never the model's:
        // a head must not hold a second copy of a list.
        assert_eq!(
            wire_names(&parse_summary_sections("### active\n\n- x")),
            vec!["Active"]
        );
    }

    fn wire_names(s: &[(String, String)]) -> Vec<&str> {
        s.iter().map(|(n, _)| n.as_str()).collect()
    }

    /// Why a tail is what it is, one answer per arm, so a report's `tail.because`
    /// cannot be a word the daemon never produces.
    #[test]
    fn every_tail_reason_is_reachable_and_named() {
        let whole = TailPlan::Whole {
            from: 0,
            tokens: 1,
            exchanges: 1,
        };
        assert_eq!(tail_because(&whole, true, None), "budget");
        assert_eq!(tail_because(&TailPlan::None, true, None), "nothing_fits");
        assert_eq!(
            tail_because(&TailPlan::None, true, Some("window_too_small")),
            "window_too_small",
            "the rule's reason wins over the plan's when the rule allowed no budget at all"
        );
        assert_eq!(
            tail_because(&TailPlan::None, true, Some("no_window")),
            "no_window"
        );
        assert_eq!(
            tail_because(&TailPlan::None, false, Some("window_too_small")),
            "no_turns",
            "an empty history is the more particular fact, whatever the window"
        );
        for why in TAIL_BECAUSE {
            assert!(!why.is_empty());
        }
        assert_eq!(
            local_no_tail_because(None),
            "no_window",
            "the two reasons the rule can give are both in the table"
        );
        assert!(TAIL_BECAUSE.contains(&"window_too_small"));
        assert!(!TAIL_BECAUSE.contains(&"local_model"));
    }
}

#[cfg(test)]
mod overrun_planning {
    use super::*;

    const W: u64 = 262_144;
    const P: u64 = 6_880;

    /// A history that may be cut anywhere: an operator's line and the answer to it, alternating.
    fn exchanges(n: usize) -> Vec<TranscriptItem> {
        (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    line(&format!("line {i}"))
                } else {
                    replied(&format!("answer {i}"))
                }
            })
            .collect()
    }

    fn line(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    fn replied(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            truncated: false,
        }
    }

    /// The item costs a plan is made of, for a history whose rows cost `each` apiece.
    fn each(n: usize, each: u64) -> Vec<u64> {
        std::iter::repeat_n(each, n).collect()
    }

    #[test]
    fn a_conversation_with_room_uses_the_ordinary_path() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 100).collect();
        assert_eq!(plan_overrun(&items, P, W), OverrunPlan::NotOverrun);
    }

    /// A history that leaves the record its room but not the thought beside it is cut: in place,
    /// the thought took the little room there was and the record was never written.
    #[test]
    fn room_for_the_record_but_not_the_thought_is_an_overrun() {
        const W: u64 = 100_000;
        let items = vec![W - 10 - MIN_SUMMARY_ROOM - 1_000];
        assert_eq!(plan_overrun(&items, 10, W), OverrunPlan::NotOverrun);
        assert!(matches!(
            plan_overrun_beside(&items, 10, W, SUMMARY_REASONING_TOKENS),
            OverrunPlan::Cut { .. } | OverrunPlan::Hopeless { .. }
        ));
    }

    /// Past the trigger line with room to spare is the ordinary case: the trigger fires
    /// at `resident + headroom >= window`, so every compaction arrives past that line
    /// and the wall lands wherever the last round stopped.
    #[test]
    fn arriving_past_the_trigger_with_room_for_a_summary_is_not_an_overrun() {
        let resident = 247_301u64;
        let items: Vec<u64> =
            std::iter::repeat_n(1_000, ((resident - P) / 1_000) as usize).collect();
        assert_eq!(
            plan_overrun(&items, P, W),
            OverrunPlan::NotOverrun,
            "14.8k of room is a normal compaction; the in-session summary runs there"
        );
    }

    /// And the case overrun exists for stays an overrun: 1754 tokens of room, the
    /// one that produced a record cut off mid-expression.
    #[test]
    fn the_case_that_truncated_a_summary_is_still_an_overrun() {
        let resident = 260_390u64;
        let items: Vec<u64> =
            std::iter::repeat_n(1_000, ((resident - P) / 1_000) as usize).collect();
        assert!(matches!(
            plan_overrun(&items, P, W),
            OverrunPlan::Cut { .. }
        ));
    }

    /// The measured case: arrives at ~260k of a 262k window, so the in-place
    /// summary has 1754 tokens to write in and cannot.
    #[test]
    fn a_conversation_that_arrived_over_the_budget_is_cut() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 255).collect();
        let OverrunPlan::Cut {
            cut,
            tail_from,
            old_tokens,
            tail_tokens,
        } = plan_overrun(&items, P, W)
        else {
            panic!("260k of a 262k window is an overrun");
        };

        // The old half fits, with room to write about it and the margin to spare.
        assert!(
            P + old_tokens + WRITE_ROOM + CUT_MARGIN <= W,
            "the old half must be summarisable: {old_tokens}"
        );
        // The tail is only the excess, not half the conversation.
        assert!(
            tail_tokens < old_tokens,
            "tail {tail_tokens} vs old {old_tokens}"
        );
        // And the tail is itself summarisable, comfortably.
        assert!(P + tail_tokens + WRITE_ROOM <= W);
        // The halves overlap rather than abut: the tail starts at or before the
        // cut, and here it starts well before it.
        assert!(
            tail_from <= cut,
            "tail_from {tail_from} must not be past cut {cut}"
        );
        assert_eq!(tail_from + (tail_tokens / 1_000) as usize, items.len());
        assert!(
            cut > tail_from,
            "there is a real overlap: {tail_from}..{cut}"
        );
        // Bounded: an overlap is a seam, not a second copy of the conversation.
        assert!(
            cut - tail_from <= cut / 3 + 1,
            "the overlap is at most a third of the old half: {tail_from}..{cut}"
        );
        assert!(
            tail_tokens < old_tokens,
            "and the tail stays the smaller half: {tail_tokens} vs {old_tokens}"
        );
    }

    /// The cut is the SMALLEST one that works: one item further along and the old
    /// half would no longer fit.
    #[test]
    fn the_cut_is_the_smallest_tail_that_makes_the_rest_fit() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 255).collect();
        let OverrunPlan::Cut { cut, .. } = plan_overrun(&items, P, W) else {
            panic!("overrun")
        };
        let one_less: u64 = P + items[..cut + 1].iter().sum::<u64>();
        assert!(
            one_less + WRITE_ROOM + CUT_MARGIN > W,
            "cutting one item later would not leave room, so this cut is minimal"
        );
    }

    /// The rolling plan: every item once, oldest first, each pass no larger than the room the
    /// window leaves after the prompt, the record carried in, the ask and the record's own cap.
    #[test]
    fn a_rolling_plan_reads_every_item_once_and_sizes_each_pass_to_the_room() {
        let history = exchanges(1_000);
        let items = each(1_000, 1_000);
        let plan = plan_rolling(&history, &items, P, W).expect("a window this size plans");
        assert!(plan.reads_every_item(items.len()));
        let room = rolling_room(W, P).expect("the room is positive");
        assert_eq!(
            room,
            W - P - CARRY_ROOM - ASK_ROOM - u64::from(rolling_output_tokens())
        );
        for pass in plan.passes() {
            let spent: u64 = items[pass.from..pass.to].iter().sum();
            assert!(
                spent <= room,
                "pass {pass:?} spends {spent} of a room of {room}"
            );
        }
        // One item past a full pass is the next pass's first, so nothing is left out: the total of
        // the passes is the history.
        let read: u64 = plan
            .passes()
            .iter()
            .map(|p| items[p.from..p.to].iter().sum::<u64>())
            .sum();
        assert_eq!(read, items.iter().sum::<u64>());
        assert_eq!(
            plan.n(),
            1_000_000u64.div_ceil(room),
            "a thousand items of a thousand tokens, in passes of `room`"
        );
    }

    /// One pass is ONE request: the prompt, the cap it may write and the record it carries must all
    /// fit the window the pass is sent in. The room alone is not enough - a door refuses a request
    /// whose prompt and `max_tokens` together outgrow its window, and a local server cuts the record
    /// short at `n_ctx` - so the arithmetic a plan is made of has to spend all four terms.
    #[test]
    fn a_pass_leaves_the_room_its_own_record_is_written_in() {
        let history = exchanges(1_000);
        let items = each(1_000, 1_000);
        let plan = plan_rolling(&history, &items, P, W).expect("a window this size plans");
        let room = rolling_room(W, P).expect("the room is positive");
        let cap = u64::from(rolling_output_tokens());
        for pass in plan.passes() {
            let slice: u64 = items[pass.from..pass.to].iter().sum();
            assert!(slice <= room, "pass {pass:?} spends {slice} of {room}");
            assert!(
                P + slice + CARRY_ROOM + ASK_ROOM + cap <= W,
                "pass {pass:?} sends {} token(s) of a {W}-token window: {P} prefix + {slice} \
                 slice + {CARRY_ROOM} carried + {ASK_ROOM} ask + {cap} cap",
                P + slice + CARRY_ROOM + ASK_ROOM + cap
            );
        }
    }

    /// The record a pass may write is no larger than the room the next pass is given for the record
    /// it carries in: a bigger one would be handed forward in a room that cannot hold it.
    #[test]
    fn a_pass_writes_no_more_than_the_next_pass_carries() {
        assert_eq!(CARRY_ROOM, MAX_SUMMARY_TOKENS);
        assert_eq!(
            u64::from(rolling_output_tokens()),
            CARRY_ROOM + SUMMARY_REASONING_TOKENS,
            "the cap is the record plus the thinking every summary turn is allowed"
        );
    }

    /// The plan terminates on any history: a pass always takes at least one group of items, so a
    /// single body larger than the whole room goes alone and is read rather than left out.
    #[test]
    fn an_item_larger_than_the_room_goes_alone_and_the_walk_still_ends() {
        let history = exchanges(3);
        let items = vec![W * 4, 1_000, 1_000];
        let plan = plan_rolling(&history, &items, P, W).expect("a plan");
        assert_eq!(plan.passes()[0], FoldPass { from: 0, to: 1 });
        assert!(plan.reads_every_item(3), "{:?}", plan.passes());
        // And a window that leaves the prompt no room at all has no plan, rather than a wrong one.
        assert_eq!(plan_rolling(&history, &items, W - 1, W), None);
    }

    /// A prefix that fills the window cannot be helped by cutting history.
    #[test]
    fn a_prefix_too_big_for_the_window_is_hopeless() {
        assert_eq!(
            plan_overrun(&[10, 10], 260_000, W),
            OverrunPlan::Hopeless {
                prefix_tokens: 260_000,
                window: W
            }
        );
    }

    /// One enormous tool result, bigger than the whole budget. It becomes the
    /// tail on its own rather than stalling compaction forever.
    #[test]
    fn a_single_item_larger_than_the_budget_becomes_the_tail() {
        let items = vec![W, 1_000];
        let OverrunPlan::Cut { cut, .. } = plan_overrun(&items, P, W) else {
            panic!("overrun")
        };
        assert_eq!(cut, 1, "summarise what is before it; it is the tail");
    }
}

/// The door a rolling fold reads, in the units the door counts in. The fold plans its first pass by
/// `ledger_per_door` and every later one by the door's own count of the pass before, so an estimate
/// carried from another model costs one refused request and not the fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollingDoor {
    /// The door's window, in its own tokens: a request whose prompt and cap together outgrow it is
    /// refused by a metered door and cut short by a local one. `u64::MAX` is a door with no window
    /// anyone knows.
    pub window: u64,
    /// How many ledger units one of the door's tokens is, as `(ledger, door)`: the pair the session
    /// measured on THIS door, else the one carried across a switch.
    pub ledger_per_door: (u64, u64),
    /// The prompt's prefix, in ledger units - carried by every pass before its slice.
    pub prefix_tokens: u64,
}

/// How much of the window one pass holds back, in door tokens: the ask after the slice, the cap the
/// record is written in, and room for the record carried in - its worst case, or a two and a half
/// per cent margin between the ledger's count and the door's, whichever is larger. A record larger
/// than that is subtracted as what it is ([`RollingDoor::slice_room`]).
pub fn pass_reserve(window: u64) -> u64 {
    ASK_ROOM + u64::from(rolling_output_tokens()) + CARRY_ROOM.max(window / 40)
}

/// `value` in one vocabulary as it is in another: times `by`, over `per`, in the wide arithmetic,
/// and no wider than a `u64` holds however far apart the two counts are.
fn scaled(value: u64, by: u64, per: u64) -> u64 {
    ((value as u128 * by as u128) / per as u128).min(u64::MAX as u128) as u64
}

impl RollingDoor {
    /// `ledger` ledger units, as the door counts them.
    pub fn door_count(&self, ledger: u64) -> u64 {
        let (l, d) = self.ledger_per_door;
        if l == 0 || d == 0 {
            return ledger;
        }
        scaled(ledger, d, l)
    }

    /// `door` door tokens, in ledger units.
    pub fn ledger_of(&self, door: u64) -> u64 {
        let (l, d) = self.ledger_per_door;
        if l == 0 || d == 0 {
            return door;
        }
        scaled(door, l, d)
    }

    /// The room one pass's SLICE may spend, in ledger units: the window less the reserve, the
    /// prefix and whatever the record carried in costs beyond the worst case the reserve already
    /// holds. `None` when that is nothing, which no pass can mend.
    pub fn slice_room(&self, carried_ledger: u64) -> Option<u64> {
        let room = self.window.saturating_sub(pass_reserve(self.window)).max(1);
        let beyond = carried_ledger.saturating_sub(self.ledger_of(CARRY_ROOM));
        self.ledger_of(room)
            .checked_sub(self.prefix_tokens)?
            .checked_sub(beyond)
            .filter(|left| *left > 0)
    }

    /// Whether a request of `ledger` ledger units with a cap of `cap` door tokens is one this door
    /// is known to hold. `false` only on the door's own numbers, never on an estimate that might be
    /// wrong in either direction: a door whose window nobody knows holds anything.
    pub fn holds(&self, ledger: u64, cap: u64) -> bool {
        self.window == u64::MAX || self.door_count(ledger).saturating_add(cap) <= self.window
    }
}

/// A rolling fold's inputs, none of which change while it runs.
#[derive(Debug, Clone, Copy)]
pub struct RollingFold<'a> {
    /// The scratch transcripts' id prefix: `{scratch_id}-{pass}-{ask}`.
    pub scratch_id: &'a str,
    pub items: &'a [TranscriptItem],
    /// One cost per item, in ledger units: the clipped history the fold will carry.
    pub per_item: &'a [u64],
    pub door: RollingDoor,
    /// How many passes the fold was announced with, for the progress line; the door may ask for
    /// more, and the line's total grows with the count rather than staying behind it.
    pub halves: u64,
    /// The plan's rows, which the eviction may not touch.
    pub rows: &'a [String],
    /// R732: the most bytes one item of a pass may carry into its prompt; anything over it stands as
    /// a stub naming where its body is.
    pub ceiling: usize,
}

/// What a rolling fold learnt from the door as it went, for a caller that says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollingSay {
    /// The door refused pass `pass` for length: it counted `requested` against `limit`, so the pass
    /// is planned again under the door's own count. The passes before it are kept.
    Refused {
        pass: u64,
        requested: Option<u64>,
        limit: Option<u64>,
        replans: u32,
    },
    /// The door answered pass `pass`, counting its prompt as `door` for `ledger` ledger units.
    Measured { pass: u64, ledger: u64, door: u64 },
}

/// How many times one rolling fold may plan a pass again because the door refused it. Every refusal
/// is answered by a smaller plan made from the door's own count, so a door still refusing the fourth
/// is not going to read the fold, and a door naming no numbers is not asked until the daemon gives up.
pub const MAX_PASS_REPLANS: u32 = 3;

/// Why a rolling fold stopped before its last pass.
#[derive(Debug)]
pub enum RollingFailure {
    /// The door refused a pass the fold will not plan again: one exchange, with the prefix, the
    /// record so far and the cap, does not fit the window the door named (`single`); or the door
    /// kept refusing plans it had itself sized, past [`MAX_PASS_REPLANS`]. Nothing was compacted.
    Refused {
        pass: u64,
        requested: Option<u64>,
        limit: Option<u64>,
        /// The pass's prompt as the ledger counted what it sent, clip included.
        ledger: u64,
        cap: u32,
        /// The pass was one exchange, and planned again under the door's own numbers it is the same
        /// request: no smaller ask of it exists.
        single: bool,
        /// How many plans of this pass the door refused, this one included.
        replans: u32,
    },
    /// The window less the prefix, the record so far, the ask and the cap leaves nothing for a
    /// slice: no plan this side of it fits.
    NoRoom {
        window: u64,
        prefix: u64,
        carried: u64,
    },
    /// The history and its costs do not line up, so no plan made of them is a plan of the history:
    /// a caller's fault, named rather than a fold over the first few items.
    Mismatch { items: usize, sized: usize },
    /// Everything else: a transport fault the ladder gave up on, a guard, a cancellation.
    Other(TurnFailure),
}

/// Summarise an over-budget conversation in as many passes as its door needs, oldest first: each
/// pass is sent the record the one before it wrote, in front of its own slice, so every item is read
/// once and none is skipped. A failing pass leaves the history whole; nothing forks till it answers.
/// The plan is made one pass at a time against the door's own count: a refused pass is planned again
/// from where it stood under the door's numbers and the passes before it are kept; one that cannot be
/// made smaller, or a door still refusing past [`MAX_PASS_REPLANS`], ends the fold with the numbers.
/// An endpoint that failed for a reason that is not length is the ladder's, as the in-place one's is.
#[allow(clippy::too_many_arguments)] // the fold's inputs are the caller's facts, one per line above
pub fn fold_rolling(
    engine: &mut TurnEngine,
    prefix: &StablePrefix,
    fold: RollingFold<'_>,
    store: &dyn crate::evict::BodyStore,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    measured: Option<(u64, u64)>,
    ladder: &mut letibot_http::retry::Ladder,
    say: &mut dyn FnMut(RollingSay),
) -> Result<Harvest, RollingFailure> {
    let RollingFold {
        scratch_id,
        items,
        per_item,
        mut door,
        halves,
        rows,
        ceiling,
    } = fold;
    let mut all = Harvest::default();
    if items.len() != per_item.len() {
        return Err(RollingFailure::Mismatch {
            items: items.len(),
            sized: per_item.len(),
        });
    }
    if items.is_empty() {
        return Ok(all);
    }
    let seams = fold_seams(items);
    let cap = rolling_output_tokens();
    let bytes_a_unit = bytes_a_ledger_unit(engine.vocab().is_bytes());
    let mut carried = String::new();
    let mut at = 0usize;
    // Passes that answered, and the asks spent on the one in hand - refusals and retries alike.
    let (mut done, mut asks, mut replans) = (0u64, 0u32, 0u32);
    while at + 1 < seams.len() {
        if engine.cancel_requested() {
            return Err(RollingFailure::Other(TurnFailure::Cancelled));
        }
        let carried_ledger = carried_ledger(engine, &carried);
        let planned = |door: &RollingDoor| {
            a_pass(
                door,
                &seams,
                per_item,
                at,
                carried_ledger,
                ceiling,
                bytes_a_unit,
            )
        };
        let ask = planned(&door)?;
        let PassAsk {
            pass,
            next,
            single,
            ceiling: ceiling_here,
            ..
        } = ask;
        let scratch = format!("{scratch_id}-{}-{}", done + 1, asks + 1);
        asks += 1;
        // What the scratch held when the door last answered, until it does.
        let mut asked = ask.ledger;
        let one = summarise_one(
            engine,
            prefix,
            &scratch,
            &items[pass.from..pass.to],
            &carried,
            rows,
            done + 1,
            halves.max(done + 1),
            store,
            sink,
            answerer,
            measured,
            cap,
            ceiling_here,
            &mut asked,
        );
        match one {
            Ok(one) => {
                // The record this pass wrote is what the next one is handed. Text is the record: the
                // units a pass evicted are the fork's, and they are put under their ids once, by the
                // caller, when the whole fold has landed.
                if let Some((l, d)) = one.door_count {
                    say(RollingSay::Measured {
                        pass: done + 1,
                        ledger: l,
                        door: d,
                    });
                    door.ledger_per_door = (l, d);
                }
                carried = one.summary.clone();
                all.units.extend(one.units);
                all.tool_calls += one.tool_calls;
                all.truncated |= one.truncated;
                all.summary = one.summary;
                at = next;
                done += 1;
                asks = 0;
                replans = 0;
            }
            Err(TurnFailure::Http(e)) => {
                let Some(refusal) = ContextLengthRefusal::of(&e) else {
                    // An endpoint that failed is the retry policy's, not the fold's: the pass is asked
                    // again as it stands, or the fold ends with what the door said.
                    return match ladder.failed(&e) {
                        Some(wait) => {
                            std::thread::sleep(wait);
                            continue;
                        }
                        None => Err(RollingFailure::Other(TurnFailure::Http(e))),
                    };
                };
                replans += 1;
                // The door's own numbers: its window is what it refused against, and its count of
                // this pass's prompt is the ratio every later plan is made in.
                if let Some(limit) = refusal.limit {
                    door.window = door.window.min(limit);
                } else {
                    // A refusal naming nothing is still a refusal: half the window, never the same ask.
                    door.window = (door.window / 2).max(1);
                }
                if let Some(prompt) = refusal.prompt_tokens().filter(|p| *p > 0) {
                    // Paired with what the ledger counted the scratch at, clip included: the pass's
                    // estimate is the slice before the clip, and a door read against that is a door
                    // believed to count fewer tokens than it does.
                    door.ledger_per_door = (asked, prompt);
                }
                say(RollingSay::Refused {
                    pass: done + 1,
                    requested: refusal.requested,
                    limit: refusal.limit,
                    replans,
                });
                // A pass of one exchange has no smaller plan, so it is asked again only where the
                // door's numbers made it a smaller request; the same request is the one just refused.
                let same =
                    single && planned(&door).is_ok_and(|again| !smaller_request(ask, again, items));
                if replans > MAX_PASS_REPLANS || same {
                    return Err(RollingFailure::Refused {
                        pass: done + 1,
                        requested: refusal.requested,
                        limit: refusal.limit,
                        ledger: asked,
                        cap,
                        single,
                        replans,
                    });
                }
            }
            Err(e) => return Err(RollingFailure::Other(e)),
        }
    }
    all.evicted = all.units.len();
    all.gone = all.units.iter().map(|u| u.gone).sum();
    Ok(all)
}

/// One pass as it is about to be asked: its slice and the seam it leaves the fold at, whether it is
/// one exchange, the slice's cost as the ledger estimates it before the pass clips anything, and
/// the ceiling its bodies are clipped to. Two asks over one slice with one ceiling are one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PassAsk {
    pass: FoldPass,
    next: usize,
    single: bool,
    ledger: u64,
    ceiling: usize,
}

/// The pass from `at` as the door stands: the room it leaves and the groups that fit it, and for
/// one exchange larger than the room a ceiling of a share of the room each ([`pass_ceiling`]).
#[allow(clippy::too_many_arguments)] // the door's numbers, the history and the clip's unit are each its own fact
fn a_pass(
    door: &RollingDoor,
    seams: &[usize],
    per_item: &[u64],
    at: usize,
    carried_ledger: u64,
    ceiling: usize,
    bytes_a_unit: u64,
) -> Result<PassAsk, RollingFailure> {
    let Some(room) = door.slice_room(carried_ledger) else {
        return Err(RollingFailure::NoRoom {
            window: door.window,
            prefix: door.prefix_tokens,
            carried: carried_ledger,
        });
    };
    let (pass, next) = plan_from(seams, per_item, at, room);
    let single = next == at + 1;
    let slice: u64 = per_item[pass.from..pass.to].iter().sum();
    Ok(PassAsk {
        pass,
        next,
        single,
        ledger: door.prefix_tokens + carried_ledger + slice,
        ceiling: pass_ceiling(
            single,
            slice,
            room,
            pass.to - pass.from,
            ceiling,
            bytes_a_unit,
        ),
    })
}

/// The most bytes one item of a pass may carry: the fold's own `ceiling`, unless the pass is one
/// exchange larger than its `room` - then a share of the room each, so a group of ten parallel reads
/// cannot make a prompt the door is known to refuse. The room is in ledger units and the ceiling in
/// bytes ([`bytes_a_ledger_unit`]), and never under a body's floor.
fn pass_ceiling(
    single: bool,
    slice: u64,
    room: u64,
    items: usize,
    ceiling: usize,
    bytes_a_unit: u64,
) -> usize {
    if single && slice > room {
        ((room / items as u64)
            .saturating_mul(bytes_a_unit.max(1))
            .max(crate::evict::BODY_FLOOR as u64))
        .min(usize::MAX as u64) as usize
    } else {
        ceiling
    }
}

/// How many bytes one ledger unit of a body is, where a ceiling is compared against a payload's
/// bytes: one on a byte vocabulary, else the rule of thumb - a real tokenizer's token is about four
/// characters, and a ceiling read as tokens stands four times the bodies as stubs.
pub fn bytes_a_ledger_unit(ledger_is_bytes: bool) -> u64 {
    if ledger_is_bytes { 1 } else { CHARS_PER_TOKEN }
}

/// Whether `again` is a smaller request than `was`: a shorter slice, or the same slice with more of
/// its bodies stood as stubs. `evict::clip_oversized` replaces a body over the ceiling whole, so
/// which bodies go is the only difference two ceilings make.
fn smaller_request(was: PassAsk, again: PassAsk, items: &[TranscriptItem]) -> bool {
    if again.pass != was.pass {
        return again.pass.to < was.pass.to;
    }
    let slice = &items[was.pass.from..was.pass.to];
    again.ceiling < was.ceiling
        && stubs_under(slice, again.ceiling) > stubs_under(slice, was.ceiling)
}

/// How many of `slice`'s bodies a ceiling stands as stubs, by `evict::clip_oversized`'s own rule
/// but for the store's word, which is the same for both of two ceilings.
fn stubs_under(slice: &[TranscriptItem], ceiling: usize) -> usize {
    slice
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::ToolResult { payload, .. }
                    if payload.len() > ceiling && payload.len() >= crate::evict::BODY_FLOOR
            )
        })
        .count()
}

/// What the record carried into a pass costs, in ledger units: the lead and the record, counted
/// with the engine's own vocabulary, and the message's own frame.
fn carried_ledger(engine: &TurnEngine, carried: &str) -> u64 {
    if carried.is_empty() {
        return 0;
    }
    let text = format!("{CARRIED_RECORD_LEAD}{carried}");
    let tokens = engine
        .vocab()
        .tokenize_text(&text)
        .map(|ids| ids.len() as u64)
        .unwrap_or_else(|_| (text.chars().count() as u64).div_ceil(CHARS_PER_TOKEN));
    tokens + 8
}

/// The progress line's own clock, in millis since this process started: monotonic, so a box whose
/// wall clock steps does not silence the line, and a function, so a test can drive it.
fn monotonic_ms() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// What a rolling pass is told the record in front of it is: the harness's own words, so the model
/// extends the record it is handed rather than writing a second, unrelated one.
pub const CARRIED_RECORD_LEAD: &str = "\
The record so far, written from the earlier part of this conversation. Every fact still \
needed from it is in there; carry those facts into the record you are asked for below, and \
add what the conversation after it says:\n\n";

/// Keep only the last [`SUMMARY_TAIL_CHARS`] of `buf`, cut on a character boundary so a multi-byte
/// character split by the bound is dropped rather than mangled.
fn trim_tail(buf: &mut String) {
    let over = buf.chars().count().saturating_sub(SUMMARY_TAIL_CHARS);
    if over == 0 {
        return;
    }
    let at = buf
        .char_indices()
        .nth(over)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    buf.drain(..at);
}

/// Carries a scratch summary turn's long wait out, labelled as the compaction's own: the slice is
/// history to a head, and the wait must not look like the session's turn.
struct CompactionSink<'a> {
    inner: &'a mut dyn EventSink,
    half: u64,
    halves: u64,
    prompt_tokens: u64,
    /// The session's last measured `(ledger, model)` pair — `Config::scale()` — or `None` where no
    /// round has measured one yet. It is what turns this half's LEDGER count into a count the model
    /// would agree with, while its own round has not reported. See [`PromptSize`].
    measured: Option<(u64, u64)>,
    /// What the provider reported as the prompt tokens of this half's round: its own count of what
    /// it was sent. `None` until the round's usage lands, which for a fold is at its END.
    reported: Option<u64>,
    /// The server's last prefill frame, whole: a head divides its counts by each other.
    progress: Option<crate::completion::PromptProgress>,
    /// Characters received, for the transport that reports no token count.
    chars: u64,
    /// The server's own count, when the transport gives one.
    tokens: Option<u64>,
    /// The end of the record so far, cut to [`SUMMARY_TAIL_CHARS`] as it arrives. Text deltas only:
    /// a thought is not the record, and a head that drew one would be reading a draft.
    tail: String,
    /// Deltas seen, so the publish can be strided. See `emit`.
    deltas: u64,
    /// What the summary turn's rounds cost, summed: dropped with their endings, and still spent.
    cost_micros: Option<u64>,
    /// The clock, and when the line was last published on it. The stride above is a chunk count,
    /// and a slow stream reaches it rarely: the interval is what keeps a head's clock moving.
    now: fn() -> u64,
    published_ms: u64,
}

impl<'a> CompactionSink<'a> {
    /// `measured` is the session's last `(ledger, model)` pair (`Config::scale()`), for the frames
    /// before this half's own round reports its prompt size.
    fn new(
        inner: &'a mut dyn EventSink,
        half: u64,
        halves: u64,
        prompt_tokens: u64,
        measured: Option<(u64, u64)>,
    ) -> Self {
        CompactionSink {
            inner,
            half,
            halves,
            prompt_tokens,
            measured,
            reported: None,
            progress: None,
            chars: 0,
            tokens: None,
            tail: String::new(),
            deltas: 0,
            cost_micros: None,
            now: monotonic_ms,
            published_ms: monotonic_ms(),
        }
    }

    /// What to report as `written`, and in which unit. A token count wins where there is one: it
    /// is the same unit the window is in.
    fn written(&self) -> (u64, &'static str) {
        match self.tokens {
            Some(t) => (t, "tokens"),
            None => (self.chars, "chars"),
        }
    }

    /// The half's prompt in the MODEL's tokens, by the source order: what the provider reported for
    /// this half's round once it has, else the ledger count through the pair the session measured.
    /// `None` when neither is known — a metered session with no measurement standing — and a head
    /// then names the ledger's unit rather than spending the model's name on the wrong count.
    fn model_prompt(&self) -> Option<crate::events::PromptSize> {
        use crate::events::PromptSize;
        if let Some(n) = self.reported {
            return Some(PromptSize::Reported(n));
        }
        let (ledger, model) = self.measured.filter(|(l, m)| *l > 0 && *m > 0)?;
        Some(PromptSize::Estimated(
            (self.prompt_tokens as u128 * model as u128 / ledger as u128) as u64,
        ))
    }

    fn publish(&mut self) {
        let (written, unit) = self.written();
        let p = TurnEvent::CompactionProgress {
            half: self.half,
            halves: self.halves,
            prompt_tokens: self.prompt_tokens,
            model_prompt: self.model_prompt(),
            progress: self.progress,
            written,
            unit,
            tail: self.tail.clone(),
        };
        self.published_ms = (self.now)();
        self.inner.emit(p);
    }
}

impl EventSink for CompactionSink<'_> {
    fn emit(&mut self, event: TurnEvent) {
        match event {
            TurnEvent::PromptProgress { progress, .. } => {
                self.progress = Some(progress);
                self.publish();
            }
            TurnEvent::TokensGenerated { tokens, .. } => {
                self.tokens = Some(tokens);
                self.publish();
            }
            TurnEvent::TurnFinished { metrics, .. } => {
                // The provider's own count of the prompt this round was sent: the fold's real size,
                // and the LAST round's is the one that wrote the record. Zero means the provider
                // said nothing, which is not a prompt of nothing.
                if metrics.prompt_tokens > 0 {
                    self.reported = Some(metrics.prompt_tokens);
                    // Said when it is learnt: the write phase is where a reader looks to see what
                    // the fold read, and the estimate must not outlive the measurement.
                    self.publish();
                }
                if let Some(c) = metrics.cost.micros_usd {
                    self.cost_micros = Some(self.cost_micros.unwrap_or(0) + c);
                }
            }
            TurnEvent::Delta { text, target, .. } => {
                self.chars += text.chars().count() as u64;
                // The tail is the record's own words. A thought is not the record, so a reasoning
                // delta is counted in the unit and never drawn in the view.
                if matches!(target, DeltaTarget::Text) {
                    self.tail.push_str(&text);
                    trim_tail(&mut self.tail);
                }
                self.deltas += 1;
                // Strided, because a tick per chunk is a flood and the flood is what breaks the
                // indicator: a messages transport has no token count, so characters are the unit.
                // And at least every `PROGRESS_EVERY_MS`: a slow stream reaches a stride of 32
                // deltas in twelve seconds, which is a head drawing a frozen clock.
                let due = (self.now)().saturating_sub(self.published_ms) >= PROGRESS_EVERY_MS;
                if self.deltas == 1 || self.deltas.is_multiple_of(32) || due {
                    self.publish();
                }
            }
            // Everything else: the scratch rows, the tool calls, the turn's own
            // boundaries. Dropped, which is the whole reason this sink exists.
            _ => {}
        }
    }
}

/// One summary turn over one slice, in a throwaway session, with `carried` in front of it: the
/// record the pass before wrote, or empty for the first. The slice is sent verbatim; `evict::reduce`
/// only names the bodies the fork drops, for the map `recall` reads.
#[allow(clippy::too_many_arguments)] // the slice and its place among the passes are the caller's facts
fn summarise_one(
    engine: &mut TurnEngine,
    prefix: &StablePrefix,
    scratch_id: &str,
    slice: &[TranscriptItem],
    carried: &str,
    rows: &[String],
    half: u64,
    halves: u64,
    store: &dyn crate::evict::BodyStore,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    // The session's last measured `(ledger, model)` pair, for the progress line's size; see
    // [`CompactionSink::model_prompt`].
    measured: Option<(u64, u64)>,
    // The `max_tokens` this summary turn is sent: [`summary_output_tokens`] for the overrun halves,
    // [`rolling_output_tokens`] for a pass, whose room is held back against exactly this number.
    cap: u32,
    // The most bytes one item of this slice may carry into the fold's prompt. Anything over it
    // stands as a stub naming where its body is, so an old store's giant row can never make a fold
    // prompt that no door will hold.
    ceiling: usize,
    // Set to the prompt as the ledger counted it on the attempt the door last answered or refused,
    // clip included: the pair a rolling fold plans by is made from what was sent.
    asked: &mut u64,
) -> Result<Harvest, TurnFailure> {
    if engine.cancel_requested() {
        return Err(TurnFailure::Cancelled);
    }
    // The rows go to a `NullSink` and stay there; see `CompactionSink` for why that is
    // the right answer for the slice and the wrong one for the progress.
    let mut quiet = NullSink;
    // The fold's prompt is built from the CLIPPED slice: every body over the ceiling stands as
    // the stub `recall` reaches it by, so the prompt this pass is sent always fits its room.
    let clipped = crate::evict::clip_oversized(slice, ceiling, store);
    // The request carries the slice as the live turn sent it. `reduce` still names the
    // bodies the fork drops, but its stubs must not rewrite the prompt: a server-rendered
    // template caches from the first token, so a stubbed result re-prefills everything after it.
    let reduced = crate::evict::reduce(&clipped.items, rows, store);
    let mut scratch = engine.open(scratch_id, prefix).map_err(TurnFailure::from)?;
    // The scratch opens on the shared prefix alone; install the live session's late tier too, so
    // the fold's prompt matches the cached turn up to where the slice itself is cut.
    if let Answerer::LocalWithLate { late } = answerer
        && !late.is_empty()
    {
        scratch
            .set_late(engine, late.clone())
            .map_err(TurnFailure::from)?;
    }
    // The record so far, BEFORE the slice: this is what makes the fold roll rather than start
    // again, and it is a message the harness sent, never the operator's words.
    if !carried.is_empty() {
        let record = TranscriptItem::User {
            speaker: Speaker::Agent,
            parts: vec![UserPart::Text {
                text: format!("{CARRIED_RECORD_LEAD}{carried}"),
            }],
        };
        scratch
            .append_items(engine, &[record], &mut quiet)
            .map_err(TurnFailure::from)?;
    }
    scratch
        .append_items(engine, &clipped.items, &mut quiet)
        .map_err(TurnFailure::from)?;
    let instruction = TranscriptItem::System {
        text: SUMMARY_INSTRUCTION.to_string(),
        origin: SystemOrigin::Update,
    };
    scratch
        .append_items(engine, &[instruction], &mut quiet)
        .map_err(TurnFailure::from)?;

    // The half's own prompt, in LEDGER tokens: prefix, slice and instruction. It is the count a
    // reader compares with a `--status` figure; the server's frame is what a bar divides by.
    let prompt_tokens = scratch.ledger.len() as u64;

    // A door whose thinking switch is rendered by its template would send the fold's summary a
    // prompt whose head differs from the conversation's, and its prefix cache would reuse none
    // of it: the fold keeps the conversation's own switch, as `compact_turn` does.
    let reshapes = matches!(answerer, Answerer::Provider { backend, .. } if backend.thinking_off_reshapes_the_prompt());
    // The session's salvage cap, fresh per pass: a pass's streak is its own, and the session's is
    // neither grown nor spent by the fold. A door that thinks through its cap twice is asked a third
    // time, as the session's own turns are.
    let was_salvage = engine.salvage;
    engine.salvage = SalvageBudget::new(was_salvage.cap);
    // The prompt as the ledger last counted it before the door answered, for the pair a rolling
    // fold plans by: the scratch grows with every salvage, so it is read per attempt.
    *asked = prompt_tokens;
    // Progress, not warnings: warnings per half would be four rows per compaction.
    let ok = run_half(sink, half, halves, prompt_tokens, measured, |progress| {
        engine.without_reasoning_if(!reshapes, |engine| -> Result<TurnOk, TurnFailure> {
            loop {
                // A half is a scratch transcript, not this session's record: it gets the room
                // the caller held back for it plus the thinking's allowance, and its own salvage
                // loop below.
                *asked = scratch.ledger.len() as u64;
                let run = answerer.run(engine, &mut scratch, progress, Some(cap));
                if engine.cancel_requested() {
                    return Err(TurnFailure::Cancelled);
                }
                match run {
                    Ok(ok) => break Ok(ok),
                    Err(TurnFailure::UnfinishedReasoning { .. }) => {
                        append_salvage_notice(
                            &mut scratch,
                            engine,
                            &mut quiet,
                            UNFINISHED_REASONING_NOTICE,
                        )?;
                    }
                    Err(TurnFailure::EmptyLength { reason, .. }) => {
                        append_salvage_notice(
                            &mut scratch,
                            engine,
                            &mut quiet,
                            empty_length_notice(reason),
                        )?;
                    }
                    Err(e) => return Err(e),
                }
            }
        })
    });
    engine.salvage = was_salvage;
    let ok = ok?;
    let gone = clipped.gone();
    let reduced_gone = reduced.gone();
    let mut units = clipped.units;
    units.extend(reduced.units);
    let mut record = harvest(&ok.items);
    record.or_from_thought(&ok.items, &Template::default());
    let door_count = (ok.metrics.prompt_tokens > 0).then_some((*asked, ok.metrics.prompt_tokens));
    Ok(Harvest {
        evicted: units.len(),
        gone: gone + reduced_gone,
        units,
        door_count,
        ..record
    })
}

/// One half's life on the progress line: published as it begins, carried while the body runs,
/// published again as it ends.
fn run_half<T>(
    sink: &mut dyn EventSink,
    half: u64,
    halves: u64,
    prompt_tokens: u64,
    measured: Option<(u64, u64)>,
    body: impl FnOnce(&mut CompactionSink<'_>) -> Result<T, TurnFailure>,
) -> Result<T, TurnFailure> {
    let mut progress = CompactionSink::new(sink, half, halves, prompt_tokens, measured);
    progress.publish();
    let out = body(&mut progress)?;
    // The half's last word on the line, with its final count - the strided publish
    // may have skipped the last few deltas.
    progress.publish();
    Ok(out)
}

/// The room a fold's verbatim tail may spend: what `plan_fold` leaves it after the prefix and
/// the fold's own reserve for the record, halved by the caller where the tail is.
pub fn fold_tail_room(window: u64, prefix_tokens: u64, headroom: u64) -> u64 {
    window
        .saturating_sub(prefix_tokens)
        .saturating_sub(headroom.max(WRITE_ROOM + CUT_MARGIN))
}

/// The most BYTES one item of a fold's slice may carry: a quarter of the folding door's window, in
/// bytes (the byte ledger counts one byte a token, so a real vocabulary's item is smaller still). An
/// item over it is clipped to a stub before the fold prompt is built, so a fold can always be planned
/// however big a body an old store holds.
pub fn fold_item_ceiling(window: u64) -> usize {
    ((window / 4).min(usize::MAX as u64) as usize).max(crate::evict::BODY_FLOOR)
}

/// Summarise the first half, then continue on `summary ++ second half`: the operator's design
/// for a conversation that must be folded without losing its tail.
pub fn plan_fold(
    item_tokens: &[u64],
    prefix_tokens: u64,
    window: u64,
    reserve: u64,
) -> Option<usize> {
    let total: u64 = item_tokens.iter().sum();
    // A caller with no reserve to name still has to be over the window by something
    // before a fold is worth a summary turn: `MIN_SUMMARY_ROOM` is that floor, so the
    // callers that predate `reserve` pass zero and keep their meaning.
    let reserve = reserve.max(MIN_SUMMARY_ROOM);
    if prefix_tokens + total + reserve <= window {
        return None;
    }
    plan_fold_split(item_tokens, prefix_tokens, window)
}

/// The halfway split of a fold that is asked for even though the history fits: a compaction asked
/// for by the operator, or a fold forced by an item an old store holds over the ceiling. Both halves
/// still have to be workable - the first summarisable, the second with room for the record in front
/// of it and a turn after it.
pub fn plan_fold_split(item_tokens: &[u64], prefix_tokens: u64, window: u64) -> Option<usize> {
    let total: u64 = item_tokens.iter().sum();
    let half = total / 2;
    let mut acc = 0u64;
    let mut split = 0usize;
    for (i, t) in item_tokens.iter().enumerate() {
        if acc + t > half {
            split = i;
            break;
        }
        acc += t;
        split = i + 1;
    }
    let first: u64 = item_tokens[..split].iter().sum();
    let second: u64 = item_tokens[split..].iter().sum();
    if prefix_tokens + first + WRITE_ROOM > window
        || prefix_tokens + second + WRITE_ROOM + CUT_MARGIN > window
    {
        return None;
    }
    (split > 0 && split < item_tokens.len()).then_some(split)
}

/// Carry out `plan_fold`: one summary turn over `items[..split]`, returned as the record that
/// stands in for those items, with no record in front of it - this fold has only one pass. `row`
/// is the plan the session is working from, which is what the eviction may not touch.
#[allow(clippy::too_many_arguments)]
pub fn summarise_first_half(
    engine: &mut TurnEngine,
    prefix: &StablePrefix,
    scratch_id: &str,
    items: &[TranscriptItem],
    split: usize,
    rows: &[String],
    store: &dyn crate::evict::BodyStore,
    sink: &mut dyn EventSink,
    answerer: &Answerer<'_>,
    measured: Option<(u64, u64)>,
    ceiling: usize,
) -> Result<Harvest, TurnFailure> {
    // This fold has one pass, so the count it was sent at is nobody's to plan by.
    let mut asked = 0u64;
    summarise_one(
        engine,
        prefix,
        scratch_id,
        &items[..split],
        "",
        rows,
        1,
        1,
        store,
        sink,
        answerer,
        measured,
        summary_output_tokens(None),
        ceiling,
        &mut asked,
    )
}

#[cfg(test)]
mod folding {
    use super::*;

    const W: u64 = 262_144;
    const P: u64 = 6_880;

    #[test]
    fn a_conversation_with_room_is_not_folded() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 100).collect();
        assert_eq!(plan_fold(&items, P, W, 0), None);
    }

    /// The band the door acts in, which is where a resume lands: 200k of a 262k window is not
    /// overrun, and a door that fired there would summarise a conversation with room to spare.
    #[test]
    fn a_reserve_makes_a_conversation_at_the_wall_fold() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 200).collect();
        assert_eq!(
            plan_fold(&items, P, W, 0),
            None,
            "it fits, and no reserve is named: no fold"
        );
        let split = plan_fold(&items, P, W, 62_500).expect("the door's own band folds");
        assert!((98..=102).contains(&split), "halfway, got {split}");
    }

    /// The split is halfway BY TOKENS, and both halves are workable.
    #[test]
    fn the_split_is_halfway_by_tokens() {
        let items: Vec<u64> = std::iter::repeat_n(1_000, 255).collect();
        let split = plan_fold(&items, P, W, 0).expect("255k of a 262k window folds");
        assert!((126..=129).contains(&split), "halfway, got {split}");

        let first: u64 = items[..split].iter().sum();
        let second: u64 = items[split..].iter().sum();
        assert!(
            P + first + WRITE_ROOM <= W,
            "the first half is summarisable"
        );
        assert!(
            P + second + WRITE_ROOM <= W,
            "the second half leaves room to work"
        );
    }

    /// One enormous item outweighs many small ones, and the split follows the
    /// tokens rather than the count.
    #[test]
    fn one_huge_item_moves_the_split() {
        let mut items = vec![200_000u64];
        items.extend(std::iter::repeat_n(1_000, 55));
        // The first item alone is past half, so the split lands before it and the
        // first half would be empty -- there is no useful fold here.
        assert_eq!(plan_fold(&items, P, W, 0), None);
    }
}

/// The scratch turn's long wait, carried out labelled: this is a unit the operator watches, and
/// a wait with no label reads as a stuck daemon.
#[cfg(test)]
mod compaction_sink {
    use super::*;
    use crate::completion::PromptProgress;
    use crate::events::DeltaTarget;

    /// A sink that keeps what it was given, so a test can say what a head would see.
    #[derive(Default)]
    struct Recorder {
        seen: Vec<TurnEvent>,
    }

    impl EventSink for Recorder {
        fn emit(&mut self, event: TurnEvent) {
            self.seen.push(event);
        }
    }

    fn sink<'a>(inner: &'a mut Recorder, prompt_tokens: u64) -> CompactionSink<'a> {
        CompactionSink::new(inner, 2, 2, prompt_tokens, None)
    }

    /// The half's prompt size a publish carried: the MODEL's count, or `None` when the daemon knows
    /// neither a report nor a measured pair.
    fn size_of(event: &TurnEvent) -> Option<crate::events::PromptSize> {
        match event {
            TurnEvent::CompactionProgress { model_prompt, .. } => *model_prompt,
            other => panic!("expected CompactionProgress, got {other:?}"),
        }
    }

    /// A round's ending carrying the prompt tokens the PROVIDER reported for it. `WallClock` cost:
    /// the fold's money is not what is under test.
    fn finished(prompt_tokens: u64) -> TurnEvent {
        use letibot_backend::Meter;

        TurnEvent::TurnFinished {
            turn_id: "scratch#1".into(),
            finish_reason: crate::completion::FinishReason::Eos,
            proposed_calls: false,
            metrics: Box::new(crate::metrics::TurnMetrics {
                turn_id: "scratch#1".into(),
                model: "m".into(),
                dialect_template_sha: "00".into(),
                ledger_head_sent: "ab".into(),
                prompt_tokens,
                cached_tokens: 0,
                predicted_tokens: 4,
                prompt_tokens_server: prompt_tokens,
                prompt_processed: prompt_tokens,
                finish_reason: crate::completion::FinishReason::Eos,
                prompt_ms: 100.0,
                predicted_ms: 50.0,
                draft_n: 10,
                draft_n_accepted: 7,
                id_slot: 0,
                n_busy_slots: None,
                prefix_check: crate::prefix::PrefixCheck::FirstTurn,
                cost: crate::metrics::cost_from(
                    Meter::WallClock,
                    &crate::completion::Timings::default(),
                    prompt_tokens,
                    150,
                ),
                lifetime_cost_micros_usd: None,
                wall_ms: 150,
                first_byte_ms: None,
            }),
        }
    }

    /// The clock a test drives: one static, because the sink takes a plain function.
    static CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn test_clock() -> u64 {
        CLOCK_MS.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn tick(ms: u64) {
        CLOCK_MS.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// A summary turn that writes slowly still ticks: a messages stream writes a few characters a
    /// second, so publishing only every thirtieth delta would freeze a head's spinner.
    #[test]
    fn a_slow_summary_turn_publishes_on_the_interval_not_only_on_the_stride() {
        let mut rec = Recorder::default();
        CLOCK_MS.store(0, std::sync::atomic::Ordering::SeqCst);
        {
            let mut s = sink(&mut rec, 900_000);
            s.now = test_clock;
            s.published_ms = 0;
            // Ten deltas, 400 ms apart, is 4 s of a turn and not one stride of 32.
            for i in 0..10 {
                s.emit(TurnEvent::Delta {
                    turn_id: "scratch#1".into(),
                    target: DeltaTarget::Text,
                    text: format!("word{i} "),
                });
                tick(400);
            }
        }
        assert!(
            rec.seen.len() >= 2,
            "ten deltas over four seconds publish more than the first one: {}",
            rec.seen.len()
        );
        // And never faster than the interval: the gap between two publishes is the interval's.
        let chars: Vec<u64> = rec.seen.iter().map(|e| progress_of(e).4).collect();
        assert!(
            chars.windows(2).all(|w| w[0] < w[1]),
            "each publish carries a newer count than the one before: {chars:?}"
        );
        assert!(
            chars.len() <= 3,
            "four seconds of a slow turn is at most a few frames, not one per delta: {chars:?}"
        );
    }

    fn progress_of(event: &TurnEvent) -> (u64, u64, u64, u64, u64, &'static str) {
        match event {
            TurnEvent::CompactionProgress {
                half,
                halves,
                prompt_tokens,
                progress,
                written,
                unit,
                ..
            } => (
                *half,
                *halves,
                *prompt_tokens,
                progress.map_or(0, |p| p.processed),
                *written,
                unit,
            ),
            other => panic!("expected CompactionProgress, got {other:?}"),
        }
    }

    /// The server's frame a publish carried, whole, or `None` when the half has seen none.
    fn frame_of(event: &TurnEvent) -> Option<PromptProgress> {
        match event {
            TurnEvent::CompactionProgress { progress, .. } => *progress,
            other => panic!("expected CompactionProgress, got {other:?}"),
        }
    }

    /// The tail a publish carried.
    fn tail_of(event: &TurnEvent) -> &str {
        match event {
            TurnEvent::CompactionProgress { tail, .. } => tail,
            other => panic!("expected CompactionProgress, got {other:?}"),
        }
    }

    /// The view that answers *written where* sees the END of the record: what a publish carries is
    /// the last [`SUMMARY_TAIL_CHARS`] characters written so far, whatever the record's length.
    #[test]
    fn the_published_tail_is_the_last_n_characters_of_the_record() {
        let mut rec = Recorder::default();
        CLOCK_MS.store(0, std::sync::atomic::Ordering::SeqCst);
        // A record well past the bound, written the way a model writes one: a line at a time.
        // 200 lines of 33 characters is 6,600, three times the tail's bound.
        let record: String =
            std::iter::repeat_n("## Objective\n- fix the stale echoes\n", 200).collect();
        {
            let mut s = sink(&mut rec, 900_000);
            s.now = test_clock;
            s.published_ms = 0;
            for line in record.lines() {
                s.emit(TurnEvent::Delta {
                    turn_id: "scratch#1".into(),
                    target: DeltaTarget::Text,
                    text: format!("{line}\n"),
                });
                tick(50);
            }
            // The last word, as `run_half` sends it: the record's own end is published.
            s.publish();
        }
        assert!(
            rec.seen
                .iter()
                .all(|e| tail_of(e).chars().count() <= SUMMARY_TAIL_CHARS),
            "no publish carries more than the bound"
        );
        let tail = tail_of(rec.seen.last().expect("the last publish"));
        assert_eq!(
            tail.chars().count(),
            SUMMARY_TAIL_CHARS,
            "the tail is filled to its bound when the record is longer than it"
        );
        let whole = record.chars().count();
        let want: String = record.chars().skip(whole - SUMMARY_TAIL_CHARS).collect();
        assert_eq!(tail, want, "the tail is the record's end, not its start");
        assert!(
            record.chars().count() > SUMMARY_TAIL_CHARS * 2,
            "and the record is long enough for the bound to have bitten"
        );
    }

    /// The bound is in CHARACTERS, and the cut lands on one: a multi-byte record must not lose a
    /// mangled half-character at its start, and must still be a suffix of the record.
    #[test]
    fn the_tail_is_cut_on_a_character_boundary() {
        let mut buf = "ü".repeat(SUMMARY_TAIL_CHARS + 7);
        trim_tail(&mut buf);
        assert_eq!(buf.chars().count(), SUMMARY_TAIL_CHARS);
        assert_eq!(buf.len(), SUMMARY_TAIL_CHARS * 2, "two bytes a character");
        assert!(buf.chars().all(|c| c == 'ü'), "no character was split");
        // A buffer already inside the bound is untouched, and one exactly at it too.
        let mut short = "ok".to_string();
        trim_tail(&mut short);
        assert_eq!(short, "ok");
        let mut edge = "x".repeat(SUMMARY_TAIL_CHARS);
        trim_tail(&mut edge);
        assert_eq!(edge.chars().count(), SUMMARY_TAIL_CHARS);
    }

    /// And it rides the throttle, not the stream: a publish per delta would put the whole tail on
    /// the wire for every chunk a model emits.
    #[test]
    fn the_tail_rides_the_strided_publish_and_not_every_delta() {
        let mut rec = Recorder::default();
        CLOCK_MS.store(0, std::sync::atomic::Ordering::SeqCst);
        {
            let mut s = sink(&mut rec, 940_612);
            s.now = test_clock;
            s.published_ms = 0;
            for _ in 0..96 {
                s.emit(TurnEvent::Delta {
                    turn_id: "scratch#1".into(),
                    target: DeltaTarget::Text,
                    text: "word ".into(),
                });
            }
        }
        assert_eq!(
            rec.seen.len(),
            4,
            "ninety-six deltas publish four times, so the tail is sent four times and not \
             ninety-six"
        );
        // Each publish carries more of the record than the one before, and none of them carries
        // more than the bound.
        let tails: Vec<usize> = rec
            .seen
            .iter()
            .map(|e| tail_of(e).chars().count())
            .collect();
        assert_eq!(tails, vec![5, 160, 320, 480], "{tails:?}");
        assert!(tails.windows(2).all(|w| w[0] < w[1]), "{tails:?}");
        assert_eq!(
            tail_of(&rec.seen[0]),
            "word ",
            "the first publish names the first words"
        );
    }

    /// A thought is not the record: the half's summary is what the reader asked to see, so a
    /// reasoning delta counts in the unit and never in the tail.
    #[test]
    fn a_reasoning_delta_is_counted_and_not_drawn() {
        let mut rec = Recorder::default();
        CLOCK_MS.store(0, std::sync::atomic::Ordering::SeqCst);
        {
            let mut s = sink(&mut rec, 100);
            s.now = test_clock;
            s.published_ms = 0;
            s.emit(TurnEvent::Delta {
                turn_id: "scratch#1".into(),
                target: DeltaTarget::Reasoning,
                text: "thinking about it".into(),
            });
            // The interval, so the next delta is another frame rather than the same one: a test
            // of what the tail HOLDS must not depend on which delta happened to publish.
            tick(PROGRESS_EVERY_MS);
            s.emit(TurnEvent::Delta {
                turn_id: "scratch#1".into(),
                target: DeltaTarget::Text,
                text: "## Objective".into(),
            });
        }
        assert_eq!(
            rec.seen.len(),
            2,
            "one frame for the thought and one for the record"
        );
        assert_eq!(
            progress_of(&rec.seen[0]).4,
            17,
            "the thought is written, and counted"
        );
        assert_eq!(tail_of(&rec.seen[0]), "", "but it is not the record");
        assert_eq!(
            progress_of(&rec.seen[1]).4,
            29,
            "17 for the thought and 12 for `## Objective`"
        );
        assert_eq!(tail_of(&rec.seen[1]), "## Objective");
    }

    /// Reading: a `PromptProgress` becomes a `CompactionProgress` carrying the half's
    /// own identity and prompt size, and the number is the server's `processed`.
    #[test]
    fn a_scratch_prompts_progress_is_relabelled_as_the_halfs_own() {
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 940_612);
            s.emit(TurnEvent::PromptProgress {
                turn_id: "scratch#1".into(),
                progress: PromptProgress {
                    total: 940_612,
                    cache: 0,
                    processed: 12_345,
                    time_ms: 900,
                },
            });
        }
        assert_eq!(rec.seen.len(), 1, "one event in, one event out");
        assert_eq!(
            progress_of(&rec.seen[0]),
            (2, 2, 940_612, 12_345, 0, "chars"),
            "the half, its prompt, and what has been read — in the compaction's own fields"
        );
        assert!(
            matches!(rec.seen[0], TurnEvent::CompactionProgress { .. }),
            "and it is the one variant a head has a field of its own for"
        );
    }

    /// The frame rides WHOLE - its total, cache and clock beside `processed` - on every later
    /// publish too: a head's bar divides `processed` by that total and reads its rate off that
    /// clock, where the ledger's `prompt_tokens` is another tokenizer's count.
    #[test]
    fn a_scratch_prompts_frame_rides_whole_on_every_later_publish() {
        let frame = PromptProgress {
            total: 224_400,
            cache: 224_000,
            processed: 224_300,
            time_ms: 900,
        };
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 66_000);
            s.emit(TurnEvent::PromptProgress {
                turn_id: "scratch#1".into(),
                progress: frame,
            });
            // Writing: the first delta publishes at once, and carries the frame the reading ended on.
            s.emit(TurnEvent::Delta {
                turn_id: "scratch#1".into(),
                target: DeltaTarget::Text,
                text: "## Objective".into(),
            });
            s.publish();
        }
        assert_eq!(rec.seen.len(), 3, "one per frame and per publish");
        assert!(
            rec.seen.iter().all(|e| frame_of(e) == Some(frame)),
            "the whole frame, every time: {:?}",
            rec.seen
        );
        // No frame seen is `None`, never a frame of zeros a head would read as a total of nothing.
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 66_000);
            s.emit(TurnEvent::TokensGenerated {
                turn_id: "scratch#1".into(),
                tokens: 3,
            });
        }
        assert_eq!(frame_of(&rec.seen[0]), None);
    }

    /// The size that rides the line is the MODEL's count of the fold's prompt, and the daemon says
    /// HOW it knows: the session's measured `(ledger, model)` pair gives an `Estimated` while the
    /// round is still reading, and the provider's own usage replaces it with a `Reported` the moment
    /// it lands. A ledger count sent as a bare `tok` is what read `727,552 tok prompt` for a
    /// 228,000-token fold, on a door whose two counts are 3.2x apart.
    #[test]
    fn the_folds_size_is_the_models_count_and_the_estimate_says_so() {
        use crate::events::PromptSize;
        // A session whose last round measured 100,000 model tokens to 300,000 ledger ones.
        let measured = (300_000u64, 100_000u64);
        let mut rec = Recorder::default();
        {
            let mut s = CompactionSink::new(&mut rec, 1, 1, 744_000, Some(measured));
            s.publish();
            // The round ends and the provider says what it was sent. The estimate is gone, so the
            // head may drop its `~`; and it is said AT the ending, because the write phase is where
            // a reader looks to see what the fold read.
            s.emit(finished(235_581));
            s.publish();
        }
        assert_eq!(
            rec.seen.iter().map(size_of).collect::<Vec<_>>(),
            vec![
                Some(PromptSize::Estimated(248_000)),
                Some(PromptSize::Reported(235_581)),
                Some(PromptSize::Reported(235_581)),
            ],
            "the half's ledger count through the pair the session measured, then the provider's \
             own count and not 744,000"
        );
        // A session no round has measured yet: no size at all, rather than the ledger's own count
        // in the model's clothes. The head names the unit it is showing.
        let mut rec = Recorder::default();
        {
            let mut s = CompactionSink::new(&mut rec, 1, 1, 744_000, None);
            s.publish();
        }
        assert_eq!(rec.seen.iter().map(size_of).collect::<Vec<_>>(), vec![None]);
        // A provider that reported nothing has not named a size either: zero is not a measurement,
        // and it must not publish a line saying the prompt was of nothing.
        let mut rec = Recorder::default();
        {
            let mut s = CompactionSink::new(&mut rec, 1, 1, 744_000, Some(measured));
            s.emit(finished(0));
        }
        assert!(
            rec.seen.is_empty(),
            "a zero usage publishes nothing: {:?}",
            rec.seen
        );
    }

    /// Writing: the server's own count wins and says so, in `tokens`.
    #[test]
    fn the_servers_token_count_is_what_written_reports() {
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 500);
            s.emit(TurnEvent::TokensGenerated {
                turn_id: "scratch#1".into(),
                tokens: 1_200,
            });
        }
        assert_eq!(
            progress_of(&rec.seen[0]),
            (2, 2, 500, 0, 1_200, "tokens"),
            "the provider's own figure, in the unit it is in"
        );
    }

    /// A messages transport has no token count at all, so characters are what `written` reports,
    /// and the report says which unit it used.
    #[test]
    fn a_messages_stream_counts_characters_and_publishes_on_a_stride() {
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 940_612);
            for i in 0..96 {
                s.emit(TurnEvent::Delta {
                    turn_id: "scratch#1".into(),
                    target: DeltaTarget::Text,
                    text: "word ".into(),
                });
                assert_eq!(s.deltas, i + 1);
            }
        }
        // 1, 32, 64 and 96 - four publishes for ninety-six deltas, not ninety-six.
        assert_eq!(rec.seen.len(), 4, "strided, not a tick per chunk");
        assert_eq!(
            progress_of(&rec.seen[0]),
            (2, 2, 940_612, 0, 5, "chars"),
            "the first delta publishes at once, so the line appears when writing starts"
        );
        assert_eq!(
            progress_of(&rec.seen[3]),
            (2, 2, 940_612, 0, 480, "chars"),
            "96 deltas x 5 chars"
        );
    }

    /// A half is one updating line, never a row: the operator pasting what a compaction drew
    /// for one turn is what made this a single line.
    #[test]
    fn a_half_is_progress_from_its_first_event_to_its_last_and_never_a_warning() {
        let mut rec = Recorder::default();
        let got = super::run_half(&mut rec, 1, 2, 976_900, None, |s| {
            s.emit(TurnEvent::Delta {
                turn_id: "scratch#1".into(),
                target: DeltaTarget::Text,
                text: "## Goal".into(),
            });
            Ok(7)
        })
        .expect("the half runs");
        assert_eq!(got, 7);
        assert!(
            rec.seen
                .iter()
                .all(|e| matches!(e, TurnEvent::CompactionProgress { .. })),
            "nothing but progress reaches a head: {:?}",
            rec.seen
        );
        assert_eq!(
            progress_of(&rec.seen[0]),
            (1, 2, 976_900, 0, 0, "chars"),
            "the line names the half before the server has said anything"
        );
        assert_eq!(
            progress_of(rec.seen.last().unwrap()),
            (1, 2, 976_900, 0, 7, "chars"),
            "and its last word carries the final count"
        );
    }

    /// The scratch rows and the tool calls do not go out: announcing them puts a card on a
    /// head for work nobody asked for.
    #[test]
    fn the_scratch_conversations_own_rows_are_dropped() {
        let mut rec = Recorder::default();
        {
            let mut s = sink(&mut rec, 100);
            s.emit(TurnEvent::TurnStarted {
                turn_id: "scratch#1".into(),
                model: "deepseek-flash".into(),
                ledger_head: "deadbeef".into(),
                began_ms: None,
            });
            s.emit(TurnEvent::ToolCallProposed {
                turn_id: "scratch#1".into(),
                call_id: "call_1".into(),
                name: "read".into(),
                args_digest: "sha".into(),
                arguments: "{}".into(),
            });
            s.emit(TurnEvent::Warning {
                code: "row_coverage_gap",
                detail: "the scratch transcript is not the session's".into(),
            });
        }
        assert!(
            rec.seen.is_empty(),
            "a scratch turn's rows belong to no head: {:?}",
            rec.seen
        );
    }
}

#[cfg(test)]
mod fold_room {
    use super::*;

    /// `plan_fold` bounds the verbatim tail by `window - prefix - WRITE_ROOM - CUT_MARGIN` whatever
    /// the headroom, so a window whose headroom is smaller must not be offered the larger room.
    #[test]
    fn a_tail_is_never_offered_more_than_the_fold_planned_for() {
        let (window, prefix) = (200_000u64, 5_000u64);
        let headroom = window / 16;
        assert!(headroom < WRITE_ROOM + CUT_MARGIN);
        assert_eq!(
            fold_tail_room(window, prefix, headroom),
            window - prefix - WRITE_ROOM - CUT_MARGIN,
            "the record's reserve is the fold's own, not the door's headroom"
        );
    }

    #[test]
    fn a_larger_headroom_still_wins() {
        let (window, prefix) = (1_000_000u64, 5_000u64);
        let headroom = window / 16;
        assert!(headroom > WRITE_ROOM + CUT_MARGIN);
        assert_eq!(
            fold_tail_room(window, prefix, headroom),
            window - prefix - headroom
        );
    }

    /// A door's room is counted in the door's tokens and handed back in the ledger's: a byte ledger
    /// against a four-bytes-a-token door has four times the room in bytes, less the prefix and the
    /// record carried in - and the reserve, cap and ask are door tokens, never ledger bytes read as
    /// tokens (the under-reserve that made a pass on a byte ledger ~15k door tokens over).
    #[test]
    fn a_doors_room_is_in_its_own_tokens_and_the_ledgers() {
        let door = RollingDoor {
            window: 262_144,
            ledger_per_door: (4, 1),
            prefix_tokens: 100_000,
        };
        let room = door.slice_room(0).expect("room for a slice");
        assert_eq!(
            room,
            (262_144 - pass_reserve(262_144)) * 4 - 100_000,
            "the window less the reserve, in bytes, less the prefix"
        );
        // A record carried in costs what it is beyond the worst case the reserve holds.
        let carried = 48_000u64;
        assert_eq!(
            door.slice_room(carried).unwrap(),
            room - (carried - door.ledger_of(CARRY_ROOM))
        );
        // And a door that cannot hold the prefix and a record has no room at all.
        let narrow = RollingDoor {
            window: 30_000,
            ledger_per_door: (4, 1),
            prefix_tokens: 100_000,
        };
        assert_eq!(narrow.slice_room(0), None);
    }

    /// What the door is KNOWN to hold is judged on its own numbers: a window nobody named holds
    /// anything, and a named one holds a request whose prompt and cap fit it, by the pair the
    /// session measured on it.
    #[test]
    fn a_door_is_known_to_hold_a_request_only_by_its_own_numbers() {
        let door = RollingDoor {
            window: 262_144,
            ledger_per_door: (4, 1),
            prefix_tokens: 0,
        };
        assert!(door.holds(4 * 240_000, 20_000), "240k prompt, 20k cap");
        assert!(
            !door.holds(4 * 250_000, 20_000),
            "250k prompt, 20k cap: over"
        );
        let unknown = RollingDoor {
            window: u64::MAX,
            ..door
        };
        assert!(unknown.holds(u64::MAX / 8, 20_000));
    }

    /// `rolling_room` and a door counting the ledger one for one agree, so the plan a fold is
    /// announced with is the plan it opens with.
    #[test]
    fn a_one_for_one_door_leaves_rolling_rooms_room() {
        for window in [262_144u64, 480_000, 1_048_576] {
            let door = RollingDoor {
                window,
                ledger_per_door: (1, 1),
                prefix_tokens: 6_880,
            };
            assert_eq!(door.slice_room(0), rolling_room(window, 6_880), "{window}");
        }
    }

    /// One pass from a seam takes whole groups while they fit and the first whatever it costs, and
    /// answers the seam the next pass starts at: the walk always advances.
    #[test]
    fn a_pass_takes_whole_groups_and_always_the_first() {
        let per_item = [100u64, 100, 100, 100, 100];
        let seams = vec![0, 2, 4, 5];
        let (pass, next) = plan_from(&seams, &per_item, 0, 400);
        assert_eq!(pass, FoldPass { from: 0, to: 4 });
        assert_eq!(next, 2);
        let (last, end) = plan_from(&seams, &per_item, next, 250);
        assert_eq!(last, FoldPass { from: 4, to: 5 });
        assert_eq!(end, 3);
        // A group over the room goes alone rather than stalling the fold.
        let (alone, next) = plan_from(&seams, &per_item, 0, 150);
        assert_eq!(alone, FoldPass { from: 0, to: 2 });
        assert_eq!(next, 1);
    }

    /// A pass's room is in ledger units and its ceiling in bytes, and `evict::clip_oversized`
    /// compares a body's bytes: one byte a unit on the byte vocabulary, the rule of thumb on a real
    /// tokenizer's. A room read as bytes on the latter stands four times the bodies as stubs.
    #[test]
    fn a_pass_ceiling_is_its_room_in_bytes_whatever_the_ledger_counts() {
        assert_eq!(bytes_a_ledger_unit(true), 1);
        assert_eq!(bytes_a_ledger_unit(false), CHARS_PER_TOKEN);
        // Two items over a room of 8,000 ledger units: 4,000 each on the byte vocabulary, 16,000
        // bytes each on a tokenizer that counts four characters a token.
        assert_eq!(pass_ceiling(true, 10_000, 8_000, 2, usize::MAX, 1), 4_000);
        assert_eq!(pass_ceiling(true, 10_000, 8_000, 2, usize::MAX, 4), 16_000);
        // Under the fold's own ceiling the pass clips nothing, and a room of nothing still leaves a
        // body its floor.
        assert_eq!(pass_ceiling(false, 10_000, 8_000, 2, 250_000, 4), 250_000);
        assert_eq!(pass_ceiling(true, 10_000, 8_000, 2, 250_000, 4), 16_000);
        assert_eq!(
            pass_ceiling(true, 10_000, 100, 2, usize::MAX, 1),
            crate::evict::BODY_FLOOR
        );
    }

    /// A count carried between two vocabularies never wraps: a door counting a ledger unit at many
    /// tokens, or the reverse, saturates at what a `u64` holds, and where it fits it is the
    /// arithmetic.
    #[test]
    fn a_doors_two_counts_never_wrap() {
        let any = RollingDoor {
            window: u64::MAX,
            ledger_per_door: (1, 1),
            prefix_tokens: 0,
        };
        let dense = RollingDoor {
            ledger_per_door: (1, u64::MAX),
            ..any
        };
        assert_eq!(dense.door_count(u64::MAX), u64::MAX);
        let sparse = RollingDoor {
            ledger_per_door: (u64::MAX, 1),
            ..any
        };
        assert_eq!(sparse.ledger_of(u64::MAX), u64::MAX);
        let four = RollingDoor {
            ledger_per_door: (4, 1),
            ..any
        };
        assert_eq!(four.door_count(400), 100);
        assert_eq!(four.ledger_of(100), 400);
    }
}

#[cfg(test)]
mod keeping_calls_whole {
    use super::*;

    fn row(json: &str) -> TranscriptItem {
        serde_json::from_str(json).expect("a row")
    }

    #[test]
    fn a_split_on_a_result_moves_back_to_its_call_and_its_reasoning() {
        let user = row(r#"{"type":"user","parts":[{"kind":"text","text":"go"}]}"#);
        let think = row(r#"{"type":"reasoning","text":"t","field":{"signed":{"signature":"s"}}}"#);
        let call = row(
            r#"{"type":"assistant","text":"","tool_calls":[{"id":"c","name":"bash","arguments":"{}"},{"id":"d","name":"bash","arguments":"{}"}]}"#,
        );
        let result = |id: &str| {
            row(&format!(
                r#"{{"type":"tool_result","call_id":"{id}","name":"bash","outcome":{{"outcome":"ok"}},"payload":"x"}}"#
            ))
        };
        let items = vec![user, think, call, result("c"), result("d"), think_again()];
        // On either result: back to the call, and over the reasoning that led to it.
        assert_eq!(whole_calls_from(&items, 3), 1);
        assert_eq!(whole_calls_from(&items, 4), 1);
        // On a row that opens a message: unchanged.
        assert_eq!(whole_calls_from(&items, 5), 5);
        assert_eq!(whole_calls_from(&items, 0), 0);
        assert_eq!(whole_calls_from(&items, 6), 6);
    }

    #[test]
    fn an_empty_summary_that_would_drop_rows_is_caught() {
        assert_eq!(dropped_for_nothing("", 110, 297), Some(187));
        assert_eq!(dropped_for_nothing("  \n", 0, 3), Some(3));
        assert_eq!(dropped_for_nothing("## Objective", 110, 297), None);
        // A re-seat carries every row, and an empty summary there drops nothing.
        assert_eq!(dropped_for_nothing("", 297, 297), None);
    }

    fn think_again() -> TranscriptItem {
        row(r#"{"type":"reasoning","text":"next","field":{"signed":{"signature":"s"}}}"#)
    }

    /// A tool call and the results it asked for are one message to a model, and a provider repairs a
    /// seam through them by dropping the orphan result: a result body that opens a pass is a body
    /// NEITHER pass reads. The plan cuts at the seams `whole_calls_from` leaves alone, so every pass
    /// begins and ends at one.
    #[test]
    fn no_pass_opens_on_a_result_whose_call_is_behind_it() {
        const W: u64 = 262_144;
        const P: u64 = 6_880;
        // Two items to a pass, and every third item is the result of the call before it.
        let each = rolling_room(W, P).expect("a room") / 2;
        let mut items = vec![row(
            r#"{"type":"user","parts":[{"kind":"text","text":"go"}]}"#,
        )];
        for n in 0..6 {
            items.push(a_call(&format!("c{n}")));
            items.push(a_result(&format!("c{n}")));
            items.push(row(&format!(
                r#"{{"type":"user","parts":[{{"kind":"text","text":"again {n}"}}]}}"#
            )));
        }
        let tokens = vec![each; items.len()];
        let plan = plan_rolling(&items, &tokens, P, W).expect("a plan");
        assert!(plan.reads_every_item(items.len()));
        assert!(plan.n() > 1, "this history is read in more than one pass");
        for pass in plan.passes() {
            assert!(
                !matches!(items[pass.from], TranscriptItem::ToolResult { .. }),
                "pass {pass:?} opens on a result whose call is in the pass before it: {:?}",
                plan.passes()
            );
            assert_eq!(
                whole_calls_from(&items, pass.from),
                pass.from,
                "pass {pass:?} does not begin at a seam: {:?}",
                plan.passes()
            );
        }
    }

    fn a_call(id: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            truncated: false,
        }
    }

    fn a_result(id: &str) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: id.into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "x".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        }
    }
}
