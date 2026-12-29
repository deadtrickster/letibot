//! The diff popup, drawn: an edge naming the file and the change, the whole file as a diff, and an
//! edge with the popup's own keys. See `app::diff_popup`.

use crate::app::diff_popup::{PictureView, PopupBody};
use crate::app::*;
use crate::ui::render::{path_span, path_span_at};
use crate::ui::rows::row;
use rano::render::{Line, Span, Style};
use rano::style::Role;

impl App {
    /// The popup in the conversation's rectangle, `room` rows of `w` columns exactly, its top-left
    /// cell at `(x, y)` — which the picture viewer needs: a box the row-mark table cannot reach is
    /// placed at the cursor, so the cell its first picture row is drawn in is where the picture
    /// goes. See [`App::sync_picture_fixed`].
    pub(crate) fn diff_popup_rows(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        room: usize,
    ) -> Vec<String> {
        let palette = self.cfg.palette();
        let Some(what) = self.diff_popup.as_ref().map(|p| p.body.clone()) else {
            return Vec::new();
        };
        let split = self.diff_split;
        // The body is two columns in from each side, so the rows read as inside the box. No
        // floor wider than the box: `max(20)` overflowed every row below ~24 columns.
        let inner = w.saturating_sub(4).max(1);
        // With a decision open the card has ↑↓ and Home/End (`key_diff_popup` yields them),
        // so the edge offers only the keys that still scroll the popup.
        let deciding = !self.open.is_empty();
        let native = self.diff_popup.as_ref().is_some_and(|p| p.native);
        let whole = matches!(&what, PopupBody::Picture { whole: true, .. });
        let view = PictureView::of(native, whole);
        let laid_before = self.diff_popup.as_ref().and_then(|p| p.laid.as_ref());
        // A picture is cut to the pane's HEIGHT as well as its width (`App::picture_box`), so a
        // frame whose room moved - or a view asked for another box - lays it out again.
        let outgrown = match (&what, laid_before) {
            (PopupBody::Picture { px, .. }, Some(l)) if !l.rows.is_empty() => {
                self.picture_layout_box(*px, view, inner, room.saturating_sub(2))
                    != (l.rows[0].width() as u32, l.rows.len() as u32)
            }
            _ => false,
        };
        // The summary view's text MOVES under it - that is the whole of what it is for - so its
        // layout is taken again every frame. What it lays out is one bounded tail or one record, and
        // a cache keyed on the width would draw the tail the view opened on for a whole minute.
        let live = matches!(&what, PopupBody::Summary | PopupBody::Media { .. });
        let stale =
            laid_before.is_none_or(|l| l.width != inner || l.split != split) || outgrown || live;
        if stale {
            let laid = match &what {
                PopupBody::Change(file) => self.diff_popup_layout(file, inner),
                PopupBody::Notice {
                    text, jobs, answer, ..
                } => self.notice_popup_layout(text, jobs, answer.as_deref(), inner),
                PopupBody::Preview { text, .. } => self.preview_popup_layout(text, inner),
                PopupBody::Summary => self.summary_popup_layout(inner),
                PopupBody::Picture { id, png, px, .. } => {
                    self.picture_popup_layout(*id, png, *px, view, inner, room.saturating_sub(2))
                }
                PopupBody::Media { key } => self.media_popup_layout(key, inner),
            };
            if let Some(p) = self.diff_popup.as_mut() {
                p.laid = Some(laid);
            }
        }
        let (body, body_rows_len, body_cols) = {
            let p = self.diff_popup.as_mut().expect("checked above");
            let laid = p.laid.as_ref().expect("laid out above");
            let note_rows = usize::from(laid.note.is_some());
            let body = room.saturating_sub(2 + note_rows);
            p.room = body;
            let max = laid.rows.len().saturating_sub(body);
            // On the first change, with a little of what comes before it: the reader opened the
            // popup to see the change, and two lines above it say where in the file they are.
            if !p.placed {
                p.scroll = laid.first.saturating_sub(2).min(max);
                p.placed = true;
            }
            let before = p.scroll;
            p.scroll = p.scroll.min(max);
            // A view of a text that is still arriving follows its own end, which is the newest line
            // of the tail; `before == max` is `End`'s own position, and a reader who scrolled up
            // from it is left exactly where they were. See `DiffPopup::follow`.
            if live {
                if before >= max || p.scroll >= max {
                    p.follow = true;
                }
                if p.follow {
                    p.scroll = max;
                }
            }
            let (rows, cols) = (
                laid.rows.len(),
                laid.rows.first().map(|l| l.width()).unwrap_or(0),
            );
            (body, rows, cols)
        };
        // The picture's bytes, for the box this frame draws it in and the rows the scroll put on
        // the screen. A box the row-mark table reaches is a placement on the frame's placeholder
        // cells; a taller one - the whole view of a diagram - is placed at the cursor over the
        // blank rows, cropped to the slice that is visible. Both calls are no-ops when the box,
        // the cell and the crop are what the terminal already holds.
        if let PopupBody::Picture { id, png, px, .. } = &what
            && body_rows_len > 0
            && body_cols > 0
        {
            if self.picture_at_cursor(body_rows_len as u32) {
                let scroll = self.diff_popup.as_ref().map_or(0, |p| p.scroll);
                let visible = body.min(body_rows_len.saturating_sub(scroll));
                let crop = Self::picture_crop(*px, body_rows_len, scroll, visible);
                let note = self
                    .diff_popup
                    .as_ref()
                    .and_then(|p| p.laid.as_ref())
                    .is_some_and(|l| l.note.is_some());
                self.sync_picture_fixed(
                    *id,
                    png,
                    (body_cols as u32, visible as u32),
                    (y + 1 + usize::from(note), x + 2),
                    crop,
                );
            } else {
                let want = Some(rano::term::Picture::from_base64(
                    *id,
                    png,
                    (body_cols as u32, body_rows_len as u32),
                ));
                self.sync_picture_popup(want);
            }
        }
        // Where the viewer's picture goes: the body's top-left cell and its box. The clock lays
        // the canvas out to it and places the picture there at the cursor.
        if matches!(&what, PopupBody::Media { .. })
            && let Some(v) = self.media_viewer.as_mut()
        {
            v.area = Some(crate::app::media::ViewerArea {
                row: y as u32 + 1,
                col: x as u32 + 2,
                cols: inner as u32,
                rows: body as u32,
            });
        }
        // The file's path, as a link the terminal opens (OSC 8) where it speaks it: this edge names
        // the file the change is in, and a printed path that cannot be clicked is the report this
        // answers. The link carries the line the change is at, so what opens is the change and not
        // the top of the file. With no links the span is the same span, in the register it was
        // drawn in.
        let (title, keys) = match &what {
            PopupBody::Change(file) => (
                Line::new(vec![
                    path_span_at(
                        self.cfg.links.as_deref(),
                        &file.path,
                        file.line,
                        Style::of(Role::Strong),
                    ),
                    Span::raw(format!(" · the change at line {}", file.line)),
                ]),
                // The switch belongs where a change is read. `/diff` is the verb, and naming
                // both ways it draws is what a reader had to be told from another screen; the hint
                // is a button, so it opens that picker where the change is.
                format!(
                    "{} · /diff split|unified",
                    if deciding {
                        "esc closes · pgup/pgdn · ctrl-] edits it"
                    } else {
                        "esc closes · ↑↓ pgup/pgdn home/end · ctrl-] edits it"
                    }
                ),
            ),
            // A notice names its jobs on the edge, the way a change names its file; a card names
            // what it is about - a red target's the target and the tip in the alarm's register, a
            // review's the branch and the verdict in the verdict's (`line_cards`).
            PopupBody::Notice {
                jobs, text, title, ..
            } if jobs.is_empty() => {
                // The title is the card's, whichever card drew the line: the opener's
                // when it knew it, a reader's, or the fallback's - never a bare `notice` in red.
                let (title, role) = title
                    .clone()
                    .or_else(|| crate::ui::transcript::line_cards::popup_title(text))
                    .unwrap_or_else(|| {
                        let first = crate::ui::transcript::notice_card::notices(text)[0];
                        let c = crate::ui::transcript::notice_card::session_notice(first);
                        (c.title, c.role)
                    });
                (
                    Line::new(vec![Span::styled(title, Style::of(role))]),
                    if deciding {
                        "esc closes · pgup/pgdn".to_string()
                    } else {
                        "esc closes · ↑↓ pgup/pgdn home/end".to_string()
                    },
                )
            }
            PopupBody::Notice { jobs, .. } => (
                Line::new(vec![
                    Span::styled(
                        jobs.iter()
                            .map(|(_, j)| j.id.as_str())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        Style::of(Role::Strong),
                    ),
                    Span::raw(if jobs.len() == 1 {
                        " · a job ended"
                    } else {
                        " · jobs ended"
                    }),
                ]),
                if deciding {
                    "esc closes · pgup/pgdn".to_string()
                } else {
                    "esc closes · ↑↓ pgup/pgdn home/end".to_string()
                },
            ),
            // A picture names itself: what it is, how big it is in pixels and in KiB, the keys that
            // scroll a diagram taller than the pane, and the one key that scales it - the fit the
            // pane gives, or the size the transcript draws it at. An `s` door is there only on a
            // picture a mermaid fence was drawn into.
            PopupBody::Picture {
                media_type,
                px,
                bytes,
                whole,
                source,
                ..
            } => {
                let size = match (px.0, px.1) {
                    (Some(w), Some(h)) => format!("{w}×{h} · {} KiB", bytes / 1024),
                    _ => format!("{} KiB", bytes / 1024),
                };
                let mut keys = String::from("esc closes");
                if *whole && !native {
                    keys.push_str(" · ↑↓ pgup/pgdn home/end");
                }
                keys.push_str(if native { " · n fit" } else { " · n native" });
                if source.is_some() {
                    keys.push_str(" · s source");
                }
                (
                    Line::new(vec![
                        Span::styled(media_type.clone(), Style::of(Role::Strong)),
                        Span::raw(format!(" · {size}")),
                    ]),
                    keys,
                )
            }
            // A model or video viewer names itself on the top edge and its own keys on the foot,
            // read off the viewer so the two cannot disagree about what the keys do.
            PopupBody::Media { .. } => {
                let [head, keys] = self
                    .media_viewer
                    .as_ref()
                    .map(|v| v.status(inner))
                    .unwrap_or_else(|| [String::new(), "esc closes".to_string()]);
                (
                    Line::new(vec![Span::styled(
                        head.trim_start().to_string(),
                        Style::of(Role::Strong),
                    )]),
                    keys,
                )
            }
            // A markdown preview names its file, the way a change does, and says how much of it
            // this frame holds: the count is the card's own, so the two readings cannot disagree.
            PopupBody::Preview { path, lines, .. } => (
                Line::new(vec![
                    path_span(self.cfg.links.as_deref(), path, Style::of(Role::Strong)),
                    Span::raw(format!(
                        " · {lines} line{} · rendered by rano",
                        if *lines == 1 { "" } else { "s" }
                    )),
                ]),
                if deciding {
                    "esc closes · pgup/pgdn".to_string()
                } else {
                    "esc closes · ↑↓ pgup/pgdn home/end".to_string()
                },
            ),
            // The summary turn names itself, its half and its count. The one line above its text is
            // the layout's `note` - the fold's or the failure's sentence - and it is OUTSIDE the
            // scrolling rows, so it cannot be scrolled away from what it explains.
            PopupBody::Summary => (
                Line::new(vec![Span::styled(
                    self.summary
                        .as_ref()
                        .map_or_else(|| "summary turn".to_string(), |v| v.title()),
                    Style::of(Role::Strong),
                )]),
                if deciding {
                    "esc closes · pgup/pgdn".to_string()
                } else {
                    "esc closes · ↑↓ pgup/pgdn home/end".to_string()
                },
            ),
        };
        let keys = Line::new(vec![Span::raw(keys)]);
        let mut out = Vec::with_capacity(room);
        out.push(row(
            &rano::agent::composer::box_edge(w, '╭', '╮', &title, &Line::default()),
            palette,
        ));
        let p = self.diff_popup.as_mut().expect("checked above");
        let laid = p.laid.as_ref().expect("laid out above");
        let scroll = p.scroll;
        if let Some(note) = &laid.note {
            out.push(row(
                &rano::agent::text::one(format!("  {note}"), Role::Pending),
                palette,
            ));
        }
        for l in laid.rows.iter().skip(scroll).take(body) {
            let mut l = l.clone();
            l.spans.insert(0, Span::raw("  "));
            out.push(row(&l, palette));
        }
        while out.len() + 1 < room {
            out.push(String::new());
        }
        out.push(row(
            &rano::agent::composer::box_edge(w, '╰', '╯', &keys, &Line::default()),
            palette,
        ));
        out.truncate(room);
        out
    }

    /// The rows a model or video viewer's body carries before any picture: nothing while the
    /// picture is drawn at the cursor (the blank body is the canvas's own), and the card's chip
    /// with the reason when the terminal has no kitty graphics or the source failed.
    pub(crate) fn media_popup_layout(
        &self,
        key: &crate::app::media::MediaKey,
        width: usize,
    ) -> crate::app::diff_popup::Layout {
        let mut rows = Vec::new();
        let chip = self.media_cards.cards.get(key).map(|c| c.chip_line());
        let failed = self.media_viewer.as_ref().and_then(|v| v.failed.clone());
        if !self.cfg.images || failed.is_some() || self.media_viewer.is_none() {
            if let Some(why) = failed {
                rows.push(Line::new(vec![Span::raw(format!(" {why}"))]));
            }
            if let Some(chip) = chip {
                rows.push(Line::new(vec![Span::raw(format!(" {chip}"))]));
            }
            if !self.cfg.images {
                rows.push(Line::new(vec![Span::raw(
                    " this terminal draws no pictures - set images on in a kitty-protocol one"
                        .to_string(),
                )]));
            }
        }
        crate::app::diff_popup::Layout {
            width,
            split: false,
            rows,
            first: 0,
            note: None,
        }
    }
}
