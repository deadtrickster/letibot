//! A tool call's card: the verb and subject, how it ended, and its body - drawn by
//! `rano::agent::card` from this head's call state.

use super::diff_budget::{CARD_ROWS, Hidden};
use crate::app::*;
use crate::ui::render::{RenderConfig, row, row_strings};
use letibot_sessionlog::view::CallState;
use rano::agent::card::{
    Budget, CallState as Live, CardConfig, DisplayMode, EditDiff, RawCall, ToolCall, Verb,
};
use rano::agent::decision::{Advice, SettledDecision, Verdict};
use rano::agent::outcome::Outcome;
use rano::agent::tool_row::ToolRow;
#[cfg(test)]
use rano::style::Role;

/// The subject helpers the rows share with rano's widgets - one copy of each rule, rano's  -
/// named here for the tests that pin them.
#[cfg(test)]
pub(crate) use rano::agent::text::{ellipsise_left, header_names_the_file, shorten_subject};

/// The one mapping from engine types to display types. The display side deliberately does
/// not depend on `letibot-transcript`, so the cost of reconciling the two vocabularies lands
/// here, once, rather than in every rendering primitive.
pub(crate) fn display_outcome(o: &letibot_transcript::ToolOutcome) -> Outcome {
    use letibot_transcript::ToolOutcome as O;
    match o {
        O::Ok => Outcome::Ok,
        // Abstention is not a flavour of success, and `card::Outcome`
        // keeps the distinction for exactly that reason.
        O::Abstained { reason } => Outcome::Abstained(reason.clone()),
        O::Failed { reason } => Outcome::Failed(reason.clone()),
        O::Denied { req_id } => Outcome::Denied(format!("the call was denied ({req_id})")),
        // Lossless: folding these into `Failed` with a sentence made the word change as a row
        // landed. The card owns the word, the head owns what it says about it.
        O::Timeout => Outcome::Timeout,
        O::NotRun { why } => Outcome::NotRun(why.clone()),
        // Not `Failed` (a retry offered for a command still working), not `Ok` (that reads as
        // a finish). The handle and how long it ran; the body under it already says how to read it.
        O::Backgrounded {
            handle, ran_for_ms, ..
        } => Outcome::Backgrounded(match ran_for_ms {
            0 => format!("as `{handle}`"),
            ms => format!("as `{handle}` after {:.1}s", *ms as f64 / 1000.0),
        }),
    }
}

/// How a call ended, in one word, the head's only spelling of it. See [`Outcome::word`].
pub(crate) fn outcome_word(o: &letibot_transcript::ToolOutcome) -> &'static str {
    display_outcome(o).word()
}

/// The register a settled call's row is drawn in: through [`display_outcome`] and then the
/// display side's own [`Outcome::row_role`], so there is ONE outcome-to-register mapping and
/// this row cannot disagree with the card the live call was drawn as.
#[cfg(test)]
pub(crate) fn outcome_role(o: &letibot_transcript::ToolOutcome) -> Role {
    // The one local decision above (`ok` faint) is rano's `row_role` now, beside the mapping
    // it is layered on, so the live card and the settled row read it from one place.
    display_outcome(o).row_role()
}

/// The name of the call the model is writing, read off the markup as it streams: a JSON function
/// call opens with it, so the status row can say WHICH call is being written rather than only that
/// one is. Bounded by the first quoted string after `"name"`, and `None` until that much has
/// arrived - a half-received name is not a name.
pub(crate) fn written_name(raw: &str) -> Option<&str> {
    let rest = raw.split_once("\"name\"")?.1.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let name = &rest[..rest.find('"')?];
    (!name.is_empty() && !name.contains('\\')).then_some(name)
}

/// The call the model is writing right now - "writing tool call `read` · 412 chars" - as a segment
/// of the STATUS ROW and never a row of the transcript: its markup grows by the token and goes away
/// at the proposal, and a row cannot reserve a height for that.
pub(crate) fn writing_call_words(app: &App) -> Option<String> {
    // Busy as well as writing: the segment rides the row's own turn line, and an idle row (waiting on
    // a job, a restore) is not the turn's - a `writing tool call` under it would name work nobody is
    // doing.
    let t = app
        .turn
        .as_ref()
        .filter(|t| t.writing_call && app.turn_busy())?;
    let chars = t.raw_call.chars().count();
    // The name is the markup's own, once the markup has it: without it the segment says only that a
    // call is being written, which is worth saying on a round whose markup opens with its arguments.
    Some(match named_call(&t.raw_call) {
        Some(name) => format!("writing tool call `{name}` · {chars} chars"),
        None => format!("writing a tool call · {chars} chars"),
    })
}

