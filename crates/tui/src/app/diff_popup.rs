//! The diff popup: a change read in its whole file, over the conversation. Reading a change is not
//! editing a file, so this is a viewer, with the cursor at the first diff and Esc closing it, and
//! the editor is one key away.

use std::ops::ControlFlow;

use rano::render::Line;
use rano::style::Role;

use super::editor::FileRef;
use super::*;
use crate::ui::transcript::job_card::{EndedJob, JobTail, TAIL_BYTES, notice_jobs};

/// The most rows a markdown preview lays out before it says it stopped. A preview is a reading, not
/// the file: a long document's whole is the payload under the card, and a frame of thirty thousand
/// rows is one nobody scrolls to the end of anyway.
pub(crate) const PREVIEW_ROWS: usize = 4000;

/// The popup's state: what it shows, where the reader is in it, and the rows it last laid out
/// (kept per width and diff shape, because a file is re-diffed only when either changes).
#[derive(Debug, Clone)]
pub struct DiffPopup {
    pub(crate) body: PopupBody,
    /// The first row on the screen, among the popup's body rows.
    pub(crate) scroll: usize,
    /// Whether the first frame has placed the reader on the first change yet. The rows are
    /// laid out at the frame's width, so the placement waits for the first draw.
    pub(crate) placed: bool,
    /// The last layout: `(width, split, rows, first changed row, note)`.
    pub(crate) laid: Option<Layout>,
    /// How many body rows the last frame had, for the paging keys.
    pub(crate) room: usize,
    /// The room record a chat row's popup asked for, while it waits for the answer: a long post
    /// reaches the session as its first line and a pointer, and this is the read that fills it in.
    pub(crate) record: Option<RecordAsk>,
    /// Whether the view follows its own end - the tail as it arrives, or the record it became. A
    /// scroll key sets it, the way the conversation's `following()` works, so a reader who scrolled
    /// up stays where they are while text lands below them.
    pub(crate) follow: bool,
    /// A picture at the size the transcript draws it (`n`) rather than fitted to the pane, which is
    /// what a picture opens at. It is the viewer's own state and one toggle, so it rides here and
    /// never the body: closing a picture and opening it again starts at the fit.
    pub(crate) native: bool,
}

/// What an open notice popup is waiting on: the record a chat row pointed at, and the row exactly
/// as the model was sent it, so a read that fails still shows what the head opened with.
#[derive(Debug, Clone)]
pub(crate) struct RecordAsk {
    pub(crate) room: String,
    pub(crate) seq: u64,
    pub(crate) stub: String,
}

/// A shadow offer's popup while its session's transcript is read: the session the offer names
/// and the offer's own words, kept above the transcript the answer lands under.
#[derive(Debug, Clone)]
pub(crate) struct ShadowOfferAsk {
    pub(crate) session_id: String,
    pub(crate) base: String,
}

/// What a popup over the conversation holds: a change, a job's completion notice, a picture.
/// One popup rather than three, because the act is the same (read, scroll, Esc) and a second
/// overlay would be a second set of keys, a second `drawn()` entry, a second cursor hiding.
#[derive(Debug, Clone)]
pub(crate) enum PopupBody {
    /// An edit or write, read in its whole file.
    Change(FileRef),
    /// A job's completion notice, whole: the daemon's text as the model read it, and the
    /// jobs it reports, whose output the popup shows under it when this head holds it.
    Notice {
        text: String,
        jobs: Vec<(bool, EndedJob)>,
        /// The operator's answer, when the notice is a question to them (`asked_card`): the
        /// row the session wrote right after it, so the popup can mark what they chose.
        answer: Option<String>,
        /// The top edge, when the opener knew it - a note card's (whose code the text no
        /// longer carries), a System row's, the flash notice's. `None` reads it from the text.
        title: Option<(String, Role)>,
    },
    /// A picture, larger: the operator's own attachment, opened from its thumbnail by a click
    /// or Enter, or a mermaid card opened to read the whole of its diagram. It rides in this popup
    /// because the reader does what they do with a change - read, scroll, Esc out - and a second
    /// overlay would double the keys and the hit map.
    Picture {
        /// The image id the thumbnail's bytes were uploaded under - the same id, so opening a
        /// picture is a *placement* at a bigger box and never a second upload.
        id: u32,
        /// The PNG, base64, without its `data:` prefix - what the kitty protocol carries.
        png: String,
        /// `image/png`, for the edge: the operator may have pasted a format this head cannot draw.
        media_type: String,
        /// Pixels, when the header gave them: the box keeps the picture's shape.
        px: (Option<u32>, Option<u32>),
        /// The PNG's own size, for the edge.
        bytes: usize,
        /// The mermaid fence the picture was drawn from, where that is what opened it: the `s`
        /// key shows the raw source there, which is what the card's click showed before.
        source: Option<String>,
        /// Lay the picture out at the pane's full width and let the popup scroll it rather than
        /// shrink a tall picture into the pane: a diagram is read at its width, not at its fit.
        whole: bool,
    },
    /// A model or a video in its viewer: the canvas is `App::media_viewer`'s, drawn at the cursor
    /// over the body's blank rows, and the edges carry the viewer's own status and keys.
    Media { key: crate::app::media::MediaKey },
    /// A markdown file a call read, as rano renders markdown: the whole of what the conversation's
    /// card could only show the first lines of. The text is the row's own payload, so this is what
    /// the tool returned and never a second read of the disk.
    Preview {
        /// The file the call named, for the top edge - it may be relative to the workspace.
        path: String,
        /// The document, whole, as `markdown_card::body_of` read it out of the payload.
        text: String,
        /// How many lines it has, for the edge: the card's own count, so the two agree.
        lines: usize,
    },
    /// The summary turn's own text: the end of the record as the daemon streams it, and the record
    /// itself once the fork has landed. It carries NO text, because its text is the live state
    /// (`App::summary`): a copy taken when the popup opened would freeze the view on the tail it
    /// was opened with, which is the one thing a tailing view must not do.
    Summary,
}

/// A note drawn as a card's one line - where the line is in `hist_lines`, and the text the
/// popup shows whole. See [`App::note_cards`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteCard {
    pub(crate) at: usize,
    pub(crate) lines: usize,
    pub(crate) text: String,
    /// The popup's top edge and its role - the card's own, read where the code was known.
    pub(crate) title: (String, Role),
    /// The warning code a note card carries, when it is one: a click on `provider_back` is its
    /// one tap (`/retry`), not a popup.
    pub(crate) code: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Layout {
    pub(crate) width: usize,
    pub(crate) split: bool,
    pub(crate) rows: Vec<Line>,
    pub(crate) first: usize,
    pub(crate) note: Option<String>,
}

/// A record row's popup while the room is being asked: the row as the model was sent it, and what
/// this head is doing about the rest.
fn record_asked(stub: &str, seq: u64) -> String {
    format!("{stub}\n\nasking the room for #{seq} in full…")
}

