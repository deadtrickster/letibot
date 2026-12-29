//! One row of the conversation, drawn: `item_lines` turns a transcript item into its
//! lines, under the visibility, folds and budgets the frame was asked for.

use crate::app::*;
use crate::ui::render::{RenderConfig, visible_width};
use crate::ui::*;
use letibot_sessionlog::view::SnapshotItem;
use letibot_transcript::TranscriptItem;
use rano::agent::card;
use rano::agent::text::shorten_subject;

/// A `card::CardConfig` from this head's own config. One place, so the width and the fold
/// cannot drift between the live pane and the transcript (the palette is applied where the
/// lines become rows).
pub(crate) fn card_cfg(cfg: &RenderConfig, fold: Fold) -> card::CardConfig {
    card::CardConfig {
        width: cfg.width,
        mode: match fold {
            Fold::Open => card::DisplayMode::Expanded,
            Fold::Folded => card::DisplayMode::Truncated,
        },
        budget: card::Budget::GENERIC,
        show_id: false,
    }
}

/// The columns everything the model does is set in, under everything anybody says. The question
/// and the answer sit at the body's column; thinking and acting are indented one step under them,
/// as how the answer was arrived at. Two columns match the reasoning rail; none below 60 wide.
pub(crate) fn activity_indent(w: usize) -> usize {
    if w >= 60 {
        card::REASONING_RAIL_WIDTH
    } else {
        0
    }
}

/// Set `lines` one step in. Empty rows stay empty: trailing spaces on a blank
/// line are invisible until something copies them.
pub(crate) fn step_in(lines: Vec<String>, n: usize) -> Vec<String> {
    if n == 0 {
        return lines;
    }
    let pad = " ".repeat(n);
    lines
        .into_iter()
        .map(|l| if l.is_empty() { l } else { format!("{pad}{l}") })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowClass {
    /// Somebody said something: the operator's question, the model's answer.
    Speech,
    /// The model working: reasoning, and tool calls.
    Activity,
    /// A run's fold marker: the thinking row that stands for the rows a fold hides.
    Marker,
    /// Anything else - a system row, a segment mark, an announcement with no
    /// body yet.
    Other,
}

/// Whether a blank row stands between a row of `prev` and a row of `next`: a fold marker (the
/// thinking row) always takes one on each side, whatever touches it; otherwise air belongs where
/// the kind changes, never between two activity rows.
pub(crate) fn gap_before(prev: Option<RowClass>, next: RowClass) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    prev == RowClass::Marker
        || next == RowClass::Marker
        || !(prev == RowClass::Activity && next == RowClass::Activity)
}

/// Rows an open payload window leaves for everything else on the screen: the header, the row's own
/// heading, the composer and its rows. Generous rather than exact - a window a line short of the
/// screen is read whole; one a line too tall has lost its first line.
pub(crate) const WINDOW_CHROME: usize = 10;

