//! ```mermaid and ```drawio fences in an assistant reply: where the text opens and closes one, and
//! the card drawn in place of that fence once its picture has rendered. A draw.io file a tool read
//! or wrote gets the same card under the tool's row.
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

pub(crate) use crate::app::mermaid::Kind;

/// The glyph a picture card starts with, in the same column the tool cards' glyphs use.
pub(crate) const GLYPH: &str = "◆";

/// How far the card is set in from the row's own text.
const INSET: &str = "  ";

/// How many rows a picture card may take on the transcript: the row-mark table's own height, and
/// about two thirds of an ordinary 45-row pane. A taller diagram shows its top part in this many
/// rows at the card's full width (cropped by the placement, never shrunk), and the rest is a click
/// away in the viewer.
pub(crate) const CARD_ROWS: u32 = rano::term::graphics::IMAGE_MAX_ROWS;

/// What a card's header ends with: the card is a door onto the picture whole.
pub(crate) const CLICK: &str = "click to open";

/// What a cropped card's last row says: the picture continues below.
pub(crate) const MORE: &str = "… click to see all";

/// One fenced block whose info string names a diagram, as the reply wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    /// Which diagram fence of the reply it is, in document order.
    pub(crate) index: usize,
    pub(crate) kind: Kind,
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

/// The diagram a fence's first info word names, case-insensitive: `mermaid` (never `mermaid2`),
/// or `drawio` / `draw.io`.
pub(crate) fn diagram_kind(lang: &str) -> Option<Kind> {
    let w = lang.split_whitespace().next()?;
    if w.eq_ignore_ascii_case("mermaid") {
        Some(Kind::Mermaid)
    } else if w.eq_ignore_ascii_case("drawio") || w.eq_ignore_ascii_case("draw.io") {
        Some(Kind::Drawio)
    } else {
        None
    }
}