/// The room answered: the row's own header, the sentence saying what this is, and the message
/// whole. The row on the conversation is untouched - it is what the model was sent.
fn record_fetched(ask: &RecordAsk, whole: &str) -> String {
    let head = ask.stub.lines().next().unwrap_or_default();
    format!(
        "{head}\nfetched from the room - the model was sent this row's first line and a pointer, \
         not the text below.\n\n{whole}"
    )
}

/// The room could not answer: the row as it stands, and the one sentence why.
fn record_failed(ask: &RecordAsk, why: &str) -> String {
    format!(
        "{}\n\nthe room could not give #{} back: {why}",
        ask.stub, ask.seq
    )
}

impl App {
    /// Open the popup on `f`.
    pub(crate) fn open_diff_popup(&mut self, f: &FileRef) {
        self.open_popup(PopupBody::Change(f.clone()));
    }

    pub(crate) fn open_popup(&mut self, body: PopupBody) {
        // One popup at a time, and the old one gives back what it held - a picture's bytes are
        // placed where that view put it, and the rows that named it go with the view: the terminal
        // cannot free what nothing draws.
        self.close_popup();
        self.shadow_offer = None;
        self.diff_popup = Some(DiffPopup {
            body,
            scroll: 0,
            placed: false,
            laid: None,
            room: 0,
            record: None,
            follow: false,
            native: false,
        });
    }

    /// Open the summary turn's own text - the door the status row's `written` counter is. It follows
    /// its own end from the first frame, because that is what the operator asked to watch.
    pub(crate) fn open_summary_view(&mut self) {
        self.open_popup(PopupBody::Summary);
        if let Some(p) = self.diff_popup.as_mut() {
            p.follow = true;
        }
    }

    /// Whether the picture viewer is the popup that is open - the whole rectangle, whatever the
    /// conversation had under it.
    pub(crate) fn picture_viewer_open(&self) -> bool {
        self.diff_popup
            .as_ref()
            .is_some_and(|p| matches!(p.body, PopupBody::Picture { .. }))
    }

    /// Close the popup, and settle what it drew with the terminal. A picture a row still draws is
    /// the row's, not the view's: the viewer only moved its placement, so the thumbnail's box is
    /// placed again and the bytes stay. A picture no row draws is deleted - memory with no owner.
    pub(crate) fn close_popup(&mut self) {
        let body = self.diff_popup.as_ref().map(|p| p.body.clone());
        // A viewer canvas is the popup's own, at its own id: the picture it placed at the cursor
        // goes with the popup, and the card's own id is untouched.
        if matches!(body, Some(PopupBody::Media { .. }))
            && let Some(v) = self.media_viewer.take()
        {
            let del = v.canvas.delete(self.proto);
            if !del.is_empty() {
                self.image_uploads.push(del);
            }
        }
        // A mermaid card's box is the cropped one its rows draw (`ui::transcript::mermaid::card`),
        // which rano's `Picture` cannot state: put it back with the card's own placement.
        if let Some(PopupBody::Picture { id, .. }) = &body
            && self.cfg.images
            && let Some(px) = self.mermaid.picture_px(*id)
        {
            let place = self.mermaid_card_place(*id, px);
            self.image_uploads.push(place);
            self.note_thumbnail_back(*id);
            self.pictures = rano::term::Pictures::new(self.proto);
            self.picture_fixed = None;
            self.diff_popup = None;
            self.shadow_offer = None;
            return;
        }
        let back = match &body {
            Some(PopupBody::Picture { id, png, .. }) if self.cfg.images => self
                .thumbnail_cells(*id)
                .map(|cells| rano::term::Picture::from_base64(*id, png, cells)),
            _ => None,
        };
        let want: Vec<rano::term::Picture> = back.into_iter().collect();
        for bytes in self.pictures.sync(&want) {
            self.image_uploads.push(bytes);
        }
        if let Some(PopupBody::Picture { id, .. }) = &body {
            self.note_thumbnail_back(*id);
        }
        // The book goes with the view: `sync` keeps the id it just placed, and a thumbnail left in
        // the book would be deleted by the next close. rano has no way to let an id go quietly.
        self.pictures = rano::term::Pictures::new(self.proto);
        // And the cursor placement with it: the viewer's picture was placed at a cell of this
        // view's rectangle, which is not on the glass any more.
        self.picture_fixed = None;
        self.diff_popup = None;
        self.shadow_offer = None;
    }

    /// The bytes a picture popup needs, for the box the frame drew - the rano widget's own
    /// decision (upload once, place when the box moves, delete when the view closes), so a resize
    /// under an open picture costs a placement and not the picture.
    pub(crate) fn sync_picture_popup(&mut self, want: Option<rano::term::Picture>) {
        let want: Vec<rano::term::Picture> = want.into_iter().collect();
        for bytes in self.pictures.sync(&want) {
            self.image_uploads.push(bytes);
        }
        // A placement on placeholders is a placement drawn by the frame, so it supersedes any
        // drawn at the cursor - and the memory of one must go with it, or a later box the table
        // cannot reach would compare against the cell it was placed at before this one and say
        // nothing while the terminal holds this view's smaller picture.
        self.picture_fixed = None;
    }

