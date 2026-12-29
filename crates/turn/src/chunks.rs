//! Rolling compaction, level 1: a transcript cut into chunks at fold seams, each chunk summarised
//! once in a pause and frozen, and the base at the wall composed from those records plus the raw
//! tail, with no summary turn. Everything here is arithmetic and text over items: no model call.
//!
//! A composed base is `S0? S1 .. Sk F tail`: frozen segments the transcript already opens with are
//! carried byte for byte, new segments are appended after them, and `F` (the merged harness facts)
//! is the one item rewritten at every swap. So a swap re-prefills from the first new segment on.

use letibot_transcript::{SystemOrigin, ToolOutcome, TranscriptItem, UserPart};

use crate::compaction::{RULES, Section, whole_calls_from};
use crate::fidelity::{Facts, Fidelity, identifiers};

/// The most a chunk holds, in door tokens. Clamped to a sixteenth of the window by [`chunk_size`].
pub const CHUNK_TOKENS: u64 = 16_000;

/// Chunking starts when the resident count passes this share of the planning window.
pub const SOFT_LINE_PER_MILLE: u64 = 500;

/// A closed chunk is summarised once this many exchanges were appended after it.
pub const EXCHANGES_AFTER: usize = 3;

/// A composed base that frees less than this share of the request is not taken.
pub const MIN_SHRINK_PER_MILLE: u64 = 200;

/// The longest call signature a segment's map carries.
pub const SIGNATURE_CHARS: usize = 150;

/// What every frozen segment opens with, before its part number. Constant: no time, no count that
/// moves, no transcript id a later fork renames.
pub const SEGMENT_LEAD: &str = "Summary of an earlier part of this conversation (part ";

/// The lead of the fold record today's fold writes. A transcript that opens with one carries it
/// as a frozen segment.
pub const FOLD_RECORD_LEAD: &str = "Earlier conversation is replaced by this summary";

/// The lead of the facts item at the head of the tail, rewritten at every swap.
pub const FACTS_ITEM_LEAD: &str = "Harness facts for the conversation so far. They outrank \
     any summary above where the two disagree.";

/// The chunk record's sections. Present-tense sections (objective, next move) are left out: a
/// frozen record would carry them stale.
pub const CHUNK_SECTIONS: [(&str, &str); 5] = [
    (
        "## Decisions",
        "- one line per decision taken in this part, and why",
    ),
    (
        "## Established",
        "- one line per fact verified in this part, with how (a command that passed, a file read)",
    ),
    (
        "## Unresolved",
        "- one line per hypothesis, lead or question still open at the end of this part, marked \
         as open",
    ),
    (
        "## Failed",
        "- one line per approach that failed or was rejected, with the error string verbatim",
    ),
    (
        "## Files",
        "- one line per file read, changed or created: its exact path and what changed or why it \
         was read. Never its contents.",
    ),
];

/// Where a chunk starts and ends, as item indices of one transcript, and its size in ledger units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub from: usize,
    pub to: usize,
    pub tokens: u64,
}

/// The chunk size for a planning window, in the same units as the window. `cap` is
/// [`CHUNK_TOKENS`] converted to those units by the caller.
pub fn chunk_size(window: u64, cap: u64) -> u64 {
    (window / 16).min(cap).max(1)
}

/// Whether `item` is a frozen segment: one this module wrote, or a whole fold record.
pub fn is_segment(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::System { text, origin: SystemOrigin::Update }
            if text.starts_with(SEGMENT_LEAD) || text.starts_with(FOLD_RECORD_LEAD)
    )
}

/// Whether `item` is the facts item a composed base carries after its segments.
pub fn is_facts_item(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::System { text, origin: SystemOrigin::Update } if text.starts_with(FACTS_ITEM_LEAD)
    )
}

/// The head of a transcript: how many frozen segments it opens with, and the first raw item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub segments: usize,
    pub raw_from: usize,
}

pub fn head(items: &[TranscriptItem]) -> Head {
    let segments = items.iter().take_while(|i| is_segment(i)).count();
    let raw_from = match items.get(segments) {
        Some(i) if is_facts_item(i) => segments + 1,
        _ => segments,
    };
    Head { segments, raw_from }
}

/// An exchange starts at every row somebody other than the model wrote into the conversation.
fn starts_exchange(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
    )
}

