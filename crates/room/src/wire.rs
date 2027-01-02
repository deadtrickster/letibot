//! The wire: frames a coordinator's socket takes and sends. [`Room::answer`] is the dispatch without the socket.
//! Every mutating frame carries a client-minted `id`: a repeat is answered from the replay window
//! with no events, and a version mismatch is [`Response::Bye`].

use serde::{Deserialize, Serialize};

use crate::item::{Item, Speaker};
use crate::room::{
    ABANDON_THRESHOLD, DEFAULT_BEAT_EVERY_MS, Decision, Holding, Question, Refused, Reminder, Room,
};

/// The room's protocol version, and the room's alone. The number moves at release points: a frame
/// added mid-series rides the next number. 10 added `Ask`, 11 the ask by scope (`path`, `topic`),
/// 12 `ArchiveRoom` and - under an unchanged number - `MayPrompt` and `Hello.share`/`family`; 13 is
/// 12 with those counted, so only a 13 coordinator is known to read `may_prompt`; 14 adds `Nick`
/// (`Hello.id`/`nick` ride an unknown field, which a 13 coordinator ignores); 15 adds `Seen` and the
/// `seen` an inbox answer carries, which is how a bridge resumes where its channel already reached.
/// 16 adds `Watch` - a seat's standing rule - and the `via` a watched message carries, which an
/// older client ignores rather than misreads. 17 adds `Who`, the one discovery read: live seats by
/// `name@box`, what each is doing, and `all` for the stopped, gatekeeper and bridge rows. 18 adds
/// `Mesh`, the peering status read: each box's link state, when it was last heard, and the last
/// error, plus this box's own beacon. 19 widens `MayPrompt`'s `because` from an operator's seq to a
/// [`PromptBasis`]: a number still means the seq, a string names a consent the operator wrote
/// beforehand. A 18 coordinator parses `because` as a number only, so a string fails its reader -
/// which is why [`schedule_basis_refusal`] exists beside [`frame_refusal`]. `Welcome.cursor` rides
/// under an unchanged number: an unknown field an older client ignores rather than misreads. 20
/// adds `ResolveRef`, the read that answers a `#<seq>` message reference: which line this box's log
/// holds at that seq, in which room, and whether the asking seat may read it. A 19 coordinator
/// cannot decode the frame, so [`frame_refusal`] refuses it by name before it is written.
pub const ROOM_PROTOCOL_VERSION: u16 = 20;

/// The oldest client this coordinator still serves. Only a bump that changes what an old client
/// is sent unasked raises it. `may_prompt` does not, since a client chooses to send it.
pub const OLDEST_CLIENT: u16 = 11;

/// The protocol whose coordinator reads a `MayPrompt` whose `because` is a schedule's name.
pub const SCHEDULE_BASIS_SINCE: u16 = 19;

/// The protocol a frame became what this build means by it, for the frames that need more than the
/// floor. A frame not named here needs only [`OLDEST_CLIENT`].
pub fn frame_since(frame: &str) -> Option<u16> {
    match frame {
        "may_prompt" => Some(13),
        "nick" => Some(14),
        "seen" => Some(15),
        // A watch is a frame an older coordinator cannot decode, so it is refused by name before it
        // is written rather than costing the connection.
        "watch" => Some(16),
        "who" => Some(17),
        "mesh" => Some(18),
        // A ref read is a frame an older coordinator cannot decode, so it is refused by name before
        // it is written rather than costing the operator's connection.
        "resolve_ref" => Some(20),
        _ => None,
    }
}

/// Why a frame may not be sent to a coordinator speaking `theirs`, or `None` when it may. A frame a
/// coordinator cannot decode fails its reader, which answers by closing the connection: the caller
/// reads that as a dead socket, so the frame is refused here, by name, before it is written.
pub fn frame_refusal(theirs: u16, frame: &str) -> Option<String> {
    let need = frame_since(frame)?;
    too_old(theirs, need, frame)
}

/// [`frame_refusal`] for the one field that changed shape under a frame's name: a `may_prompt`
/// whose `because` is a schedule's name needs [`SCHEDULE_BASIS_SINCE`], while the same frame with
/// an operator's seq still needs only 13. One sentence, so the two gates cannot drift.
pub fn schedule_basis_refusal(theirs: u16) -> Option<String> {
    too_old(
        theirs,
        SCHEDULE_BASIS_SINCE,
        "may_prompt with a `schedule:` basis",
    )
}

fn too_old(theirs: u16, need: u16, frame: &str) -> Option<String> {
    if theirs >= need {
        return None;
    }
    Some(format!(
        "this room speaks protocol {theirs}, and the `{frame}` arrived at protocol {need}: \
         that coordinator reads it as an unreadable line and closes the connection, so nothing was \
         sent. Restart the coordinator from the installed build (`letibot --stop`, then \
         `letibot --room`)."
    ))
}

/// The frame's own word on the wire (`may_prompt`, `nick`), for the frames [`frame_since`] knows.
/// Empty for every other frame: a client that has to name a refused frame is naming one of these,
/// and the answer to *what else does this job* is the table above rather than a second match.
impl Request {
    pub fn frame(&self) -> &'static str {
        match self {
            Request::MayPrompt { .. } => "may_prompt",
            Request::Nick { .. } => "nick",
            Request::Who { .. } => "who",
            Request::Mesh => "mesh",
            Request::ResolveRef { .. } => "resolve_ref",
            _ => "",
        }
    }
}

/// The sentence a protocol mismatch is refused with, or `None` when the two agree. One function because
/// two doors refuse it - a [`crate::Server`]'s and [`crate::Room::answer_traced`]'s - and two sentences
/// about one skew would drift. It says which side is older, because a reader has to work that out.
pub fn protocol_refusal(theirs: u16) -> Option<String> {
    if (OLDEST_CLIENT..=ROOM_PROTOCOL_VERSION).contains(&theirs) {
        return None;
    }
    let (older, how) = if theirs < ROOM_PROTOCOL_VERSION {
        ("the client", CLIENT_UPGRADE)
    } else {
        ("this room", ROOM_UPGRADE)
    };
    Some(format!(
        "this room speaks protocol {ROOM_PROTOCOL_VERSION} and the client speaks {theirs} — {older} \
         is the older of the two, so a frame one of them does not know would be obeyed wrongly and \
         nothing was done: {how}"
    ))
}

/// The command that replaces an older coordinator with the installed build.
pub const ROOM_UPGRADE: &str =
    "restart the coordinator on the current build with `letibot --room --stop && letibot --room`";
/// What replaces an older daemon or head.
pub const CLIENT_UPGRADE: &str =
    "restart the daemon on the current build with `letibot --stop`, then start `letibot` again";

/// The command to add to a refusal that a coordinator of any build wrote ("this room speaks
/// protocol X and the client speaks Y"), `None` when `why` is not that refusal.
pub fn upgrade_hint(why: &str) -> Option<&'static str> {
    let rest = why.split("this room speaks protocol ").nth(1)?;
    let (room, rest) = rest.split_once(" and the client speaks ")?;
    let room: u16 = room.trim().parse().ok()?;
    let client: u16 = rest
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    match room.cmp(&client) {
        std::cmp::Ordering::Less => Some(ROOM_UPGRADE),
        std::cmp::Ordering::Greater => Some(CLIENT_UPGRADE),
        std::cmp::Ordering::Equal => None,
    }
}