    /// Open row `k`'s completion notice whole. A job's output this head does not hold is asked
    /// for now, so the popup fills in when the answer lands. A card's notice opens the same
    /// way; a row that is not a notice this head can read does nothing.
    pub(crate) fn open_notice_popup(&mut self, k: usize) {
        let Some(it) = self.items.get(k) else {
            return;
        };
        // A System row is a notice too: its one line opens its text whole.
        if let Some((text, bootstrap)) = system_row_text(it) {
            let c = crate::ui::transcript::notice_card::system_notice(&text, bootstrap);
            self.open_popup(PopupBody::Notice {
                text,
                jobs: Vec::new(),
                answer: None,
                title: Some((c.title, c.role)),
            });
            return;
        }
        // An offer to the model is one faint line; the click opens what was offered. A shadow's
        // offer also names its shadow session, whose stored rows the same popup reads in.
        if let Some((title, body)) = offer_row_text(it) {
            let shadow = matches!(
                it.item.as_ref(),
                Some(letibot_transcript::TranscriptItem::Offer {
                    kind: letibot_transcript::OfferKind::Shadow,
                    ..
                })
            );
            let shadow_id = shadow.then(|| shadow_session_of(&body)).flatten();
            let title = crate::ui::transcript::offer_card::marked(
                &title,
                crate::ui::transcript::offer_card::mark_at(&self.items, k),
            );
            match shadow_id {
                Some(id) => self.open_shadow_offer(title, body, id),
                None => self.open_text_popup(body, (title, Role::Faint)),
            }
            return;
        }
        // A skill the operator handed over is drawn as one folded line; the click reads it whole.
        if let Some(text) = skill_row_text(it) {
            self.open_text_popup(text, ("skill handed to the session".into(), Role::Faint));
            return;
        }
        // And every row the session spoke is one: a card's, a job's, a fold's, or the
        // fallback's line - each is a summary, and the popup is the text.
        let Some(mut text) = agent_row_text(it) else {
            return;
        };
        // A room line the room filed as a record carries its first line and a pointer where the
        // rest is: the popup asks the room for it, and the row stays what the model was sent.
        if let Some((seq, room)) = letibot_plugin::card::readers::record_of(&text) {
            self.open_record_popup(seq, room, &text);
            return;
        }
        // A note pointing at the summary carries it: the summary is the compacted transcript's
        // first row, a System row that can be far above and is hidden entirely at the
        // `conversation` rung, so the click on the note is where a reader looks for it.
        if text.starts_with("Continue from the summary above")
            && let Some(summary) = self.items[..k].iter().rev().find_map(|it| {
                system_row_text(it).map(|(t, _)| t).filter(|t| {
                    t.starts_with("This conversation was compacted")
                        || t.starts_with("Earlier conversation is replaced by this summary")
                })
            })
        {
            text = format!("{text}\n\n── the summary it continues from ──\n\n{summary}");
        }
        let jobs = notice_jobs(&text).unwrap_or_default();
        let asks: Vec<(String, Option<u64>)> = jobs
            .iter()
            .filter(|(mine, _)| *mine)
            .map(|(_, j)| (j.id.clone(), j.produced))
            .collect();
        self.ask_tails(asks);
        let answer = crate::ui::transcript::asked_card::question_of(&text)
            .and_then(|_| crate::ui::transcript::asked_card::answer_after(&self.items, k));
        self.open_popup(PopupBody::Notice {
            text,
            jobs,
            answer,
            title: None,
        });
    }

    /// A shadow offer's details: the offer row's own words, then the shadow session's transcript
    /// read through `Peek` - a read, never a switch, a resume or a signal.
    pub(crate) fn open_shadow_offer(&mut self, title: String, body: String, session_id: String) {
        let opening = format!("{body}\n\nreading the shadow's stored transcript…");
        self.open_text_popup(opening, (title, Role::Faint));
        self.shadow_offer = Some(ShadowOfferAsk {
            session_id: session_id.clone(),
            base: body,
        });
        self.queued.push(Action::Peek(session_id));
    }

    /// The shadow's transcript arrived: keep the offer row's words above the rendered rows. The
    /// popup is left alone when the reader closed or replaced it while the read was in flight.
    pub(crate) fn shadow_offer_filled(&mut self, session_id: &str, lines: Vec<String>) -> bool {
        if !self
            .shadow_offer
            .as_ref()
            .is_some_and(|a| a.session_id == session_id)
        {
            return false;
        }
        let Some(ask) = self.shadow_offer.take() else {
            return false;
        };
        let section = if lines.is_empty() {
            format!("(the shadow session {session_id} has no stored rows)")
        } else {
            lines.join("\n")
        };
        let text = format!(
            "{}\n\n── shadow transcript · {session_id} ──\n\n{section}",
            ask.base
        );
        if let Some(p) = self.diff_popup.as_mut()
            && let PopupBody::Notice { text: t, .. } = &mut p.body
        {
            *t = text;
            p.laid = None;
        }
        true
    }

    /// The daemon has no transcript to read for the shadow offer's session. Says so plainly rather
    /// than repeating the daemon's `no such session` at a person who only wanted the details.
    pub(crate) fn shadow_offer_refused(&mut self, session_id: &str) -> bool {
        if !self
            .shadow_offer
            .as_ref()
            .is_some_and(|a| a.session_id == session_id)
        {
            return false;
        }
        let Some(ask) = self.shadow_offer.take() else {
            return false;
        };
        let text = format!(
            "{}\n\nthe shadow session {} is not live and has no stored transcript this daemon can read",
            ask.base, ask.session_id
        );
        if let Some(p) = self.diff_popup.as_mut()
            && let PopupBody::Notice { text: t, .. } = &mut p.body
        {
            *t = text;
            p.laid = None;
        }
        true
    }

    /// Open a room record whole: the row as the model was sent it, and the ask that fills in the
    /// rest. The read is the daemon's, in this session's own name - a dm is its two ends' to read,
    /// and a head is neither of them.
    pub(crate) fn open_record_popup(&mut self, seq: u64, room: &str, stub: &str) {
        let title = (format!("chat · {room} #{seq}"), Role::Info);
        self.open_text_popup(record_asked(stub, seq), title);
        if let Some(p) = self.diff_popup.as_mut() {
            p.record = Some(RecordAsk {
                room: room.to_string(),
                seq,
                stub: stub.to_string(),
            });
        }
        self.queued.push(Action::RoomChat {
            op: serde_json::json!({
                "type": "record",
                "session": self.session_id,
                "room": room,
                "seq": seq,
            }),
            id: Some(format!("record:{room}:{seq}")),
        });
    }

    /// The room answered the popup's ask: the whole text, or one sentence saying why there is
    /// none with the row's own stub above it. A popup opened on anything else is left alone.
    pub(crate) fn record_filled(&mut self, key: &str, reply: &serde_json::Value) {
        let Some(p) = self.diff_popup.as_mut() else {
            return;
        };
        let Some(ask) = p.record.clone() else {
            return;
        };
        if key != format!("{}:{}", ask.room, ask.seq) {
            return;
        }
        let said = match reply.get("text").and_then(serde_json::Value::as_str) {
            Some(whole) => record_fetched(&ask, whole),
            None => record_failed(
                &ask,
                reply
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("the room gave no text back"),
            ),
        };
        if let PopupBody::Notice { text, .. } = &mut p.body {
            *text = said;
        }
        // The reader keeps their place: the rows are laid out again at the next frame, and
        // `placed` stays true so the popup does not scroll back to its first line.
        p.laid = None;
    }

    /// Open a text whole in the notice popup under `title` - the flash notice's, cut on its
    /// line.
    /// An open `progress` popup says the progress now, not as it was when it was clicked: its
    /// counts are the same counts the status row is drawing under it.
    pub(crate) fn refresh_progress_popup(&mut self) {
        let is_progress = self.diff_popup.as_ref().is_some_and(
            |p| matches!(&p.body, PopupBody::Notice { title: Some((t, _)), .. } if t == "progress"),
        );
        if !is_progress {
            return;
        }
        let Some((_, live, _)) = self.progress_shown() else {
            return;
        };
        if let Some(p) = self.diff_popup.as_mut()
            && let PopupBody::Notice { text, .. } = &mut p.body
            && *text != live
        {
            *text = live;
            p.laid = None;
        }
    }

    pub(crate) fn open_text_popup(&mut self, text: String, title: (String, Role)) {
        self.open_popup(PopupBody::Notice {
            text,
            jobs: Vec::new(),
            answer: None,
            title: Some(title),
        });
    }