/// How many exchanges start at or after `at`.
pub fn exchanges_from(items: &[TranscriptItem], at: usize) -> usize {
    items
        .get(at..)
        .unwrap_or_default()
        .iter()
        .filter(|i| starts_exchange(i))
        .count()
}

/// The items of the first `n` exchanges starting at or after `at`: what the forward-reference
/// check reads.
pub fn next_exchanges(items: &[TranscriptItem], at: usize, n: usize) -> &[TranscriptItem] {
    let rest = items.get(at..).unwrap_or_default();
    let mut seen = 0usize;
    for (i, item) in rest.iter().enumerate() {
        if starts_exchange(item) {
            if seen == n {
                return &rest[..i];
            }
            seen += 1;
        }
    }
    rest
}

/// The next chunk starting at `from`. It closes once it holds `size`, at the first exchange start
/// within twice that, else at the first call seam that does not leave a prompt without its answer.
/// `None` while the items after `from` have not reached such a point.
pub fn next_chunk(
    items: &[TranscriptItem],
    sizes: &[u64],
    from: usize,
    size: u64,
) -> Option<Chunk> {
    let end = items.len().min(sizes.len());
    let mut tokens = 0u64;
    let mut fallback: Option<Chunk> = None;
    for to in from + 1..end {
        tokens += sizes[to - 1];
        if tokens < size {
            continue;
        }
        if starts_exchange(&items[to]) {
            return Some(Chunk { from, to, tokens });
        }
        let seam = whole_calls_from(items, to) == to && !starts_exchange(&items[to - 1]);
        if seam && fallback.is_none() {
            fallback = Some(Chunk { from, to, tokens });
        }
        if tokens >= size.saturating_mul(2) && fallback.is_some() {
            return fallback;
        }
    }
    None
}

/// Whether a closed chunk is old enough to summarise.
pub fn eligible(items: &[TranscriptItem], chunk: &Chunk) -> bool {
    exchanges_from(items, chunk.to) >= EXCHANGES_AFTER
}

/// What a chunk's record is asked for, in tokens: an eighth of the chunk, between 1k and 4k. A cap,
/// not a target, so no record is sent back for being short.
pub fn chunk_budget(chunk_tokens: u64) -> u64 {
    (chunk_tokens / 8).clamp(1_000, 4_000)
}

/// The most a chunk record may be, in door tokens: the budget and a small allowance. Held on the
/// record that came back, never sent as an output cap: a door counts the thinking in that.
pub fn chunk_record_cap(budget: u64) -> u32 {
    (budget + budget / 2 + 512).min(u32::MAX as u64) as u32
}

/// The re-ask for a record of `tokens`, over its bound.
pub fn too_long(tokens: u64, budget: u64) -> String {
    format!(
        "That record is too long: about {tokens} tokens, where about {budget} were asked for. \
         Write it again now, shorter, under the same headings."
    )
}

