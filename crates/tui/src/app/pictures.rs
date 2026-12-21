//! The pictures an operator's own rows carry, and the one key that opens one whole: which row is a
//! picture's, recorded by the draw rather than recomputed by the key, and the overlay Enter and a
//! click open. A thumbnail is a few dozen rows of a 40-column box; four fifths of the frame is not.

use super::*;
use letibot_transcript::{TranscriptItem, UserPart};

/// One picture the conversation drew, as the key and the click name it - and all of it read from
/// the row, so a click cannot name a picture that is not the one it was drawn for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PictureRef {
    /// The row that carries it - the only durable name a picture has.
    pub(crate) item_id: String,
    /// Which of the row's two spellings of a picture holds these bytes.
    pub(crate) body: PictureBody,
    /// The id the bytes were uploaded under (`ui::render::USER_PART` of the key, or a tool row's
    /// own for its media).
    pub(crate) id: u32,
    /// The box the conversation DREW it in, in cells - what the viewer adopts, so its first frame
    /// is a placement of bytes the terminal already holds.
    pub(crate) cells: (u32, u32),
    /// Pixels, when the header gave them - what the popup's box keeps its aspect from.
    pub(crate) px: (Option<u32>, Option<u32>),
    /// The PNG's own size, for the popup's edge.
    pub(crate) bytes: usize,
}

/// Where a row keeps a picture: the two spellings are one mechanism on two kinds of row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PictureBody {
    /// An operator row's `Image` part, by index, so two pictures in one prompt are two pictures.
    Part(usize),
    /// A tool result's own `media` - a call that read a picture, one to a row.
    Media,
}

impl App {
    /// Tell the head what the terminal speaks about pictures, beside `set_features` because it
    /// comes from the same environment. `Proto::of` and not `detect`: the capability query is a
    /// write and a bounded wait, a thing to do once before the head reads input.
    pub fn set_proto(&mut self, proto: rano::term::Proto) {
        if self.proto == proto {
            return;
        }
        // Whatever the old protocol held is deleted in the old protocol's terms: an id the
        // terminal was holding is memory nothing else can free once the rows that named it are
        // gone.
        for bytes in self.pictures.set_proto(proto) {
            self.image_uploads.push(bytes);
        }
        // Cards and a viewer placed in the old protocol's terms are deleted in those terms, and
        // placed again on the frame after the change.
        let old = self.proto;
        for card in self.media_cards.cards.values_mut() {
            if card.presented.is_some() {
                if let Some(c) = &card.canvas {
                    let del = c.delete(old);
                    if !del.is_empty() {
                        self.image_uploads.push(del);
                    }
                }
                card.presented = None;
            }
        }
        if let Some(v) = self.media_viewer.as_mut() {
            let del = v.canvas.delete(old);
            if !del.is_empty() {
                self.image_uploads.push(del);
            }
            v.presented = None;
        }
        self.proto = proto;
        // Another protocol is another terminal for the questions asked of it: the cell-size report
        // is worth asking again, and a placement written at the cursor belongs to the terminal that
        // was just forgotten.
        self.cell_asked = false;
        self.picture_fixed = None;
        if let Some(p) = self.edit_pane.as_mut() {
            p.ed.set_pictures(proto);
        }
        self.forward_editor_graphics();
        self.invalidate_history();
    }

    /// One kitty sequence as this terminal must receive it: each sequence in a DCS wrapper of its
    /// own, never a whole upload in one. tmux drops a passthrough DCS past its 1 MiB input buffer,
    /// so a picture wrapped whole arrives as nothing at all — silently, with its placeholder rows
    /// drawn over an image the terminal never got.
    pub(crate) fn wrap_picture(&self, seq: &[u8]) -> Vec<u8> {
        self.proto.wrap_stream(seq)
    }