    /// A call's whole text, opened: the prose a `task`, `task_start` or `task_message` call carried, with
    /// the rest of its arguments under it. Read back off the round's assistant row by the SAME door that
    /// drew the clause promising it, so what opens cannot be other than what the row said was there - the
    /// row's own copy is one line, cut, which is the whole reason for the door. `at` is the call's row.
    pub(crate) fn open_call_brief(&mut self, at: usize) {
        let Some(brief) = crate::ui::transcript::tool_result::call_brief(&self.items, at) else {
            return;
        };
        let Some(letibot_transcript::TranscriptItem::ToolResult { name, .. }) =
            self.items.get(at).and_then(|it| it.item.as_ref())
        else {
            return;
        };
        let title = match brief.who {
            Some(who) => format!("{name} · {who}"),
            None => name.clone(),
        };
        self.open_text_popup(brief.text, (title, Role::Faint));
    }

    /// `alt-t`: the NEWEST call on the conversation whose arguments carry prose its row cut short. The
    /// newest and not the marked, for `alt-n`'s reason: the thing the reader has just watched happen is
    /// the one they want the whole of. A conversation with no such call says so rather than opening
    /// nothing in silence.
    pub(crate) fn open_latest_brief(&mut self) {
        let at = self
            .spans
            .iter()
            .rev()
            .find(|sp| {
                crate::ui::transcript::tool_result::call_brief(&self.items, sp.row).is_some()
            })
            .map(|sp| sp.row);
        match at {
            Some(at) => self.open_call_brief(at),
            None => self.say("no call on the conversation carries text its row cut short"),
        }
    }

    /// The newest notice line on the conversation, opened - `alt-n`: the keyboard's way
    /// to what a click on the line does. The newest of the notes' cards and the rows a click
    /// opens, by where they are drawn.
    pub(crate) fn open_latest_notice(&mut self) {
        let row = self
            .spans
            .iter()
            .rev()
            .find(|sp| {
                sp.lines > 0
                    && self.items.get(sp.row).is_some_and(|it| {
                        agent_row_text(it).is_some()
                            || system_row_text(it).is_some()
                            || offer_row_text(it).is_some()
                    })
            })
            .map(|sp| (sp.row, sp.at));
        let card = self.note_cards.len().checked_sub(1);
        let card_at = card.map(|i| self.note_cards[i].at);
        match (row, card, card_at) {
            (_, Some(i), Some(c)) if row.is_none_or(|(_, r)| c > r) => self.open_card_popup(i),
            // The newest notice is a folded background run's line: open the run first, so the
            // notices are on the screen for the next press to open whole (`app::background`).
            (Some((k, _)), _, _)
                if self.background_header(k) == 1
                    && !self.background_is_open(&self.items[k].item_id) =>
            {
                let id = self.items[k].item_id.clone();
                self.toggle_background(&id);
            }
            (Some((k, _)), _, _) => self.open_notice_popup(k),
            _ => self.say("no notice on the conversation to open"),
        }
    }

    /// Open the note card `i` whole - the click on a card's one line (a `target_red` warning, a
    /// review's warning): the detail as the daemon raised it, the gate's output or the reviewer's
    /// reasons included, in the job card's popup.
    pub(crate) fn open_card_popup(&mut self, i: usize) {
        let Some(card) = self.note_cards.get(i) else {
            return;
        };
        let mut text = card.text.clone();
        if let Some(key) = crate::ui::transcript::red_card::killed_cap_key(&text) {
            text.push_str("\n\n");
            text.push_str(key);
        }
        let title = Some(card.title.clone());
        self.open_popup(PopupBody::Notice {
            text,
            jobs: Vec::new(),
            answer: None,
            title,
        });
    }

    /// The note-card lines among lines `start..end` of the conversation, as `(row of the
    /// window, index into `note_cards`)` - [`App::notice_rows_in`] for the notes.
    pub(crate) fn card_rows_in(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let end = end.min(self.hist_lines.len());
        let mut out = Vec::new();
        for (i, c) in self.note_cards.iter().enumerate() {
            for line in c.at..c.at + c.lines {
                if line >= start && line < end {
                    out.push((line - start, i));
                }
            }
        }
        out
    }

    /// Ask for the end of each job's output this head does not hold yet, `(handle, bytes it
    /// wrote)`. The tail and not the head, because a build says how it went in its last lines;
    /// once per job, since a mark in `job_tails` stops a notice on screen being a read a frame.
    pub(crate) fn ask_tails(&mut self, asks: Vec<(String, Option<u64>)>) {
        if self.session_id.is_empty() {
            return;
        }
        for (job, produced) in asks {
            if self.job_tails.contains_key(&job) {
                continue;
            }
            if produced == Some(0) {
                self.job_tails.insert(job, JobTail::Lines(Vec::new()));
                continue;
            }
            self.job_tails.insert(job.clone(), JobTail::Asked);
            // A newer notice carries no byte count: offset 0 is the daemon's
            // "the tail" (`job_window_for`), which is what this read wants anyway.
            self.queued.push(Action::ReadJobOutput {
                job,
                offset: produced.map_or(0, |n| n.saturating_sub(TAIL_BYTES)),
            });
        }
    }

    /// A job's tail landed (or was refused): kept, and every row that draws it is drawn
    /// again - the notice rows from the first one that names the job, and the popup if it is
    /// open on it.
    pub(crate) fn job_tail_landed(&mut self, job: &str, tail: JobTail) {
        self.job_tails.insert(job.to_string(), tail);
        let first = self.items.iter().position(|it| {
            agent_row_text(it)
                .and_then(|t| notice_jobs(&t))
                .is_some_and(|jobs| jobs.iter().any(|(_, j)| j.id == job))
        });
        if let Some(k) = first {
            self.invalidate_history_from(k);
        }
        if let Some(p) = self.diff_popup.as_mut()
            && let PopupBody::Notice { jobs, .. } = &p.body
            && jobs.iter().any(|(_, j)| j.id == job)
        {
            p.laid = None;
        }
    }

