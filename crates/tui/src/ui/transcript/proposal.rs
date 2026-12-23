//! A ```proposal fence in an assistant reply, drawn as its card: a title line, then the text the
//! model offers - kept line for line for a commit message or a config, wrapped for prose - and,
//! while the card has the keyboard, the line naming its keys. The fence itself is never drawn.

use crate::app::proposal::{Fence, ProposalCards, ProposalKey};
use crate::ui::render::{RenderConfig, row};
use rano::render::{Line, Span};
use rano::style::Role;

/// The glyph a proposal card's title starts with.
pub(crate) const GLYPH: &str = "✎";

/// The rail down the card's left edge.
const RAIL: &str = "│ ";

/// The card's title: what it is, which version is shown, and the fence's own title.
pub(crate) fn title(fence: &Fence, shown: usize, current: usize, editing: bool) -> String {
    let mut s = format!("{} · {}", fence.meta.id(), fence.meta.kind.as_str());
    if current > 1 {
        s.push_str(&format!(" · ‹ v{shown} of {current} ›"));
    } else {
        s.push_str(&format!(" · v{shown}"));
    }
    if editing {
        s.push_str(" · editing");
    }
    if let Some(t) = &fence.meta.title {
        s.push_str(&format!(" · {t}"));
    }
    s
}

/// The keys a focused card answers, as its last line says them.
pub(crate) fn keys(shown: usize, current: usize, editing: bool) -> String {
    if editing {
        return "save in the editor or enter: done · esc cancel".to_string();
    }
    let mut s = String::from("e edit · enter done · esc cancel");
    if current > 1 {
        s.push_str(" · ‹ › versions");
    }
    if shown < current {
        s.push_str(&format!(" · r restore v{shown} as v{}", current + 1));
    }
    s
}

/// The body's rows at `cols` columns: a commit or config keeps its lines (cut at the edge, in
/// code style), anything else wraps as prose.
fn body(text: &str, code: bool, cols: usize) -> Vec<Line> {
    let cols = cols.max(4);
    if text.is_empty() {
        return vec![Line::new(vec![Span::role("(empty)", Role::Faint)])];
    }
    let mut out = Vec::new();
    for l in text.split('\n') {
        let line = Line::new(vec![Span::role(
            l.to_string(),
            if code { Role::Code } else { Role::Plain },
        )]);
        if code {
            out.push(rano::render::truncate(&line, cols));
        } else if l.is_empty() {
            out.push(line);
        } else {
            out.extend(rano::render::wrap(&line, cols));
        }
    }
    out
}

/// How one card is drawn this frame.
struct Look<'a> {
    text: &'a str,
    shown: usize,
    current: usize,
    focused: bool,
    editing: bool,
    /// The fence has not closed yet: the turn is still writing it.
    writing: bool,
}

fn draw(fence: &Fence, look: &Look<'_>, cfg: &RenderConfig, limit: usize) -> Vec<String> {
    let lit = if look.focused {
        Role::Strong
    } else {
        Role::Faint
    };
    let p = cfg.palette();
    let mut out = Vec::new();
    let head = Line::new(vec![
        Span::role(format!("{GLYPH} "), lit),
        Span::role("proposal ", Role::Strong),
        Span::role(
            title(fence, look.shown, look.current, look.editing),
            Role::Faint,
        ),
    ]);
    out.push(row(&rano::render::truncate(&head, cfg.width), p));
    let cols = cfg.width.saturating_sub(RAIL.len());
    let mut lines = body(look.text, fence.meta.kind.is_code(), cols);
    let cap = limit.max(3);
    if lines.len() > cap {
        let more = lines.len() - (cap - 1);
        lines.truncate(cap - 1);
        lines.push(Line::new(vec![Span::role(
            format!("… {more} more lines - e opens it whole"),
            Role::Faint,
        )]));
    }
    if look.writing {
        lines.push(Line::new(vec![Span::role("(still writing…)", Role::Faint)]));
    }
    for l in lines {
        let mut spans = vec![Span::role(RAIL, lit)];
        spans.extend(l.spans);
        out.push(row(
            &rano::render::truncate(&Line::new(spans), cfg.width),
            p,
        ));
    }
    if look.focused {
        let hint = Line::new(vec![
            Span::role(RAIL, lit),
            Span::role(keys(look.shown, look.current, look.editing), Role::Faint),
        ]);
        out.push(row(&rano::render::truncate(&hint, cfg.width), p));
    }
    out
}

/// The card for the `key.1`-th proposal fence of row `key.0`, with the versions, the focus and
/// the draft this head holds, recorded at `at` so a click or Enter finds it. `limit` caps the
/// body as a long assistant block is capped.
pub(crate) fn card_rows(
    key: &ProposalKey,
    fence: &Fence,
    at: usize,
    cfg: &RenderConfig,
    limit: usize,
    cards: &ProposalCards,
) -> Vec<String> {
    let later = cards.later(key);
    let current = 1 + later.len();
    let focus = cards.focused(key);
    let shown = focus
        .and_then(|f| f.viewing)
        .filter(|v| *v >= 1 && *v < current)
        .unwrap_or(current);
    let text = match shown {
        1 => fence.text.as_str(),
        n => later[n - 2].as_str(),
    };
    let look = Look {
        text,
        shown,
        current,
        focused: focus.is_some(),
        editing: focus.is_some_and(|f| f.draft.is_some()),
        writing: false,
    };
    let out = draw(fence, &look, cfg, limit);
    cards.place(
        key,
        crate::app::mermaid::Where {
            at,
            lines: out.len(),
        },
    );
    out
}

/// A proposal block drawn where no card state reaches - the turn still writing it, or any prose
/// path that is not a finished reply: v1, no keys. The fence is never drawn as code.
pub(crate) fn block_rows(
    lang: &str,
    lines: &[String],
    closed: bool,
    cfg: &RenderConfig,
    limit: usize,
) -> Vec<String> {
    let fence = Fence {
        meta: crate::app::proposal::parse_meta(lang.trim_start().trim_start_matches("proposal")),
        text: lines.join("\n"),
    };
    let look = Look {
        text: &fence.text,
        shown: 1,
        current: 1,
        focused: false,
        editing: false,
        writing: !closed,
    };
    draw(&fence, &look, cfg, limit)
}
