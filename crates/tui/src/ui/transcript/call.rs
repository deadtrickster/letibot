//! A tool call's card: the verb and subject, how it ended, and its body - drawn by
//! `rano::agent::card` from this head's call state.

use crate::app::*;
use crate::ui::render::{RenderConfig, row_strings};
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

/// The unchanged lines either side of a change the diff is drawn with.
pub(crate) const DIFF_CONTEXT: usize = 3;

/// The rows a folded card spends on a diff: `rano`'s `ToolRow` keeps the first eight rows of the
/// diff it is handed and says how many it left out (`agent/tool_row.rs`), so a head that wants a
/// say in WHICH eight hands it eight already chosen. The permission card folds at
/// [`CARD_DIFF_ROWS`] instead, and by itself.
pub(crate) const SETTLED_DIFF_ROWS: usize = 8;

/// The rows a diff is drawn with when the caller asks for none: the fold takes its eight of
/// these, and sixty is what a head has always handed over.
pub(crate) const DIFF_MAX_ROWS: usize = 60;

/// A file edit's before/after as `rano::agent` takes it: rano's own edit view at `width`.
/// Sanitised before the diff is taken, not after it is rendered, so the two sides the differ
/// compares are the two the reader sees and a `\r` cannot move the cursor inside a row.
pub(crate) fn edit_diff(
    e: &letibot_transcript::ToolEditExcerpt,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
) -> EditDiff {
    edit_diff_rows(e, width, cfg, diff_split, DIFF_MAX_ROWS)
}

/// [`edit_diff`] with the row budget given: the permission card folds the rows itself, so it asks
/// for all of them and says how many it left out.
pub(crate) fn edit_diff_rows(
    e: &letibot_transcript::ToolEditExcerpt,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    max_rows: usize,
) -> EditDiff {
    use letibot_ui::text::without_control_lines;
    let path = without_control_lines(&e.path);
    let before = without_control_lines(&e.before);
    let after = without_control_lines(&e.after);
    let rows = edit_rows(
        &path,
        &before,
        &after,
        e.before_start,
        e.after_start,
        width,
        cfg,
        diff_split,
        max_rows,
    );
    EditDiff {
        path: path.into_owned(),
        rows,
        capped_at: e.truncated.then_some(e.after_lines),
    }
}

/// [`edit_diff_rows`] for a card that folds: the same rows, with the preamble taken off the front
/// when the card's window spends itself on unchanged lines and cuts the change the card exists to
/// show. The operator's 12-29 card is the case: a note edit drew the hunk header and three context
/// lines — one of them a paragraph that wrapped to four rows of its own — and the added text fell
/// under `… +5 diff rows`, the only change row the eight held being an empty `+`.
///
/// The preamble goes and nothing else: every row of it in the window is a row of change pushed out
/// of it, so when the fold cuts the change short the context goes first and the hunk header with it
/// only when the change still does not reach the window. Every row that survives is a row the card
/// drew before, byte for byte. When the card does not fold, when the window already holds all of the
/// change, when there is no preamble to take off, or when the measurement below does not hold, the
/// diff is handed over whole and the card is what it was.
///
/// One consequence, because the seam is the row's own words: it counts the rows of the diff the card
/// was handed, so the preamble the card took off is not in its `+N` — and for the 12-29 note, where
/// the preamble was all the card had besides the change, the eight rows then hold the whole edit and
/// the row stops saying `+N` at all. `/t` still brings the context back.
pub(crate) fn edit_diff_folded(
    e: &letibot_transcript::ToolEditExcerpt,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    max_rows: usize,
    target: &str,
    budget: usize,
) -> EditDiff {
    use letibot_ui::text::without_control_lines;
    let path = without_control_lines(&e.path);
    let before = without_control_lines(&e.before);
    let after = without_control_lines(&e.after);
    let full = edit_rows(
        &path,
        &before,
        &after,
        e.before_start,
        e.after_start,
        width,
        cfg,
        diff_split,
        max_rows,
    );
    let rows = without_preamble(
        &path, &before, &after, e, &full, width, cfg, diff_split, max_rows, target, budget,
    );
    EditDiff {
        rows: rows.unwrap_or(full),
        path: path.into_owned(),
        capped_at: e.truncated.then_some(e.after_lines),
    }
}

