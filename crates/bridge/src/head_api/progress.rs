//! What a running turn is doing right now: the `progress` row of `GET /v1/sessions/{model}/status`.
//!
//! A chat's completion stream carries text, reasoning, finished tool fences, notices and cards, and
//! nothing at all while the turn is queued behind another prompt, waits for a model seat, sits in a
//! prefill or runs a tool. This is the one row that names each of those waits, folded from the
//! events every head already receives - the same events the TUI's status row reads, under the same
//! rules: a running call owns the row over a generating round, a prefill frame that still moves
//! owns it over the door's own queue, and the round's first streamed byte ends the prefill (R523).
//! Nothing here is measured: every number is the daemon's, and a phase the wire cannot prove is
//! not answered.
//!
//! Two heads feed one [`Fold`] per session - the watch and every completion following the turn -
//! so the fold keeps the seq of the last event it took and ignores one it has already seen. With
//! no head on the session, a status read answers from the snapshot its own attach brought back
//! ([`Fold::from_snapshot`]): the same phases, minus what only the events carry, a phase's start
//! among them. A completion whose own prompt waits in the session's queue claims the row for it
//! meanwhile ([`Queued`]), since no event says that wait.
//!
//! ```text
//! TurnStarted ─▶ prefill ─FirstByte─▶ prefill · DoorQueue n>0 ─▶ seat · PromptProgress ─▶ prefill{…}
//!      │                                                                              │ Delta / TokensGenerated
//!      └ Warning model_seat_wait ─▶ seat ─FirstByte─▶ …                                ▼
//!                                                        thinking ◀─▶ writing ─TurnFinished{calls}─▶ tool ─▶ …
//! ```

use letibot_sessionlog::event::{PromptProgress, SessionEvent};
use letibot_sessionlog::view::{CallState, Snapshot};
use letibot_transcript::TranscriptItem;
use letibot_transcript::tool_labels::tool_label;
use serde_json::{Value, json};

/// The one thing the turn is doing, in the six words a chat's wait line draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// The chat's own prompt waits behind the prompts ahead of it and the running turn.
    Queued,
    /// A round waits for a seat on a full model server: the daemon's `model_seat_wait`, or the
    /// door saying it holds the request for a slot ([`SessionEvent::DoorQueue`]).
    Seat,
    /// The prompt is at the door and no byte of the answer exists yet.
    Prefill,
    /// Reasoning is streaming.
    Thinking,
    /// A call the model proposed is running.
    Tool,
    /// The answer's text, or a call's markup, is streaming.
    Writing,
}

impl Phase {
    /// The word the wire carries.
    pub fn word(&self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Seat => "seat",
            Phase::Prefill => "prefill",
            Phase::Thinking => "thinking",
            Phase::Tool => "tool",
            Phase::Writing => "writing",
        }
    }
}

/// The warning code a seat wait is said by, once per wait, with the door's numbers in its detail.
pub const SEAT_WAIT: &str = "model_seat_wait";

/// One call the model proposed that is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTool {
    pub call_id: String,
    pub name: String,
    /// The log's `ts` of its `ToolStarted`.
    pub started_ms: u64,
}

/// An event's `ts` as a phase's start: an event that carried no time gives none.
fn stamp(ts: u64) -> Option<u64> {
    (ts != 0).then_some(ts)
}

/// The door's wait for a round's first byte (R514): what the door last said about its own queue,
/// and the last prefill frame. One per SEND, so a retry starts it over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DoorWait {
    /// The phase the wait reads as, and when it became that one.
    phase: Phase,
    since_ms: Option<u64>,
    /// How many requests the door says it is holding for a slot; `None` when it said none.
    queue: Option<u64>,
    /// The door's estimate of what is left before the first token, carried by the place it said.
    eta_ms: Option<u64>,
    frame: Option<PromptProgress>,
}

impl DoorWait {
    fn new(since_ms: Option<u64>) -> DoorWait {
        DoorWait {
            phase: Phase::Prefill,
            since_ms,
            queue: None,
            eta_ms: None,
            frame: None,
        }
    }

    /// Read the phase again after the queue or the frame changed, and stamp it if it moved. A
    /// frame that still moves is the prefill; a door holding requests is a seat wait, which is
    /// what a full server's queue is; otherwise the first byte is awaited.
    fn settle(&mut self, ts: u64) {
        let moving = self
            .frame
            .is_some_and(|f| f.total > 0 && f.processed < f.total);
        let phase = if self.queue.is_some() && !moving {
            Phase::Seat
        } else {
            Phase::Prefill
        };
        if phase != self.phase {
            self.phase = phase;
            self.since_ms = stamp(ts);
        }
    }
}

/// The row as a status read answers it: the phase, when it began, and the one fact each phase
/// carries besides - `ahead` for `queued`, the frame for `prefill`, the call for `tool`, the
/// door's estimate for `seat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    /// Unix ms at which the phase began: the `ts` of the event that set it. `None` when that is
    /// not known, and never the turn's start in its place.
    pub since_ms: Option<u64>,
    /// `queued`: the prompts ahead of this one, the running turn counted.
    pub ahead: Option<u64>,
    /// `prefill`: the door's latest frame, as it came.
    pub prefill: Option<PromptProgress>,
    /// `tool`: the running call, by name and by the word the tool fence spells it.
    pub tool: Option<(String, String)>,
    /// `seat`: the door's own estimate of what is left before the first token, in ms. Additive:
    /// a client that does not know the key reads a seat wait exactly as it always did.
    pub eta_ms: Option<u64>,
}

