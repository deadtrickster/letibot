//! What a head older than this daemon is sent in place of what it cannot decode. Every frame the
//! daemon sends unasked goes through here: the `Hello` and `Resync` snapshots, and each event.

use std::borrow::Cow;

use letibot_transcript::{NoticeKind, Speaker, TranscriptItem, UserPart};

use crate::event::{Envelope, FinishReason, SessionEvent, Timings, TodoBy, TodoEntry, Usage};
use crate::protocol::{
    BLOB_MEDIA_SINCE, CHAT_HEAD_SINCE, COMPACTION_PREFILL_SINCE, DOOR_QUEUE_SINCE,
    FIRST_BYTE_SINCE, FOLD_PROMPT_SIZE_SINCE, HEAD_VISIBILITY_SINCE, MODE_CONFIRM_SEAT_SINCE,
    MODE_WITHDRAW_SINCE, OFFER_NOTICE_SINCE, OPEN_SECRETS_SINCE, OPERATOR_SHELL_INTERRUPT_SINCE,
    OPERATOR_SHELL_STARTED_SINCE, QUEUE_PROMPT_SINCE, QUEUE_READ_SINCE, RESEAT_AT_COMPACTION_SINCE,
    ROOM_MARKS_SINCE, SEARCH_SINCE, SEAT_JOB_OUTPUT_SINCE, SELECTION_SINCE, SESSION_BRIEFS_SINCE,
    SUMMARY_TAIL_SINCE,
    TODO_PRIORITY_SINCE, TURN_ENDED_SINCE, USAGE_POLL_SINCE,
};
use crate::view::{Snapshot, TurnState};

/// A change to what the daemon sends that an older head cannot decode, and whether this module
/// translates it for that head. A new variant on the daemon-to-head side lands with its row.
#[derive(Debug, Clone, Copy)]
pub struct Since {
    pub version: u32,
    pub what: &'static str,
    pub translated: bool,
}

/// `Speaker::Peer` landed under 74 with no bump, so a 74 head may lack it as well.
pub const SPEAKER_PEER_SINCE: u32 = 75;
pub const PARKED_SINCE: u32 = 75;
pub const TODO_BY_PEER_SINCE: u32 = 77;

/// The most bytes one picture is inlined with for a head older than the blob store: the cap a row
/// carried them under before it.
pub const OLD_HEAD_INLINE_MAX: u64 = 64 * 1024 * 1024;

