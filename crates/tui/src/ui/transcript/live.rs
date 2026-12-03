//! The turn in flight, drawn: what the model is thinking and writing right now, the calls it
//! has proposed, and the turn's footer once it ends.

use crate::app::*;
use crate::ui::render::RenderConfig;
use crate::ui::*;
use letibot_sessionlog::view::{CallState, TurnState};

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_turn_pane<'a>(
    segs: &mut Vec<Seg<'a>>,
    t: &'a mut TurnPane,
    cfg: &RenderConfig,
    think: Fold,
    tool: Fold,
    raw: bool,
    head_now_ms: u64,
    diff_split: bool,
    vis: Visibility,
    superseded: bool,
    lifted: Option<Show>,
    // Is a run marker owed at the frame's foot this frame? The drawing of it is the frame's, in
    // `window::body_window`: one door for the walk's marker and the pane's count alike.
    foot: bool,
) -> Vec<(usize, String)> {
    // Every row of every call card this pane draws, and the call it belongs to - the record a click
    // is answered from (`App::call_rows`). A card is drawn here and nowhere else, so this is the one
    // place that knows where it landed; `before` counts the `Seg`s already pushed.
    let mut cards: Vec<(usize, String)> = Vec::new();
    // What a click on the live marker lifted (`App::live_open`): that kind is drawn open while
    // the turn runs, whatever the rung hides.
    let show_thinking = lifted == Some(Show::Thinking);
    // A thinking lift draws the calls too, as the landed rows do (`run_skips`): the order the
    // model worked in, each thought followed by the calls it announced.
    let show_calls = lifted == Some(Show::Tools) || show_thinking;
    let think = if show_thinking { Fold::Open } else { think };
    let running = matches!(t.state, Some(TurnState::Running));
    let think_elapsed = if t.think_started_ms == 0 {
        None
    } else {
        Some(t.think_last_ms.saturating_sub(t.think_started_ms))
    };
    // The log's clock, which stops while the daemon says nothing: it is the right clock for a fact
    // the LOG measured, and the wrong one for anything that has to move on the screen.
    let log_now_ms = t.last_ms;
    let TurnPane {
        text,
        reasoning,
        text_cache,
        reasoning_cache,
        calls,
        settled_calls,
        raw_call,
        state,
        ..
    } = t;
    let ind = activity_indent(cfg.width);
    // What the model THOUGHT is the working, not the conversation: hidden here as it is hidden in
    // the transcript, so the rung does not depend on whether a row has committed yet - and
    // `reasoning` is only the part NO ROW HOLDS, so a landed thought is never drawn twice.

    if !superseded && !reasoning.is_empty() && (!vis.hides_the_working() || show_thinking) {
        // Narrower by the rail and by the step it is set in: getting this wrong makes the block one
        // row taller than the space reserved for it, which moves everything below it by a line every
        // frame. The header's number and this body are one text at [`reasoning_body_width`].
        let rcfg = reasoning_cfg(cfg);
        reasoning_cache.set_decor(reasoning_decor(cfg));
        segs.push(Seg::Owned(step_in(
            vec![thinking_header(
                cfg,
                reasoning.raw(),
                think.is_open(),
                running,
                think_elapsed,
            )],
            ind,
        )));
        if think.is_open() {
            let (stable, tail) =
                reasoning_cache.split(reasoning, &rcfg, cfg.budget.reasoning_lines);
            segs.push(Seg::Borrowed(stable));
            segs.push(Seg::Borrowed(tail));
        } else {
            // Folded, but a *running* turn still shows the last line, so
            // "it is thinking" and "it is stuck" do not look the same.
            let d = reasoning_decor(cfg);
            segs.push(Seg::Owned(vec![
                d.apply(&last_line(reasoning.raw(), &rcfg)),
            ]));
        }
        segs.push(Seg::Owned(vec![String::new()]));
    }
    if !superseded {
        // Only the calls the transcript has NOT taken over yet: the rest are already drawn above as
        // settled cards, and drawing them here too showed eight live rows under eight settled ones.
        // A call in flight is the working, and it has no marker because it is not a row yet.
        let live_calls = calls.get(*settled_calls..).unwrap_or(&[]);
        // Not a blanket rung question - the `edits` SWITCH is asked per call, because a call that
        // changed a file is still live while its body has not landed, so a rung-only test hid the
        // diff `read-edits` exists to keep. An edit card is the switches'; the rest is the rung's.
        let live_calls: Vec<_> = live_calls
            .iter()
            .filter(|c| match &c.state {
                CallState::Finished { edits, .. } if !edits.is_empty() => {
                    vis.shows(Show::Edits) || show_calls
                }
                _ => !vis.hides_the_working() || show_calls,
            })
            .collect();
        // Whether the pane will draw anything under the cards. The cards' air is the separator a
        // block owes the block under it, and a card group that IS the pane's last block owes
        // nothing: the blank cost the frame a line, and the row that replaced the card did not.
        let after_cards = !text.is_empty() || (raw && !raw_call.is_empty()) || foot;
        if !live_calls.is_empty() {
            // A card that is the pane's ONLY block gives up the blank the frame keeps between the
            // history and the pane: it packs against the row above it as the row it will become
            // packs, so the trade at the settle is exact - one line for one line, no separator on
            // either side. With anything under it the blank stays: it is the separator that block
            // is owed.
            if !after_cards
                && let Some(Seg::Borrowed(gap)) = segs.last()
                && gap.len() == 1
                && gap[0].is_empty()
            {
                segs.pop();
            }
            // Where these cards land in the body, so each row of one can be a click target (see
            // `App::call_rows`). The pane pushes whole `Seg`s and the window is taken off their
            // concatenation, so the only honest line number is the one counted here.
            let before: usize = segs.iter().map(Seg::len).sum();
            let mut owned: Vec<String> = Vec::new();
            for c in live_calls.iter().copied() {
                // The log's clock, which stops when the daemon says nothing - a silent `cargo build`
                // does - so a call this head watched start is timed by the head.
                let card_now = if c.started_at > 0 {
                    head_now_ms
                } else {
                    log_now_ms
                };
                let lines = card_head(
                    step_in(call_card(c, cfg, card_now, tool, diff_split), ind),
                    cfg.width,
                );
                for i in 0..lines.len() {
                    cards.push((before + owned.len() + i, c.call_id.clone()));
                }
                owned.extend(lines);
            }
            if after_cards {
                owned.push(String::new());
            }
            segs.push(Seg::Owned(owned));
        }
        // The pane now ends with the air a running decode owes - the line the run marker below may
        // take. Every block that can end the pane pushes one: the reasoning block, the call cards,
        // and the streaming answer.
        if !text.is_empty() {
            let (stable, tail) = text_cache.split(text, cfg, cfg.budget.body_lines);
            segs.push(Seg::Borrowed(stable));
            segs.push(Seg::Borrowed(tail));
            // The same air the reasoning block and the call cards already carry. Without it the last
            // line of a running decode touches the top border of the composer, and the blank appears
            // only when the turn ends, so the screen grows by a line at the moment the reader looks.
            segs.push(Seg::Owned(vec![String::new()]));
        }
        // The rung's own count of the work in flight is NOT drawn here: it is the frame's foot
        // marker, drawn by `window::body_window` in the row the reply ends with - the same row the
        // walk's own marker for a run of hidden rows is drawn in. See [`count_at_the_foot`].
        // The call the model is writing right now is NOT a row here: its markup grows by the
        // token, so a row for it moved every row above it and then went away at the proposal.
        // The status row says it instead ([`crate::ui::transcript::call::writing_call_words`]), and
        // the markup itself is still reachable through `ctrl-x` below.
        if raw && !raw_call.is_empty() {
            segs.push(Seg::Owned(raw_call_lines(cfg, raw_call)));
        }
    }
    if let Some(s) = state {
        segs.push(Seg::Owned(turn_footer(cfg, s)));
    }
    cards
}