fn text_of(item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::User { parts, .. } => parts
            .iter()
            .filter_map(|p| match p {
                UserPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        TranscriptItem::Assistant { text, .. }
        | TranscriptItem::System { text, .. }
        | TranscriptItem::Notice { text, .. } => text.clone(),
        TranscriptItem::ToolResult { payload, .. } => payload.clone(),
        _ => String::new(),
    }
}

fn first_line(item: &TranscriptItem) -> String {
    let text = text_of(item);
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    clip(line.trim(), 80)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// What a call is about, for supersession and for its signature.
fn subject(name: &str, arguments: &str) -> String {
    let args: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    for key in [
        "path",
        "file_path",
        "file",
        "command",
        "pattern",
        "url",
        "query",
    ] {
        if let Some(v) = args.get(key).and_then(|v| v.as_str()) {
            let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
            return format!("{name} {v}");
        }
    }
    format!(
        "{name} {}",
        arguments.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

/// A call's signature: its tool and what it was about, short enough to make the call again.
pub fn signature(name: &str, arguments: &str) -> String {
    let s = subject(name, arguments);
    let rest = s.strip_prefix(name).unwrap_or(&s).trim();
    clip(&format!("`{name}` {rest}"), SIGNATURE_CHARS)
}

/// The signatures of calls in `items[chunk]` whose output a later call replaced: a later call on the
/// same subject (the same file read or edited again, the same command run again). A failure is only
/// ever replaced by a later call on its own subject, never by an unrelated success.
pub fn superseded(items: &[TranscriptItem], chunk: &Chunk) -> Vec<String> {
    let mut later: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for (at, item) in items.iter().enumerate().rev() {
        let TranscriptItem::Assistant { tool_calls, .. } = item else {
            continue;
        };
        for call in tool_calls.iter().rev() {
            let s = subject(&call.name, &call.arguments);
            if (chunk.from..chunk.to).contains(&at) && later.contains(&s) {
                let sig = signature(&call.name, &call.arguments);
                if !out.contains(&sig) {
                    out.push(sig);
                }
            }
            later.push(s);
        }
    }
    out.reverse();
    out
}

/// Every operator message in the chunk, verbatim, within `cap` characters. The oldest are cut
/// first and the cut says where they are.
pub fn operator_said(items: &[TranscriptItem], cap: usize) -> String {
    let said: Vec<String> = items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                ..
            } => Some(text_of(i)),
            _ => None,
        })
        .filter(|t| !t.trim().is_empty())
        .collect();
    let mut kept: Vec<&String> = Vec::new();
    let mut used = 0usize;
    for t in said.iter().rev() {
        if used + t.len() > cap && !kept.is_empty() {
            break;
        }
        used += t.len();
        kept.push(t);
    }
    kept.reverse();
    let cut = said.len() - kept.len();
    let mut out = String::new();
    if cut > 0 {
        out.push_str(&format!(
            "- {cut} earlier operator message(s) of this part are in the `transcript` tool\n"
        ));
    }
    for t in kept {
        let quoted = t.lines().collect::<Vec<_>>().join("\n  ");
        out.push_str(&format!("- {quoted}\n"));
    }
    out.trim_end().to_string()
}

/// The chunk's calls by signature, each once, within `cap` characters, newest kept.
pub fn call_map(items: &[TranscriptItem], cap: usize) -> String {
    let mut sigs: Vec<String> = Vec::new();
    for item in items {
        if let TranscriptItem::Assistant { tool_calls, .. } = item {
            for c in tool_calls {
                let s = signature(&c.name, &c.arguments);
                if !sigs.contains(&s) {
                    sigs.push(s);
                }
            }
        }
    }
    let mut kept: Vec<&String> = Vec::new();
    let mut used = 0usize;
    for s in sigs.iter().rev() {
        if used + s.len() + 3 > cap {
            break;
        }
        used += s.len() + 3;
        kept.push(s);
    }
    kept.reverse();
    let mut out = String::new();
    let cut = sigs.len() - kept.len();
    if cut > 0 {
        out.push_str(&format!(
            "- {cut} earlier call(s) of this part are in the `transcript` tool\n"
        ));
    }
    for s in kept {
        out.push_str(&format!("- {s}\n"));
    }
    out.trim_end().to_string()
}

/// The instruction a chunk summary is asked with, appended after the whole conversation.
pub fn instruction(
    part: u64,
    items: &[TranscriptItem],
    chunk: &Chunk,
    budget: u64,
    superseded: &[String],
) -> String {
    let first = items.get(chunk.from).map(first_line).unwrap_or_default();
    let last = items
        .get(..chunk.to)
        .unwrap_or_default()
        .iter()
        .rev()
        .map(first_line)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let mut out = format!(
        "Write a record of part {part} of this conversation only: the messages from \"{first}\" \
         to \"{last}\" (items {} to {} of this transcript). Messages after that part may tell \
         you what in it mattered; do not report them as its content, and do not write a decision \
         or result from them as settled in this part.\n\nSections, in this order, each kept even \
         when empty:",
        chunk.from + 1,
        chunk.to
    );
    for (heading, ask) in CHUNK_SECTIONS {
        out.push_str(&format!("\n{heading}\n{ask}"));
    }
    out.push_str("\n\nRules:");
    for rule in RULES.iter().take(3) {
        out.push_str(&format!("\n{rule}"));
    }
    out.push_str(
        "\n- A lead that no tool result confirmed goes under Unresolved, never under Established.\
         \n- Do not call tools. Do not write about this record.",
    );
    if !superseded.is_empty() {
        out.push_str(
            "\n\nThese calls of this part were replaced by later ones; spend nothing on their \
             output:",
        );
        for s in superseded {
            out.push_str(&format!("\n- {s}"));
        }
    }
    out.push_str(&format!(
        "\n\nAt most about {budget} tokens; shorter is fine. Answer with the record and nothing \
         else."
    ));
    out
}

/// The chunk record a thinking model wrote in its thought and never answered with. One written
/// section is enough: a part with no decision and no failure leaves those empty.
pub fn record_in_thought(thought: &str) -> Option<String> {
    let sections = CHUNK_SECTIONS.map(|(heading, ask)| Section {
        heading,
        ask: Some(ask),
    });
    crate::compaction::record_in_thought(thought, &sections, &[], 1)
}

/// The line the harness appends to a record that still misses names later turns used after its
/// re-ask: the names, verbatim, so the base carries them.
pub fn patch_line(names: &[String]) -> String {
    format!("Also used later: {}", names.join(", "))
}

/// The frozen segment for one chunk, rendered once: the constant lead, the model's record, then
/// the two parts the harness writes.
pub fn render_segment(part: u64, summary: &str, operator: &str, calls: &str) -> String {
    let mut out = format!(
        "{SEGMENT_LEAD}{part}). The full history is in the `transcript` tool.\n\n{}",
        summary.trim()
    );
    if !operator.is_empty() {
        out.push_str(&format!("\n\n## Operator said\n{operator}"));
    }
    if !calls.is_empty() {
        out.push_str(&format!("\n\n## Calls in this part\n{calls}"));
    }
    out
}

/// The facts item at the head of the tail.
pub fn facts_item(facts: &str) -> TranscriptItem {
    TranscriptItem::System {
        text: format!("{FACTS_ITEM_LEAD}\n\n{facts}"),
        origin: SystemOrigin::Update,
    }
}

/// A frozen segment as the item it is sent as.
pub fn segment_item(rendered: &str) -> TranscriptItem {
    TranscriptItem::System {
        text: rendered.to_string(),
        origin: SystemOrigin::Update,
    }
}

/// What the gate found in one chunk record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    pub fidelity: Fidelity,
    /// Identifiers the chunk held and the exchanges after it used, which the record does not name.
    pub forward_misses: Vec<String>,
    /// Commands written under `## Established` whose last result in the chunk failed.
    pub contradictions: Vec<String>,
    /// Identifiers under `## Established` that only an assistant line ever named: a lead, not a fact.
    pub unconfirmed: usize,
}