    /// The notice rows among lines `start..end`, as `(row of the window, index in `items`)` -
    /// [`App::file_rows_in`]'s walk, for the other row a click opens. Asks for the tails of the
    /// jobs those rows name, so the rows on the screen are the ones whose output is read.
    pub(crate) fn notice_rows_in(&mut self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let end = end.min(self.hist_lines.len());
        let mut out = Vec::new();
        let mut asks: Vec<(String, Option<u64>)> = Vec::new();
        let mut last: Option<(usize, bool)> = None;
        for line in start..end {
            let i = self.spans.partition_point(|sp| sp.at <= line);
            let Some(sp) = i.checked_sub(1).map(|i| self.spans[i]) else {
                continue;
            };
            if line >= sp.at + sp.lines {
                continue;
            }
            // A background run's line is its notice row's first line, and stays in this table so the
            // row has a hit for the click: the click itself is `App::background_at`'s first.
            let is_notice = match last {
                Some((row, is)) if row == sp.row => is,
                _ => {
                    let text = self.items.get(sp.row).and_then(agent_row_text);
                    let jobs = text.as_deref().and_then(notice_jobs);
                    if let Some(jobs) = &jobs {
                        asks.extend(
                            jobs.iter()
                                .filter(|(mine, _)| *mine)
                                .map(|(_, j)| (j.id.clone(), j.produced)),
                        );
                    }
                    // Every row the session spoke is a notice, and every System row:
                    // each is drawn as notice lines - a card's, a job's, a fold's or the
                    // fallback's - and a click opens the text whole.
                    let is = text.is_some()
                        || self
                            .items
                            .get(sp.row)
                            .is_some_and(|it| skill_row_text(it).is_some())
                        || self
                            .items
                            .get(sp.row)
                            .is_some_and(|it| offer_row_text(it).is_some())
                        || self
                            .items
                            .get(sp.row)
                            .is_some_and(|it| system_row_text(it).is_some());
                    last = Some((sp.row, is));
                    is
                }
            };
            if is_notice {
                out.push((line - start, sp.row));
            }
        }
        self.ask_tails(asks);
        out
    }

    /// Which rows of the window are a finished subagent's line, and which child each names:
    /// `(row of the window, session id)`. The id comes from [`session_row_children`], the same
    /// function that drew the line, so a height mismatch is refused rather than shifted.
    pub(crate) fn task_rows_in(&self, start: usize, end: usize) -> Vec<(usize, String)> {
        let end = end.min(self.hist_lines.len());
        let mut out = Vec::new();
        let mut last: Option<(usize, Vec<Option<String>>)> = None;
        for line in start..end {
            let i = self.spans.partition_point(|sp| sp.at <= line);
            let Some(sp) = i.checked_sub(1).map(|i| self.spans[i]) else {
                continue;
            };
            if line >= sp.at + sp.lines {
                continue;
            }
            let ids = match &last {
                Some((row, ids)) if *row == sp.row => ids.clone(),
                _ => {
                    let item = self.items.get(sp.row);
                    let text = item.and_then(agent_row_text);
                    let mut ids = match (item, text) {
                        // Only a row holding a `[task]` group can name a child, and the check
                        // is a substring because a held batch and a restart's deliveries carry
                        // their groups inside a bigger notice.
                        (Some(it), Some(t)) if t.contains("[task] ") => {
                            let host = self.sessions_host.borrow();
                            let cards = Cards::row(host.as_ref(), it);
                            session_row_children(
                                &t,
                                it.ts,
                                &self.cfg,
                                &self.subagents,
                                &self.job_tails,
                                &cards,
                            )
                        }
                        _ => Vec::new(),
                    };
                    // One list or none - see this function's docstring. A background run's line
                    // above them is the header, not a settlement of its own.
                    if ids.len() + self.background_header(sp.row) != sp.lines {
                        ids.clear();
                    }
                    last = Some((sp.row, ids.clone()));
                    ids
                }
            };
            // Past the header, when there is one: the line above the settlements is not theirs.
            let Some(at) = line.checked_sub(sp.at + self.background_header(sp.row)) else {
                continue;
            };
            let Some(Some(id)) = ids.get(at) else {
                continue;
            };
            if self.index_of(id).is_none() {
                continue;
            }
            out.push((line - start, id.clone()));
        }
        out
    }

    /// The notice popup's rows at `width`: the notice as the model read it, wrapped - the
    /// paragraph addressed to the model included, because this is the full card the compact
    /// rows stand for - and under it, for each job, the end of what it wrote.
    pub(crate) fn notice_popup_layout(
        &self,
        text: &str,
        jobs: &[(bool, EndedJob)],
        answer: Option<&str>,
        width: usize,
    ) -> Layout {
        use crate::ui::render::wrap;
        use letibot_ui::text::without_control;
        let mut rows: Vec<Line> = Vec::new();
        let push_wrapped = |rows: &mut Vec<Line>, s: &str, role: Option<Role>| {
            for w in wrap(&without_control(s), width.max(4)) {
                rows.push(match role {
                    Some(r) => Line::styled(w, r),
                    None => Line::raw(w),
                });
            }
        };
        // A question to the operator is drawn with its options one per line, theirs marked
        // (`asked_card::full_lines`); every other notice as the daemon wrote it.
        let asked = crate::ui::transcript::asked_card::full_lines(text, answer, width);
        let as_written = if asked.is_some() { "" } else { text };
        rows.extend(asked.into_iter().flatten());
        for l in as_written.lines() {
            if l.is_empty() {
                rows.push(Line::default());
            } else {
                push_wrapped(&mut rows, l, None);
            }
        }
        for (mine, j) in jobs {
            rows.push(Line::default());
            let label = match &j.slug {
                Some(s) => format!("{s} · {}", j.id),
                None => j.id.clone(),
            };
            rows.push(Line::styled(
                format!("what {label} wrote, at its end"),
                Role::Strong,
            ));
            match self.job_tails.get(&j.id) {
                Some(JobTail::Lines(ls)) if ls.is_empty() => {
                    push_wrapped(&mut rows, "it wrote nothing", Some(Role::Pending))
                }
                Some(JobTail::Lines(ls)) => {
                    for l in ls {
                        if l.is_empty() {
                            rows.push(Line::default());
                        } else {
                            push_wrapped(&mut rows, l, None);
                        }
                    }
                }
                Some(JobTail::Asked) => push_wrapped(&mut rows, "reading…", Some(Role::Pending)),
                Some(JobTail::Gone(why)) => push_wrapped(&mut rows, why, Some(Role::Pending)),
                None if !mine => push_wrapped(
                    &mut rows,
                    "not readable from this session: the session that started it has stopped",
                    Some(Role::Pending),
                ),
                None if j.produced == Some(0) => {
                    push_wrapped(&mut rows, "it wrote nothing", Some(Role::Pending))
                }
                None => push_wrapped(&mut rows, "not read", Some(Role::Pending)),
            }
        }
        Layout {
            width,
            split: self.diff_split,
            rows,
            first: 0,
            note: None,
        }
    }

