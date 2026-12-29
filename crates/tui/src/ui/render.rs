//! The head's render config and the glue over `rano::markdown`: [`RenderConfig`], the reasoning
//! pane's [`Decor`], the picture placement and [`BlockCache`]. The cache exists so a frame costs
//! the tail and the window - the settled prefix is converted once per width, not once per frame.

use rano::style::{Palette, Role};

use rano::markdown::{Block, IncrementalMarkdown, MarkdownView, RenderOptions};
use rano::render::{Line, Span, Style};

/// Columns, wrapping and truncation come from `letibot-ui`: counting a `char` as one column lets
/// the terminal wrap a row the head did not count, which scrolls the frame it just painted, and
/// the SGR state has to survive a break because `paint` erases each row with `\x1b[K`.
pub use rano::width::text::{truncate as trim_to, width as visible_width, wrap};

/// ANSI, kept as constants rather than a dependency.
pub mod sgr {
    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const DIM: &str = "\x1b[2m";
    pub const ITALIC: &str = "\x1b[3m";
    /// Bold and italic in one sequence. `1;3` rather than two escapes because a
    /// second `SGR` for the same attribute pair is two transitions where one will do,
    /// and a wrapped `*word*` pays that on every line.
    pub const BOLD_ITALIC: &str = "\x1b[1;3m";
    pub const CYAN: &str = "\x1b[36m";
    pub const GREEN: &str = "\x1b[32m";
    pub const YELLOW: &str = "\x1b[33m";
    pub const RED: &str = "\x1b[31m";
    pub const MAGENTA: &str = "\x1b[35m";
    pub const GREY: &str = "\x1b[90m";
    /// Inverse video. Used for the highlighted row of a choice, where the point is
    /// "this is the one Enter takes" rather than a category - a second hue would read
    /// as a second kind of thing.
    pub const REVERSE: &str = "\x1b[7m";
}

/// How many lines a single block may occupy before it is summarised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Lines kept for an ordinary block. `usize::MAX` disables the bound.
    pub body_lines: usize,
    /// Lines kept for a reasoning block, which is usually the longest thing on the
    /// screen and the least interesting in the middle.
    pub reasoning_lines: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            body_lines: 40,
            reasoning_lines: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderConfig {
    pub width: usize,
    pub color: bool,
    pub budget: Budget,
    /// The role of the block this render happens *inside*. `None` is the top level, where a span
    /// closes with a plain reset. `Some(..)` is the whole reason the field exists: a reset is not a
    /// restore, so a heading or a code span in a themed block would close to the terminal default.
    pub base: Option<Role>,
    /// Hyperlinks (OSC 8) are on, and relative paths resolve against this - the session's
    /// workspace. `None` is a terminal that does not speak them, and every pipe, replay and
    /// test: the output is then byte-for-byte what it always was.
    pub links: Option<String>,
    /// The terminal said its background is light (OSC 11): colour renders with
    /// [`Palette::Light`].
    pub light: bool,
    /// The terminal said it draws exact colours (`COLORTERM=truecolor`). Only `Warning` spends
    /// one - no sixteen-slot palette has an orange - and a terminal that says nothing keeps the
    /// slots. Read once, at start-up.
    pub exact: bool,
    /// Inline images (the kitty graphics protocol's Unicode placeholders) are on.
    pub images: bool,
}

impl Default for RenderConfig {
    fn default() -> Self {
        RenderConfig {
            width: 100,
            color: true,
            budget: Budget::default(),
            base: None,
            links: None,
            light: false,
            exact: false,
            images: false,
        }
    }
}

/// The images a reply's markdown names - `![alt](target)` - as `(alt, target)`, in order,
/// local targets only: a URL is a picture this head would have to fetch, and it does not reach
/// the network.
pub fn markdown_images(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("![") {
        rest = &rest[at + 2..];
        let Some(close) = rest.find("](") else { break };
        // The alt text is one line; a `![` whose `](` is paragraphs away is not an image.
        if rest[..close].contains('\n') {
            continue;
        }
        let alt = rest[..close].trim().to_string();
        rest = &rest[close + 2..];
        let Some(end) = rest.find(')') else { break };
        // `(path "title")`: the title is not part of the path.
        let target = rest[..end].split(" \"").next().unwrap_or("").trim();
        let target = target.trim_start_matches('<').trim_end_matches('>');
        if !target.is_empty() && !target.contains("://") && !target.contains('\n') {
            out.push((alt, target.to_string()));
        }
        rest = &rest[end + 1..];
    }
    out
}

/// The pictures a reply's markdown named that the head has uploaded: `(item, target)` ->
/// `(id, pixel width, pixel height)`. The upload pass reads the file; the renderer must not touch
/// the disk while it draws, so a reference the pass has not reached draws nothing yet.
type ReplyImages = std::collections::BTreeMap<(String, String), (u32, Option<u32>, Option<u32>)>;
static REPLY_IMAGES: std::sync::Mutex<ReplyImages> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub fn remember_reply_image(item_id: &str, target: &str, image: (u32, Option<u32>, Option<u32>)) {
    if let Ok(mut m) = REPLY_IMAGES.lock() {
        m.insert((item_id.to_string(), target.to_string()), image);
    }
}

pub fn reply_image(item_id: &str, target: &str) -> Option<(u32, Option<u32>, Option<u32>)> {
    REPLY_IMAGES
        .lock()
        .ok()?
        .get(&(item_id.to_string(), target.to_string()))
        .copied()
}

