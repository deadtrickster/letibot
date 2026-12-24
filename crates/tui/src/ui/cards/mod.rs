//! The cards: a question at the bottom of the screen, the conversation visible above it.

pub mod asks;
pub mod decision;
pub mod mode;
pub mod model;
pub mod quit;
pub mod reseat;
pub mod todo;

/// Wrap a block whose first row is indented so that EVERY row the wrap produces carries that
/// indent, at the width the indent leaves.
///
/// `wrap(&format!("  {text}"), w)` indents the first row only: the tail of a wrapped sentence
/// lands flush-left, where the card's next field starts, and reads as a new field rather than the
/// end of the one above it. The card is a stack of labelled fields, which is exactly where that
/// reads wrong — `password` under `for: the daemon's restart, which needs the box's` looks like a
/// field of its own.
pub(crate) fn wrap_hung(text: &str, w: usize) -> Vec<String> {
    let lead = text.len() - text.trim_start_matches(' ').len();
    let pad = &text[..lead];
    rano::agent::text::wrap(text.trim_start_matches(' '), w.saturating_sub(lead))
        .into_iter()
        .map(|l| format!("{pad}{l}"))
        .collect()
}

/// [`wrap_hung`] with a role on every row, which is what a card's rows are drawn from.
pub(crate) fn hung(text: &str, w: usize, role: rano::style::Role) -> Vec<rano::render::Line> {
    wrap_hung(text, w)
        .into_iter()
        .map(|l| rano::agent::text::one(l, role))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::wrap_hung;
    use crate::ui::render::visible_width;

    /// A wrapped card row keeps the indent its block has: the tail is not a new field.
    #[test]
    fn a_wrapped_row_carries_its_block_indent_on_every_row() {
        let rows = wrap_hung(
            "  for: the daemon's restart, which needs the box's password",
            40,
        );
        assert!(rows.len() > 1, "the block has to wrap at 40: {rows:?}");
        for r in &rows {
            assert!(r.starts_with("  "), "row lost its block indent: {r:?}");
            assert!(
                visible_width(r) <= 40,
                "row runs past the width it was wrapped at: {r:?}"
            );
        }
        // The words are the ones that went in, in the order they went in.
        assert_eq!(
            rows.iter().map(|r| r.trim()).collect::<Vec<_>>().join(" "),
            "for: the daemon's restart, which needs the box's password"
        );
    }

    /// A ladder rung's tail goes under the rung, not under the card's left edge.
    #[test]
    fn a_wrapped_rung_hangs_where_the_rung_starts() {
        let rows = wrap_hung(
            "    7  a label long enough that it wraps at sixty columns",
            40,
        );
        assert!(rows.len() > 1, "{rows:?}");
        assert!(rows.iter().all(|r| r.starts_with("    ")), "{rows:?}");
    }

    /// A block with no indent is wrapped exactly as `wrap` wraps it.
    #[test]
    fn an_unindented_block_wraps_as_it_did() {
        let rows = wrap_hung("? the daemon wants a password from you now", 24);
        assert!(rows.len() > 1, "{rows:?}");
        assert!(rows.iter().all(|r| !r.starts_with(' ')), "{rows:?}");
    }
}