/// The folded card's rows with the preamble off the front, or `None` to hand the diff over as drawn.
///
/// The preamble is measured, not assumed: the excerpt's own unchanged head comes off both sides and
/// the same diff is drawn again. Both lists are the name line, a hunk header and the rows from there
/// on, so the two differ by exactly the rows drawn before the first change — the leading context of
/// the first hunk, wrapped as the card draws it — and from there on they are the same rows. Only the
/// words are compared, because only the measurement is taken from the second render: every row the
/// card keeps is the row the first render drew, styles and all. A render that does not line up — a
/// diff that gave up, a `max_rows` cap that cut one of the two, a hunk that opened where the other
/// had none — is left alone: a card that folds the change is a worse card than one that folds the
/// change and its own guess.
#[allow(clippy::too_many_arguments)]
fn without_preamble(
    path: &str,
    before: &str,
    after: &str,
    e: &letibot_transcript::ToolEditExcerpt,
    full: &[rano::render::Line],
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    max_rows: usize,
    target: &str,
    budget: usize,
) -> Option<Vec<rano::render::Line>> {
    // The row the widget drops from the front: the name line, except where the card's own header
    // already names the file (`EditDiff::rows_under`). Every row's place in the window is its place
    // in the list minus this.
    let off = usize::from(rano::agent::text::header_names_the_file(target, path));
    // The whole diff fits the window, so nothing is folded and nothing needs to go.
    if full.len().saturating_sub(off) <= budget {
        return None;
    }
    // The lines both sides hold at the front: the first hunk's leading context, plus anything the
    // excerpt carries before it that no hunk reaches and so nothing draws.
    let lead = before
        .lines()
        .zip(after.lines())
        .take_while(|(a, b)| a == b)
        .count();
    if lead == 0 {
        return None;
    }
    let off_front = |text: &str| text.lines().skip(lead).collect::<Vec<_>>().join("\n");
    let crop = edit_rows(
        path,
        &off_front(before),
        &off_front(after),
        e.before_start + lead,
        e.after_start + lead,
        width,
        cfg,
        diff_split,
        max_rows,
    );
    // Both lists are the name line, a hunk header, and the change onwards; the crop's hunk starts
    // at the change, so what the two differ by is the rows drawn between the header and the first
    // row they share — the leading context, wrapped as the card draws it, preamble and nothing else.
    let preamble = full.len().checked_sub(crop.len())?;
    // The crop is the name line, its own hunk header and the change onwards. No preamble means the
    // first hunk opens on the change and there is nothing to take off; a crop shorter than its own
    // two rows is not this list minus a preamble at all.
    if preamble == 0 || crop.len() < 2 {
        return None;
    }
    let change_at = 2 + preamble;
    if !is_hunk_header(full.get(1)?) || !is_hunk_header(crop.get(1)?) {
        return None;
    }
    if full[change_at..]
        .iter()
        .map(rano::render::Line::plain)
        .ne(crop[2..].iter().map(rano::render::Line::plain))
    {
        return None;
    }
    // Whether anything the card exists to show is under the fold at all, measured the same way from
    // the other end: the excerpt's common tail comes off both sides and the diff is drawn again, so
    // that list is the diff up to and including its last changed row. A card whose window already
    // holds every changed row keeps its context — the preamble buys rows for the change, and a
    // change that is all on the card needs no more of them.
    let tail = before
        .lines()
        .rev()
        .zip(after.lines().rev())
        .take_while(|(a, b)| a == b)
        .count()
        .min(before.lines().count().saturating_sub(1))
        .min(after.lines().count().saturating_sub(1));
    let upto = edit_rows(
        path,
        &off_back(before, tail),
        &off_back(after, tail),
        e.before_start,
        e.after_start,
        width,
        cfg,
        diff_split,
        max_rows,
    );
    if upto.len() < 3 || upto.len() > full.len() {
        return None;
    }
    // The same rows from the top on, hunk headers excepted: cutting the tail rewrites the last
    // header's counts, and a gutter of a different width moves every column, which is what this
    // comparison is here to catch. The two lists start the same way — only the back of the excerpt
    // moved — so they are read from the same row.
    if upto[2..]
        .iter()
        .zip(full[2..].iter())
        .any(|(u, f)| !is_hunk_header(u) && !is_hunk_header(f) && u.plain() != f.plain())
    {
        return None;
    }
    if upto.len() <= change_at {
        // The cut came back before the change: this is not the same diff with its tail off.
        return None;
    }
    if upto.len().saturating_sub(off) <= budget {
        // The window holds the last changed row already. The context costs nothing.
        return None;
    }
    // How much of the change the window holds now, and how much it would hold with the context gone,
    // and with the hunk header gone too. The name line is at the front of the list and the header
    // behind it, so those are the rows — less the one the widget drops — that stand between the top
    // of the window and the change.
    let now = budget.saturating_sub(change_at - off);
    let with_header = budget.saturating_sub(2 - off);
    let without_header = budget.saturating_sub(1 - off);
    if with_header <= now && without_header <= now {
        // Nothing to gain: the card has no rows to give the change either way.
        return None;
    }
    // The context goes first. The hunk header goes after it only on a card with a row or two left
    // for its diff, where keeping it would leave the window no room for the change at all. The name
    // line stays either way: it is the row that says which file this is.
    let kept_with = |give: usize| {
        let mut kept = vec![full[0].clone()];
        if with_header > 0 {
            kept.push(full[1].clone());
        }
        kept.extend_from_slice(&full[change_at - give..]);
        kept
    };
    // The widget keeps the first `budget` rows of this list and cuts there, so a hunk header that
    // lands as the last row of the window hangs: it heads nothing on screen, and the rows it heads
    // are under the fold either way. One row of context goes back, which moves that header down
    // with the rows it belongs to — the lead's `code-80x30`, where the card ended on
    // `@@ -11,10 +11,10 @@` and then the seam. As few rows go back as it takes, and if the change
    // would have to go back with them the trim is worth nothing and is declined.
    let mut kept = kept_with(0);
    let mut give = 0;
    while give < preamble
        && kept.len() > off + budget
        && kept.get(off + budget - 1).is_some_and(is_hunk_header)
    {
        give += 1;
        kept = kept_with(give);
    }
    // Where the first changed row sits once the trim is on: the name line, the hunk header when
    // the card keeps it, and the context rows given back above the change. `change_at` is where it
    // sat in the whole list, which is exactly what the trim moved, so it declines a trim that
    // leaves no room for the change without ever letting one that does.
    let change_row = 1 + usize::from(with_header > 0) + give;
    if budget.saturating_sub(change_row.saturating_sub(off)) == 0 {
        return None;
    }
    Some(kept)
}

