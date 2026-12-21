//! A model or video in a transcript row: the card the terminal fills from its canvas, its two
//! status lines, and the one-line chip a terminal with no kitty graphics gets.

use crate::ui::render::{row, row_strings, trim_to};
use crate::ui::*;
use letibot_transcript::UserPart;
use rano::render::{Line, Span};
use rano::style::Role;

/// How far the card is set in from the row's own text, like a page and a diagram.
const INSET: &str = "  ";

/// The cards a prompt's model or video attachments draw, in part order, under their chips.
pub(crate) fn user_cards(
    item_id: &str,
    parts: &[UserPart],
    base: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (k, p) in parts.iter().enumerate() {
        let UserPart::FileRef { .. } = p else {
            continue;
        };
        let at = base + out.len();
        if let Some(rows) = card(item_id, k, at, ctx) {
            out.extend(rows);
        }
    }
    out
}

/// The card a tool result's model or video draws under its row, when the call's target named one.
pub(crate) fn tool_card(item_id: &str, at: usize, ctx: &ItemCtx<'_>) -> Vec<String> {
    card(item_id, 0, at, ctx).unwrap_or_default()
}

fn card(item_id: &str, part: usize, at: usize, ctx: &ItemCtx<'_>) -> Option<Vec<String>> {
    let cfg = ctx.cfg;
    let card = ctx.media.card(item_id, part)?;
    let w = cfg.width.max(20);
    let mut out = Vec::new();
    if !cfg.images || card.picture().is_none() {
        // A chip is one line: the name, the size and the shape, or why there is no picture.
        let text = card.chip_line();
        let role = if card.failed.is_some() {
            Role::Failure
        } else {
            Role::Faint
        };
        out.push(row(
            &Line::new(vec![Span::role(
                trim_to(&format!("{INSET}{text}"), w.saturating_sub(1)),
                role,
            )]),
            cfg.palette(),
        ));
    } else {
        let canvas = card.picture()?;
        for l in row_strings(&canvas.lines(), cfg.palette()) {
            out.push(format!("{INSET}{l}"));
        }
        let [head, keys] = card.status(w.saturating_sub(INSET.len()));
        out.push(row(
            &Line::new(vec![Span::role(format!("{INSET}{head}"), Role::Strong)]),
            cfg.palette(),
        ));
        out.push(row(
            &Line::new(vec![Span::role(format!("{INSET}{keys}"), Role::Faint)]),
            cfg.palette(),
        ));
    }
    ctx.media.place(
        item_id,
        part,
        crate::app::media::Where {
            at,
            lines: out.len(),
        },
    );
    Some(out)
}
