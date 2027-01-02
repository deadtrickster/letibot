//! The `/rooms` view's state: the channels, the messages read so far, what was shown, and the
//! requests that keep them fresh. A head has no push for chat, so the view polls its daemon while
//! it is open and acks what it showed. The chat is the coordinator's: nothing here is a source.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::app::*;

/// How often the open view asks for new messages and counts.
pub(crate) const POLL_MS: u64 = 2_000;
/// While the view is closed only the room list is asked for: counts, no history.
pub(crate) const CLOSED_POLL_MS: u64 = 10_000;

/// The coordinator's ring size per room. This head keeps up to four rings of one room.
const KEEP: usize = 500;

/// Request id prefix of a page-back read, so its answer is told from a poll's.
pub(crate) const OLDER: &str = "older:";

/// Request id prefix of a `/search`, so the room's own hits are told from a poll's.
pub(crate) const SEARCH: &str = "search:";

/// Request id prefix of the details popup's read of one room record (`record:<room>:<seq>`), so
/// its answer fills that popup and is never merged into a channel's ring.
pub(crate) const RECORD: &str = "record:";

/// Request id prefix of the operator's read of every dm on the box, so its answer fills that one
/// channel instead of a peer's.
pub(crate) const DMS: &str = "dms:";

/// Request id prefix of a `/pin` or `/react`, so its answer is said where it was typed.
pub(crate) const MARK: &str = "mark:";

/// Request id prefix of a `#<seq>` link's read, whose answer belongs to its popup, not a channel.
pub(crate) const REF: &str = "ref:";

/// The channel key of the every-dm view: one key, because it is one view.
pub(crate) const ALL_DMS: &str = "alldms";

/// How many dms the every-dm view asks for: the most one read returns.
const DMS_READ: u32 = 300;

/// Messages asked for per page back, the most one read returns.
const PAGE: u32 = 200;

/// The name the head speaks under.
pub(crate) const OPERATOR: &str = "operator";

/// The ref starting at `at`, and the end of its linked text without sentence punctuation. Requiring
/// a token boundary keeps a valid-looking numeric suffix inside a malformed token from becoming a ref.
pub(crate) fn message_ref_at(text: &str, at: usize) -> Option<(letibot_room::MessageRef, usize)> {
    let boundary = at == 0
        || text
            .get(..at)?
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
    if !boundary {
        return None;
    }
    let tail = text.get(at..)?;
    let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
    let token = &tail[..end];
    let linked = token.trim_end_matches(['.', ',', ':', ';']);
    let reference = letibot_room::MessageRef::parse(token)?;
    Some((reference, at + linked.len()))
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct RoomRow {
    pub id: String,
    #[serde(default)]
    pub members: u64,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub unread: u64,
    /// The project's folder name, empty for the host room.
    #[serde(default)]
    pub label: String,
    /// When the coordinator put this room out of sight. An archived room is not one a person picks
    /// from: it is out of the list and out of `ctrl-k`, and it still reads back by its id.
    #[serde(default)]
    pub archived_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct ChatRef {
    pub kind: String,
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[allow(dead_code)] // P2 draws the pictures and the size; the wire carries them from P0.
pub(crate) struct Attach {
    /// The sha256 hex of the bytes: what a `![alt](blob:ID)` in the text names.
    pub id: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bytes: u64,
    /// The picture's size, when the coordinator could read it out of the header.
    #[serde(default)]
    pub w: Option<u32>,
    #[serde(default)]
    pub h: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Msg {
    pub seq: u64,
    #[serde(default)]
    pub ts: u64,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub thread: Option<u64>,
    #[serde(default)]
    pub refs: Vec<ChatRef>,
    /// The pictures and files the message carries, defaulted so a coordinator that predates them
    /// parses exactly as before.
    #[serde(default)]
    #[allow(dead_code)] // P2 draws them.
    pub attachments: Vec<Attach>,
    #[serde(default)]
    pub text: String,
}

impl Msg {
    /// The label the author was drawn by when it posted, which the room records as a `nick` ref.
    /// `None` for a message written while its author names itself, and for every line older than
    /// the ref - neither is drawn with a name it was not posted under.
    pub(crate) fn nick(&self) -> Option<&str> {
        self.refs
            .iter()
            .find(|r| r.kind == letibot_plugin::pane::NICK && !r.id.trim().is_empty())
            .map(|r| r.id.trim())
    }
}

/// Who pinned a line and when, with what the line said: the strip outlives the ring, so it reads
/// a pin whose line this head never loaded.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct Pinned {
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub ms: u64,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub ts: u64,
    #[serde(default)]
    pub text: String,
    /// The line's own kind word when it is not a plain post (`announce` is a banner).
    #[serde(default)]
    pub say: String,
}

/// One line's marks: its pin, and who reacted with which word.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct Marks {
    #[serde(default)]
    pub pinned: Option<Pinned>,
    #[serde(default)]
    pub reactions: BTreeMap<String, BTreeSet<String>>,
}

impl Marks {
    /// No pin and no reaction: the room drops a line whose marks are all gone, and so does the
    /// view, so a line that was unpinned stops wearing the glyph.
    pub(crate) fn is_empty(&self) -> bool {
        self.pinned.is_none() && self.reactions.is_empty()
    }

    /// How many reacted with each word, which is what the line draws beside its `#seq`.
    pub(crate) fn counts(&self) -> BTreeMap<String, u32> {
        self.reactions
            .iter()
            .map(|(word, who)| (word.clone(), who.len() as u32))
            .collect()
    }
}

/// One line's marks as the room's `marks` read answers them: the room and `seq` beside the marks.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct MarkView {
    #[serde(default)]
    pub seq: u64,
    #[serde(flatten)]
    pub marks: Marks,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Member {
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub label: String,
    /// The project the member works in, empty when it has none.
    #[serde(default)]
    pub project: String,
    /// The session's id, whatever `name` shows.
    #[serde(default)]
    pub id: String,
    /// The seat's stable id (`lab2x1/cc-…`), which is what a board or a wait is filed under: what a
    /// view is given where it has an id and needs the label a person reads.
    #[serde(default)]
    pub seat_id: String,
    /// The room's own coordinator, or the agent it dials in for a tag. Nobody started these: the
    /// default listing leaves them out and the roster key lists them.
    #[serde(default)]
    pub infra: bool,
    /// The coordinator's verdict that nobody has heard from this seat for a day, whatever state it
    /// last reported. A head has no age of its own for a seat on another box - the instant of a
    /// failed call lives in the forwarded state, which no head reads - so this verdict is the only
    /// one there is.
    #[serde(default)]
    pub gone: bool,
    /// A session's derived presence, already worded by the coordinator.
    #[serde(default)]
    pub seat: Option<SeatRow>,
}

impl Member {
    /// Whether this member is one a person chats with: connected, and neither the room's own
    /// infrastructure nor a seat nobody has heard from in a day. A DM still reaches both - this is
    /// about being offered as a target, not about being reachable.
    pub(crate) fn chatable(&self) -> bool {
        self.connected && !self.infra && !self.gone
    }
}

/// The coordinator's derived presence for one seat: the head draws its words and never derives.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct SeatRow {
    /// `in_turn`, `idle`, `rate_limited`, `provider_error`, `waiting`, `stopped` or `unknown`.
    #[serde(default)]
    pub state: String,
    /// The state in words: `in turn 3m`, `rate-limited, paused until 21:02:27 UTC (4m left)`.
    #[serde(default)]
    pub says: String,
    /// What it works on: the row, `repo@branch`, the last files.
    #[serde(default)]
    pub doing: String,
    /// Its live ownership claims, worded: `crates/room/** 52m left`.
    #[serde(default)]
    pub owns: Vec<String>,
    /// What a `waiting` seat waits on, typed: the mark is read from this.
    #[serde(default)]
    pub pending: Vec<letibot_transcript::pending::Pending>,
}

impl SeatRow {
    /// The seat cannot act on a message now: drawn as a warning, not as presence.
    pub fn cannot_act(&self) -> bool {
        matches!(
            self.state.as_str(),
            "rate_limited" | "provider_error" | "stopped"
        )
    }
}

/// One line of the coordinator's signal scorecard: a sender, and what followed its messages.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct SignalRow {
    pub key: String,
    #[serde(default)]
    pub msgs: u64,
    #[serde(default)]
    pub acted: u64,
    #[serde(default)]
    pub pending: u64,
    #[serde(default)]
    pub replies: u64,
    #[serde(default)]
    pub wakes: u64,
    #[serde(default)]
    pub silent: u64,
    #[serde(default)]
    pub silent_tokens: u64,
    #[serde(default)]
    pub refused: u64,
}