impl Progress {
    /// The row's JSON. The detail keys are present in their phase and left out elsewhere,
    /// so a client reads `phase` first and nothing else twice; `since_ms` is left out when the
    /// phase's start is not known.
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "phase": self.phase.word() });
        if let Some(since) = self.since_ms {
            v["since_ms"] = json!(since);
        }
        if let Some(ahead) = self.ahead {
            v["ahead"] = json!(ahead);
        }
        if let Some(eta_ms) = self.eta_ms {
            v["eta_ms"] = json!(eta_ms);
        }
        if let Some(frame) = self.prefill {
            v["prefill"] = serde_json::to_value(frame).unwrap_or(Value::Null);
        }
        if let Some((name, label)) = &self.tool {
            v["tool"] = json!({ "name": name, "label": label });
        }
        v
    }

    fn tool(call: &RunningTool) -> Progress {
        Progress {
            phase: Phase::Tool,
            since_ms: stamp(call.started_ms),
            ahead: None,
            prefill: None,
            eta_ms: None,
            tool: Some((
                call.name.clone(),
                tool_label(&call.name).unwrap_or_else(|| call.name.clone()),
            )),
        }
    }
}

/// One session's turn, folded from its events. `Default` is no turn: nothing is answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fold {
    /// The turn in flight, by the daemon's id; `None` between turns. Every ROUND of a turn has
    /// its own id (`TurnEngine::next_turn_id`), so the id changes under a turn that is still
    /// running, and [`Fold::same_turn`] is how two readings are compared.
    turn_id: Option<String>,
    /// The whole turn's start, as every round's `TurnStarted` carries it: one number for every
    /// round of one turn, and the other half of [`Fold::same_turn`].
    began_ms: Option<u64>,
    /// The last event folded, so a second head seeing it again changes nothing.
    seq: u64,
    door: Option<DoorWait>,
    /// The phase outside the door's wait, and when it began, if that is known.
    at: Option<(Phase, Option<u64>)>,
    /// The calls still running, in the order they started: the newest is the one that blocks.
    running: Vec<RunningTool>,
    /// The round's first byte arrived (R523): a delta on any channel, or a counter that moved.
    round_saw_byte: bool,
    /// … and it was a delta, which named a channel.
    round_saw_delta: bool,
}

/// A completion of this server's own whose prompt has not started its turn: the one wait no
/// event says, since the daemon publishes nothing between taking a prompt and opening its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    /// The prompt's `client_request_id`, which is its id in the queue.
    pub id: String,
    /// When the prompt joined the queue.
    pub since_ms: u64,
    /// The prompts ahead of it, the running turn counted.
    pub ahead: u64,
}

/// What the server holds for one session: the fold, the queued completion claiming the row, and
/// when the fold last took an event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Held {
    pub fold: Fold,
    pub queued: Option<Queued>,
    /// The server's clock when an event was last folded: how a read tells a folding head from
    /// one that may be stuck ([`Fed::Late`]).
    pub fed_ms: u64,
}

/// How long since a head of this server folded an event makes that head suspect: a status read
/// takes a snapshot over a stalled head's head past this. A quiet turn folds nothing for as long
/// as a call runs, and a snapshot from such a turn is never newer than the fold, so the bound
/// only ever fires on a head that is missing events.
pub const FED_STALE_MS: u64 = 5_000;

/// How a session's fold is being fed, as a status read finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    /// No head of this server is on the session: a snapshot is the whole reading.
    Nobody,
    /// A head is on it and has folded nothing for [`FED_STALE_MS`]: it may be stuck.
    Late,
    /// A head is on it and folding.
    Live,
}

impl Held {
    /// The row a status read answers: the chat's own queued prompt outranks the running turn's
    /// phase, because that turn is not what the chat is waiting for.
    pub fn current(&self) -> Option<Progress> {
        if let Some(q) = &self.queued {
            return Some(Progress {
                phase: Phase::Queued,
                since_ms: stamp(q.since_ms),
                ahead: Some(q.ahead),
                prefill: None,
                eta_ms: None,
                tool: None,
            });
        }
        self.fold.current()
    }
}

impl Fold {
    /// The turn in flight, by the daemon's id; `None` between turns.
    pub fn turn_id(&self) -> Option<&str> {
        self.turn_id.as_deref()
    }

    /// Whether two readings are of one turn: the same round's id, or - since a round has its own
    /// id - the same whole-turn start. Two readings of no turn are the same.
    pub fn same_turn(&self, other: &Fold) -> bool {
        self.turn_id == other.turn_id
            || (self.turn_id.is_some()
                && other.turn_id.is_some()
                && self.began_ms.is_some()
                && self.began_ms == other.began_ms)
    }

