//! The panes: a list the person moves through, drawn in place of the conversation or beside it.

pub mod branch;
pub mod config;
pub mod help;
pub mod jobs;
pub mod monitors;
pub mod notes;
pub mod picker;
pub mod plugin;
pub mod queue;
pub mod rooms;
pub mod skills;
pub mod standing;
pub mod subagents;
pub mod todos;

/// A pane's rows with rano's own hint row taken out. This head's hint bar is the ONE hint line a
/// pane has, in the words its key tables generate (`surface_hint`), so a pane that drew its own line
/// too said the same keys twice in two vocabularies. The stop rows are moved back to match, and the
/// blank rows stay: they separate the rows from whatever note rano drew after the hint.
pub(crate) fn without_hint(
    mut content: rano::agent::pane::PaneLines,
    hint: Option<String>,
) -> rano::agent::pane::PaneLines {
    strip_hint(&mut content, hint.as_deref());
    content
}

/// [`without_hint`] for a pane whose hint rano draws as a fixed row (no `hint_text` to read): the row
/// rano's sentence for it starts with `start` goes. A row rano truncated at the pane's width still
/// starts with what it had of the sentence, and the whole hint also matches, since `start` may name
/// the sentence it is a prefix of.
pub(crate) fn without_hint_like(
    mut content: rano::agent::pane::PaneLines,
    start: &str,
) -> rano::agent::pane::PaneLines {
    let Some(at) = hint_row(&content, start) else {
        return content;
    };
    cut_rows(&mut content, at, at + 1);
    content
}

/// Take the pane's hint row out and nothing else, saying whether it went: a pane that counts its own
/// rows from the foot (`SettingPicker`) keeps the same arithmetic, its `under` dropping by the one
/// row.
pub(crate) fn strip_hint(content: &mut rano::agent::pane::PaneLines, hint: Option<&str>) -> bool {
    let Some(at) = hint.and_then(|h| hint_row(content, h)) else {
        return false;
    };
    cut_rows(content, at, at + 1);
    true
}

/// The row a pane drew its hint on, if it is still there: rano truncates the hint at the pane's
/// width, so the row may be a prefix of the sentence, and a sentence shorter than the row is a
/// prefix of it.
fn hint_row(content: &rano::agent::pane::PaneLines, hint: &str) -> Option<usize> {
    let hint = hint.trim().trim_end_matches('\u{2026}').trim();
    if hint.chars().count() < 8 {
        return None;
    }
    content.lines.iter().position(|l| {
        let plain = l.plain();
        let plain = plain.trim().trim_end_matches('\u{2026}').trim();
        plain.chars().count() >= 8 && (plain.starts_with(hint) || hint.starts_with(plain))
    })
}

/// Cut rows `from..to` and move every stop row that named a line below them back by as many.
fn cut_rows(content: &mut rano::agent::pane::PaneLines, from: usize, to: usize) {
    let removed = to - from;
    content.lines.drain(from..to);
    let last = content.lines.len().saturating_sub(1);
    for r in &mut content.stop_rows {
        if *r >= to {
            *r -= removed;
        } else if *r > last {
            *r = last;
        }
    }
}

/// Cut a pane's own footer line off the rows this head handed rano (`HelpPane`, `FactsPane`): the
/// same rule as [`without_hint`], for a footer this head passes in as text.
pub(crate) fn without_footer(
    lines: Vec<rano::render::Line>,
    footer: &str,
) -> Vec<rano::render::Line> {
    let mut lines = lines;
    let footer = footer.trim().trim_end_matches('\u{2026}').trim();
    if footer.chars().count() < 8 {
        return lines;
    }
    if let Some(at) = lines.iter().rposition(|l| {
        let plain = l.plain();
        let plain = plain.trim().trim_end_matches('\u{2026}').trim();
        !plain.is_empty()
            && plain.chars().count() >= 8
            && (plain == footer || plain.starts_with(footer) || footer.starts_with(plain))
    }) {
        lines.remove(at);
    }
    lines
}
