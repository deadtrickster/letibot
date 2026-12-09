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
        self.proto = proto;
        if let Some(p) = self.edit_pane.as_mut() {
            p.ed.set_pictures(proto);
        }
        self.forward_editor_graphics();
        self.invalidate_history();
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
                // same three facts `tool_result_row_lines` draws from, read the same way.
                TranscriptItem::ToolResult { media: Some(m), .. }
                    if self.cfg.images && m.mime == "image/png" =>
                {
                    let (cols, rows) = rano::term::graphics::image_cells(
                        m.width,
                        m.height,
                        rano::term::graphics::image_box(self.cfg.width),
                    );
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
        });
        // After the popup is open, because opening one closes the last and closing gives back what
        // that view held - this picture's bytes are not the previous view's to free. The box is the
        // one the conversation drew it in, so the terminal is already holding it at that size.
        self.pictures.adopt(r.id, r.cells);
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
    /// row's thumbnail use. The viewer's `n` returns to it, so a reader can compare the pane's fit
    /// with the size the transcript shows; a cell's size in pixels is not a number this head has,
    /// so this is the only other size there is to offer.
    pub(crate) fn inline_cells(px: (Option<u32>, Option<u32>), width: usize) -> (u32, u32) {
        rano::term::graphics::image_cells(px.0, px.1, rano::term::graphics::image_box(width))
    }

    /// The box a picture fills in a pane `cols` by `rows` cells: the PANE's width at the picture's
    /// shape, narrowed to the pane's height when the shape is taller than that. Not `image_box`'s
    /// width, which is the thumbnail's own rule (half the frame, never over 80 columns): a viewer
    /// cut at that box draws the picture at the size the conversation already showed it. A picture
    /// smaller than the pane fills the box too - a cell's size in pixels is not a number this head
    /// has, so there is no native size to keep.
    pub(crate) fn picture_cells(
        px: (Option<u32>, Option<u32>),
        cols: usize,
        rows: usize,
    ) -> (u32, u32) {
        use rano::term::graphics::{IMAGE_MAX_ROWS, image_cells};
        // rano names a diacritic per row and the table has thirty: that is the protocol's ceiling.
        let (cols, rows) = (cols as u32, (rows as u32).min(IMAGE_MAX_ROWS));
        if cols == 0 || rows == 0 {
            return (0, 0);
        }
        let (c, r) = image_cells(px.0, px.1, cols);
        if r <= rows {
            return (c, r);
        }
        // Taller than the pane: as many columns as its rows leave the picture, and the rows those
        // take - a cell is twice as tall as wide, so `cols` to `2·rows` is the width to the height.
        let (w, h) = (px.0.filter(|w| *w > 0), px.1.filter(|h| *h > 0));
        let c = match (w, h) {
            (Some(w), Some(h)) => 2 * rows as u64 * w as u64 / h as u64,
            // A size the header did not give: rano's guess is ten columns to three rows.
            _ => c as u64 * rows as u64 / r as u64,
        }
        .clamp(1, c as u64) as u32;
        let r = match (w, h) {
            (Some(w), Some(h)) => (c as u64 * h as u64).div_ceil(2 * w as u64),
            _ => (c as u64 * r as u64).div_ceil(cols as u64),
        } as u32;
        (c, r.min(rows))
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