pub const SINCE: &[Since] = &[
    Since {
        version: SEAT_JOB_OUTPUT_SINCE,
        what: "`ClientFrame::ReadSeatJobOutput`, its answer `SessionEvent::SeatJobOutput`, and \
               `SeatBoard::jobs`: a Claude Code seat's own job log, asked for by the seat key the \
               board named because a handle `j1` is a different job in every seat. A version-101 \
               head never draws a seat's job chip as a link (it reads `SeatBoard` without `jobs`), \
               and a version-101 daemon cannot decode the frame and hangs up, so there is nothing \
               here to translate",
        translated: true,
    },
    Since {
        version: SESSION_BRIEFS_SINCE,
        what: "`ClientFrame::SessionBriefs` and its answer `ServerFrame::SessionBriefs`: what a \
               daemon holds, read without seating a head. New variants on both halves: a reader \
               asks one and attaches the old way when the socket closes unanswered, and a head \
               older than it never sends or receives one, so there is nothing here to translate",
        translated: true,
    },
    Since {
        version: TODO_PRIORITY_SINCE,
        what: "`TodoEntry`'s `priority` and `raised_by`: how much a board row matters (0 urgent, \
               3 low, absent is the ordinary row) and the seat that raised it on a board that is \
               not its own. Additive on both halves and left out of the bytes when unset: a head \
               older than it never sees either key on a plain row, drops both on a row that carries \
               them, and draws the board in the order it drew it before; a daemon older than it \
               drops both and keeps the row - nothing here to translate",
        translated: true,
    },
    Since {
        version: OFFER_NOTICE_SINCE,
        what: "`NoticeKind::Offer` on a notice row: a head below it is sent the same words as the \
               harness's own `User` row, without the card",
        translated: true,
    },
    Since {
        version: ROOM_MARKS_SINCE,
        what: "`ServerFrame::RoomChatMarkMoved`: a pin or a reaction that moved on a line the \
               operator's room view draws. A head below it is sent no push (the pump drops it) \
               and reads a room's marks with the room's own `marks` request, so there is nothing \
               here to translate",
        translated: true,
    },
    Since {
        version: BLOB_MEDIA_SINCE,
        what: "a picture on a row named by blob id: `Media::blob` with an empty `data_ref`, a \
               prompt part's `data_ref` as `blob:<id>`, and `ToolResult::blobs`. An older head \
               draws a picture only from `data_ref`, so it is sent the bytes inline from this \
               box's store, up to 64 MiB; a picture not here is sent as its summary line",
        translated: true,
    },
    Since {
        version: SELECTION_SINCE,
        what: "`ClientFrame::GetSelection`, `ClientFrame::SetSelection` and `ServerFrame::Selection`: \
               the selection a session's heads share. New variants on both halves: a head below it \
               is sent no `Selection` (the pump drops it) and a head asks only a daemon at 96 or \
               past, so there is nothing to translate",
        translated: true,
    },
    Since {
        version: HEAD_VISIBILITY_SINCE,
        what: "`ClientFrame::HeadVisibility`: a head's own word about whether a person is looking \
               at it, which is what decides the queue a session's model requests join (R723). The \
               daemon sends NOTHING for it - the frame is head-to-daemon and a head older than it \
               never sends one, so there is nothing here to translate. A daemon below it fails the \
               frame and answers `Bye`, so a head sends it only to one at 95 or past; below, the \
               reading falls back to the head count, which is the rule every build up to this one \
               ran by",
        translated: true,
    },
    Since {
        version: CHAT_HEAD_SINCE,
        what: "no frame changed: 94 says this daemon's `peer::Role::of` admits the `chat` head kind, so a chat head's prompt is the operator's own row. R714 put the kind on the wire at 93 with no bump, and a daemon from before it reads `chat` as just another unknown kind - `Role::Peer` - and files the person's words under the head's identity and signs them with it. A head that types as a person asks nothing of a daemon below 94 and says why, so there is nothing here to translate",
        translated: true,
    },
    Since {
        version: QUEUE_READ_SINCE,
        what: "`ClientFrame::ListQueuedPrompts` and its answer `ServerFrame::QueuedPrompts`, and \
               `ClientFrame::WithdrawPrompt`: the session's prompt queue, read and emptied by name \
               for the head-api's queue routes. New variants fail to parse on either half, so the \
               bridge asks them only of a daemon at 93 or past and an older head never sends or \
               receives one, so there is nothing here to translate",
        translated: true,
    },
    Since {
        version: OPEN_SECRETS_SINCE,
        what: "`Snapshot::open_secrets`: the value asks open when the head attached - a `sudo` \
               password, an `ssh` passphrase, a `letibot-secret` by name - so a card raised before \
               the head arrived reaches its dock. Additive and `serde(default)`: an older head \
               ignores the field and draws no card, which is what it drew before, so there is \
               nothing here to translate",
        translated: true,
    },
    Since {
        version: RESEAT_AT_COMPACTION_SINCE,
        what: "`ClientFrame::ReseatSession`'s `at_compaction`: a head choosing to re-seat at the \
               next compaction rather than now. Additive and `serde(default)` on a frame the head \
               sends; an older daemon parses it as a re-seat now, and an older head never sends it",
        translated: true,
    },
    Since {
        version: DOOR_QUEUE_SINCE,
        what: "`SessionEvent::DoorQueue`: the door said how many requests it is holding for a slot, \
               so a wait on a self-hosted model reads as a queue rather than a hang. A whole \
               variant, and live-only like the wait row it enriches: a head older than it is sent \
               none and draws the wait as it drew it before, so there is nothing here to translate",
        translated: true,
    },
    Since {
        version: FIRST_BYTE_SINCE,
        what: "`SessionEvent::FirstByte`: the prompt is out on a door and nothing has come back, with \
               the model, the prompt's size, whether that door has been sent this session's prompt \
               before, which send of the ladder it is, and the silence it is given. A whole variant, \
               so a head older than it cannot parse the frame: it skips the frame and draws the \
               turn's own words, which is what it drew before the event existed, so there is \
               nothing here to translate",
        translated: true,
    },
    Since {
        version: MODE_CONFIRM_SEAT_SINCE,
        what: "`ClientFrame::ModeConfirm`'s `seat`: who is asking, so a daemon at or past it may put an \
               `allow-all` back on a session the operator had already confirmed it on, with no card. \
               Additive and `serde(default)` on a frame the head SENDS: a daemon older than it parses \
               the ask, drops the field and asks a person, which is what it always did, so there is \
               nothing here to translate - and it is `translated` rather than not, because a head \
               older than the daemon is still served either way",
        translated: true,
    },
    Since {
        version: MODE_WITHDRAW_SINCE,
        what: "`ClientFrame::ModeWithdraw`: an asker taking back the `allow-all` confirmation it asked for, \
               once it stops waiting; the ask is closed as `withdrawn`, a string an older head reads as \
               the decline it is not. Sent only to a daemon at or past it, since a daemon below fails \
               the frame and ends the connection, so there is nothing to translate for an older head",
        translated: true,
    },
    Since {
        version: OPERATOR_SHELL_INTERRUPT_SINCE,
        what: "`ClientFrame::InterruptShell`: a head's Esc on the operator's own `!` run. Sent only to a \
               daemon at or past it, since a daemon below fails the frame and ends the connection, so \
               there is nothing to translate for an older head",
        translated: true,
    },
    Since {
        version: FOLD_PROMPT_SIZE_SINCE,
        what: "`SessionEvent::CompactionProgress`'s `model_prompt`: the fold's prompt in the MODEL's \
               tokens and whether it was reported or scaled, additive and `serde(default)`, so a \
               head older than it parses the event and drops the field - the `tok` count it drew off \
               the ledger's figure, which is another tokenizer's number",
        translated: true,
    },
    Since {
        version: OPERATOR_SHELL_STARTED_SINCE,
        what: "`SessionEvent::OperatorShellStarted`: the daemon's word that the operator's own `!` \
               command is running, with the job a promote moves. A whole variant, so a head older \
               than it cannot parse the frame; it skips the frame and draws the line `queued`, the \
               way it drew it before",
        translated: true,
    },
    Since {
        version: COMPACTION_PREFILL_SINCE,
        what: "`SessionEvent::CompactionProgress`'s `progress`: the server's own prefill frame for \
               the half, additive and `serde(default)`, so a head older than it parses the event \
               and drops the field - the ledger total it divided by, and the bar it drew",
        translated: true,
    },
    Since {
        version: SUMMARY_TAIL_SINCE,
        what: "`SessionEvent::CompactionProgress`'s `tail`: the end of a summary turn's text, \
               additive and `serde(default)`, so a head older than it parses the event and drops \
               the field - the counter it had, and a view of nothing",
        translated: true,
    },
    Since {
        version: SEARCH_SINCE,
        what: "`ClientFrame::Search` and its answer `ServerFrame::Searched`: a head that predates \
               them never asks, so there is nothing to translate for it",
        translated: true,
    },
    Since {
        version: USAGE_POLL_SINCE,
        what: "`ClientFrame::PollUsage`, sent only to a daemon that echoed `usage_poll_v1`",
        translated: true,
    },
    Since {
        version: QUEUE_PROMPT_SINCE,
        what: "`ServerFrame::Features` (and the queue lane behind it)",
        translated: true,
    },
    Since {
        version: TODO_BY_PEER_SINCE,
        what: "the `Peer <handle>` todo author",
        translated: true,
    },
    Since {
        version: TURN_ENDED_SINCE,
        what: "`SessionEvent::TurnEnded`",
        translated: true,
    },
    Since {
        version: PARKED_SINCE,
        what: "`TurnState::Parked`",
        translated: true,
    },
    Since {
        version: SPEAKER_PEER_SINCE,
        what: "`Speaker::Peer` on a user row",
        translated: true,
    },
    Since {
        version: 66,
        what: "`Waiting::Limit` in a session's activity",
        translated: false,
    },
];