/// The name a call's markup names, in either of the two shapes a model writes one: qwen's
/// `<function=NAME>` or the JSON `"name": "NAME"` [`written_name`] reads. `None` while the markup is
/// still arriving, and the model's own text is stripped and cut short before it reaches the row.
fn named_call(raw: &str) -> Option<String> {
    const LONGEST: usize = 32;
    let cut = |name: &str| {
        let name: String = name
            .chars()
            .filter(|c| !c.is_control() && *c != '`')
            .take(LONGEST)
            .collect();
        (!name.is_empty()).then_some(name)
    };
    if let Some(at) = raw.find("<function=") {
        let rest = &raw[at + "<function=".len()..];
        if let Some(end) = rest.find(|c: char| c == '>' || c.is_whitespace())
            && let Some(name) = cut(&rest[..end])
        {
            return Some(name);
        }
    }
    cut(written_name(raw)?)
}

/// The raw, unparsed text of a tool call, behind `ctrl-x`. Fenced and faint because it is
/// evidence rather than the assistant speaking, and sanitised at the draw, this being the only
/// place it is drawn.
pub(crate) fn raw_call_lines(cfg: &RenderConfig, raw: &str) -> Vec<String> {
    row_strings(
        &RawCall {
            raw: raw.to_string(),
        }
        .lines(cfg.width),
        cfg.palette(),
    )
}

/// A file edit's before/after as `rano::agent` takes it: rano's own edit view at `width`, with
/// the row budget given. Sanitised before the diff is taken, not after it is rendered, so the two
/// sides the differ compares are the two the reader sees and a `\r` cannot move the cursor inside
/// a row. Every surface folds its own diff with [`edit_diff_folded`]; `max_rows` is what rano
/// cuts at, and a card that measures its rows asks for all of them.
pub(crate) fn edit_diff_rows(
    e: &letibot_transcript::ToolEditExcerpt,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    max_rows: usize,
) -> EditDiff {
    use letibot_ui::text::without_control_lines;
    let dcfg = rano::diff::DiffConfig {
        width,
        palette: cfg.palette(),
        // The excerpt already carries ±3 lines of context around the change; re-diffing
        // with the same keeps it intact.
        context: super::diff_budget::DIFF_CONTEXT,
        line_numbers: true,
        intra_line: false,
        max_rows,
    };
    let path = without_control_lines(&e.path);
    let before = without_control_lines(&e.before);
    let after = without_control_lines(&e.after);
    // Drawn once per input: the diff and its highlighting re-ran on every frame for every card on
    // screen, which is what made a long session scroll slowly.
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&path, &before, &after, e.before_start, e.after_start).hash(&mut h);
        (width, diff_split, max_rows, cfg.color, cfg.light, cfg.exact).hash(&mut h);
        h.finish()
    };
    let rows = match diff_cache_get(key) {
        Some(rows) => rows,
        None => {
            let rows = rano::sidediff::render_edit_view(
                &path,
                &before,
                &after,
                e.before_start,
                e.after_start,
                &dcfg,
                rano::sidediff::edit_view(diff_split),
            );
            diff_cache_put(key, rows.clone());
            rows
        }
    };
    EditDiff {
        path: path.into_owned(),
        rows,
        capped_at: e.truncated.then_some(e.after_lines),
    }
}

/// The rows rano cuts an open transcript card's diff at - the number a row has always asked for,
/// kept because a transcript row has a pane to be short of and a permission card does not.
pub(crate) const OPEN_DIFF_ROWS: usize = 60;