    /// The rows a markdown preview draws: the document whole, through rano's markdown renderer at
    /// the popup's width - the same engine, options and width rule an assistant reply's body goes
    /// through. Bounded at [`PREVIEW_ROWS`] with a note rather than silently: a frame nobody can
    /// scroll to the end of is still a frame that says what it left out.
    pub(crate) fn preview_popup_layout(&self, text: &str, width: usize) -> Layout {
        use letibot_ui::text::without_control_lines;
        let text = without_control_lines(text);
        let opts = crate::ui::render::md_options(&self.cfg, PREVIEW_ROWS);
        let mut rows: Vec<Line> = Vec::new();
        let mut left = None;
        for block in crate::ui::render::finished_blocks(&text) {
            if rows.len() >= PREVIEW_ROWS {
                left = Some(0);
                break;
            }
            let before = rows.len();
            rows.extend(rano::markdown::render_bounded(&block, width, &opts));
            if rows.len() >= PREVIEW_ROWS {
                left = Some(rows.len() - before);
            }
        }
        if rows.len() > PREVIEW_ROWS {
            rows.truncate(PREVIEW_ROWS);
        }
        let note = left.map(|_| {
            format!("this preview stops at {PREVIEW_ROWS} rows; the payload on the row has the whole file")
        });
        Layout {
            width,
            split: self.diff_split,
            rows,
            first: 0,
            note,
        }
    }

    /// The popup's rows at `width`: the whole file diffed against itself before the edit, so
    /// every line has its context and the change sits where it is. A file no longer what the
    /// edit left (edited since, or gone) shows the edit's own excerpt, and the note says so.
    pub(crate) fn diff_popup_layout(&self, f: &FileRef, width: usize) -> Layout {
        use letibot_ui::text::without_control_lines;
        let split = self.diff_split;
        let dcfg = rano::diff::DiffConfig {
            width,
            palette: self.cfg.palette(),
            context: usize::MAX / 4,
            line_numbers: true,
            intra_line: true,
            max_rows: usize::MAX,
        };
        // A popup opens only on a row that carries a change - `file_rows` holds finished edits
        // and writes - so this is not a state the head reaches; it says so rather than drawing
        // a file diffed against nothing.
        let Some(c) = &f.change else {
            return Layout {
                width,
                split,
                rows: Vec::new(),
                first: 0,
                note: Some("nothing to review here: this is a file, not a change".to_string()),
            };
        };
        let on_disk = std::fs::read_to_string(self.resolve_path(&f.path)).ok();
        let whole = on_disk
            .as_deref()
            .and_then(|text| whole_file_before(text, c));
        let (before, after, bs, as_, note) = match (&whole, &on_disk) {
            (Some(old), Some(now)) => (old.clone(), now.clone(), 1, 1, None),
            (_, None) => (
                c.before.clone(),
                c.after.clone(),
                c.before_start,
                c.after_start,
                Some("the file is not there any more; this is the edit as it was made".to_string()),
            ),
            (None, Some(_)) => (
                c.before.clone(),
                c.after.clone(),
                c.before_start,
                c.after_start,
                Some("the file has changed since this edit; this is the edit alone".to_string()),
            ),
        };
        let shown_path = without_control_lines(&f.path);
        let mut rows = rano::sidediff::render_edit_view(
            &shown_path,
            &without_control_lines(&before),
            &without_control_lines(&after),
            bs,
            as_,
            &dcfg,
            rano::sidediff::edit_view(split),
        );
        // The file is named once, in the popup's top edge. The renderer heads every edit view
        // with the file's name - right for a card in the conversation, a repeat inside a frame
        // that already says it. Dropped only when the first row IS that name.
        if rows
            .first()
            .is_some_and(|l| l.plain().trim() == shown_path.trim())
        {
            rows.remove(0);
        }
        let first = rows.iter().position(changed).unwrap_or(0);
        Layout {
            width,
            split,
            rows,
            first,
            note,
        }
    }

    /// The popup's rows for a picture in a pane `width` by `body` cells: fitted to the pane
    /// ([`App::picture_cells`]) or, with `native`, one screen pixel per picture pixel
    /// ([`App::native_cells`]). A `whole` view is the mermaid card's, taller than the pane and
    /// scrolled. A box past the row-mark table is BLANK cells of the box's width: the popup reads
    /// the box back off these rows, and an empty line would read as no picture.
    pub(crate) fn picture_popup_layout(
        &self,
        id: u32,
        png: &str,
        px: (Option<u32>, Option<u32>),
        view: PictureView,
        width: usize,
        body: usize,
    ) -> Layout {
        let proto = self.proto;
        let split = self.diff_split;
        if !proto.speaks() {
            return Layout {
                width,
                split,
                rows: Vec::new(),
                first: 0,
                note: Some(
                    "this terminal draws no pictures — the chip in the conversation names this one"
                        .to_string(),
                ),
            };
        }
        let (cols, rows) = self.picture_layout_box(px, view, width, body);
        let rows = if self.picture_at_cursor(rows) {
            (0..rows)
                .map(|_| {
                    rano::render::Line::new(vec![rano::render::Span::raw(
                        " ".repeat(cols as usize),
                    )])
                })
                .collect()
        } else {
            rano::term::Picture::from_base64(id, png, (cols, rows)).lines(proto)
        };
        Layout {
            width,
            split,
            rows,
            first: 0,
            note: None,
        }
    }

    /// The box a picture's popup is drawn in: the pane's fit, the 1:1 box `n` asks for where the
    /// terminal named its cell, and - in the whole view - the pane's full width at the picture's
    /// own shape, which the popup scrolls when it is taller than the pane.
    pub(crate) fn picture_layout_box(
        &self,
        px: (Option<u32>, Option<u32>),
        view: PictureView,
        width: usize,
        body: usize,
    ) -> (u32, u32) {
        match view {
            PictureView::Whole => Self::natural_cells(px, width, self.cell_px),
            PictureView::Fit => self.picture_box(px, false, width, body),
            PictureView::Native => self.picture_box(px, true, width, body),
        }
    }

    /// Whether a box `rows` rows tall has to be placed at the cursor instead of on placeholders:
    /// past rano's row-mark table (thirty rows, where the protocol names two hundred and ninety-
    /// seven), in a protocol that carries a placement at the cursor at all.
    pub(crate) fn picture_at_cursor(&self, rows: u32) -> bool {
        rows > rano::term::graphics::IMAGE_MAX_ROWS
            && matches!(
                self.proto,
                rano::term::Proto::Kitty | rano::term::Proto::KittyPassthrough
            )
    }