/// What a `say` is. `post` is a room line and the default a frame without a kind decodes to; the other words are what the line asks of its readers, so they change who is woken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SayKind {
    #[default]
    Post,
    /// The one host-room line that may name nobody, and it is one line by construction.
    Announce,
    /// Nothing is asked of any reader: a note for the next turn, never a turn of its own. A dm
    /// addressed to a reader still wakes them, because a dm is the one thing that is theirs.
    Fyi,
    /// A question for one named principal, held as a room ask - see [`Request::Ask`].
    Ask,
    /// Something that stops the poster until it is answered. It rings the operator - a blocked
    /// session is the person's to unblock - and the seat that drives the poster, and any reader it
    /// NAMES; the rest of the room it was said in takes it as a note.
    Blocker,
    /// A conclusion the room keeps: the digest ranks it above the talk it settles. It says what was
    /// settled rather than asking for anything, so it is a note to a room it does not name.
    Decision,
    /// A word this build does not know: an ordinary line, because a frame from a newer client (or
    /// a careless one) should say something rather than fail to parse.
    #[serde(other)]
    Other,
}

impl SayKind {
    /// The kinds a sender may name, in the order a reader needs them - the schema's list and the
    /// one this crate answers to.
    pub const NAMED: [SayKind; 6] = [
        SayKind::Post,
        SayKind::Fyi,
        SayKind::Ask,
        SayKind::Blocker,
        SayKind::Decision,
        SayKind::Announce,
    ];

    /// The kind a word names; anything unknown is an ordinary line, so an old client and a
    /// misspelling both say something rather than fail.
    pub fn of(word: &str) -> SayKind {
        match word.trim().to_ascii_lowercase().as_str() {
            "announce" => SayKind::Announce,
            "fyi" => SayKind::Fyi,
            "ask" => SayKind::Ask,
            "blocker" => SayKind::Blocker,
            "decision" => SayKind::Decision,
            _ => SayKind::Post,
        }
    }

    /// The word a client writes for this kind - what [`SayKind::of`] reads back, and what a stored
    /// message keeps in its [`crate::chat::SAY`] ref.
    pub fn word(self) -> &'static str {
        match self {
            SayKind::Post | SayKind::Other => "post",
            SayKind::Announce => "announce",
            SayKind::Fyi => "fyi",
            SayKind::Ask => "ask",
            SayKind::Blocker => "blocker",
            SayKind::Decision => "decision",
        }
    }

    /// Does this kind need a target named in the frame? An ask does: a question nobody was asked
    /// is not held for anybody to answer.
    pub fn needs_target(self) -> bool {
        self == SayKind::Ask
    }

    /// Is this a word a stored message has to carry, because it changes how a reader treats it?
    /// `post` and an unknown word do not: they read as they always did. An `announce` DOES: it
    /// addresses the room and not a reader, so a reader that could not see the word would read it as
    /// ordinary host chatter between others and leave the line unseen.
    pub fn recorded(self) -> bool {
        matches!(
            self,
            SayKind::Fyi | SayKind::Ask | SayKind::Announce | SayKind::Blocker | SayKind::Decision
        )
    }

    /// Does this kind start a turn only in the seat it NAMES? An `fyi` and an `announce` ask
    /// nothing of their reader; a `decision` says what was settled instead of asking; a `blocker`
    /// asks the operator and the seat that drives its poster, and the room rings THOSE by name -
    /// the person's connection is flagged, the poster's drivers are woken - and not the room. To
    /// every other seat of the room all four are a note: a turn spent on a line that asks nothing
    /// of you is a turn that says "not mine", which is what #9239 and #9265 cost ten and fifteen
    /// idle sessions of.
    pub fn note_to_the_room(self) -> bool {
        matches!(
            self,
            SayKind::Fyi | SayKind::Announce | SayKind::Blocker | SayKind::Decision
        )
    }
}

fn yes() -> bool {
    true
}

/// The prefix a schedule's consent carries, on the wire and in the refusal.
pub const SCHEDULE_BASIS_PREFIX: &str = "schedule:";

/// What a [`Request::MayPrompt`] stands on. Untagged so a number keeps the meaning it had at
/// protocol 18 and a string is the newer spelling, with no tag to write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PromptBasis {
    /// The seq of the operator's message the prompt acts on, as a seat's `say`/`ask` carries it.
    Operator(u64),
    /// `schedule:<project>/<name>`: the operator's word was the schedule row they wrote, and the
    /// server checks that the process asking really is that row's run rather than reading a message.
    Schedule(String),
}

impl PromptBasis {
    /// The basis a schedule row named `project`/`name` presents.
    pub fn from_schedule(project: &str, name: &str) -> Self {
        PromptBasis::Schedule(format!("{SCHEDULE_BASIS_PREFIX}{project}/{name}"))
    }

    /// The schedule id this basis names - the text after `schedule:` - or `None` for an operator's
    /// seq and for a string that is not a schedule's name. A basis whose id is empty names nothing.
    pub fn schedule(&self) -> Option<&str> {
        let PromptBasis::Schedule(said) = self else {
            return None;
        };
        let id = said.strip_prefix(SCHEDULE_BASIS_PREFIX)?;
        (!id.is_empty()).then_some(id)
    }
}