pub(crate) struct ItemCtx<'a> {
    pub(crate) cfg: &'a RenderConfig,
    pub(crate) think: Fold,
    pub(crate) tools: Fold,
    pub(crate) raw: bool,
    /// Display targets for this row's round, keyed by call id.
    pub(crate) targets: &'a std::collections::HashMap<String, String>,
    /// The command this row's bash call ran (`tool_result::command_run`), which alone decides
    /// whether its output is drawn as code. `None` draws it plain.
    pub(crate) command: Option<&'a str>,
    /// The take-up's word when this row is an offer the model took (`offer_card::mark_at`).
    pub(crate) offer_mark: Option<&'static str>,
    /// The rows this row's call asked for, when the call did not succeed and its arguments carried
    /// a list of them. Read off the round's assistant row by `tool_result::rows_asked`, because a
    /// result row says how a call ended and never what was written into it. Empty for every
    /// row that has nothing to show.
    pub(crate) asked: &'a [String],
    /// The whole of this row's call, when the call carried prose its header could not show - a
    /// child's brief, a message sent to a child. Read off the round's assistant row by
    /// `tool_result::call_brief`; the row draws the clause that says the words exist, and
    /// `App::brief_rows_in` claims that clause's row for the click and `alt-t`. `None` for every call
    /// whose argument the row shows whole.
    pub(crate) call_brief: Option<&'a crate::ui::transcript::tool_result::CallBrief>,
    /// Call ids in this round that already have a settled result row below.
    /// Their card is that row; the assistant row does not draw them again.
    pub(crate) answered: &'a std::collections::HashSet<String>,
    /// The children this head has watched, for the one fact a completion notice cannot say
    /// for itself: what a child was asked. Looked up by handle - see [`subagent_asked`], which
    /// the subagents pane and the notice share so the two cannot describe one child differently.
    pub(crate) subagents: &'a [SubagentState],
    /// What this head holds of each ended job's output, by handle - the second line of a
    /// completion notice's compact form (see `job_card`). Asked for by the window that draws the
    /// notice, so a row drawn before the answer lands says what the notice itself knows.
    pub(crate) job_tails:
        &'a std::collections::HashMap<String, crate::ui::transcript::job_card::JobTail>,
    /// This row belongs to the turn the live pane is still drawing, so the pane
    /// below owns whatever has not settled and this row draws none of it.
    pub(crate) drawn_live: bool,
    /// How long this row's call took, when this head watched it run.
    pub(crate) elapsed_ms: Option<u64>,
    /// Both sides of every file this row's call changed, when this head watched
    /// it run. See `App::call_edits`.
    pub(crate) edits: &'a [letibot_sessionlog::event::ToolEdit],
    /// What a settled JOB changed while it ran, by handle: a completion row draws them under the
    /// notice. See `App::job_edits`.
    pub(crate) job_edits:
        &'a std::collections::BTreeMap<String, Vec<letibot_sessionlog::event::ToolEdit>>,
    /// The settled decision this row's call was gated by, when there was one.
    /// See `App::call_decisions`.
    pub(crate) decision: Option<&'a letibot_sessionlog::view::SettledDecision>,
    /// The session's workspace, which a citation's path is relative to - read to tell whether
    /// the cited lines still say what they said. Empty where there is no file to compare with.
    pub(crate) workspace: &'a str,
    /// The echo this head bound to this row, when the row is a `user` row whose body has not
    /// arrived. Drawn in the row's place, which is what puts the prompt above the reply it caused
    /// instead of below it, tagged `queued`. See `App::bound_prompts`.
    pub(crate) bound: Option<&'a str>,
    /// Which mark a bound echo carries - `queued` or `unconfirmed`. On the context and not derived
    /// from `bound`: the same words are `queued` when a row is expected and `unconfirmed` when a
    /// snapshot already replaced the transcript without it, and only `App` knows which.
    pub(crate) echo_mark: &'a str,
    /// Which set of switches this row is drawn for. On the context because `item_lines` is a free
    /// function and the walk holds the app apart. A SET and not a rung: `keeps` is the ladder's
    /// answer with the edit card's exception, so the renderer and the run finder cannot disagree.
    pub(crate) vis: Visibility,
    /// The operator's diff-view choice (`/config`); the width decides the rest.
    pub(crate) diff_split: bool,
    /// How far into a row's payload the reader has paged, and which row that is. A pair because
    /// several payloads can be open on one screen and a bare offset would page them all together;
    /// keyed on the ITEM id, which is what `item_lines` holds - the call id leaves it closed.
    pub(crate) payload_view: Option<(&'a str, usize)>,
    /// Where the draw records the open window's furthest full page (see `App::payload_max`).
    pub(crate) payload_max: Option<&'a std::cell::Cell<usize>>,
    /// The most rows an open payload window may take: the screen's, less the chrome. A fixed
    /// forty-row budget put the top of a long result above a shorter terminal, unreachable while
    /// the window held the keys. `usize::MAX` where there is no screen to fit.
    pub(crate) window_rows: usize,
    /// The one row `ctrl-v` can act on, or `None` when no result is long enough to have a rest.
    /// There is no cursor in this head, so exactly one row can be addressed - the newest long
    /// result - and every other row's seam names `/t`, the verb that does reach an older payload.
    pub(crate) payload_newest: Option<&'a str>,
    /// The row drawn just before this one, when it is the session's question to a person (`asked:`,
    /// `asked_card`) - what an operator's row right under it answers. `None` everywhere else.
    pub(crate) replied_to: Option<&'a str>,
    /// A row announced WITHOUT its body, by item id: the tool whose call it answers and how many
    /// bytes are still on their way. See `App::pending_rows`.
    pub(crate) pending: &'a std::collections::HashMap<String, PendingRow>,
    /// The cards layer for this row: asked once per row id, and the readers where it answers nothing.
    /// On the context for the reason every other per-row reading is - `item_lines` is a free
    /// function, and the walk that holds the head apart is the only place a `Host` can be borrowed.
    pub(crate) cards: &'a Cards<'a>,
    /// The documents in the conversation: which page each is on, the pages rendered so far, and where
    /// the last draw put each card. The draw READS the cards and RECORDS the geometry, which is why
    /// the record is a `RefCell` - the same bargain `payload_max` makes with a `Cell`.
    pub(crate) pdf: &'a crate::app::pdf::PdfCards,
    /// The markdown documents in the conversation, and where the last draw put each card: the row's
    /// payload is the document, so there is nothing to hold but the geometry a click reads.
    pub(crate) preview: &'a crate::app::preview::Previews,
    /// The mermaid cards in the conversation: which fences have a picture, and where the last draw
    /// put each card. See `app::mermaid`.
    pub(crate) mermaid: &'a crate::app::mermaid::MermaidCards,
    /// The proposal cards: their later versions, the focused one, and where each was drawn.
    pub(crate) proposals: &'a crate::app::proposal::ProposalCards,
    /// The models and videos in the conversation, their canvases and where the last draw put each
    /// card. See `app::media`.
    pub(crate) media: &'a crate::app::media::MediaCards,
}