/// The oldest head this daemon serves: the newest change it does not translate. Below it a
/// snapshot would fail the head's decoder, so the attach is refused by name instead.
pub const OLDEST_HEAD: u32 = newest(SINCE, false);

/// What sets [`OLDEST_HEAD`], for the refusal below it.
pub(crate) fn floor_change() -> &'static str {
    SINCE
        .iter()
        .find(|c| !c.translated && c.version == OLDEST_HEAD)
        .map_or("", |c| c.what)
}

/// Heads at or past this need nothing from here.
const CURRENT_FROM: u32 = newest(SINCE, true);

const fn newest(table: &[Since], translated: bool) -> u32 {
    let mut i = 0;
    let mut at = 0;
    while i < table.len() {
        if table[i].translated == translated && table[i].version > at {
            at = table[i].version;
        }
        i += 1;
    }
    at
}

/// The snapshot as `head` can decode it.
pub(crate) fn snapshot_for(head: u32, mut s: Snapshot) -> Snapshot {
    if head >= CURRENT_FROM {
        return s;
    }
    for row in &mut s.items {
        if let Some(item) = &mut row.item {
            item_for(head, item);
        }
    }
    if head < PARKED_SINCE
        && let Some(turn) = &mut s.turn
        && let TurnState::Parked { model, .. } = &turn.state
    {
        // The park is terminal for the turn, which is what an interrupt that kept its text says.
        turn.state = TurnState::Interrupted {
            reason: format!("parked on a usage limit of {model}"),
            partial_kept: true,
        };
    }
    s
}

