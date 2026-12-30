//! What two coordinators say to each other: one line of JSON at a time, on a TCP connection that
//! is one link between two boxes.
//!
//! The shape follows [`crate::wire`]'s for the same reason - a frame is a value, a line is a frame,
//! and a reader that does not know a word says so rather than failing the link. What travels here
//! is only what a peer cannot derive: the handshake's two proofs, the tick, the seats a box holds,
//! and the messages addressed to a seat that lives on the other side.

use serde::{Deserialize, Serialize};

use crate::chat::Message;
use crate::peer::profile::SeatProfile;

/// Which conversation these frames are. A beacon and a `Hello` both carry it, and a box that does
/// not speak it is refused by number rather than obeyed wrongly.
pub const PEER_PROTOCOL: u16 = 1;

/// The oldest peer this build still speaks to.
pub const OLDEST_PEER: u16 = 1;

/// How long one frame may be. A `Message` carries a chat line whose own cap is [`crate::MAX_TEXT`],
/// and a `Profiles` list is a few hundred bytes a seat; past this a peer is holding this box's
/// memory, not saying anything.
pub const MAX_LINE: usize = 128 * 1024;

/// The bytes one [`PeerFrame::Blob`] chunk carries: 64 KiB raw is under 88 KiB of base64, so a
/// frame stays well inside [`MAX_LINE`], and an 8 MiB blob is 128 frames.
pub const BLOB_CHUNK: usize = 64 * 1024;

/// One frame of a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PeerFrame {
    /// The dialer's first word: who it is, where to dial it back, and the nonce it will be proved
    /// against. A nonce and not the cookie: the cookie never crosses the wire.
    Hello {
        proto: u16,
        host: String,
        port: u16,
        nonce: String,
        /// This box answers each `Message` with an `Ack`. Absent from an older box, which does not.
        #[serde(default)]
        acks: bool,
    },
    /// The answerer's: its own nonce, and its proof of the dialer's.
    Challenge {
        proto: u16,
        host: String,
        port: u16,
        nonce: String,
        proof: String,
    },
    /// The dialer's proof of the answerer's nonce - the second half of the handshake.
    Proved { proof: String },
    /// The answerer's word that the link is up, and its own facts.
    Ready {
        proto: u16,
        host: String,
        port: u16,
        /// As in `Hello`: this box acks each `Message` it files.
        #[serde(default)]
        acks: bool,
    },
    /// The link is not made, by name: a wrong cookie, or a protocol neither side can read.
    Refused { why: String },
    /// The one-direction tick: a box pokes the far side, and a link that stops hearing anything is
    /// down. `at` is the sender's clock, for a reader that wants to say how late it was.
    Ping { at: u64 },
    /// What this box's seats are on. Sent when a link comes up and whenever the answer changes.
    Profiles { seats: Vec<SeatProfile> },
    /// A chat message for a seat on the far side: the only thing a link carries for delivery.
    Message { message: Message },
    /// One chunk of a file the message after it names: a picture travels as its bytes, in parts
    /// under one line's cap, before the line that refers to it.
    Blob {
        /// The sha256 hex the chunks assemble to: the id both boxes store it under.
        id: String,
        name: String,
        mime: String,
        /// The size of the whole blob, so the far box knows when its parts make it.
        bytes: u64,
        /// Where this chunk starts.
        offset: u64,
        /// Base64 of at most [`BLOB_CHUNK`] bytes.
        data: String,
    },
    /// A chat message addressed to a ROOM rather than to a seat - an announcement, which names the
    /// room and not anybody - so it crosses as itself and each box files it in its own copy of the
    /// room. Not a protocol change: a box that does not know the word skips the line, and an
    /// announcement is the one thing here a reader can do without.
    Broadcast { message: Message },
    /// Who may send whom direct messages across projects, as this box holds it: the whole table
    /// when a link comes up, and one row when a consent is given or taken back.
    Consents { rows: Vec<ConsentRow> },
    /// A pin or a reaction on a line both boxes hold. A box that does not know the word skips the
    /// line, and then it simply shows no marks from this one.
    Mark { mark: MarkRow },
    /// The `Message` with this author and `seq` was filed here, so the sender may stop holding it.
    /// Sent only to a box whose handshake said `acks`.
    Ack { author: String, seq: u64 },
    /// The `Message` with this author and `seq` was NOT filed here and never will be: `why` is this
    /// box's reason. It answers the sender in place of an `Ack`, so the seat that spoke the line is
    /// told it went nowhere instead of being left to assume it arrived. Sent only to a box whose
    /// handshake said `acks`; a box that does not know the word skips the line and keeps holding.
    Nack {
        author: String,
        seq: u64,
        why: String,
    },
    /// The `Mark` with this row was handled here: applied, or kept until its line comes. Sent only
    /// to a box whose handshake said `acks`.
    MarkAck { mark: MarkRow },
    /// An orderly goodbye, so the far side reads a down link as a decision rather than a fault.
    Bye { why: String },
    /// The verbs this box answers for its peers, sent on link-up and when they change. A box that
    /// does not know the word skips it and is offered nothing.
    Offers { verbs: Vec<String> },
    /// A request for a verb the far box offers; `body` is the verb's own JSON text, opaque here.
    Call { id: u64, verb: String, body: String },
    /// The answer to the `Call` with this `id`. An empty `body` is *not served here*.
    Reply { id: u64, body: String },
}