/// [`edit_diff_rows`] folded to the rows a card has: the rows it draws and what the fold left out.
///
/// Only a folded card calls this. An open one draws every row the renderer gave it and shows no
/// seam, so it calls [`edit_diff_rows`] with its own budget - [`OPEN_DIFF_ROWS`] for a transcript
/// row, `usize::MAX` for a permission card, which is laid out whole.
///
/// `target` is the header the row is drawn with: `EditDiff::rows_under` drops the diff's own name
/// line when that header already names the file, and adds a line when the excerpt was capped.
/// Both take a row of the budget, so the fold has to know about them before it decides what fits.
/// The rows handed over never exceed `budget`, which is what keeps rano's own row fold from
/// running a second time over the head's choice.
pub(crate) fn edit_diff_folded(
    e: &letibot_transcript::ToolEditExcerpt,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    target: &str,
    budget: usize,
) -> (EditDiff, Option<Hidden>) {
    // Every row, because the head has to see the whole diff to choose the rows it draws: a list
    // rano had already cut cannot be measured, and its `… N more diff lines not shown` line is not
    // a line of the excerpt.
    let mut diff = edit_diff_rows(e, width, cfg, diff_split, usize::MAX);
    let taken = usize::from(!rano::agent::text::header_names_the_file(
        target, &diff.path,
    )) + usize::from(diff.capped_at.is_some());
    let room = budget.saturating_sub(taken);
    if let Some((rows, hidden)) =
        super::diff_budget::budget_rows(e, &diff.rows, width, diff_split, room)
    {
        diff.rows = rows;
        let hid = (hidden.changed + hidden.context > 0).then_some(hidden);
        return (diff, hid);
    }
    (diff, None)
}

/// Edit diffs already drawn, by a hash of everything that shapes them. Bounded, oldest out first.
static DIFFS: std::sync::Mutex<Vec<(u64, Vec<rano::render::Line>)>> =
    std::sync::Mutex::new(Vec::new());
const DIFFS_KEEP: usize = 256;

fn diff_cache_get(key: u64) -> Option<Vec<rano::render::Line>> {
    let cache = DIFFS.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, rows)| rows.clone())
}

fn diff_cache_put(key: u64, rows: Vec<rano::render::Line>) {
    let mut cache = DIFFS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= DIFFS_KEEP {
        cache.remove(0);
    }
    cache.push((key, rows));
}

/// The tool a row is drawn as: `notes` drawn as the `edit` (or `write`) it is when it hands
/// back a change of its own. `rano` reads the verb from the name, so the plain name drew a
/// `Ran` row that named the file three times and hid the diff.
pub(crate) fn drawn_as<'a>(
    name: &'a str,
    edit: Option<&letibot_transcript::ToolEditExcerpt>,
) -> &'a str {
    match edit {
        Some(e) if name == "notes" && e.created => "write",
        Some(_) if name == "notes" => "edit",
        _ => name,
    }
}

/// The word a row wears when nothing else words the id. `rano` maps its seven verbs and leaves
/// every other name as it is, which is right for `notes` and wrong for `mcp__github__create_issue`:
/// a mounted MCP name is not a phrase, so the shared table words it from the tool's own half.
/// A single-word id keeps the raw word a person greps for unless a table names it.
pub(crate) fn labelled(name: &str) -> String {
    if !matches!(Verb::of(name), Verb::Other(_)) {
        return name.to_string();
    }
    use letibot_transcript::tool_labels::{known_label, mcp_parts, tool_label};
    match mcp_parts(name) {
        Some(_) => tool_label(name),
        None => known_label(name).map(str::to_string),
    }
    .unwrap_or_else(|| name.to_string())
}

/// The name a row is drawn as: this head's own rewording when it has one, the label table's words
/// otherwise. Owned because the table builds its words rather than borrowing them.
pub(crate) fn drawn_word(name: &str, edit: Option<&letibot_transcript::ToolEditExcerpt>) -> String {
    let drawn = drawn_as(name, edit);
    if drawn != name {
        return drawn.to_string();
    }
    labelled(name)
}

/// The word a `write` that changed nothing wears: `Wrote` over a file nobody touched is a claim
/// the call did not make, and `Unchanged` is what happened.
pub(crate) const UNCHANGED: &str = "Unchanged";

/// A write that changed nothing: an `ok` writer carrying no excerpt. The tool pushes one for every
/// write it makes (`Invocation::edits` says so), so no excerpt on an `ok` write is the no-op, and a
/// no-op is not the verb `Wrote`.
pub(crate) fn unchanged_write(
    name: &str,
    edits: &[letibot_transcript::ToolEditExcerpt],
    outcome: &letibot_transcript::ToolOutcome,
) -> bool {
    name == "write" && edits.is_empty() && matches!(outcome, letibot_transcript::ToolOutcome::Ok)
}

