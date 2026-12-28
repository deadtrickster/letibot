//! The composer's image chips as thumbnails: a picture's bytes go to the terminal ONCE when the
//! chip goes in, placeholder rows drawn above the composer box say where it belongs, and the id
//! is deleted when the chip is. The rows are ordinary text, which is what lets the thumbnail
//! survive a scroll and a redraw; the bytes cross a tmux only as DCS passthrough. A terminal
//! that speaks no kitty graphics gets today's text chip and no bytes at all.

use std::collections::BTreeSet;

use letibot_sessionlog::protocol::AttachmentKind;

use super::*;

/// The cell box one chip's thumbnail fits in: small enough to hang on the composer without
/// moving the reader's page more than it must, big enough to say what was pasted.
const THUMB_COLS: u32 = 16;
const THUMB_ROWS: u32 = 4;
/// The thumbnail's pixel cap: the PNG the terminal is handed is no bigger than this however
/// large the paste was. The file on disk keeps its full bytes for the model; the terminal is
/// only ever asked to hold a thumbnail.
const THUMB_MAX_PX: (u32, u32) = (320, 160);
/// Pixels a decode is asked for at all. The decode streams row by row, so this bounds the
/// time a paste costs the loop, not the memory; past it the chip stays text.
const MAX_DECODE_PIXELS: u64 = 24_000_000;
/// A chip's file past this is not read for a thumbnail at all.
const MAX_READ_BYTES: u64 = 32 * 1024 * 1024;

/// One chip's picture as the terminal holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChipThumb {
    /// The chip's text and path: what the ledger entry lives and dies by. The text alone would
    /// let a later paste that inherits a deleted chip's number inherit its picture.
    key: (String, String),
    /// The id the bytes went in under, and the cell box the placeholders draw.
    id: u32,
    cols: u32,
    rows: u32,
}

/// What the head holds about the composer's picture chips between two frames.
#[derive(Debug, Default)]
pub(crate) struct ChipThumbs {
    /// Live thumbnails, in chip order — the order the strip draws them in.
    live: Vec<ChipThumb>,
    /// Chips whose bytes would not make a thumbnail. One attempt per chip, so a file that is
    /// gone is not read again every frame; the set is pruned to the chips that still live.
    skipped: BTreeSet<(String, String)>,
}

impl ChipThumbs {
    /// Forget everything: another protocol is another terminal, and it holds none of these.
    pub(crate) fn forget(&mut self) {
        self.live.clear();
        self.skipped.clear();
    }
}

impl App {
    /// Make the terminal's picture memory match the composer's chips: every image chip whose
    /// bytes decode is sent once under a content id with a virtual placement, and every id
    /// whose chip is gone is deleted. The frame that runs this is the frame that draws
    /// [`App::chip_strip`], so a chip and its thumbnail appear and disappear together.
    pub(crate) fn sync_chip_thumbs(&mut self) {
        let mut next: Vec<ChipThumb> = Vec::new();
        for chip in &self.chips {
            let a = &chip.attachment;
            if a.kind != AttachmentKind::Image || a.media_type != "image/png" {
                continue;
            }
            let key = (chip.text.clone(), a.path.clone());
            if let Some(held) = self.chip_thumbs.live.iter().find(|t| t.key == key) {
                next.push(held.clone());
                continue;
            }
            if self.chip_thumbs.skipped.contains(&key) {
                continue;
            }
            match read_chip_thumbnail(&a.path) {
                None => {
                    self.chip_thumbs.skipped.insert(key);
                }
                Some((w, h, png)) => {
                    // Bytes, not the path: the same picture pasted twice is one terminal image
                    // even though the clipboard save gives each paste its own file.
                    let id = rano::term::graphics::content_id("", &png);
                    let (cols, rows) = thumb_cells(w, h);
                    // The same file pasted twice is one picture the terminal draws twice: the
                    // bytes went with the first chip and the placeholders name the same id.
                    if !next.iter().any(|t| t.id == id) {
                        let b64 = letibot_transcript::media::encode_base64(&png);
                        let upload = rano::term::graphics::image_upload(id, &b64);
                        self.image_uploads.push(self.wrap_picture(&upload));
                        let place = rano::term::graphics::image_place(id, cols, rows);
                        self.image_uploads.push(self.wrap_picture(&place));
                    }
                    next.push(ChipThumb {
                        key,
                        id,
                        cols,
                        rows,
                    });
                }
            }
        }
        // Every id whose chip is gone leaves the terminal with it; one shared by a chip that
        // stays is kept.
        for held in &self.chip_thumbs.live {
            if !next.iter().any(|n| n.id == held.id) {
                let del = rano::term::graphics::image_delete(held.id);
                self.image_uploads.push(self.wrap_picture(&del));
            }
        }
        let keys: BTreeSet<(String, String)> = self
            .chips
            .iter()
            .map(|c| (c.text.clone(), c.attachment.path.clone()))
            .collect();
        self.chip_thumbs.skipped.retain(|k| keys.contains(k));
        self.chip_thumbs.live = next;
    }