    /// Fold one event. `seq` is the envelope's; `0` is an event with no seq, always taken.
    pub fn apply(&mut self, seq: u64, ts: u64, event: &SessionEvent) {
        if seq != 0 && seq <= self.seq {
            return;
        }
        self.seq = seq;
        match event {
            SessionEvent::TurnStarted {
                turn_id, began_ms, ..
            } => {
                // A round opens and its prompt goes to the model: nothing has come back yet.
                self.turn_id = Some(turn_id.clone());
                self.began_ms = began_ms.or(self.began_ms);
                self.door = None;
                self.running.clear();
                self.round_saw_byte = false;
                self.round_saw_delta = false;
                self.at = Some((Phase::Prefill, stamp(ts)));
            }
            // R711: the round is not sent while every seat on the door works. Said once per wait;
            // what ends it is the send (`FirstByte`) or the turn's own ending.
            SessionEvent::Warning { code, .. } if code == SEAT_WAIT && self.turn_id.is_some() => {
                self.door = None;
                self.at = Some((Phase::Seat, stamp(ts)));
            }
            // One per SEND: a fresh send knows nothing about the line in front of it, and a
            // retry's frames start over.
            SessionEvent::FirstByte { .. } => {
                self.door = Some(DoorWait::new(stamp(ts)));
            }
            SessionEvent::DoorQueue { queued, place, .. } => {
                if let Some(d) = self.door.as_mut() {
                    d.queue = (*queued > 0).then_some(*queued);
                    // The estimate rides on the door's own place: what it said on the queued
                    // comment, or what its `GET /sched/eta` answered for this request. A place
                    // restated without a number keeps the one we have, rather than blinking.
                    d.eta_ms = match place.as_ref() {
                        Some(letibot_sessionlog::DoorPlace::Queued {
                            eta_ms: Some(ms),
                            ..
                        }) => Some(*ms),
                        Some(letibot_sessionlog::DoorPlace::Queued { .. }) => d.eta_ms,
                        // Restoring or seated: there is no wait left to estimate.
                        _ => None,
                    };
                    d.settle(ts);
                }
            }
            SessionEvent::PromptProgress { progress, .. } => {
                // R523: a frame after the round's first byte is not the prefill, whatever it says.
                if self.round_saw_byte {
                    return;
                }
                // A frame with no send seen: a prefill already on the row keeps its clock.
                let since = match self.at {
                    Some((Phase::Prefill, since)) => since,
                    _ => stamp(ts),
                };
                let d = self.door.get_or_insert(DoorWait::new(since));
                d.frame = Some(*progress);
                d.settle(ts);
            }
            SessionEvent::TokensGenerated { .. } => {
                // The counter moves once the door produces (R523's door), so the wait is over
                // whatever the head saw of it. Before any delta names a channel the best word is
                // thinking: the frames that decode only a marker come first on a reasoning door,
                // and the first delta corrects this within a frame.
                if !self.round_saw_byte {
                    self.round_saw_byte = true;
                    self.door = None;
                    if matches!(self.at, Some((Phase::Prefill | Phase::Seat, _))) {
                        self.at = Some((Phase::Thinking, stamp(ts)));
                    }
                }
            }
            SessionEvent::Delta { target, .. } => {
                use letibot_sessionlog::event::DeltaTarget;
                self.round_saw_byte = true;
                self.round_saw_delta = true;
                self.door = None;
                let phase = match target {
                    DeltaTarget::Reasoning => Phase::Thinking,
                    DeltaTarget::Text | DeltaTarget::ToolCall => Phase::Writing,
                };
                self.set(phase, ts);
            }
            SessionEvent::ToolStarted { call_id, name, .. } => {
                self.running.retain(|c| c.call_id != *call_id);
                self.running.push(RunningTool {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    started_ms: ts,
                });
            }
            SessionEvent::ToolFinished { call_id, .. } => {
                self.running.retain(|c| c.call_id != *call_id);
                // The last call landing is the next round going out - unless the turn ends here,
                // which is its own event.
                if self.running.is_empty() {
                    self.door = None;
                    self.at = Some((Phase::Prefill, stamp(ts)));
                }
            }
            SessionEvent::TurnFinished { ends_turn, .. } if *ends_turn => self.reset(),
            SessionEvent::TurnEnded { .. }
            | SessionEvent::TurnInterrupted { .. }
            | SessionEvent::TurnFailed { .. } => self.reset(),
            // A door that streams nothing lands its channels as rows at the round's end: the
            // same two phases, read off the row, and only while no delta said one.
            SessionEvent::TranscriptAppended {
                item: Some(item), ..
            }
            | SessionEvent::TranscriptContent { item, .. }
                if !self.round_saw_delta =>
            {
                match item.as_ref() {
                    TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => {
                        self.set(Phase::Writing, ts)
                    }
                    TranscriptItem::Reasoning { text, .. } if !text.is_empty() => {
                        self.set(Phase::Thinking, ts)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The phase, stamped when it changed and only then: a second delta of the same channel does
    /// not restart the clock.
    fn set(&mut self, phase: Phase, ts: u64) {
        if self.at.map(|(p, _)| p) != Some(phase) {
            self.at = Some((phase, stamp(ts)));
        }
    }

    fn reset(&mut self) {
        self.turn_id = None;
        self.began_ms = None;
        self.door = None;
        self.at = None;
        self.running.clear();
        self.round_saw_byte = false;
        self.round_saw_delta = false;
    }

    /// The row, or `None` between turns. The calls outrank the round (the round is over while
    /// they run), then the door's wait, then the phase the deltas named.
    pub fn current(&self) -> Option<Progress> {
        self.turn_id.as_ref()?;
        if let Some(call) = self.running.last() {
            return Some(Progress::tool(call));
        }
        if let Some(d) = &self.door {
            return Some(Progress {
                phase: d.phase,
                since_ms: d.since_ms,
                ahead: None,
                prefill: d.frame.filter(|_| d.phase == Phase::Prefill),
                eta_ms: d.eta_ms.filter(|_| d.phase == Phase::Seat),
                tool: None,
            });
        }
        let (phase, since_ms) = self.at?;
        Some(Progress {
            phase,
            since_ms,
            ahead: None,
            prefill: None,
            eta_ms: None,
            tool: None,
        })
    }

    /// What a snapshot says, for a head that attached into the middle of a turn: the same
    /// reading the live fold would have arrived at, minus what only the events carry - which
    /// channel streamed last, whether the door is holding the request, when a prefill or a
    /// channel began - so the phases are conservative. Only a running call and a seat wait have
    /// a start; the turn's own never stands in, since a turn can be hours older than its phase.
    pub fn from_snapshot(s: &Snapshot) -> Fold {
        let mut fold = Fold {
            seq: s.seq,
            ..Fold::default()
        };
        let Some(t) = s.turn.as_ref().filter(|_| super::turn_in_flight(s)) else {
            return fold;
        };
        fold.turn_id = Some(t.turn_id.clone());
        fold.began_ms = t.began_ms;
        if let Some(c) = t
            .calls
            .iter()
            .rev()
            .find(|c| matches!(c.state, CallState::Running))
        {
            fold.running.push(RunningTool {
                call_id: c.call_id.clone(),
                name: c.name.clone(),
                started_ms: c.started_ts,
            });
            return fold;
        }
        let streamed = !t.text.is_empty() || !t.reasoning.is_empty() || !t.raw_calls.is_empty();
        if streamed {
            fold.round_saw_byte = true;
            fold.round_saw_delta = true;
            fold.at = Some(if t.text.is_empty() && t.raw_calls.is_empty() {
                (Phase::Thinking, None)
            } else {
                (Phase::Writing, None)
            });
            return fold;
        }
        // Nothing has come back. The seat wait is said before the send and has no ending of its
        // own, so the newest one still stands unless something proved the send: a frame, or a row
        // that landed after it, which is a later round's.
        let landed = s.items.iter().map(|i| i.ts).max().unwrap_or(0);
        let after = landed.max(t.began_ms.unwrap_or(0));
        if t.progress.is_none()
            && let Some(seat) = s
                .warnings
                .iter()
                .rev()
                .find(|w| w.code == SEAT_WAIT && w.ts >= after)
        {
            fold.at = Some((Phase::Seat, stamp(seat.ts)));
            return fold;
        }
        fold.door = Some(DoorWait {
            frame: t.progress,
            ..DoorWait::new(None)
        });
        fold
    }

    /// Read a snapshot against this fold, by how the fold is being fed ([`Fed`]). A snapshot from
    /// before the fold's last event says nothing the fold has not seen. Otherwise the snapshot
    /// wins with no head on the session, wins over a head that has folded nothing for a while,
    /// and - at the fold's own seq, the same instant - wins when it names another turn: however
    /// the daemon ids a turn's rounds ([`Fold::same_turn`]). A folding head is otherwise newer
    /// than any snapshot of its turn within a moment, and keeps what only its events could tell.
    pub fn seed(&mut self, s: &Snapshot, fed: Fed) {
        let newer = match fed {
            Fed::Nobody => s.seq >= self.seq,
            Fed::Late => s.seq > self.seq,
            Fed::Live => false,
        };
        if newer || (s.seq == self.seq && !self.same_turn(&Fold::from_snapshot(s))) {
            *self = Fold::from_snapshot(s);
        }
    }

    /// Read another fold's snapshot the same way: the one a head attached with, for the server's
    /// held row.
    pub fn adopt(&mut self, other: &Fold, fed: Fed) {
        let newer = match fed {
            Fed::Nobody => other.seq >= self.seq,
            Fed::Late => other.seq > self.seq,
            Fed::Live => false,
        };
        if newer || (other.seq == self.seq && !self.same_turn(other)) {
            *self = other.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::event::{DeltaTarget, FinishReason, Timings, Usage};
    use letibot_sessionlog::testing;
    use letibot_sessionlog::view::{TurnState, TurnView};
    use letibot_transcript::{ReasoningField, ToolOutcome};

    fn frame(processed: u64) -> PromptProgress {
        PromptProgress {
            total: 100,
            cache: 0,
            processed,
            time_ms: 500,
            estimated: false,
        }
    }

    fn delta(target: DeltaTarget, text: &str) -> SessionEvent {
        SessionEvent::Delta {
            turn_id: "t1".into(),
            target,
            text: text.into(),
        }
    }

    fn first_byte() -> SessionEvent {
        SessionEvent::FirstByte {
            model: "m/m".into(),
            host: "h".into(),
            tokens: 10,
            cold: true,
            attempt: 1,
            of: 1,
            deadline_ms: None,
        }
    }

    fn door_queue(queued: u64) -> SessionEvent {
        SessionEvent::DoorQueue {
            host: "h".into(),
            queued,
            place: None,
        }
    }

    fn progress_frame(progress: PromptProgress) -> SessionEvent {
        SessionEvent::PromptProgress {
            turn_id: "t1".into(),
            progress,
        }
    }

    fn seat_wait() -> SessionEvent {
        SessionEvent::warning(SEAT_WAIT, "waiting for a seat on `mia` (4/4 busy)")
    }

    fn tool_started(call_id: &str, name: &str) -> SessionEvent {
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: call_id.into(),
            name: name.into(),
            access: "exec".into(),
            holds: None,
        }
    }

    fn tool_finished(call_id: &str) -> SessionEvent {
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: call_id.into(),
            outcome: ToolOutcome::Ok,
            payload_digest: "d".into(),
            inline_bytes: 1,
            full_bytes: 1,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        }
    }

    fn round_finished(ends_turn: bool) -> SessionEvent {
        SessionEvent::TurnFinished {
            turn_id: "t1".into(),
            finish_reason: FinishReason::Eos,
            usage: Usage::default(),
            timings: Timings::default(),
            ends_turn,
            prefix_check: None,
            dialect_template_sha: String::new(),
        }
    }

    /// A fold driven by hand: every event ten ms after the last, on a seq of its own.
    struct Drive {
        fold: Fold,
        seq: u64,
        ts: u64,
    }

    impl Drive {
        fn new() -> Drive {
            Drive {
                fold: Fold::default(),
                seq: 0,
                ts: 1_000,
            }
        }

        fn say(&mut self, event: SessionEvent) -> &mut Drive {
            self.seq += 1;
            self.ts += 10;
            self.fold.apply(self.seq, self.ts, &event);
            self
        }

        /// The event the fold just took, as a second head hands it again.
        fn again(&mut self, event: &SessionEvent) -> &mut Drive {
            self.fold.apply(self.seq, self.ts, event);
            self
        }

        /// The phase and its start; every event here carries a time, so a start is always known.
        fn phase(&self) -> Option<(Phase, u64)> {
            self.fold
                .current()
                .map(|p| (p.phase, p.since_ms.expect("a live phase has a start")))
        }
    }

    #[test]
    fn an_idle_session_answers_nothing() {
        assert_eq!(Fold::default().current(), None);
        assert_eq!(Held::default().current(), None);
    }

    /// A round opens, the door is sent, a frame that moves is the prefill, and the first delta
    /// ends it on the channel it named - R523, with a late frame that changes nothing.
    #[test]
    fn a_round_opens_prefills_and_then_streams() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"));
        assert_eq!(d.phase(), Some((Phase::Prefill, 1_010)));
        assert_eq!(d.fold.current().unwrap().prefill, None, "no frame yet");

        d.say(first_byte()).say(progress_frame(frame(30)));
        let p = d.fold.current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Prefill, Some(1_020)));
        assert_eq!(p.prefill, Some(frame(30)));

        d.say(delta(DeltaTarget::Reasoning, "hmm"));
        assert_eq!(d.phase(), Some((Phase::Thinking, 1_040)));
        assert_eq!(d.fold.current().unwrap().prefill, None);

        // A late frame is not the prefill any more, and a second reasoning delta keeps the clock.
        d.say(progress_frame(frame(97)))
            .say(delta(DeltaTarget::Reasoning, " more"));
        assert_eq!(d.phase(), Some((Phase::Thinking, 1_040)));

        d.say(delta(DeltaTarget::Text, "answer"));
        assert_eq!(d.phase(), Some((Phase::Writing, 1_070)));
        assert_eq!(
            d.fold.current().unwrap().to_json(),
            json!({ "phase": "writing", "since_ms": 1_070 })
        );
    }

    /// The prefill row carries the frame as it came, `estimated` included, and nothing else.
    #[test]
    fn the_prefill_row_is_the_frame_as_it_came() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"))
            .say(first_byte())
            .say(testing::progress_estimated("t1", 436, 6_200));
        let v = d.fold.current().unwrap().to_json();
        assert_eq!(v["phase"], "prefill");
        assert_eq!(v["prefill"]["estimated"], true);
        assert_eq!(v["prefill"]["total"], 1000);
        assert!(v["prefill"]["time_ms"].is_u64());
        assert!(v.get("ahead").is_none() && v.get("tool").is_none(), "{v}");
    }

    /// A seat wait is said once, before the send; the send ends it, and a door that then says it
    /// holds the request is a seat wait again until a frame moves or the queue clears.
    #[test]
    fn a_seat_wait_stands_until_the_send_and_the_doors_queue_is_one_too() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"));
        d.say(seat_wait());
        assert_eq!(d.phase(), Some((Phase::Seat, 1_020)));
        assert_eq!(
            d.fold.current().unwrap().to_json(),
            json!({ "phase": "seat", "since_ms": 1_020 })
        );

        d.say(first_byte());
        assert_eq!(
            d.phase(),
            Some((Phase::Prefill, 1_030)),
            "the seat freed and the round went out"
        );

        d.say(door_queue(3));
        assert_eq!(
            d.phase(),
            Some((Phase::Seat, 1_040)),
            "the router holds the request for a slot"
        );

        // A frame that moves outranks the queue; one that is done does not; `0` clears it.
        d.say(progress_frame(frame(40)));
        // Each is a phase of its own, clocked from the event that began it.
        assert_eq!(d.phase(), Some((Phase::Prefill, 1_050)));
        assert_eq!(d.fold.current().unwrap().prefill, Some(frame(40)));
        d.say(progress_frame(frame(100)));
        assert_eq!(d.phase(), Some((Phase::Seat, 1_060)));
        assert_eq!(d.fold.current().unwrap().prefill, None);
        d.say(door_queue(0));
        assert_eq!(d.phase(), Some((Phase::Prefill, 1_070)));
        assert_eq!(
            d.fold.current().unwrap().prefill,
            Some(frame(100)),
            "the last frame is kept, not invented away"
        );
    }