/// A block the markdown engine lexed as any diagram fence.
pub(crate) fn is_diagram_block(b: &Block) -> bool {
    matches!(b, Block::Code { lang, .. } if diagram_kind(lang).is_some())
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

/// Every diagram fence in `text`, in order. Other fences are tracked too: a ```mermaid inside
/// another fence is content of that fence, not a diagram.
pub(crate) fn fences(text: &str) -> Vec<Fence> {
    struct Open {
        ch: u8,
        n: usize,
        prefix: String,
        kind: Option<Kind>,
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
                if let Some(kind) = o.kind {
                    let index = out.len();
                    out.push(Fence {
                        index,
                        kind,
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
            let kind = diagram_kind(&lang);
            if let Some((j, m)) = trail
                && m >= n
            {
                // ` ```mermaid``` ` - closed on its own line, with no body between the runs.
                if let Some(kind) = kind {
                    let index = out.len();
                    out.push(Fence {
                        index,
                        kind,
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
                kind,
                lines: Vec::new(),
            });
        }
        rest = after;
    }
    if let Some(o) = open
        && let Some(kind) = o.kind
    {
        let index = out.len();
        out.push(Fence {
            index,
            kind,
            closed: false,
            lines: o.lines,
        });
    }
    out
}

/// The box a picture card takes for a render of `px` pixels on a transcript `width` columns wide:
/// the card's width and the rows that width gives at the picture's own shape, up to [`CARD_ROWS`].
/// Both the placeholder rows and the placement the terminal is given come from here, so the grid
/// the frame draws and the box the image is scaled into cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) cols: u32,
    pub(crate) rows: u32,
    /// The picture's own pixels the card shows, when it is taller than the cap: the top of it, at
    /// the card's full width. `None` is the whole picture.
    pub(crate) crop: Option<(u32, u32)>,
}

/// How wide a card's picture is on a transcript `width` columns wide: all of it, less the inset
/// the card's rows and its header start in.
pub(crate) fn card_width(width: usize) -> u32 {
    (width as u32).saturating_sub(INSET.len() as u32).max(1)
}

pub(crate) fn card(px: (u32, u32), width: u32) -> Card {
    let cols = width.max(1);
    let (cw, ch) = rano::term::graphics::cell_px();
    let w = px.0.max(1) as u64;
    let h = px.1.max(1) as u64;
    let natural = (cols as u64 * cw.max(1) as u64 * h).div_ceil(w * ch.max(1) as u64) as u32;
    let rows = natural.clamp(1, CARD_ROWS);
    if natural <= CARD_ROWS {
        return Card {
            cols,
            rows,
            crop: None,
        };
    }
    // The top `rows` of `natural`, in the picture's pixels: one shape with the box, so the terminal
    // fills the card's cells with that slice and stretches nothing.
    let src_h = ((h * rows as u64).div_ceil(natural as u64)).clamp(1, h) as u32;
    Card {
        cols,
        rows,
        crop: Some((px.0.max(1), src_h)),
    }
}

/// The kitty bytes that place a picture in its card: the virtual placement the placeholder rows
/// name, over the card's own box. A cropped card names the source rectangle the terminal fills
/// that box with, so a tall diagram is drawn at the card's width and cut, not shrunk to a sliver.
pub(crate) fn place(id: u32, card: Card) -> Vec<u8> {
    match card.crop {
        None => rano::term::graphics::image_place(id, card.cols, card.rows),
        Some((sw, sh)) => format!(
            "\x1b_Ga=d,d=i,i={id},q=2\x1b\\\x1b_Ga=p,U=1,i={id},p=1,c={},r={},x=0,y=0,w={sw},h={sh},q=2\x1b\\",
            card.cols, card.rows
        )
        .into_bytes(),
    }
}

/// What a fence is drawn as this frame: the picture card, or its source with, when one of the
/// fallbacks applies, the one line that says why.
pub(crate) enum Drawn {
    Source { reason: Option<String> },
    Picture { rows: Vec<String> },
}

/// How a diagram fence draws: the picture card when the head holds one, and the source plus the
/// reason whenever the terminal, the config or the renderer cannot give one. A draw.io fence needs
/// no config: it renders in-process.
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
        _ if fence.kind == Kind::Drawio => {}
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
        let card = card(held.px, card_width(cfg.width));
        let mut what = fence.kind.label().to_string();
        if fence.kind == Kind::Drawio {
            let pages = crate::app::drawio::page_count(&fence.source());
            if pages > 1 {
                what.push_str(&format!(" · page 1 of {pages}"));
            }
        }
        let header = header_row(&what, held.px, cfg);
        let mut out = vec![header];
        out.extend(
            rano::term::graphics::image_rows(held.id, card.cols, card.rows)
                .into_iter()
                .map(|r| format!("{INSET}{r}")),
        );
        if card.crop.is_some() {
            out.push(more_row(cfg));
        }
        mermaid.place(
            item_id,
            fence.index,
            crate::app::mermaid::Where {
                at,
                lines: out.len(),
            },
        );
        out.extend(crate::ui::transcript::diagram_pick::rows(
            &(item_id.to_string(), fence.index),
            cfg,
            mermaid,
        ));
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
fn header_row(what: &str, px: (u32, u32), cfg: &RenderConfig) -> String {
    let line = Line::new(vec![
        Span::role(format!("{GLYPH} "), Role::Faint),
        Span::role(what.to_string(), Role::Strong),
        Span::role(format!(" · {}×{} · {CLICK}", px.0, px.1), Role::Faint),
    ]);
    row(&rano::render::truncate(&line, cfg.width), cfg.palette())
}

/// The faint line under a card that is taller than the rows it is given: what is on the screen is
/// the top of the picture, and the whole of it is a click away.
fn more_row(cfg: &RenderConfig) -> String {
    let line = Line::new(vec![Span::role(format!("{INSET}{MORE}"), Role::Faint)]);
    row(&rano::render::truncate(&line, cfg.width), cfg.palette())
}

/// The one faint line under a fence whose picture could not be drawn, saying why.
pub(crate) fn reason_row(kind: Kind, reason: &str, cfg: &RenderConfig) -> String {
    let line = Line::new(vec![Span::role(
        format!("{INSET}{} · {reason}", kind.label()),
        Role::Faint,
    )]);
    row(&rano::render::truncate(&line, cfg.width), cfg.palette())
}

/// An assistant reply's rows when it carries diagram or proposal fences: the same block-by-block rendering
/// `ProseCache` gives a finished document (one blank row between blocks, no trailing blank), with
/// each mermaid fence drawn as its card, or as its source plus a reason.
pub(crate) fn reply_rows(
    item_id: &str,
    text: &str,
    fences: &[Fence],
    proposals: &[crate::app::proposal::Fence],
    cfg: &RenderConfig,
    limit: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let blocks = crate::ui::render::finished_blocks(text);
    let mut pi = 0usize;
    let blocks_mermaid = blocks.iter().filter(|b| is_diagram_block(b)).count();
    // The two readers of the same text must agree on which fence is which; when they do, each
    // mermaid block is drawn as its fence. A disagreement draws the text as source, never a card
    // over the wrong block.
    let paired = blocks_mermaid == fences.len();
    let mut out: Vec<String> = Vec::new();
    let mut mi = 0usize;
    for b in &blocks {
        let at = out.len();
        if let Block::Code { lang, .. } = b
            && crate::app::proposal::is_proposal_lang(lang)
        {
            // `proposals` is read off the same blocks, so the n-th proposal block is the n-th
            // fence.
            if let Some(fence) = proposals.get(pi) {
                let key = (item_id.to_string(), pi);
                out.extend(crate::ui::transcript::proposal::card_rows(
                    &key,
                    fence,
                    at,
                    cfg,
                    limit,
                    ctx.proposals,
                ));
            } else {
                out.extend(prose_block_rows(b, cfg, limit));
            }
            pi += 1;
            out.push(String::new());
            continue;
        }
        let mut kind = Kind::Mermaid;
        let drawn = if paired && is_diagram_block(b) {
            let fence = &fences[mi];
            mi += 1;
            kind = fence.kind;
            draw_fence(item_id, fence, at, cfg, ctx.mermaid)
        } else {
            if is_diagram_block(b) {
                mi += 1;
            }
            Drawn::Source { reason: None }
        };
        match drawn {
            Drawn::Picture { rows } => out.extend(rows),
            Drawn::Source { reason } => {
                out.extend(prose_block_rows(b, cfg, limit));
                if let Some(why) = reason {
                    out.push(reason_row(kind, &why, cfg));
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

/// The card a tool's row draws when the call read or wrote a draw.io file: the picture, or one
/// line saying why there is none. Nothing while the render is pending or for any other file.
/// `target` is the row's display target, which decides only the no-pictures line.
pub(crate) fn file_card(
    item_id: &str,
    tool: &str,
    target: &str,
    at: usize,
    ctx: &ItemCtx<'_>,
) -> Vec<String> {
    let cfg = ctx.cfg;
    let mermaid = ctx.mermaid;
    if !crate::app::mermaid::is_file_tool(tool) {
        return Vec::new();
    }
    if !cfg.images {
        let named = target
            .split_whitespace()
            .any(crate::app::drawio::is_drawio_path);
        return if named {
            vec![reason_row(
                Kind::Drawio,
                "this terminal draws no pictures",
                cfg,
            )]
        } else {
            Vec::new()
        };
    }
    let Some((name, pages)) = mermaid.file(item_id) else {
        return Vec::new();
    };
    if let Some(held) = mermaid.held(item_id, 0) {
        let card = card(held.px, card_width(cfg.width));
        let mut what = format!("drawio · {name}");
        if pages > 1 {
            what.push_str(&format!(" · page 1 of {pages}"));
        }
        let mut out = vec![header_row(&what, held.px, cfg)];
        out.extend(
            rano::term::graphics::image_rows(held.id, card.cols, card.rows)
                .into_iter()
                .map(|r| format!("{INSET}{r}")),
        );
        if card.crop.is_some() {
            out.push(more_row(cfg));
        }
        mermaid.place(
            item_id,
            0,
            crate::app::mermaid::Where {
                at,
                lines: out.len(),
            },
        );
        out.extend(crate::ui::transcript::diagram_pick::rows(
            &(item_id.to_string(), 0),
            cfg,
            mermaid,
        ));
        return out;
    }
    match mermaid.failed(item_id, 0) {
        Some(why) => vec![reason_row(Kind::Drawio, &format!("{name} · {why}"), cfg)],
        None => Vec::new(),
    }
}