/// The file behind a reply's picture id, for the pass that sends its bytes.
pub(crate) fn reply_image_target(id: u32) -> Option<String> {
    let m = REPLY_IMAGES.lock().ok()?;
    m.iter()
        .find(|(_, image)| image.0 == id)
        .map(|((_, target), _)| target.clone())
}

/// The pictures an operator's row carries that the head has uploaded: `(item, part)` ->
/// `(id, pixel width, pixel height)`. Same bargain as [`REPLY_IMAGES`]: the renderer has `&` and
/// must not encode a megabyte of base64 to draw, so an unreached picture draws nothing yet.
type UserImages = std::collections::BTreeMap<(String, usize), (u32, Option<u32>, Option<u32>)>;
static USER_IMAGES: std::sync::Mutex<UserImages> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The word a user row's image id is spelled with - `s-7#img1`. The `#` and the word keep a
/// picture's id from colliding with the row's own, and the index keeps two pictures in one prompt
/// apart.
pub(crate) const USER_PART: &str = "img";

pub fn remember_user_image(item_id: &str, part: usize, image: (u32, Option<u32>, Option<u32>)) {
    if let Ok(mut m) = USER_IMAGES.lock() {
        m.insert((item_id.to_string(), part), image);
    }
}

/// The picture an uploaded row's part was sent under, or `None` while the pass has not reached it.
pub fn user_image(item_id: &str, part: usize) -> Option<(u32, Option<u32>, Option<u32>)> {
    USER_IMAGES
        .lock()
        .ok()?
        .get(&(item_id.to_string(), part))
        .copied()
}

/// A picture placed in cells: its image id, the box it occupies, and the pixels it was cut
/// from, absent when the upload pass could not measure them.
pub(crate) type PlacedPicture = (u32, u32, u32, (Option<u32>, Option<u32>));

/// A picture's pixel size out of the bytes themselves - the door a caller that HOLDS a picture uses,
/// where [`user_picture_box`] reads a reference. A rendered page is the case: its box is cut from
/// the size the rasterizer answered, which no row states.
pub(crate) fn picture_size(png: &[u8]) -> (Option<u32>, Option<u32>) {
    letibot_transcript::media::picture_size("image/png", png)
}

/// The cell box of a user row's picture at this width: the thumbnail, the popup, and the placement
/// the upload pass uses, so the rows drawn always match what the terminal holds. The pixels come
/// back with it because the popup's box is cut from them.
pub(crate) fn user_picture_box(item_id: &str, part: usize, width: usize) -> Option<PlacedPicture> {
    let (id, w, h) = user_image(item_id, part)?;
    let (cols, rows) =
        rano::term::graphics::image_cells(w, h, rano::term::graphics::image_box(width));
    Some((id, cols, rows, (w, h)))
}

/// Where a reply's picture goes: after the first line at or past `from` showing its reference -
/// `](target` first, then the bare target, then the alt text - because a reply names the path in a
/// sentence before the `![..]` line. `None` when none is on a line; the caller ends the block.
pub fn picture_anchor(lines: &[String], from: usize, alt: &str, target: &str) -> Option<usize> {
    let plain = |l: &String| {
        let mut t = String::with_capacity(l.len());
        rano::width::text::for_each_cell(l, |c| t.push_str(c.text));
        t
    };
    let reference = format!("]({target}");
    let on = |needle: &str| {
        lines
            .iter()
            .enumerate()
            .skip(from)
            .find(|(_, l)| plain(l).contains(needle))
    };
    on(&reference)
        .or_else(|| on(target))
        .or_else(|| {
            (!alt.is_empty())
                .then(|| {
                    lines
                        .iter()
                        .enumerate()
                        .skip(from)
                        .find(|(_, l)| plain(l).contains(alt))
                })
                .flatten()
        })
        .map(|(i, _)| {
            // Out of the block it is in: a reference drawn inside a code block's frame
            // (`│` rows, closed by `└`) puts the picture under the frame, not inside it.
            let mut at = i + 1;
            while at < lines.len() && plain(&lines[at]).trim_start().starts_with('│') {
                at += 1;
            }
            if at < lines.len() && plain(&lines[at]).trim_start().starts_with('└') {
                at += 1;
            }
            at
        })
}

impl RenderConfig {
    /// The `letibot-ui` palette this config implies. One place, because `color: false` is not a
    /// monochrome theme but the `--replay`, pipe and CI case, and its output has to be
    /// byte-identical on every machine.
    pub fn palette(&self) -> Palette {
        if !self.color {
            return Palette::None;
        }
        Palette::terminal(self.light, self.exact)
    }

    /// The same config, rendering inside a block styled as `base`.
    pub fn inside(&self, base: Role) -> RenderConfig {
        RenderConfig {
            base: Some(base),
            ..self.clone()
        }
    }
}

/// The `rano::markdown` options a config implies, with `limit` rows per block. The register is
/// [`RenderConfig::base`]: rano lays it under every row as the row's own style, so a heading or a
/// code span inside the reasoning cannot close to the terminal default.
pub fn md_options(cfg: &RenderConfig, limit: usize) -> RenderOptions {
    RenderOptions {
        base: cfg.base,
        max_block_lines: limit,
    }
}

/// Assistant prose is the model's answer, not tool output: its fold threshold is generous so a
/// normal table or answer is drawn whole. Past it a block folds keeping its head, never its tail.
pub const ASSISTANT_PROSE_LINES: usize = 200;