/// A page of rows as `head` can decode it: the same translation a snapshot's rows get.
pub(crate) fn rows_for(head: u32, rows: &mut [crate::view::SnapshotItem]) {
    if head >= CURRENT_FROM {
        return;
    }
    for item in rows.iter_mut().filter_map(|r| r.item.as_mut()) {
        item_for(head, item);
    }
}

pub(crate) fn todos_for(head: u32, todos: &mut [TodoEntry]) {
    if head >= TODO_BY_PEER_SINCE {
        return;
    }
    for t in todos {
        if let TodoBy::Peer(handle) = &t.by {
            t.by = TodoBy::Parent(format!("Parent peer {handle}"));
        }
    }
}

/// A notice whose kind a head below [`OFFER_NOTICE_SINCE`] refuses the whole frame for.
fn untold_notice(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::Notice {
            kind: NoticeKind::Offer | NoticeKind::Unknown,
            ..
        }
    )
}

fn item_for(head: u32, item: &mut TranscriptItem) {
    if head < OFFER_NOTICE_SINCE
        && untold_notice(item)
        && let TranscriptItem::Notice { text, .. } = item
    {
        *item = TranscriptItem::User {
            parts: vec![UserPart::Text {
                text: std::mem::take(text),
            }],
            speaker: Speaker::Agent,
        };
    }
    if head < BLOB_MEDIA_SINCE && letibot_transcript::blob::names_blob_bytes(item) {
        inline_blobs(item);
    }
    if head < SPEAKER_PEER_SINCE
        && let TranscriptItem::User { speaker, .. } = item
        && matches!(speaker, Speaker::Peer { .. })
    {
        // Never Operator: an older head would then draw a peer's words as the person's.
        *speaker = Speaker::Agent;
    }
}

/// A picture an older head can draw: its bytes, or the line that stands for it when they are not
/// on this box. Never a reference the head would decode as an empty picture.
fn inline_blobs(item: &mut TranscriptItem) {
    if letibot_transcript::blob::hydrate_item(item, OLD_HEAD_INLINE_MAX) == 0 {
        return;
    }
    match item {
        TranscriptItem::ToolResult { media, payload, .. } => {
            if let Some(m) = media.take_if(|m| m.data_ref.is_empty()) {
                payload.push_str(&format!("\n[{}]", m.summary()));
            }
        }
        TranscriptItem::User { parts, .. } => {
            for p in parts.iter_mut() {
                if let UserPart::Image {
                    media_type,
                    data_ref,
                }
                | UserPart::Document {
                    media_type,
                    data_ref,
                    ..
                } = p
                    && letibot_transcript::blob::data_ref_blob(data_ref).is_some()
                {
                    let text = format!("[{media_type} attachment, not on this box]");
                    *p = UserPart::Text { text };
                }
            }
        }
        _ => {}
    }
}

fn needs_rewrite(head: u32, event: &SessionEvent) -> bool {
    let peer_item = |i: &TranscriptItem| {
        matches!(
            i,
            TranscriptItem::User {
                speaker: Speaker::Peer { .. },
                ..
            }
        )
    };
    match event {
        SessionEvent::TranscriptAppended { item: Some(i), .. }
        | SessionEvent::TranscriptContent { item: i, .. } => {
            (head < SPEAKER_PEER_SINCE && peer_item(i))
                || (head < BLOB_MEDIA_SINCE && letibot_transcript::blob::names_blob_bytes(i))
                || (head < OFFER_NOTICE_SINCE && untold_notice(i))
        }
        SessionEvent::TodosUpdated { todos } => {
            head < TODO_BY_PEER_SINCE && todos.iter().any(|t| matches!(t.by, TodoBy::Peer(_)))
        }
        _ => false,
    }
}