/// The question the row at `k` answers, when the row before it is the session's question
/// to a person (`asked_card`): the text the walk hands [`ItemCtx::replied_to`].
pub(crate) fn question_before(items: &[SnapshotItem], k: usize) -> Option<String> {
    let prev = items.get(k.checked_sub(1)?)?;
    agent_row_text(prev).filter(|t| crate::ui::transcript::asked_card::question_of(t).is_some())
}

pub(crate) fn item_lines(it: &SnapshotItem, ctx: &ItemCtx<'_>) -> (RowClass, Vec<String>) {
    let ItemCtx {
        cfg,
        payload_newest,
        bound,
        echo_mark,
        vis,
        ..
    } = *ctx;
    // The set, before anything else: a row this set does not keep renders to nothing, and the walk
    // treats that as no row at all, so it costs one early return. It is the SAME question the run
    // finder asks, and an OPEN run arrives here already lifted - this function knows no runs.
    if let Some(item) = it.item.as_ref()
        && !vis.keeps(item)
    {
        return (RowClass::Other, Vec::new());
    }
    // The live pane's own echo of a row it has bound is `User` by construction, so it
    // survives; a row whose body has not arrived carries no item at all and is drawn from
    // the echo, which is also the conversation's.
    let newest = payload_newest == Some(it.item_id.as_str());
    let ind = activity_indent(cfg.width);
    let Some(item) = &it.item else {
        // A row with no body - unless this head has bound an echo to it. The announcement carries an
        // id and a kind and no text, and the head already holds the words of its own prompt: drawn
        // in the row's own place, above the reply, keeping the echo's `queued` shape.
        if let Some(text) = bound {
            // The echo is drawn whole or elided by the tool rows' own fold: `/t` is the one key
            // for a long row, and a second switch for one kind of row is a second thing to learn.
            return (
                RowClass::Speech,
                queued_lines(text, cfg, echo_mark, ctx.tools.is_open()),
            );
        }
        // No echo and no body yet: one line when the row's word is known (a tool result past the
        // announcement bound, as every payload over 8 KiB arrives), else nothing, since a fork
        // publishes every announcement before any body and a placeholder per row is a wall.
        return match pending_lines(it, ctx, ind) {
            Some(lines) => (RowClass::Activity, lines),
            None => (RowClass::Other, Vec::new()),
        };
    };
    match item {
        TranscriptItem::System { text, origin } => {
            (RowClass::Other, system_row_lines(text, *origin, it.ts, cfg))
        }
        // An offer line is the model's, and the operator reads it as its card.
        TranscriptItem::Notice { .. }
            if let Some(o) = letibot_transcript::offer::Offered::of(item) =>
        {
            use crate::ui::transcript::offer_card::{marked, offer_card};
            let line = offer_card(o.offer, &marked(&o.title, ctx.offer_mark))
                .cut(session_text_cols(it.ts, cfg));
            (RowClass::Other, session_card_block(&[line], it.ts, cfg))
        }
        // A delivery is drawn exactly where the session's own voice has always been drawn - one
        // line a notice, never the operator's block - because the ROW is the harness's, not theirs.
        TranscriptItem::Notice { text, .. } => (
            RowClass::Other,
            crate::ui::transcript::user::session_row_lines(
                text,
                it.ts,
                cfg,
                ctx.subagents,
                ctx.job_tails,
                ctx.cards,
            ),
        ),
        TranscriptItem::User { .. } => {
            let (class, mut lines) = user_row_lines(it, item, ctx);
            lines.extend(job_change_rows(item, ctx, ind));
            (class, lines)
        }
        TranscriptItem::Reasoning { .. } => reasoning_row_lines(item, ctx, ind),
        TranscriptItem::Assistant { .. } => assistant_row_lines(it, item, ctx, ind),
        TranscriptItem::ToolResult { .. } => tool_result_row_lines(it, item, ctx, newest, ind),
        TranscriptItem::Offer { kind, title, .. } => {
            let line = crate::ui::transcript::offer_card::offer_card(*kind, title)
                .cut(session_text_cols(it.ts, cfg));
            let lines = match kind {
                letibot_transcript::OfferKind::Shadow => {
                    crate::ui::transcript::blocks::shadow_card_block(&[line], it.ts, cfg)
                }
                _ => session_card_block(&[line], it.ts, cfg),
            };
            (RowClass::Other, lines)
        }
        TranscriptItem::SegmentMark { label, .. } => (
            RowClass::Other,
            vec![crate::ui::render::row(
                &rano::agent::screens::segment_mark(label),
                cfg.palette(),
            )],
        ),
    }
}