/// One row of [`PeerFrame::Consents`]: the pair, and whether it holds for one message or for as
/// long as both seats are here. `on` false is the pair being taken back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentRow {
    pub from: String,
    pub to: String,
    pub session: bool,
    pub on: bool,
}

/// One mark change, naming its line the way both boxes can find it: the box that numbered it, the
/// author as that box ships it, and its `seq` there. The origin box applies it at `seq`; any other
/// box looks its copy up by the request it was filed under, which names the same three.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRow {
    pub room: String,
    /// The host that numbered the line, whatever its author's id says: a line carried from `host`
    /// names it, and a peer that predates this sends none.
    #[serde(default)]
    pub origin: String,
    pub author: String,
    pub seq: u64,
    pub by: String,
    /// The reaction's word; absent for a pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word: Option<String>,
    pub on: bool,
    pub ms: u64,
}

/// One decoded [`PeerFrame::Blob`] chunk, as the reader hands it to the coordinator's blob store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobChunk {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
    pub offset: u64,
    pub data: Vec<u8>,
}

impl PeerFrame {
    /// The frame's own word on the wire, for a log line and for [`PeerFrame::of`].
    pub fn word(&self) -> &'static str {
        match self {
            PeerFrame::Hello { .. } => "hello",
            PeerFrame::Challenge { .. } => "challenge",
            PeerFrame::Proved { .. } => "proved",
            PeerFrame::Ready { .. } => "ready",
            PeerFrame::Refused { .. } => "refused",
            PeerFrame::Ping { .. } => "ping",
            PeerFrame::Profiles { .. } => "profiles",
            PeerFrame::Message { .. } => "message",
            PeerFrame::Blob { .. } => "blob",
            PeerFrame::Broadcast { .. } => "broadcast",
            PeerFrame::Consents { .. } => "consents",
            PeerFrame::Mark { .. } => "mark",
            PeerFrame::Ack { .. } => "ack",
            PeerFrame::Nack { .. } => "nack",
            PeerFrame::MarkAck { .. } => "mark_ack",
            PeerFrame::Bye { .. } => "bye",
            PeerFrame::Offers { .. } => "offers",
            PeerFrame::Call { .. } => "call",
            PeerFrame::Reply { .. } => "reply",
        }
    }

    /// The frame as the one line a link writes.
    pub fn line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| String::from("{\"type\":\"bye\"}"))
    }

    /// A line as a frame, or `None` when it is not one this build knows: an unknown word is a
    /// newer peer's, and a link that failed to parse one line is a link that should keep reading.
    pub fn of(line: &str) -> Option<PeerFrame> {
        serde_json::from_str(line).ok()
    }
}