/// Rows a folded assistant block, and its expanded card, may hold: small enough that the title and
/// seam stay on a short terminal, with the rest reachable by scrolling the expanded card.
pub const ASSISTANT_FOLD_ROWS: usize = 16;

/// Parse a finished document, closing every fence rano left open: an unclosed fence in
/// finished content was cut, not still arriving. Rano has no complete flag.
pub fn finished_blocks(text: &str) -> Vec<Block> {
    rano::markdown::lex(text)
        .into_iter()
        .map(|b| match b {
            Block::Code { lang, lines, .. } => Block::Code {
                lang,
                lines,
                closed: true,
            },
            other => other,
        })
        .collect()
}

/// Finished text for a streaming parser (`IncrementalMarkdown`): when a fence is left open,
/// append its closer so rano draws the end of the block instead of "(still writing…)".
pub fn finished_text(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !leaves_a_fence_open(text) {
        return Cow::Borrowed(text);
    }
    for closer in ["```", "~~~"] {
        let mut fixed = String::with_capacity(text.len() + closer.len() + 1);
        fixed.push_str(text);
        if !fixed.ends_with('\n') {
            fixed.push('\n');
        }
        fixed.push_str(closer);
        if !leaves_a_fence_open(&fixed) {
            return Cow::Owned(fixed);
        }
    }
    Cow::Borrowed(text)
}

fn leaves_a_fence_open(text: &str) -> bool {
    rano::markdown::lex(text)
        .iter()
        .any(|b| matches!(b, Block::Code { closed: false, .. }))
}

/// rano's markdown lines as the head's rows: each one ANSI under the config's palette  -
/// the plain text and nothing else, byte for byte, under [`Palette::None`], which is what
/// `--replay`, a pipe and CI compare.
pub fn rows(lines: &[Line], p: Palette) -> Vec<String> {
    lines.iter().map(|l| md_row(l, p)).collect()
}

/// Rano's markdown lines as this head's rows, dropping OSC 8 links where the terminal does not
/// speak them - the same rule [`BlockCache`] applies.
pub fn markdown_rows(lines: &[Line], cfg: &RenderConfig) -> Vec<String> {
    let p = cfg.palette();
    let links = cfg.links.is_some();
    lines
        .iter()
        .map(|l| {
            if !links && l.spans.iter().any(|s| s.style.link.is_some()) {
                let mut l = l.clone();
                for s in &mut l.spans {
                    s.style.link = None;
                }
                md_row(&l, p)
            } else {
                md_row(l, p)
            }
        })
        .collect()
}

/// One markdown row. A row in the reasoning register is opened and reset by the pane's own
/// decor (`Decor::open`), so its spans close back to it: `Painter::inside`'s shape. Any other
/// row is written as the head's string painter nested it (`crate::ui::rows`).
fn md_row(l: &Line, p: Palette) -> String {
    if l.style == rano::render::Style::default() {
        row(l, p)
    } else {
        l.to_ansi_inside(p)
    }
}

pub use crate::ui::rows::{row, row_strings, text_rows};

/// A printed path as a span the terminal can open (OSC 8), through rano's `file_url`, which
/// decides what a path is and carries this machine's name so a link drawn over ssh opens there.
/// `root` is `RenderConfig::links`: `None` - a pipe, a replay, a test - draws the plain span.
pub fn path_span(root: Option<&str>, text: &str, style: Style) -> Span {
    match root.and_then(|r| rano::term::links::file_url(r, text)) {
        Some(url) => Span::styled(text, style.link(url)),
        None => Span::styled(text, style),
    }
}

/// [`path_span`] linked AT a line: the text stays the path, the URL carries `path:LINE`, so the
/// reader opens the change where it is rather than the top of the file. `line` 0 is no line.
/// The `:LINE` is this head's own, added after the encoding, and both readers of it -
/// `links::file_target` and `ranolinks::RanoLinks::local_file` - split it before decoding.
pub fn path_span_at(root: Option<&str>, text: &str, line: usize, style: Style) -> Span {
    match root.and_then(|r| rano::term::links::file_url(r, text)) {
        Some(url) if line > 0 => Span::styled(text, style.link(format!("{url}:{line}"))),
        Some(url) => Span::styled(text, style.link(url)),
        None => Span::styled(text, style),
    }
}

/// Render one block to rows, unbounded. One-shot: see `rano::markdown::render_block`.
pub fn render_block(b: &Block, cfg: &RenderConfig) -> Vec<String> {
    rows(
        &rano::markdown::render_block(b, cfg.width, &md_options(cfg, usize::MAX)),
        cfg.palette(),
    )
}

/// A bounded window over already-rendered rows: the one scroll arithmetic the card slot and the
/// transcript's elided prose blocks share. `room` rows, seam included; the seam says how many
/// lines are out of view and which key moves toward them.
pub(crate) struct TextWindow {
    pub(crate) lines: Vec<String>,
    pub(crate) scroll: usize,
    pub(crate) shown: usize,
    pub(crate) len: usize,
}