    /// The bytes for a picture the frame has no placeholders for: it is placed AT THE CURSOR, at
    /// `at` - the screen cell the frame drew the blank box it fills - and scaled to `cells`. The
    /// upload goes only where the terminal is not already holding the bytes (opening a picture
    /// adopts the row's own upload), and the placement is rano's `image_place` without the `U=1`
    /// that makes a placement virtual: a virtual one is only where its placeholders are, and past
    /// the table there are none. [`App::sync_picture_popup`] is this for a box the table reaches.
    ///
    /// The cursor goes to the box and the head puts it back ([`App::take_picture_caret`]): every
    /// row the frame writes is positioned absolutely, so the move cannot misplace a row, but a
    /// frame that changes nothing writes nothing and would leave the caret inside the picture.
    pub(crate) fn sync_picture_fixed(
        &mut self,
        id: u32,
        png: &str,
        cells: (u32, u32),
        at: (usize, usize),
        crop: Option<(u32, u32, u32, u32)>,
    ) {
        let fix = PictureFix { cells, at, crop };
        if self.picture_fixed == Some(fix) {
            return;
        }
        let proto = self.proto;
        let held = self.pictures.held().into_iter().any(|(i, _)| i == id);
        let mut out: Vec<u8> = Vec::new();
        if !held {
            out.extend(proto.wrap_stream(&rano::term::graphics::image_upload(id, png)));
        }
        out.extend(format!("\x1b[{};{}H", at.0 + 1, at.1 + 1).bytes());
        out.extend(proto.wrap(&picture_place_at(id, cells.0, cells.1, crop)));
        // The book keeps the box it was placed at, so closing the viewer gives the row's thumbnail
        // its own box back exactly as the placeholder path does.
        self.pictures.adopt(id, cells);
        self.picture_fixed = Some(fix);
        self.picture_caret = true;
        self.image_uploads.push(out);
    }

    /// The caret belongs back where the frame is about to park it, because a placement written at
    /// the cursor left it inside the picture. The head asks once, with the bytes it is about to
    /// write, and the answer is the same cell `draw_with_cursor` is given a line later.
    pub fn take_picture_caret(&mut self) -> bool {
        std::mem::take(&mut self.picture_caret)
    }

    /// The box the viewer draws a picture in, for the box `native` asks for: the pane's fit, or -
    /// where the terminal has said how big its cell is and the pane holds it - one pixel of the
    /// screen per pixel of the picture. A terminal that never answered has no native size to give,
    /// and `n` offers the box the conversation draws the picture in; a 1:1 box the pane cannot hold
    /// is the fit, because the toggle is about size and a picture cut off is not a picture at its
    /// own size.
    pub(crate) fn picture_box(
        &self,
        px: (Option<u32>, Option<u32>),
        native: bool,
        width: usize,
        body: usize,
    ) -> (u32, u32) {
        let fit = Self::picture_cells(px, width, body, self.cell_px);
        if !native {
            return fit;
        }
        if let Some(one) = Self::native_cells(px, width, body, self.cell_px) {
            return one;
        }
        let inline = Self::inline_cells(px, self.cfg.width);
        if inline.0 <= width as u32 && inline.1 <= body as u32 && inline != (0, 0) {
            inline
        } else {
            fit
        }
    }

    /// The repository a red notice open in the popup is about: the key `m` mutes it.
    pub(crate) fn popup_red_repo(&self) -> Option<String> {
        match &self.diff_popup.as_ref()?.body {
            PopupBody::Notice { text, .. } => crate::ui::transcript::red_card::red_repo(text),
            _ => None,
        }
    }

    /// The popup owns the keyboard while it is open: arrows, the paging keys, `ctrl-]` to the
    /// editor, Esc to close. Except while a decision is open, when it keeps only the keys that
    /// cannot be the card's (Esc, `ctrl-c`, `ctrl-]`, wheel, paging), or the card is unanswerable.
    pub(crate) fn key_diff_popup(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        let deciding = !self.open.is_empty();
        // The leave card was opened by a key that means leaving, and it is drawn in the chrome with
        // no pane of its own to hold the keys: a pane in front hands them back, or an operator who
        // said "I am leaving" cannot answer their own card. See `App::key_quit_card`.
        if self.diff_popup.is_none() || self.quit_card {
            return ControlFlow::Continue(());
        }
        if deciding
            && !matches!(
                k,
                Key::Esc
                    | Key::CtrlC
                    | Key::CtrlBracket
                    | Key::WheelUp
                    | Key::WheelDown
                    | Key::PageUp
                    | Key::PageDown
            )
        {
            return ControlFlow::Continue(());
        }
        // `m` on a red notice mutes its repository for this folder, and re-reads the rows so the
        // config pane's checkbox follows (the daemon pushes nothing).
        if matches!(k, Key::Char('m'))
            && let Some(repo) = self.popup_red_repo()
        {
            self.close_popup();
            self.say(&format!("/listen -{repo} (asking the daemon)"));
            self.queued.push(Action::Settings);
            return ControlFlow::Break(Some(Action::Slash {
                line: format!("listen -{repo}"),
            }));
        }
        let Some(p) = self.diff_popup.as_mut() else {
            return ControlFlow::Continue(());
        };
        let len = p.laid.as_ref().map_or(0, |l| l.rows.len());
        let page = p.room.max(1);
        let max = len.saturating_sub(page);
        match k {
            Key::Esc | Key::CtrlC => {
                // The viewer is the whole rectangle, so a payload window open under it was not on
                // the screen: the press that leaves the picture leaves the window too, and the
                // conversation is what the reader had before ctrl-v.
                let picture = self.picture_viewer_open();
                self.close_popup();
                if picture && self.payload_window_open() {
                    self.close_payload_window();
                }
                // The press that closed the view was spent closing, and it is the first half of the
                // interrupt pair: what the reader reaches Esc for under a detail view is the turn
                // running behind it, so the next press is the stop and not another arming.
                // Ctrl+C belongs to the quit pair, and a card keeps its keys.
                if matches!(k, Key::Esc) && !deciding && self.an_esc_would_stop_a_turn() {
                    self.editor.arm_interrupt(self.now_ms);
                }
            }
            // `ctrl-]` edits a change; a notice has no file behind it, so the key is the
            // popup's and does nothing.
            Key::CtrlBracket => {
                if let PopupBody::Change(f) = &p.body {
                    let f = f.clone();
                    self.close_popup();
                    self.open_in_editor(&f);
                }
            }
            Key::Up => p.scroll = p.scroll.saturating_sub(1),
            Key::Down => p.scroll = (p.scroll + 1).min(max),
            Key::WheelUp => p.scroll = p.scroll.saturating_sub(3),
            Key::WheelDown => p.scroll = (p.scroll + 3).min(max),
            Key::PageUp => p.scroll = p.scroll.saturating_sub(page),
            Key::PageDown => p.scroll = (p.scroll + page).min(max),
            Key::Home => p.scroll = 0,
            Key::End => p.scroll = max,
            // `n` asks for the picture at its own size instead of the pane's fit, and back: one
            // pixel of the screen per pixel of the image where the terminal has said how big its
            // cell is, and the box the conversation draws it in where it has not. The layout is
            // re-taken, since the box the frame draws changed with the answer.
            Key::Char('n') if matches!(p.body, PopupBody::Picture { .. }) => {
                p.native = !p.native;
                p.laid = None;
                p.placed = false;
            }
            // `s` on a picture opened from a mermaid card: the raw source it was drawn from,
            // in the popup the card's click opened before the picture viewer.
            Key::Char('s')
                if matches!(
                    &p.body,
                    PopupBody::Picture {
                        source: Some(_),
                        ..
                    }
                ) =>
            {
                if let PopupBody::Picture {
                    source: Some(src), ..
                } = &p.body
                {
                    let src = src.clone();
                    let lines = src.lines().count();
                    self.open_text_popup(
                        src,
                        (
                            format!(
                                "mermaid · {lines} line{}",
                                if lines == 1 { "" } else { "s" }
                            ),
                            rano::style::Role::Strong,
                        ),
                    );
                }
            }
            // Everything else is the popup's too: a letter typed while reading a diff must not
            // land in the composer underneath, unseen.
            _ => {}
        }
        // A view of text that is still arriving follows its own end until the reader moves away
        // from it, and `End` puts them back on the tail - the same rule the conversation's own
        // `following()` keeps. See `DiffPopup::follow`. Asked of a SECOND borrow, because the key
        // handlers above close the popup and a borrow live across them is a borrow across
        // `self`.
        if let Some(p) = self.diff_popup.as_mut()
            && matches!(p.body, PopupBody::Summary)
        {
            let len = p.laid.as_ref().map_or(0, |l| l.rows.len());
            p.follow = p.scroll >= len.saturating_sub(p.room.max(1));
        }
        // No `self.repaint`: the frame is built and diffed every tick, so a scroll costs exactly
        // the rows it moved.
        ControlFlow::Break(None)
    }
}