/// The size of an edit's CHANGE, as its row's header counts it: a file the call created is its
/// whole length, and an edit is `+added −removed`, the two sides the excerpt holds minus the
/// context it carries on both. rano counts the row's PAYLOAD lines, and a write's payload is one
/// line of prose however long the file - `Wrote test_calc.py · 1 line` for a 28-line file, the
/// 12-24 sweep's tui-05 - so the clause is rewritten on the drawn row, where `/t unfolds it`
/// already is.
pub(crate) fn change_words(e: &letibot_transcript::ToolEditExcerpt) -> String {
    use letibot_ui::text::without_control_lines;
    if e.created || e.before.is_empty() {
        return format!(
            "{} line{}",
            e.after_lines,
            if e.after_lines == 1 { "" } else { "s" }
        );
    }
    let before_text = without_control_lines(&e.before);
    let after_text = without_control_lines(&e.after);
    let before: Vec<&str> = before_text.lines().collect();
    let after: Vec<&str> = after_text.lines().collect();
    // The excerpt is the change with context on both sides: what the two hold in common at the
    // front and at the back is that context, and the middle is the change.
    let common_front = before
        .iter()
        .zip(after.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let common_back = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
        .min(before.len().saturating_sub(common_front))
        .min(after.len().saturating_sub(common_front));
    let removed = before.len() - common_front - common_back;
    let added = after.len() - common_front - common_back;
    let one = |n: usize| if n == 1 { "line" } else { "lines" };
    match (added, removed) {
        (0, 0) => format!("{} {}", e.after_lines, one(e.after_lines)),
        (a, 0) => format!("+{a} {}", one(a)),
        (0, r) => format!("−{r} {}", one(r)),
        (a, r) => format!("+{a} −{r} lines"),
    }
}

/// What drawing a set of excerpts needs. A struct because the rules are seven facts and a signature
/// nobody can read, and because the provenance differs between the two callers: a command's sweep and
/// a job's.
pub(crate) struct DiffRows<'a> {
    /// The display target the row's header names, so the first file's own name line is dropped when
    /// the header already says it.
    pub(crate) target: &'a str,
    pub(crate) width: usize,
    pub(crate) cfg: &'a RenderConfig,
    pub(crate) diff_split: bool,
    pub(crate) fold: Fold,
    /// The edit verb already drew the first file (see the function's note).
    pub(crate) under_a_panel: bool,
}

/// The rows a change detected after a command draws; rano draws an [`EditDiff`] only for an edit
/// verb, the `under_a_panel` case, so each file is drawn here by the row an `edit` is drawn by:
/// the same diff, the same fold - the change's first rows and `… +3 changed lines · 2 context`,
/// or all of them when open. A person who wrote the change with a command reads what an edit
/// card says.
pub(crate) fn detected_diff_rows(
    edits: &[letibot_transcript::ToolEditExcerpt],
    d: DiffRows<'_>,
) -> Vec<String> {
    let DiffRows {
        target,
        width,
        cfg,
        diff_split,
        fold,
        under_a_panel,
    } = d;
    let mut out: Vec<String> = Vec::new();
    if edits.is_empty() {
        return out;
    }
    for (i, e) in edits.iter().enumerate() {
        // The panel already carries the first file when an edit verb drew it.
        if under_a_panel && i == 0 {
            continue;
        }
        // One file's block, drawn through the widget an edit call is drawn by so the two cannot
        // drift: the header is the row's own, and only the diff under it is this file's.
        let row_target = if i == 0 {
            target.to_string()
        } else {
            String::new()
        };
        let (diff, hidden) = if fold.is_open() {
            (
                edit_diff_rows(e, width, cfg, diff_split, OPEN_DIFF_ROWS),
                None,
            )
        } else {
            edit_diff_folded(e, width, cfg, diff_split, &row_target, CARD_ROWS)
        };
        // The fold's seam, at the indent the rows above it carry: rano gives its own seam those
        // two columns in its literal, and this one is written outside the widget. Read it here,
        // before `row` is the widget below and not the row-writer.
        let seam = hidden.map(|h| row(&h.seam_row(2, width + 2, "/t"), cfg.palette()));
        let row = ToolRow {
            // The row's own header names the command, so the diff keeps its name line - that is
            // where the reader learns which file this is.
            target: row_target,
            diff: Some(diff),
            fold: fold.into(),
            ..ToolRow::new("edit", "", Outcome::Ok, Vec::new())
        };
        out.extend(row_strings(&row.lines(width + 2)[1..], cfg.palette()));
        out.extend(seam);
    }
    out
}

