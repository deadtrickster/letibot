//! The terminal's own clipboard, over ssh and tmux: the terminal answers a paste with the types it
//! holds (kitty's OSC 5522, `rano::term::clipboard`), this picks one and reads it. A picture lands
//! as the chip a local read makes, and text goes on as the bracketed paste it would have been.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rano::term::{ClipPacket, ClipRead, ClipStatus, Event};

use crate::app::App;
use crate::app::attachments::Read;

/// The pictures this head takes, in the order it asks for them.
const PICTURES: [&str; 2] = ["image/png", "image/jpeg"];
const TEXT: &str = "text/plain";

/// The most one read keeps. The daemon and every provider refuse a picture far smaller.
const CAP: usize = 32 * 1024 * 1024;

/// How long a read may go without a packet before it is given up. Text is shorter: keys typed
/// after the paste wait behind it.
const TEXT_IDLE: Duration = Duration::from_secs(3);
const PICTURE_IDLE: Duration = Duration::from_secs(10);

/// What a paste event says is there, and the one-time password it may be read with.
#[derive(Debug, Default)]
struct Offer {
    pw: Option<String>,
    primary: bool,
    types: Vec<String>,
}

impl Offer {
    fn has_picture(&self) -> bool {
        self.types.iter().any(|t| PICTURES.contains(&t.as_str()))
    }
}

/// The read in flight.
#[derive(Debug)]
struct Reading {
    id: String,
    mime: &'static str,
    got: Vec<u8>,
    heard: Instant,
}

impl Reading {
    fn is_text(&self) -> bool {
        self.mime == TEXT
    }

    /// Is `p` this read's? One without an id is, unless it is a paste event's: those carry a
    /// password, or come inside a listing.
    fn owns(&self, p: &ClipPacket, in_listing: bool) -> bool {
        match &p.id {
            Some(id) => *id == self.id,
            None => p.pw.is_none() && !in_listing,
        }
    }
}

/// What waits behind the read in flight, in the order it arrived.
#[derive(Debug)]
enum Held {
    Event(Event),
    Offer(Offer),
}

/// The paste events of one head.
#[derive(Debug, Default)]
pub(crate) struct PasteEvents {
    /// The listing being received.
    listing: Option<Offer>,
    reading: Option<Reading>,
    held: VecDeque<Held>,
    /// Numbers the reads, so a late packet of one given up is not the next one's.
    reads: u64,
    /// Reads to write to the terminal, which is the loop's to do.
    requests: Vec<ClipRead>,
    /// Bytes for a `!term` pane's program: it reads bytes and not events.
    for_pane: Vec<u8>,
}

impl PasteEvents {
    /// Whether what is typed now would overtake a paste made before it.
    fn holds(&self) -> bool {
        self.reading.as_ref().is_some_and(Reading::is_text)
            || self.held.iter().any(|h| match h {
                Held::Event(_) => true,
                // A picture's chip lands when it lands; only text has a place to keep.
                Held::Offer(o) => !o.has_picture(),
            })
    }
}

impl App {
    /// The reads to send the terminal since the last call.
    pub(crate) fn take_clip_reads(&mut self) -> Vec<ClipRead> {
        std::mem::take(&mut self.paste_events.requests)
    }