    /// The pictures among the conversation rows on this window, as `(screen row, picture)`; the
    /// sibling of `file_rows_in`. A thumbnail is the LAST `rows` lines of its row's span, and the
    /// arithmetic is the renderer's own, because a box measured otherwise is not what was drawn.
    /// Two rows carry one: the operator's own prompt, as an `Image` part, and a tool result whose
    /// call read a picture, as its `media`.
    pub(crate) fn picture_rows_in(&self, start: usize, end: usize) -> Vec<(usize, PictureRef)> {
        let end = end.min(self.hist_lines.len());
        let mut out = Vec::new();
        for line in start..end {
            let i = self.spans.partition_point(|sp| sp.at <= line);
            let Some(sp) = i.checked_sub(1).map(|i| self.spans[i]) else {
                continue;
            };
            if line >= sp.at + sp.lines {
                continue;
            }
            let Some((it, item)) = self.items.get(sp.row).and_then(|it| {
                let item = it.item.as_ref()?;
                Some((it, item))
            }) else {
                continue;
            };
            match item {
                TranscriptItem::User {
                    parts,
                    speaker: letibot_transcript::Speaker::Operator,
                } => {
                    // From the row's last line backwards, one picture at a time: the renderer appends
                    // them in part order under the block, so the last picture is the row's last lines.
                    let mut back = sp.at + sp.lines;
                    for (k, p) in parts.iter().enumerate().rev() {
                        if !matches!(p, UserPart::Image { .. }) {
                            continue;
                        }
                        let Some((id, cols, rows, px)) =
                            crate::ui::render::user_picture_box(&it.item_id, k, self.cfg.width)
                        else {
                            continue;
                        };
                        let at = back.saturating_sub(rows as usize);
                        if line >= at && line < back {
                            out.push((
                                line - start,
                                PictureRef {
                                    item_id: it.item_id.clone(),
                                    body: PictureBody::Part(k),
                                    id,
                                    cells: (cols, rows),
                                    px,
                                    bytes: bytes_of(p),
                                },
                            ));
                            break;
                        }
                        back = at;
                    }
                }
                // A tool that read a picture draws it under its own card, at the box the upload
                // pass placed it in and only where the terminal can fill the placeholders - the
                // same three facts `tool_result_row_lines` draws from, read the same way. Where it
                // does not, the row is ONE summary line at the end of the card and that line is
                // the door.
                TranscriptItem::ToolResult { media: Some(m), .. } if m.mime == "image/png" => {
                    let (cols, rows) = if self.cfg.images {
                        rano::term::graphics::image_cells(
                            m.width,
                            m.height,
                            rano::term::graphics::image_box(self.cfg.width),
                        )
                    } else {
                        (0, 1)
                    };
                    // A row too short to have drawn the whole box did not draw the picture: the
                    // rows are the box's, not the card's header counting as one.
                    let (rows, back) = (rows as usize, sp.at + sp.lines);
                    if rows == 0 || sp.lines <= rows {
                        continue;
                    }
                    if line >= back - rows {
                        out.push((
                            line - start,
                            PictureRef {
                                item_id: it.item_id.clone(),
                                body: PictureBody::Media,
                                id: rano::term::graphics::image_id(&it.item_id),
                                cells: (cols, rows as u32),
                                px: (m.width, m.height),
                                bytes: m.bytes,
                            },
                        ));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Open a picture whole: the popup the change and the notice open in, with the picture cut to
    /// the frame and its bytes sent at that box (see `ui::diff_popup`'s `Picture` arm).
    pub(crate) fn open_picture(&mut self, r: &PictureRef) {
        let row = self
            .items
            .iter()
            .find(|it| it.item_id == r.item_id)
            .and_then(|it| it.item.as_ref());
        let bytes = match (row, r.body) {
            (Some(TranscriptItem::User { parts, .. }), PictureBody::Part(k)) => {
                match parts.get(k) {
                    Some(UserPart::Image {
                        media_type,
                        data_ref,
                    }) => Some((
                        media_type.clone(),
                        letibot_transcript::media::wire_payload(data_ref).to_string(),
                    )),
                    _ => None,
                }
            }
            (Some(TranscriptItem::ToolResult { media: Some(m), .. }), PictureBody::Media) => {
                Some((m.mime.clone(), m.wire_base64().to_string()))
            }
            _ => None,
        };
        let Some((media_type, png)) = bytes else {
            return;
        };
        self.open_popup(crate::app::diff_popup::PopupBody::Picture {
            id: r.id,
            png,
            media_type,
            px: r.px,
            bytes: r.bytes,
            source: None,
            whole: false,
        });
        // After the popup is open, because opening one closes the last and closing gives back what
        // that view held - this picture's bytes are not the previous view's to free. The box is the
        // one the conversation drew it in, so the terminal is already holding it at that size. A
        // picture the transcript drew as a summary line was never uploaded: the viewer uploads it.
        if self.images_sent.contains_key(&r.id) {
            self.pictures.adopt(r.id, r.cells);
        }
    }

    /// The newest openable row when it is an image tool result drawn as a summary line: ctrl-v
    /// opens the picture whole where the transcript could not draw it.
    pub(crate) fn newest_summary_picture(&self) -> Option<PictureRef> {
        if self.cfg.images {
            return None;
        }
        let id = self.newest_openable()?;
        let it = self.items.iter().find(|it| it.item_id == id)?;
        let Some(TranscriptItem::ToolResult { media: Some(m), .. }) = it.item.as_ref() else {
            return None;
        };
        (m.mime == "image/png").then(|| PictureRef {
            item_id: it.item_id.clone(),
            body: PictureBody::Media,
            id: rano::term::graphics::image_id(&it.item_id),
            cells: (0, 1),
            px: (m.width, m.height),
            bytes: m.bytes,
        })
    }

    /// The newest picture the last frame drew, by the row it is on - `Enter`'s answer where a
    /// click has a position and a key has none.
    pub(crate) fn newest_picture_ref(&self) -> Option<PictureRef> {
        self.picture_rows
            .last()
            .and_then(|(_, k)| self.picture_refs.get(*k))
            .cloned()
    }

    /// The box a picture is drawn at on the conversation: rano's INLINE rule (half the frame, 20
    /// to 80 columns) at the picture's shape - the same arithmetic `user_picture_box` and a tool
    /// row's thumbnail use. The viewer's `n` falls back to it when the terminal has never said how
    /// big its cell is, which is the only other size there is to offer; where it has, `n` is a true
    /// 1:1 ([`App::native_cells`]).
    pub(crate) fn inline_cells(px: (Option<u32>, Option<u32>), width: usize) -> (u32, u32) {
        rano::term::graphics::image_cells(px.0, px.1, rano::term::graphics::image_box(width))
    }

    /// The terminal's cell in device pixels, or `None` for one that has never said.
    pub fn cell_px(&self) -> Option<(u32, u32)> {
        self.cell_px
    }

    /// Whether this terminal takes pictures at all — what the head has before it asks one anything
    /// about them, since a query is a write to the glass and a terminal drawing no picture has no
    /// use for the answer.
    pub fn pictures_speak(&self) -> bool {
        self.proto.speaks()
    }

    /// Whether the cell-size report has been asked of this terminal. Once is enough: a cell does
    /// not change size when the window does.
    pub fn cell_asked(&self) -> bool {
        self.cell_asked
    }

    /// Say that it has been asked, so the head does not ask again every tick.
    pub fn mark_cell_asked(&mut self) {
        self.cell_asked = true;
    }

    /// The terminal's own answer to `CSI 16 t`. It beats the window size's number, which a HiDPI
    /// terminal may be reporting in logical pixels, and it arrives after any first frame was laid
    /// out — so a picture already open takes the box the real cell gives.
    pub fn report_cell_px(&mut self, px: (u32, u32)) {
        if px.0 == 0 || px.1 == 0 {
            return;
        }
        self.apply_cell_px(Some(px));
    }

    /// Tell the head what a cell of this terminal measures, in device pixels. It comes from
    /// `CSI 16 t` where the terminal answers it and from the window size where it fills that, and
    /// it is what the viewer's fit and its 1:1 are measured in: a Retina terminal's cell is not the
    /// twice-as-tall-as-wide square every box here was computed against, which is why a picture
    /// that filled a plain terminal stopped at a fraction of a HiDPI one.
    ///
    /// An answer that arrives after a picture is open still reaches it: the popup's layout is
    /// dropped, so the next frame takes the box the real cell gives and re-places the picture.
    pub fn set_cell_px(&mut self, px: Option<(u32, u32)>) {
        self.apply_cell_px(px.filter(|(w, h)| *w > 0 && *h > 0));
    }

    fn apply_cell_px(&mut self, px: Option<(u32, u32)>) {
        if self.cell_px == px {
            return;
        }
        self.cell_px = px;
        if let Some(p) = self.diff_popup.as_mut() {
            p.laid = None;
        }
        self.picture_fixed = None;
    }

    /// The box a picture fills in a pane `cols` by `rows` cells, in the cell the terminal was
    /// asked about (see [`App::set_cell_px`]): the PANE's box at the picture's shape, its width
    /// first and the pane's height when the shape is taller than that. Not `image_box`'s width,
    /// which is the thumbnail's own rule (half the frame, never over 80 columns): a viewer cut at
    /// that box draws the picture at the size the conversation already showed it.
    ///
    /// And NOT capped at `IMAGE_MAX_ROWS`. That constant is rano's row-mark table - thirty of the
    /// two hundred and ninety-seven diacritics the protocol lists - and a picture whose fit needed
    /// more than it was cut to it: the operator's 1287×909 in a Retina pane came out at 85×30 cells,
    /// about a third of the pane and the same number whatever the pane's width was. A box taller
    /// than the table is drawn by placing the picture at the cursor instead of on placeholders, so
    /// it is the pane's box and not the table's ([`App::sync_picture_fixed`]).
    ///
    /// `cell` is the terminal's own cell in device pixels where it has said ([`App::cell_px`]);
    /// `None` is the cell twice as tall as wide, which is what every box here was computed against
    /// before the head asked, and is still what a terminal that never answers gets.
    pub(crate) fn picture_cells(
        px: (Option<u32>, Option<u32>),
        cols: usize,
        rows: usize,
        cell: Option<(u32, u32)>,
    ) -> (u32, u32) {
        if cols == 0 || rows == 0 {
            return (0, 0);
        }
        let (cols, rows) = (cols as u32, rows as u32);
        let (cw, ch) = cell.unwrap_or((1, 2));
        let (Some(w), Some(h)) = (px.0.filter(|w| *w > 0), px.1.filter(|h| *h > 0)) else {
            // A header that gave no size: rano's guess is ten columns to three rows, over the pane.
            let guess = (cols * 3 / 10).max(1);
            return if guess <= rows {
                (cols, guess)
            } else {
                (
                    (((cols as u64 * rows as u64) / guess as u64).clamp(1, cols as u64)) as u32,
                    rows,
                )
            };
        };
        // The pane's width, and the rows that width takes at the picture's shape: `cols·cw` pixels
        // of the screen stand to `w` as `rows·ch` does to `h`.
        let r = ((cols as u64 * cw as u64 * h as u64).div_ceil(w as u64 * ch as u64)) as u32;
        if r <= rows {
            return (cols, r.max(1));
        }
        // Taller than the pane: as many columns as its rows leave the picture, and every one of its
        // rows. Floored, so a box is never wider than the shape the pane can hold.
        let c = ((rows as u64 * ch as u64 * w as u64) / (h as u64 * cw as u64))
            .clamp(1, cols as u64) as u32;
        (c, rows)
    }

    /// The pane's full width at the picture's own shape: every column of the pane and the rows
    /// that width takes in the terminal's cell, NOT cut to the pane's height - what the `whole`
    /// view scrolls, so a tall diagram is read at its width instead of shrunk into the box.
    pub(crate) fn natural_cells(
        px: (Option<u32>, Option<u32>),
        cols: usize,
        cell: Option<(u32, u32)>,
    ) -> (u32, u32) {
        if cols == 0 {
            return (0, 0);
        }
        let cols = cols as u32;
        let (cw, ch) = cell.unwrap_or((1, 2));
        let (Some(w), Some(h)) = (px.0.filter(|w| *w > 0), px.1.filter(|h| *h > 0)) else {
            return (cols, (cols * 3 / 10).max(1));
        };
        let r = ((cols as u64 * cw as u64 * h as u64).div_ceil(w as u64 * ch as u64)) as u32;
        (cols, r.max(1))
    }

    /// The source rectangle `(x, y, w, h)` in the picture's pixels that fills a box showing rows
    /// `scroll..scroll + visible` of a picture laid out over `rows` rows: the whole picture is
    /// nothing to crop, and the rest is the slice the scrolled view has on the screen.
    pub(crate) fn picture_crop(
        px: (Option<u32>, Option<u32>),
        rows: usize,
        scroll: usize,
        visible: usize,
    ) -> Option<(u32, u32, u32, u32)> {
        let (Some(w), Some(h)) = (px.0.filter(|w| *w > 0), px.1.filter(|h| *h > 0)) else {
            return None;
        };
        if rows == 0 || visible == 0 || (scroll == 0 && visible >= rows) {
            return None;
        }
        let visible = visible.min(rows.saturating_sub(scroll));
        let y = (h as u64 * scroll as u64 / rows as u64) as u32;
        let hh = ((h as u64 * visible as u64).div_ceil(rows as u64) as u32)
            .clamp(1, h.saturating_sub(y).max(1));
        Some((0, y, w, hh))
    }

    /// The picture at one pixel of the screen per pixel of the image - what `n` asks for, since a
    /// picture is drawn at the size its own pixels are when each of them lands in a pixel of the
    /// glass. `None` when the terminal has not said how big its cell is, or when a 1:1 box the pane
    /// cannot hold: a picture cut off is not a picture at its native size, and the fit is what the
    /// pane has.
    pub(crate) fn native_cells(
        px: (Option<u32>, Option<u32>),
        cols: usize,
        rows: usize,
        cell: Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        let (cw, ch) = cell?;
        let w = px.0.filter(|w| *w > 0)?;
        let h = px.1.filter(|h| *h > 0)?;
        let (c, r) = (
            (w as u64).div_ceil(cw as u64),
            (h as u64).div_ceil(ch as u64),
        );
        if c == 0 || r == 0 || c > cols as u64 || r > rows as u64 {
            return None;
        }
        Some((c as u32, r as u32))
    }
}

/// A picture's size in bytes, out of its `data:` reference: the base64's own arithmetic and no
/// decode. The popup's edge says how big the picture is, and decoding a megabyte to count it
/// would be a number this head paid for.
fn bytes_of(part: &UserPart) -> usize {
    let UserPart::Image { data_ref, .. } = part else {
        return 0;
    };
    let b64 = letibot_transcript::media::wire_payload(data_ref);
    let pad = b64.ends_with('=') as usize + b64.ends_with("==") as usize;
    (b64.len() / 4) * 3 - pad.min(2)
}
