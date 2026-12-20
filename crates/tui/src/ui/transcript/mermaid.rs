//! ```mermaid fences in an assistant reply: where the text opens and closes one, and the card
//! drawn in place of that fence once the render service has answered with a picture.
//!
//! The fence scanner mirrors rano's own fence rules (`markdown/parse.rs`) - container prefixes,
//! longer outer fences, closing only on a line of the same character at least as long - so the
//! fences found here are the `Block::Code` blocks the markdown engine would draw as source. The
//! source is the fallback: until a picture lands, or when the terminal, the config or the renderer
//! cannot give one, the fence is drawn exactly as before with one faint line saying why.

use crate::ui::render::{RenderConfig, prose_block_rows, row};
use crate::ui::*;
use rano::markdown::Block;
use rano::render::{Line, Span};
use rano::style::Role;

/// The glyph a picture card starts with, in the same column the tool cards' glyphs use.
pub(crate) const GLYPH: &str = "◆";

/// How far the card is set in from the row's own text.
const INSET: &str = "  ";

/// How many rows a picture card may take on the transcript. A diagram is often a page tall
/// (2658 px for a long flowchart) and a card that is a screenful is not a card in a conversation:
/// the picture keeps its shape in this many rows, and the header names the whole size.
pub(crate) const CARD_ROWS: u32 = 12;

/// What a card's header ends with: the card is a door, and the popup is the raw source.
pub(crate) const CLICK: &str = "click for source";

/// One fenced block whose info string names mermaid, as the reply wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    /// Which mermaid fence of the reply it is, in document order.
    pub(crate) index: usize,
    /// Whether a closing fence arrived. An unterminated fence is still being streamed: it stays
    /// source, because a picture drawn from half a diagram is a wrong diagram.
    pub(crate) closed: bool,
    /// The code lines, prefix-stripped the way rano strips them.
    pub(crate) lines: Vec<String>,
}

impl Fence {
    /// The mermaid source the renderer takes and the popup shows.
    pub(crate) fn source(&self) -> String {
        self.lines.join("\n")
    }
}

/// A fence's first info word, case-insensitive - `mermaid`, never `mermaid2`.
pub(crate) fn is_mermaid_lang(lang: &str) -> bool {
    lang.split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("mermaid"))
}

/// A block the markdown engine lexed as a mermaid fence.
pub(crate) fn is_mermaid_block(b: &Block) -> bool {
    matches!(b, Block::Code { lang, .. } if is_mermaid_lang(lang))
}

/// The container syntax a line carries, and what follows - rano's own split, mirrored so an
/// indented fence in a list or a quote is the same fence the markdown engine sees. The prefix is
/// the content column: whitespace, `>` and a list marker's blanks.
fn split_container(line: &str) -> (String, &str) {
    let mut prefix = String::new();
    let mut cut = 0;
    loop {
        let rest = &line[cut..];
        let ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        prefix.push_str(&rest[..ws]);
        cut += ws;
        if line[cut..].starts_with('>') {
            prefix.push('>');
            cut += 1;
            continue;
        }
        if let Some(len) = list_marker_len(&line[cut..]) {
            prefix.push_str(&" ".repeat(len));
            cut += len;
            continue;
        }
        break;
    }
    (prefix, &line[cut..])
}

/// `"- "`, `"1. "` and the like, the marker and its separating space.
fn list_marker_len(s: &str) -> Option<usize> {
    for m in ["- ", "* ", "+ "] {
        if s.starts_with(m) {
            return Some(m.len());
        }
    }
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 9 {
        let rest = &s[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return Some(digits + 2);
        }
    }
    None
}

/// A closing fence's line: container stripped, nothing but `ch` and at least `n` of them.
fn is_closing(line: &str, ch: u8, n: usize) -> bool {
    let (_, marker) = split_container(line);
    let t = marker.trim();
    t.len() >= n && t.bytes().all(|b| b == ch)
}

/// Does any later line close a fence opened with `n` of `ch`? Used to tell a mid-line run that
/// starts a fence from one that is merely prose.
fn has_closing(rest: &str, ch: u8, n: usize) -> bool {
    rest.lines().any(|l| is_closing(l, ch, n))
}

