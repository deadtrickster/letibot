//! What the terminal holds of the conversation's pictures, kept to what each finished frame shows.
//! The frame decides and not a place in the list of rows: rows arrive without their bodies, are
//! spliced in at the front and get new ids after a fork, and a picture's cells draw blank until the
//! terminal has both its bytes and its placement.

use std::collections::{BTreeSet, HashMap};

use letibot_transcript::{TranscriptItem, UserPart, blob, media};

use super::*;

/// Decoded bytes this head lets the terminal hold for it. Kitty and Ghostty stop at 320 MB and
/// then drop pictures without a word, unplaced ones first.
const HOLD_BYTES: u64 = 192 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct Glass {
    /// The box each picture is placed at now, by image id.
    placed: HashMap<u32, (u32, u32)>,
    /// The frame that last showed each picture: the order they are let go in.
    seen: HashMap<u32, u64>,
    frame: u64,
    /// The size of the last frame. Another size is an erased screen (`CSI 2J`).
    size: (usize, usize),
    /// Rows whose pictures the renderer was told about, with a stamp of what was read: ids repeat
    /// from one session to the next.
    read: HashMap<String, usize>,
}

impl Glass {
    pub(crate) fn is_placed(&self, id: u32) -> bool {
        self.placed.contains_key(&id)
    }
}

/// The picture ids a frame's placeholder cells name: the foreground in force at each of them.
pub(crate) fn placeholder_ids(frame: &[String]) -> BTreeSet<u32> {
    const CELL: char = '\u{10EEEE}';
    let mut ids = BTreeSet::new();
    for line in frame.iter().filter(|l| l.contains(CELL)) {
        let mut fg = None;
        // Each piece after the first starts with an SGR's parameters, or with another CSI's.
        for (k, piece) in line.split("\x1b[").enumerate() {
            let mut text = piece;
            if k > 0
                && let Some(end) = piece.find(|c: char| ('@'..='~').contains(&c))
            {
                if piece[end..].starts_with('m') {
                    fg = sgr_foreground(&piece[..end], fg);
                }
                text = &piece[end + 1..];
            }
            if text.contains(CELL)
                && let Some(id) = fg
            {
                ids.insert(id);
            }
        }
    }
    ids
}

/// The 24-bit foreground after one SGR's parameters, given the one before it.
fn sgr_foreground(params: &str, mut fg: Option<u32>) -> Option<u32> {
    let mut p = params.split(';');
    while let Some(code) = p.next() {
        match code {
            "" | "0" | "39" => fg = None,
            "38" | "48" | "58" => {
                let rgb = match p.next() {
                    Some("2") => {
                        let mut byte = || p.next().and_then(|v| v.parse::<u8>().ok());
                        match (byte(), byte(), byte()) {
                            (Some(r), Some(g), Some(b)) => Some(u32::from_be_bytes([0, r, g, b])),
                            _ => None,
                        }
                    }
                    Some("5") => {
                        p.next();
                        None
                    }
                    _ => None,
                };
                if code == "38" {
                    fg = rgb;
                }
            }
            _ => {}
        }
    }
    fg
}

/// A row's `data:` reference or blob name as the base64 the terminal takes; `None` while no store
/// here has the bytes.
fn payload(data_ref: &str, named: Option<&str>) -> Option<String> {
    match blob::data_ref_blob(data_ref).or(named.filter(|_| data_ref.is_empty())) {
        Some(id) => blob::base64_of(id),
        None => Some(media::wire_payload(data_ref).to_string()),
    }
    .filter(|b| !b.is_empty())
}

type Px = (Option<u32>, Option<u32>);