/// A picture placed AT THE CURSOR, scaled to `cols` by `rows` cells: rano's `image_place` without
/// the `U=1` that makes a placement virtual, since a virtual placement is drawn where its
/// placeholders are and a box past the row-mark table has none. The delete that comes first is
/// rano's own shape: it takes the placement the last frame made under the same id, so a box that
/// moved is one picture and not two, and `p=1` is the placement id rano's placeholders carry in
/// their underline colour. A `crop` names the source rectangle `(x, y, w, h)` in the picture's
/// pixels that fills the box - what a tall picture scrolled to a part of its rows shows.
pub(crate) fn picture_place_at(
    id: u32,
    cols: u32,
    rows: u32,
    crop: Option<(u32, u32, u32, u32)>,
) -> Vec<u8> {
    let crop = match crop {
        Some((x, y, w, h)) => format!(",x={x},y={y},w={w},h={h}"),
        None => String::new(),
    };
    format!("\x1b_Ga=d,d=i,i={id},q=2\x1b\\\x1b_Ga=p,i={id},p=1,c={cols},r={rows}{crop},q=2\x1b\\")
        .into_bytes()
}

/// Where a picture placed AT THE CURSOR was put: its box, the screen cell it starts at, and the
/// source rectangle it shows when the picture is taller than its box. A whole-view picture taller
/// than the pane is cropped to the rows it has scrolled to, so a scroll that moved the crop is a
/// placement that says something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PictureFix {
    pub(crate) cells: (u32, u32),
    pub(crate) at: (usize, usize),
    pub(crate) crop: Option<(u32, u32, u32, u32)>,
}

/// The box a picture's popup draws it in: the pane's fit, the 1:1 box `n` toggles (which wins over
/// a whole view), or the whole view a mermaid card opens - the pane's full width at the picture's
/// own shape, scrolled when it is taller than the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PictureView {
    Fit,
    Native,
    Whole,
}

impl PictureView {
    pub(crate) fn of(native: bool, whole: bool) -> PictureView {
        match (native, whole) {
            (true, _) => PictureView::Native,
            (false, true) => PictureView::Whole,
            (false, false) => PictureView::Fit,
        }
    }
}

/// A row that shows a change: one carrying the diff's added or removed tint, or the sign
/// column - the tint is a colour, and a head drawing without colour (`Palette::None`) has no
/// roles at all, while the `-`/`+` span is the same fact in both.
fn changed(l: &Line) -> bool {
    let tint = |r: Role| matches!(r, Role::Added | Role::Removed);
    l.style.roles().any(tint)
        || l.spans
            .iter()
            .any(|s| s.style.roles().any(tint) || s.content == "-" || s.content == "+")
}

/// The whole file as it was before the edit: the file now, with the edit's `after` excerpt
/// put back to its `before`. `None` when the file at the excerpt's place is not what the edit
/// left - then the whole-file view would be a diff of somebody else's change.
pub(crate) fn whole_file_before(now: &str, c: &rano::review::Change) -> Option<String> {
    let lines: Vec<&str> = now.lines().collect();
    let after: Vec<&str> = c.after.lines().collect();
    let at = c.after_start.saturating_sub(1);
    if at + after.len() > lines.len() || lines[at..at + after.len()] != after[..] {
        return None;
    }
    let mut old: Vec<&str> = lines[..at].to_vec();
    old.extend(c.before.lines());
    old.extend(&lines[at + after.len()..]);
    let mut s = old.join("\n");
    if now.ends_with('\n') {
        s.push('\n');
    }
    Some(s)
}

/// A System row's text, and whether it is the prompt the session opened with - `None` for
/// any other row.
/// The text of an operator row that hands a skill over, or `None` for any other row.
pub(crate) fn skill_row_text(it: &letibot_sessionlog::view::SnapshotItem) -> Option<String> {
    match it.item.as_ref()? {
        letibot_transcript::TranscriptItem::User {
            parts,
            speaker: letibot_transcript::Speaker::Operator,
        } => {
            let text = crate::ui::transcript::user::user_text(parts);
            crate::ui::transcript::blocks::fold_skill(&text).map(|_| text)
        }
        _ => None,
    }
}

/// The shadow session a shadow row names on its `shadow session: ` line.
pub(crate) fn shadow_session_of(body: &str) -> Option<String> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("shadow session: "))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// An offer row's headline and what a click opens, or `None` for any other row.
pub(crate) fn offer_row_text(
    it: &letibot_sessionlog::view::SnapshotItem,
) -> Option<(String, String)> {
    match it.item.as_ref()? {
        letibot_transcript::TranscriptItem::Offer { title, body, .. } => {
            let head = title.lines().next().unwrap_or("").trim().to_string();
            let text = if body.trim().is_empty() {
                title.clone()
            } else {
                body.clone()
            };
            Some((head, text))
        }
        // The line the model was sent, whole, and what it pointed at under it.
        item @ letibot_transcript::TranscriptItem::Notice { text, .. } => {
            let o = letibot_transcript::offer::Offered::of(item)?;
            let text = match o.body.trim().is_empty() {
                true => text.clone(),
                false => format!("{text}\n\n{}", o.body),
            };
            Some((o.title, text))
        }
        _ => None,
    }
}

pub(crate) fn system_row_text(
    it: &letibot_sessionlog::view::SnapshotItem,
) -> Option<(String, bool)> {
    match it.item.as_ref()? {
        letibot_transcript::TranscriptItem::System { text, origin } => Some((
            text.clone(),
            *origin == letibot_transcript::SystemOrigin::Bootstrap,
        )),
        _ => None,
    }
}