impl SignalRow {
    /// `name 3/5 60% r0.8 z2/4 410t n1`: acted of closed, replies per message, silent of wakes
    /// with their tokens, null posts refused. Parts with nothing to say are left out.
    pub(crate) fn line(&self) -> String {
        let pct = (self.acted * 100).checked_div(self.msgs).unwrap_or(0);
        let all = self.msgs + self.pending;
        let rep = if all == 0 {
            0.0
        } else {
            self.replies as f64 / all as f64
        };
        let mut s = format!("{} {}/{} {pct}% r{rep:.1}", self.key, self.acted, self.msgs);
        if self.wakes > 0 {
            s.push_str(&format!(
                " z{}/{} {}t",
                self.silent, self.wakes, self.silent_tokens
            ));
        }
        if self.refused > 0 {
            s.push_str(&format!(" n{}", self.refused));
        }
        s
    }
}

/// The scorecard as the coordinator answered it.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct Signals {
    #[serde(default)]
    pub window_ms: u64,
    #[serde(default)]
    pub senders: Vec<SignalRow>,
    #[serde(default)]
    pub kinds: Vec<SignalRow>,
    #[serde(default)]
    pub forgotten: u64,
}

/// How often an open `/rooms` asks for the scorecard. It moves with a 30 minute window, so the
/// message poll's pace would be waste.
pub(crate) const SIGNALS_POLL_MS: u64 = 15_000;

/// One entry of the channel list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Chan {
    /// `host` or `project/<key>`.
    Room(String),
    /// Direct messages with one principal.
    Dm(String),
    /// One of the operator's own top-level sessions, by session id.
    Session(String),
    /// Every dm on the box, of every pair - the operator's own reading of what the seats say to
    /// each other, and nobody else's. Read-only, and asked for as its own channel.
    AllDms,
}

/// What a row of the left list stands for when it is clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ListRow {
    Chan(Chan),
    /// A repository's queue row, by the repository key the queue snapshot uses.
    Queue(String),
    /// The mute checkbox of that repository's queue row.
    Mute(String),
}

/// A top-level session of the operator's, as the Sessions section lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessInfo {
    pub id: String,
    pub name: String,
    pub project: String,
    /// `running`, `idle` or `asking`.
    pub state: &'static str,
}

/// A line this head sent and is still answerable for, under the request id it went out with.
/// The composer is already empty when it leaves, so until it lands this record is the only
/// copy of the words - and once it fails, the only place the reason is kept.
#[derive(Debug, Clone)]
pub(crate) struct Send {
    pub id: String,
    pub chan: Chan,
    pub thread: Option<u64>,
    pub text: String,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct RoomsView {
    pub rows: Vec<RoomRow>,
    pub msgs: BTreeMap<String, Vec<Msg>>,
    /// Every dm on the box, of every pair, as the operator's own seat reads them. A list of its own
    /// because most of it is other parties' talk: it fills no DM channel, counts as nobody's
    /// unread, and moves no cursor.
    pub dm_all: Vec<Msg>,
    /// Each room's marks by the line's `seq`, keyed as `msgs` is (`dm` for direct messages): the
    /// room's pins and reactions, read when the channel opens and moved in place by the daemon's
    /// pushes.
    pub marks: BTreeMap<String, BTreeMap<u64, Marks>>,
    /// The newest `seq` read per room (`dm` for direct messages): where the next `read` starts.
    pub read_to: BTreeMap<String, u64>,
    /// The newest `seq` shown per channel key.
    pub seen: BTreeMap<String, u64>,
    /// The daemon's marks were asked for: they outlive this head, and seed `seen` once.
    pub marks_asked: bool,
    /// The channel's `seen` mark at the moment it was opened: the unread divider sits before the
    /// first message newer than it, and stays for as long as the channel is selected.
    #[allow(dead_code)] // P2 reads it to place the divider; P4 fills it.
    pub opened_seen: BTreeMap<String, u64>,
    /// The selected channel by identity, never by position: a poll replaces `rows` wholesale,
    /// so a room arriving ahead of the current one would move an index and send the next line
    /// to another channel.
    pub sel: Option<Chan>,
    /// The channel that vanished while selected, named so the view can say so. `None` until a
    /// poll drops the selected channel, cleared by the next explicit move.
    pub gone: Option<String>,
    /// That channel left the list because it was archived rather than because the coordinator
    /// dropped it: the two are different facts and the sentence says which.
    pub gone_archived: bool,
    /// The roster lists the offline members too, not just their count.
    pub roster_all: bool,
    pub roster: BTreeMap<String, Vec<Member>>,
    /// The last draw's member column: its x offset in the pane, its width, and the handle
    /// on each row, so a click is answered from the frame and not recomputed.
    pub member_col: (usize, usize),
    /// The operator's top-level sessions, kept in step with the head's session list.
    pub sessions: Vec<SessInfo>,
    /// The channel list's rows as the last frame drew them: the pane row and the channel on it.
    pub chan_rows: Vec<(usize, ListRow)>,
    /// Sessions the review queue runs (the gatekeeper and its reviewers): what they say is a queue
    /// event, counted on the Queues rows, and never a room message.
    pub queue_authors: BTreeSet<String>,
    /// The Queues row holding the list's one highlight, in place of the selected room.
    pub queue_sel: Option<String>,
    /// The newest queue move each repository's row has shown, by repository key.
    pub queue_seen: BTreeMap<String, u64>,
    /// The newest `seq` of a queue post dropped from each room, so reading the room to its end
    /// still reaches the room's last `seq`.
    pub hidden: BTreeMap<String, u64>,
    pub member_rows: Vec<(usize, String)>,
    /// Rooms whose oldest stored message is on screen, so asking further back finds nothing.
    pub oldest_known: BTreeSet<String>,
    /// Rooms with a page-back request in flight.
    pub paging: BTreeSet<String>,
    /// The chat was at its first line at the last draw: older messages are wanted.
    pub at_top: bool,
    /// The first seq and line count of the last draw, to keep the view in place when a page of
    /// older messages lands above it.
    pub prev_first: Option<(String, u64, usize)>,
    /// The channel the last frame drew: a draw of a different one is a channel being opened, and a
    /// channel opens where the reader stopped reading rather than at the newest line.
    pub drawn_key: Option<String>,
    pub next_poll_ms: u64,
    /// The signal scorecard, once the coordinator has answered, and when to ask again (0 = at
    /// the next poll after the first).
    pub signals: Option<Signals>,
    pub next_signals_ms: u64,
    /// When the host room's roster may be asked for again to name a board question's seat: 0 is
    /// due at once. A head that never opened `/rooms` holds no roster row for the seat that asked.
    pub next_host_roster_ms: u64,
    pub error: Option<String>,
    /// The inbox cursor this head last set.
    pub acked: u64,
    pub said: u64,
    /// Per-head part of a request id, so two heads' ids never collide in the coordinator's
    /// replay window. Set on the first send.
    pub tag: String,
    /// Peers the operator started a DM with that have no message yet.
    pub fresh: BTreeSet<String>,
    /// The scroll limit of the last draw, to tell a view at the tail from one scrolled back.
    pub prev_max: usize,
    /// Any answer has arrived since the view opened.
    pub heard: bool,
    /// Lines this head sent, oldest first, until each lands or is dealt with. Bounded by the
    /// operator's own pace: a record goes when its answer arrives, when it is resent, or when
    /// it is dismissed - never because a poll came back.
    pub sends: Vec<Send>,
}

impl RoomsView {
    /// The label the roster holds for a principal, looked up by the identity it is authored by and
    /// never by the label itself: that is what makes a renamed seat read under its new name. `None`
    /// where no row carries the principal, where the row's name is only its identity again, and for
    /// a roster from a coordinator that sends no identity - those rows keep the older rules.
    pub(crate) fn roster_label(&self, handle: &str) -> Option<String> {
        self.roster.values().flatten().find_map(|m| {
            (!m.id.is_empty() && m.id == handle && !m.name.is_empty() && m.name != m.id)
                .then(|| m.name.clone())
        })
    }

