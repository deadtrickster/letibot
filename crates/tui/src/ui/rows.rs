//! rano's lines as this head's row strings - the one edge every `rano::agent` and `rano::markdown`
//! line crosses on its way to the frame. A reset is not a restore, so each styled span is closed by
//! a reset and then the line's own style again.

use rano::render::{Line, Span};
use rano::style::{Palette, Role};
use rano::width::text::RESET;

/// One rano line as the head's row string. See the module header.
pub fn row(l: &Line, p: Palette) -> String {
    let open = l.style.look(p).sgr();
    if open.is_empty() {
        return l.to_ansi_inside(p);
    }
    format!("{open}{}{RESET}", l.to_ansi_inside(p))
}

/// [`row`] for each of `lines`.
pub fn row_strings(lines: &[Line], p: Palette) -> Vec<String> {
    lines.iter().map(|l| row(l, p)).collect()
}

/// A line of a card's, picker's or pane's own text, with inline code drawn as code: a
/// `single-backtick` run loses its backticks and takes [`Role::Code`] over the span's own register.
///
/// A run of two or more backticks is a fence's and an unmatched one is a typo: both stay as written,
/// and a span already carrying [`Role::Code`] (markdown's own inline code) is left alone.
pub fn inline_code(l: &Line) -> Line {
    let mut out = l.clone();
    out.spans = l.spans.iter().flat_map(code_spans).collect();
    out
}

/// [`row`] of a line of card, picker or pane text: inline code styled and its backticks dropped.
pub fn text_row(l: &Line, p: Palette) -> String {
    row(&inline_code(l), p)
}

/// [`text_row`] for each of `lines` - the door a card, picker or pane's lines leave through.
pub fn text_rows(lines: &[Line], p: Palette) -> Vec<String> {
    lines.iter().map(|l| text_row(l, p)).collect()
}

/// One span with its inline code split out as [`Role::Code`] spans, the backticks gone.
fn code_spans(s: &Span) -> Vec<Span> {
    if s.style.top() == Role::Code || !s.content.contains('`') {
        return vec![s.clone()];
    }
    let mut out: Vec<Span> = Vec::new();
    let mut plain = String::new();
    let mut rest = s.content.as_str();
    while let Some(at) = rest.find('`') {
        let after = &rest[at + 1..];
        // A run of two or more backticks is a fence's mark, not an inline span: keep it and go on.
        if after.starts_with('`') {
            let run = 1 + after.len() - after.trim_start_matches('`').len();
            plain.push_str(&rest[..at + run]);
            rest = &rest[at + run..];
            continue;
        }
        let Some(end) = closing_tick(after) else {
            // Unmatched: the rest of the span is text, backtick and all.
            break;
        };
        plain.push_str(&rest[..at]);
        if !plain.is_empty() {
            out.push(Span::styled(std::mem::take(&mut plain), s.style.clone()));
        }
        out.push(Span::styled(
            &after[..end],
            s.style.clone().role(Role::Code),
        ));
        rest = &after[end + 1..];
    }
    plain.push_str(rest);
    if !plain.is_empty() || out.is_empty() {
        out.push(Span::styled(plain, s.style.clone()));
    }
    out
}

/// The byte offset of the next lone backtick in `s`, skipping runs of two or more: a fence's run
/// does not close an inline span.
fn closing_tick(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'`' {
            let mut j = i;
            while j < b.len() && b[j] == b'`' {
                j += 1;
            }
            if j - i == 1 {
                return Some(i);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rano::render::{Span, Style};
    use rano::style::Role;

    /// A quote's spans each carry its faint, so the text after a code span is faint again.
    #[test]
    fn the_text_after_a_code_span_in_a_quote_is_still_faint() {
        let faint = Style::of(Role::Faint);
        let l = Line::new(vec![
            Span::styled("│ Note that ", faint.clone()),
            Span::styled("pred", faint.clone().role(Role::Code)),
            Span::styled(" is it", faint),
        ]);
        assert_eq!(
            row(&l, Palette::Colour),
            "\x1b[2m│ Note that \x1b[0m\x1b[2;36mpred\x1b[0m\x1b[2m is it\x1b[0m"
        );
        assert_eq!(row(&l, Palette::None), "│ Note that pred is it");
    }

    /// A code span in a card's text keeps the register it was set in and loses its backticks.
    #[test]
    fn a_backticked_span_in_card_text_is_styled_as_code_and_its_backticks_go() {
        let faint = rano::render::Style::of(Role::Faint);
        let l = Line::new(vec![Span::styled(
            "run `gh auth login`, then `restart`",
            faint.clone(),
        )]);
        let got = inline_code(&l);
        let texts: Vec<&str> = got.spans.iter().map(|s| s.content.as_str()).collect();
        assert_eq!(
            texts,
            vec!["run ", "gh auth login", ", then ", "restart"],
            "{:?}",
            got.spans
        );
        assert_eq!(got.spans[1].style, faint.clone().role(Role::Code));
        assert_eq!(got.spans[0].style, faint);
        assert!(!got.plain().contains('`'), "{}", got.plain());
    }

    /// A fence's run of backticks, an unmatched tick and markdown's own code span stay as they are.
    #[test]
    fn a_fence_an_unmatched_tick_and_a_code_span_are_left_alone() {
        let fence = Line::new(vec![Span::raw("```rust")]);
        assert_eq!(inline_code(&fence).plain(), "```rust");
        let odd = Line::new(vec![Span::raw("one ` here")]);
        assert_eq!(inline_code(&odd).plain(), "one ` here");
        let already = Line::new(vec![Span::styled(
            "`x`",
            rano::render::Style::of(Role::Code),
        )]);
        assert_eq!(inline_code(&already).plain(), "`x`");
        assert_eq!(inline_code(&already).spans.len(), 1);
    }

    /// A highlighted row stays inverse past its coloured mark.
    #[test]
    fn a_highlight_holds_its_inverse_to_the_end_of_the_row() {
        let mut l = Line::new(vec![
            Span::raw("▸ "),
            Span::role("[~]", Role::Pending),
            Span::raw(" asked"),
        ]);
        l.style = Style::new().reverse();
        assert_eq!(
            row(&l, Palette::Colour),
            "\x1b[7m▸ \x1b[33m[~]\x1b[0m\x1b[7m asked\x1b[0m"
        );
    }

    /// A register line closes each coloured span back to its register - the composer's edge
    /// included, whose legend separators stay faint.
    #[test]
    fn a_register_restores_after_every_coloured_span() {
        let mut l = Line::new(vec![Span::raw("  out "), Span::role("red", Role::Failure)]);
        l.style = Style::of(Role::Faint);
        assert_eq!(
            row(&l, Palette::Colour),
            "\x1b[2m  out \x1b[31mred\x1b[0m\x1b[2m\x1b[0m"
        );
        assert_eq!(row(&l, Palette::None), "  out red");

        let mut l = Line::new(vec![
            Span::raw("╰── "),
            Span::role("⚠", Role::Warning),
            Span::raw(" · "),
            Span::role("holding", Role::Pending),
            Span::raw(" ─╯"),
        ]);
        l.style = Style::of(Role::Faint);
        assert_eq!(
            row(&l, Palette::Colour),
            "\x1b[2m╰── \x1b[4;33m⚠\x1b[0m\x1b[2m · \x1b[33mholding\x1b[0m\x1b[2m ─╯\x1b[0m"
        );
    }
}