    /// The rows the thumbnails draw: placeholder blocks side by side in chip order, cut off at
    /// the frame's width — a chip whose block does not fit stays the text chip it always was,
    /// and its bytes stay in the terminal in case the window widens.
    pub(crate) fn chip_strip(&self, w: usize) -> Vec<String> {
        let mut blocks: Vec<(u32, Vec<String>)> = Vec::new();
        let mut used = 0usize;
        for t in &self.chip_thumbs.live {
            let need = t.cols as usize + usize::from(!blocks.is_empty());
            if used + need > w {
                break;
            }
            used += need;
            blocks.push((
                t.cols,
                rano::term::graphics::image_rows(t.id, t.cols, t.rows),
            ));
        }
        let height = blocks.iter().map(|(_, r)| r.len()).max().unwrap_or(0);
        let mut out = Vec::with_capacity(height);
        for y in 0..height {
            let mut line = String::new();
            for (k, (cols, rows)) in blocks.iter().enumerate() {
                if k > 0 {
                    line.push(' ');
                }
                match rows.get(y) {
                    Some(s) => line.push_str(s),
                    None => line.push_str(&" ".repeat(*cols as usize)),
                }
            }
            out.push(line);
        }
        out
    }
}

/// A chip's file as a thumbnail, or `None` — the text chip: a file that cannot be read, a
/// paste too big to be worth decoding on the frame, and bytes that do not decode at all.
fn read_chip_thumbnail(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_READ_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    chip_thumbnail(&bytes)
}

/// Decode, box-sample down into [`THUMB_MAX_PX`] when larger, re-encode as an RGBA PNG.
/// Always re-encodes: the bytes handed to the terminal are ones this function produced, so a
/// file that only announces itself as a PNG never reaches it. The decode streams row by row,
/// so a 4K paste costs time - bounded by [`MAX_DECODE_PIXELS`] - and not a second image.
pub(crate) fn chip_thumbnail(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    // One output shape for every input: 8-bit channels, alpha where the file had one.
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
        return None;
    }
    // An interlaced file hands its rows over in passes rather than top to bottom, which this
    // walk is not; no screenshot paste is interlaced and one that is keeps its text chip.
    if info.interlaced {
        return None;
    }
    let (colour, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight {
        return None;
    }
    let channels: usize = match colour {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        _ => return None,
    };
    let (tw, th) = fit_px(w, h);
    // Box-sample: each source row falls in exactly one target row (`th <= h` by `fit_px`), and
    // each target column takes the mean of the source columns under it. Sums are u64 because a
    // 24-megapixel paste onto one cell would overflow a u32 lane.
    let cells = tw as usize * th as usize;
    let mut acc = vec![0u64; cells * 4];
    let mut cnt = vec![0u32; cells];
    let mut y = 0u32;
    while let Some(row) = reader.next_row().ok()? {
        let data = row.data();
        if data.len() < channels * w as usize {
            return None;
        }
        let ty = ((y as usize * th as usize) / h as usize).min(th as usize - 1);
        for tx in 0..tw as usize {
            let x0 = tx * w as usize / tw as usize;
            let x1 = ((tx + 1) * w as usize / tw as usize).max(x0 + 1);
            let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
            for px in data[channels * x0..channels * x1].chunks_exact(channels) {
                let (pr, pg, pb, pa) = match channels {
                    4 => (px[0], px[1], px[2], px[3]),
                    3 => (px[0], px[1], px[2], 255),
                    2 => (px[0], px[0], px[0], px[1]),
                    _ => (px[0], px[0], px[0], 255),
                };
                r += u64::from(pr);
                g += u64::from(pg);
                b += u64::from(pb);
                a += u64::from(pa);
            }
            let at = ty * tw as usize + tx;
            acc[at * 4] += r;
            acc[at * 4 + 1] += g;
            acc[at * 4 + 2] += b;
            acc[at * 4 + 3] += a;
            cnt[at] += (x1 - x0) as u32;
        }
        y += 1;
    }
    let mut rgba = Vec::with_capacity(cells * 4);
    for cell in 0..cells {
        let n = u64::from(cnt[cell].max(1));
        for k in 0..4 {
            rgba.push((acc[cell * 4 + k] / n).min(255) as u8);
        }
    }
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, tw, th);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    Some((tw, th, encoded))
}

/// The thumbnail's pixel size: the picture as it is when already inside the cap, else the
/// largest aspect-true fit within it.
fn fit_px(w: u32, h: u32) -> (u32, u32) {
    if w <= THUMB_MAX_PX.0 && h <= THUMB_MAX_PX.1 {
        return (w, h);
    }
    let s =
        (f64::from(THUMB_MAX_PX.0) / f64::from(w)).min(f64::from(THUMB_MAX_PX.1) / f64::from(h));
    (
        (f64::from(w) * s).round().max(1.0) as u32,
        (f64::from(h) * s).round().max(1.0) as u32,
    )
}

/// The cell box a `w`x`h` thumbnail draws in: [`rano::term::graphics::image_cells`]' aspect at
/// [`THUMB_COLS`], cut to [`THUMB_ROWS`] tall so a row of chips cannot eat the frame. The
/// terminal fits the picture into the box it is given, so a cut box letterboxes rather than
/// stretches.
pub(crate) fn thumb_cells(w: u32, h: u32) -> (u32, u32) {
    let (cols, rows) = rano::term::graphics::image_cells(Some(w), Some(h), THUMB_COLS);
    if rows <= THUMB_ROWS {
        return (cols, rows.max(1));
    }
    let cols = ((cols as u64 * u64::from(THUMB_ROWS)) / u64::from(rows.max(1))).max(1) as u32;
    (cols.min(THUMB_COLS), THUMB_ROWS)
}