    /// The printed handle the room prints a seat by (`name@box`), when a roster row carries the
    /// seat: the row's `name` looked up by the seat's id and by the name its board is filed under
    /// (`cc@folder`, a session id), with the box taken from the id for a bare nick. `None` where
    /// no row names the seat, or where the name says nothing a reader can use - a bare id is no
    /// handle. The same rule the bridge's seat names print by.
    pub(crate) fn seat_handle(&self, seat: &str) -> Option<String> {
        let seat = seat.trim();
        if seat.is_empty() {
            return None;
        }
        let name = self.roster.values().flatten().find_map(|m| {
            let named =
                (!m.seat_id.is_empty() && m.seat_id == seat) || (!m.id.is_empty() && m.id == seat);
            named
                .then(|| m.name.trim().to_string())
                .filter(|n| !n.is_empty() && n != seat && !n.contains('/'))
        })?;
        if name.contains('@') {
            return Some(name);
        }
        let id = letibot_room::SeatId::parse(seat)?;
        Some(letibot_room::chat::handle_of(&name, id.host()))
    }

    /// The scorecard as text, every sender and every kind.
    pub(crate) fn signals_report(&self) -> String {
        let Some(c) = &self.signals else {
            return "no scorecard yet: open /rooms and wait for a poll".into();
        };
        let mut out = format!(
            "signals, {}m window (acted/closed pct, replies per msg, silent/wakes tokens, null refused)",
            c.window_ms / 60_000
        );
        for (title, rows) in [("senders", &c.senders), ("kinds", &c.kinds)] {
            out.push_str(&format!("\n{title}"));
            for r in rows {
                out.push_str(&format!("\n  {}", r.line()));
            }
        }
        if c.forgotten > 0 {
            out.push_str(&format!("\n{} older messages not counted", c.forgotten));
        }
        out
    }

    /// The principal on the other end of a direct message, from the operator's side.
    fn peer_of(m: &Msg) -> Option<String> {
        if m.author == OPERATOR {
            m.to.clone()
        } else {
            Some(m.author.clone())
        }
    }

    fn peers(&self) -> Vec<String> {
        let mut out: BTreeSet<String> = self.fresh.clone();
        for m in self.msgs.get("dm").into_iter().flatten() {
            out.extend(Self::peer_of(m));
        }
        out.into_iter().collect()
    }

    /// The host room, then the project rooms as the coordinator listed them, then the DMs. An
    /// archived project room is not one of them: it was put away, and a list that still offered it
    /// would be a person walking back into a room they closed.
    pub(crate) fn channels(&self) -> Vec<Chan> {
        let mut out = vec![Chan::Room("host".into())];
        for r in &self.rows {
            if r.id != "host" && r.id != "dm" && r.archived_ms.is_none() {
                out.push(Chan::Room(r.id.clone()));
            }
        }
        let peers = self.peers();
        for s in &self.sessions {
            out.push(Chan::Session(s.id.clone()));
            if peers.contains(&s.id) {
                out.push(Chan::Dm(s.id.clone()));
            }
        }
        out.extend(
            peers
                .into_iter()
                .filter(|p| !self.sessions.iter().any(|s| &s.id == p))
                .map(Chan::Dm),
        );
        // Last, because it is a view over the others rather than a room: every pair's dms on the
        // box, which the operator reads and cannot speak into.
        out.push(Chan::AllDms);
        out
    }

    /// The selected channel, if it is still a channel: a poll that dropped it selects nothing
    /// rather than landing the next line on whichever channel took its index.
    pub(crate) fn selected(&self) -> Option<Chan> {
        let all = self.channels();
        self.sel.clone().filter(|c| all.contains(c))
    }

    pub(crate) fn key(c: &Chan) -> String {
        match c {
            Chan::Room(id) => id.clone(),
            Chan::Dm(p) => format!("dm:{p}"),
            Chan::Session(id) => format!("session:{id}"),
            Chan::AllDms => ALL_DMS.into(),
        }
    }

    pub(crate) fn messages(&self, c: &Chan) -> Vec<&Msg> {
        match c {
            Chan::Room(id) => self.msgs.get(id).into_iter().flatten().collect(),
            Chan::Session(_) => Vec::new(),
            Chan::Dm(p) => self
                .msgs
                .get("dm")
                .into_iter()
                .flatten()
                .filter(|m| Self::peer_of(m).as_deref() == Some(p.as_str()))
                .collect(),
            Chan::AllDms => self.dm_threads(),
        }
    }