    /// A counter that moves before any delta is the round's first byte too (R523): the wait row
    /// comes down, with or without a send the head saw, and the first delta names the channel.
    #[test]
    fn a_moving_counter_ends_the_wait_and_the_first_delta_names_the_channel() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1")).say(first_byte());
        d.say(testing::tokens_generated("t1", 1));
        assert_eq!(d.phase(), Some((Phase::Thinking, 1_030)));
        d.say(delta(DeltaTarget::Text, "hi"));
        assert_eq!(d.phase(), Some((Phase::Writing, 1_040)));

        let mut late = Drive::new();
        late.say(testing::turn_started("t1"));
        late.say(testing::tokens_generated("t1", 1));
        assert_eq!(
            late.phase(),
            Some((Phase::Thinking, 1_020)),
            "no send was seen"
        );
    }

    /// The calls of a round own the row from `ToolStarted` to their last `ToolFinished`; with
    /// several running it is the newest, as the TUI's row picks it, and the label is the word
    /// the tool fence spells.
    #[test]
    fn a_running_call_owns_the_row_until_the_last_one_lands() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"))
            .say(delta(DeltaTarget::ToolCall, "{\"command\""))
            .say(round_finished(false));
        assert_eq!(d.phase(), Some((Phase::Writing, 1_020)));

        d.say(tool_started("c1", "bash"));
        assert_eq!(
            d.fold.current().unwrap().to_json(),
            json!({ "phase": "tool", "since_ms": 1_040,
                    "tool": { "name": "bash", "label": "Bash" } })
        );
        d.say(tool_started("c2", "read"));
        assert_eq!(d.fold.current().unwrap().tool.unwrap().0, "read");
        d.say(tool_finished("c2"));
        assert_eq!(d.fold.current().unwrap().tool.unwrap().0, "bash");
        assert_eq!(
            d.fold.current().unwrap().since_ms,
            Some(1_040),
            "the call that is left began then"
        );

        d.say(tool_finished("c1"));
        assert_eq!(
            d.phase(),
            Some((Phase::Prefill, 1_070)),
            "the next round goes out"
        );
    }

    /// A label is the fence's own word - the tables', else the id humanized - and an id that is
    /// its own word is left as it is.
    #[test]
    fn a_tool_label_is_the_fences_word() {
        let label = |name: &str| {
            let mut d = Drive::new();
            d.say(testing::turn_started("t1"))
                .say(tool_started("c1", name));
            d.fold.current().unwrap().tool.unwrap().1
        };
        assert_eq!(label("web_fetch"), "Read web page");
        assert_eq!(label("mcp__weather__lookup"), "Lookup");
        assert_eq!(label("Bash"), "Bash");
    }

    /// The turn's endings take the row down, whichever of the four arrives.
    #[test]
    fn every_ending_takes_the_row_down() {
        let endings = [
            SessionEvent::TurnEnded {
                turn_id: "t1".into(),
            },
            SessionEvent::TurnInterrupted {
                turn_id: "t1".into(),
                reason: "stopped".into(),
                partial_kept: true,
                park: None,
            },
            SessionEvent::TurnFailed {
                turn_id: "t1".into(),
                error: "boom".into(),
                partial_kept: false,
            },
            round_finished(true),
        ];
        for ending in endings {
            let mut d = Drive::new();
            d.say(testing::turn_started("t1"))
                .say(delta(DeltaTarget::Text, "x"));
            d.say(ending.clone());
            assert_eq!(d.phase(), None, "{ending:?}");
            // And a later turn's round opens cleanly.
            d.say(testing::turn_started("t2"));
            assert_eq!(d.phase(), Some((Phase::Prefill, 1_040)));
        }
    }

    /// A seat warning outside a round is not a wait this row could see the end of, and is left
    /// alone; a round stopped while it waited takes its wait down with it.
    #[test]
    fn a_seat_warning_needs_a_round_to_stand_on() {
        let mut d = Drive::new();
        d.say(seat_wait());
        assert_eq!(d.phase(), None);
        d.say(testing::turn_started("t1")).say(seat_wait());
        assert_eq!(d.phase(), Some((Phase::Seat, 1_030)));
        d.say(SessionEvent::TurnInterrupted {
            turn_id: "t1".into(),
            reason: "stopped while it waited for a seat".into(),
            partial_kept: false,
            park: None,
        });
        assert_eq!(d.phase(), None);
    }

    /// Two heads fold the same events: the second hand of one changes nothing, and an older
    /// event arriving after a newer one is not folded over it.
    #[test]
    fn an_event_folded_once_is_not_folded_again() {
        let mut d = Drive::new();
        let started = testing::turn_started("t1");
        d.say(started.clone());
        let text = delta(DeltaTarget::Text, "x");
        d.say(text.clone());
        d.again(&started).again(&text);
        assert_eq!(d.phase(), Some((Phase::Writing, 1_020)));
        assert_eq!(d.fold.seq, 2);

        // The other head, a little behind, hands the round's opening over again.
        d.fold.apply(1, 9_999, &started);
        assert_eq!(d.phase(), Some((Phase::Writing, 1_020)));
    }

    /// A door that streams nothing: the rows land the two channels, and only when no delta
    /// named one first - a row after a delta does not move the phase back.
    #[test]
    fn rows_land_the_channels_when_nothing_streamed() {
        let reasoning_row = SessionEvent::TranscriptAppended {
            item_id: "x.1".into(),
            kind: "reasoning".into(),
            ledger_head: String::new(),
            item: Some(Box::new(TranscriptItem::Reasoning {
                text: "thought".into(),
                field: ReasoningField::ReasoningContent,
                truncated: false,
            })),
            body_bytes: 6,
        };
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"));
        d.say(reasoning_row.clone());
        assert_eq!(d.phase(), Some((Phase::Thinking, 1_020)));

        let mut streamed = Drive::new();
        streamed
            .say(testing::turn_started("t1"))
            .say(delta(DeltaTarget::Text, "streamed"));
        streamed.say(reasoning_row);
        assert_eq!(
            streamed.phase(),
            Some((Phase::Writing, 1_020)),
            "the delta said the channel"
        );
    }

    /// An event that carried no time starts a phase with no clock, not one at `0`; and a frame
    /// with no send seen keeps the clock of the prefill already on the row.
    #[test]
    fn a_phase_with_no_known_start_says_none() {
        let mut fold = Fold::default();
        fold.apply(1, 0, &testing::turn_started("t1"));
        assert_eq!(
            fold.current().unwrap().to_json(),
            json!({ "phase": "prefill" })
        );
        fold.apply(2, 0, &tool_started("c1", "bash"));
        assert_eq!(fold.current().unwrap().since_ms, None);

        let mut d = Drive::new();
        d.say(testing::turn_started("t1"))
            .say(progress_frame(frame(30)));
        assert_eq!(d.phase(), Some((Phase::Prefill, 1_010)));
    }

    fn snapshot(state: TurnState, turn: &str) -> Snapshot {
        Snapshot {
            session_id: "s".into(),
            seq: 50,
            dropped: 0,
            items_dropped: 0,
            items_lead: 0,
            items: Vec::new(),
            turn: Some(TurnView {
                turn_id: turn.into(),
                model: String::new(),
                ledger_head: String::new(),
                text: String::new(),
                reasoning: String::new(),
                raw_calls: String::new(),
                calls: Vec::new(),
                appended: Vec::new(),
                progress: None,
                tokens: 0,
                state,
                began_ms: Some(900),
            }),
            open_decisions: Vec::new(),
            open_secrets: Vec::new(),
            settled_decisions: Vec::new(),
            warnings: Vec::new(),
            heads: Vec::new(),
            subagents: Vec::new(),
            activity: Default::default(),
            context_after: None,
        }
    }

    /// A snapshot is read against the fold by how the fold is fed. A folding head is newer than
    /// any snapshot of its turn within a moment: an older snapshot says nothing, and a newer one
    /// is about to be folded; at the fold's own seq a snapshot of another turn is taken.
    #[test]
    fn a_snapshot_is_read_against_the_fold_by_how_it_is_fed() {
        let running = snapshot(TurnState::Running, "t2");
        let mut held = Fold::default();
        // The head attached to an idle session and seeded the row; the turn opened since.
        held.seed(&running, Fed::Nobody);
        assert_eq!(held.turn_id.as_deref(), Some("t2"));
        let p = held.current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Prefill, None));
        assert_eq!(p.prefill, None);

        held.apply(51, 1_000, &delta(DeltaTarget::Text, "x"));
        held.seed(&running, Fed::Live);
        assert_eq!(
            held.current().unwrap().phase,
            Phase::Writing,
            "a snapshot from before the fold's last event says nothing"
        );

        // Past the fold's last event: taken from a head that may be stuck, or from no head at
        // all, and left to the folding head otherwise.
        let mut gone = snapshot(
            TurnState::Finished {
                finish_reason: FinishReason::Eos,
                usage: Usage::default(),
                timings: Timings::default(),
                ends_turn: true,
            },
            "t2",
        );
        gone.seq = 60;
        let mut late = held.clone();
        late.seed(&gone, Fed::Late);
        assert_eq!(
            late.current(),
            None,
            "the turn the daemon left is not answered"
        );
        let mut alone = held.clone();
        alone.seed(&gone, Fed::Nobody);
        assert_eq!(alone.current(), None);
        held.seed(&gone, Fed::Live);
        assert_eq!(
            held.current().unwrap().phase,
            Phase::Writing,
            "a folding head is about to fold the ending itself"
        );

        // At the fold's own seq, another turn is the fold being wrong, whoever is feeding it.
        let mut other = snapshot(TurnState::Running, "t3");
        other.seq = 51;
        other.turn.as_mut().unwrap().began_ms = Some(2_000);
        held.seed(&other, Fed::Live);
        assert_eq!(held.turn_id.as_deref(), Some("t3"));
    }

    /// Every round of a turn has its own id, so two readings of one turn can differ by id and be
    /// the same turn all the same: the whole turn's start is what says so.
    #[test]
    fn two_rounds_of_one_turn_are_the_same_turn() {
        let mut round_one = snapshot(TurnState::Running, "s#1");
        round_one.turn.as_mut().unwrap().began_ms = Some(900);
        let mut round_two = snapshot(TurnState::Running, "s#2");
        round_two.turn.as_mut().unwrap().began_ms = Some(900);
        let read = |s: &Snapshot| Fold::from_snapshot(s);
        assert!(read(&round_one).same_turn(&read(&round_two)));
        assert!(
            Fold::default().same_turn(&Fold::default()),
            "no turn is no turn"
        );

        round_two.turn.as_mut().unwrap().began_ms = Some(1_900);
        assert!(
            !read(&round_one).same_turn(&read(&round_two)),
            "another start is another turn, id or no id"
        );
        // A round's start without the turn's: the id is all there is.
        round_two.turn.as_mut().unwrap().began_ms = None;
        round_one.turn.as_mut().unwrap().began_ms = None;
        assert!(!read(&round_one).same_turn(&read(&round_two)));

        let mut d = Drive::new();
        let mut opened = testing::turn_started("s#1");
        if let SessionEvent::TurnStarted { began_ms, .. } = &mut opened {
            *began_ms = Some(900);
        }
        d.say(opened);
        let next_round = SessionEvent::TurnStarted {
            turn_id: "s#2".into(),
            model: String::new(),
            ledger_head: String::new(),
            began_ms: None,
        };
        d.say(next_round);
        assert_eq!(
            d.fold.began_ms,
            Some(900),
            "a round that carries no start keeps the turn's"
        );
        d.say(round_finished(true));
        assert_eq!(d.fold.began_ms, None, "the ending clears it with the turn");
    }

    /// With no head on the session to fold its events, the newer reading wins on every status
    /// read: a snapshot past the one the fold was seeded from replaces it, turn or no turn.
    #[test]
    fn a_snapshot_alone_wins_whenever_it_is_newer() {
        let mut later = snapshot(TurnState::Running, "t2");
        later.seq = 60;
        later.turn.as_mut().unwrap().reasoning = "thought".into();
        let mut held = Fold::default();
        held.seed(&snapshot(TurnState::Running, "t2"), Fed::Nobody);
        assert_eq!(held.current().unwrap().phase, Phase::Prefill);

        held.seed(&later, Fed::Nobody);
        assert_eq!(
            held.current().unwrap().phase,
            Phase::Thinking,
            "the newer snapshot"
        );
        assert_eq!(held.seq, 60);

        held.seed(&snapshot(TurnState::Running, "t2"), Fed::Nobody);
        assert_eq!(
            held.current().unwrap().phase,
            Phase::Thinking,
            "an older snapshot is not the reading, alone or not"
        );
    }

    /// What a snapshot alone can say: a running call, a frame, a channel by its rows, and a seat
    /// wait by the warning of this round - and no start where a snapshot has none.
    #[test]
    fn a_snapshot_is_read_conservatively() {
        let between_rounds = snapshot(
            TurnState::Finished {
                finish_reason: FinishReason::Eos,
                usage: Usage::default(),
                timings: Timings::default(),
                ends_turn: false,
            },
            "t1",
        );
        assert_eq!(
            Fold::from_snapshot(&between_rounds)
                .current()
                .unwrap()
                .phase,
            Phase::Prefill,
            "a round that ended on its calls has the next one going out, with nothing back yet"
        );

        let mut with_call = snapshot(TurnState::Running, "t1");
        with_call
            .turn
            .as_mut()
            .unwrap()
            .calls
            .push(letibot_sessionlog::view::CallView {
                call_id: "c1".into(),
                name: "bash".into(),
                args_digest: String::new(),
                target: String::new(),
                state: CallState::Running,
                started_ts: 950,
            });
        let p = Fold::from_snapshot(&with_call).current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Tool, Some(950)));
        assert_eq!(p.tool.unwrap().1, "Bash");

        let mut seat = snapshot(TurnState::Running, "t1");
        seat.warnings.push(letibot_sessionlog::view::Warned {
            code: SEAT_WAIT.into(),
            detail: String::new(),
            ts: 920,
        });
        let p = Fold::from_snapshot(&seat).current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Seat, Some(920)));

        // A warning from before this turn is not this turn's wait.
        seat.warnings[0].ts = 100;
        assert_eq!(
            Fold::from_snapshot(&seat).current().unwrap().phase,
            Phase::Prefill
        );

        // Nor is one a frame has answered: the send went out, and its start is not in the view.
        seat.warnings[0].ts = 920;
        seat.turn.as_mut().unwrap().progress = Some(frame(0));
        let p = Fold::from_snapshot(&seat).current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Prefill, None));

        let mut thinking = snapshot(TurnState::Running, "t1");
        thinking.turn.as_mut().unwrap().reasoning = "half a thought".into();
        let p = Fold::from_snapshot(&thinking).current().unwrap();
        assert_eq!((p.phase, p.since_ms), (Phase::Thinking, None));
    }

    /// A queued completion outranks the running turn's phase: that turn is not its wait.
    #[test]
    fn a_queued_prompt_outranks_the_running_turn() {
        let mut d = Drive::new();
        d.say(testing::turn_started("t1"))
            .say(delta(DeltaTarget::Text, "x"));
        let held = Held {
            fold: d.fold.clone(),
            queued: Some(Queued {
                id: "h1-2".into(),
                since_ms: 12_345,
                ahead: 2,
            }),
            fed_ms: 0,
        };
        assert_eq!(
            held.current().unwrap().to_json(),
            json!({ "phase": "queued", "since_ms": 12_345, "ahead": 2 })
        );
        let unqueued = Held {
            fold: d.fold.clone(),
            ..Held::default()
        };
        assert_eq!(unqueued.current().unwrap().phase, Phase::Writing);
    }
}