/// Where a fence opens on a line's content: `(at, ch, n)`.
fn opening_run(marker: &str, rest: &str) -> Option<(usize, u8, usize)> {
    let bytes = marker.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(&ch @ (b'`' | b'~')) = bytes.get(i) else {
            i += 1;
            continue;
        };
        let n = bytes[i..].iter().take_while(|b| **b == ch).count();
        if n < 3 {
            i += n;
            continue;
        }
        if i == 0 {
            return Some((0, ch, n));
        }
        // After prose: not glued to a word, no second run of the same character on the line, and
        // paid off by a closing line that belongs to it.
        let word = !bytes[i - 1].is_ascii_alphanumeric();
        let trail = bytes[i + n..].contains(&ch);
        if word && !trail && has_closing(rest, ch, n) {
            return Some((i, ch, n));
        }
        i += n;
    }
    None
}

/// Every mermaid fence in `text`, in order. Non-mermaid fences are tracked too: a ```mermaid
/// inside another fence is content of that fence, not a diagram.
pub(crate) fn fences(text: &str) -> Vec<Fence> {
    struct Open {
        ch: u8,
        n: usize,
        prefix: String,
        mermaid: bool,
        lines: Vec<String>,
    }
    let mut out = Vec::new();
    let mut open: Option<Open> = None;
    let mut rest = text;
    while !rest.is_empty() {
        let (line, after) = match rest.find('\n') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        if let Some(o) = &mut open {
            if is_closing(line, o.ch, o.n) {
                let o = open.take().expect("checked");
                if o.mermaid {
                    let index = out.len();
                    out.push(Fence {
                        index,
                        closed: true,
                        lines: o.lines,
                    });
                }
            } else {
                // The content column, or the line's own leading whitespace when it does not carry
                // it - rano's fence_lines reads a code line the same way.
                let body = match line.strip_prefix(o.prefix.as_str()) {
                    Some(rest) => rest.to_string(),
                    None => line.trim_start().to_string(),
                };
                o.lines.push(body);
            }
            rest = after;
            continue;
        }
        let (prefix, marker) = split_container(line);
        if let Some((at, ch, n)) = opening_run(marker, after) {
            let after_run = &marker[at + n..];
            // Two runs of the same character on one line: the second one is a same-line close
            // when it is at least as long, and a label stop otherwise.
            let trail = after_run
                .bytes()
                .position(|b| b == ch)
                .map(|j| (j, after_run[j..].bytes().take_while(|b| *b == ch).count()));
            let label_end = trail.map_or(after_run.len(), |(j, _)| j);
            let lang = marker[at + n..at + n + label_end].trim().to_string();
            let mermaid = is_mermaid_lang(&lang);
            if let Some((j, m)) = trail
                && m >= n
            {
                // ` ```mermaid``` ` - closed on its own line, with no body between the runs.
                if mermaid {
                    let index = out.len();
                    out.push(Fence {
                        index,
                        closed: true,
                        lines: vec![after_run[..j].trim().to_string()],
                    });
                }
                rest = after;
                continue;
            }
            open = Some(Open {
                ch,
                n,
                prefix,
                mermaid,
                lines: Vec::new(),
            });
        }
        rest = after;
    }
    if let Some(o) = open
        && o.mermaid
    {
        let index = out.len();
        out.push(Fence {
            index,
            closed: false,
            lines: o.lines,
        });
    }
    out
}

/// The cells a picture card takes for a render of `px` pixels in a box `box_cols` wide: the box
/// the frame gives it, never taller than [`CARD_ROWS`] and narrowed to keep the picture's shape.
/// Both the placeholder rows and the placement the terminal is given come from here, so the grid
/// the frame draws and the box the image is scaled into cannot disagree.
pub(crate) fn cells(px: (u32, u32), box_cols: u32) -> (u32, u32) {
    let (cols, rows) = rano::term::graphics::image_cells(Some(px.0), Some(px.1), box_cols);
    if rows <= CARD_ROWS {
        return (cols, rows);
    }
    let (cw, ch) = rano::term::graphics::cell_px();
    let w = px.0.max(1) as u64;
    let h = px.1.max(1) as u64;
    let narrow = (CARD_ROWS as u64 * w * ch.max(1) as u64).div_ceil(h * cw.max(1) as u64) as u32;
    (narrow.clamp(1, box_cols), CARD_ROWS)
}

/// What a fence is drawn as this frame: the picture card, or its source with, when one of the
/// fallbacks applies, the one line that says why.
pub(crate) enum Drawn {
    Source { reason: Option<String> },
    Picture { rows: Vec<String> },
}