/// A `@@ -a,b +c,d @@` line: one faint row, the marker first, in either view.
fn is_hunk_header(l: &rano::render::Line) -> bool {
    l.plain().starts_with("@@")
}

/// The text with its last `n` lines off — the mirror of taking the common head off the front, for
/// the measurement that asks where the last change is drawn.
fn off_back(text: &str, n: usize) -> String {
    let keep = text.lines().count().saturating_sub(n);
    text.lines().take(keep).collect::<Vec<_>>().join("\n")
}

/// One excerpt's diff rows, from the strings the renderer is handed rather than from the excerpt:
/// a folded card draws the same diff with its leading context off both sides, and the two renders
/// have to be one renderer, one config and one cache.
#[allow(clippy::too_many_arguments)]
fn edit_rows(
    path: &str,
    before: &str,
    after: &str,
    before_start: usize,
    after_start: usize,
    width: usize,
    cfg: &RenderConfig,
    diff_split: bool,
    max_rows: usize,
) -> Vec<rano::render::Line> {
    let dcfg = rano::diff::DiffConfig {
        width,
        palette: cfg.palette(),
        // The excerpt already carries ±3 lines of context around the change; re-diffing
        // with the same keeps it intact.
        context: DIFF_CONTEXT,
        line_numbers: true,
        intra_line: false,
        max_rows,
    };
    // Drawn once per input: the diff and its highlighting re-ran on every frame for every card on
    // screen, which is what made a long session scroll slowly.
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (path, before, after, before_start, after_start).hash(&mut h);
        (width, diff_split, max_rows, cfg.color, cfg.light, cfg.exact).hash(&mut h);
        h.finish()
    };
    match diff_cache_get(key) {
        Some(rows) => rows,
        None => {
            let rows = rano::sidediff::render_edit_view(
                path,
                before,
                after,
                before_start,
                after_start,
                &dcfg,
                rano::sidediff::edit_view(diff_split),
            );
            diff_cache_put(key, rows.clone());
            rows
        }
    }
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
/// the same diff, the same fold - its first rows and `… +N diff rows · /t unfolds it`, or all of
/// them when open. A person who wrote the change with a command reads what an edit card says.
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
        // The row's own header names the command, so the diff keeps its name line - that is
        // where the reader learns which file this is.
        let named = if i == 0 { target } else { "" };
        let diff = if fold.is_open() {
            edit_diff(e, width, cfg, diff_split)
        } else {
            edit_diff_folded(
                e,
                width,
                cfg,
                diff_split,
                DIFF_MAX_ROWS,
                named,
                SETTLED_DIFF_ROWS,
            )
        };
        let row = ToolRow {
            target: named.to_string(),
            diff: Some(diff),
            fold: fold.into(),
            ..ToolRow::new("edit", "", Outcome::Ok, Vec::new())
        };
        out.extend(row_strings(&row.lines(width + 2)[1..], cfg.palette()));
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
    let call = ToolCall {
        name: name.clone(),
        call_id: c.call_id.clone(),
        // An edit card names its file, and a note's target is its stem and its text.
        target: match edits.first() {
            Some(e) if name != c.name => e.path.clone(),
            _ => c.target.clone(),
        },
        state,
        // The before/after view, only for the verbs that draw one: the card indents its
        // body by two and the turn block steps the card in by the activity indent after
        // it has rendered, so the panels are built for the width the row will have.
        diff: edits
            .first()
            .filter(|_| verb.is_an_edit())
            .map(|e| edit_diff(e, ToolCall::diff_width(cfg.width), cfg, diff_split)),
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