/// One event as `head` can decode it, with no per-connection state: what a peek is sent.
pub(crate) fn event_for(head: u32, env: &Envelope) -> Cow<'_, Envelope> {
    if head >= CURRENT_FROM || !needs_rewrite(head, &env.event) {
        return Cow::Borrowed(env);
    }
    let mut out = env.clone();
    match &mut out.event {
        SessionEvent::TranscriptAppended { item: Some(i), .. }
        | SessionEvent::TranscriptContent { item: i, .. } => item_for(head, i),
        SessionEvent::TodosUpdated { todos } => todos_for(head, todos),
        _ => {}
    }
    Cow::Owned(out)
}

/// One connection's translation. Holds the last round that did not end its prompt, because the
/// ending an older head needs carries that round's numbers.
#[derive(Debug, Default)]
pub(crate) struct OlderHead {
    head: u32,
    open_round: Option<(String, FinishReason, Usage, Timings)>,
}

impl OlderHead {
    pub(crate) fn new(head_protocol: u32, snapshot: Option<&Snapshot>) -> Self {
        let mut me = OlderHead {
            head: head_protocol,
            open_round: None,
        };
        me.seed(snapshot);
        me
    }

    /// A snapshot replaces what this connection saw, so the open round is read off it again.
    pub(crate) fn seed(&mut self, snapshot: Option<&Snapshot>) {
        self.open_round = snapshot
            .and_then(|s| s.turn.as_ref())
            .and_then(|t| match &t.state {
                TurnState::Finished {
                    finish_reason,
                    usage,
                    timings,
                    ends_turn: false,
                } => Some((t.turn_id.clone(), finish_reason.clone(), *usage, *timings)),
                _ => None,
            });
    }