    /// One read's events with the clipboard's packets taken out and the pastes they became put in.
    pub(crate) fn follow_paste_events(&mut self, events: Vec<Event>, now: Instant) -> Vec<Event> {
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            match e {
                Event::Clipboard(p) => self.clip_packet(p, now, &mut out),
                Event::Key(_) | Event::Paste(_) if self.paste_events.holds() => {
                    self.paste_events.held.push_back(Held::Event(e));
                }
                e => out.push(e),
            }
        }
        let idle = self.paste_events.reading.as_ref().is_some_and(|r| {
            let limit = if r.is_text() { TEXT_IDLE } else { PICTURE_IDLE };
            now.saturating_duration_since(r.heard) >= limit
        });
        if idle {
            self.say("the terminal stopped sending its clipboard — nothing was pasted");
            self.read_over(now, &mut out);
        }
        out
    }

    /// The bytes a `!term` pane's program is sent for this read: the terminal's own, behind a paste
    /// that is still arriving.
    pub(crate) fn pane_bytes(&mut self, raw: Vec<u8>) -> Vec<u8> {
        let p = &mut self.paste_events;
        if !self.term.as_ref().is_some_and(|t| !t.detached) {
            p.for_pane.clear();
            return raw;
        }
        p.for_pane.extend_from_slice(&raw);
        if p.holds() {
            Vec::new()
        } else {
            std::mem::take(&mut p.for_pane)
        }
    }

    fn clip_packet(&mut self, p: ClipPacket, now: Instant, out: &mut Vec<Event>) {
        let in_listing = self.paste_events.listing.is_some();
        let reading = self.paste_events.reading.as_ref();
        if reading.is_some_and(|r| r.owns(&p, in_listing)) {
            return self.read_packet(p, now, out);
        }
        // A read's packet with no read to own it: one given up, or past the cap.
        if p.id.is_some() {
            return;
        }
        match (&p.status, p.listing()) {
            (ClipStatus::Ok, _) => {
                self.paste_events.listing = Some(Offer {
                    pw: p.pw,
                    primary: p.primary,
                    types: Vec::new(),
                });
            }
            (_, Some(types)) => {
                if let Some(o) = self.paste_events.listing.as_mut() {
                    o.types.extend(types);
                }
            }
            (ClipStatus::Done, _) => {
                if let Some(offer) = self.paste_events.listing.take() {
                    if self.paste_events.reading.is_some() || self.paste_events.holds() {
                        self.paste_events.held.push_back(Held::Offer(offer));
                    } else {
                        self.take_offer(offer, now);
                    }
                }
            }
            _ => self.paste_events.listing = None,
        }
    }

    /// Whether a picture pasted now has the composer to land in. A card, a program and the editor
    /// take text only.
    fn picture_lands(&self) -> bool {
        !self.pane_open()
            && self.diff_popup.is_none()
            && self.card_up().is_none()
            && !self.pick_card_up()
            && self.find.is_none()
            && !(self.editor_takes_input() && self.edit_pane.as_ref().is_some_and(|p| p.focused))
    }

    /// Ask for the type this head wants most, or say what the clipboard holds instead.
    fn take_offer(&mut self, offer: Offer, now: Instant) {
        let has = |m: &&str| offer.types.iter().any(|t| t == m);
        let picture = PICTURES
            .into_iter()
            .find(has)
            .filter(|_| self.picture_lands());
        let Some(mime) = picture.or(Some(TEXT).filter(|t| has(t))) else {
            let said = if offer.has_picture() {
                Some("a picture is pasted into the message — nothing here takes one".to_string())
            } else {
                let types = offer.types.join(", ");
                match offer.types.iter().any(|t| t.starts_with("image/")) {
                    _ if types.is_empty() => Read::Empty,
                    true => Read::Picture(types),
                    false => Read::Other(types),
                }
                .said()
            };
            if let Some(said) = said {
                self.say(&said);
            }
            return;
        };
        let p = &mut self.paste_events;
        p.reads += 1;
        let id = format!("letibot-{}", p.reads);
        p.requests.push(ClipRead {
            mime: mime.to_string(),
            pw: offer.pw,
            id: id.clone(),
            primary: offer.primary,
        });
        p.reading = Some(Reading {
            id,
            mime,
            got: Vec::new(),
            heard: now,
        });
    }

    fn read_packet(&mut self, p: ClipPacket, now: Instant, out: &mut Vec<Event>) {
        let Some(r) = self.paste_events.reading.as_mut() else {
            return;
        };
        r.heard = now;
        match p.status {
            ClipStatus::Ok => {}
            ClipStatus::Data => {
                if p.mime.as_deref() != Some(r.mime) {
                    return;
                }
                if r.got.len() + p.data.len() > CAP {
                    self.say(&format!(
                        "the clipboard holds more than {} — nothing was pasted",
                        crate::app::attachments::size_said(CAP as u64)
                    ));
                    return self.read_over(now, out);
                }
                r.got.extend_from_slice(&p.data);
            }
            ClipStatus::Done => {
                let (mime, got) = (r.mime, std::mem::take(&mut r.got));
                if got.is_empty() {
                    self.say(&format!(
                        "the terminal offered {mime} and sent none of it — nothing was pasted"
                    ));
                } else if mime == TEXT {
                    self.pasted_text(&String::from_utf8_lossy(&got), out);
                } else {
                    self.attach_picture(&got, mime);
                }
                self.read_over(now, out);
            }
            ClipStatus::Error(code) => {
                self.say(&format!(
                    "the terminal refused its clipboard ({code}) — nothing was pasted"
                ));
                self.read_over(now, out);
            }
        }
    }

    /// Text off the clipboard, on its way as the paste the terminal would have sent.
    fn pasted_text(&mut self, text: &str, out: &mut Vec<Event>) {
        // A terminal blanks control characters in a paste, the ESC that could end its brackets
        // among them. Read this way they arrive raw.
        let clean: String = text
            .chars()
            .map(|c| match c {
                '\n' | '\r' | '\t' => c,
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        if self.pane_open() {
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend_from_slice(clean.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            // In front of what was typed while it was on its way.
            bytes.append(&mut self.paste_events.for_pane);
            self.paste_events.for_pane = bytes;
        } else {
            out.push(Event::Paste(clean));
        }
    }

    /// The read is over: let go what waited behind it, as far as the next paste.
    fn read_over(&mut self, now: Instant, out: &mut Vec<Event>) {
        self.paste_events.reading = None;
        while let Some(held) = self.paste_events.held.pop_front() {
            match held {
                Held::Event(e) => out.push(e),
                Held::Offer(offer) if self.paste_events.reading.is_some() => {
                    self.paste_events.held.push_front(Held::Offer(offer));
                    return;
                }
                Held::Offer(offer) => {
                    self.take_offer(offer, now);
                    if self
                        .paste_events
                        .reading
                        .as_ref()
                        .is_some_and(Reading::is_text)
                    {
                        return;
                    }
                }
            }
        }
    }
}