/// What a client sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// The first frame on every connection: who is speaking, in which protocol, and which room the client
    /// believes it reached. `room` is `<host key>/<project key>`, because two boxes can serve one repository
    /// path and two projects can live on one box; empty is *I do not say*.
    Hello {
        protocol: u16,
        speaker: Speaker,
        #[serde(default)]
        room: String,
        /// Who is connecting: a session (the default), the operator, or a named external.
        #[serde(default)]
        seat: crate::chat::Seat,
        /// The coordinator's operator token, for a connection asking for the operator's seat: a
        /// file's contents, not a secret in the frame. The room writes `<socket>.token` at its start
        /// (mode 0600, hidden from a confined tool), so only that file's reader can be the person.
        #[serde(default)]
        token: Option<String>,
        /// An external asking to be one more connection of a name that is already connected (a
        /// bridge and its waiter). The socket is the same user's, so the claim is the user's own.
        #[serde(default)]
        share: bool,
        /// The name a suffixed external asked for first (`cc@x` for `cc@x-1a2`): another bridge
        /// held it. Mail to the family reaches this connection too, under its own cursor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        family: Option<String>,
        /// The seat's stable identity ([`crate::SeatId`]): `<host>/<local>`, minted once by the
        /// box that holds it. Empty from a client that predates it, and then the connection is the
        /// seat it always was - `speaker.session` is the key, and a reconnect under another name is
        /// another seat. What keys on it is the seat's own state (its cursor, what it missed), so a
        /// bridge that reconnects under a new name keeps reading where it was.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
        /// The label the seat is drawn by ([`crate::chat::valid_nick`]): display only, changeable
        /// with [`Request::Nick`], and never what anything is keyed on. Empty means *the name I
        /// speak as*.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        nick: String,
        /// The connection reads [`Response::MarkMoved`] pushes. Opt-in, because a client that
        /// predates the frame reads an unknown push as a broken connection.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        marks: bool,
    },
    /// The rooms this connection may see, with unread counts.
    Rooms,
    /// Say something. `room` empty means the session's project room, or the host's if it has none.
    Say {
        id: String,
        #[serde(default)]
        room: String,
        text: String,
        #[serde(default)]
        to: Option<String>,
        #[serde(default)]
        thread: Option<u64>,
        #[serde(default)]
        refs: Vec<crate::chat::Ref>,
        /// Blob ids from [`Request::PutBlob`]: the pictures and files the message carries. The
        /// server fills the message's attachments from its store and refuses an id it does not hold.
        #[serde(default)]
        attachments: Vec<String>,
        /// What the line asks of its readers - see [`SayKind`]. Absent from every frame written
        /// before it, which is an ordinary room line.
        #[serde(default)]
        kind: SayKind,
    },
    /// A direct message: read by its author and `to` only.
    Dm {
        id: String,
        to: String,
        text: String,
        #[serde(default)]
        thread: Option<u64>,
        #[serde(default)]
        attachments: Vec<String>,
    },
    /// One part of a file, on its way into the blob store. `data` is base64, so a copy that is not
    /// UTF-8 still crosses a frame that is one line of JSON.
    PutBlob {
        /// The client's own name for this upload, unique among its uploads in flight.
        upload: String,
        name: String,
        mime: String,
        /// The 0-based index of this part: parts append in order, and a gap is refused.
        part: u32,
        /// This is the last part, so the store hashes what it holds and answers the attachment.
        last: bool,
        data: String,
    },
    /// Ask for one part of a stored blob, from `offset` bytes in.
    GetBlob {
        id: String,
        #[serde(default)]
        offset: u64,
    },
    /// The harness reports a fact. Only a session connection (a daemon) may send it, into the host
    /// room or that session's project room, authored by `source` with kind `system`.
    Notify {
        id: String,
        #[serde(default)]
        room: String,
        source: String,
        text: String,
        #[serde(default)]
        refs: Vec<crate::chat::Ref>,
    },
    /// A room's messages after `since`. Moves no cursor. `room` `dm` reads this principal's DMs.
    Read {
        room: String,
        #[serde(default)]
        since: u64,
        #[serde(default)]
        last: Option<u32>,
        #[serde(default)]
        thread: Option<u64>,
        /// Only messages older than this `seq`, the newest `last` of them: one page back.
        #[serde(default)]
        before: Option<u64>,
    },
    /// A room's messages whose text holds `text`, newest first - `/search` over the log, so a hit
    /// older than the ring is found too. A read: it moves nothing.
    Search {
        room: String,
        text: String,
        #[serde(default)]
        last: Option<u32>,
    },
    /// Pin (`on`, the default) or unpin message `seq` of `room`, as the caller. A room keeps its
    /// pins in its state, so a reader lands on what the room decided.
    Pin {
        room: String,
        seq: u64,
        #[serde(default = "yes")]
        on: bool,
    },
    /// Put the caller's reaction `word` on message `seq` of `room`, or take it off: an ack that is
    /// not a line, so it wakes nobody.
    React {
        room: String,
        seq: u64,
        word: String,
        #[serde(default = "yes")]
        on: bool,
    },
    /// Every marked message of `room`: its pins and its reactions. A read: it moves nothing.
    Marks { room: String },
    /// Every dm on this box, of every pair, for the OPERATOR's seat only: the person reading what
    /// the box's seats say to each other. A read - it moves no cursor and marks nothing seen for
    /// either party - and a session that sends it is refused rather than shown another's talk.
    Dms {
        #[serde(default)]
        last: Option<u32>,
    },
    /// What `#<seq>` names: the one line of this box's log with that seq, wherever it was said. The
    /// box counts every room with one counter, so the number alone names one line and the answer
    /// says which room holds it. A read - it moves no cursor and marks nothing seen.
    ///
    /// The answer is the asking seat's own: a dm resolves for its two ends, and for this box's
    /// operator seat as well, which reads every pair the way [`Request::Dms`] does. A seat that is
    /// neither end of a dm is refused with [`Refused::NotVisibleToYou`] and no content; a seq the
    /// log never held, with [`Refused::UnknownRef`].
    ResolveRef {
        seq: u64,
        /// The box the ref named, when the writer named one: `lab1x1` out of `lab1x1#12171`. `None`
        /// is this box. A box answers for its own log - the peer link carries messages, not reads -
        /// so a ref that names another is refused with [`Refused::RefOtherBox`], naming the door
        /// that can answer, rather than guessed at from a relayed copy of the line.
        #[serde(default)]
        host: Option<String>,
    },
    /// Who is in a room. [`crate::chat::SEATS`] is no room: it lists the box's queue seats, which
    /// are in none.
    Roster { room: String },
    /// The one discovery read: live seats on every linked box, one row each, printed as `name@box`.
    /// A Claude Code bridge is a live seat like any other; `all` adds the stopped sessions and the
    /// gatekeepers the default hides.
    Who {
        #[serde(default)]
        all: bool,
    },
    /// The peering status read: every box this coordinator knows of with its link state, when it
    /// was last heard and the error that took the link down, and this box's own beacon.
    Mesh,
    /// May this seat queue a prompt into `to`, a session it does not hold? The room answers with
    /// the same consent a dm needs; the prompt itself goes through the session's own daemon.
    MayPrompt {
        id: String,
        to: String,
        /// The target's project key as the sender's store reads it, for a session not connected
        /// here. A connected session's own project wins.
        #[serde(default)]
        project: String,
        /// What the prompt stands on: the operator's message it acts on, or the schedule row the
        /// operator wrote. Absent is the ordinary ask, refused across projects.
        #[serde(default)]
        because: Option<PromptBasis>,
    },
    /// What this principal missed since its cursor, through an attention filter. Moves nothing.
    Inbox {
        #[serde(default)]
        attention: crate::chat::Attention,
        #[serde(default)]
        limit: Option<u32>,
        /// Only rows above this seq, so a reader pages past a full page without acking it.
        #[serde(default)]
        after: Option<u64>,
    },
    /// Move this principal's inbox cursor to `seq`.
    Ack { seq: u64 },
    /// A seat's standing rule: what it wants woken for that was not addressed to it. `add` files
    /// one (refused by the seat's cap, a name already held, a matcher that cannot be built), `list`
    /// reads them and `remove` takes one off. A watch is filed by the ROOM because the channel,
    /// `room-wait` and `room_inbox` must all deliver a watched message the same way.
    Watch {
        /// `add`, `list` or `remove`.
        verb: String,
        /// What `remove` takes.
        #[serde(default)]
        name: String,
        /// What `add` files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watch: Option<crate::watch::Ask>,
    },
    /// `seq` reached this seat's reader - a bridge wrote it to its channel - without moving the
    /// cursor, which stands where the MODEL is. A bridge that restarts resumes at the mark, so the
    /// rows it already wrote to the channel are not written to it again.
    Seen { seq: u64 },
    /// Take `nick` as the label this seat is drawn by. Refused when a live seat already answers to
    /// it, naming the holder and the next counter (`db-fuzz-fable-2`); granted, it is said once in
    /// every room the seat is in. `id` must be the caller's own seat or empty for *the one I am*.
    Nick {
        #[serde(default)]
        id: String,
        nick: String,
    },
    /// The signal scorecard: what followed each sender's and each kind's messages.
    Signals,
    /// Something followed message `seq` (a todo row naming it, an ownership claim). The caller is
    /// the actor. Also the hook for a claim that comes of a message.
    Acted { seq: u64, act: crate::signal::Act },
    /// A wake caused by these messages ended: whether it said or did anything, and the tokens the
    /// turn spent. Reported by the session's daemon, which is the only one that knows.
    WakeEnded {
        seqs: Vec<u64>,
        cheap: bool,
        silent: bool,
        tokens: u64,
    },
    /// Invite `session` (an id or a handle) into a project room that is not its own: it reads
    /// and is told that room's chat until it leaves. `room` is `project/<key>` or the room's label.
    Invite { room: String, session: String },
    /// Take `session` out of a room it was invited into; `None` is the caller itself.
    Leave {
        room: String,
        #[serde(default)]
        session: Option<String>,
    },
    /// Put a project room out of sight: it leaves every list a person picks a room from, reads
    /// back whole by id, and a message into it brings it back. The host room is never archived.
    ArchiveRoom { room: String },
    /// Bring an archived room back into the lists.
    UnarchiveRoom { room: String },
    /// Post a need under a tag. `body` is the need, in the poster's words.
    Post {
        id: String,
        tag: String,
        body: String,
    },
    /// Claim the head of a tag.
    Claim { id: String, tag: String },
    /// Claim one item - the operator's manual control, or a client that means *that* row. It must
    /// still be the head.
    ClaimItem { id: String, item: u64 },
    /// Say you are still working on it.
    Beat { id: String, item: u64 },
    /// Say what you are waiting on; empty text clears it.
    Waiting { id: String, item: u64, text: String },
    /// Say what you are DOING with it - the acknowledgement, which is not a wait. Empty text clears
    /// it. See [`crate::Claim::said`].
    Acknowledge { id: String, item: u64, text: String },
    /// The work is done.
    Done { id: String, item: u64 },
    /// Give it up on purpose.
    Abandon { id: String, item: u64, why: String },
    /// *I am still on it* - ask the arbiter, rather than fight for the claim.
    Dispute { id: String, item: u64, says: String },
    /// Answer a question the room asked.
    Rule {
        id: String,
        question: u64,
        decision: Decision,
        /// Which room the question is in, for a client that hears more than one: the arbiter does,
        /// and two rooms number their questions from 1. Naming none means *the room this
        /// connection is in*, which is every ordinary session's answer.
        #[serde(default)]
        project: Option<String>,
    },
    /// The project's tree, as the daemon holding it sees it - who is in this room. The room cannot
    /// work this out: it keeps no tree and a subagent never opens a connection. A replacement and
    /// not a merge, because a merge would keep a session closed since.
    Members {
        rows: Vec<crate::tree::Member>,
        #[serde(default)]
        root: String,
        /// This room is one Claude/MCP SEAT's subtree and no folder's - the daemon's word, and the
        /// only way to tell it from an empty project room, so it can end with its last member
        /// (`Server::end_if_empty`).
        ///
        /// `serde(default)`, no protocol bump: an older coordinator drops the field and never ends
        /// such a room, and an older daemon sends `false`.
        #[serde(default)]
        subtree: bool,
    },
    /// This seat's facts, from whoever holds it, every tick: what its roster presence is derived
    /// from. A replacement with no id, like [`Request::Members`]. A bridge sends it too - it is a
    /// seat with no daemon, and its working folder is what it is on.
    Seat {
        facts: crate::seat::SeatFacts,
        /// Where this seat's project is checked out, as the seat sees it. The room keeps it as the
        /// room's root, which is the one thing a box needs in order to name the repository a seat
        /// is on - and a bridge's project has no daemon to send [`Request::Members`].
        #[serde(default, skip_serializing_if = "String::is_empty")]
        root: String,
    },
    /// Own `scope` (a path glob or a topic) for `ttl_ms`, or renew this session's own claim on it.
    /// `thread` is the message the claim answers, for the signal ledger.
    Own {
        id: String,
        scope: String,
        #[serde(default)]
        ttl_ms: Option<u64>,
        #[serde(default)]
        thread: Option<u64>,
    },
    /// Offer an owned scope to `to`; the owner holds it until `to` accepts.
    Hand {
        id: String,
        scope: String,
        to: String,
        #[serde(default)]
        note: String,
    },
    /// Take a scope handed to this session.
    Accept { id: String, scope: String },
    /// End a claim: its owner, the operator's seat, or the receiver declining a handover.
    Release { id: String, scope: String },
    /// A tag's queue, in order - the read that makes polling unnecessary after a reconnect.
    Queue { tag: String },
    /// One item by the number a sentence gave, out of the live window or the closed segment: a
    /// settled row that aged out of memory is still answerable, which is what keeps a queue deeper
    /// than the window accountable. A read: it moves nothing.
    Item { item: u64 },
    /// What a session holds and what it is waiting on. `session: None` means *me*.
    Holding { session: Option<String> },
    /// Every reminder the room owes.
    Reminders,
    /// The open questions, oldest first - what the tie-breaker is asked.
    Questions,
    /// Ask `to` `question` in a room, and hold the ask: its id is the `seq` the question is said
    /// with, and the room answers with [`Response::Asked`]. `room` empty is the room `say` would
    /// default to. The same asker, target and question already open is that ask, not a second one.
    ///
    /// An ask may name a SCOPE instead - `path` (repo-relative) or `topic` - and the room resolves
    /// it to the session that owns it ([`crate::scope`]). A scope and no `to` is the owner's ask.
    Ask {
        id: String,
        #[serde(default)]
        room: String,
        #[serde(default)]
        to: String,
        #[serde(default)]
        path: String,
        #[serde(default)]
        topic: String,
        question: String,
    },
    /// The target's answer to ask `ask` - a thread reply in the ask's room, addressed to the asker.
    /// Only the target may send it, and only while the ask is open.
    Reply { id: String, ask: u64, text: String },
    /// The target will not answer. Posted the same way as a [`Request::Reply`].
    Decline { id: String, ask: u64, text: String },
    /// The asker - or the operator's seat - takes the ask back. A note in the thread tells the
    /// target, so a question it was nagged about does not simply vanish.
    Withdraw { id: String, ask: u64 },
    /// `session` is shut down for good: its session was deleted, so every open ask of it and by it
    /// ends. Sent by the daemon that owns it, for that session only, before its connection closes.
    /// This is the only `DOWN`: a daemon exit or a crash is a restart the operator owes.
    Retire { id: String, session: String },
    /// What this session made (`by_me`) and what it was asked (`of_me`), settled ones included -
    /// the one read the room pass applies. A read: it moves nothing.
    Asks,
    /// The whole room in one read - what a PANE is drawn from. [`Request::Queue`] answers one tag, and a
    /// pane that draws the queues per tag would have to ask for a tag whose name it does not know. A read,
    /// adding no state: the pane it serves is a view of the same in-memory room.
    Room,
}