pub(crate) fn card_window_lines(
    content: &[String],
    room: usize,
    scroll: usize,
    cfg: &RenderConfig,
) -> TextWindow {
    let len = content.len();
    if content.is_empty() || room == 0 {
        return TextWindow {
            lines: Vec::new(),
            scroll: 0,
            shown: 0,
            len,
        };
    }
    if len <= room {
        return TextWindow {
            lines: content.to_vec(),
            scroll: 0,
            shown: len,
            len,
        };
    }
    let shown = room - 1;
    let at = scroll.min(len - shown);
    let above = at;
    let below = len - (at + shown);
    let seam = |said: String| {
        let line = rano::render::Line::new(vec![rano::render::Span::role(
            said,
            rano::style::Role::Faint,
        )]);
        row(&line, cfg.palette())
    };
    let seam_line = if below == 0 {
        seam(format!("  … {above} line(s) out of view · pgup scrolls"))
    } else if above == 0 {
        seam(format!("  … {below} line(s) out of view · pgdn scrolls"))
    } else {
        seam(format!(
            "  … {above} above, {below} below · pgup/pgdn scrolls"
        ))
    };
    let mut lines = Vec::with_capacity(room);
    if below == 0 {
        lines.push(seam_line.clone());
    }
    lines.extend(content[at..at + shown].iter().cloned());
    if below != 0 {
        lines.push(seam_line);
    }
    TextWindow {
        lines,
        scroll: at,
        shown,
        len,
    }
}

/// Render a block, summarising it if it exceeds `limit` lines: title, elision count, tail.
/// Never a silent truncation - the count is the disclosure, the same rule the log applies
/// to `dropped`.
pub fn render_bounded(b: &Block, cfg: &RenderConfig, limit: usize) -> Vec<String> {
    rows(
        &rano::markdown::render_bounded(b, cfg.width, &md_options(cfg, limit)),
        cfg.palette(),
    )
}

/// A per-line decoration applied to everything a [`BlockCache`] produces, so the reasoning pane
/// carries its rail without copying its frozen prefix into every frame: it is applied once, when
/// the line enters the cache. A string, because the rail wraps a row rano already drew.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decor {
    /// Prepended to every line, already painted. Its *visible* width must be
    /// subtracted from the width the caller wraps at, or the block renders one
    /// row taller than the space reserved for it.
    pub prefix: String,
    /// Opened before the line body and reset after it.
    pub open: String,
}

impl Decor {
    /// Decorate one line. Public because a head drawing a single line beside a cached block - the
    /// live tail of a folded reasoning pane - has to decorate it the same way, and only one
    /// function guarantees that.
    pub fn apply(&self, l: &str) -> String {
        match (self.prefix.is_empty(), self.open.is_empty()) {
            (true, true) => l.to_string(),
            (false, true) => format!("{}{l}", self.prefix),
            (true, false) => format!("{}{l}{}", self.open, sgr::RESET),
            (false, false) => format!("{}{}{l}{}", self.prefix, self.open, sgr::RESET),
        }
    }
}

/// The bytes of a document's head the cache compares to tell *the same document, grown* from
/// *another document*. See [`BlockCache::split`].
const DRAWN_HEAD: usize = 64;

/// Rendered rows for a growing document, with the frozen prefix cached: rano's `MarkdownView`
/// keeps the settled blocks' lines, this keeps their strings, converted once as each settles, so
/// a frame costs the tail and the window rather than everything said so far.
#[derive(Debug, Default)]
pub struct BlockCache {
    view: MarkdownView,
    decor: Decor,
    /// What `stable_rows` were converted under: width, palette, register, bound. The view
    /// re-renders on the first, third and fourth itself; the palette is the head's alone  -
    /// rano's lines hold no colour - so a `color` flip must drop the strings here.
    key: Option<(usize, Palette, Option<Role>, usize, bool)>,
    /// The document these rows were drawn from, as far as a frame can afford to check: its head
    /// bytes and its length. A hash would be O(document) per frame, so a replacement that shares
    /// those bytes and is no shorter still reads as growth.
    drawn: Option<(String, usize)>,
    /// The view's settled lines, as rows, decorated.
    stable_rows: Vec<String>,
    /// The live tail's rows and the document they were drawn from. A frame with nothing new - the
    /// settled steady state - hands these back instead of rendering the tail again; the key and the
    /// decor clear them, so what they depend on cannot change under them.
    tail_rows: Vec<String>,
    tail_of: Option<(u64, usize)>,
}

impl BlockCache {
    pub fn new() -> Self {
        BlockCache::default()
    }

    /// A cache whose every line carries `decor`. See [`Decor`].
    pub fn decorated(decor: Decor) -> Self {
        BlockCache {
            decor,
            ..BlockCache::default()
        }
    }

    /// Set the decoration, throwing the converted prefix away if it changed: a prefix decorated
    /// under the old palette is stale in exactly the way one rendered at the old width is.
    pub fn set_decor(&mut self, decor: Decor) {
        if self.decor != decor {
            self.decor = decor;
            self.stable_rows.clear();
            self.tail_of = None;
            self.drawn = None;
        }
    }

    /// Total lines for the document: the cached prefix plus a freshly rendered tail, and no blank
    /// row at the end (`split` hands both halves back that way). Convenience over `split` that
    /// copies the prefix: for a one-shot render of a finished document, not the per-frame path.
    pub fn lines(
        &mut self,
        md: &IncrementalMarkdown,
        cfg: &RenderConfig,
        limit: usize,
    ) -> Vec<String> {
        let (stable, tail) = self.split(md, cfg, limit);
        let mut out = stable.to_vec();
        out.extend(tail.iter().cloned());
        out
    }