    /// The marks the channel's lines carry, by `seq`: what the room answered when it was read and
    /// what the daemon pushed since. A dm channel reads them out of the one `dm` room and keeps
    /// only its own peer's lines.
    pub(crate) fn marks_of(&self, c: &Chan) -> BTreeMap<u64, Marks> {
        match c {
            Chan::Room(id) => self.marks.get(id).cloned().unwrap_or_default(),
            Chan::Dm(_) => {
                let mine: BTreeSet<u64> = self.messages(c).iter().map(|m| m.seq).collect();
                self.marks
                    .get("dm")
                    .map(|all| {
                        all.iter()
                            .filter(|(seq, _)| mine.contains(seq))
                            .map(|(seq, m)| (*seq, m.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            Chan::Session(_) | Chan::AllDms => BTreeMap::new(),
        }
    }

    /// The channel's pinned lines, newest pin first. A pin keeps the line's words, so the strip
    /// reads a pin whose line the ring has already let go.
    pub(crate) fn pins_of(&self, c: &Chan) -> Vec<(u64, Pinned)> {
        let mut pins: Vec<(u64, Pinned)> = self
            .marks_of(c)
            .into_iter()
            .filter_map(|(seq, m)| m.pinned.map(|p| (seq, p)))
            .collect();
        pins.sort_by_key(|(seq, p)| (std::cmp::Reverse(p.ms), *seq));
        pins
    }

    /// One line's marks as they stand now. Empty marks drop the line, so an unpin or a last
    /// reaction taken off stops drawing the glyph.
    pub(crate) fn set_marks(&mut self, room: &str, seq: u64, marks: Marks) {
        let by_seq = self.marks.entry(room.to_string()).or_default();
        if marks.is_empty() {
            by_seq.remove(&seq);
        } else {
            by_seq.insert(seq, marks);
        }
    }

    /// A room's whole marks as its `marks` read answered them: the answer is the room's state, so a
    /// line it does not name has no marks now. A push that lands while the read was in flight is
    /// healed by the next poll, which is the net under this too.
    pub(crate) fn merge_marks(&mut self, room: &str, rows: Vec<MarkView>) {
        let by_seq = self.marks.entry(room.to_string()).or_default();
        by_seq.clear();
        for row in rows {
            if !row.marks.is_empty() {
                by_seq.insert(row.seq, row.marks);
            }
        }
    }

    /// Every dm the head holds, grouped by the pair that said it: the threads newest first, and
    /// each thread's own rows oldest first, so a pair reads as the conversation it was.
    fn dm_threads(&self) -> Vec<&Msg> {
        let mut pairs: BTreeMap<String, Vec<&Msg>> = BTreeMap::new();
        for m in &self.dm_all {
            pairs.entry(dm_pair(m)).or_default().push(m);
        }
        let mut threads: Vec<(u64, Vec<&Msg>)> = pairs
            .into_values()
            .map(|mut rows| {
                rows.sort_by_key(|m| m.seq);
                let newest = rows.last().map_or(0, |m| m.seq);
                (newest, rows)
            })
            .collect();
        threads.sort_by(|(a, _), (b, _)| b.cmp(a));
        threads.into_iter().flat_map(|(_, rows)| rows).collect()
    }

    /// Messages of `c` the operator has not been shown.
    pub(crate) fn unread(&self, c: &Chan) -> u64 {
        let seen = self.seen.get(&Self::key(c)).copied().unwrap_or(0);
        match c {
            Chan::Room(id) => self
                .rows
                .iter()
                .find(|r| &r.id == id)
                .filter(|r| r.last_seq > seen)
                .map_or(0, |r| {
                    // The coordinator counts from one cursor for the whole log, which a held ack
                    // leaves behind what this head showed: past a known mark only what followed
                    // it is news.
                    if seen == 0 {
                        return r.unread;
                    }
                    let loaded = self.msgs.get(id).map_or(&[][..], Vec::as_slice);
                    let top = loaded
                        .last()
                        .map_or(0, |m| m.seq)
                        .max(self.hidden.get(id).copied().unwrap_or(0));
                    let after = loaded
                        .iter()
                        .filter(|m| m.author != OPERATOR && m.seq > seen)
                        .count() as u64;
                    r.unread.min(after + u64::from(r.last_seq > top))
                }),
            Chan::Dm(_) => self
                .messages(c)
                .iter()
                .filter(|m| m.author != OPERATOR && m.seq > seen)
                .count() as u64,
            Chan::Session(id) => self.unread(&Chan::Dm(id.clone())),
            // Nobody's unread: these are other pairs' words, which no cursor of this head's may
            // count or clear.
            Chan::AllDms => 0,
        }
    }

    /// Unread messages across the rooms the coordinator listed, from the last room list. An
    /// archived room is not counted: the head gives no way to open it, so a count for it would be a
    /// number a person can never get rid of.
    pub(crate) fn unread_total(&self) -> u64 {
        self.rows
            .iter()
            .filter(|r| r.archived_ms.is_none())
            .map(|r| self.unread(&Chan::Room(r.id.clone())))
            .sum()
    }

    /// A send of ours failed: keep the line and put the reason on it. `false` when no send of
    /// this id is waiting, so the caller can treat the reply as its own trouble instead.
    fn send_failed(&mut self, id: &str, why: String) -> bool {
        let Some(s) = self.sends.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        if s.error.is_none() {
            s.error = Some(why);
        }
        true
    }

    /// The send landed: the poll brings the message, so the record's work is done.
    fn send_landed(&mut self, id: &str) {
        self.sends.retain(|s| s.id != id);
    }

    /// The newest failed send of `c`, if any: the one Enter resends and `d` dismisses.
    pub(crate) fn failed_of(&self, c: &Chan) -> Option<&Send> {
        self.sends
            .iter()
            .rev()
            .find(|s| s.chan == *c && s.error.is_some())
    }

    pub(crate) fn merge(&mut self, room: &str, rows: Vec<Msg>) {
        let cursor = self.read_to.entry(room.to_string()).or_insert(0);
        let list = self.msgs.entry(room.to_string()).or_default();
        for m in rows {
            *cursor = (*cursor).max(m.seq);
            // Old `queue` transition lines stay in the log; the Queues section reads the queue.
            let old_queue_line = m.author == "queue" && m.kind == "system";
            if old_queue_line
                || self.queue_authors.contains(&m.author)
                || m.author.starts_with("s-gatekeeper-")
            {
                let at = self.hidden.entry(room.to_string()).or_insert(0);
                *at = (*at).max(m.seq);
                continue;
            }
            if list.iter().all(|x| x.seq != m.seq) {
                list.push(m);
            }
        }
        list.sort_by_key(|m| m.seq);
        // Paging back adds to what the ring holds, so the cap is a multiple of it. Past it the
        // oldest go and the view stops paging, so a dropped page is not fetched again.
        if list.len() > KEEP * 4 {
            list.drain(..list.len() - KEEP * 4);
            self.oldest_known.insert(room.to_string());
        }
    }

    /// Every dm the operator's seat answers with, merged into the one list the every-dm view draws.
    /// No cursor moves: the rows are other seats' words and nobody's unread.
    pub(crate) fn merge_all_dms(&mut self, rows: Vec<Msg>) {
        for m in rows {
            if self.dm_all.iter().all(|x| x.seq != m.seq) {
                self.dm_all.push(m);
            }
        }
        self.dm_all.sort_by_key(|m| m.seq);
        if self.dm_all.len() > KEEP * 4 {
            self.dm_all.drain(..self.dm_all.len() - KEEP * 4);
        }
    }

    /// The page before the oldest message held, for a room that may have older ones.
    pub(crate) fn older_op(&self, room: &str) -> Option<Value> {
        if self.oldest_known.contains(room) || self.paging.contains(room) {
            return None;
        }
        let first = self.msgs.get(room)?.first()?.seq;
        Some(json!({"type": "read", "room": room, "before": first, "last": PAGE}))
    }

    /// The label of a project channel's room, the folder name; the id when the coordinator
    /// sent none.
    pub(crate) fn room_label(&self, id: &str) -> String {
        match self.rows.iter().find(|r| r.id == id) {
            Some(r) if !r.label.is_empty() => r.label.clone(),
            _ => match id.strip_prefix("project/") {
                Some(key) => key.to_string(),
                None => id.to_string(),
            },
        }
    }

    /// Is this channel a room the coordinator put out of sight? A DM is never archived.
    pub(crate) fn archived(&self, c: &Chan) -> bool {
        match c {
            Chan::Room(id) => self
                .rows
                .iter()
                .any(|r| &r.id == id && r.archived_ms.is_some()),
            Chan::Dm(_) | Chan::Session(_) | Chan::AllDms => false,
        }
    }

    fn read_op(&self, room: &str) -> Value {
        json!({"type": "read", "room": room, "since": self.read_to.get(room).copied().unwrap_or(0)})
    }

    /// What one poll asks: the room list with counts, the selected channel's news, and the DMs.
    /// With nothing selected - the channel went away - only the list is asked for.
    pub(crate) fn poll_ops(&self) -> Vec<Value> {
        let mut ops = vec![json!({"type": "rooms"})];
        match self.selected() {
            Some(Chan::Room(id)) => {
                ops.push(self.read_op(&id));
                ops.push(self.read_op("dm"));
                ops.push(json!({"type": "roster", "room": id}));
                ops.push(json!({"type": "marks", "room": id}));
            }
            Some(Chan::Dm(_)) => {
                ops.push(self.read_op("dm"));
                ops.push(json!({"type": "marks", "room": "dm"}));
            }
            Some(Chan::Session(_)) => ops.push(self.read_op("dm")),
            // The operator's own view of the box's dms: one read of every pair, which moves no
            // seat's cursor and marks nothing seen for either end.
            Some(Chan::AllDms) => ops.push(json!({"type": "dms", "last": DMS_READ})),
            None => {}
        }
        let selected = match self.selected() {
            Some(Chan::Room(id)) => Some(id),
            _ => None,
        };
        ops.extend(self.presence_ops(selected.as_deref()));
        ops
    }

    /// The rosters the Sessions rows take their presence from, the selected room's excepted:
    /// asked only while there are Sessions rows to draw.
    pub(crate) fn presence_ops(&self, except: Option<&str>) -> Vec<Value> {
        if self.sessions.is_empty() {
            return Vec::new();
        }
        self.rows
            .iter()
            .filter(|r| Some(r.id.as_str()) != except)
            .map(|r| json!({"type": "roster", "room": r.id}))
            .collect()
    }

    /// The derived presence of session `id`, from whichever room's roster holds it.
    pub(crate) fn seat_of(&self, id: &str) -> Option<&SeatRow> {
        self.roster
            .values()
            .flatten()
            .find(|m| m.id == id || (m.id.is_empty() && m.name == id))
            .and_then(|m| m.seat.as_ref())
    }

    /// Mark the selected channel shown, and say how far the inbox cursor may move. `seq`
    /// counts the whole log, not one room, so any other channel with something undrawn
    /// holds the cursor - it may not pass a message this head has not drawn anywhere.
    pub(crate) fn shown(&mut self) -> Option<u64> {
        let c = self.selected()?;
        // Every dm on the box is read-only, and reading it is nobody's ack: most of those rows
        // are two other seats' words, so this head neither marks them seen nor moves a cursor
        // past them.
        if matches!(c, Chan::AllDms) {
            return None;
        }
        let shown = self.messages(&c).last().map(|m| m.seq)?;
        // A queue post the room dropped is not news to read, so reading to the end passes it.
        let top = match &c {
            Chan::Room(id) => shown.max(self.hidden.get(id).copied().unwrap_or(0)),
            _ => shown,
        };
        self.seen.insert(Self::key(&c), top);
        let undrawn = |c: &Chan| -> bool {
            let seen = self.seen.get(&Self::key(c)).copied().unwrap_or(0);
            match c {
                Chan::Room(id) => self
                    .rows
                    .iter()
                    .find(|r| &r.id == id)
                    .is_some_and(|r| r.last_seq > seen),
                Chan::Dm(_) => self.messages(c).iter().any(|m| m.seq > seen),
                Chan::Session(_) | Chan::AllDms => false,
            }
        };
        let held = self
            .channels()
            .iter()
            .any(|other| *other != c && undrawn(other));
        // With nothing undrawn anywhere, every channel's tail is drawn: the frontier is the
        // highest seq this head has drawn in any channel, not just the selected one's.
        let frontier = self.seen.values().copied().max().unwrap_or(top);
        (!held && frontier > self.acked).then(|| {
            self.acked = frontier;
            frontier
        })
    }
}

/// The pair a dm is between, as one key: the two principals sorted, so both directions of one
/// conversation are one thread. A message with no addressee (never a dm) is its own pair.
pub(crate) fn dm_pair(m: &Msg) -> String {
    let other = m.to.clone().unwrap_or_default();
    if other.is_empty() || other == m.author {
        return m.author.clone();
    }
    let (a, b) = if m.author <= other {
        (m.author.as_str(), other.as_str())
    } else {
        (other.as_str(), m.author.as_str())
    };
    format!("{a}|{b}")
}

/// Does `m` name the operator: addressed to it, or `@operator` in the text.
pub(crate) fn mentions_operator(m: &Msg) -> bool {
    if m.author == OPERATOR {
        return false;
    }
    if m.to.as_deref() == Some(OPERATOR) {
        return true;
    }
    let lower = m.text.to_ascii_lowercase();
    let tag = format!("@{OPERATOR}");
    let name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    lower.match_indices(&tag).any(|(i, _)| {
        let before = lower[..i].chars().next_back().is_none_or(|c| !name(c));
        let after = lower[i + tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| !name(c));
        before && after
    })
}

/// `>14 text` answers message 14. Anything else is the whole text.
fn split_reply(text: &str) -> (Option<u64>, &str) {
    if let Some(rest) = text.strip_prefix('>') {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<u64>() {
            let body = rest[digits.len()..].trim_start();
            if !body.is_empty() && rest[digits.len()..].starts_with(char::is_whitespace) {
                return (Some(n), body);
            }
        }
    }
    (None, text)
}

impl App {
    /// One poll's requests as actions, each with the request id its answer is told apart by: an
    /// opener and a poll go through this one door, so the two cannot disagree.
    pub(crate) fn rooms_ops(ops: Vec<Value>) -> Vec<Action> {
        ops.into_iter()
            .map(|op| {
                let id = (op.get("type").and_then(Value::as_str) == Some("dms"))
                    .then(|| DMS.to_string());
                Action::RoomChat { op, id }
            })
            .collect()
    }

    /// The first requests of an open view. The rest of the first poll rides in `queued`.
    pub(crate) fn open_rooms(&mut self) -> Option<Action> {
        self.rooms.heard = false;
        self.rooms.error = None;
        self.rooms.gone = None;
        // A fresh open starts on the host room, and so does a reopen after the selected channel
        // went away: `gone` is a state of one selection, not of the view.
        self.rooms.sel.get_or_insert(Chan::Room("host".into()));
        self.rooms.next_poll_ms = self.now_ms.saturating_add(POLL_MS);
        self.rooms_ask_marks();
        let mut ops = Self::rooms_ops(self.rooms.poll_ops()).into_iter();
        let first = ops.next()?;
        self.queued.extend(ops);
        Some(first)
    }

    /// Ask the daemon, once, how far the operator has read each channel: a head that attaches
    /// later starts with no marks of its own and would count everything unread again.
    fn rooms_ask_marks(&mut self) {
        if !std::mem::replace(&mut self.rooms.marks_asked, true) {
            self.queued.push(Action::RoomChat {
                op: json!({"type": "marks"}),
                id: None,
            });
        }
    }

    /// Ask again when the interval is up. An open view asks for everything it draws. A closed
    /// one asks for the room list alone, so the unread count stays current.
    pub(crate) fn rooms_poll(&mut self) {
        self.board_roster_ask();
        if self.now_ms < self.rooms.next_poll_ms {
            return;
        }
        if !self.is_open(Surface::Rooms) {
            self.rooms.next_poll_ms = self.now_ms.saturating_add(CLOSED_POLL_MS);
            self.rooms_ask_marks();
            self.queued.push(Action::RoomChat {
                op: json!({"type": "rooms"}),
                id: None,
            });
            // The sidebar's Sessions rows draw presence with the view closed.
            if self.sidebar.on {
                let ops = self.rooms.presence_ops(None);
                self.queued.extend(Self::rooms_ops(ops));
            }
            return;
        }
        self.rooms.next_poll_ms = self.now_ms.saturating_add(POLL_MS);
        let mut ops = self.rooms.poll_ops();
        // The first poll after an open only arms the timer, so the scorecard is not asked for in
        // the burst of a fresh view.
        if self.rooms.next_signals_ms == 0 {
            self.rooms.next_signals_ms = self.now_ms.saturating_add(SIGNALS_POLL_MS);
        } else if self.now_ms >= self.rooms.next_signals_ms {
            self.rooms.next_signals_ms = self.now_ms.saturating_add(SIGNALS_POLL_MS);
            ops.push(json!({"type": "signals"}));
        }
        self.queued.extend(Self::rooms_ops(ops));
    }

    /// `/invite NAME [ROOM]` and `/leave NAME [ROOM]`: a session in or out of another project room.
    /// ROOM is `project/<key>` or a label, defaulting to the room selected in `/rooms`.
    pub(crate) fn room_guest(&mut self, verb: &str, args: &str) -> Option<Action> {
        let mut words = args.split_whitespace();
        let (Some(who), room) = (words.next(), words.next()) else {
            self.say(&format!(
                "/{verb} SESSION [ROOM] - ROOM is `project/<key>` or its label, or the project \
                 room selected in /rooms"
            ));
            return None;
        };
        let room = match room {
            Some(r) => r.to_string(),
            None => match self.rooms.selected() {
                Some(Chan::Room(r)) if r.starts_with("project/") => r,
                _ => {
                    self.say(&format!(
                        "/{verb} {who} needs a room: name it, or select a project room in /rooms"
                    ));
                    return None;
                }
            },
        };
        let id = format!("{verb}:{who}:{room}");
        Some(Action::RoomChat {
            op: json!({"type": verb, "room": room, "session": who}),
            id: Some(id),
        })
    }

    /// `/pin N`, `/unpin N`, `/react N WORD`, `/unreact N WORD`: a mark on line N of the channel
    /// `/rooms` has selected. A mark is not a line, so nothing is added to the channel.
    pub(crate) fn room_mark(&mut self, verb: &str, args: &str) -> Option<Action> {
        let react = matches!(verb, "react" | "unreact");
        let mut words = args.split_whitespace();
        let seq = words
            .next()
            .and_then(|w| w.trim_start_matches('#').parse::<u64>().ok());
        let word = words.next().filter(|_| react);
        let (Some(seq), false) = (seq, react && word.is_none()) else {
            self.say(&match react {
                true => format!("/{verb} N WORD - a one-word reaction on line N of the open room"),
                false => format!("/{verb} N - line N of the open room"),
            });
            return None;
        };
        let room = match self
            .rooms
            .selected()
            .filter(|_| self.is_open(Surface::Rooms))
        {
            Some(Chan::Room(room)) => room,
            Some(Chan::Dm(_) | Chan::Session(_)) => "dm".to_string(),
            Some(Chan::AllDms) | None => {
                self.say(&format!(
                    "/{verb} works on the room /rooms has open — open one first"
                ));
                return None;
            }
        };
        let mut op = json!({
            "type": if react { "react" } else { "pin" },
            "room": room,
            "seq": seq,
            "on": !verb.starts_with("un"),
        });
        if let Some(word) = word {
            op["word"] = json!(word);
        }
        Some(Action::RoomChat {
            op,
            id: Some(format!("{MARK}{verb}:{seq}")),
        })
    }

    /// The room's answer to a `/pin` or a `/react`, as one line under the composer. The answer is
    /// also the line's marks as they stand now, so they land in the view here: the room skips the
    /// connection that made the mark, and this answer is the only copy this head gets.
    fn room_marked(&mut self, what: &str, reply: &Value) {
        let (verb, seq) = what.split_once(':').unwrap_or((what, ""));
        let said = match reply.get("type").and_then(Value::as_str) {
            Some("marked") => {
                if let Ok(marks) = serde_json::from_value::<Marks>(reply["marks"].clone()) {
                    let room = reply.get("room").and_then(Value::as_str).unwrap_or("");
                    let at = reply.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    self.rooms.set_marks(room, at, marks.clone());
                }
                let marks = &reply["marks"];
                let pin = match marks.get("pinned").filter(|p| !p.is_null()) {
                    Some(_) => "pinned",
                    None => "not pinned",
                };
                let reactions: Vec<String> = marks
                    .get("reactions")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .map(|(word, who)| format!("{word} {}", who.as_array().map_or(0, Vec::len)))
                    .collect();
                match reactions.is_empty() {
                    true => format!("#{seq}: {pin}"),
                    false => format!("#{seq}: {pin}, {}", reactions.join(", ")),
                }
            }
            _ => {
                let why = reply
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        serde_json::from_value::<letibot_room::Refused>(reply["why"].clone())
                            .ok()
                            .map(|r| r.to_string())
                    })
                    .unwrap_or_else(|| reply.to_string());
                format!("/{verb} {seq} was refused: {why}")
            }
        };
        self.say(&said);
    }

    /// A ref popup is filled only while that ref is still open: an answer arriving after Esc, or
    /// after another popup took its place, must not pull the reader away from what they chose next.
    fn room_ref_filled(&mut self, seq: &str, reply: Value) {
        let Ok(seq) = seq.parse::<u64>() else { return };
        let waiting_title = self.diff_popup.as_ref().and_then(|p| {
            let crate::app::diff_popup::PopupBody::Notice {
                title: Some((title, _)),
                ..
            } = &p.body
            else {
                return None;
            };
            title
                .strip_prefix("room ref · ")
                .and_then(letibot_room::MessageRef::parse)
                .filter(|r| r.seq == seq)
                .map(|_| title.clone())
        });
        let Some(waiting_title) = waiting_title else {
            return;
        };
        match serde_json::from_value::<letibot_room::Response>(reply.clone()) {
            Ok(letibot_room::Response::ResolvedRef {
                host,
                message,
                root,
                thread,
            }) => {
                let row = |m: &letibot_room::Message| {
                    let at = crate::app::chat_adapter::stamp_ms(m.ts)
                        .unwrap_or_else(|| "--:--".to_string());
                    format!("#{} · {at} · {}: {}", m.seq, m.author, m.text)
                };
                // The clicked line leads even when it is a late reply; the whole thread below it
                // then restores the chronological context, with that line in its place again.
                let mut rows = vec![
                    row(&message),
                    String::new(),
                    format!("thread #{root}, oldest first"),
                ];
                rows.extend(thread.iter().map(row));
                self.open_text_popup(
                    rows.join("\n"),
                    (
                        format!("room {} · {host} · thread #{root}", message.room),
                        rano::style::Role::Info,
                    ),
                );
            }
            Ok(letibot_room::Response::Refused { why, .. }) => {
                self.open_text_popup(why.to_string(), (waiting_title, rano::style::Role::Warning));
            }
            Ok(_) => {
                self.open_text_popup(
                    format!("the room answered {seq} with something else: {reply}"),
                    (waiting_title, rano::style::Role::Warning),
                );
            }
            Err(e) => {
                let why = reply
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("the room's answer could not be read: {e}"));
                self.open_text_popup(why, (waiting_title, rano::style::Role::Warning));
            }
        }
    }

    pub(crate) fn on_room_chat(&mut self, id: &str, reply: Value) {
        // The pictures' answers - a blob's parts, and the id an upload became - are told by their
        // own reply type and belong to the cache, not to the channel a poll was about.
        if self.on_room_blob(&reply) {
            return;
        }
        // A record the details popup asked for, in this session's own name: the whole text of a
        // message the conversation holds only as its first line and a pointer.
        if let Some(key) = id.strip_prefix(RECORD) {
            self.record_filled(key, &reply);
            return;
        }
        if let Some(seq) = id.strip_prefix(REF) {
            self.room_ref_filled(seq, reply);
            return;
        }
        if let Some(what) = id.strip_prefix(MARK) {
            self.room_marked(what, &reply);
            return;
        }
        // An invite's or a leave's outcome is said where it was typed, the pane open or not.
        if let Some((verb, rest)) = id.split_once(':')
            && matches!(verb, "invite" | "leave")
        {
            let (who, room) = rest.split_once(':').unwrap_or((rest, ""));
            let said = match reply.get("why").and_then(Value::as_str) {
                Some(why) => format!("/{verb} {who} {room} was refused: {why}"),
                None if verb == "invite" => format!("{who} is a guest of {room} until it leaves"),
                None => format!("{who} has left {room}"),
            };
            self.say(&said);
        }
        if let Some(e) = reply.get("error").and_then(Value::as_str) {
            // A send that never reached the coordinator keeps its line with the reason on it;
            // the footer is for the poll's own trouble, which no send owns.
            if self.rooms.send_failed(id, format!("not sent: {e}")) {
                return;
            }
            if let Some(room) = id.strip_prefix(OLDER) {
                self.rooms.paging.remove(room);
            }
            // The footer is one line under a pane, and it gets a sentence in the operator's words
            // plus what happens next; the coordinator's own text is the detail behind it, not the
            // message. A bare Rust error there reads as the harness breaking rather than as one
            // question the room could not answer.
            self.rooms.error = Some(format!("{e} — the next poll asks again"));
            return;
        }
        let rows = |v: &Value| -> Value { v.get("rows").cloned().unwrap_or(Value::Null) };
        match reply.get("type").and_then(Value::as_str).unwrap_or("") {
            "rooms" => {
                if let Ok(r) = serde_json::from_value(rows(&reply)) {
                    self.rooms.rows = r;
                    // A room the coordinator dropped takes its channel with it. Say so and
                    // select nothing: the next line must not land on whichever channel took
                    // its place in the list.
                    let gone = self
                        .rooms
                        .sel
                        .as_ref()
                        .is_some_and(|c| !self.rooms.channels().contains(c));
                    if gone {
                        let chan = self.rooms.sel.as_ref().expect("just checked").clone();
                        let name = self.rooms_name(&chan);
                        self.rooms.gone_archived = self.rooms.archived(&chan);
                        self.rooms.gone = Some(name);
                        self.rooms.sel = None;
                    }
                    self.rooms.heard = true;
                    self.rooms.error = None;
                }
            }
            "history" => {
                let room = reply.get("room").and_then(Value::as_str).unwrap_or("");
                if let Ok(r) = serde_json::from_value::<Vec<Msg>>(rows(&reply)) {
                    // Every dm on the box: its own list, and its own channel - a row of it is no
                    // peer's channel, and reading it marks nothing seen.
                    if id.starts_with(DMS) {
                        self.rooms.merge_all_dms(r);
                        self.rooms.heard = true;
                        self.rooms.error = None;
                        self.rooms_shown();
                        return;
                    }
                    let searched = id.starts_with(SEARCH);
                    if id.starts_with(OLDER) {
                        self.rooms.paging.remove(room);
                        if r.is_empty() {
                            self.rooms.oldest_known.insert(room.to_string());
                        }
                    }
                    self.rooms.merge(room, r);
                    // The hits the room's log answered with are loaded now, so the search may
                    // step onto them like any other message.
                    if searched {
                        self.rooms_search_merged();
                    }
                    self.rooms.heard = true;
                    self.rooms.error = None;
                    self.rooms_shown();
                }
            }
            "roster" => {
                let room = reply.get("room").and_then(Value::as_str).unwrap_or("");
                if let Ok(r) = serde_json::from_value(rows(&reply)) {
                    self.rooms.roster.insert(room.to_string(), r);
                }
            }
            "signals" => {
                if let Some(card) = reply.get("card")
                    && let Ok(c) = serde_json::from_value::<Signals>(card.clone())
                {
                    self.rooms.signals = Some(c);
                }
            }
            "marks" => {
                // Two answers share the word: the seat's own reading cursors (`marks`, no room), and
                // the room's pins and reactions on a room's lines (`room` and `rows`). A daemon
                // that predates marks answers the cursor read to both, so the answer is told by
                // the field it carries.
                if let Some(rows) = reply.get("rows") {
                    let room = reply.get("room").and_then(Value::as_str).unwrap_or("");
                    if let Ok(r) = serde_json::from_value::<Vec<MarkView>>(rows.clone()) {
                        self.rooms.merge_marks(room, r);
                    }
                    return;
                }
                if let Some(m) = reply.get("marks").and_then(Value::as_object) {
                    for (key, seq) in m {
                        let seq = seq.as_u64().unwrap_or(0);
                        let at = self.rooms.seen.entry(key.clone()).or_insert(0);
                        *at = (*at).max(seq);
                    }
                }
            }
            "said" => {
                // Only this send's record goes. The footer error is not cleared here: it may be
                // another send's, and the poll this fires will answer for itself.
                let said = reply.get("id").and_then(Value::as_str).unwrap_or("");
                self.rooms.send_landed(said);
                self.rooms.next_poll_ms = 0;
            }
            "refused" => {
                let why = reply.get("why").and_then(Value::as_str).unwrap_or("?");
                let refused = reply.get("id").and_then(Value::as_str).unwrap_or("");
                if !self.rooms.send_failed(refused, format!("refused: {why}")) {
                    self.rooms.error = Some(format!("refused: {why}"));
                }
            }
            _ => {}
        }
    }

    /// Ask for the page before the oldest message on screen, once, when the chat is scrolled to
    /// its first line.
    pub(crate) fn rooms_page_back(&mut self) {
        if !self.rooms.at_top {
            return;
        }
        let Some(Chan::Room(room)) = self.rooms.selected() else {
            return;
        };
        if let Some(op) = self.rooms.older_op(&room) {
            self.rooms.paging.insert(room.clone());
            self.queued.push(Action::RoomChat {
                op,
                id: Some(format!("{OLDER}{room}")),
            });
        }
    }

    /// What the selected channel shows is seen, and the inbox cursor follows when it can.
    pub(crate) fn rooms_shown(&mut self) {
        if !self.is_open(Surface::Rooms) {
            return;
        }
        // Both marks are taken BEFORE what is drawn is marked seen: the divider's place is the mark
        // from when the channel was opened, and the news starts after what the reader had at the
        // tail. Taken after, both would already be the channel's newest message.
        self.rooms_opened_note();
        self.rooms_tail_note();
        let key = self.rooms.selected().map(|c| RoomsView::key(&c));
        let before = key.as_ref().and_then(|k| self.rooms.seen.get(k).copied());
        let acked = self.rooms.shown();
        // The mark goes to the daemon even when the cursor is held back by another channel: the
        // cursor is one number for the whole log, the mark is this channel's.
        if let Some(k) = key
            && let Some(seq) = self.rooms.seen.get(&k).copied()
            && Some(seq) != before
        {
            self.queued.push(Action::RoomChat {
                op: json!({"type": "mark", "key": k, "seq": seq}),
                id: None,
            });
        }
        if let Some(seq) = acked {
            self.queued.push(Action::RoomChat {
                op: json!({"type": "ack", "seq": seq}),
                id: None,
            });
        }
    }

    /// A channel's name in a sentence: the room id a project channel is known by, the host room
    /// as itself, a DM by its peer.
    pub(crate) fn rooms_name(&self, c: &Chan) -> String {
        match c {
            Chan::Room(id) => match id.strip_prefix("project/") {
                Some(_) => format!("#{}", self.rooms.room_label(id)),
                None => id.clone(),
            },
            Chan::Dm(p) => format!("dm with {}", self.rooms_display_name(p)),
            Chan::Session(id) => self.session_label(id),
            Chan::AllDms => "all dms".into(),
        }
    }

    /// A submitted line while the selected channel has gone: the words go back in the composer and
    /// the sentence names the channel. One rule for the native view and for a layer's input, because
    /// a layer cannot put a line back - it has no act that writes the composer.
    pub(crate) fn rooms_hold_gone(&mut self, text: &str) {
        let which = self
            .rooms
            .gone
            .clone()
            .unwrap_or_else(|| "the channel".into());
        // The line is held, not swallowed: nothing was sent, so the words are still the
        // operator's to send somewhere real.
        self.set_composer(text.trim());
        self.say(&format!(
            "{which} is gone, so nothing is selected - up or down picks a room"
        ));
    }

    /// A submitted line while the view is up: a message to the selected channel.
    pub(crate) fn rooms_say(&mut self, text: &str) -> Option<Action> {
        let (thread, body) = split_reply(text.trim());
        if body.is_empty() {
            return None;
        }
        if let Some(Chan::Session(id)) = self.rooms.selected() {
            self.set_composer(text.trim());
            self.say(&format!(
                "{} is a session row - d opens its DM, enter switches to it",
                self.session_label(&id)
            ));
            return None;
        }
        // Every dm on the box is a READ: most of its rows are two other seats talking, and a line
        // typed here would have no pair to belong to. The words are held for the DM that exists.
        if let Some(Chan::AllDms) = self.rooms.selected() {
            self.set_composer(text.trim());
            self.say("every dm on the box is read-only - d on a session opens your own dm with it");
            return None;
        }
        let Some(chan) = self.rooms.selected() else {
            self.rooms_hold_gone(text);
            return None;
        };
        self.rooms.said += 1;
        if self.rooms.tag.is_empty() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            self.rooms.tag = format!("{:x}{nanos:x}", std::process::id());
        }
        let id = format!("op-{}-{}-{}", self.rooms.tag, self.now_ms, self.rooms.said);
        self.rooms.sends.push(Send {
            id: id.clone(),
            chan: chan.clone(),
            thread,
            text: body.to_string(),
            error: None,
        });
        let op = match chan {
            Chan::Room(room) => {
                json!({"type": "say", "id": id, "room": room, "text": body, "thread": thread})
            }
            Chan::Dm(to) | Chan::Session(to) => {
                json!({"type": "dm", "id": id, "to": to, "text": body, "thread": thread})
            }
            // Refused above with the words kept: this arm is unreachable, and says so rather than
            // recording a send that has no pair to belong to.
            Chan::AllDms => return None,
        };
        self.rooms.next_poll_ms = 0;
        self.scroll_rooms_to_tail();
        Some(Action::RoomChat { op, id: Some(id) })
    }

    /// Enter on an empty composer with a failed line in the selected channel: send it again
    /// under a new id, superseding the old record. A view binding rather than the composer's,
    /// because the editor answers an empty Enter with `Idle` before `submit` is called.
    pub(crate) fn rooms_resend_send(&mut self) -> ControlFlow<Option<Action>> {
        if let Some(Chan::Session(id)) = self.rooms.selected() {
            return ControlFlow::Break(self.rooms_switch_session(id));
        }
        let act = self
            .rooms
            .selected()
            .and_then(|chan| self.rooms.failed_of(&chan).cloned())
            .and_then(|failed| {
                let text = match failed.thread {
                    Some(t) => format!(">{t} {}", failed.text),
                    None => failed.text,
                };
                self.rooms.sends.retain(|s| s.id != failed.id);
                self.rooms_say(&text)
            });
        ControlFlow::Break(act)
    }

    /// `del` on an empty composer: drop the newest failed line of the selected channel. The
    /// operator has read the reason and chosen not to send it again.
    pub(crate) fn rooms_dismiss_send(&mut self) -> ControlFlow<Option<Action>> {
        if let Some(chan) = self.rooms.selected()
            && let Some(failed) = self.rooms.failed_of(&chan).map(|s| s.id.clone())
        {
            self.rooms.sends.retain(|s| s.id != failed);
        }
        ControlFlow::Break(None)
    }

    /// `m` on a session row opens its DM; on any other row the letter is the composer's.
    pub(crate) fn rooms_dm_selected(&mut self) -> ControlFlow<Option<Action>> {
        let Some(Chan::Session(id)) = self.rooms.selected() else {
            return ControlFlow::Continue(());
        };
        self.rooms_open_dm(id);
        ControlFlow::Break(None)
    }

    /// `/dm NAME TEXT`: a direct message from anywhere, with the view opened on it.
    pub(crate) fn rooms_dm(&mut self, rest: &str) -> Option<Action> {
        let (name, text) = match rest.split_once(char::is_whitespace) {
            Some((n, t)) => (n.trim().trim_start_matches('@'), t.trim()),
            None => (rest.trim().trim_start_matches('@'), ""),
        };
        if name.is_empty() || text.is_empty() {
            self.say("/dm NAME TEXT - a direct message, posted as operator");
            return None;
        }
        if !self.is_open(Surface::Rooms) {
            let open = self.open_surface(Surface::Rooms);
            self.queued.extend(open);
        }
        self.rooms.fresh.insert(name.to_string());
        self.rooms.sel = Some(Chan::Dm(name.to_string()));
        self.rooms.gone = None;
        self.rooms_say(text)
    }

    /// Move to the next or previous channel. A move is explicit, so from nothing selected it
    /// lands on the first channel (down) or the last (up).
    pub(crate) fn rooms_step(&mut self, up: bool) {
        let all = self.rooms.channels();
        let n = all.len();
        let at = self
            .rooms
            .selected()
            .and_then(|c| all.iter().position(|x| *x == c));
        let next = match at {
            Some(i) if up => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None if up => n - 1,
            None => 0,
        };
        self.rooms.queue_sel = None;
        self.rooms.sel = Some(all[next].clone());
        self.rooms.gone = None;
        self.scroll_rooms_to_tail();
        self.rooms.next_poll_ms = 0;
        self.rooms_shown();
    }

    /// Keep the Sessions section in step with the session list: the operator's own top-level
    /// sessions the daemon holds, with the project folder and what each is doing now.
    pub(crate) fn rooms_sync_sessions(&mut self) {
        let mine: Vec<_> = self
            .sessions
            .iter()
            // The one test the session picker and `--continue` use, so none of them can differ.
            .filter(|b| {
                b.live
                    && letibot_sessionlog::is_operator_top_level(&letibot_sessionlog::GroupRow {
                        id: &b.session_id,
                        parent: b.parent_session_id.as_deref(),
                        origin: b.origin,
                        role: None,
                        title: &b.title,
                    })
            })
            .map(|b| rooms::SessInfo {
                id: b.session_id.clone(),
                name: self.session_label(&b.session_id),
                project: std::path::Path::new(&b.wiring.workspace)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                state: if b.waits_on_operator > 0 || !b.pending.is_empty() {
                    "asking"
                } else if b.status.running {
                    "running"
                } else {
                    "idle"
                },
            })
            .collect();
        // And the ones other daemons hold, such as the `~` session: the same predicate read off the
        // fleet scan, which applies it to the store.
        let home = std::env::var("HOME").unwrap_or_default();
        let mut mine = mine;
        for f in &self.fleet_mine {
            if mine.iter().any(|s| s.id == f.id) {
                continue;
            }
            mine.push(rooms::SessInfo {
                id: f.id.clone(),
                name: if f.title.is_empty() {
                    letibot_sessionlog::registry::short_id(&f.id)
                } else {
                    f.title.clone()
                },
                project: if !home.is_empty() && f.workspace == home {
                    "~".into()
                } else {
                    std::path::Path::new(&f.workspace)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                },
                state: match f.state {
                    letibot_sessionlog::FleetState::Running => "running",
                    letibot_sessionlog::FleetState::Idle => "idle",
                    letibot_sessionlog::FleetState::Asking => "asking",
                    letibot_sessionlog::FleetState::DaemonDown => "daemon down",
                    letibot_sessionlog::FleetState::Unreachable(_) => "unreachable",
                },
            });
        }
        self.rooms.sessions = mine;
        // The queue's own sessions: a queue-origin session and whatever it spawned (its reviewers).
        let queue: BTreeSet<String> = self
            .sessions
            .iter()
            .filter(|b| {
                let mut cur = Some(*b);
                for _ in 0..8 {
                    let Some(s) = cur else { break };
                    if s.origin == letibot_sessionlog::SessionOrigin::Queue {
                        return true;
                    }
                    cur = s
                        .parent_session_id
                        .as_deref()
                        .and_then(|p| self.sessions.iter().find(|x| x.session_id == p));
                }
                false
            })
            .map(|b| b.session_id.clone())
            .collect();
        self.rooms.queue_authors = queue;
    }

    /// Enter on a session row: this head moves to that session, as picking it in the session list.
    pub(crate) fn rooms_switch_session(&mut self, id: String) -> Option<Action> {
        // Going to a session leaves the rooms view, including the session already on screen: the
        // transcript is what is behind the view.
        self.close_surface(Surface::Rooms);
        self.sidebar.focus = false;
        if id == self.session_id {
            return None;
        }
        self.switch_to(id)
    }

    /// `d` on a session row: the DM with it.
    pub(crate) fn rooms_open_dm(&mut self, id: String) {
        self.rooms.fresh.insert(id.clone());
        self.rooms_go(Chan::Dm(id));
    }

    /// Enter a channel: select it and start reading it at the tail. The switcher's Enter and a
    /// click on a channel's name are this one act.
    pub(crate) fn rooms_go(&mut self, c: Chan) {
        self.rooms.queue_sel = None;
        self.rooms.sel = Some(c);
        self.rooms.gone = None;
        // A channel is a different stream: the cursor, the search and the tail mark all belong
        // to the one being left.
        self.rooms_cursor_set(None);
        self.nav.search = None;
        self.rooms_to_tail();
        self.rooms.next_poll_ms = 0;
        self.rooms_shown();
    }

    /// The roster always shows the connected members. `r` adds or drops the offline ones.
    pub(crate) fn rooms_toggle_roster(&mut self) -> ControlFlow<Option<Action>> {
        self.rooms.roster_all = !self.rooms.roster_all;
        ControlFlow::Break(None)
    }

    /// A click on a member: `@handle ` into the composer, after a space when words precede it.
    pub(crate) fn rooms_mention(&mut self, k: usize) {
        let Some((_, handle)) = self.rooms.member_rows.get(k).cloned() else {
            return;
        };
        let text = self.editor.text();
        let lead = if text.is_empty() || text.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        self.editor.insert(&format!("{lead}@{handle} "));
    }

    fn scroll_rooms_to_tail(&mut self) {
        self.pane_scroll = usize::MAX;
        self.rooms.prev_max = 0;
    }
}