/// One box this coordinator peers with, as `letibot rooms status` prints it: the link's state,
/// when it was last heard, and the error that took the link down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeeredBox {
    pub host: String,
    pub addr: String,
    pub up: bool,
    pub last_heard_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_error: String,
}

/// Who owns one box's hardware and long-running services: the operator's `owner` line for that
/// host in `hosts.toml`, handed to the coordinator at its start. The room neither stores nor
/// derives it — it is the one fact the roster cannot answer, because the seat that owns a box's
/// GPUs is usually a seat on another box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxOwner {
    /// The box as a seat id's half spells it: `xmg1`.
    pub host: String,
    /// The seat to ask, printed the way `room_who` prints a seat: `lab2x1@lab2x1`.
    pub owner: String,
    /// What that seat owns there, in the operator's words: `GPUs + serving units`. Empty is the
    /// whole box, and a reader then says only who owns it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owns: String,
}

impl BoxOwner {
    /// `GPUs + serving owned by `lab2x1@lab2x1``, or `owned by `lab2x1@lab2x1`` with nothing
    /// declared. One clause, because three readers draw it: the two `who` renderers and the note.
    pub fn clause(&self) -> String {
        if self.owns.is_empty() {
            format!("owned by `{}`", self.owner)
        } else {
            format!("{} owned by `{}`", self.owns, self.owner)
        }
    }
}

