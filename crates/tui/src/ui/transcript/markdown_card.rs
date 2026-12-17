//! A markdown file a call read, as a card: the header naming it, and the first lines of it rendered
//! by the same markdown engine an assistant reply is drawn with.
//!
//! The payload under the card is untouched and stays the whole text; this is the READING of it, and
//! the way into the whole of it - a click opens rano's renderer over the conversation
//! (`app::diff_popup`'s `Preview`). Nothing here reads the file: the row's own payload is the
//! document, so the preview says what the tool returned and nothing it did not.

use crate::ui::render::{RenderConfig, row, row_strings, trim_to};
use crate::ui::*;
use rano::render::{Line, Span};
use rano::style::Role;

/// What the card starts with: a pilcrow, because a markdown document is a text and the document
/// card's `▤` is a page. The same column the tool cards' glyphs use.
pub(crate) const GLYPH: &str = "¶";

/// How far the excerpt is set in from the row's own text.
const INSET: &str = "  ";

/// How many lines of the file the card renders. A document's first paragraph and its headings are
/// what a reader recognises it by; everything past that is the popup's and the payload's.
pub(crate) const EXCERPT_LINES: usize = 12;

/// The most rows the excerpt may take. Twelve source lines are not twelve rows - a paragraph wraps
/// and a list is one row a bullet - so the budget is on the rows the frame pays for.
pub(crate) const EXCERPT_ROWS: usize = 16;

/// The extensions this head reads as prose. Deliberately short: a file whose name says markdown is
/// one, and a name that says nothing else is not guessed at.
pub(crate) fn is_markdown(path: &str) -> bool {
    let name = path
        .trim()
        .trim_matches(&['"', '\''][..])
        .to_ascii_lowercase();
    name.ends_with(".md") || name.ends_with(".markdown")
}

/// The markdown file a call's display target names, when it names one. The target is the call's own
/// arguments as a person reads them - `notes.md`, `notes.md 40`, `40 notes.md` - so the name is
/// found by looking at the words rather than at the end of the line.
pub(crate) fn of_target(target: &str) -> Option<&str> {
    let whole = target.trim().trim_matches(&['"', '\''][..]);
    if is_markdown(whole) {
        return Some(whole);
    }
    target
        .split_whitespace()
        .map(|w| w.trim_matches(&['"', '\'', ','][..]))
        .find(|w| is_markdown(w))
}

/// The document's own lines, out of the `read` tool's numbered payload (`   123| the line`). A line
/// that does not carry the gutter is passed through as it is, and the harness's own notes are
/// dropped: they are the tool talking, not the file.
pub(crate) fn body_of(payload: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in payload.lines() {
        if line.starts_with("[note] ") || line.starts_with("[repaired] ") {
            continue;
        }
        out.push(strip_gutter(line).to_string());
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

/// One payload line without its `NNN| ` prefix, when it has one.
fn strip_gutter(line: &str) -> &str {
    let head = line.trim_start();
    let digits = head.chars().take_while(char::is_ascii_digit).count();
    match head.get(digits..).and_then(|r| r.strip_prefix("| ")) {
        Some(rest) if digits > 0 => rest,
        _ => line,
    }
}

/// The card: the header, then the excerpt, then the one row saying how much of the document is not
/// on the screen. `at` is how many rows of its own row the card is drawn under, which is what the
/// click reads back - nothing else knows where the card starts.
pub(crate) fn tool_card(
    item_id: &str,
    name: &str,
    body: &[String],
    at: usize,
    w: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let cfg = ctx.cfg;
    let mut out = vec![header(name, body.len(), w, cfg)];
    out.extend(excerpt(body, w, cfg));
    if body.len() > EXCERPT_LINES {
        out.push(faint(
            &format!(
                "{INSET}… {} more line{} · the payload under the card has the whole file",
                body.len() - EXCERPT_LINES,
                if body.len() - EXCERPT_LINES == 1 {
                    ""
                } else {
                    "s"
                }
            ),
            w,
            cfg,
        ));
    }
    ctx.preview.place(
        item_id,
        crate::app::preview::Where {
            at,
            lines: out.len(),
        },
    );
    out
}

/// The header: `¶ name · 412 lines`.
pub(crate) fn header(name: &str, lines: usize, w: usize, cfg: &RenderConfig) -> String {
    let line = Line::new(vec![
        Span::role(format!("{GLYPH} "), Role::Faint),
        Span::role(name.to_string(), Role::Strong),
        Span::role(
            format!(" · {lines} line{}", if lines == 1 { "" } else { "s" }),
            Role::Faint,
        ),
    ]);
    row(&rano::render::truncate(&line, w), cfg.palette())
}

/// The document's first lines as rano draws markdown: the same renderer, the same options and the
/// same width rule an assistant reply's body goes through, so a heading here looks like a heading
/// there.
fn excerpt(body: &[String], w: usize, cfg: &RenderConfig) -> Vec<String> {
    let room = w.saturating_sub(INSET.len()).max(20);
    let mut at = cfg.clone();
    at.width = room;
    let text = body
        .iter()
        .take(EXCERPT_LINES)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let mut out: Vec<String> = Vec::new();
    for block in crate::ui::render::finished_blocks(&text) {
        let left = EXCERPT_ROWS.saturating_sub(out.len());
        if left == 0 {
            break;
        }
        let lines =
            rano::markdown::render_bounded(&block, room, &crate::ui::render::md_options(&at, left));
        for r in row_strings(&lines, cfg.palette()) {
            if out.len() >= EXCERPT_ROWS {
                break;
            }
            if r.is_empty() {
                out.push(String::new());
            } else {
                out.push(format!("{INSET}{r}"));
            }
        }
    }
    // A trailing blank row is the document's paragraph break, not this card's: the row after the
    // card already separates it from whatever comes next.
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// One faint row, cut to the width.
fn faint(text: &str, w: usize, cfg: &RenderConfig) -> String {
    let line = Line::new(vec![Span::role(
        trim_to(text, w.saturating_sub(1)),
        Role::Faint,
    )]);
    row(&line, cfg.palette())
}
