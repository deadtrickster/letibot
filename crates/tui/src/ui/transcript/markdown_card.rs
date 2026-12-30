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
    gutter(line).map_or(line, |(_, rest)| rest)
}

/// One payload line's gutter and the text behind it: `   123| the line` -> `(123, "the line")`.
fn gutter(line: &str) -> Option<(usize, &str)> {
    let head = line.trim_start();
    let digits = head.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let (number, rest) = head.split_at(digits);
    let rest = rest.strip_prefix("| ")?;
    Some((number.parse().ok()?, rest))
}

/// The document line the payload starts on: the number of its first gutter, 1 when no gutter says.
/// A whole file and the head of one both answer 1; a `read` that started further in answers that
/// line, which is the only thing that tells the card its first fence is not the fence it looks
/// like. See [`render_body`].
pub(crate) fn starts_at(payload: &str) -> usize {
    payload
        .lines()
        .find(|l| !l.starts_with("[note] ") && !l.starts_with("[repaired] "))
        .and_then(gutter)
        .map_or(1, |(number, _)| number)
}

/// Whether a line is a fenced-block marker, and whether it names a language. Only an opening fence
/// may name one, which is what makes the two readings of a marker distinguishable; a line indented
/// more than three is text, and a backtick fence whose tail holds a backtick is no marker at all.
fn fence_of(line: &str) -> Option<bool> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let mark = rest.chars().next()?;
    if mark != '`' && mark != '~' {
        return None;
    }
    let run = rest.chars().take_while(|c| *c == mark).count();
    if run < 3 {
        return None;
    }
    let info = rest[run..].trim();
    if mark == '`' && info.contains('`') {
        return None;
    }
    Some(!info.is_empty())
}

/// The lines to RENDER, which are the document's lines minus one when the document was cut inside
/// a fenced block. Such a payload hands the card the block's own marker as its first line, and a
/// lexer with no memory of the lines above reads that as an OPENER: every heading, paragraph and
/// list under it comes out as raw markdown inside one code block (the operator's
/// `read artifactd/README.md 20 115`, 12-30).
///
/// The document says which marker it was. A document written the normal way names the language on
/// an opening fence and leaves a closing one bare, so of the two readings - this marker opens, or
/// this marker closes - the one that seats more of the named languages on openers is the
/// document's. When that is the second reading, the top line closes a block nobody can see, and it
/// is dropped from the render. The payload row above the card keeps it: that row is what the tool
/// returned, and the count under the card is the payload's, not this slice's.
///
/// A marker that names a language is an opening one by definition and stays. When the fences say
/// nothing either way - a document whose blocks are all unlabelled - the reading stays as it was,
/// because guessing wrong here costs the same in both directions.
pub(crate) fn render_body(body: &[String], first: usize) -> &[String] {
    let on_a_bare_fence = body
        .first()
        .is_some_and(|line| fence_of(line) == Some(false));
    if first <= 1 || !on_a_bare_fence {
        return body;
    }
    let mut named: Vec<bool> = Vec::new();
    for line in body {
        if let Some(names_language) = fence_of(line) {
            named.push(names_language);
        }
    }
    let on_openers = |parity: usize| {
        named
            .iter()
            .skip(parity)
            .step_by(2)
            .filter(|&&names_language| names_language)
            .count()
    };
    if on_openers(1) > on_openers(0) {
        &body[1..]
    } else {
        body
    }
}

/// The card: the header, then the excerpt, then the one row saying how much of the document is not
/// on the screen. `at` is how many rows of its own row the card is drawn under, which is what the
/// click reads back - nothing else knows where the card starts.
pub(crate) fn tool_card(
    item_id: &str,
    name: &str,
    body: &[String],
    first: usize,
    at: usize,
    w: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let cfg = ctx.cfg;
    let mut out = vec![header(name, body.len(), w, cfg)];
    out.extend(excerpt(body, first, w, cfg));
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
fn excerpt(body: &[String], first: usize, w: usize, cfg: &RenderConfig) -> Vec<String> {
    let room = w.saturating_sub(INSET.len()).max(20);
    let mut at = cfg.clone();
    at.width = room;
    let text = render_body(body, first)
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