/// A settled decision, in rano's words - who decided, how, and the two reasons a decision
/// carries (the decider's basis, and the guard model's advice when one was asked).
pub(crate) fn settled_decision(d: &letibot_sessionlog::view::SettledDecision) -> SettledDecision {
    use letibot_sessionlog::event::DecisionOutcome as O;
    SettledDecision {
        verdict: match &d.outcome {
            O::Selected { option_id } => Verdict::of_option(option_id),
            O::Cancelled => Verdict::Cancelled,
            O::TimedOut => Verdict::NotAnswered,
        },
        by_kind: d.by.kind.clone(),
        by_identity: d.by.identity.clone(),
        summary: d.summary.clone(),
        basis: d.basis.clone(),
        advice: d.advice.as_ref().map(model_advice),
    }
}

/// What the guard model said, in rano's words: whether it was consulted at all (an
/// unconsulted verdict is nobody speaking), who, how fast, what it would do and why, what it
/// cited, and the non-answer it gave when it gave one.
pub(crate) fn model_advice(a: &letibot_sessionlog::event::ModelAdvice) -> Advice {
    Advice {
        consulted: a.consulted,
        by: a.by.clone(),
        latency_ms: a.latency_ms,
        would: a.would.clone(),
        basis: a.basis.clone(),
        cites: a.cites.clone(),
        unsure: a.unsure.clone(),
    }
}