impl Verdict {
    pub fn passed(&self) -> bool {
        self.fidelity.passed()
            && self.fidelity.introduced.is_empty()
            && self.forward_misses.is_empty()
            && self.contradictions.is_empty()
    }

    /// Whether a record that failed its second ask is refused rather than kept: only for what would
    /// freeze a wrong fact into the prefix. A gap after the second ask is patched in by the
    /// harness ([`patch_line`]).
    pub fn refuses(&self) -> bool {
        !self.fidelity.introduced.is_empty() || !self.contradictions.is_empty()
    }

    /// The re-ask, naming the gap, or `None` when the record passes.
    pub fn ask_again(&self) -> Option<String> {
        if self.passed() {
            return None;
        }
        let mut said = self
            .fidelity
            .ask_again()
            .unwrap_or_else(|| "That record is not the record this needs.".to_string());
        let names = |v: &[String]| {
            v.iter()
                .take(crate::fidelity::SHOWN)
                .map(|m| format!("`{m}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !self.forward_misses.is_empty() {
            said.push_str(&format!(
                "\n- used later and missing from the record: {}",
                names(&self.forward_misses)
            ));
        }
        if !self.contradictions.is_empty() {
            said.push_str(&format!(
                "\n- written as established, but their last result in this part failed: {}",
                names(&self.contradictions)
            ));
        }
        said.push_str("\nWrite the record again now, under the same headings.");
        Some(said)
    }
}

fn flat(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The text of `## Established` in a record.
fn established(record: &str) -> String {
    let Some(at) = record.find("## Established") else {
        return String::new();
    };
    let body = &record[at + "## Established".len()..];
    let end = body.find("\n## ").unwrap_or(body.len());
    body[..end].to_string()
}

/// A job handle (`j11965`): the facts item at the head of the tail carries live jobs, so the
/// record is not asked for them.
fn is_job_handle(s: &str) -> bool {
    s.len() > 1 && s.starts_with('j') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

/// Whether the record names `needle`. A long one (a command line) counts when its head is there:
/// the call map carries it clipped to [`SIGNATURE_CHARS`], and that head is what makes the call again.
fn covered(hay: &str, needle: &str) -> bool {
    if hay.contains(needle) {
        return true;
    }
    let head: String = needle.chars().take(SIGNATURE_CHARS / 2).collect();
    needle.chars().count() > SIGNATURE_CHARS / 2 && hay.contains(&head)
}

/// What the items used: paths and commands of their calls, and identifiers their model rows spell.
fn used_by(next: &[TranscriptItem]) -> Vec<String> {
    let facts = Facts::of(next);
    let mut out: Vec<String> = facts.files.into_iter().chain(facts.commands).collect();
    for item in next {
        if let TranscriptItem::Assistant {
            text, tool_calls, ..
        } = item
        {
            let mut t = text.clone();
            for c in tool_calls {
                t.push('\n');
                t.push_str(&c.arguments);
            }
            for id in identifiers(&t) {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
    }
    out
}

/// Judge one chunk's record. `items` is the whole transcript the summary was asked over, `held`
/// what else the model read (system prompt, late notes), `record` the segment as it will be sent,
/// and `carried` what the base carries beside it that the harness wrote: it counts as named, and
/// is never read for invented identifiers.
pub fn judge(
    items: &[TranscriptItem],
    chunk: &Chunk,
    held: &str,
    record: &str,
    carried: &str,
) -> Verdict {
    let part = &items[chunk.from..chunk.to];
    let mut facts = Facts::of(part);
    // Anything the model could read is not invented: the rest of the conversation and the prompt.
    for item in items {
        facts.hold_item(item);
    }
    facts.hold(held);
    let both = format!("{record}\n\n{carried}");
    let mut fidelity = facts.measure(&both);
    fidelity.introduced = facts.introduced(record);

    let hay = flat(&both);
    let chunk_text = flat(
        &part
            .iter()
            .map(|i| {
                let mut t = text_of(i);
                if let TranscriptItem::Assistant { tool_calls, .. } = i {
                    for c in tool_calls {
                        t.push('\n');
                        t.push_str(&c.arguments);
                    }
                }
                t
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let next = next_exchanges(items, chunk.to, EXCHANGES_AFTER);
    let forward_misses: Vec<String> = used_by(next)
        .into_iter()
        .filter(|r| {
            let needle = flat(r);
            !needle.is_empty()
                && !is_job_handle(&needle)
                && chunk_text.contains(&needle)
                && !covered(&hay, &needle)
        })
        .collect();

    // The last result of each command run in the chunk.
    let mut last: Vec<(String, bool)> = Vec::new();
    let mut calls: Vec<(String, String)> = Vec::new();
    let mut confirmed = String::new();
    for item in part {
        match item {
            TranscriptItem::Assistant { tool_calls, .. } => {
                for c in tool_calls {
                    if c.name == "bash"
                        && let Ok(args) = serde_json::from_str::<serde_json::Value>(&c.arguments)
                        && let Some(cmd) = args.get("command").and_then(|v| v.as_str())
                    {
                        calls.push((c.id.clone(), cmd.to_string()));
                    }
                    confirmed.push_str(&flat(&c.arguments));
                    confirmed.push('\n');
                }
            }
            TranscriptItem::ToolResult {
                call_id,
                outcome,
                payload,
                ..
            } => {
                confirmed.push_str(&flat(payload));
                confirmed.push('\n');
                if let Some((_, cmd)) = calls.iter().find(|(id, _)| id == call_id) {
                    let failed =
                        matches!(outcome, ToolOutcome::Failed { .. } | ToolOutcome::Timeout);
                    last.retain(|(c, _)| c != cmd);
                    last.push((cmd.clone(), failed));
                }
            }
            _ => {}
        }
    }
    let est = flat(&established(record));
    let contradictions: Vec<String> = last
        .into_iter()
        .filter(|(cmd, failed)| *failed && !flat(cmd).is_empty() && est.contains(&flat(cmd)))
        .map(|(cmd, _)| cmd)
        .collect();
    let unconfirmed = identifiers(&est)
        .into_iter()
        .filter(|id| {
            let id = id.to_lowercase();
            chunk_text.contains(&id) && !confirmed.contains(&id)
        })
        .count();
    Verdict {
        fidelity,
        forward_misses,
        contradictions,
        unconfirmed,
    }
}

#[cfg(test)]
mod tests;