/// The live pane draws a call's HEAD - exactly one line - and never its body.
///
/// A card's body is the transcript's: the payload, the diff and the outcome belong to the row that
/// lands. Drawn here as well, the card grew when the call finished (a running call was one line and
/// a finished one three, the payload's size and the diff under it) and shrank when the row replaced
/// it - every line above it moving twice per call, which is the defect this file is answering.
///
/// So the head is the card's first line, and the size the second line carried joins it when that
/// second line is all there was and the joined line still fits: `● Read · 12 B`, the same single
/// line a running call takes. A card with a body of its own (an edit's diff) keeps the head alone -
/// its body arrives with the row, at a settle point.
fn card_head(mut lines: Vec<String>, width: usize) -> Vec<String> {
    let Some(first) = lines.first().cloned() else {
        return lines;
    };
    let mut head = first.trim_end().to_string();
    if lines.len() == 2 {
        let extra = lines[1].trim();
        let joined = format!("{head} · {extra}");
        if !extra.is_empty() && crate::ui::render::visible_width(&joined) <= width {
            head = joined;
        }
    }
    lines.truncate(1);
    lines[0] = head;
    lines
}

/// Draw the run's count in a row the frame has, in this order: the row `App::marker_row` reserved for
/// it (`own_row`) - the row AFTER the air the reply ends with; the pane's own trailing air; the
/// frame's blank under the history; the last line of the history, for a count that hugs the sentence
/// it continues; and, for a frame with nothing above it at all, a line of its own.
///
/// This is the ONE door for both sources of a foot marker - the walk's marker for a run of hidden rows
/// that reaches the end of the transcript, and the pane's own count of the work in flight. The counts
/// appear when a call is proposed and go when that call's row lands, so a line of its own moved every
/// line above it twice per call, which is the defect this file is answering. Standing under the air
/// instead costs that row ONCE while a marker is up (twice where nothing has streamed), moves nothing
/// when the count changes, and gives the row back when it goes.
///
/// The history is COPIED into the seg rather than written: `hist_lines` is the walk's cache, and a
/// transient that edited it would be baked into the next frame's buffer.
pub(crate) fn count_at_the_foot(
    segs: &mut Vec<Seg<'_>>,
    painted: String,
    width: usize,
    ind: usize,
    // Is this marker's row the FRAME's own (`App::marker_row`)? Then the counts stand in a row of
    // their own, under the air the reply ends with - never glued to a line above them, and never in
    // a join, which puts them wherever that line happened to stop (measured: column 80 of 160).
    own_row: bool,
) {
    // The air the reply ends with: the last line of the last seg that HAS one. A trailing empty seg is
    // not a line - the turn's footer is one (`turn_footer` draws nothing while the turn runs) - so the
    // search skips it rather than falling through to the join below.
    let last = segs.iter().rposition(|s| s.len() > 0);
    let air = last.is_some_and(|i| match &segs[i] {
        Seg::Borrowed(lines) => lines.last().is_some_and(|l| l.trim().is_empty()),
        Seg::Owned(lines) => lines.last().is_some_and(|l| l.trim().is_empty()),
    });
    // The reserved row is the marker's OWN, so the counts go AFTER that air and never in it. Taking
    // the air glued them to whatever drew last - the operator's prompt, a reply's last line, a
    // `[meanwhile]` card's last row (measured 2026-12-03). An air that is not there is made here.
    if own_row {
        if !air {
            segs.push(Seg::Owned(vec![String::new()]));
        }
        segs.push(Seg::Owned(vec![painted]));
        return;
    }
    // The pane's own trailing air, when it has one.
    if let Some(i) = last
        && let Seg::Owned(lines) = &mut segs[i]
        && let Some(last) = lines.last_mut()
        && last.trim().is_empty()
    {
        *last = painted;
        return;
    }
    // And the frame's own air, under the history: the one-line blank the frame keeps between the
    // history and the pane, which is in its buffer whether or not anything was reserved for the marker
    // (`the frame always pushes it`), and which is where a marker with no row of its own lands - at the
    // blank row's LEFT EDGE, which is the left edge of the prose. Unconditional: the base took it too,
    // and gating it on the reservation is what made a prose-less round's first call cost a line.
    if let Some(i) = last
        && let Seg::Borrowed(air) = &segs[i]
        && air.last().is_some_and(|l| l.trim().is_empty())
    {
        let mut copied = air.to_vec();
        if let Some(last) = copied.last_mut() {
            *last = painted;
        }
        segs[i] = Seg::Owned(copied);
        return;
    }
    // The last line of the history, if the count fits on it - the walk's join, one door earlier. A
    // reserved row returned above, because a reserved row IS where the counts start and gluing them to
    // the line above is what put them off the left edge.
    if let Some(Seg::Borrowed(history)) = segs.first()
        && let Some(at) = history.iter().rposition(|l| !l.trim().is_empty())
    {
        let joined = format!("{} {}", history[at].trim_end(), painted);
        if crate::ui::render::visible_width(&joined) <= width {
            let mut copied = history.to_vec();
            copied[at] = joined;
            segs[0] = Seg::Owned(copied);
            return;
        }
    }
    // Nothing above it: the count is the pane's whole content, and it is content.
    segs.push(Seg::Owned(step_in(vec![painted], ind)));
}