    /// The frozen prefix by reference and the live tail, rendered afresh when the document has
    /// moved. This is the per-frame form: the prefix grows without bound, and borrowing it keeps a
    /// frame proportional to the tail and the window. Neither half ends in a blank row (`in_view`).
    pub fn split(
        &mut self,
        md: &IncrementalMarkdown,
        cfg: &RenderConfig,
        limit: usize,
    ) -> (&[String], &[String]) {
        let p = cfg.palette();
        // Whether a link may be written - a markdown link's label carries its URL (rano's
        // `Run::link`), and a terminal that does not speak OSC 8 is given the label alone.
        let links = cfg.links.is_some();
        let key = Some((cfg.width, p, cfg.base, limit, links));
        if self.key != key {
            self.key = key;
            self.stable_rows.clear();
            self.tail_of = None;
            self.drawn = None;
        }
        // A document that is not an extension of the one these rows were drawn from starts the
        // cache over: a re-seat, a fork, a row re-rendered from another item. Without it the frame
        // is the old document's settled rows followed by the new one's tail.
        let raw = md.raw();
        let head = raw.get(..raw.len().min(DRAWN_HEAD)).unwrap_or("");
        if !self
            .drawn
            .as_ref()
            .is_some_and(|(h, n)| h == head && *n <= raw.len())
        {
            // The view goes with the rows: it keeps the settled blocks' lines keyed on the width
            // and the bound alone, so clearing the strings here would still draw the other
            // document's lines. A fresh view is what the parse layer's own fix does.
            self.view = MarkdownView::new();
            self.stable_rows.clear();
            self.tail_rows.clear();
            self.tail_of = None;
        }
        self.drawn = Some((head.to_string(), raw.len()));
        let now = Some((md.lex_calls(), md.raw().len()));
        if self.tail_of == now {
            return self.in_view();
        }
        let (stable, tail) = self.view.split(md, cfg.width, &md_options(cfg, limit));
        // The view only ever appends to its prefix while the key holds; it starts again
        // when the key moves, and that is the case cleared above.
        if stable.len() < self.stable_rows.len() {
            self.stable_rows.clear();
        }
        let decor = &self.decor;
        let row = |l: &Line| {
            // The blank between two blocks is a line of the document too - a thought's paragraph
            // gap - so it carries the rail like every other line; without it the gap read as the
            // block ending there. The document's LAST blank is not content: `in_view` drops it.
            if !links && l.spans.iter().any(|s| s.style.link.is_some()) {
                let mut l = l.clone();
                for s in &mut l.spans {
                    s.style.link = None;
                }
                decor.apply(&md_row(&l, p))
            } else {
                decor.apply(&md_row(l, p))
            }
        };
        let have = self.stable_rows.len();
        self.stable_rows.extend(stable[have..].iter().map(row));
        self.tail_rows = tail.iter().map(row).collect();
        self.tail_of = now;
        self.in_view()
    }

    /// The two halves as a frame draws them. The prefix ends with a blank row so the halves
    /// concatenate, and when the tail is empty that blank is the document's LAST row: the view
    /// stops before it, decorated or not - a decorated blank is no longer the empty string.
    fn in_view(&self) -> (&[String], &[String]) {
        let blank = self.decor.apply("");
        let mut kept = self.stable_rows.len();
        while self.tail_rows.is_empty() && kept > 0 && self.stable_rows[kept - 1] == blank {
            kept -= 1;
        }
        (&self.stable_rows[..kept], &self.tail_rows)
    }

    /// Blocks handed to rano's renderer over this cache's life.
    pub fn blocks_rendered(&self) -> u64 {
        self.view.blocks_rendered()
    }

    /// Parses performed over this cache's life, summed over every live code block - the
    /// Instrument one layer down from `IncrementalMarkdown::bytes_lexed`. A frame
    /// that draws a settled fence must not add to this.
    pub fn parses(&self) -> u64 {
        self.view.parses()
    }
}

/// Rendered rows for assistant prose: like [`BlockCache`], but folding keeps a block's HEAD
/// instead of rano's tail, and the fold threshold is the generous [`ASSISTANT_PROSE_LINES`].
#[derive(Debug, Default)]
pub struct ProseCache {
    key: Option<(usize, Palette, Option<Role>, bool, usize)>,
    drawn: Option<(String, usize)>,
    stable_blocks: usize,
    stable_rows: Vec<String>,
    tail_rows: Vec<String>,
    tail_of: Option<(u64, usize)>,
}

impl ProseCache {
    pub fn new() -> Self {
        ProseCache::default()
    }

    fn clear(&mut self) {
        self.drawn = None;
        self.stable_blocks = 0;
        self.stable_rows.clear();
        self.tail_rows.clear();
        self.tail_of = None;
    }

    /// Total rows for a one-shot document; see [`ProseCache::split`].
    pub fn lines(
        &mut self,
        md: &IncrementalMarkdown,
        cfg: &RenderConfig,
        limit: usize,
    ) -> Vec<String> {
        let (stable, tail) = self.split(md, cfg, limit);
        let mut out = stable.to_vec();
        out.extend(tail.iter().cloned());
        out
    }