impl Request {
    /// The correlation id, when the frame has one. A read has none, and neither has `hello`: a read
    /// is not a verb and cannot be acted on twice.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Request::Hello { .. }
            | Request::Rooms
            | Request::Read { .. }
            | Request::Search { .. }
            | Request::Pin { .. }
            | Request::React { .. }
            | Request::Marks { .. }
            | Request::Dms { .. }
            | Request::ResolveRef { .. }
            | Request::Roster { .. }
            | Request::Who { .. }
            | Request::Mesh
            | Request::Inbox { .. }
            | Request::Ack { .. }
            | Request::Seen { .. }
            | Request::Nick { .. }
            | Request::Signals
            | Request::Acted { .. }
            | Request::WakeEnded { .. }
            | Request::Invite { .. }
            | Request::Leave { .. }
            | Request::ArchiveRoom { .. }
            | Request::UnarchiveRoom { .. }
            | Request::Queue { .. }
            | Request::Item { .. }
            | Request::Holding { .. }
            | Request::Reminders
            | Request::Questions
            | Request::Members { .. }
            | Request::Seat { .. }
            | Request::PutBlob { .. }
            | Request::GetBlob { .. }
            | Request::Room
            | Request::Asks => None,
            // A watch frame carries no request id: adding the same name twice is a refusal (the
            // name is taken), not a repeat to be answered from a replay window.
            Request::Watch { .. } => None,
            Request::Say { id, .. }
            | Request::Dm { id, .. }
            | Request::Notify { id, .. }
            | Request::Ask { id, .. }
            | Request::Reply { id, .. }
            | Request::Decline { id, .. }
            | Request::Withdraw { id, .. }
            | Request::Retire { id, .. }
            | Request::Own { id, .. }
            | Request::Hand { id, .. }
            | Request::Accept { id, .. }
            | Request::Release { id, .. }
            | Request::Post { id, .. }
            | Request::Claim { id, .. }
            | Request::ClaimItem { id, .. }
            | Request::Beat { id, .. }
            | Request::Waiting { id, .. }
            | Request::Acknowledge { id, .. }
            | Request::Done { id, .. }
            | Request::Abandon { id, .. }
            | Request::Dispute { id, .. }
            | Request::MayPrompt { id, .. }
            | Request::Rule { id, .. } => Some(id),
        }
    }
}

