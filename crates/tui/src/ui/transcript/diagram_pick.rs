//! What a focused diagram card draws under its picture: the keys it answers, and, while the
//! picker is open, the numbered element list with the ticked ones marked.

use crate::app::diagram_sel::View;
use crate::app::mermaid::{MermaidCards, MermaidKey};
use crate::ui::render::{RenderConfig, row};
use rano::render::{Line, Span};
use rano::style::Role;

/// How many element rows the list shows at once; the rest scroll with the cursor.
pub(crate) const LIST_ROWS: usize = 12;

const RAIL: &str = "  │ ";

fn line(spans: Vec<Span>, cfg: &RenderConfig) -> String {
    row(
        &rano::render::truncate(&Line::new(spans), cfg.width),
        cfg.palette(),
    )
}

/// The rows under a card, nothing when the keyboard is not on it.
pub(crate) fn rows(key: &MermaidKey, cfg: &RenderConfig, mermaid: &MermaidCards) -> Vec<String> {
    let Some(focus) = mermaid.focus.as_ref().filter(|f| &f.key == key) else {
        return Vec::new();
    };
    let rail = || Span::role(RAIL, Role::Strong);
    let Some(view) = focus.picker.as_ref().and(mermaid.view.as_ref()) else {
        return vec![line(
            vec![
                rail(),
                Span::role("s select elements · enter open · esc", Role::Faint),
            ],
            cfg,
        )];
    };
    list(view, cfg)
}

fn list(view: &View, cfg: &RenderConfig) -> Vec<String> {
    let rail = || Span::role(RAIL, Role::Strong);
    let mut out = Vec::new();
    let head = format!(
        "{} of {} ticked{}",
        view.ticked,
        view.total,
        if view.filter.is_empty() && !view.filtering {
            String::new()
        } else {
            format!(
                " · / {}{} ({} shown)",
                view.filter,
                if view.filtering { "▏" } else { "" },
                view.rows.len()
            )
        }
    );
    out.push(line(vec![rail(), Span::role(head, Role::Faint)], cfg));
    let n = view.rows.len();
    let start = view
        .cursor
        .saturating_sub(LIST_ROWS / 2)
        .min(n.saturating_sub(LIST_ROWS));
    let end = (start + LIST_ROWS).min(n);
    if start > 0 {
        out.push(line(
            vec![rail(), Span::role(format!("… {start} above"), Role::Faint)],
            cfg,
        ));
    }
    let digits = view.total.to_string().len();
    for (i, r) in view.rows[start..end].iter().enumerate() {
        let here = start + i == view.cursor;
        let mut spans = vec![
            rail(),
            Span::role(if here { "› " } else { "  " }, Role::Strong),
            Span::role(format!("{:>digits$} ", r.n), Role::Faint),
            Span::role(
                if r.ticked { "[x] " } else { "[ ] " },
                if r.ticked { Role::Success } else { Role::Faint },
            ),
            Span::role(format!("{:<5} ", r.kind.as_str()), Role::Faint),
            Span::role(
                r.label.clone(),
                if here { Role::Selected } else { Role::Plain },
            ),
        ];
        if let Some(d) = &r.detail {
            spans.push(Span::role(format!("  {d}"), Role::Faint));
        }
        let id = r.path.split_once('/').map_or(r.path.as_str(), |(_, id)| id);
        if id != r.label && r.detail.is_none() {
            spans.push(Span::role(format!("  {id}"), Role::Faint));
        }
        out.push(line(spans, cfg));
    }
    if end < n {
        out.push(line(
            vec![
                rail(),
                Span::role(format!("… {} below", n - end), Role::Faint),
            ],
            cfg,
        ));
    }
    if n == 0 {
        out.push(line(
            vec![
                rail(),
                Span::role("nothing matches the filter", Role::Faint),
            ],
            cfg,
        ));
    }
    for g in &view.gone {
        out.push(line(
            vec![
                rail(),
                Span::role(
                    format!(
                        "    {} - gone in this version",
                        crate::app::diagram_sel::struck(g)
                    ),
                    Role::Faint,
                ),
            ],
            cfg,
        ));
    }
    let keys = if view.filtering {
        "type to filter · enter keep · esc clear"
    } else {
        "space tick · a all · x clear · / filter · enter attach · esc keep"
    };
    out.push(line(vec![rail(), Span::role(keys, Role::Faint)], cfg));
    out
}