/// Why a peer speaking `theirs` cannot be linked, or `None` when it can. One sentence because two
/// doors say it - the answerer's refusal and the dialer's - and two sentences would drift.
pub fn protocol_refusal(theirs: u16) -> Option<String> {
    if (OLDEST_PEER..=PEER_PROTOCOL).contains(&theirs) {
        return None;
    }
    Some(format!(
        "this box's room speaks peering protocol {PEER_PROTOCOL} and the other box speaks \
         {theirs}: a frame one of them does not know would be obeyed wrongly, so nothing was \
         linked. Upgrade the older box's letibot."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SayKind;
    use crate::chat::Seat;

    fn a_message() -> Message {
        Message {
            seq: 7,
            ts: 1_700_000_000_000,
            room: "dm".to_string(),
            author: "lab2x1/s-1792".to_string(),
            kind: Seat::Session,
            to: Some("mac/s-1".to_string()),
            thread: None,
            fleet_id: None,
            thread_fleet: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            text: "the cache key moves with the branch".to_string(),
            via: Vec::new(),
        }
    }

    #[test]
    fn every_frame_is_one_line_that_reads_back() {
        let frames = [
            PeerFrame::Hello {
                proto: PEER_PROTOCOL,
                host: "lab2x1".to_string(),
                port: 47100,
                nonce: "ab".repeat(16),
                acks: true,
            },
            PeerFrame::Challenge {
                proto: PEER_PROTOCOL,
                host: "mac".to_string(),
                port: 47101,
                nonce: "cd".repeat(16),
                proof: "ef".repeat(32),
            },
            PeerFrame::Proved {
                proof: "12".repeat(32),
            },
            PeerFrame::Ready {
                proto: PEER_PROTOCOL,
                host: "mac".to_string(),
                port: 47101,
                acks: true,
            },
            PeerFrame::Refused {
                why: "no cookie".to_string(),
            },
            PeerFrame::Ping { at: 12 },
            PeerFrame::Profiles { seats: Vec::new() },
            PeerFrame::Message {
                message: a_message(),
            },
            PeerFrame::Blob {
                id: "ab".repeat(32),
                name: "shot.png".to_string(),
                mime: "image/png".to_string(),
                bytes: 1024,
                offset: 0,
                data: "AA==".to_string(),
            },
            PeerFrame::Broadcast {
                message: a_message(),
            },
            PeerFrame::Consents {
                rows: vec![ConsentRow {
                    from: "lab1/s-1".to_string(),
                    to: "lab2/s-2".to_string(),
                    session: true,
                    on: true,
                }],
            },
            PeerFrame::Mark {
                mark: MarkRow {
                    room: "host".to_string(),
                    origin: "lab2x1".to_string(),
                    author: "lab2x1/s-1792".to_string(),
                    seq: 7,
                    by: "operator".to_string(),
                    word: Some("+1".to_string()),
                    on: true,
                    ms: 9,
                },
            },
            PeerFrame::Ack {
                author: "lab2x1/s-1792".to_string(),
                seq: 7,
            },
            PeerFrame::Nack {
                author: "lab2x1/s-1792".to_string(),
                seq: 7,
                why: "no seat on this box answers to it".to_string(),
            },
            PeerFrame::MarkAck {
                mark: MarkRow {
                    room: "host".to_string(),
                    origin: "lab2x1".to_string(),
                    author: "lab2x1/s-1792".to_string(),
                    seq: 7,
                    by: "operator".to_string(),
                    word: None,
                    on: true,
                    ms: 9,
                },
            },
            PeerFrame::Bye {
                why: "stopping".to_string(),
            },
            PeerFrame::Offers {
                verbs: vec!["placement".to_string()],
            },
            PeerFrame::Call {
                id: 3,
                verb: "placement".to_string(),
                body: "{\"verb\":\"placement.status\"}\n".to_string(),
            },
            PeerFrame::Reply {
                id: 3,
                body: "{\"ok\":true}".to_string(),
            },
        ];
        for frame in frames {
            let line = frame.line();
            assert!(!line.contains('\n'), "{} is one line", frame.word());
            assert_eq!(PeerFrame::of(&line), Some(frame));
        }
        assert_eq!(a_message().say_kind(), SayKind::Post);
    }

    #[test]
    fn a_word_this_build_does_not_know_is_not_a_link_rather_than_an_error() {
        // A newer peer's frame reads as nothing, so the reader goes on to the next line.
        assert_eq!(PeerFrame::of("{\"type\":\"shiny\"}"), None);
        assert_eq!(PeerFrame::of("not json"), None);
        assert_eq!(PeerFrame::of(""), None);
        // And a protocol is a range this build reads, refused by name outside it.
        assert_eq!(protocol_refusal(PEER_PROTOCOL), None);
        let why = protocol_refusal(PEER_PROTOCOL + 7).expect("a newer box is refused");
        assert!(why.contains("peering protocol"), "{why}");
        assert!(protocol_refusal(0).is_some());
    }

    /// An older peer sends a seat with none of the facts this build forwards: the frame reads, and
    /// the seat has no facts, because the protocol number stays 1 for exactly this.
    #[test]
    fn an_older_peers_profiles_frame_reads_with_no_forwarded_facts() {
        let line = r#"{"type":"profiles","seats":[{"id":"lab2/s-b1","repo":"github.com/o/r@1a2b3c4d","label":"r","branch":"main","task":"provider fixes"}]}"#;
        let Some(PeerFrame::Profiles { seats }) = PeerFrame::of(line) else {
            panic!("an old-shape profiles frame must read: {line}");
        };
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0].id, "lab2/s-b1");
        assert!(seats[0].facts.is_none(), "{seats:?}");
    }

    /// The forwarded facts are an additive field on the seat: they cross in the same frame and read
    /// back whole.
    #[test]
    fn a_profiles_frame_carries_the_forwarded_facts_additively() {
        use crate::peer::{PeerFacts, RepoIdentity, SeatProfile};
        use crate::seat::SeatState;
        let seat = SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named("github.com/o/r@1a2b3c4d"),
            "main",
            "provider fixes",
        )
        .with_facts(PeerFacts {
            doing: "on \"provider fixes\" · r@main".into(),
            task: "provider fixes".into(),
            branch: "main".into(),
            state: Some(SeatState::InTurn { since_ms: 12 }),
        });
        let frame = PeerFrame::Profiles {
            seats: vec![seat.clone()],
        };
        let line = frame.line();
        assert!(line.contains("\"facts\""), "{line}");
        assert_eq!(PeerFrame::of(&line), Some(frame));
    }

    /// The project key crosses on the seat, additively: a profile an older peer wrote without it
    /// reads as no key, and the protocol number stays 1.
    #[test]
    fn a_profiles_frame_carries_the_project_key_additively() {
        use crate::peer::{RepoIdentity, SeatProfile};
        let seat = SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named("github.com/o/r@1a2b3c4d"),
            "main",
            "provider fixes",
        )
        .with_project("aaaaaaaaaaaa");
        let frame = PeerFrame::Profiles { seats: vec![seat] };
        let line = frame.line();
        assert!(line.contains("\"project\":\"aaaaaaaaaaaa\""), "{line}");
        assert_eq!(PeerFrame::of(&line), Some(frame));
        let old = line.replace(",\"project\":\"aaaaaaaaaaaa\"", "");
        let Some(PeerFrame::Profiles { seats }) = PeerFrame::of(&old) else {
            panic!("an older profile reads: {old}");
        };
        assert_eq!(seats[0].project, "");
    }
}