impl App {
    /// Tell the renderer about the pictures a reply or a prompt names, before the frame is drawn:
    /// it reads a registry and never the disk. A row whose body has not arrived is passed over and
    /// read when it has one, so it cannot hold up the rows after it.
    pub(crate) fn register_pictures(&mut self) {
        let mut fresh = Vec::new();
        for (at, it) in self.items.iter().enumerate() {
            let stamp = match it.item.as_ref() {
                Some(TranscriptItem::Assistant { text, .. }) => text.len(),
                Some(TranscriptItem::User { parts, .. }) => {
                    let of = |p: &UserPart| match p {
                        UserPart::Image { data_ref, .. } => 1 + data_ref.len(),
                        _ => 1,
                    };
                    parts.iter().map(of).sum()
                }
                _ => continue,
            };
            if self.glass.read.get(&it.item_id) != Some(&stamp) {
                fresh.push((at, stamp));
            }
        }
        let mut changed = false;
        for (at, stamp) in fresh {
            let it = &self.items[at];
            self.glass.read.insert(it.item_id.clone(), stamp);
            match it.item.as_ref() {
                Some(TranscriptItem::Assistant { text, .. }) if text.contains("![") => {
                    for (_, target) in crate::ui::render::markdown_images(text) {
                        let Some(m) = self.read_local_png(&target) else {
                            continue;
                        };
                        let id =
                            rano::term::graphics::image_id(&format!("{}#{target}", it.item_id));
                        let image = (id, m.width, m.height);
                        crate::ui::render::remember_reply_image(&it.item_id, &target, image);
                        changed = true;
                    }
                }
                Some(TranscriptItem::User { parts, .. }) => {
                    for (k, p) in parts.iter().enumerate() {
                        let UserPart::Image {
                            media_type,
                            data_ref,
                        } = p
                        else {
                            continue;
                        };
                        if media_type != "image/png" {
                            continue;
                        }
                        let (w, h) = media::size_of_data_ref(data_ref);
                        let id = user_picture_id(&it.item_id, k);
                        crate::ui::render::remember_user_image(&it.item_id, k, (id, w, h));
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.invalidate_history();
        }
    }

    /// Make the terminal's pictures match a finished frame: one it shows is sent if the terminal
    /// lacks it and placed if it is not at this box, and one that left the frame loses its
    /// placement and keeps its bytes. A frame that moved nothing in or out writes nothing.
    pub(crate) fn sync_pictures(&mut self, frame: &[String]) {
        if !self.cfg.images {
            return;
        }
        self.glass.frame += 1;
        let shown = placeholder_ids(frame);
        // A picture the open viewer holds is the viewer's to place, at a box of its own.
        let viewed = self.viewed_pictures();
        let left: Vec<u32> = self
            .glass
            .placed
            .keys()
            .filter(|id| !shown.contains(id) && !viewed.contains(id))
            .copied()
            .collect();
        for id in left {
            self.glass.placed.remove(&id);
            // One that is not in the book was deleted whole by whoever took it out.
            if self.images_sent.contains_key(&id) {
                let off = format!("\x1b_Ga=d,d=i,i={id},q=2\x1b\\");
                self.image_uploads.push(self.wrap_picture(off.as_bytes()));
            }
        }
        for &id in shown.difference(&viewed) {
            self.glass.seen.insert(id, self.glass.frame);
            if self.images_sent.contains_key(&id) {
                if self.thumbnail_cells(id) != self.glass.placed.get(&id).copied() {
                    self.place_picture(id);
                }
            } else if let Some((px, b64)) = self.picture_source(id) {
                self.send_picture(id, px, &b64);
            }
        }
        self.bound_pictures(&shown, &viewed);
    }

    /// The one way a conversation picture's bytes go out: sent once, then placed at its box.
    pub(crate) fn send_picture(&mut self, id: u32, px: Px, b64: &str) {
        if b64.is_empty() || self.images_sent.contains_key(&id) {
            return;
        }
        self.images_sent.insert(id, px);
        let upload = rano::term::graphics::image_upload(id, b64);
        self.image_uploads.push(self.wrap_picture(&upload));
        self.place_picture(id);
    }

    fn place_picture(&mut self, id: u32) {
        let Some(cells) = self.thumbnail_cells(id) else {
            return;
        };
        let place = match self.mermaid.picture_px(id) {
            Some(px) => self.mermaid_card_place(id, px),
            None => self.wrap_picture(&rano::term::graphics::image_place(id, cells.0, cells.1)),
        };
        self.image_uploads.push(place);
        self.glass.placed.insert(id, cells);
    }

    /// The pixels and base64 behind an image id, from whichever part of the head draws it. `None`
    /// is a picture that is not the conversation's, or whose bytes are not here yet.
    fn picture_source(&self, id: u32) -> Option<(Px, String)> {
        if let Some((px, png)) = self.mermaid.picture_png(id) {
            return Some(((Some(px.0), Some(px.1)), png.to_string()));
        }
        if let Some((px, png)) = self.pdf.picture_png(id) {
            return Some(((Some(px.0), Some(px.1)), png.to_string()));
        }
        if let Some((px, png)) = self.media.picture_png(id) {
            return Some(((Some(px.0), Some(px.1)), png));
        }
        if let Some(target) = crate::ui::render::reply_image_target(id) {
            let m = self.read_local_png(&target)?;
            return Some(((m.width, m.height), payload(&m.data_ref, None)?));
        }
        self.items.iter().rev().find_map(|it| match &it.item {
            Some(TranscriptItem::ToolResult { media: Some(m), .. })
                if m.mime == "image/png" && rano::term::graphics::image_id(&it.item_id) == id =>
            {
                Some((
                    (m.width, m.height),
                    payload(&m.data_ref, m.blob.as_deref())?,
                ))
            }
            Some(TranscriptItem::User { parts, .. }) => {
                parts.iter().enumerate().find_map(|(k, p)| match p {
                    UserPart::Image {
                        media_type,
                        data_ref,
                    } if media_type == "image/png" && user_picture_id(&it.item_id, k) == id => {
                        Some((media::size_of_data_ref(data_ref), payload(data_ref, None)?))
                    }
                    _ => None,
                })
            }
            _ => None,
        })
    }

    /// The viewer closed and placed picture `id` back at its thumbnail's box.
    pub(crate) fn note_thumbnail_back(&mut self, id: u32) {
        if let Some(cells) = self.thumbnail_cells(id) {
            self.glass.placed.insert(id, cells);
        }
    }

    fn viewed_pictures(&self) -> BTreeSet<u32> {
        self.pictures.held().into_iter().map(|(id, _)| id).collect()
    }

    /// Free the pictures shown longest ago until the rest are inside [`HOLD_BYTES`]. Freed here
    /// and not by the terminal, so the book stays true and the next frame to show one sends it.
    fn bound_pictures(&mut self, shown: &BTreeSet<u32>, viewed: &BTreeSet<u32>) {
        let size = |px: &Px| 4 * u64::from(px.0.unwrap_or(1024)) * u64::from(px.1.unwrap_or(1024));
        let mut held: u64 = self.images_sent.values().map(size).sum();
        if held <= HOLD_BYTES {
            return;
        }
        let mut off: Vec<(u64, u32)> = self
            .images_sent
            .keys()
            .filter(|id| !shown.contains(id) && !viewed.contains(id))
            .map(|id| (self.glass.seen.get(id).copied().unwrap_or(0), *id))
            .collect();
        off.sort_unstable();
        for (_, id) in off {
            if held <= HOLD_BYTES {
                return;
            }
            if let Some(px) = self.images_sent.remove(&id) {
                held -= size(&px);
            }
            self.glass.seen.remove(&id);
            self.glass.placed.remove(&id);
            let del = rano::term::graphics::image_delete(id);
            self.image_uploads.push(self.wrap_picture(&del));
        }
    }

    /// A frame at another size erases the screen, and Ghostty frees every unplaced picture with
    /// it: those are forgotten here, so the next frame to show one sends it again.
    pub(crate) fn note_frame_size(&mut self, size: (usize, usize)) {
        let before = std::mem::replace(&mut self.glass.size, size);
        if before == size || before == (0, 0) {
            return;
        }
        let viewed = self.viewed_pictures();
        let placed = &self.glass.placed;
        self.images_sent
            .retain(|id, _| placed.contains_key(id) || viewed.contains(id));
        self.forget_cursor_picture();
    }

    /// The viewer's picture at the cursor is erased with the screen, bytes and all, so the viewer
    /// starts over with an empty book.
    fn forget_cursor_picture(&mut self) {
        if self.picture_fixed.take().is_some() {
            self.pictures = rano::term::Pictures::new(self.proto);
        }
    }

    /// Take the terminal to hold nothing: Ctrl-L, or a screen entered again. It may be another
    /// terminal than the one the pictures went to, which a tmux client that reattached is.
    pub(crate) fn forget_pictures(&mut self) {
        let viewed = self.viewed_pictures();
        self.images_sent.retain(|id, _| viewed.contains(id));
        self.glass.placed.clear();
        self.chip_thumbs.forget();
        self.picture_fixed = None;
        self.pictures = rano::term::Pictures::new(self.proto);
    }
}

/// The id a prompt's picture is sent under: the row's, and the part's index.
fn user_picture_id(item_id: &str, part: usize) -> u32 {
    rano::term::graphics::image_id(&format!("{item_id}#{}{part}", crate::ui::render::USER_PART))
}