/// A row announced without its body, drawn as its own header while the body is on its way: the one
/// line a reader gets instead of a hole where the row should be. `None` for every kind but a tool
/// result - the others are a fork's announcements, or have a live copy of the same words on screen.
fn pending_lines(it: &SnapshotItem, ctx: &ItemCtx<'_>, ind: usize) -> Option<Vec<String>> {
    if !carries_a_header(it) || ctx.vis.hides_the_working() {
        return None;
    }
    // Only a row this head heard announced: a bodyless result row out of a snapshot is a carry
    // whose body the store already holds, and `loading` about it would be a claim nobody made.
    let pending = ctx.pending.get(&it.item_id)?;
    let name = pending.name.as_str();
    let verb = if name.is_empty() {
        "tool result".to_string()
    } else {
        card::Verb::of(&labelled(name)).label(false).to_string()
    };
    // What is still coming, then what it is: the tail is the fact and it never shrinks, so the
    // subject is what gives way when the line does not fit - the rule the card's own header keeps.
    let tail = match pending.bytes {
        0 => " · loading".to_string(),
        n => format!(" · {}, loading", crate::ui::render::bytes_human(n)),
    };
    let w = ctx.cfg.width.saturating_sub(ind).max(20);
    let lead = format!("▸ {verb} ");
    let room = w
        .saturating_sub(visible_width(&lead) + visible_width(&tail))
        .max(8);
    let mut line = rano::render::Line::new(vec![
        rano::render::Span::role("▸ ", rano::style::Role::Faint),
        rano::render::Span::role(format!("{verb} "), rano::style::Role::Strong),
    ]);
    if !pending.target.is_empty() {
        line.push(rano::render::Span::role(
            format!("{} ", shorten_subject(&pending.target, room)),
            rano::style::Role::Plain,
        ));
    }
    line.push(rano::render::Span::role(tail, rano::style::Role::Faint));
    let drawn = crate::ui::render::row(&line, ctx.cfg.palette());
    Some(step_in(vec![drawn], ind))
}

/// The files a completion says changed while its job ran, drawn under the notice: the daemon took a
/// snapshot of the tree at the spawn and read it back at the settlement, so these are measured
/// rather than attributed - the notice says WHEN, and never who.
pub(crate) fn job_change_rows(item: &TranscriptItem, ctx: &ItemCtx<'_>, ind: usize) -> Vec<String> {
    let TranscriptItem::User { parts, .. } = item else {
        return Vec::new();
    };
    if ctx.job_edits.is_empty() {
        return Vec::new();
    }
    let text = crate::ui::transcript::user::user_text(parts);
    let Some(jobs) = crate::ui::transcript::job_card::notice_jobs(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (_, job) in jobs {
        let Some(edits) = ctx.job_edits.get(&job.id) else {
            continue;
        };
        out.extend(crate::ui::detected_diff_rows(
            edits,
            crate::ui::transcript::call::DiffRows {
                // No header names the file: a settlement's two lines are the job's, so every
                // excerpt keeps its own name line.
                target: "",
                width: ctx.cfg.width.saturating_sub(ind).saturating_sub(2).max(20),
                cfg: ctx.cfg,
                diff_split: ctx.diff_split,
                fold: ctx.tools,
                under_a_panel: false,
            },
        ));
    }
    out
}

/// A row the system wrote into the conversation, drawn as ONE line: `system`, what it says, and
/// `click for details` with the text whole in the popup - drawn whole it ran to 190 screen rows.
/// On its own so `walls` measures exactly what the transcript draws.
pub(crate) fn system_row_lines(
    text: &str,
    origin: letibot_transcript::SystemOrigin,
    ts: u64,
    cfg: &RenderConfig,
) -> Vec<String> {
    use crate::ui::transcript::notice_card::system_notice;
    let bootstrap = origin == letibot_transcript::SystemOrigin::Bootstrap;
    let line = system_notice(text, bootstrap).cut(session_text_cols(ts, cfg));
    session_card_block(&[line], ts, cfg)
}