/// What the server sends: a reply, or a push the client did not ask for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Welcome {
        protocol: u16,
        /// The lease the room abandons a silent claim after, so a client can beat at a third of it
        /// rather than guess.
        lease_ms: u64,
        beat_every_ms: u64,
        threshold: u32,
        /// `Server::identity()`, verbatim, so the client is TOLD what it connected to. It is the sentence
        /// as of this moment: a reader that wants the age now asks [`Request::Room`], whose own `identity`
        /// is the same function taken at the read.
        #[serde(default)]
        identity: String,
        /// How many events this session was addressed by while it had no connection. The router counts an
        /// event once per session it would have reached, so the number is *how many bells rang where
        /// nobody was*, not how many events happened.
        #[serde(default)]
        missed: u64,
        /// When the first of them was routed, so the sentence a client composes can say how long the
        /// gap was. `0` when nothing was missed.
        #[serde(default)]
        missed_since_ms: u64,
        /// Which coordinator start answered. A client that sees it change knows the room restarted and
        /// drops marks it kept against the old one. `0` from a `Room` driven without a server.
        #[serde(default)]
        instance: u64,
        /// Where the seat's model stands: the newest chat `seq` its last `ack` named. A client that
        /// reconnects, or a daemon that restarted, drops a line at or below it - the room's delivery
        /// is at least once, and this is the mark that makes what the model reads once. `0` from a
        /// seat that never acked, from a wide seat, and from a `Room` driven without a server.
        #[serde(default)]
        cursor: u64,
    },
    Refused {
        /// The frame's id, when it had one.
        id: Option<String>,
        why: Refused,
    },
    Posted {
        id: String,
        item: Item,
    },
    Claimed {
        id: String,
        item: Item,
    },
    Beaten {
        id: String,
        item: Item,
    },
    Waited {
        id: String,
        item: Item,
    },
    Acknowledged {
        id: String,
        item: Item,
    },
    /// The label the room now holds for the seat, and what it was before (`previous` is empty for a
    /// first nick). The seat's name is unchanged: a nick is display, and everything keyed on the
    /// seat keys on its id. `asked` is what the caller wrote when the room took another label for
    /// it - a Claude seat's own spelling (`cc@arangodb`) names a folder, not a label.
    Nicked {
        id: String,
        nick: String,
        #[serde(default)]
        previous: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<String>,
        /// The one printed handle this seat goes by now: `nick@box`.
        #[serde(default)]
        handle: String,
    },
    Finished {
        id: String,
        item: Item,
    },
    Abandoned {
        id: String,
        item: Item,
    },
    Queue {
        tag: String,
        rows: Vec<Item>,
    },
    /// One item by its number - the answer to [`Request::Item`]. `None` is *this room never minted
    /// that number*, said rather than refused: a read is not a verb.
    Item {
        item: Option<Item>,
    },
    Holding {
        session: String,
        rows: Vec<Holding>,
    },
    Reminders {
        rows: Vec<Reminder>,
    },
    /// The question a `dispute` produced (or the one already open about that item).
    Question {
        id: String,
        question: Question,
    },
    Ruled {
        id: String,
        question: Question,
    },
    Questions {
        rows: Vec<Question>,
    },
    /// The room, as a pane reads it - the answer to [`Request::Room`]. The first three fields are the
    /// SERVER's, not the room's: the state machine cannot say what a process is, who arbitrates it or who
    /// is connected to it, and [`crate::Server`]'s dispatch fills them in one place.
    Room {
        /// `Server::identity()`: *started T ago and holding N item(s)*, and whether the room keeps a
        /// store. That second half is what makes *restarted clean* and *restarted empty* two
        /// readings, since an in-memory room is empty at every start.
        identity: String,
        /// The session that arbitrates this room, when one is named.
        arbiter: Option<String>,
        /// Every session connected to this room now, sorted. The socket is the DAEMON's liveness, so
        /// this is who is up rather than who is beating - and an `arbiter` absent from it is a room
        /// whose questions wait.
        connected: Vec<String>,
        /// Every item, oldest first, finished and dropped included: a pane shows the history, and a
        /// row that vanished would be a row a person cannot account for.
        items: Vec<Item>,
        /// The open questions, oldest first.
        questions: Vec<Question>,
        /// The tags that have an agent, in tag order: who it is, how many times it had to be
        /// reseated, and when the one now seated began. A tag absent from this list has no agent,
        /// which is a fact the pane says rather than a column it leaves blank.
        #[serde(default)]
        agents: Vec<crate::agent::TagAgent>,
        /// The project's tree: every session in this room, in the order the tree draws them - the project's
        /// own sessions and their subagents, then the `system` agents that serve them. Filled from the last
        /// [`Request::Members`] its daemon sent.
        #[serde(default)]
        members: Vec<crate::tree::Member>,
    },
    /// The room now holds this tree - the answer to [`Request::Members`].
    Members {
        count: u64,
    },
    /// The answer to [`Request::Seat`].
    Seated {
        /// This session's live claims, by scope: what its daemon judges a passing line against.
        #[serde(default)]
        owns: Vec<String>,
    },
    /// The claim an ownership verb made, moved or ended, and the sentence for the caller.
    Owned {
        id: String,
        claim: crate::own::Claim,
        said: String,
    },
    Rooms {
        rows: Vec<crate::chat::RoomInfo>,
    },
    /// The answer to [`Request::ArchiveRoom`] and [`Request::UnarchiveRoom`]: the room and when it
    /// was put out of sight, which is `None` once it is back.
    Archived {
        room: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived_ms: Option<u64>,
    },
    Said {
        id: String,
        message: crate::chat::Message,
        /// What the room wants the sender to know about a post it did not refuse: that an owner
        /// could have answered this question, or why the question went to the room instead. Empty
        /// for a post the room has nothing to add to.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        /// Who the message woke, as the roster names them. Empty when it woke nobody; the ok
        /// result prints `woke: nobody` so a reach to nobody is visible.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        woke: Vec<String>,
        /// Mentions that resolved to nobody, with the closest roster names/ids each one was
        /// nearest to. The say itself still lands; a tool result reports these loudly.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed: Vec<MissedMention>,
    },
    History(crate::chat::History),
    /// The answer to [`Request::ResolveRef`]: the line a `#<seq>` named, the room that holds it, and
    /// the thread it hangs in as the asking seat may read it.
    ResolvedRef {
        /// The box whose log answered, as its seats' ids are spelled: a page that shows rows from
        /// several boxes says which one a ref stands on.
        host: String,
        /// The line the ref named, whole where the room holds the whole of it, drawn as this reader
        /// sees it - the same `shown` a room read applies.
        message: crate::chat::Message,
        /// The root of the thread the line hangs in: its own `seq` when it started the thread.
        root: u64,
        /// The thread the line hangs in: its root and its replies, oldest first, only the lines this
        /// seat may read. A line nobody answered is a thread of one.
        thread: Vec<crate::chat::Message>,
    },
    /// The answer to [`Request::Pin`] and [`Request::React`]: the message's marks as they stand.
    Marked {
        room: String,
        seq: u64,
        marks: crate::chat::Marks,
    },
    /// The answer to [`Request::Marks`].
    Marks {
        room: String,
        rows: Vec<crate::chat::MarkView>,
    },
    /// A pin or a reaction moved on a line this reader may see, pushed to a connection that said
    /// `marks` in its `Hello`: the line's marks as they stand now.
    MarkMoved {
        room: String,
        seq: u64,
        marks: crate::chat::Marks,
    },
    /// The ask a frame made or settled, as the room holds it now - the answer to [`Request::Ask`],
    /// [`Request::Reply`], [`Request::Decline`] and [`Request::Withdraw`].
    Asked {
        id: String,
        ask: crate::chat::AskView,
    },
    /// The answer to [`Request::Asks`]: this session's own asks, both halves, oldest first.
    Asks {
        by_me: Vec<crate::chat::AskView>,
        of_me: Vec<crate::chat::AskView>,
    },
    Roster {
        room: String,
        rows: Vec<crate::chat::Presence>,
    },
    /// The answer to [`Request::Who`]: the seats it shows, each printed as `name@box` with its
    /// `doing` line, and the caller's own principal so a reader can mark its own row `you`.
    Who {
        rows: Vec<crate::chat::Presence>,
        #[serde(default)]
        you: String,
        /// Who owns each box's hardware and services, for the boxes in `rows` whose operator
        /// declared one. A reader draws it on that box's group: "who do I ask about this box's
        /// GPUs" is a question no seat row answers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        boxes: Vec<BoxOwner>,
    },
    /// The answer to [`Request::Mesh`]: each box this coordinator peers with, and its own beacon.
    Mesh {
        /// Is peering on at all (a box with no cookie is not in a mesh).
        #[serde(default)]
        peering: bool,
        boxes: Vec<PeeredBox>,
        /// Is this box's own beacon getting out, and the last error if it is not.
        #[serde(default)]
        beacon_ok: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        beacon_error: String,
    },
    /// The answer to [`Request::MayPrompt`] that consents: the session, resolved.
    MayPrompt {
        id: String,
        session: String,
    },
    Inbox {
        rows: Vec<crate::chat::Message>,
        /// Messages the attention filter left out.
        skipped: u64,
        cursor: u64,
        head: u64,
        /// The newest seq this seat's reader was written up to - a push, or a bridge's
        /// [`Request::Seen`]. `None` for a seat nothing was ever handed: the floor a bridge resumes
        /// from, so a restart hands over what the seat never got and nothing it already got.
        #[serde(default)]
        seen: Option<u64>,
    },
    Acked {
        cursor: u64,
    },
    /// The answer to [`Request::Watch`]: the seat's standing watches after the verb, in the order
    /// they were added, each with the line a person reads it as.
    Watches {
        rows: Vec<crate::watch::Row>,
        /// What the verb did, in one sentence - `added`, `removed`, or the list's own head.
        #[serde(default)]
        note: String,
    },
    /// The answer to [`Request::Signals`].
    Signals {
        card: crate::signal::Scorecard,
    },
    /// The answer to [`Request::Acted`] and [`Request::WakeEnded`].
    Noted,
    /// A chat message pushed to a connection that may see it. Never sent to its author.
    /// `names_you` says the message names this reader (addressed or `@`-mentioned).
    Chat {
        message: crate::chat::Message,
        names_you: bool,
    },
    /// The answer to [`Request::PutBlob`]'s last part: the blob is stored, and this is what a
    /// message names. `None` from a part that is not the last - there is no blob until the bytes are
    /// whole, so a client reads the id only from the frame that finished the upload.
    Blob {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachment: Option<crate::chat::Attachment>,
    },
    /// The answer to [`Request::GetBlob`]: one part of the bytes from `offset` in. `last` says no
    /// part follows, so a reader stops asking.
    BlobPart {
        attachment: crate::chat::Attachment,
        offset: u64,
        /// Base64 of at most [`crate::blob::MAX_PART`] bytes.
        data: String,
        last: bool,
    },
    /// The bell - an unsolicited event. A client that only ever answers a prompt cannot be woken by
    /// this.
    Event {
        event: crate::room::Event,
    },
    /// The connection ends, with the reason in the sentence - a protocol mismatch, or the
    /// coordinator stopping.
    Bye {
        why: String,
    },
}

/// A written `@mention` that named nobody, and the few roster names/ids nearest to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedMention {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nearest: Vec<String>,
}