    /// The frame to send for `env`, or `None` to send nothing.
    pub(crate) fn translate<'a>(&mut self, env: &'a Envelope) -> Option<Cow<'a, Envelope>> {
        if self.head >= CURRENT_FROM {
            return Some(Cow::Borrowed(env));
        }
        let ended = self.ending(env)?;
        Some(match ended {
            Cow::Borrowed(e) => event_for(self.head, e),
            Cow::Owned(e) => Cow::Owned(event_for(self.head, &e).into_owned()),
        })
    }

    /// A head with no `TurnEnded` gets the prompt's end as the `TurnFinished` it reads.
    fn ending<'a>(&mut self, env: &'a Envelope) -> Option<Cow<'a, Envelope>> {
        if self.head >= TURN_ENDED_SINCE {
            return Some(Cow::Borrowed(env));
        }
        match &env.event {
            SessionEvent::TurnFinished {
                turn_id,
                finish_reason,
                usage,
                timings,
                ends_turn,
                ..
            } => {
                self.open_round = (!ends_turn)
                    .then(|| (turn_id.clone(), finish_reason.clone(), *usage, *timings));
                Some(Cow::Borrowed(env))
            }
            SessionEvent::TurnEnded { turn_id } => {
                let (id, finish_reason, usage, timings) =
                    self.open_round.take().filter(|(id, ..)| id == turn_id)?;
                // The last round's numbers keep the meter, and no cost: that round billed it.
                Some(Cow::Owned(Envelope {
                    event: SessionEvent::TurnFinished {
                        turn_id: id,
                        finish_reason,
                        usage: Usage {
                            cost_micros_usd: None,
                            ..usage
                        },
                        timings,
                        ends_turn: true,
                        prefix_check: None,
                        dialect_template_sha: String::new(),
                    },
                    ..env.clone()
                }))
            }
            _ => Some(Cow::Borrowed(env)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::testing::{turn_finished, turn_finished_round, turn_started};

    fn endings(head: &mut OlderHead, hub: &Hub) -> (usize, usize, Vec<Usage>) {
        let (mut rounds, mut turn_ended, mut ends) = (0, 0, Vec::new());
        for env in hub.retained() {
            let Some(out) = head.translate(&env) else {
                continue;
            };
            match &out.event {
                SessionEvent::TurnFinished {
                    ends_turn, usage, ..
                } => {
                    rounds += 1;
                    if *ends_turn {
                        ends.push(*usage);
                    }
                }
                SessionEvent::TurnEnded { .. } => turn_ended += 1,
                _ => {}
            }
        }
        (rounds, turn_ended, ends)
    }

    fn blob_row(id: &str, png: &[u8]) -> TranscriptItem {
        let mut m = letibot_transcript::media::Media::of("shot.png", png).unwrap();
        m.data_ref = String::new();
        m.blob = Some(id.to_string());
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "read shot.png".into(),
            edits: Vec::new(),
            origin: None,
            media: Some(m),
            blobs: Vec::new(),
            ran_ms: None,
            decision: None,
        }
    }

    /// A head older than the blob store draws only `data_ref`: it gets the bytes from the store, or
    /// the summary line when no store here holds them. A current head gets the reference.
    #[test]
    fn an_older_head_is_sent_a_blob_picture_inline_or_as_its_summary() {
        let png = letibot_transcript::testing::png(3, 2);
        let root = crate::testing::scratch("compat-blob");
        let id = letibot_blob::Store::open(&root)
            .put(&png, Default::default())
            .unwrap()
            .id;
        letibot_transcript::blob::register_root(&root);

        let mut old = blob_row(&id, &png);
        item_for(BLOB_MEDIA_SINCE - 1, &mut old);
        let TranscriptItem::ToolResult { media: Some(m), .. } = &old else {
            panic!("{old:?}");
        };
        assert_eq!(
            letibot_transcript::media::decode_base64(m.wire_base64()),
            png
        );

        let mut new = blob_row(&id, &png);
        item_for(BLOB_MEDIA_SINCE, &mut new);
        assert_eq!(new, blob_row(&id, &png));

        let mut gone = blob_row(&"e".repeat(64), &png);
        item_for(BLOB_MEDIA_SINCE - 1, &mut gone);
        let TranscriptItem::ToolResult { media, payload, .. } = &gone else {
            panic!("{gone:?}");
        };
        assert!(media.is_none());
        assert!(
            payload.ends_with("[image image/png 3×2 · 0 KiB]"),
            "{payload}"
        );

        let mut part = TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Image {
                media_type: "image/png".into(),
                data_ref: letibot_transcript::blob::data_ref_of(&"e".repeat(64)),
            }],
        };
        item_for(BLOB_MEDIA_SINCE - 1, &mut part);
        let TranscriptItem::User { parts, .. } = &part else {
            panic!()
        };
        assert!(matches!(&parts[0], UserPart::Text { .. }), "{parts:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_older_head_is_sent_an_offer_as_the_harness_s_line() {
        let offer = letibot_transcript::offer::Offered {
            offer: letibot_transcript::OfferKind::Skill,
            target: "x".into(),
            title: "skill offered: x (0.40)".into(),
            score: 0.4,
            body: "body".into(),
        }
        .row("[skill offer] `x`".into());
        let mut old = offer.clone();
        item_for(OFFER_NOTICE_SINCE - 1, &mut old);
        assert_eq!(
            old,
            TranscriptItem::User {
                parts: vec![UserPart::Text {
                    text: "[skill offer] `x`".into()
                }],
                speaker: Speaker::Agent,
            }
        );
        let mut unknown = TranscriptItem::Notice {
            kind: NoticeKind::Unknown,
            text: "[skill offer] `x`".into(),
            facts: None,
        };
        item_for(OFFER_NOTICE_SINCE - 1, &mut unknown);
        assert_eq!(unknown, old);
        let mut new = offer.clone();
        item_for(OFFER_NOTICE_SINCE, &mut new);
        assert_eq!(new, offer);
        assert!(needs_rewrite(
            OFFER_NOTICE_SINCE - 1,
            &SessionEvent::TranscriptContent {
                item_id: "o1".into(),
                item: Box::new(offer),
            }
        ));
    }

    /// The events an older head is sent live carry the same translation as its snapshot.
    #[test]
    fn an_older_head_is_sent_a_peer_row_and_a_peer_todo_it_can_decode() {
        use crate::event::TodoStatus;
        use letibot_transcript::UserPart;
        let hub = Hub::new("s-compat-peer");
        hub.publish(SessionEvent::TranscriptContent {
            item_id: "p1".into(),
            item: Box::new(TranscriptItem::User {
                parts: vec![UserPart::Text { text: "hi".into() }],
                speaker: Speaker::Peer {
                    from: "cc@x".into(),
                },
            }),
        });
        hub.publish(SessionEvent::TodosUpdated {
            todos: vec![TodoEntry {
                content: "t".into(),
                status: TodoStatus::Pending,
                by: TodoBy::Peer("cc@x".into()),
                when: None,
                needs: Vec::new(),
                priority: None,
                raised_by: None,
            }],
        });
        let sent = |head: u32| -> Vec<SessionEvent> {
            let mut older = OlderHead::new(head, None);
            hub.retained()
                .iter()
                .filter_map(|e| older.translate(e).map(|c| c.into_owned().event))
                .collect()
        };
        let old = sent(SPEAKER_PEER_SINCE - 1);
        assert!(old.iter().all(|e| !needs_rewrite(0, e)), "{old:?}");
        assert!(old.iter().any(|e| matches!(e,
            SessionEvent::TranscriptContent { item, .. }
                if matches!(**item, TranscriptItem::User { speaker: Speaker::Agent, .. }))));
        let now = sent(crate::protocol::PROTOCOL_VERSION);
        assert!(
            now.iter().all(|e| needs_rewrite(0, e)),
            "a current head is sent them as they are"
        );
    }

    #[test]
    fn the_floor_is_the_newest_change_with_no_translation() {
        assert_eq!(OLDEST_HEAD, 66);
        assert!(floor_change().contains("Waiting::Limit"));
        assert!(
            SINCE
                .iter()
                .all(|c| c.version <= crate::protocol::PROTOCOL_VERSION)
        );
    }

    /// The common path: the last round says `ends_turn`, and an older head is sent no `TurnEnded`.
    #[test]
    fn an_older_head_ends_the_turn_on_the_last_round_and_never_sees_turn_ended() {
        let hub = Hub::new("s-compat");
        hub.publish(turn_started("t1"));
        hub.publish(turn_finished_round("t1"));
        hub.publish(turn_started("t2"));
        hub.publish(turn_finished("t2"));
        let mut older = OlderHead::new(TURN_ENDED_SINCE - 1, None);
        let (rounds, turn_ended, ends) = endings(&mut older, &hub);
        assert_eq!((rounds, turn_ended, ends.len()), (2, 0, 1));
        let mut newer = OlderHead::new(TURN_ENDED_SINCE, None);
        assert_eq!(endings(&mut newer, &hub).1, 1, "a newer head is sent it");
    }

    /// A loop that returned between rounds ends with `TurnEnded` alone; an older head gets the
    /// ending it reads, with the last round's tokens and no second cost.
    #[test]
    fn an_older_head_still_ends_a_prompt_left_between_rounds() {
        let hub = Hub::new("s-compat-left");
        hub.publish(turn_started("t1"));
        let mut round = turn_finished_round("t1");
        if let SessionEvent::TurnFinished { usage, .. } = &mut round {
            usage.prompt_tokens = 1234;
            usage.cost_micros_usd = Some(5);
        }
        hub.publish(round);
        assert!(hub.end_the_prompt());
        let mut older = OlderHead::new(TURN_ENDED_SINCE - 1, None);
        let (rounds, turn_ended, ends) = endings(&mut older, &hub);
        assert_eq!((rounds, turn_ended), (2, 0));
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].prompt_tokens, 1234);
        assert_eq!(ends[0].cost_micros_usd, None);
    }

    /// A head that attached after the round reads the open round off its snapshot.
    #[test]
    fn an_older_head_that_attached_between_rounds_is_ended_from_its_snapshot() {
        let hub = Hub::new("s-compat-late");
        hub.publish(turn_started("t1"));
        hub.publish(turn_finished_round("t1"));
        let a = hub.attach("tui", "old", Default::default(), u64::MAX);
        let mut older = OlderHead::new(TURN_ENDED_SINCE - 1, a.snapshot.as_ref());
        let before = hub.retained().len();
        hub.end_the_prompt();
        let ended = hub.retained()[before..]
            .iter()
            .filter_map(|e| older.translate(e))
            .filter(|e| {
                matches!(
                    e.event,
                    SessionEvent::TurnFinished {
                        ends_turn: true,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(ended, 1);
    }
}