/// How a mermaid fence draws: the picture card when the head holds one, and the source plus the
/// reason whenever the terminal, the config or the renderer cannot give one.
pub(crate) fn draw_fence(
    item_id: &str,
    fence: &Fence,
    at: usize,
    cfg: &RenderConfig,
    mermaid: &crate::app::mermaid::MermaidCards,
) -> Drawn {
    if !fence.closed || fence.source().trim().is_empty() {
        return Drawn::Source { reason: None };
    }
    if !cfg.images {
        return Drawn::Source {
            reason: Some("this terminal draws no pictures".to_string()),
        };
    }
    match mermaid.config_state() {
        crate::app::mermaid::Config::Off => {
            return Drawn::Source {
                reason: Some(
                    "no renderer configured — set [render] mermaid_url and mermaid_token_file"
                        .to_string(),
                ),
            };
        }
        crate::app::mermaid::Config::MissingToken { .. } => {
            return Drawn::Source {
                reason: Some("no token file — set [render] mermaid_token_file".to_string()),
            };
        }
        crate::app::mermaid::Config::On { .. } => {}
    }
    if let Some(held) = mermaid.held(item_id, fence.index) {
        let box_cols = rano::term::graphics::image_box(cfg.width);
        let (cols, rows) = cells(held.px, box_cols);
        let header = header_row(held.px, cfg);
        let mut out = vec![header];
        out.extend(
            rano::term::graphics::image_rows(held.id, cols, rows)
                .into_iter()
                .map(|r| format!("{INSET}{r}")),
        );
        mermaid.place(
            item_id,
            fence.index,
            crate::app::mermaid::Where {
                at,
                lines: out.len(),
            },
        );
        return Drawn::Picture { rows: out };
    }
    match mermaid.failed(item_id, fence.index) {
        Some(why) => Drawn::Source {
            reason: Some(why.to_string()),
        },
        None => Drawn::Source { reason: None },
    }
}

/// The card's header: the glyph, what the card is, its pixel size, and how it opens.
fn header_row(px: (u32, u32), cfg: &RenderConfig) -> String {
    let line = Line::new(vec![
        Span::role(format!("{GLYPH} "), Role::Faint),
        Span::role("mermaid".to_string(), Role::Strong),
        Span::role(format!(" · {}×{} · {CLICK}", px.0, px.1), Role::Faint),
    ]);
    row(&rano::render::truncate(&line, cfg.width), cfg.palette())
}

/// The one faint line under a fence whose picture could not be drawn, saying why.
pub(crate) fn reason_row(reason: &str, cfg: &RenderConfig) -> String {
    let line = Line::new(vec![Span::role(
        format!("{INSET}mermaid · {reason}"),
        Role::Faint,
    )]);
    row(&rano::render::truncate(&line, cfg.width), cfg.palette())
}

/// An assistant reply's rows when it carries mermaid fences: the same block-by-block rendering
/// `ProseCache` gives a finished document (one blank row between blocks, no trailing blank), with
/// each mermaid fence drawn as its card, or as its source plus a reason.
pub(crate) fn reply_rows(
    item_id: &str,
    text: &str,
    fences: &[Fence],
    cfg: &RenderConfig,
    limit: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let blocks = crate::ui::render::finished_blocks(text);
    let blocks_mermaid = blocks.iter().filter(|b| is_mermaid_block(b)).count();
    // The two readers of the same text must agree on which fence is which; when they do, each
    // mermaid block is drawn as its fence. A disagreement draws the text as source, never a card
    // over the wrong block.
    let paired = blocks_mermaid == fences.len();
    let mut out: Vec<String> = Vec::new();
    let mut mi = 0usize;
    for b in &blocks {
        let at = out.len();
        let drawn = if paired && is_mermaid_block(b) {
            let fence = &fences[mi];
            mi += 1;
            draw_fence(item_id, fence, at, cfg, ctx.mermaid)
        } else {
            if is_mermaid_block(b) {
                mi += 1;
            }
            Drawn::Source { reason: None }
        };
        match drawn {
            Drawn::Picture { rows } => out.extend(rows),
            Drawn::Source { reason } => {
                out.extend(prose_block_rows(b, cfg, limit));
                if let Some(why) = reason {
                    out.push(reason_row(&why, cfg));
                }
            }
        }
        // The separator `ProseCache` leaves after every block; `in_view` strips the last one.
        out.push(String::new());
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}