/// How missed mentions are said: `@arango reached nobody - nearest: x, y`, joined by `; `.
pub fn missed_sentence(missed: &[MissedMention]) -> String {
    missed
        .iter()
        .map(|m| {
            if m.nearest.is_empty() {
                format!("@{} reached nobody", m.name)
            } else {
                format!(
                    "@{} reached nobody - nearest: {}",
                    m.name,
                    m.nearest.join(", ")
                )
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// One frame's whole answer: the reply, and the events the verb produced. The reply is what the asking
/// connection reads, the events are what the SERVER rings other connections with, and they are one value
/// because they come out of one act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub response: Response,
    pub events: Vec<crate::room::Event>,
}

impl Answer {
    /// A reply with nothing to ring about - a read, a `Hello`, a `Bye`.
    fn quiet(response: Response) -> Answer {
        Answer {
            response,
            events: Vec::new(),
        }
    }

    /// A verb's outcome, as its reply and its events.
    fn verb(
        id: &str,
        out: Result<crate::Outcome, Refused>,
        ok: impl FnOnce(Item) -> Response,
    ) -> Answer {
        match out {
            Ok(o) => Answer {
                response: ok(o.item),
                events: o.events,
            },
            Err(why) => Answer {
                response: Response::Refused {
                    id: Some(id.to_string()),
                    why,
                },
                events: Vec::new(),
            },
        }
    }
}

impl Room {
    /// Answer one frame - the coordinator's dispatch with the socket taken out. A push
    /// ([`Response::Event`]) is not produced here: the sweep, the close and every [`crate::Outcome`] carry
    /// the events, and the server decides which connections they go to.
    pub fn answer(&mut self, who: &Speaker, request: &Request, now: u64) -> Response {
        self.answer_traced(who, request, now).response
    }

    /// [`Room::answer`], with the events the frame produced.
    pub fn answer_traced(&mut self, who: &Speaker, request: &Request, now: u64) -> Answer {
        match request {
            Request::Hello {
                protocol, speaker, ..
            } => {
                if let Some(why) = protocol_refusal(*protocol) {
                    return Answer::quiet(Response::Bye { why });
                }
                if let Err(why) = speaker.may_speak() {
                    return Answer::quiet(Response::Refused { id: None, why });
                }
                // The room now knows this session, so a ruling may hand it an item even if it
                // has not spoken yet.
                let _ = self.vouch(speaker);
                Answer::quiet(Response::Welcome {
                    protocol: ROOM_PROTOCOL_VERSION,
                    lease_ms: self.lease_ms(),
                    beat_every_ms: DEFAULT_BEAT_EVERY_MS,
                    threshold: ABANDON_THRESHOLD,
                    // The identity is the SERVER's, and this dispatch has none - the same reason
                    // `Response::Room`'s server fields are filled by `Server::answer_frame`. A
                    // `Room` driven directly by a test gets the empty string; a client never does.
                    identity: String::new(),
                    // A `Room` has no connections, so it has never failed to deliver one. The count
                    // is the SERVER's for the same reason the identity is: it is a fact about a
                    // socket, and this dispatch has no socket.
                    missed: 0,
                    missed_since_ms: 0,
                    instance: 0,
                    cursor: 0,
                })
            }
            Request::Post { id, tag, body } => {
                Answer::verb(id, self.post(who, id, tag, body, now), |item| {
                    Response::Posted {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Claim { id, tag } => Answer::verb(id, self.claim(who, id, tag, now), |item| {
                Response::Claimed {
                    id: id.clone(),
                    item,
                }
            }),
            Request::ClaimItem { id, item } => {
                Answer::verb(id, self.claim_item(who, id, *item, now), |item| {
                    Response::Claimed {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Beat { id, item } => {
                Answer::verb(id, self.beat(who, id, *item, now), |item| {
                    Response::Beaten {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Waiting { id, item, text } => {
                Answer::verb(id, self.waiting_on(who, id, *item, text, now), |item| {
                    Response::Waited {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Acknowledge { id, item, text } => {
                Answer::verb(id, self.acknowledge(who, id, *item, text, now), |item| {
                    Response::Acknowledged {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Done { id, item } => {
                Answer::verb(id, self.done(who, id, *item, now), |item| {
                    Response::Finished {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Abandon { id, item, why } => {
                Answer::verb(id, self.abandon(who, id, *item, why, now), |item| {
                    Response::Abandoned {
                        id: id.clone(),
                        item,
                    }
                })
            }
            Request::Dispute { id, item, says } => match self.dispute(who, id, *item, says, now) {
                Ok(o) => {
                    let question = o
                        .item
                        .question
                        .and_then(|q| self.question(q).cloned())
                        .expect("a dispute leaves an open question on the item");
                    Answer {
                        response: Response::Question {
                            id: id.clone(),
                            question,
                        },
                        events: o.events,
                    }
                }
                Err(why) => Answer::quiet(Response::Refused {
                    id: Some(id.clone()),
                    why,
                }),
            },
            Request::Rule {
                id,
                question,
                decision,
                // The room ignores it, and that is the point: which room a question is in is the
                // SERVER's fact, and a room that could be asked about another room's question would
                // be two rooms.
                project: _,
            } => match self.rule(*question, decision.clone(), &who.session, now) {
                Ok(o) => Answer {
                    response: Response::Ruled {
                        id: id.clone(),
                        question: self.question(*question).cloned().expect("just ruled on it"),
                    },
                    events: o.events,
                },
                Err(why) => Answer::quiet(Response::Refused {
                    id: Some(id.clone()),
                    why,
                }),
            },
            Request::Rooms
            | Request::Say { .. }
            | Request::Dm { .. }
            | Request::Notify { .. }
            | Request::Read { .. }
            | Request::Search { .. }
            | Request::Pin { .. }
            | Request::React { .. }
            | Request::Marks { .. }
            | Request::Dms { .. }
            | Request::ResolveRef { .. }
            | Request::Roster { .. }
            | Request::Who { .. }
            | Request::Mesh
            | Request::MayPrompt { .. }
            | Request::Inbox { .. }
            | Request::Ack { .. }
            | Request::Seen { .. }
            | Request::Nick { .. }
            | Request::Signals
            | Request::Acted { .. }
            | Request::WakeEnded { .. }
            | Request::Invite { .. }
            | Request::PutBlob { .. }
            | Request::GetBlob { .. }
            | Request::Ask { .. }
            | Request::Reply { .. }
            | Request::Decline { .. }
            | Request::Withdraw { .. }
            | Request::Retire { .. }
            | Request::Asks
            | Request::Seat { .. }
            | Request::Own { .. }
            | Request::Hand { .. }
            | Request::Accept { .. }
            | Request::Release { .. }
            | Request::Leave { .. }
            | Request::ArchiveRoom { .. }
            | Request::UnarchiveRoom { .. }
            | Request::Watch { .. } => Answer::quiet(Response::Refused {
                id: request.request_id().map(str::to_string),
                why: Refused::ChatIsTheServers,
            }),
            Request::Queue { tag } => Answer::quiet(Response::Queue {
                tag: tag.trim().to_lowercase(),
                rows: self.queue(tag).into_iter().cloned().collect(),
            }),
            Request::Item { item } => Answer::quiet(Response::Item {
                item: self.read_item(*item),
            }),
            Request::Holding { session } => {
                let session = session.clone().unwrap_or_else(|| who.session.clone());
                Answer::quiet(Response::Holding {
                    rows: self.holding(&session, now),
                    session,
                })
            }
            Request::Reminders => Answer::quiet(Response::Reminders {
                rows: self.reminders(now),
            }),
            // The tree, replaced. No id and no event: a membership is a set, a repeat is the same
            // set, and a bell for *somebody else joined the project* would be a turn for every
            // session on every change.
            Request::Members {
                rows,
                root,
                subtree,
            } => {
                self.set_members(rows.clone());
                self.set_root(root.clone());
                self.set_subtree(*subtree);
                Answer::quiet(Response::Members {
                    count: self.members().len() as u64,
                })
            }
            Request::Questions => Answer::quiet(Response::Questions {
                rows: self.open_questions().into_iter().cloned().collect(),
            }),
            // The pane's read, and the only frame with fields the room cannot fill: what this coordinator
            // IS, who arbitrates it and who is connected to it are facts about a process, and this type has
            // no clock and no socket. It answers the half it owns and `Server::answer_frame` fills the rest.
            Request::Room => Answer::quiet(Response::Room {
                identity: String::new(),
                arbiter: None,
                connected: Vec::new(),
                items: self.all().into_iter().cloned().collect(),
                questions: self.questions().to_vec(),
                agents: Vec::new(),
                members: self.members().to_vec(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number is the contract: a version-11 coordinator knows no `ArchiveRoom` and would take a
    /// room put away for one it cannot see, a version-12 one may have shipped before `MayPrompt`, a
    /// version-13 one reads no `Nick`, a version-14 one reads no `Seen`, a version-15 one reads no
    /// `Watch`, a version-16 one reads no `Who`, a version-17 one reads no `Mesh`, and a version-18
    /// one parses `because` as a number and would fail a schedule's name, and a version-19 one reads
    /// no `ResolveRef` and is refused that frame by name rather than losing the ref silently.
    #[test]
    fn the_protocol_is_twenty() {
        assert_eq!(ROOM_PROTOCOL_VERSION, 20);
        assert_eq!(crate::server::protocol(), 20);
        assert_eq!(
            protocol_refusal(20),
            None,
            "the same build speaks to itself"
        );
        assert_eq!(
            protocol_refusal(19),
            None,
            "a 19 peer speaks to a 20 room and loses nothing it could send"
        );
        assert_eq!(
            protocol_refusal(11),
            None,
            "an 11 client sends nothing 12 through 20 changed"
        );
        let older = protocol_refusal(10).expect("a version-10 client is told");
        assert!(older.contains("this room speaks protocol 20"), "{older}");
        assert!(older.contains("the client is the older"), "{older}");
        assert!(older.contains(CLIENT_UPGRADE), "{older}");
        let newer = protocol_refusal(21).expect("a newer client is told");
        assert!(newer.contains(ROOM_UPGRADE), "{newer}");
        // And the frames only a newer coordinator is known to read are refused below it by name.
        assert!(frame_refusal(12, "may_prompt").is_some());
        assert_eq!(frame_refusal(13, "may_prompt"), None);
        assert!(
            frame_refusal(13, "nick").is_some(),
            "a 13 coordinator has no `Nick`"
        );
        assert_eq!(frame_refusal(14, "nick"), None);
        assert!(
            frame_refusal(14, "seen").is_some(),
            "a 14 coordinator has no `Seen`"
        );
        assert_eq!(frame_refusal(15, "seen"), None);
        assert!(
            frame_refusal(15, "watch").is_some(),
            "a 15 coordinator has no `Watch`"
        );
        assert_eq!(frame_refusal(16, "watch"), None);
        assert!(
            frame_refusal(16, "who").is_some(),
            "a 16 coordinator has no `Who`"
        );
        assert_eq!(frame_refusal(17, "who"), None);
        assert!(
            frame_refusal(17, "mesh").is_some(),
            "a 17 coordinator has no `Mesh`"
        );
        assert_eq!(frame_refusal(18, "mesh"), None);
        assert!(
            frame_refusal(19, "resolve_ref").is_some(),
            "a 19 coordinator has no `ResolveRef`, and a ref that was refused for the door to ask \
             at is worth more than one silently dropped"
        );
        assert_eq!(frame_refusal(20, "resolve_ref"), None);
        assert_eq!(frame_refusal(11, "say"), None, "nothing else is gated");
        // The basis is gated on its own, under a frame name an 18 coordinator does know: its
        // `because` is a number there, so a schedule's name must be refused before it is written.
        assert_eq!(frame_refusal(13, "may_prompt"), None);
        assert!(
            schedule_basis_refusal(18).is_some(),
            "an 18 coordinator cannot read a schedule's name"
        );
        assert_eq!(schedule_basis_refusal(19), None);
        // A number is still an operator's seq, and a string is still read as the schedule's name.
        let seq: Request =
            serde_json::from_str(r#"{"type":"may_prompt","id":"1","to":"s-b","because":41}"#)
                .unwrap();
        match seq {
            Request::MayPrompt { because, .. } => {
                assert_eq!(because, Some(PromptBasis::Operator(41)));
            }
            other => panic!("a may_prompt is a may_prompt: {other:?}"),
        }
        let named: Request = serde_json::from_str(
            r#"{"type":"may_prompt","id":"1","to":"s-b","because":"schedule:p/ui-audit"}"#,
        )
        .unwrap();
        match named {
            Request::MayPrompt { because, .. } => {
                assert_eq!(
                    because.as_ref().and_then(PromptBasis::schedule),
                    Some("p/ui-audit")
                );
            }
            other => panic!("a may_prompt is a may_prompt: {other:?}"),
        }
        // A string that is not a schedule's name names no consent, and neither does an empty id.
        for said in ["", "schedule:", "operator:12"] {
            assert_eq!(
                PromptBasis::Schedule(said.into()).schedule(),
                None,
                "{said} is not a schedule"
            );
        }
        assert_eq!(
            PromptBasis::from_schedule("p", "ui-audit").schedule(),
            Some("p/ui-audit")
        );
        assert_eq!(PromptBasis::Operator(7).schedule(), None);
        assert_eq!(Request::Mesh.frame(), "mesh");
        // And the frame's own word is the one `frame_since` knows it by.
        assert_eq!(
            Request::Nick {
                id: String::new(),
                nick: "x".into()
            }
            .frame(),
            "nick"
        );
        // And an old client's frame is still a frame: the attachments it cannot know are defaulted,
        // so a version-9 head reading a 10 daemon's `say` sees exactly what it always saw.
        let old: Request = serde_json::from_str(r#"{"type":"say","id":"1","text":"hi"}"#).unwrap();
        match old {
            Request::Say {
                attachments, kind, ..
            } => {
                assert!(attachments.is_empty());
                assert_eq!(
                    kind,
                    SayKind::Post,
                    "a frame with no kind is an ordinary line"
                );
            }
            other => panic!("a say is a say: {other:?}"),
        }
        // The one kind a host room takes from a session that names nobody, and the default for
        // every other word: a misspelling says something rather than failing.
        let announce: Request =
            serde_json::from_str(r#"{"type":"say","id":"1","text":"hi","kind":"announce"}"#)
                .unwrap();
        match announce {
            Request::Say { kind, .. } => assert_eq!(kind, SayKind::Announce),
            other => panic!("a say is a say: {other:?}"),
        }
        assert_eq!(SayKind::of("announce"), SayKind::Announce);
        assert_eq!(SayKind::of("announce "), SayKind::Announce);
        assert_eq!(SayKind::of("shout"), SayKind::Post);
        // A word this build does not know is a line, not a frame nobody can read: a newer client's
        // next kind must not make an older room refuse the message outright.
        let odd: Request =
            serde_json::from_str(r#"{"type":"say","id":"1","text":"hi","kind":"shout"}"#).unwrap();
        match odd {
            Request::Say { kind, .. } => assert_ne!(kind, SayKind::Announce),
            other => panic!("a say is a say: {other:?}"),
        }
    }

    /// An `ask` frame from before the scope names a session and nothing else: the two scope fields
    /// default to empty, so an older client's ask is the ask it always was.
    #[test]
    fn an_ask_frame_from_before_the_scope_still_parses() {
        let old: Request =
            serde_json::from_str(r#"{"type":"ask","id":"1","to":"s-b","question":"port?"}"#)
                .unwrap();
        match old {
            Request::Ask {
                to, path, topic, ..
            } => {
                assert_eq!(to, "s-b");
                assert!(path.is_empty() && topic.is_empty());
            }
            other => panic!("an ask is an ask: {other:?}"),
        }
    }
}