/// One live tool call, as a card: how long it has been running, what it last said, and what
/// happened to the rest of a spill. The body is empty while a call is in flight, because a
/// finished call carries digests and the payload arrives only through the transcript.
pub(crate) fn call_card(
    c: &CallRow,
    cfg: &RenderConfig,
    now_ms: u64,
    fold: Fold,
    diff_split: bool,
) -> Vec<String> {
    let mut edits: &[letibot_transcript::ToolEditExcerpt] = &[];
    let state = match &c.state {
        CallState::Proposed => Live::Proposed {
            note: c.note.clone(),
        },
        CallState::Running => {
            // The clock the caller chose, and the anchor that goes with it: subtracting
            // `started_ms` from the head's clock would mix the two frames and report a smaller
            // number, which reads like progress.
            let from = if c.started_at > 0 {
                c.started_at
            } else {
                c.started_ms
            };
            Live::Running {
                // No anchor at all (a replay before the clock is set) shows zero, not the epoch.
                elapsed_ms: if from == 0 {
                    0
                } else {
                    now_ms.saturating_sub(from)
                },
                note: c.note.clone(),
            }
        }
        CallState::Finished {
            outcome,
            inline_bytes,
            full_bytes,
            spill,
            edits: e,
            ..
        } => {
            edits = e;
            Live::Finished {
                outcome: display_outcome(outcome),
                // A snapshot has no timestamps, and `0.0s` is a measurement that was never
                // taken rendered as one that was.
                elapsed_ms: (c.started_ms != 0 && c.ended_ms != 0)
                    .then(|| c.ended_ms.saturating_sub(c.started_ms)),
                inline_bytes: *inline_bytes,
                full_bytes: *full_bytes,
                spill: spill.clone(),
            }
        }
    };
    // `ToolCallProposed` carries a bounded display target beside the digest - the
    // path, the pattern, the command line - so a call that is still running says `Running
    // "cargo test --workspace"` rather than `Running bash`. Empty is rendered as nothing.
    // A finished write with no excerpt touched no file, and the card says so rather than `Wrote`.
    let nothing_written = matches!(
        &c.state,
        CallState::Finished { outcome, edits, .. } if unchanged_write(&c.name, edits, outcome)
    );
    let name = if nothing_written {
        UNCHANGED.to_string()
    } else {
        drawn_word(&c.name, edits.first())
    };
    let verb = rano::agent::card::Verb::of(&name);
    // An edit card names its file, and a note's target is its stem and its text.
    let card_target = match edits.first() {
        Some(e) if name != c.name => e.path.clone(),
        _ => c.target.clone(),
    };
    // The diff and, when the fold had to cut it, the seam that says what is under the cut. Open,
    // it is every row the renderer gave the row, wrapped as it wrapped them.
    let (card_diff, card_folded) = match edits.first().filter(|_| verb.is_an_edit()) {
        Some(e) if fold.is_open() => (
            Some(edit_diff_rows(
                e,
                ToolCall::diff_width(cfg.width),
                cfg,
                diff_split,
                OPEN_DIFF_ROWS,
            )),
            None,
        ),
        Some(e) => {
            let (d, h) = edit_diff_folded(
                e,
                ToolCall::diff_width(cfg.width),
                cfg,
                diff_split,
                &card_target,
                CARD_ROWS,
            );
            (Some(d), h)
        }
        None => (None, None),
    };
    let call = ToolCall {
        name: name.clone(),
        call_id: c.call_id.clone(),
        target: card_target.clone(),
        state,
        // The before/after view, only for the verbs that draw one: the card indents its
        // body by two and the turn block steps the card in by the activity indent after
        // it has rendered, so the panels are built for the width the row will have.
        diff: card_diff,
        decision: c.decision.as_ref().map(settled_decision),
        fold: fold.into(),
    };
    // A call the daemon has not started is not running, and rano's `Proposed` phase still
    // spells the verb in the running tense (`Running bash`). The header names the tool itself
    // until the call starts, and the tail says what it waits behind.
    let lines = if matches!(c.state, CallState::Proposed) {
        let mut card = call.card(cfg.width);
        card.verb = Verb::Other(name.clone());
        card.render(&CardConfig {
            width: cfg.width,
            mode: match call.fold {
                rano::agent::Fold::Open => DisplayMode::Expanded,
                rano::agent::Fold::Folded => DisplayMode::Truncated,
            },
            budget: Budget::for_verb(&card.verb),
            show_id: false,
        })
    } else {
        call.lines(cfg.width)
    };
    let mut out = row_strings(&lines, cfg.palette());
    // The seam this card's own diff folded at, right under it - and only where the card drew the
    // diff at all: `Card::card` gives a proposed call no body, and a seam over nothing is a lie.
    if let Some(h) = card_folded.filter(|_| matches!(c.state, CallState::Finished { .. })) {
        out.push(row(&h.seam_row(2, cfg.width, "/t"), cfg.palette()));
    }
    // The same panel the settled row draws, for the same reason: a diff that appeared only
    // when the card settled would flicker one frame with the change and one without.
    if !edits.is_empty() {
        out.extend(detected_diff_rows(
            edits,
            DiffRows {
                target: &c.target,
                width: ToolCall::diff_width(cfg.width),
                cfg,
                diff_split,
                fold,
                under_a_panel: verb.is_an_edit(),
            },
        ));
    }
    out
}

/// Why it ended that way, when there is a why. Through [`display_outcome`] and then the card,
/// so this row's reason and the live card's are one string for one call rather than two
/// spellings that disagree.
#[cfg(test)]
pub(crate) fn outcome_why(o: &letibot_transcript::ToolOutcome) -> Option<String> {
    display_outcome(o).reason().map(str::to_string)
}

/// A path with `$HOME` written as `~`. Twelve columns of an eighty-column header
/// spent on `/home/dead` is twelve columns not spent on the session's name.
pub(crate) fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::written_name;

    /// The name the status row puts beside the call being written is read off the markup as it
    /// streams, and a half-received one is not a name.
    #[test]
    fn the_name_in_the_markup_is_read_only_once_it_is_whole() {
        assert_eq!(written_name("{\"name\": \"read\""), Some("read"));
        assert_eq!(written_name("{\"name\":\"bash\"}"), Some("bash"));
        assert_eq!(written_name("{\"name\": \"re"), None, "half a name");
        assert_eq!(
            written_name("{\"path\": \"/etc/hosts\"}"),
            None,
            "no name yet"
        );
        assert_eq!(written_name("{\"name\": 3}"), None, "not a string");
        assert_eq!(written_name(""), None);
    }
}