    /// The frozen prefix by reference and the live tail.
    pub fn split(
        &mut self,
        md: &IncrementalMarkdown,
        cfg: &RenderConfig,
        limit: usize,
    ) -> (&[String], &[String]) {
        let p = cfg.palette();
        let links = cfg.links.is_some();
        let key = Some((cfg.width, p, cfg.base, links, limit));
        if self.key != key {
            self.key = key;
            self.clear();
        }
        let raw = md.raw();
        let head = raw.get(..raw.len().min(DRAWN_HEAD)).unwrap_or("");
        if !self
            .drawn
            .as_ref()
            .is_some_and(|(h, n)| h == head && *n <= raw.len())
        {
            self.clear();
        }
        self.drawn = Some((head.to_string(), raw.len()));
        let now = Some((md.lex_calls(), md.raw().len()));
        if self.tail_of == now {
            return self.in_view();
        }
        let stable = md.stable();
        let done = self.stable_blocks.min(stable.len());
        for b in &stable[done..] {
            self.stable_rows.extend(prose_block_rows(b, cfg, limit));
            self.stable_rows.push(String::new());
        }
        self.stable_blocks = stable.len();
        let mut tail = Vec::new();
        for b in md.tail() {
            tail.extend(prose_block_rows(b, cfg, limit));
            tail.push(String::new());
        }
        while tail.last().is_some_and(String::is_empty) {
            tail.pop();
        }
        self.tail_rows = tail;
        self.tail_of = now;
        self.in_view()
    }

    fn in_view(&self) -> (&[String], &[String]) {
        let mut kept = self.stable_rows.len();
        while self.tail_rows.is_empty() && kept > 0 && self.stable_rows[kept - 1].is_empty() {
            kept -= 1;
        }
        (&self.stable_rows[..kept], &self.tail_rows)
    }
}

/// One block's rows for assistant prose; over `limit` it folds to a title, an elision count and
/// the HEAD rows, so the start of the answer - never its tail - is what the reader sees.
pub(crate) fn prose_block_rows(b: &Block, cfg: &RenderConfig, limit: usize) -> Vec<String> {
    // A proposal fence is a card on every prose path, never a code block with its info string.
    if let Block::Code {
        lang,
        lines,
        closed,
    } = b
        && crate::app::proposal::is_proposal_lang(lang)
    {
        return crate::ui::transcript::proposal::block_rows(lang, lines, *closed, cfg, limit);
    }
    let full = markdown_rows(
        &rano::markdown::render_block(b, cfg.width, &md_options(cfg, usize::MAX)),
        cfg,
    );
    if full.len() <= limit || limit < 3 {
        return full;
    }
    let keep = ASSISTANT_FOLD_ROWS
        .saturating_sub(2)
        .min(full.len())
        .min(limit.saturating_sub(2));
    let elided = full.len().saturating_sub(keep);
    let faint = |text: String| {
        let line = rano::render::Line::new(vec![rano::render::Span::role(
            text,
            rano::style::Role::Faint,
        )]);
        row(&rano::render::truncate(&line, cfg.width), cfg.palette())
    };
    let mut out = Vec::with_capacity(keep + 2);
    out.push(faint(format!("▸ {}", b.title())));
    out.push(faint(format!(
        "  … {elided} lines elided · click, enter or /t unfolds it"
    )));
    out.extend(full[..keep].iter().cloned());
    out
}

/// Does this assistant text have a block past the fold threshold? Read by the keys that expand
/// the newest elided row (`Enter`, `/t`) without rendering a whole screen of prose.
pub(crate) fn prose_folds(text: &str, cfg: &RenderConfig) -> bool {
    let mut md = IncrementalMarkdown::with_max_unfrozen(text.len().saturating_add(1));
    md.push(text);
    let opts = md_options(cfg, usize::MAX);
    md.blocks()
        .any(|b| rano::markdown::render_block(b, cfg.width, &opts).len() > ASSISTANT_PROSE_LINES)
}

/// A byte count a person can read. `8192` is a number to decode; `8.0 KB` is not.
pub fn bytes_human(n: u64) -> String {
    const K: u64 = 1024;
    match n {
        0..=1_023 => format!("{n} B"),
        _ if n < K * K => format!("{:.1} KB", n as f64 / K as f64),
        _ if n < K * K * K => format!("{:.1} MB", n as f64 / (K * K) as f64),
        _ => format!("{:.1} GB", n as f64 / (K * K * K) as f64),
    }
}

/// A duration a person can read.
pub fn dur_human(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

#[cfg(test)]
mod tests {
    //! The glue's own tests. The painter's - fences, tabs, the bound, tables, inline styles  -
    //! moved to `rano::markdown` with the painter, under the same names.
    use super::*;
    use letibot_sessionlog::testing::MARKDOWN;
    use letibot_ui::painter::Sgr;
    use rano::markdown::{InlineStyle, Run, lex};

    fn cfg() -> RenderConfig {
        RenderConfig {
            width: 72,
            color: false,
            budget: Budget::default(),
            base: None,
            links: None,
            light: false,
            exact: false,
            images: false,
        }
    }

    /// A fence streamed in is highlighted once its language arrives: the first frame of a streamed
    /// fence usually holds only its backticks, so a highlighter built then and kept would leave the
    /// block plain while a one-shot render of the same text is coloured.
    #[test]
    fn a_fence_named_after_its_backticks_is_still_highlighted() {
        let cfg = RenderConfig {
            width: 60,
            color: true,
            ..RenderConfig::default()
        };
        let keyword = rano::style::Palette::Colour.sgr(Role::Keyword);
        let mut md = IncrementalMarkdown::new();
        let mut cache = BlockCache::new();
        let mut last = Vec::new();
        for delta in ["Here:\n\n```", "rust\nfn main() {}\n", "```\n\nDone.\n"] {
            md.push(delta);
            last = cache.lines(&md, &cfg, 40);
        }
        let streamed = last.join("\n");
        assert!(
            streamed.contains(keyword),
            "the streamed fence is plain:\n{streamed}"
        );
    }

    /// A document that is not an extension of the one the cache drew is not drawn as the old one's
    /// rows: reusing the settled rows by count would put the first document's fences above the
    /// second's tail. Growth keeps its rows - the restart is for another document, not for growth.
    #[test]
    fn a_replaced_document_is_not_drawn_as_the_previous_ones_rows() {
        let cfg = RenderConfig {
            width: 60,
            color: true,
            ..RenderConfig::default()
        };
        let mut md = IncrementalMarkdown::new();
        let mut cache = BlockCache::new();
        for delta in [
            "```rust\nfn one() {}\n```\n\n",
            "```rust\nlet x = \"\u{e9}\u{e9}\";\n```\n\n",
            "```rust\nlet y = \"\u{e9}\";\n```\n\nDone.\n",
        ] {
            md.push(delta);
            assert!(!cache.lines(&md, &cfg, 40).is_empty());
        }
        // Another document entirely, handed to the cache that drew the one above.
        let mut other = IncrementalMarkdown::new();
        other.push(
            "# a different document entirely\n\nwith a fence:\n\n```rust\nlet z = 1;\n```\n\n",
        );
        let joined = cache.lines(&other, &cfg, 40).join("\n");
        assert!(
            joined.contains("a different document"),
            "the cache drew the previous document's rows:\n{joined}"
        );
        assert!(
            !joined.contains("fn one"),
            "a row of a document nobody wrote survived:\n{joined}"
        );
        // And a document that only GREW keeps its rows - the restart is for another
        // document, not for growth. One more paragraph, the same cache: the text above it is
        // still on the frame and the new paragraph is drawn under it.
        let before = cache.lines(&other, &cfg, 40);
        other.push("and one more paragraph\n");
        let after = cache.lines(&other, &cfg, 40);
        let grown_rows = after.join("\n");
        assert!(grown_rows.contains("one more paragraph"), "{grown_rows}");
        assert!(
            grown_rows.contains("a different document"),
            "the settled prefix was dropped:\n{grown_rows}"
        );
        assert!(
            after.len() > before.len(),
            "the new paragraph drew no rows: {after:?}"
        );
    }

    /// A printed path becomes a span the terminal can open (OSC 8) - and a span that is
    /// not a path is left exactly as it was.
    #[test]
    fn a_paths_span_carries_the_link_the_terminal_opens() {
        let sp = path_span(Some("/w/proj"), "crates/tui/src/ui/render.rs", Style::new());
        let url = sp.style.link.as_deref().expect("the path is not a link");
        assert!(
            url.starts_with("file://") && url.ends_with("/w/proj/crates/tui/src/ui/render.rs"),
            "{url}"
        );
        assert_eq!(sp.content, "crates/tui/src/ui/render.rs");
        // An absolute path resolves to itself.
        let abs = path_span(Some("/w"), "/tmp/x.md", Style::new());
        assert!(
            abs.style
                .link
                .as_deref()
                .is_some_and(|u| u.ends_with("/tmp/x.md")),
            "{abs:?}"
        );
        // A terminal that does not speak links, and a target that is not one path, are the
        // same span they were before - no sequence, no guess.
        for (root, text) in [
            (None, "a/b.rs"),
            (Some("/w"), "cargo test --workspace"),
            (Some("/w"), "\"quoted\""),
            (Some("/w"), "(call_0)"),
            (Some("/w"), ""),
        ] {
            let sp = path_span(root, text, Style::of(Role::Strong));
            assert!(sp.style.link.is_none(), "{text:?} was linked: {sp:?}");
            assert_eq!(sp.content, text);
            assert_eq!(sp.style, Style::of(Role::Strong));
        }
    }

    /// The same span linked AT a line: the label stays the path and the URL carries
    /// `path:LINE`, which is what opens the change instead of the top of the file. `line` 0 is
    /// no line, and a terminal that speaks no links is the same span it was.
    #[test]
    fn a_paths_span_linked_at_a_line_carries_the_line_in_the_url() {
        let sp = path_span_at(
            Some("/w/proj"),
            "crates/tui/src/ui/render.rs",
            190,
            Style::new(),
        );
        assert_eq!(sp.content, "crates/tui/src/ui/render.rs");
        let url = sp.style.link.as_deref().expect("the path is a link");
        assert!(
            url.ends_with("/w/proj/crates/tui/src/ui/render.rs:190"),
            "{url}"
        );
        // No line is the plain path's URL, byte for byte.
        let zero = path_span_at(Some("/w/proj"), "a/b.rs", 0, Style::new());
        let plain = path_span(Some("/w/proj"), "a/b.rs", Style::new());
        assert_eq!(zero.style.link, plain.style.link, "line 0 is no line");
        // No root, no link - the register is the one it was drawn in.
        let off = path_span_at(None, "a/b.rs", 7, Style::of(Role::Strong));
        assert!(off.style.link.is_none(), "{off:?}");
        assert_eq!(off.content, "a/b.rs");
    }

    #[test]
    fn the_frozen_prefix_is_rendered_once() {
        let mut md = IncrementalMarkdown::new();
        let mut cache = BlockCache::new();
        let cfg = cfg();
        let doc = MARKDOWN.repeat(4);
        let mut frames = 0;
        let mut buf = String::new();
        for ch in doc.chars() {
            buf.push(ch);
            if buf.chars().count() >= 8 {
                md.push(&buf);
                buf.clear();
                cache.lines(&md, &cfg, 40);
                frames += 1;
            }
        }
        let blocks = md.stable_count() + md.tail().len();
        assert!(
            cache.blocks_rendered() < (blocks + frames * 3) as u64,
            "rendered {} block-renders over {frames} frames for {blocks} blocks; \
             the stable prefix is being rebuilt",
            cache.blocks_rendered()
        );
    }

    #[test]
    fn a_resize_is_the_only_thing_that_invalidates_the_cache() {
        let mut md = IncrementalMarkdown::new();
        md.push(MARKDOWN);
        let mut cache = BlockCache::new();
        let mut cfg = cfg();
        let a = cache.lines(&md, &cfg, 40);
        let after_first = cache.blocks_rendered();
        let b = cache.lines(&md, &cfg, 40);
        assert_eq!(a, b);
        assert!(
            cache.blocks_rendered() - after_first <= md.tail().len() as u64,
            "an idle frame re-rendered the prefix"
        );
        cfg.width = 40;
        let c = cache.lines(&md, &cfg, 40);
        assert_ne!(a, c, "a resize must re-wrap");
    }

    #[test]
    fn wrapping_counts_visible_columns_not_escape_bytes() {
        let runs = vec![
            Run {
                text: "a ".into(),
                style: InlineStyle::Plain,
                link: None,
            },
            Run {
                text: "code".into(),
                style: InlineStyle::Code,
                link: None,
            },
            Run {
                text: " b".into(),
                style: InlineStyle::Plain,
                link: None,
            },
        ];
        let block = Block::Paragraph { lines: vec![runs] };
        let colour = RenderConfig {
            color: true,
            ..cfg()
        };
        let coloured = render_block(&block, &colour).concat();
        assert!(coloured.len() > 10);
        assert_eq!(visible_width(&coloured), "a code b".len());
        let lines = wrap(&coloured, 20);
        assert_eq!(lines.len(), 1, "escapes must not consume width: {lines:?}");
    }

    fn narrow() -> RenderConfig {
        RenderConfig {
            width: 40,
            color: false,
            budget: Budget::default(),
            base: None,
            links: None,
            light: false,
            exact: false,
            images: false,
        }
    }

    fn railed() -> Decor {
        Decor {
            prefix: "┃ ".into(),
            open: String::new(),
        }
    }

    #[test]
    fn a_decorated_cache_puts_the_rail_on_every_line_including_the_frozen_ones() {
        let mut md = IncrementalMarkdown::new();
        md.push("one paragraph\n\nanother paragraph\n\nand a third that is still open");
        let mut cache = BlockCache::decorated(railed());
        let lines = cache.lines(&md, &narrow(), 40);
        assert!(md.stable_count() > 0, "some of it must be frozen");
        for l in &lines {
            assert!(l.starts_with("┃ "), "{l:?}");
        }
        // The row between two blocks is a line of the document too - a thought's paragraph gap -
        // so it carries the rail and nothing else: one per gap.
        let gaps = lines.iter().filter(|l| l.as_str() == "┃ ").count();
        assert_eq!(gaps, 2, "{lines:?}");
    }

    /// The prefix ends with a blank row so the halves concatenate, and when nothing is left in the
    /// tail that blank is the document's LAST: dropped undecorated, so it is dropped decorated.
    #[test]
    fn a_decorated_cache_drops_the_documents_own_last_blank() {
        let mut md = IncrementalMarkdown::with_max_unfrozen(24);
        md.push(&format!("{}\n\n", "x".repeat(23)));
        let mut cache = BlockCache::decorated(railed());
        let lines = cache.lines(&md, &narrow(), 40);
        assert!(md.stable_count() > 0, "the paragraph must have settled");
        assert!(
            md.tail().is_empty(),
            "the blank after it must have nothing after it"
        );
        assert_eq!(lines, vec![format!("┃ {}", "x".repeat(23))], "{lines:?}");
        let (stable, tail) = cache.split(&md, &narrow(), 40);
        assert!(stable.last().is_some_and(|l| l.contains('x')), "{stable:?}");
        assert!(tail.is_empty(), "{tail:?}");
    }

    #[test]
    fn every_block_kind_renders() {
        for b in lex(MARKDOWN) {
            assert!(!render_block(&b, &cfg()).is_empty(), "{b:?}");
        }
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    #[test]
    fn a_picture_goes_after_the_line_that_names_it() {
        let lines: Vec<String> = ["Done.", "│ ![sun](/x/sun.png)", "more", "sun again"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(picture_anchor(&lines, 0, "sun", "/x/sun.png"), Some(2));
        // Rendered markdown keeps only the alt text.
        assert_eq!(picture_anchor(&lines, 2, "sun again", "/nope.png"), Some(4));
        assert_eq!(picture_anchor(&lines, 0, "", "/nope.png"), None);
        // The path named in a sentence first: the picture goes under the markdown, not there.
        let named_twice: Vec<String> = ["Wrote /x/sun.png for you.", "![sun](/x/sun.png)", "end"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            picture_anchor(&named_twice, 0, "sun", "/x/sun.png"),
            Some(2)
        );
        // Inside a frame: after the frame closes.
        let framed: Vec<String> = ["┌─", "│ ![a](/p.png)", "│ more code", "└─", "after"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(picture_anchor(&framed, 0, "a", "/p.png"), Some(4));
    }
}
