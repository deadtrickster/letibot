//! The turn loop: submit, stream, dispatch a round's tool calls, append their
//! results and resubmit - with the retry ladder, outage and fallback handling
//! around it, and the restart restore that starts a turn nobody typed for.
use super::*;
use crate::harness::error::Worktree;
use letibot_plugin::notice::Facts;
use letibot_tokencore::store::{Watch, WatchGuard, watch_busy_waits};
use letibot_tools::events::{ToolEvent, ToolEventSink};
use letibot_transcript::OfferKind;
use letibot_transcript::offer::Offered;
use std::sync::Mutex;
use std::time::Instant;

/// The most endpoint-wait rungs a `hosting = "self"` door takes; the shipped first three
/// are 1, 2 and 5 minutes, enough for our own server to come back after a restart.
pub const SELF_DOOR_ENDPOINT_WAITS: usize = 3;

/// How many calls an address with nothing behind it is worth before the turn ends (or
/// moves to `[fallback]`). A refused connect (the rule: refused, unresolvable, no route)
/// answers in microseconds; a self-hosted door's minute waits are for a server that is UP and
/// failing, not for an empty port, and waiting them out is a prompt that hangs silently.
pub const UNREACHABLE_ATTEMPTS: u32 = 3;

/// The waits before the second and the last try: three calls over five seconds.
pub const UNREACHABLE_WAITS: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(4),
];

/// The one notice door, for every caller: the harness's sentence offered to the `notice_<kind>`
/// layer for the facts' kind, and `None` when a layer dropped a kind that may be dropped. Free
/// rather than a method because a `HubSteering` says its sentences where no `Harness` is behind it.
pub(crate) fn say(
    host: Option<&crate::plugins::PluginHost>,
    hub: &Arc<Hub>,
    facts: &Facts,
    text: &str,
) -> Option<String> {
    match host {
        // No layer in this session: the harness's own sentence, untouched.
        None => Some(text.to_string()),
        Some(host) => host.notice(hub, facts.kind(), text, facts.to_value()),
    }
}

/// [`say`] for a sentence a RUNNING turn reads at its next step boundary: queued only if a layer
/// left it standing. A `steer`, a `stall` and a `context_claim` may be dropped; nothing else may.
pub(crate) fn queue_mid_turn(
    host: Option<&crate::plugins::PluginHost>,
    hub: &Arc<Hub>,
    injected: &Mutex<VecDeque<String>>,
    facts: &Facts,
    text: &str,
) {
    if let Some(text) = say(host, hub, facts, text) {
        injected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(text);
    }
}

/// How a wait ended: the time passed, the session is going away, or the operator asked for a stop.
/// A retry ends at a stop; a store write is the caller's to keep or leave, and `busy_after` says which.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Waited {
    Out,
    Closed,
    Interrupted,
    /// A switch answered while the ladder waited: the round is asked again on the new door.
    Reask,
}

/// How a wait for a self-hosted door that is down ended.
enum DoorWait {
    /// The door answered its probe: the round goes out again.
    Back,
    /// The window ran out: the turn ends with this ending.
    Spent(String),
    /// A stop, a closure or a head command ended the wait.
    Ended(Waited),
}

/// What a wait on a busy store leaves the write: take it again, leave it for the next store write
/// (a person stopped the turn; the write is not made), or fail it - the session is going away.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BusyWait {
    Again,
    Leave,
    Gone,
}

pub(crate) fn busy_after(w: Waited) -> BusyWait {
    match w {
        Waited::Out | Waited::Reask => BusyWait::Again,
        Waited::Interrupted => BusyWait::Leave,
        Waited::Closed => BusyWait::Gone,
    }
}

/// A sink that also hands back the rows it announced, each with the id the same event named, so a
/// head's copy of a row is the announcement's own and never a second list's. A sink that filtered
/// would make the head's view depend on which daemon published it, so the one event it can hold is
/// the round loop's to ask for.
pub(crate) struct CapturingSink {
    inner: LogSink,
    hub: Arc<Hub>,
    /// Every row this sink announced, with the id it was announced under. One round can take more
    /// than one attempt and each attempt announces to this same sink, so this is the only account
    /// of a round that is complete: see [`reconcile_rows`].
    announced: Vec<(String, TranscriptItem)>,
    /// When each announced row went out on the log: the envelope's own `ts` of the
    /// `TranscriptAppended` that carried it, by item id. The store writes it as the row's
    /// `created_at`, so the fence the stream drew and the fence history replays from that row
    /// carry one clock rather than two.
    times: Vec<(String, u64)>,
    /// The last `turn_id` this sink saw start, taken off the event on its way past: a failure has
    /// to publish a terminal event for its turn, and `HarnessError` does not carry an id.
    turn_id: Option<String>,
    /// Whether a round's ending waits for [`Self::finish`] rather than going straight out. Only the
    /// round loop may hold one: for every other door the ending is the only terminal frame its turn
    /// has, and a held one a head never hears is a turn stuck on `Responding`.
    hold_end: bool,
    /// The round's ending, held: emitted before the round's calls have run and before a nudge is
    /// earned, so whether the turn ends with it is not known until the loop says.
    finish: Option<SessionEvent>,
    /// The flag the round's silence watch reads: a delta on this sink is the round speaking, and
    /// the watch's only other clock is the round's start.
    spoke: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// How many deltas this round has delivered, for the same watch: the gap between two of them is
    /// the silence on an OPEN stream, which `spoke` alone cannot see.
    spoken: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    /// Where the round's `turn_id` is left for the prefill watch, which runs on its own thread.
    started: Option<std::sync::Arc<std::sync::Mutex<Option<String>>>>,
    /// Set on the first delta only, for the prefill watch: `spoke` is also set by the watch itself.
    streamed: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Set on a `PromptProgress`, for the prefill watch: the stream itself carried the progress, so
    /// the door has no endpoint to poll and the next round must not try one.
    progress: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Set on a `PromptProgress` as well as `progress`: the door said something about this round,
    /// so the silence watch has no stall to claim. Not `spoke` - the first-byte ladder counts a
    /// round that produced nothing, and a prefill frame is not an answer.
    said: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The round's prefill frames, windowed: what the daemon learns the server's speed from when a
    /// door reports no `prompt_ms` of its own (a chat-completions door reports none, and the frames
    /// are the only measurement there is).
    prefill: Option<std::sync::Arc<std::sync::Mutex<letibot_sessionlog::prefill::PrefillWindow>>>,
}

impl CapturingSink {
    /// Forwards everything, as `LogSink` does, and keeps the rows on the way past.
    pub(crate) fn new(hub: Arc<Hub>) -> Self {
        CapturingSink {
            inner: LogSink::new(hub.clone()),
            hub,
            announced: Vec::new(),
            times: Vec::new(),
            turn_id: None,
            hold_end: false,
            finish: None,
            spoke: None,
            spoken: None,
            started: None,
            streamed: None,
            progress: None,
            said: None,
            prefill: None,
        }
    }

    /// Leave each round's `turn_id` in `slot` as the round starts.
    pub(crate) fn note_turn_to(&mut self, slot: std::sync::Arc<std::sync::Mutex<Option<String>>>) {
        self.started = Some(slot);
    }

    /// Arm the flag the prefill watch stops on: the round has started streaming.
    pub(crate) fn note_stream_to(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.streamed = Some(flag);
    }

    /// Arm the flag that says the round's prefill came off the stream itself, rather than an
    /// endpoint the watch polls.
    pub(crate) fn note_progress_to(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.progress = Some(flag);
    }

    /// Arm the flag the silence watch reads beside `spoke`: the door has said something about this
    /// round - a prefill frame on its stream, or a reading its watch took - without answering it.
    pub(crate) fn note_said_to(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.said = Some(flag);
    }

    /// Arm the flag the silence watch reads for this round. Set by the round loop, since it is the
    /// one place that knows which round is running.
    pub(crate) fn note_speech_to(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.spoke = Some(flag);
    }

    /// Arm the count the silence watch reads once the round has begun: every delta is one more, and
    /// a count that stops moving is a stream that went quiet.
    pub(crate) fn note_speech_count_to(
        &mut self,
        count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) {
        self.spoken = Some(count);
    }

    /// Arm the window the round's prefill frames are sampled into. The round loop keeps its own
    /// handle and reads the rate at the round's end.
    pub(crate) fn note_prefill_to(
        &mut self,
        window: std::sync::Arc<std::sync::Mutex<letibot_sessionlog::prefill::PrefillWindow>>,
    ) {
        self.prefill = Some(window);
    }

    /// Holds the round's ending back for [`Self::finish`], which is the round loop's, since it is the
    /// only place that knows whether another round follows.
    pub(crate) fn holding_the_rounds_end(hub: Arc<Hub>) -> Self {
        let mut sink = CapturingSink::new(hub);
        sink.hold_end = true;
        sink
    }

    /// Publish the ending of a round that was cut with nothing said: the turn is over and there is
    /// no failure to report, so it is not told as an aborted one.
    fn finish_silent(&mut self) {
        if let Some(SessionEvent::TurnFinished { finish_reason, .. }) = &mut self.finish {
            *finish_reason = letibot_sessionlog::event::FinishReason::Eos;
        }
        self.finish(false);
    }

    fn take_announced(&mut self) -> Vec<(String, TranscriptItem)> {
        std::mem::take(&mut self.announced)
    }

    /// When each of the rows this sink announced happened, by item id: the log's own clock.
    pub(crate) fn take_times(&mut self) -> Vec<(String, u64)> {
        std::mem::take(&mut self.times)
    }

    /// Publish the round's ending, saying whether another round follows. A round that emitted no
    /// ending, or one already published, has nothing left to say.
    pub(crate) fn finish(&mut self, more: bool) {
        let Some(mut e) = self.finish.take() else {
            return;
        };
        if let SessionEvent::TurnFinished { ends_turn, .. } = &mut e {
            *ends_turn = !more;
        }
        self.hub.publish(e);
    }
}

impl EventSink for CapturingSink {
    fn emit(&mut self, event: TurnEvent) {
        match &event {
            TurnEvent::TranscriptAppended { item_id, item, .. } => {
                self.announced.push((item_id.clone(), (**item).clone()))
            }
            TurnEvent::TurnStarted { turn_id, .. } => {
                self.turn_id = Some(turn_id.clone());
                if let Some(slot) = &self.started
                    && let Ok(mut t) = slot.lock()
                {
                    *t = Some(turn_id.clone());
                }
            }
            TurnEvent::Delta { .. } => {
                for flag in [&self.spoke, &self.streamed].into_iter().flatten() {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(count) = &self.spoken {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            TurnEvent::PromptProgress { progress, .. } => {
                for flag in [&self.progress, &self.said].into_iter().flatten() {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(window) = &self.prefill {
                    // The counters, as `lift.rs` maps them onto the wire: this is the same frame
                    // on the other side of that conversion, and the window holds the session's type.
                    // A chunk off the door's own stream is a measurement by definition, so the frame
                    // the window holds is never the estimated kind.
                    window.lock().unwrap_or_else(|e| e.into_inner()).observe(
                        letibot_sessionlog::PromptProgress {
                            total: progress.total,
                            cache: progress.cache,
                            processed: progress.processed,
                            time_ms: progress.time_ms,
                            estimated: false,
                        },
                        // The daemon's own clock is all this needs: it wants the speed, and the
                        // wait before the first frame is the head's to say.
                        letibot_sessionlog::event::now_ms(),
                        0,
                    );
                }
            }
            _ => {}
        }
        if self.hold_end && matches!(&event, TurnEvent::TurnFinished { .. }) {
            self.finish = Some(letibot_sessionlog::from_turn_event(event));
            return;
        }
        // A row's announcement is published here rather than by the inner sink, because the
        // envelope's own `ts` is the row's clock: the store keeps it as `created_at`, and a reader
        // replaying the row dates it by the same number the stream sent it with.
        let stamped = match &event {
            TurnEvent::TranscriptAppended { item_id, .. } => Some(item_id.clone()),
            _ => None,
        };
        if let Some(id) = stamped {
            let ts = self
                .hub
                .publish(letibot_sessionlog::from_turn_event(event))
                .ts;
            self.times.push((id, ts));
            return;
        }
        self.inner.emit(event);
    }
}

/// Pair every row a sink announced with the id it was announced under: the free half of
/// `Harness::reconcile`, so the summary-turn helper pairs rows by the same rule. Both facts arrive on
/// one event, so this is the announcement's own pairing and no list is zipped against another.
///
/// `items` is the caller's account of what it appended, and the check is one-directional on
/// purpose: a round can take several attempts (a cut reply, an empty reply, a switch, a retry),
/// each announcing to this sink, while a `TurnOk` names at most the last. The daemon bug is the
/// other direction: a row the caller reports that no event announced.
pub(crate) fn reconcile_rows(
    hub: &Arc<Hub>,
    sink: &mut CapturingSink,
    items: &[TranscriptItem],
) -> Vec<(String, TranscriptItem)> {
    let announced = sink.take_announced();
    let unannounced = unannounced_rows(items, &announced);
    if unannounced > 0 {
        hub.warn(
            "record_item_pairing",
            format!(
                "{unannounced} of the {} row(s) this round reports were never announced, so the \
                 head cannot draw them. This is a daemon bug, not a transport one.",
                items.len()
            ),
        );
    }
    for (id, item) in &announced {
        hub.record_item(id, item.clone());
    }
    announced
}

/// How many of the caller's rows no announcement carries, by multiset: a row of the same shape that
/// WAS announced answers for one of them, since a round may append two rows that say the same thing.
fn unannounced_rows(items: &[TranscriptItem], announced: &[(String, TranscriptItem)]) -> usize {
    let mut told: Vec<&TranscriptItem> = announced.iter().map(|(_, item)| item).collect();
    let mut missing = 0;
    for item in items {
        match told.iter().position(|a| *a == item) {
            Some(at) => {
                told.remove(at);
            }
            None => missing += 1,
        }
    }
    missing
}

// ---------------------------------------------------------------------------
// The authorisation trail
// ---------------------------------------------------------------------------

/// How one round ends, for a decision that is not the round's: the loop goes on, or the turn does.
enum RoundEnd {
    Go(Box<TurnOk>),
    Again,
    /// A cheap turn that ran out of room or reasoning with nothing kept ends here, unnudged.
    Silent(Box<letibot_turn::TurnMetrics>),
    /// A cheap turn the operator's line cut before any output: that line opens the next turn.
    Yielded,
}

/// The output cap of a turn woken only by passing-by room talk: room for one short reply.
pub(crate) const CHEAP_WAKE_TOKENS: u32 = 512;

/// Whose words a prompt is, named at every door. There is no default: a door that cannot say the
/// operator typed it is a peer or the harness, never the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Voice {
    /// The operator's own words, and the kind of head they were typed at - `None` is their own
    /// command line, which has no head at all.
    Operator(Option<String>),
    /// An agent or program sent it under this handle.
    Peer(String),
    /// The harness composed it.
    Agent,
}

impl Voice {
    /// A queued command's sender, read the one way every consumer reads it - see
    /// [`letibot_sessionlog::hub::QueuedCommand::peer`] - and, for the person's own line, the head
    /// it was typed at: the socket treats a bridged seat's connection as the operator's.
    pub fn of_command(
        cmd: &letibot_sessionlog::hub::QueuedCommand,
        hub: Option<&letibot_sessionlog::hub::Hub>,
    ) -> Voice {
        match cmd.peer() {
            Some(from) => Voice::Peer(from),
            None => Voice::Operator(hub.and_then(|h| h.kind_of(&cmd.head_id))),
        }
    }

    pub fn is_operator(&self) -> bool {
        matches!(self, Voice::Operator(_))
    }

    /// Whether a PERSON typed these words: at a terminal of theirs, or on their own command line.
    /// A seat's program types as the operator on the socket, and its line is nobody's wait. THE one
    /// test of *a person at a keyboard* - a child's mode consent, and who a `!` line's act is
    /// recorded as, both read it rather than spelling it again.
    pub fn a_person_typed(&self) -> bool {
        match self {
            Voice::Operator(None) => true,
            Voice::Operator(Some(kind)) => crate::waiting::a_persons_head(kind),
            Voice::Peer(_) | Voice::Agent => false,
        }
    }

    /// WHO acted, for a door that records a person's act as one: a `!` line the daemon runs names a
    /// person in what it stops, and every other door says [`letibot_tools::Actor::Unsaid`] rather
    /// than guess - a stop recorded as a person's is FINAL, so a wrong guess would refuse a resume
    /// of a stop nobody asked for.
    pub fn operator_actor(&self) -> letibot_tools::Actor {
        if self.a_person_typed() {
            letibot_tools::Actor::Person
        } else {
            letibot_tools::Actor::Unsaid
        }
    }
}

impl Harness {
    /// A prompt is beginning: nobody has spoken yet, and whether a person is waiting on its requests
    /// is the hub's head count - see [`crate::waiting`].
    pub(crate) fn a_turn_begins(&self) {
        self.waiting.a_turn_begins();
    }

    /// The line that opened this turn is a person's own typing, so the answer is being waited for
    /// even with no head attached to this session.
    pub(crate) fn a_person_spoke(&self) {
        self.waiting.a_person_spoke();
    }

    /// Did a person's own line open this turn? A seat types with the operator's signature but is not
    /// one, so this is the door's own fact and not the row's signature. Read by the balance rule:
    /// an unbid turn is not sent to a door known to be out of money, and a person's own prompt is
    /// the one call that can prove a top-up.
    pub(crate) fn a_person_opened_this_turn(&self) -> bool {
        self.waiting.a_person_opened_this_turn()
    }

    /// A side call runs inside this turn. Until the guard drops, this session's requests claim
    /// `batch` whatever the turn is doing.
    pub(crate) fn a_side_call(&self) -> crate::waiting::SideCall {
        self.waiting.a_side_call()
    }

    /// The reading a provider REBUILT for this session takes (`/models`, `/effort`): one cell, so a
    /// switch does not start answering for a turn nobody is watching.
    pub(crate) fn waiting(&self) -> letibot_provider::priority::Waiting {
        self.waiting.reading()
    }

    /// The loop for the operator's own typed words: one user message in, one answer out, however many
    /// tool rounds that takes. Only a door whose connection is the operator's calls this, since the
    /// speaker cannot be recovered from the transcript afterwards.
    pub fn submit_operator(&mut self, text: &str) -> Result<Reply, HarnessError> {
        self.submit_spoken(Speaker::Operator, text)
    }

    /// A prompt through a head from `voice`, with chips and editor context. Files are read here,
    /// since the daemon writes the row with the `data:` URI. `beside` and captured context are
    /// rows of their own, never stored as the speaker's words.
    pub fn submit_with_context_from(
        &mut self,
        text: &str,
        attachments: &[letibot_sessionlog::protocol::Attachment],
        context: Option<&letibot_sessionlog::protocol::EditorContext>,
        voice: &Voice,
        mut beside: Vec<String>,
    ) -> Result<Reply, HarnessError> {
        let (extra, refused) =
            crate::attachments::parts(attachments, self.cfg.blob_dir().as_deref());
        let workspace = self.cfg.workspace.to_string_lossy().into_owned();
        if let Some(c) = context {
            // The unsaved captures are this turn's anchor for a mark the reply makes: the file on
            // disk has not got the lines the model was shown. Cleared when the turn ends.
            let held = crate::citations::buffers(c, &workspace);
            if !held.is_empty() {
                self.unsaved
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(held);
            }
        }
        beside.extend(context.and_then(|c| crate::editor_context::text(c, &workspace)));
        for said in &refused {
            self.warn("attachment_refused", said.clone());
        }
        self.submit_voiced(voice, text, extra, beside)
    }

    /// One turn whose words are `voice`'s, with `beside` as context rows of the harness's own before
    /// them: a command file's body, a skill, a page. Context never authorises, whoever's words follow.
    pub(crate) fn submit_voiced(
        &mut self,
        voice: &Voice,
        text: &str,
        extra: Vec<UserPart>,
        beside: Vec<String>,
    ) -> Result<Reply, HarnessError> {
        // Read once, off the door's own fact: whether a person is waiting is not something the row
        // the turn opens with can say, because a seat types with the operator's signature.
        let a_person = voice.a_person_typed();
        match voice {
            Voice::Operator(_) => self.submit_said(
                Speaker::Operator,
                letibot_transcript::Speaker::Operator,
                text,
                extra,
                beside,
                a_person,
            ),
            Voice::Peer(from) => {
                let said = letibot_transcript::Speaker::signed(from, text);
                self.submit_said(
                    Speaker::Agent,
                    letibot_transcript::Speaker::peer(from.clone()),
                    &said,
                    extra,
                    beside,
                    a_person,
                )
            }
            Voice::Agent => self.submit_said(
                Speaker::Agent,
                letibot_transcript::Speaker::Agent,
                text,
                extra,
                beside,
                a_person,
            ),
        }
    }

    /// One turn, with the speaker given. The speaker is not decoration: [`Speaker::Agent`] never
    /// authorises on its own, so a row saying the wrong speaker grants the wrong thing, which is why
    /// a parent's message has a door of its own rather than a flag on this one.
    pub(crate) fn submit_spoken(
        &mut self,
        speaker: Speaker,
        text: &str,
    ) -> Result<Reply, HarnessError> {
        let row = match speaker {
            Speaker::Operator => letibot_transcript::Speaker::Operator,
            // A session talking to itself, a tool's row, a parent's message: none of them is the
            // operator's words, and none may be drawn as them.
            Speaker::Agent | Speaker::Tool => letibot_transcript::Speaker::Agent,
        };
        // The operator's own command line is a person's; the other speakers are nobody waiting.
        let a_person = matches!(speaker, Speaker::Operator);
        self.submit_said(speaker, row, text, Vec::new(), Vec::new(), a_person)
    }

    /// One turn, with the trail's speaker and the row's given apart: a peer's row names its sender,
    /// which the trail has no word for and records as context. `beside` are the harness's rows, and
    /// `a_person` is the door's word on whether a person typed these words.
    fn submit_said(
        &mut self,
        speaker: Speaker,
        row: letibot_transcript::Speaker,
        text: &str,
        extra: Vec<UserPart>,
        beside: Vec<String>,
        a_person: bool,
    ) -> Result<Reply, HarnessError> {
        // A shadow's record is opened to be read: a turn here would be a model answering the
        // operator in the shadow's name.
        if self.cfg.seat == crate::config::Seat::Shadow {
            return Err(HarnessError::Setup(SHADOW_READ_ONLY.into()));
        }
        // Somebody typed this at their own keyboard, and is waiting even when no head of this
        // daemon's is attached: a seat's line is an agent's, and waits for nobody.
        if a_person {
            self.a_person_spoke();
        }
        // New words start a new turn: a nudge held for the last one never goes out after them.
        self.shadow_held = None;
        self.trail.begin_turn();
        // the results held for this break ride in with the turn - as the harness's
        // own row, BEFORE the words that started the turn, so what the operator (or a parent)
        // said is still the last thing the model reads.
        let mut items = Vec::new();
        let riding = self.batch_riding_in();
        if let Some(now) = &riding {
            let batch = now.text();
            if !batch.is_empty() {
                self.trail.say(Speaker::Agent, &batch, Some(Instant::now()));
                items.push(TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Agent,
                    parts: vec![UserPart::Text { text: batch }],
                });
            }
        }
        // What a driver did to the board since the last turn, as the harness's row before the words.
        let board = std::mem::take(&mut self.board_notices);
        if !board.is_empty() {
            let said = board.join("\n\n");
            self.trail.say(Speaker::Agent, &said, Some(Instant::now()));
            items.push(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text: said }],
            });
        }
        // A server set reconciled because its config or binary changed: one row both read.
        let (mcp_row, mcp_warnings) = self.mcp.turn_start(&mut self.cfg);
        for line in mcp_warnings {
            self.hub.warn("mcp_server", line);
        }
        if let Some(said) = mcp_row {
            self.trail.say(Speaker::Agent, &said, Some(Instant::now()));
            items.push(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text: said }],
            });
        }
        // Captured or composed text the words came with: an Agent row, so it can be read and cited
        // as context and never as the speaker's consent. Before the words, which stay last.
        for said in beside.into_iter().filter(|b| !b.trim().is_empty()) {
            self.trail.say(Speaker::Agent, &said, Some(Instant::now()));
            items.push(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text: said }],
            });
        }
        self.trail.say(speaker, text, Some(Instant::now()));
        // The first of these is the session's brief, and the mirror keeps that one row outside the
        // window it drops everything else from. The test is on the ROW, not on the
        // trail's speaker: a peer's brief is recorded as context and its row still names its
        // sender, while every row the harness composes — a queued batch, a board notice, an MCP
        // turn-start line, a skill body — is an Agent row. A composed line naming a path must not
        // become authority for deleting it. See [`TrailMirror::set_brief`].
        if matches!(
            row,
            letibot_transcript::Speaker::Operator | letibot_transcript::Speaker::Peer { .. }
        ) {
            self.trail.set_brief(speaker, text, Some(Instant::now()));
        }
        items.push(TranscriptItem::User {
            speaker: row,
            // The words first and whole, the chips after - a head retires its `queued`
            // echo by the row's leading lines, so nothing may be spliced in front of them.
            parts: {
                let mut parts = vec![UserPart::Text { text: text.into() }];
                parts.extend(extra);
                parts
            },
        });
        // The door is judged by whether its row went in, not by how the turn ended: the model reads
        // the batch the moment the rows are appended, and a round that fails afterwards said nothing
        // about whether it was read.
        let mut opened = false;
        let out = self.submit_items_then(items, |h| {
            opened = true;
            h.the_batch_stored(riding.as_ref());
        });
        self.the_batch_arrived(riding, opened);
        out
    }

    /// The shared tail has taken a turn on this harness, once per door and before the door's own act. It says
    /// only that there is a turn to end, not that one has started speaking, which is what the first words do.
    /// The tail's act rather than every caller's, since a turn taken and never ended is a state to avoid.
    pub(crate) fn turn_taken(&mut self) {
        self.turn_open = true;
    }

    /// A prompt has arrived, and this is where the whole turn's clock starts: once per prompt, never per round,
    /// with the engine's field carried on every `TurnStarted` so a head does not restart its clock. Idempotent
    /// within one prompt, and not called by the door: a door that says nothing must not publish a turn.
    pub fn begin_turn_clock(&mut self, began_ms: u64) {
        // A prompt is going out now, so any background warm-up is no longer worth waiting for.
        self.cancel_warm_up();
        // A settlement taken for this turn is no longer owed - the words are in the rows this
        // turn opens with, whether or not the clock below starts. See
        // `JobWatchers::settlement_in_flight`.
        if let Some(w) = &self.job_watch {
            w.turn_began();
        }
        // Only a turn the shared tail is running can start a clock: a `run_rounds` reached outside
        // one has no `end_turn_clock` behind it, and a clock nobody clears reads `waiting on: turn`
        // for the life of the daemon. A door that has not spoken yet has not started a turn either.
        if !self.turn_open || self.prompt_in_flight.load(Ordering::SeqCst) {
            return;
        }
        // Here and not at `turn_taken`: a wake with nothing to say takes a turn too, and it must
        // neither end the session's pause nor stop a chunk summary.
        self.rolling_turn_starts();
        self.turn_began_ms = Some(began_ms);
        self.engine.turn_began_ms = Some(began_ms);
        // And a prompt is in flight from here until the loop returns - see the field. The
        // engine's rounds come and go inside this, which is exactly why a reader that times the
        // round events reads a working session as idle at every boundary.
        self.prompt_in_flight.store(true, Ordering::SeqCst);
        // And the facts a "when to switch?" card is priced from, as of the turn's start.
        self.note_switch_facts();
        // And the room is told the session is WORKING: the beat is the daemon's, not the model's, so
        // a model thinking about its work cannot lose the item to the lease. Idempotent, and a
        // session with no room pays one `Option` test.
        if let Some(room) = &self.room {
            room.turn_started();
        }
        self.seat.turn_began(began_ms);
        self.publish_activity();
    }

    /// The turn is over: stop publishing a start, so a later round that belongs to a NEW prompt
    /// cannot inherit this one's clock. And this is where a switch the operator made during the turn
    /// takes effect, because every way out of a turn comes through here.
    pub fn end_turn_clock(&mut self) {
        self.sync_immediate_modes();
        self.turn_began_ms = None;
        self.engine.turn_began_ms = None;
        // The turn the tail took is over - see the field. Cleared here rather than in `run_turn`
        // because this is the call every path out of the tail goes through, the empty one included.
        self.turn_open = false;
        // A pause begins where a prompt ended. An empty wake ends none, so the idle clock runs on.
        if self.prompt_in_flight.load(Ordering::SeqCst) {
            self.rolling_turn_ends();
        }
        // The prompt's loop has returned - a final answer, an interrupt, a failure, or a wall that
        // ended it. Whatever the session is waiting on from here is said by the rest of the facts
        // (`delivery`, a job, a monitor, a child, a card) and not by a turn.
        self.prompt_in_flight.store(false, Ordering::SeqCst);
        // And the buffers this prompt carried anchor no reply from here on: the next reply reads the
        // disk unless its own prompt said the file was unsaved. A mark is read when its reply lands,
        // inside the turn, so nothing that lands after this door needs them.
        if let Ok(mut held) = self.unsaved.lock() {
            held.clear();
        }
        // And a turn that ends owes nothing - one that never opened the batch it took hands the
        // results back with `put_back`, and this keeps a take from outliving its turn.
        if let Some(w) = &self.job_watch {
            w.turn_began();
        }
        // After the flag, deliberately: the switch is applied through the same door a between-turns
        // switch takes, so a gate that saw the span still open would pend it again for ever. The
        // room's beats stop too, and the lease then counts from the last one.
        if let Some(room) = &self.room {
            room.turn_ended();
        }
        self.seat.turn_ended(letibot_sessionlog::event::now_ms());
        // A switch answered while the last call ran, read by no boundary: it stands here.
        self.the_asked_switch_the_turn_outlived();
        self.apply_pending_switch();
        self.publish_activity();
    }

    /// A card answered after this turn's last boundary: whatever was chosen, the turn has ended, so
    /// the switch is recorded for the end the caller applies - in the words that say which moment
    /// was asked for and missed.
    fn the_asked_switch_the_turn_outlived(&mut self) {
        // A cancel read here is the record's end, not a moment the turn outlived: the switch is
        // called off and the door below has nothing to record. It is asked first because a cancel
        // is not a `SwitchWhen` and `resolve` refuses one.
        if self.the_switch_was_cancelled() {
            return;
        }
        // A card nobody answered before the turn ended applies its turn-end default.
        if let Some(line) = self.switch_ask.take_open_default() {
            match crate::harness::switch_ask::resolve_line(
                &line,
                self.cfg.providers_file.as_deref(),
            ) {
                Ok((choice, target, false)) => {
                    if self.pending_switch.is_none() {
                        self.pending_switch =
                            Some(PendingSwitch::at(choice, target, SwitchWhen::TurnEnd));
                    }
                }
                Ok((_, _, true)) => {}
                Err(why) => {
                    self.hub.warn(
                        "slash_refused",
                        format!("/{}\n{why}", crate::slash::echo(&line)),
                    );
                }
            }
            self.switch_ask.stand_down();
            return;
        }
        let Some(Ok(asked)) = self.switch_ask.resolve() else {
            self.switch_ask.stand_down();
            return;
        };
        self.switch_ask.stand_down();
        // The children's scope is not this session's to pend: the choice is recorded and every
        // running child is told the moment that was chosen, now that this turn is over.
        if asked.subagents {
            self.apply_the_asked_children_switch(asked);
            return;
        }
        if self.pending_switch.is_none() || asked.when != SwitchWhen::TurnEnd {
            self.pending_switch = Some(PendingSwitch::at(asked.choice, asked.target, asked.when));
        }
    }

    /// Something fired while nothing was running: the worker's wake, and since R7 the door a job's completion
    /// comes through. `Ok(None)` means nothing had settled after all, which is a real outcome: returning it
    /// rather than running an empty turn is what stops a spurious wake costing a generation.
    pub fn wake(&mut self) -> Result<Option<Reply>, HarnessError> {
        // A daemon that has begun to stop opens no turn. Nothing is taken, so the store still owes
        // every cause to the next daemon.
        if self.session_registry.is_stopping() {
            return Ok(None);
        }
        // Claude Code runs its own monitors and jobs: what wakes this session is Claude Code
        // speaking between turns - or a background task of its own whose ending no turn of its ever
        // carried, which no line of Claude Code's will ring for.
        if self.cfg.engine == crate::claude_engine::Engine::Claude
            && (self.claude_has_unread() || self.claude_has_untold())
        {
            return self.claude_wake();
        }
        // A "when to switch?" answered after the last turn ended: nothing is in flight, so it is
        // made now, before anything else is taken up.
        self.the_asked_switch_between_turns();
        // The merge queue's reviews first, and they are never a turn of this session: a gatekeeper
        // started or a verdict written is the queue's business. A wake is one of three doors into it,
        // beside the round boundary and the daemon's own clock.
        let _ = self.serve_reviews();
        // A wake on a workspace that has gone: said on the hub once per harness, and to the model
        // only when this wake has something to say anyway, because a wake for this alone would be a
        // turn whose every tool call fails.
        let gone = !self.cfg.workspace.is_dir();
        if gone && !self.workspace_gone_said {
            self.workspace_gone_said = true;
            self.hub
                .warn(WORKSPACE_GONE, workspace_gone(&self.cfg.workspace));
        }
        // Two kinds of thing arrive between turns and share one turn: a monitor that fired and a job that
        // ended. Both must reach the model unprompted, and neither may jump a person waiting, since commands
        // drain before wakes. The queue's gate entries and the store's watch records are updated here too.
        self.sync_monitor_records();
        // Every sentence below goes through the `notice` hook: one kind per source, because a layer that patches
        // a firing's wording is not thereby the answerer for the queue's verdicts. Applied per source and not to
        // the joined text, so the facts a layer is handed are the ones its sentence was composed from.
        let queue = self.queue_notices();
        let mut notices = self.say_all(&Facts::MergeQueue { rows: queue.len() }, queue);
        // The room's lines are not said here: they share a queue with the results, said in arrival
        // order below ([`Deliveries::between_turns_unread`]). Restored children get one line each,
        // counted with the queue's notices since both are store facts, not settlements.
        // Every watch that ends rings a wake, and this is that door: the row that waited on it
        // stops waiting here, not at the idle pass a session kept busy by prompts never reaches.
        // The note it pushes rides the turn below, beside the sentence saying the watch ended.
        self.resolve_ended_waits();
        let board_taken = std::mem::take(&mut self.board_notices);
        notices.extend(self.say_all(&Facts::Steer, board_taken.clone()));
        // And what an operator's verb left for this session without knowing which thread serves
        // it: `/gate grant` answering a card that had already timed out. Same door as the board's
        // news - the harness telling the model something nobody typed at it.
        let late = letibot_tools::late_grant::take_notices(&self.cfg.session_id);
        notices.extend(self.say_all(&Facts::Steer, late));
        let restart_taken = self.restart_notices.clone();
        let restarts = std::mem::take(&mut self.restart_notices);
        let owed_taken = std::mem::take(&mut self.restart_owed);
        notices.extend(self.say_all(
            &Facts::Restart {
                lines: restarts.len(),
            },
            restarts,
        ));
        // And the entries the queue has handed to this session, which is the fallback: no reviewer could judge
        // them and the project merges such a branch through its own session. NOT a refused review, which goes to
        // the child that made the branch. Second, because an entry is in one of the two states.
        let handover = self.handover_notices();
        notices.extend(self.say_all(
            &Facts::MergeQueue {
                rows: handover.len(),
            },
            handover,
        ));
        // And a target emergency, or a row parked for a person - the one the
        // queue says on the hubs and here.
        let emergency = self.queue_emergency_notices();
        notices.extend(self.say_all(
            &Facts::MergeQueue {
                rows: emergency.len(),
            },
            emergency,
        ));
        // And what became of a branch this session owns: every move of its row, once each. The
        // queue's rows are a head's live state and a model reads none of them, so this is the
        // author's only voice - the third queue door, beside `queue_notices` and the emergency.
        let lifecycle = self.review_lifecycle_notices();
        notices.extend(self.say_all(
            &Facts::MergeQueue {
                rows: lifecycle.len(),
            },
            lifecycle,
        ));
        // And what a shadow turn_end verdict decided: its templated reminder, or the held regex nudge.
        let shadow = self.shadow_notices();
        notices.extend(self.say_all(&Facts::Steer, shadow));
        // The model hears the scope answer too, not only the operator's head.
        if !self.late_scope_said
            && let Some(said) = crate::late_scope::answer()
        {
            self.late_scope_said = true;
            notices.push(said.to_string());
        }
        let queue_n = notices.len();
        let cursor_before = self.monitor_cursor.load(Ordering::SeqCst);
        // A firing is a delivery and not one more sentence among the settlements: it gets a row
        // of its own, folded per monitor, so nothing has to remember whose words it is.
        let mut firing_row: Option<String> = None;
        // The facts the firing's sentence was composed from, for the row: the head draws the card
        // from them, so a `notice_` layer's rewording of the sentence leaves the card where it was.
        let mut firing_facts: Option<letibot_plugin::notice::Facts> = None;
        if let Some(monitors) = self.monitors.clone() {
            let since = self.monitor_cursor.load(Ordering::SeqCst);
            let settled = monitors.settled_count();
            if settled > since {
                let fired: Vec<_> = monitors.firings().into_iter().skip(since).collect();
                self.monitor_cursor.store(settled, Ordering::SeqCst);
                // The monitors pane's table moved with it: a fire, an expiry or a retire.
                self.publish_jobs();
                if !fired.is_empty() {
                    // Immediate by the rules, and recorded as such.
                    if let Some(d) = self.deliveries() {
                        d.log_firings(&fired);
                    }
                    if let Some(text) = monitor_notice(&fired) {
                        let facts = monitor_facts(&fired);
                        firing_row = self.say(&facts, &text);
                        firing_facts = Some(facts);
                    }
                }
            }
        }
        // The hop that did not exist: `JobSettled` reaches every head, and this is what reaches the model,
        // taking it here so it cannot arrive twice. It is THIS session's queue that is drained, so a subagent's
        // job is not announced to its parent as one the parent backgrounded. Between turns nothing is held.
        let monitor_n = usize::from(firing_row.is_some());
        let deliveries = self.deliveries();
        // A gatekeeper's settlement is the review's, not this session's news: the verdict went onto
        // the queue's row above, so telling the model here would be a turn about work already
        // recorded and already gone from the board.
        let gatekeepers = &self.gatekeepers;
        // ONE DOOR. The room's lines and the results the session is due come out of one take in the
        // order they arrived, so a room line is never said ahead of something that happened before it
        // and a trigger never arrives before the line it follows.
        let mut door = deliveries.as_ref().map(|d| {
            d.between_turns_unread(
                |c| gatekeepers.contains(&c.job),
                crate::delivery::Rule::TurnEnd,
            )
        });
        let mut room_seqs: Vec<u64> = Vec::new();
        let mut parts: Vec<Said> = Vec::new();
        // Held notes a take with no door handed straight back: counted as the wake's held cause.
        let mut kept = 0usize;
        let room_cheap;
        match &door {
            Some(now) => {
                room_seqs.extend(
                    now.told
                        .iter()
                        .filter_map(|h| h.room())
                        .flat_map(|r| r.seqs()),
                );
                room_cheap = now.cheap;
                parts.extend(now.parts.iter().cloned());
            }
            // Nothing to hold a result in: the room's lines are taken and said here, as they were
            // before the door existed, so a session with no watcher set still hears its room. A take
            // that is held notes and nothing else has no door to hand it back through, so the rule
            // is applied here: back in the pen, unacked, and no turn for it.
            None => {
                let took = crate::room::wake::hold(&self.cfg.session_id);
                room_cheap = took.cheap;
                if !took.lines.is_empty() && took.lines.iter().all(|r| r.held) {
                    kept = took.lines.len();
                    crate::room::wake::put_back(&self.cfg.session_id, took.lines);
                } else {
                    room_seqs.extend(took.seqs.iter().copied());
                    crate::room::wake::ack_through(&self.cfg.session_id, took.ack);
                    parts.extend(took.lines.into_iter().map(|r| Said::Room {
                        seqs: r.seqs(),
                        text: r.line,
                        note: r.held,
                    }));
                }
            }
        }
        // The rows whose condition just became met. The line carries the row and its fate, since
        // neither half alone is one the model can act on. Asked before the parts below, because
        // held notes ride only a turn something else opens.
        let due = self.due_todo_rows();
        let fired: Vec<String> = due.iter().map(|(_, handle, _)| handle.clone()).collect();
        let due_said = if due.is_empty() {
            None
        } else {
            let rows = due.iter().map(|(text, _, _)| text.clone()).collect();
            self.say(&Facts::Todo { rows }, &due_notice(&due))
        };
        // A room line nothing rang for is a note: it rides a turn and never opens one. A take that is
        // notes and nothing else is not said, and goes back to the pen unacked below.
        let notes_only = kept > 0 || door.as_ref().is_some_and(|now| now.notes_only());
        if notes_only && queue_n == 0 && firing_row.is_none() && due_said.is_none() {
            parts.clear();
        }
        // Said per source, through the same hook, so a layer may reword and may not delete: the
        // model is owed both facts.
        for part in &parts {
            let (facts, text) = match part {
                Said::Room { seqs, text, .. } => (
                    Facts::Room {
                        items: seqs.len().max(1),
                    },
                    text.clone(),
                ),
                Said::Result { jobs, text, .. } => {
                    (Facts::Job { jobs: jobs.clone() }, text.clone())
                }
            };
            notices.extend(self.say_all(&facts, vec![text]));
        }
        let result_n = notices.len() - queue_n;
        notices.extend(due_said);
        let causes = [
            queue_n,
            monitor_n,
            result_n,
            due.len(),
            kept + door.as_ref().map_or(0, |now| {
                now.told.iter().filter(|h| h.room().is_some()).count()
            }),
        ];
        let anything = !notices.is_empty() || firing_row.is_some();
        // A wake with nothing to say runs no turn, so nothing is owed for what the take
        // removed - and this has to be cleared BEFORE the publish below, or the value a reader
        // holds says delivery about a turn that is not coming.
        if !anything && let Some(w) = &self.job_watch {
            w.turn_began();
        }
        // And a take that was notes and nothing else is handed back without a bell: a note is not
        // owed a turn, so ringing for it would be the wake that took it coming round again.
        if !anything
            && notes_only
            && let (Some(d), Some(now)) = (&deliveries, &door)
        {
            d.keep_held(now.clone());
        }
        // What this session is waiting on has moved: the monitor cursor and `between_turns_unread`
        // took things that publish no event of their own, and the move that matters most is the one
        // that empties the list.
        self.publish_activity();
        self.meter_wake(causes, anything);
        if !anything {
            return Ok(None);
        }
        if !self.cfg.workspace.is_dir() {
            let line = format!("[workspace] {}.", workspace_gone(&self.cfg.workspace));
            let facts = Facts::Workspace {
                path: self.cfg.workspace.display().to_string(),
            };
            if let Some(line) = self.say(&facts, &line) {
                notices.insert(0, line);
            }
        }
        // Cheap only when passing-by room talk is ALL this wake carries: anything else directs it.
        let cheap =
            room_cheap && !parts.is_empty() && notices.len() == parts.len() && firing_row.is_none();
        // Two rows sometimes, and one turn: the settlements in the session's own voice as it
        // has always said them, and a firing as a delivery with a kind of its own - never a `User`
        // row, whose `speaker` default is what would read as the operator's words.
        let mut items: Vec<TranscriptItem> = Vec::new();
        if !notices.is_empty() {
            let text = notices.join("\n\n");
            items.push(TranscriptItem::User {
                // The same speaker the trail records, one line up: this is the session talking
                // to itself, and a head must not draw it as the operator's words.
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            });
        }
        if let Some(text) = firing_row {
            items.push(notice_row(
                letibot_transcript::NoticeKind::Monitor,
                text,
                firing_facts.as_ref(),
            ));
        }
        // The stop may have begun while this wake was taking: then everything taken goes back below.
        let mut opened = false;
        // A restart's sentence ends in `QUIET_END`, which asks for an empty reply when there is
        // nothing left to do. An answer that says nothing is that reply and is not stored as a row.
        self.engine.quiet_end = !restart_taken.is_empty();
        let out = if self.session_registry.is_stopping() {
            eprintln!(
                "  {} · the daemon is stopping: this wake opens no turn, and what it carried stays owed",
                self.cfg.session_id
            );
            None
        } else {
            // The wall is checked BEFORE the send, as `nag_turn`'s pre-flight is. Not the
            // load-bearing fix: a refused wake is classified as the wall and recovered by the turn
            // tail, so this only spares a round trip the daemon's own ledger knows will not fit.
            self.compact_if_at_the_wall();
            // The harness talking to itself, not the operator. A firing - or a job's end  -
            // must never be able to authorise the action it reports on.
            self.trail.begin_turn();
            for item in &items {
                self.trail.say(
                    Speaker::Agent,
                    &letibot_sessionlog::view::body_of(item),
                    Some(Instant::now()),
                );
            }
            Some(self.cheaply(cheap, |h| {
                h.submit_items_then(items, |h| {
                    opened = true;
                    if let (Some(d), Some(now)) = (&deliveries, &door) {
                        d.stored(now);
                    }
                    h.restart_owed_stored(&owed_taken);
                })
            }))
        };
        self.engine.quiet_end = false;
        if let Some(out) = &out
            && opened
            && !room_seqs.is_empty()
        {
            // Silent: nothing said and nothing called. The tokens are the whole turn's.
            let (silent, tokens) = match out {
                Ok(r) => (
                    r.text.trim().is_empty() && r.tool_calls == 0,
                    r.metrics
                        .iter()
                        .map(|m| m.prompt_tokens + m.predicted_tokens)
                        .sum(),
                ),
                Err(_) => (false, 0),
            };
            crate::room::link::wake_ended(&self.cfg.session_id, room_seqs, cheap, silent, tokens);
        }
        // Told only once the turn has opened, i.e. the notice is in the transcript and the store. A
        // turn that never opened showed nobody anything, so everything the door took goes back unacked
        // for the next wake.
        if opened {
            if let Some(d) = &deliveries
                && let Some(now) = door.take()
            {
                d.read(&now);
            }
        } else {
            if let Some(d) = &deliveries
                && let Some(now) = door.take()
            {
                d.put_back(now);
            }
            let mut back = restart_taken;
            back.append(&mut self.restart_notices);
            self.restart_notices = back;
            let mut board = board_taken;
            board.append(&mut self.board_notices);
            self.board_notices = board;
            let mut owed = owed_taken;
            owed.append(&mut self.restart_owed);
            self.restart_owed = owed;
            self.monitor_cursor.store(cursor_before, Ordering::SeqCst);
        }
        let Some(out) = out else {
            return Ok(None);
        };
        out.map(Some)
            // ...and the condition is spent only once the model HAS been told. Consuming before the submit would
            // let a turn that failed to start silently eat the firing, and a firing nobody hears is the failure
            // this mechanism exists to rule out, where one reported twice is merely dull.
            .inspect(|_out| {
                if !fired.is_empty() {
                    self.todos.consume_conditions(&fired);
                    // Unwritten, the condition is still pending in the store and fires again after
                    // a restart - which is why this is said on the hub and not only on stderr.
                    self.flush_todos_or_say("a fired condition");
                }
            })
    }

    /// Run `f` as a cheap turn when `cheap`: thinking off and [`CHEAP_WAKE_TOKENS`] for every
    /// round, restored however the turn ends.
    /// Not on a door whose template renders the thinking switch: there a cheap turn's prompt head
    /// differs from the conversation's, and the next full turn prefills the whole record again.
    pub(crate) fn cheaply<T>(&mut self, cheap: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let reshapes = self
            .provider
            .as_ref()
            .is_some_and(|p| p.thinking_off_reshapes_the_prompt());
        if !cheap || reshapes {
            return f(self);
        }
        let was = (self.cheap_turn, self.engine.thinking);
        self.cheap_turn = true;
        self.engine.thinking = Some(false);
        let out = f(self);
        (self.cheap_turn, self.engine.thinking) = was;
        out
    }

    /// A subagent brought back after a daemon restart carries on: its session was reopened from the store
    /// under its own id, so the conversation is its own, and what it lacks is the turn that was in flight. This
    /// is that turn, opened by a notice in the harness's own voice, with its own children and held work in it.
    pub fn continue_after_restart(&mut self, notice: &str) -> Result<Reply, HarnessError> {
        let mut parts = vec![notice.to_string()];
        parts.append(&mut self.restart_notices);
        // The restore's sweep may have freed a row that can start; its note rides this turn.
        parts.append(&mut self.board_notices);
        let owed = std::mem::take(&mut self.restart_owed);
        let riding = self.batch_riding_in();
        let text = match &riding {
            Some(now) => now.text_after(&parts.join("\n\n")),
            None => parts.join("\n\n"),
        };
        // A restart is a fact the model is owed, so the door may reword it and cannot drop it.
        let text = self.say_kept(&Facts::Restart { lines: parts.len() }, text);
        self.trail.begin_turn();
        self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
        // Opened, not successful: the row is what the model reads, and the rounds after it are the
        // turn's own business.
        let mut opened = false;
        let out = self.submit_items_then(
            vec![TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            }],
            |h| {
                opened = true;
                h.the_batch_stored(riding.as_ref());
                h.restart_owed_stored(&owed);
            },
        );
        if !opened {
            self.restart_owed.splice(0..0, owed);
        }
        self.the_batch_arrived(riding, opened);
        out
    }

    /// A settlement queued but never announced survives as a `delivered = 0` row; `JobWatchers` is per open.
    /// Read at open and at fork (which replaces the addressed transcript). The queue guard dedups repeats.
    fn deliver_settlements_left_undelivered(&self, store: &Store, me: &str, sid: &str) -> usize {
        let Some(watch) = self.job_watch.clone() else {
            return 0;
        };
        let mut queued = 0usize;
        // The children first - this row's own subject, and the one the operator went
        // looking for: a `task` child that answered into a session nobody was holding.
        for run in store.subagent_runs_of(sid).unwrap_or_default() {
            if run.instance != me
                || run.delivered
                || run.parent_id != sid
                || crate::subagent_record::is_helper(&run)
                || !matches!(run.state.as_str(), "done" | "failed")
            {
                continue;
            }
            // The child's latest word, and whether it is a later turn's: a later answer puts the row
            // back to undelivered, so the sentence that carries it here is the one `task_result` promises.
            let (answer, later) = crate::subagent_record::latest_answer(&run);
            if watch.queue_unless_owed(JobCompletion {
                memory: None,
                kind: BackgroundKind::Subagent,
                // The session that started it, which is this one - the sentence is *a subagent
                // YOU started*, and it is true: the row's `parent_id` is this session.
                owner: sid.to_string(),
                job: run.child_id.clone(),
                command: String::new(),
                slug: Some(crate::subagent_record::recorded_slug(&run)),
                state: run.state.clone(),
                produced: 0,
                elapsed_ms: 0,
                detail: crate::jobwatch::first_line(&answer),
                answer,
                arrived: std::time::SystemTime::now(),
                later,
            }) {
                queued += 1;
            }
        }
        // And the jobs, whose rows the recorder writes for the same reason and with the same `delivered = 0`.
        // A child's handle has a `running` job row too, so it is skipped here the way `restore_after_restart` skips it.
        for job in store.undelivered_jobs(sid).unwrap_or_default() {
            if store.subagent_run(&job.handle).ok().flatten().is_some() {
                continue;
            }
            let Some(ctx) = store.job_context(sid, &job.handle).ok().flatten() else {
                // No context means no daemon is named, so there is nothing that says this row is
                // this daemon's - and a row nobody can attribute is `restore_after_restart`'s
                // (a relic) rather than a settlement this door dropped.
                continue;
            };
            if ctx.instance != me {
                continue;
            }
            if watch.queue_unless_owed(JobCompletion {
                memory: None,
                kind: BackgroundKind::Job,
                owner: sid.to_string(),
                job: job.handle.clone(),
                command: job.command.clone(),
                slug: ctx.slug.clone(),
                state: job.state.clone(),
                produced: job.produced,
                elapsed_ms: job.elapsed_ms,
                detail: String::new(),
                answer: String::new(),
                arrived: std::time::SystemTime::now(),
                later: false,
            }) {
                queued += 1;
            }
        }
        if queued > 0 {
            eprintln!(
                "  {sid} · {queued} settlement(s) nobody was told about are said in {}",
                self.transcript_id
            );
        }
        queued
    }

    /// Re-arms `delivered = 0` rows into the transcript a fork just created; they were addressed to the one it replaced.
    /// The set's queue dedups. Returns how many were queued.
    pub(crate) fn rearm_owed_settlements(&self) -> usize {
        let Some(store) = self.store.as_ref() else {
            return 0;
        };
        let me = self.session_registry.instance().to_string();
        let sid = self.cfg.session_id.clone();
        self.deliver_settlements_left_undelivered(store, &me, &sid)
    }

    /// A restart notice's row is stored: the ended jobs it names are delivered.
    fn restart_owed_stored(&self, owed: &[String]) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        for handle in owed {
            if let Err(e) = store.deliver_job(&self.cfg.session_id, handle) {
                eprintln!(
                    "  {} · job {handle}: its delivery was not recorded ({e})",
                    self.cfg.session_id
                );
            }
        }
    }

    /// What this session was running when its daemon stopped, restored or reminded: called once, when the
    /// session is opened, over records a daemon that is GONE wrote. Everything it decides is one notice, and
    /// `None` when there was nothing to do, which is the ordinary open.
    pub fn restore_after_restart(&mut self) -> Option<String> {
        let notice = self.restore_after_restart_owed();
        // The turn this notice opens re-seats a prompt nothing says is held, so the card the
        // open raised has to go with the same reading the re-seat is decided on.
        if notice.is_some() {
            self.read_the_cache_for_the_restart();
        }
        // And the children this session already has, said on its own hub. A child the pass above
        // RESUMED announces itself when its thread opens, but a child this daemon HOLDS is
        // `subagent_record::decide`'s `Leave` - nothing is spawned for it, so nothing here has ever
        // said it is there, and a session reopened inside one daemon (a parked session, a
        // `/resume`) drew no row for a child that was working the whole time.
        self.subagents.announce_children();
        // A provider-trouble notice a dead daemon left standing is in this hub's view already, and
        // is this session's to lift when its door next answers.
        self.seed_provider_trouble();
        notice
    }

    /// [`Harness::restore_after_restart`]'s body: what a gone daemon left, said as one notice.
    fn restore_after_restart_owed(&mut self) -> Option<String> {
        use letibot_tools::builtins::task::{RestartFate, RestoreMode};
        let Some(at) = self.cfg.store_at() else {
            return self.say_restore_unavailable("this session has no store".into());
        };
        // Prompts accepted but not started when the last daemon died: put back, and kept saved.
        let back = crate::restart::StoreJournal::attach(&self.hub, &at);
        crate::restart::StoreDisclosures::attach(&self.hub, &at);
        if back > 0 {
            eprintln!(
                "  {} · restart: {back} queued prompt(s) put back",
                self.cfg.session_id
            );
        }
        let store = match at.open_existing() {
            Ok(s) => s,
            Err(e) => {
                return self.say_restore_unavailable(format!(
                    "its store {} could not be opened ({e})",
                    at.display()
                ));
            }
        };
        let me = self.session_registry.instance().to_string();
        let back_ms = self.session_registry.started_ms();
        // When this session is being opened - the clock the restore threshold is applied to. The
        // rule is "more than 1 hours after the stop", and a session opened hours after the daemon
        // came back is exactly the case the threshold exists for.
        let opened_ms = letibot_sessionlog::event::now_ms();
        let sid = self.cfg.session_id.clone();
        // Where this session's own job output lands (`<owner root>/tmp/spill/job-<id>.out`): a job
        // the notice names is one whose bytes may still be there, and a file a session still holds
        // is never said to be gone.
        let spill = self
            .runtime
            .backend
            .scratch_dir()
            .map(std::path::PathBuf::from);
        // A session a STOP closed is not brought back by a later daemon: the close ended its
        // children, its jobs and its monitors, so what the gone daemon's rows still show as
        // running was settled on purpose rather than interrupted. Restoring it is what put a
        // stopped session back to work - taking turns and asking permissions - in a daemon whose
        // live session already holds the same worktree. The queued prompts and disclosures above
        // are attached anyway: those are the person's words, not the gone daemon's work.
        if let Some(why) = self.closed_by_a_stop() {
            eprintln!(
                "  {} · restart: nothing is restored - it was closed ({why}); a later daemon does \
                 not bring back what its close ended",
                self.cfg.session_id
            );
            return None;
        }
        // Before anything about a restart, the settlements THIS daemon dropped: this is the door every open
        // passes through, and its own ring is what turns a queued settlement into a turn. The count is kept
        // because a settlement nobody was told about is one thing that makes an empty restart a TURN.
        let settlements = self.rearm_owed_settlements();
        // A daemon whose heartbeat is still fresh is not a gone one: the store is shared
        // by every daemon on the box, so its records are its own until its pid or its clock says not.
        let running = |instance: &str| crate::restart::is_running(&store, instance, opened_ms);

        // What a gone daemon left, and which daemon that was. Read before anything is
        // touched, so the down time is decided once for the whole session.
        let runs: Vec<_> = store
            .subagent_runs_of(&sid)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                r.instance != me
                    && !running(&r.instance)
                    // A tool's helper is never restored or re-delivered (`decide`); a running one
                    // is only closed, which needs no notice.
                    && !crate::subagent_record::is_helper(r)
                    && (r.state == "running"
                        || (matches!(r.state.as_str(), "done" | "failed") && !r.delivered))
            })
            .collect();
        // Helpers caught mid-task by the stop are closed quietly by the runner's pass below even
        // when nothing else in this session needs a notice.
        let retire_helpers = store
            .subagent_runs_of(&sid)
            .unwrap_or_default()
            .iter()
            .any(|r| {
                r.instance != me
                    && !running(&r.instance)
                    && r.state == "running"
                    && crate::subagent_record::is_helper(r)
            });
        let monitors: Vec<_> = store
            .monitors_of(&sid)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.live && m.instance != me && !running(&m.instance))
            .collect();
        let mut jobs = Vec::new();
        // A job row with no context is a relic of a build before `job_context`, not a job running at this stop:
        // it names no daemon, so it cannot date anything, and reminding the model of it is false. They are closed
        // quietly below, the way a reminded job is, and said to nobody.
        let mut relics = Vec::new();
        for job in store.jobs(&sid).unwrap_or_default() {
            // A job the old daemon's ORDERLY stop ended was running at the stop, and is reminded like one:
            // `Registry::close` ends every run in flight before the process exits, so after a clean restart no row
            // reads `running` at all and the reminder this pass exists to give would never be given.
            if job.state != "running" && job.state != crate::restart::STOPPED_WITH_THE_DAEMON {
                continue;
            }
            // A Claude Code task still running under a process this daemon holds is not a relic.
            if self
                .claude_tasks
                .get(&job.handle)
                .is_some_and(|t| t.running())
            {
                continue;
            }
            // A subagent's handle is backgrounded through the same sink and has a `job` row too;
            // it is the child record's business, not a job's.
            if store.subagent_run(&job.handle).ok().flatten().is_some() {
                continue;
            }
            let ctx = store.job_context(&sid, &job.handle).ok().flatten();
            if ctx
                .as_ref()
                .is_some_and(|c| c.instance == me || running(&c.instance))
            {
                continue;
            }
            if ctx.is_none() && job.command.is_empty() {
                continue;
            }
            match ctx {
                Some(ctx) => jobs.push((job, ctx)),
                None => relics.push(job),
            }
        }
        // Jobs that ENDED and were never delivered: a result held for the round boundary,
        // or queued, when the daemon stopped. Only a gone daemon's - one this daemon holds is
        // still in its own queue - and only with a context, which is what names the daemon.
        let mut settled = Vec::new();
        for job in store.undelivered_jobs(&sid).unwrap_or_default() {
            if store.subagent_run(&job.handle).ok().flatten().is_some() {
                continue;
            }
            let Some(ctx) = store.job_context(&sid, &job.handle).ok().flatten() else {
                continue;
            };
            if ctx.instance == me
                || running(&ctx.instance)
                || self.restart_owed.contains(&job.handle)
            {
                continue;
            }
            settled.push((job, ctx));
        }
        for job in relics {
            let mut lost = job.clone();
            lost.state = letibot_tokencore::store::LOST_AT_RESTART.into();
            let _ = store.put_job(&sid, &lost);
            // Owed, not delivered: the ending is told when the notice's row is stored, and a
            // daemon that stops again before that still owes the telling.
            self.restart_owed.push(job.handle.clone());
        }
        // A restart is SAID, whatever the store holds: the model's sense of time went through a stop and a
        // start, and only this daemon knows when. A session older than this daemon is not by itself a restart,
        // so what makes it one is another daemon's row carrying a stop, a fact about the box and not a clock.
        let a_daemon_stopped = store
            .lives()
            .map(|lives| {
                lives
                    .iter()
                    .any(|l| l.stopped_ms.is_some() && l.instance != me)
            })
            .unwrap_or(false);
        // And only the sessions a person reads: the review queue's own session is nobody's conversation, and the
        // operator saw the restart twice and asked for one. A subagent is nobody's either; it reads what its
        // parent tells it.
        let a_persons_session = !letibot_sessionlog::is_gatekeeper_session(&sid)
            && !matches!(store.session_parent(&sid), Ok(Some(Some(p))) if !p.is_empty());
        // The session's own row, read once, because it answers two questions: whether this session existed
        // before this daemon started, and what its last row was, which is the only evidence a session that was
        // mid-turn when the daemon stopped leaves behind.
        let row = store.session(&sid).ok().flatten();
        let came_back = a_daemon_stopped
            && a_persons_session
            && row
                .as_ref()
                .is_some_and(|s| (s.created_ms.max(0) as u64) < back_ms);
        // Once per (session, restart): `queue_told` keys on the daemon, so a session opened twice says it once
        // and the next daemon says it again, being a different restart. Spent on the first open whatever that
        // open says. A store that cannot record it is treated as not yet said.
        let already_said = came_back
            && !store
                .tell_once(&format!("restart:{sid}:{me}"), back_ms)
                .unwrap_or(true);
        // The jobs a restart kept, as this open found them: said once, in this notice.
        let kept = std::mem::take(&mut self.kept_jobs);
        let kept_block = crate::kept_jobs::block(&kept);
        if runs.is_empty()
            && monitors.is_empty()
            && jobs.is_empty()
            && settled.is_empty()
            && kept_block.is_none()
        {
            if retire_helpers {
                let _ = self.subagents.resume_recorded(RestoreMode::Remind);
            }
            if !came_back || already_said {
                return None;
            }
            // What this session still owes decides the door its sentence takes: nothing owed keeps the row, since
            // a generation spent on a sentence is still spent; anything owed makes the sentence the content of the
            // turn the work already costs.
            let owed = self.owed_after_a_restart(settlements);
            return self.say_nothing_was_running(&store, back_ms, owed);
        }

        // How long the daemon was down: from the latest stop among the daemons these records came from, to this
        // daemon's start. The threshold is applied to a different interval, stop to this OPEN, because a session
        // opened hours after the daemon came back is the case it is for.
        let mut instances: Vec<(String, u64)> = Vec::new();
        for (inst, at) in runs
            .iter()
            .map(|r| (r.instance.clone(), r.updated_ms))
            .chain(monitors.iter().map(|m| (m.instance.clone(), m.updated_ms)))
            .chain(jobs.iter().map(|(_, c)| (c.instance.clone(), c.started_ms)))
            .chain(
                settled
                    .iter()
                    .map(|(_, c)| (c.instance.clone(), c.started_ms)),
            )
        {
            match instances.iter_mut().find(|(i, _)| *i == inst) {
                Some((_, t)) => *t = (*t).max(at),
                None => instances.push((inst, at)),
            }
        }
        // Every record here names a daemon (a relic does not, and was closed above), so the
        // stop is UNKNOWN only when one of those daemons kept no life row - no clock, not "down
        // for 0s" - and an unknown down time restores nothing (`restart` module docs).
        let stop = crate::restart::Stopped::latest(
            instances
                .iter()
                .map(|(i, at)| crate::restart::stop_of(&store, i, *at))
                .chain(std::iter::once(latest_box_stop(&store))),
        );
        let restore = stop.restores(opened_ms, self.cfg.restore_within);
        // Whether anything WAS brought back - which decides the notice's first line and its code.
        let mut restored_any = false;
        let mode = if restore {
            RestoreMode::Resume
        } else {
            RestoreMode::Remind
        };

        let mut lines: Vec<String> = Vec::new();
        let mut said: Vec<String> = Vec::new();

        // Subagents.
        for c in self.subagents.resume_recorded(mode) {
            let name = format!("`{}` ({})", self.subagents.label_of(&c.handle), c.title);
            match &c.fate {
                RestartFate::Resumed => {
                    restored_any = true;
                    if let Some(w) = &self.job_watch {
                        w.watch(c.handle.clone());
                    }
                    lines.push(crate::subagent_record::parent_resumed_line(&name));
                    said.push(crate::restart::said::resumed(&name));
                }
                RestartFate::Settled => {
                    restored_any = true;
                    // The settlement itself is the notice the watcher queues; a second line about
                    // it would tell the model the same thing twice.
                    if let Some(w) = &self.job_watch {
                        w.watch(c.handle.clone());
                    }
                    said.push(crate::restart::said::delivering(&name));
                }
                RestartFate::NotResumed { why } => {
                    lines.push(crate::subagent_record::parent_not_resumed_line(&name, why));
                    said.push(crate::restart::said::not_resumed(&name, why));
                }
                RestartFate::Reminded { worktree, branch } => {
                    lines.push(crate::subagent_record::parent_reminded_line(
                        &name,
                        &c.handle,
                        worktree.as_deref(),
                        branch.as_deref(),
                    ));
                    said.push(crate::restart::said::subagent_reminded(&name));
                }
            }
        }

        // Monitors. One that had already run out its TTL before the stop is closed quietly:
        // it would have ended on its own, restart or none.
        let rt = self.runtime.clone();
        for m in monitors {
            let _ = store.end_monitor(&sid, &m.name);
            if m.declared_ms.saturating_add(m.ttl_ms) <= stop.no_earlier_than_ms() {
                continue;
            }
            if !restore {
                lines.push(crate::restart::monitor_reminded_line(&m));
                said.push(crate::restart::said::monitor_reminded(&m.name));
                continue;
            }
            // A monitor a named scope owned is the model's to bring back, however short the
            // stop: the scope was something it set up, the stopped daemon was the only one that
            // knew it, and whether it still matters is a judgement, not a replay.
            if let Some(scope) = crate::restart::named_owner(&m) {
                lines.push(crate::restart::monitor_scoped_line(&m, &scope));
                said.push(crate::restart::said::monitor_scoped(&m.name, &scope));
                continue;
            }
            // The same call, made again: it was gated when the model first made it, and this re-establishes that
            // declaration rather than making a new one, so it goes through the door with no gate. The recording
            // wrapper writes the new declaration under this daemon; the daemon's own act carries no actor.
            let call = ToolCall {
                id: format!("restart-monitor-{}", m.name),
                name: "monitor".into(),
                arguments: m.args_json.clone(),
            };
            let r = rt.invoke_operator("restart", &call, &mut letibot_tools::NullToolSink);
            if r.outcome == letibot_transcript::ToolOutcome::Ok {
                restored_any = true;
                lines.push(crate::restart::monitor_rearmed_line(&m));
                said.push(crate::restart::said::rearmed(&m.name));
            } else {
                let why = r
                    .payload
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('.')
                    .to_string();
                lines.push(crate::restart::monitor_not_rearmed_line(&m, &why));
                said.push(crate::restart::said::not_rearmed(&m.name, &why));
            }
        }

        // Jobs: reminded, never re-run.
        let rows = self.todos.snapshot();
        for (job, ctx) in jobs {
            let slug = ctx.slug.clone();
            let waiting = crate::restart::rows_waiting_on(&rows, &job.handle, slug.as_deref());
            let ran = stop.at_ms().map(|at| at.saturating_sub(ctx.started_ms));
            lines.push(crate::restart::job_line(
                &job,
                slug.as_deref(),
                Some(ctx.cwd.as_str()),
                ran,
                &waiting,
                spill.as_deref(),
            ));
            said.push(crate::restart::said::job(&job.handle, waiting.len()));
            // Said once: the row stops reading `running`, so the next open does not remind
            // again and the pane does not draw a job nobody runs.
            let mut lost = job.clone();
            lost.state = letibot_tokencore::store::LOST_AT_RESTART.into();
            let _ = store.put_job(&sid, &lost);
            // Owed, not delivered: the ending is told when the notice's row is stored, and a
            // daemon that stops again before that still owes the telling.
            self.restart_owed.push(job.handle.clone());
        }

        // Jobs that ended untold are said now, whatever the down time, and nothing is re-run.
        // Endings older than the last finished turn go in one compact row, so they do not read
        // as fresh settlements.
        let since = self.last_finished_turn_began_ms(&store);
        let ended = |job: &JobRecord, ctx: &letibot_tokencore::store::JobContext| {
            ctx.started_ms.saturating_add(job.elapsed_ms)
        };
        // A job that ended before the cut-off turn began is history, so the notice does not list
        // it. Its delivery is recorded on the way out, so the next open does not list it either.
        let interrupted_at = self.open_turn_began_ms(&store);
        let settled: Vec<_> = settled
            .into_iter()
            .filter(|(job, ctx)| {
                let stale = interrupted_at.is_some_and(|t| ended(job, ctx) < t);
                if stale {
                    let _ = store.deliver_job(&sid, &job.handle);
                }
                !stale
            })
            .collect();
        let (backlog, fresh): (Vec<_>, Vec<_>) = settled
            .into_iter()
            .partition(|(job, ctx)| since.is_some_and(|t| ended(job, ctx) < t));
        for (job, ctx) in fresh {
            restored_any |= restore;
            lines.push(crate::restart::settled_job_line(
                &job,
                ctx.slug.as_deref(),
                spill.as_deref(),
            ));
            said.push(crate::restart::said::job_settled(&job.handle));
            self.restart_owed.push(job.handle.clone());
        }
        if !backlog.is_empty() {
            let rows: Vec<_> = backlog.iter().map(|(j, c)| (j, ended(j, c))).collect();
            lines.push(crate::restart::backlog_jobs_line(
                &rows,
                opened_ms,
                spill.as_deref(),
            ));
            said.push(crate::restart::said::jobs_backlog(backlog.len()));
            self.restart_owed
                .extend(backlog.iter().map(|(j, _)| j.handle.clone()));
        }

        for t in &kept {
            use crate::kept_jobs::Fate;
            restored_any |= t.fate == Fate::Reattached;
            said.push(match t.fate {
                Fate::Reattached => crate::restart::said::job_reattached(&t.handle),
                Fate::Ended => crate::restart::said::job_ended_detached(&t.handle),
                Fate::Lost => crate::restart::said::job_lost(&t.handle),
            });
        }
        let only_kept = lines.is_empty() && kept_block.is_some();
        let outcome = match (restore || only_kept, restored_any) {
            (true, true) => crate::restart::Outcome::Restored,
            (true, false) => crate::restart::Outcome::NothingRestorable,
            (false, _) => crate::restart::Outcome::Reminded,
        };
        let header =
            crate::restart::header(&stop, back_ms, opened_ms, self.cfg.restore_within, outcome);
        // Kept jobs are proved, not timed: alone they are the list under the header, and beside
        // other things they follow the closing, which is about the things above it.
        let text = match &kept_block {
            Some(block) if only_kept => format!("{header}\n{block}"),
            Some(block) => format!(
                "{}\nKept across the restart:\n{block}",
                crate::restart::notice(&header, &lines, outcome)
            ),
            None => crate::restart::notice(&header, &lines, outcome),
        };
        for line in &said {
            eprintln!("  {sid} · restart: {line}");
        }
        // A report whose ONLY news is job results older than the session's last finished turn is a
        // record, not work. It is filed as a transcript row the model reads at its next real turn
        // and the endings it names are acked with the row; the notice opens no turn, which on a
        // long session is a whole prefill spent saying no action is needed.
        if crate::restart::nothing_to_act_on(
            &lines,
            kept_block.is_some(),
            restored_any,
            self.owed_after_a_restart(settlements).any(),
        ) {
            if self
                .say_without_a_turn(&Facts::Restart { lines: 1 }, &text)
                .is_ok()
            {
                let handles = std::mem::take(&mut self.restart_owed);
                self.restart_owed_stored(&handles);
            }
            return Some(text);
        }
        self.hub
            .warn(outcome.code(), crate::restart::warning_detail(&text, &said));
        self.restart_notices.push(text.clone());
        Some(text)
    }

    /// When the turn the session's rows stop in began, on the store's clock: `None` for a session
    /// that was not mid-turn. The row it began on is what a restart measures "what was running"
    /// from - see `crate::restart::open_turn_began`.
    fn open_turn_began_ms(&self, store: &Store) -> Option<u64> {
        let at = crate::restart::open_turn_began(self.items())?;
        let at = store
            .item_created_at(&self.session.transcript_id, at as u64)
            .ok()??;
        Some(at.max(0) as u64)
    }

    /// When the session's last finished turn began: the newest `User` row with an `Assistant` row
    /// after it. `None` for a session that never finished a turn.
    fn last_finished_turn_began_ms(&self, store: &Store) -> Option<u64> {
        let items = self.items();
        let answered = items
            .iter()
            .rposition(|i| matches!(i, TranscriptItem::Assistant { .. }))?;
        let began = items[..answered]
            .iter()
            .rposition(|i| matches!(i, TranscriptItem::User { .. }))?;
        let at = store
            .item_created_at(&self.session.transcript_id, began as u64)
            .ok()??;
        Some(at.max(0) as u64)
    }

    /// One row saying restart restore cannot run, for a session that already has a history. A new
    /// session has nothing a stop could have cut short, so it says nothing.
    fn say_restore_unavailable(&mut self, why: String) -> Option<String> {
        if self.items().is_empty() {
            return None;
        }
        let text = format!(
            "[restart] Restart restore is off: {why}, so nothing that was running before a daemon \
             stop can be restored or reminded, whatever the {} restore window.",
            crate::restart::span(self.cfg.restore_within)
        );
        if let Err(e) = self.say_without_a_turn(&Facts::Restart { lines: 1 }, &text) {
            eprintln!(
                "  {} · restart: the notice was not recorded ({e})",
                self.cfg.session_id
            );
        }
        Some(text)
    }

    /// A restart with nothing to restore, said anyway. The stop is dated from the daemons the session's OWN
    /// rows name; a session that names nobody says `unknown` rather than borrowing the newest stop in the
    /// store, which is a claim about another folder's process. Owing nothing gets a row, owing work a turn.
    fn say_nothing_was_running(
        &mut self,
        store: &Store,
        back_ms: u64,
        mut owed: crate::restart::Owed,
    ) -> Option<String> {
        let sid = self.cfg.session_id.clone();
        let mut instances: Vec<(String, u64)> = Vec::new();
        let mut note =
            |instance: &str, at: u64| match instances.iter_mut().find(|(i, _)| i == instance) {
                Some((_, t)) => *t = (*t).max(at),
                None => instances.push((instance.to_string(), at)),
            };
        // A daemon that is still beating dates nothing: its rows are not a stop's, and
        // its heartbeat would otherwise be read as a daemon that came back a moment ago.
        let now = letibot_sessionlog::event::now_ms();
        let gone = |instance: &str| !crate::restart::is_running(store, instance, now);
        for m in store.monitors_of(&sid).unwrap_or_default() {
            if gone(&m.instance) {
                note(&m.instance, m.updated_ms);
            }
        }
        for r in store.subagent_runs_of(&sid).unwrap_or_default() {
            if gone(&r.instance) {
                note(&r.instance, r.updated_ms);
            }
        }
        // The newest job row is one query, and it is the row a session that ran nothing since
        // its last `bash` names its daemon by.
        if let Some(last) = store.jobs(&sid).unwrap_or_default().last()
            && let Some(ctx) = store.job_context(&sid, &last.handle).ok().flatten()
            && gone(&ctx.instance)
        {
            note(&ctx.instance, ctx.started_ms);
        }
        let stop = crate::restart::Stopped::latest(
            instances
                .iter()
                .map(|(i, at)| crate::restart::stop_of(store, i, *at))
                .chain(std::iter::once(latest_box_stop(store))),
        );
        // A session whose last words wait on a restart is woken, so a promise made to the operator
        // is kept. Being merely ACTIVE before the stop is not this: nothing is owed, so the sentence
        // stays the row below and no generation is spent on working out there was nothing to do.
        owed.promise = self.last_words_wait_on_a_restart();
        let owed = &owed;
        // The same sentence, plus a clause when the session owes work, so a woken model knows why.
        // Composed in `restart` because a lifecycle layer's `say` is part of it; a layer may reword the
        // restart but not cancel it.
        let host = self.plugin_host();
        let text = crate::restart::wake_text(
            host.as_deref(),
            &self.hub,
            &self.cfg.session_id,
            &stop,
            back_ms,
            owed,
            self.cfg.restore_within,
        );
        eprintln!("  {sid} · restart: nothing was running — {text}");
        // One line, not two: in the quiet case the sentence is a transcript row, which the person sees and the
        // model reads at its next turn, and in the owed case it is a restart notice the wake spends a turn on.
        // Neither publishes a hub warning, which drew the restart twice for one stop.
        if owed.any() {
            self.restart_notices.push(text.clone());
        } else if crate::restart::is_bare_restart(&text) && self.unanswered_bare_restart() {
            // Rows are append-only and hash-chained, so the older line stands and this one is not
            // added: a bare notice starts no turn, and a second one tells the model nothing new.
            eprintln!("  {sid} · restart: dropped, an unanswered restart row is already last");
            return None;
        } else if let Err(e) = self.say_without_a_turn(&Facts::Restart { lines: 1 }, &text) {
            eprintln!("  {sid} · restart: the notice was not recorded ({e})");
        }
        Some(text)
    }

    /// Whether a bare restart row stands after the last turn: walked back over the harness's own
    /// rows, stopped by the model's answer or by anybody else's message.
    fn unanswered_bare_restart(&self) -> bool {
        for item in self.items().iter().rev() {
            match item {
                TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Agent,
                    parts,
                } => {
                    let bare = parts.iter().any(|p| {
                        matches!(p, UserPart::Text { text } if crate::restart::is_bare_restart(text))
                    });
                    if bare {
                        return true;
                    }
                }
                _ => return false,
            }
        }
        false
    }

    /// Whether the model's last message reads as waiting on a restart (`restart::RESTART_PROMISES`).
    fn last_words_wait_on_a_restart(&self) -> bool {
        let last = self.items().iter().rev().find_map(|i| match i {
            TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => Some(text),
            _ => None,
        });
        last.is_some_and(|t| {
            let tail: String = t
                .chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            crate::restart::promises_a_restart(&tail, self.cfg.tier().as_ref())
        })
    }

    /// What this session still owes, as `restart::Owed`, each with the row's own words. The board is
    /// read twice on purpose: `due` is the wake's predicate, `plan` every row still owed. Postponed or
    /// cancelled rows are the operator's act.
    fn owed_after_a_restart(&self, settlements: usize) -> crate::restart::Owed {
        use crate::restart::Rows;
        let board = self.todos.snapshot();
        let children = self.child_sessions();
        let jobs = self.running_jobs(&board);
        crate::restart::Owed {
            // The whole transcript, not the store's `last_item`: whether a turn is open is a state
            // its rows carry, and a notice filed after a finished turn must not make it look
            // unfinished. A park restored with the session owes its turn at its own instant.
            mid_turn: self
                .limit_park
                .is_none()
                .then(|| crate::restart::cut_off(self.items()))
                .flatten(),
            settlements,
            due: Rows::of(
                self.due_todo_rows()
                    .iter()
                    .map(|(what, _, _)| what.as_str()),
            ),
            // The nag's own predicate, so a restart wakes for exactly the rows the idle check
            // would ask about: an external wait inside its window, a running job or a working room
            // item is not owed here either.
            plan: Rows::of(
                board
                    .iter()
                    .filter(|r| matches!(r.status, TodoStatus::Pending | TodoStatus::InProgress))
                    .filter(|r| crate::sessions::the_check_may_ask_about(r, &children, &jobs))
                    .map(|r| r.content.as_str()),
            ),
            promise: false,
            announced: self.announced_at_the_end(),
        }
    }

    /// The last turn's unkept announcement: its final row is a finished text-only answer whose
    /// words promise work, and only harness rows came after it. A turn the operator interrupted
    /// is truncated, and one they answered has their row after it, so neither counts.
    fn announced_at_the_end(&self) -> Option<String> {
        // A shadow that judged this very answer replaces the regex, or confirms it with its quote.
        match self.shadow_on_the_last_answer() {
            Some((word, promise)) if word == "owed" => return promise,
            Some((word, _)) if word == "none" => return None,
            _ => {}
        }
        if !self.cfg.prose_nudge(&self.model_name()).0 {
            return None;
        }
        let last = self.items().iter().rev().find(|i| {
            !matches!(
                i,
                TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Agent,
                    ..
                }
            )
        })?;
        match last {
            TranscriptItem::Assistant {
                text,
                tool_calls,
                truncated: false,
            } if tool_calls.is_empty() => intent_tools::commitments(text).into_iter().next(),
            _ => None,
        }
    }

    /// Tell this session's model something without starting a turn, which is the door a restart with nothing
    /// owed takes. A turn running reads it at that turn's step boundary; an idle session gets a transcript row
    /// and NO wake, because a wake is a model call and the gap it closes is closed when the model next reads.
    pub(crate) fn say_without_a_turn(
        &mut self,
        facts: &Facts,
        text: &str,
    ) -> Result<(), HarnessError> {
        let Some(text) = self.say(facts, text) else {
            return Ok(());
        };
        if self.prompt_in_flight.load(Ordering::SeqCst) {
            self.injected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(text);
            return Ok(());
        }
        self.record_notice(&text)
    }

    /// A turn is running, as far as this test is concerned: the one state `say_without_a_turn` branches on that
    /// a test cannot reach by running a turn, since a turn holds the harness for its whole life.
    #[cfg(test)]
    pub(crate) fn hold_a_turn_open_for_test(&self, open: bool) {
        self.prompt_in_flight.store(open, Ordering::SeqCst);
    }

    /// The turn a fallback earned, opened by the notice that says so: the refusal ended the last turn, and
    /// this one starts with a user item in the harness's voice, which is also what makes the work legal for the
    /// model that took over. The held batch rides in, since this is a turn the model takes anyway.
    pub fn continue_after_fallback(&mut self, notice: String) -> Result<Reply, HarnessError> {
        let mut text = notice;
        let riding = self.batch_riding_in();
        if let Some(now) = &riding {
            let batch = now.text();
            if !batch.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch);
            }
        }
        // The wall is checked BEFORE the send, like every other door: a session that inherited a
        // refusal is not more likely to fit, and a first round refused for LENGTH would be read as
        // another provider failure.
        self.compact_if_at_the_wall();
        self.trail.begin_turn();
        self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
        // Opened, not successful: the row is what the model reads, and the rounds after it are the
        // turn's own business.
        let mut opened = false;
        let out = self.submit_items_then(
            vec![TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            }],
            |h| {
                opened = true;
                h.the_batch_stored(riding.as_ref());
            },
        );
        self.the_batch_arrived(riding, opened);
        out
    }

    /// The continuation turn a fallback owed, taken at most once and never over a stop. Empty when the turn
    /// that ended was itself a continuation, so a chain cannot ping-pong, and when the operator asked for a stop
    /// the failed turn did not take. It always clears the field, or a notice left armed would open a turn later.
    pub(crate) fn take_fallback_continuation(&mut self) -> Option<String> {
        let notice = self.fallback_continuation.take()?;
        if self.hub.has_queued_interrupt() {
            return None;
        }
        Some(notice)
    }

    /// The turn a fallback earned is running - the one-shot, seen from inside it: read by
    /// [`Harness::fall_back_from`], which moves the session to the next name in the list but does
    /// not arm a second continuation.
    pub(crate) fn in_fallback_continuation(&self) -> bool {
        self.continuation_of_fallback
    }

    /// Marked by `turn_tail::run_turn` around the continuation turn and cleared after it, so the
    /// flag can never outlive the turn it describes.
    pub(crate) fn set_fallback_continuation(&mut self, on: bool) {
        self.continuation_of_fallback = on;
    }

    /// A prompt through the seam every session has, which is the one a child was missing: the wall is detected
    /// in the harness, but what REACTS to it lived only in `Sessions`, which a child never reaches. One tail and
    /// not two: this is `run_turn` with no owner around it.
    pub fn submit_as_a_normal_session(
        &mut self,
        speaker: Speaker,
        prompt: &str,
    ) -> Result<Reply, HarnessError> {
        self.submit_spoken_as_a_normal_session(speaker, prompt)
    }

    /// The turn and its tail, with the speaker given: the body both doors above share, and nothing
    /// but the shared tail with no owner around it, so there is no second copy to fall behind the daemon's.
    fn submit_spoken_as_a_normal_session(
        &mut self,
        speaker: Speaker,
        text: &str,
    ) -> Result<Reply, HarnessError> {
        let door = match speaker {
            Speaker::Operator => crate::turn_tail::Door::Prompt,
            _ => crate::turn_tail::Door::Message,
        };
        crate::turn_tail::run_turn(self, &mut crate::turn_tail::Bare, door, |h| {
            h.submit_spoken(speaker, text).map(Some)
        })
        .expect("a spoken turn always runs")
    }

    /// A parent's or peer's message as a bare turn, for a caller that runs the tail itself
    /// ([`crate::turn_tail::run_turn`]). `beside` are harness rows that go before it; `intent` is
    /// the `pending_intent` row these words deliver (`None`: nothing durable stands behind).
    pub fn parents_message_turn(
        &mut self,
        from: &str,
        text: &str,
        beside: Vec<String>,
        intent: Option<i64>,
    ) -> Result<Reply, HarnessError> {
        let said = message_from_a_session(from, text, self.cfg.parent_session_id.as_deref());
        let facts = Facts::Parent { from: from.into() };
        let said = self.say_kept(&facts, said);
        self.words_deliver(intent);
        self.submit_voiced(&Voice::Agent, &said, Vec::new(), beside)
    }

    /// Change the system prompt mid-session, in the form the dialect can render. Appended, never rewritten:
    /// rewriting message 0 cost a full cold re-prefill of a long conversation when measured, which is what this
    /// method exists not to do.
    pub fn system_update(&mut self, text: &str) -> Result<Reply, HarnessError> {
        self.system_updates += 1;
        // A turn, so distances stay right, but NOT an utterance: a system update is the operator changing the
        // instructions and not authorising an action, and letting it into the trail would make a general
        // instruction readable as consent to act on it.
        self.trail.begin_turn();
        let item = self
            .cfg
            .dialect
            .wiring(self.cfg.effort.as_deref())
            .system_update(self.system_updates, text);
        self.submit_item(item)
    }

    /// Compaction: one summary turn, then the fork, asked over the prefix the server already holds, which is
    /// the cache argument. A summary that proposes tool calls is refused, since a summary is a record and not an
    /// action. The provider answers it when there is one, so a metered summary is billed with its conversation.
    pub(crate) fn answerer<'p>(
        provider: &'p Option<Box<dyn letibot_backend::MessagesBackend>>,
        prefix: &'p StablePrefix,
        // The system string a round would send: shared prefix, late boundary and late tier. The
        // fold sends the same head or it re-prefills from the tool schemas' end.
        system: &'p str,
        late: &[TranscriptItem],
    ) -> letibot_turn::compaction::Answerer<'p> {
        match provider {
            None => letibot_turn::compaction::Answerer::LocalWithLate {
                late: late.to_vec(),
            },
            Some(p) => letibot_turn::compaction::Answerer::Provider {
                backend: p.as_ref(),
                system,
                // The prefix's own tools, so the summary goes under the SAME prefix as every other turn: not so
                // it can call one, since nothing executes what it proposes, but so a cached prefix still matches
                // and the largest call in the session is not a cold prefill.
                tools_json: &prefix.tools_json,
            },
        }
    }

    pub(crate) fn submit_item(&mut self, item: TranscriptItem) -> Result<Reply, HarnessError> {
        self.submit_items(vec![item])
    }

    /// [`Harness::submit_item`] for a turn that opens with more than one row - the held batch
    /// before the words that started the turn.
    fn submit_items(&mut self, items: Vec<TranscriptItem>) -> Result<Reply, HarnessError> {
        self.submit_items_then(items, |_| {})
    }

    /// The prompts the operator sent while nothing could hear them, as the rows they become at
    /// the top of the conversation being prefilled.
    ///
    /// A re-ingest's carry is the reprefill and holds the worker for its length. These go in
    /// first, so the one prefill covers them instead of a second prefill for a turn of their own.
    ///
    /// Only the `steer` lane rides: `queue` says "as a turn of my own", and a carry has no turn to
    /// be beside. The row is built the way the submit door builds one - the words first and whole,
    /// the chips after, because a head retires its `queued` echo by the row's leading lines - and a
    /// peer's line names its sender, so it is not read as the operator's consent.
    pub(crate) fn ride_the_carry(
        &mut self,
    ) -> Vec<(letibot_sessionlog::hub::QueuedCommand, TranscriptItem)> {
        let riding = self.hub.take_queued_steers();
        let mut rows = Vec::with_capacity(riding.len());
        for cmd in riding {
            let CommandKind::Prompt {
                text,
                attachments,
                from,
                ..
            } = cmd.kind.clone()
            else {
                continue;
            };
            let (extra, refused) =
                crate::attachments::parts(&attachments, self.cfg.blob_dir().as_deref());
            for said in &refused {
                self.warn("attachment_refused", said.clone());
            }
            let row = match &from {
                Some(from) => letibot_transcript::Speaker::peer(from.clone()),
                None => letibot_transcript::Speaker::Operator,
            };
            // Spoken, so the trail holds them as it holds any other utterance: a head reading what
            // was just said must not read a conversation with this prompt missing from it.
            self.trail.say(
                if from.is_some() {
                    Speaker::Agent
                } else {
                    Speaker::Operator
                },
                &text,
                Some(Instant::now()),
            );
            rows.push((
                cmd,
                TranscriptItem::User {
                    speaker: row,
                    parts: {
                        let mut parts = vec![UserPart::Text { text }];
                        parts.extend(extra);
                        parts
                    },
                },
            ));
        }
        rows
    }

    /// `submit_items`, with `opened` called once the rows are in the transcript AND the store, the point past
    /// which the model reads them whatever the rounds come to. Not called when the turn never got there.
    pub(crate) fn submit_items_then(
        &mut self,
        mut items: Vec<TranscriptItem>,
        opened: impl FnOnce(&mut Self),
    ) -> Result<Reply, HarnessError> {
        // A prompt arrived: a warm-up on the old prompt would only queue ahead of this turn.
        self.cancel_warm_up();
        // A new turn's rows replace the failed request `/retry` would have re-asked.
        self.retry_request = None;
        self.claude_cap_hit = false;
        // Between turns, before the clock: the reseat forks the conversation the rows go into. The clock
        // then starts before the rows, since the append publishes and a waiting head should read `turn`.
        // Idempotent: a wall-continuation arrives with the clock running.
        //
        // On the turn that opens with the daemon's own restart sentence, the re-seat's sentence
        // joins that row as a second paragraph instead of opening a message of its own. Two rows are
        // two messages to the model and to anyone reading the transcript; the restart's reprefill and
        // the re-ingest's cold prefill were being spent on the same turn-opening bytes.
        let opens_with_restart = items.iter().any(is_restart_notice);
        // Whether this turn's opening is a reprefill: the re-ingest below carries the conversation
        // onto a prompt the server reads from the beginning, and a restart turn reprefills the same
        // bytes. Only these two change where a prompt goes - a prompt sent while a round is GENERATING
        // still steers or queues exactly as it did.
        let mut reprefilling = opens_with_restart;
        match self.auto_reseat_before_turn(opens_with_restart) {
            None => {}
            Some(text) => {
                reprefilling = true;
                match items.iter_mut().find(|row| is_restart_notice(row)) {
                    Some(row) => append_as_a_paragraph(row, &text),
                    None => items.insert(0, agent_said(&text)),
                }
            }
        }
        // The head this turn sends, against the head the turn before sent. Whatever moved it — an
        // allowed re-seat, a late tier re-read, a door that renders the effort word differently —
        // this is the line that says where the bytes part, so the cost of a moved prefix is never
        // again only a slow turn.
        self.watch_prompt_prefix();
        // Guidance from a build this session was not seated with, said here rather than carried
        // onto: the conversation keeps its bytes and the fold takes the new ones. It joins the
        // opening rows the same way the note news does, before the words that started the turn.
        if let Some(said) = self.rules_move_news() {
            self.trail.say(Speaker::Agent, &said, Some(Instant::now()));
            match items.iter_mut().find(|row| is_restart_notice(row)) {
                Some(row) => append_as_a_paragraph(row, &said),
                None => items.insert(0, agent_said(&said)),
            }
        }
        // What moved under the first turn's context since it was sent: said here, before the words,
        // because the text up there is in the server's cache and is never rewritten.
        let late = self.late_news();
        if let Some((said, _)) = &late {
            self.trail.say(Speaker::Agent, said, Some(Instant::now()));
            match items.iter_mut().find(|row| is_restart_notice(row)) {
                Some(row) => append_as_a_paragraph(row, said),
                None => items.insert(0, agent_said(said)),
            }
        }
        // What the operator sent while that was getting ready goes on top of these rows, in the
        // order they typed it and after the words that opened this turn. Taken here rather than inside
        // the carry, because the carry does not know that this turn's own prompt comes first.
        if reprefilling {
            items.extend(self.ride_the_carry().into_iter().map(|(_, item)| item));
        }
        // What these rows deliver (`intents::Marks`): the words deliver the intents the door
        // named, and what was KEPT while nothing could hear it goes after them, marked as stored.
        // Read here, where the opening rows are in their final order and their indices are known.
        self.append_what_was_kept_after(&mut items);
        self.begin_turn_clock(letibot_sessionlog::event::now_ms());
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session.append_items(&self.engine, &items, &mut sink)?;
        self.reconcile(&mut sink, &items);
        let told = late.map(|(_, told)| self.late_told = told).is_some();
        self.persist()?;
        if told {
            self.pin_late();
        }
        opened(self);
        self.name_from_first_message();
        let out = self.run_rounds();
        self.note_turn_ended(&out);
        out
    }

    /// Marks a turn's rounds over on the watcher set's read record, so the plan check's grace can tell this turn's deliveries from older ones.
    /// Only a turn that finished on its own rings the wake of a held result: a stop asked for quiet, a failure has no waiter.
    pub(crate) fn note_turn_ended(&self, out: &Result<Reply, HarnessError>) {
        // Swapped rather than read: one turn, one answer, and a stop taken during the next turn is the next
        // turn's. The stop comes from the steering and not from `out` because a stopped turn is reported as a
        // turn failure, which would otherwise be indistinguishable from one that broke.
        let how = match (self.stopped.swap(false, Ordering::SeqCst), out.is_ok()) {
            (true, _) => crate::jobwatch::TurnEnd::Interrupted,
            (false, true) => crate::jobwatch::TurnEnd::Done,
            (false, false) => crate::jobwatch::TurnEnd::Failed,
        };
        if let Some(w) = &self.job_watch {
            w.turn_ended(how);
        }
    }

    /// Give an unnamed session a name, once, from the message that opened it: the defect in deriving a title is
    /// the CHANGING and not the deriving, so this can never fire again once a title is set. It is a default, not
    /// a decision, since `/rename` overwrites it.
    fn name_from_first_message(&mut self) {
        if !self.cfg.title.is_empty() {
            return;
        }
        // Read, not remembered: a head can name this session through the registry at any moment, so a
        // derivation trusting `cfg.title` would overwrite the name the operator had just typed with words from a
        // message they sent before it.
        if let Some(store) = &self.store
            && let Ok(Some(t)) = store.title(&self.cfg.session_id)
        {
            self.cfg.title = t;
            return;
        }
        // Only a person's or a seat's own row names the session: the harness opens turns with
        // Agent rows (a room digest, a `[meanwhile]` batch, a monitor notice), which would name
        // the session after a notice instead of the brief that came after it.
        let first_user = self.session.items.iter().find_map(|i| match i {
            TranscriptItem::User {
                parts,
                speaker:
                    letibot_transcript::Speaker::Operator
                    | letibot_transcript::Speaker::Peer { .. },
            } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } => Some(text.as_str()),
                _ => None,
            }),
            _ => None,
        });
        let Some(text) = first_user else { return };
        let base = derive_title(text);
        if base.is_empty() {
            return;
        }
        let title = match &self.store {
            Some(store) => match store.name_default(&self.cfg.session_id, &base) {
                Ok(Some(t)) => t,
                // A name appeared between the read above and now; it stays.
                Ok(None) => return,
                Err(e) => {
                    // Not fatal and not silent: an unnamed session is usable, and a
                    // store that refused a title is a fact about the store.
                    self.hub.warn(
                        "title_not_stored",
                        format!("this session could not be named in the store: {e}"),
                    );
                    return;
                }
            },
            None => base,
        };
        self.cfg.title = title.clone();
        self.hub
            .publish(letibot_sessionlog::SessionEvent::SessionRenamed {
                title: title.clone(),
            });
        self.new_title = Some(title);
    }

    /// A title this harness has just derived, for the daemon to put in the registry: the harness holds no
    /// registry, so handing the title over is what lets a `Harness` be built in a test with nothing but a `Hub`.
    pub fn take_new_title(&mut self) -> Option<String> {
        self.new_title.take()
    }

    /// Rename this session: the store, the log and this harness's own config.
    pub fn rename(&mut self, title: &str) -> Result<(), HarnessError> {
        if let Some(store) = &self.store {
            store
                .rename_unique(&self.cfg.session_id, title)
                .map_err(|e| HarnessError::Store(e.to_string()))?;
        }
        self.cfg.title = title.to_string();
        self.hub
            .publish(letibot_sessionlog::SessionEvent::SessionRenamed {
                title: title.to_string(),
            });
        self.new_title = Some(title.to_string());
        Ok(())
    }

    /// Name the worktree and branch this session's work must end up on - a `task_start`
    /// child's, set by its spawn. `None` clears it. See [`deliverable`].
    pub fn set_deliverable(&mut self, d: Option<deliverable::Deliverable>) {
        self.deliverable = d;
    }

    /// A turn's rounds, and what is left of its steering when they end: the rounds hand back whatever
    /// a failed or interrupted one had taken from the hub, and the next round's greedy poll takes it. When the
    /// turn is over an interrupt is spent, another session's message becomes a row, and everything else stays.
    pub(crate) fn run_rounds(&mut self) -> Result<Reply, HarnessError> {
        // The clock starts here for a door that appends no rows of its own: the operator's `!` line is already
        // on the log when it asks for its turn. A no-op when `submit_items_then` started it, which is every other
        // door; a door that finds nothing to say must not start it at all.
        self.begin_turn_clock(letibot_sessionlog::event::now_ms());
        self.sync_immediate_modes();
        self.follow_its_parent();
        let out = self.rounds();
        if out.is_ok() {
            self.retry_request = None;
        }
        let (unread, left) = {
            let mut held = self.handed_back.lock().unwrap_or_else(|e| e.into_inner());
            held.retain(|m| !m.urgent);
            // A session's message comes out of the carried set, because it is about to be a row. Nothing else
            // re-offers it, so leaving it here is the one way a parent's words could be read twice.
            let mut unread: Vec<SteeringMessage> = Vec::new();
            held.retain(|m| match m.from_session.is_some() {
                true => {
                    unread.push(m.clone());
                    false
                }
                false => true,
            });
            (unread, held.len())
        };
        for m in &unread {
            if let Err(e) = self.keep_the_words_it_never_read(&m.text) {
                // Not fatal: the words are still on this session's log, and the turn's outcome is what the caller
                // waits for. Said, because a row that was not written is a row a later reader will not find, and
                // put back, so the next turn's greedy poll carries them as the injection they would have been.
                self.handed_back
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(m.clone());
                self.warn(
                    "message_not_stored",
                    format!(
                        "a message from another session was not written into this session's \
                         transcript: {e}. It is on this log, and it rides the next turn instead."
                    ),
                );
            }
        }
        if left > 0 {
            self.hub.warn(
                "steering_carried",
                format!(
                    "{left} message(s) that reached this turn while it ran were not read by \
                     the model before it ended; they go in at the start of the next turn."
                ),
            );
        }
        out
    }

    /// Whether the last turn ended on a provider failure whose request `/retry` kept.
    pub(crate) fn has_failed_turn(&self) -> bool {
        self.retry_request.is_some() || self.claude_capped()
    }

    /// Continue the failed turn by asking its last request again as it stood - no user
    /// row, notice row or steering text - on the session's current model.
    ///
    /// A Claude Code turn stopped at its cap has no request to repeat: Claude Code holds the
    /// conversation, so it is told to go on, in a row that says so.
    pub fn retry_failed_turn(&mut self) -> Result<Reply, HarnessError> {
        if self.claude_capped() {
            return self.claude_go_on();
        }
        let Some(req) = self.retry_request.clone() else {
            return Err(HarnessError::Setup(
                "there is no failed turn to retry: the last turn did not end on a provider \
                 failure, so nothing was kept to ask again"
                    .into(),
            ));
        };
        self.retry_round = Some(req.clone());
        self.engine.reuse_turn_id = req.turn_id.clone();
        self.retry_quiet = true;
        let out = self.run_rounds();
        self.retry_quiet = false;
        self.engine.reuse_turn_id = None;
        self.retry_round = None;
        if out.is_ok() {
            self.retry_request = None;
        }
        self.note_turn_ended(&out);
        out
    }

    /// The failed request's snapshot, keeping the SHAPE that round used - and not its
    /// output cap, which is the next round's own budget to choose. See [`RetryRequest`].
    fn retry_snapshot(&self, retry: Option<&RetryRequest>) -> RetryRequest {
        RetryRequest {
            system: retry
                .map(|r| r.system.clone())
                .unwrap_or_else(|| self.provider_system()),
            tools_json: retry
                .map(|r| r.tools_json.clone())
                .unwrap_or_else(|| self.prefix.tools_json.clone()),
            thinking: retry.map(|r| r.thinking).unwrap_or(self.engine.thinking),
            turn_id: (!self.last_turn_id.is_empty()).then(|| self.last_turn_id.clone()),
        }
    }

    /// A message this turn never read, made a row anyway: the one path on which a parent's words could reach a
    /// child's queue and leave no record. A child may never run another turn, and the row is what makes the
    /// exchange visible, so the words are appended as the item the injection would have been.
    fn keep_the_words_it_never_read(&mut self, said: &str) -> Result<(), HarnessError> {
        let item = TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text {
                text: said.to_string(),
            }],
        };
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, std::slice::from_ref(&item), &mut sink)?;
        self.reconcile(&mut sink, std::slice::from_ref(&item));
        self.persist()?;
        self.hub.warn(
            "message_carried",
            format!(
                "a message from another session reached this turn while it ran and the turn \
                 ended before the model read it; it is in the transcript now, so the next turn \
                 reads it there: {said}"
            ),
        );
        Ok(())
    }

    /// A turn needs somewhere to go, and a key to get there: the two refusals `rounds`
    /// makes before it drains anything the operator typed.
    fn the_turn_has_somewhere_to_go(&mut self) -> Result<(), HarnessError> {
        // The key first, before anything is drained or sent. A provider with no key
        // is asked for one here; a refusal returns before the turn takes the operator's
        // message, so nothing they typed is spent on a turn that could not run.
        if self.key_wanted.is_some() {
            self.obtain_key(None)?;
        }
        // And no model at all is said at the same point: a daemon with no GGUF and no provider has nothing a turn
        // can go to, since its server would be sent byte ids it cannot read. The head opens its chooser before
        // this; this is the floor under a head that did not, and it names the verb that ends it.
        if self.provider.is_none() && self.engine.vocab().is_bytes() {
            return Err(HarnessError::Setup(NO_MODEL_CHOSEN.to_string()));
        }
        Ok(())
    }

    /// The wall, checked between two rounds rather than only at a turn's boundary: the round that
    /// cannot fit with its own reserve compacts FIRST and runs, and a wall no round-sized compaction
    /// can clear stops the turn, which is the honest half a `Harness` can do alone.
    fn stop_the_turn_at_the_wall(&mut self, round: usize) -> Result<(), HarnessError> {
        // Widened: first the door itself. `providers.toml` may say another address, key or
        // window than the one this session started on - a door moved behind a router after the
        // start, or widened, or narrowed - and the round below plans against whatever
        // `context_window` holds and posts to whatever client `provider` holds. One `stat` when the
        // file has not moved; the next round is the file's.
        self.follow_door();
        self.follow_leticode();
        // The wall can arrive MID-TURN, and the turn boundary is too late: a tool result between rounds can put
        // the conversation past `n_ctx` and lose the next round whole. Round 0 is checked against the window.
        let now = (!self.compacting).then(|| self.measure_resident());
        // Not on an estimate of a folded base, at round 0, on a metered session: that count is the fork's
        // re-based estimate, and the one round that would replace it with the provider's is this one. Stopping on
        // the estimate is a wall nothing could measure its way out of; if the provider counts it over, it says so.
        let unmeasured_base = round == 0
            && self.provider.is_some()
            && self.cfg.wall.awaiting_on(&self.session.transcript_id);
        if !self.compacting
            && !unmeasured_base
            && let Some(window) = self.cfg.planning_window()
            && self.cfg.auto_compact
            && !self.cfg.wall.is_stuck()
        {
            let resident = self.sent_len();
            let prefix = self.session.prompt_prefix_len() as u64;
            // The reserve is the ROUND's, not the turn's: the tool results already in hand plus what
            // this door may generate (see `Config::round_reserve`). A turn's sixteenth was measured
            // smaller than one round - 21,457 tokens against 16,384 - and the round after it
            // generated straight into the window.
            let pending = self.pending_since_the_last_round();
            let reserve = self.cfg.round_reserve(pending);
            if wall_stops_this_round(
                round,
                resident,
                prefix,
                reserve,
                window,
                self.cfg.wall_basis(),
            ) {
                // And a round that cannot fit compacts FIRST, then runs: the reserve exists so a
                // big round does not generate into the window, and losing the round to a turn-ending
                // stop is the half this closes. Only where the ROUND is what did not fit - a
                // conversation already within a turn's headroom of the window keeps the established
                // path, where the turn ends, the tail's compaction runs and the continuation re-runs
                // the round with what the turn had in hand.
                let only_the_round = !super::wall::wall_stops_round(
                    round,
                    resident,
                    prefix,
                    self.cfg.headroom(),
                    window,
                );
                if only_the_round {
                    // The round that cannot fit folds first: the wait is measured from this wall, and
                    // the fold this door runs is its own.
                    let (w_shown, _) = self.cfg.shown_wall();
                    let r_shown = self.measure_resident().tokens;
                    let unit = self.token_unit();
                    self.hit_the_wall("mid-turn", round, r_shown, w_shown, unit);
                    self.compact_if_at_the_wall();
                    // Measured again: the fork moved the base, and a compaction that freed enough
                    // is the round's permission to run. Anything else - a fold that did not help, a
                    // refusal, a stood-down controller - falls through to the stop below.
                    let after = self.measure_resident();
                    let resident = self.sent_len();
                    if !self.compacting
                        && !self.cfg.wall.is_stuck()
                        && !wall_stops_this_round(
                            round,
                            resident,
                            prefix,
                            self.cfg.round_reserve(self.pending_since_the_last_round()),
                            window,
                            self.cfg.wall_basis(),
                        )
                    {
                        eprintln!(
                            "  {}: round {round} runs on the base the compaction just made: {} of \
                             {window} ledger tokens, less than the reserve it needs",
                            self.cfg.session_id, after.tokens,
                        );
                        return Ok(());
                    }
                }
                // In the units the operator's header shows, and the count the decision was made on. The ledger's
                // own figures are named once at the end, because three conversions in one sentence is not a sentence.
                let (w, _) = self.cfg.shown_wall();
                let h = if self.cfg.scale().is_none() && self.provider.is_some() {
                    reserve
                } else {
                    self.cfg
                        .shown_ledger_tokens(reserve, self.engine.vocab().is_bytes())
                };
                let r = now.map(|n| n.tokens).unwrap_or(resident);
                let unit = self.token_unit();
                let here = self
                    .provider
                    .as_ref()
                    .map(|p| format!("{}/{}", p.name(), p.model()))
                    .unwrap_or_default();
                let also = if let Some(model) = self.cfg.carried_note() {
                    // An estimate, named as one: the last round's count (taken before the switch) rolled forward by
                    // four bytes a token, and not a number anything has confirmed for the model answering now.
                    format!(
                        " ({model}'s last round counted this conversation, plus four bytes a \
                             token for what has been appended since: no round has run on {here} \
                             yet, and one round here replaces the estimate)"
                    )
                } else if self.cfg.tokens_are_converted() {
                    format!(
                        " (counted as the provider counts them; this box's own \
                             ledger says {resident} of {window}, and it over-counts \
                             because it holds the reasoning the provider is not sent)"
                    )
                } else if self.cfg.tokens_are_unscaled() {
                    // The switch window, named rather than presented as measured: no round has run on this model
                    // yet, so the count is this box's own ledger at four bytes a token.
                    format!(
                        " (estimated: four bytes a token of this box's own ledger, since no \
                             round has run on {here} yet. One round sets how it counts)"
                    )
                } else {
                    String::new()
                };
                // Read ONCE, here, and carried into both the warning and the failure: the sentence
                // about committed work is git's answer at the moment of the wall, not this daemon's
                // claim about the turn. A wall reached with 28 files uncommitted has been reported
                // as *everything so far is committed*.
                let work = Worktree::of(std::path::Path::new(&self.cfg.workspace));
                self.hub.warn(
                    "context_wall",
                    format!(
                        "stopping this turn after {round} round(s): {r} of {w} \
                             {unit} are resident and the next round needs {h} free{also}. \
                             {} The session compacts before the next turn — this is the wall, \
                             not a failure of the work.",
                        work.said()
                    ),
                );
                // And it names the session, for the reason the `compacting:` line does: one log file that every
                // daemon appends to, so without an id *which* session met the wall is unreadable. Fourteen bytes
                // make the pair a measurement rather than an adjacency.
                let session_id = &self.cfg.session_id;
                eprintln!(
                    "  {session_id}: context wall: stopped after {round} round(s) at {r} of {w} \
                         {unit} ({resident} of {window} ledger tokens)"
                );
                self.hit_the_wall("round-stop", round, r, w, unit.clone());
                return Err(HarnessError::ContextWall {
                    rounds: round,
                    resident: r,
                    window: w,
                    unit,
                    ledger: (resident, window),
                    work,
                });
            }
        }
        Ok(())
    }

    /// The rows a brief is checked against: this session's plan and its relatives' - a parent's
    /// and a child's board are the same tree's work, which is what "somebody is already doing
    /// this" spans. A storeless session still has its own board, so it is scored against that.
    fn open_rows(&self) -> Vec<crate::waits_offer::OpenRow> {
        let mut out: Vec<crate::waits_offer::OpenRow> = Vec::new();
        for item in self.todos.snapshot() {
            if crate::waits_offer::open(&item) {
                out.push(crate::waits_offer::OpenRow {
                    owner: "this session".into(),
                    content: item.content,
                });
            }
        }
        let Some(store) = &self.store else {
            return out;
        };
        let mut kin: Vec<(String, String)> = Vec::new();
        let kin_briefs = self
            .session_registry
            .kin(&self.cfg.session_id, self.cfg.parent_session_id.as_deref());
        for b in kin_briefs {
            let child = b.parent_session_id.as_deref() == Some(self.cfg.session_id.as_str());
            let parent = self.cfg.parent_session_id.as_deref() == Some(b.session_id.as_str());
            if child || parent {
                kin.push((
                    b.session_id.clone(),
                    letibot_tools::builtins::task::subagent_label(Some(&b.slug), &b.session_id),
                ));
            }
        }
        for (id, owner) in kin.into_iter().take(KIN_MAX) {
            for item in store.todos(&id).unwrap_or_default() {
                if crate::waits_offer::open(&item) {
                    out.push(crate::waits_offer::OpenRow {
                        owner: owner.clone(),
                        content: item.content,
                    });
                }
            }
        }
        out.truncate(ROWS_MAX);
        out
    }

    fn rounds(&mut self) -> Result<Reply, HarnessError> {
        if self.cfg.engine == crate::claude_engine::Engine::Claude {
            return self.claude_rounds();
        }
        if self.cfg.engine == crate::claude_engine::Engine::Codex {
            return self.codex_rounds();
        }
        self.the_turn_has_somewhere_to_go()?;
        // Held for the whole turn: a tool call longer than the idle TTL is still a turn in flight.
        let _beat =
            crate::reap_pass::LeaseBeat::start(self.cfg.store_at().as_ref(), &self.cfg.session_id);
        // How many times this turn has asked again after a refused key. Bounded, so a
        // provider that refuses every key does not hold the worker in a loop of cards.
        let mut key_asks = 0usize;
        let mut metrics = Vec::new();
        let mut tool_calls = 0usize;
        let mut truncated = false;
        // The intent check nudges once per user turn, and the bound is the point: continuing means the answer
        // turn is not the end of the loop, and what it must not become is a loop where the harness argues with
        // the model. One is the error signal, two is the harness insisting, and an explanation is a real answer.
        let mut nudges_left = 1usize;
        // The `steer_` input's `after`, taken once per turn: the mark a compaction's fork leaves
        // describes the TURN that follows it, not one round of that turn.
        let mut after_a_record: Option<letibot_plugin::steer::After> = None;
        // And a worktree child about to finish with its work outside its branch: the same budget of one, told
        // what is uncommitted once, and then its answer stands, with the parent's completion carrying the line if
        // the tree is still dirty.
        let mut end_of_work = deliverable::EndOfWork::new();
        // And a model that stops because its context is full when it is not: the same budget, one line telling it
        // the measured fill and then a warning to the operator rather than a second line. Gated by a measurement
        // and not by the prose heuristic.
        let mut context_check = crate::context_claim::Check::new().with_tier(self.cfg.tier());
        // The encoder for whether this turn is getting anywhere, per user turn because already-seen is a claim
        // about THIS turn: a file read earlier is a legitimate thing to read again. `max_tool_rounds` below is the
        // backstop it demotes.
        let mut progress = crate::progress::ProgressDetector::new(self.cfg.stall_rounds);
        // The turn's standing-notes offers: per ROUND for the round's own offer and per SESSION for the memory,
        // since a note never read won the same slot turn after turn. `recall` reads back what this session was
        // offered, from the log.
        let project_logs = self.cfg.project_logs();
        let mut offers = crate::notes_offer::Offers::new()
            .with_tier(self.cfg.tier())
            .with_project(&project_logs);
        offers.recall(&self.cfg.daemon_logs(), &self.cfg.session_id);
        // The turn's skill offers, by the same delivery and the same memory: a name in the tail, once
        // per session, settled against the round's own `skill` loads.
        let seat_tools = super::open::skill_seat(&self.runtime.registry.names());
        let mut skill_offers = crate::skills_offer::Offers::new()
            .with_tier(self.cfg.tier())
            .with_wordfreq(self.cfg.wordfreq.clone())
            .with_seat(seat_tools.iter(), self.cfg.skills_never_offer().iter())
            .with_project(&project_logs);
        skill_offers.recall(&self.cfg.daemon_logs(), &self.cfg.session_id);
        // And the tree's open rows, offered when the brief in hand is one of them: a row somebody
        // already holds is a wait, and spawning a child to redo it is what that line saves.
        let mut waits = crate::waits_offer::Offers::new().with_tier(self.cfg.tier());
        waits.recall(&self.cfg.daemon_logs(), &self.cfg.session_id);
        // And the work the repository has already done, by the same delivery: a commit subject or a
        // settled entry that says the brief is finished is a package nobody should write twice.
        let mut done = crate::done_offer::Offers::new().with_tier(self.cfg.tier());
        done.recall(&self.cfg.daemon_logs(), &self.cfg.session_id);
        // Read once per turn, not per round: the log is a fork, and a turn cannot change history.
        // Only read when the box has an embedder, so a box without one forks nothing.
        let done_records = match self.cfg.embedder.get().is_some() {
            true => crate::done_offer::records(
                &self.cfg.logs_for(&self.cfg.session_id),
                &self.cfg.workspace,
            ),
            false => Vec::new(),
        };
        // And the index of turns the prompt no longer carries, for "remember we did that?", with the
        // two tools that reach them. Built once per turn, and not without `transcript`: a hint naming
        // a tool the seat lacks costs a round on a refusal.
        let mut recall = crate::recall_offer::Offers::new()
            .with_tier(self.cfg.tier())
            .with_tools(seat_tools.iter());
        recall.recall(&self.cfg.daemon_logs(), &self.cfg.session_id);
        if recall.seated() && !self.compacting && !self.cheap_turn && self.cfg.offers_recall() {
            let model = self
                .cfg
                .embedder
                .get()
                .map(|e| e.model())
                .unwrap_or_default();
            let built = crate::recall_index::build(
                self.store.as_ref(),
                &self.cfg.workspace,
                Some(&self.session.transcript_id),
                &model,
                self.cfg.tier().as_ref(),
            );
            recall.units(built.units, built.vectors);
        }
        // The bodies this session was STARTED with are not news to it. The ones its own rounds load
        // are read per round, below, because they are in the transcript only once that round ran.
        skill_offers.skip_names(self.cfg.skills.iter());
        // A policy skill this session was already given is read back off the transcript, so a
        // restored session is not handed the rules a second time.
        self.policy_held.seed(&self.session.items);

        let mut retry = std::mem::take(&mut self.retry_round);
        let backstop = round_backstop(self.cfg.max_tool_rounds);
        for round in 0..backstop {
            // The daemon this session runs in is leaving for its scope's age and asked every turn
            // to end at its OWN next round boundary (see `Sessions::ask_turns_to_break_for_age`).
            // This is that boundary: no call has gone out for this round, so nothing is cut in
            // half, and the rows this turn wrote are already in the store. A round that never ends
            // never reaches this line and is left to the scope's bound, which is the wedge it
            // exists for.
            if let Some(why) = self.session_registry.boundary_break() {
                self.hub.warn("scope_age_break", why.clone());
                return Err(HarnessError::DaemonRestart { said: why });
            }
            let round_retry = retry.take();
            let retrying = round_retry.is_some();
            self.stop_the_turn_at_the_wall(round)?;
            // A switch asked for while a call was in flight, answered or promoted since the last
            // read: at a boundary, `now` and `next-round` are both the next call.
            if self.read_the_asked_switch(ReadAs::Boundary)? {
                // The new model's window may be the smaller: the wall is the existing door's.
                self.stop_the_turn_at_the_wall(round)?;
            }
            // The card's facts, as of this round.
            self.note_switch_facts();
            // Every round is activity: a package runs its whole brief as one turn, and a lease
            // moved only when a turn ended let the idle reaper close a session mid-turn.
            if let Some(store) = &self.store {
                let _ = store.touch_owner(&self.cfg.session_id, letibot_metrics::now_ms() as i64);
            }
            // This sink holds the round's ending, because the round's end and the turn's end are two
            // facts and this loop is the only place that decides the second (see `CapturingSink`).
            let mut sink = CapturingSink::holding_the_rounds_end(self.hub.clone());
            // And this round's prefill frames, windowed: the one measurement of a door that reports
            // no `prompt_ms` - a chat-completions door reports none - and the steady rate everywhere.
            let prefill_window = std::sync::Arc::new(std::sync::Mutex::new(
                letibot_sessionlog::prefill::PrefillWindow::new(),
            ));
            sink.note_prefill_to(prefill_window.clone());
            // This round's offers, filed as rows below. Not on a compaction turn,
            // where it would settle against calls the summary never made, nor on a cheap turn.
            if !self.compacting && !self.cheap_turn && !retrying {
                // The instruction files through the session's own backend, the project's notes from
                // the notes checkout.
                let notes =
                    crate::standing_notes::Reader::new(&*self.runtime.backend, &self.cfg.workspace)
                        .with_notes(self.cfg.project_notes());
                // One subject for all five offers, embedded at most once and only when words
                // leave the score undecided: the model's latest words, then the prompt and results.
                let shared = Some(
                    letibot_tools::similarity::bounded(&format!(
                        "{}\n{}",
                        crate::waits_offer::draft(&self.session.items),
                        crate::notes_offer::subject(&self.session.items)
                    ))
                    .to_string(),
                );
                offers.share_round(shared.clone());
                skill_offers.share_round(shared.clone());
                waits.share_round(shared.clone());
                done.share_round(shared.clone());
                recall.share_round(shared);
                offers.compose(
                    &notes,
                    &self.cfg.global_notes(),
                    &self.cfg.box_dirs,
                    &self.prefix.system,
                    &self.session.items,
                );
                // A child runs on a brief that names its skills; only `[skills] offer_children`
                // offers it more. Re-read each round so a loaded body is not offered again.
                if self.cfg.offers_skills() {
                    skill_offers.skip_loaded(&self.session.items);
                    skill_offers.observe(&self.session.items);
                    match self.shadow_skill_picks() {
                        // The shadow's during job decides while it is on and not paused.
                        Some((picks, shadow)) => {
                            skill_offers.adopt(&self.skills, &picks, &shadow);
                            let required = skill_offers.take_required();
                            self.deliver_required_policies(&required)?;
                        }
                        // The operator's newest row scores beside the subject: at the tail of a
                        // session a follow-up names the thing in one word the plan has buried.
                        None => {
                            let words = crate::recall_offer::operator_text(&self.session.items);
                            skill_offers.compose(
                                &self.skills,
                                &crate::skills_offer::subject(
                                    &self.session.items,
                                    &self.todos.snapshot(),
                                ),
                                Some(&words),
                            );
                        }
                    }
                }
                // The box's embedder answers for every caller, so its first failure is said ONCE
                // here - and each caller has already fallen back to its own words by then.
                if let Some(said) = crate::embeddings::fault_note(self.cfg.embedder.get()) {
                    self.warn("embeddings_unavailable", said);
                }
                if let Some(said) = skill_offers.fallback_note() {
                    self.warn("wordfreq_unavailable", said);
                }
                // The brief in hand is the person's prompt and the model's own latest words, which
                // is where a `task` call's prompt is written - the case this caller exists for.
                let brief = crate::waits_offer::draft(&self.session.items);
                let rows = self.open_rows();
                waits.compose(&rows, &brief);
                done.compose(&done_records, &brief);
                // The person's own words are the trigger and the subject is what they are doing:
                // a back-reference in a tool's output is nobody referring back. A package hears
                // nothing at all: its brief is the subject, and the project's past is not.
                if self.cfg.offers_recall() {
                    recall.compose(
                        &crate::notes_offer::subject(&self.session.items),
                        &crate::recall_offer::operator_text(&self.session.items),
                    );
                }
            }
            // Rows and not a request-only tail: a line sent once and then dropped is a changed
            // prefix, and the round after it re-sends and re-prefills the whole conversation. A
            // `/retry` asks again over the rows the failed round already filed.
            if !retrying {
                let mut lines = offers.tail();
                lines.extend(skill_offers.tail());
                lines.extend(waits.tail());
                lines.extend(done.tail());
                lines.extend(recall.tail());
                self.file_offer_lines(lines)?;
            }
            // Take the round again when the endpoint is what failed: an inner loop, so a retry does not spend a
            // `max_tool_rounds`, since it produced nothing. And `/models` is ANSWERED here but not APPLIED, because a
            // re-issued round carries the rest of the old turn, which a thinking-mode provider refuses.
            let (outcome, ladder) =
                self.take_the_round(round, &mut sink, &mut key_asks, round_retry.as_ref())?;
            // The outage this round was in, if any, is over, and it is said ONCE here where the count is final: a
            // round that ended on anything but an HTTP failure was answered, and a silent recovery is how somebody
            // spends an afternoon believing the endpoint is still down.
            self.settle_outage(!matches!(&outcome, Err(TurnFailure::Http(_))));
            // Before the match, deliberately: three of the four arms below leave this function, and the one that
            // matters most is the error that propagates. A failure whose turn id is only recorded on the success path
            // is a failure the daemon cannot name.
            self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
            let judged = self.judge_the_round(outcome, &ladder, round);
            let ok: TurnOk = match judged {
                Ok(RoundEnd::Go(ok)) => *ok,
                Ok(RoundEnd::Again) => continue,
                Ok(RoundEnd::Silent(m)) => {
                    sink.finish(false);
                    metrics.push(*m);
                    self.publish_jobs();
                    return Ok(Reply {
                        text: String::new(),
                        metrics,
                        rounds: round + 1,
                        tool_calls,
                        truncated,
                    });
                }
                Ok(RoundEnd::Yielded) => {
                    sink.finish_silent();
                    self.publish_jobs();
                    return Ok(Reply {
                        text: String::new(),
                        metrics,
                        rounds: round + 1,
                        tool_calls,
                        truncated,
                    });
                }
                Err(e) => {
                    if let HarnessError::Endpoint { .. } = &e {
                        self.retry_request = Some(self.retry_snapshot(round_retry.as_ref()));
                    }
                    return Err(e);
                }
            };

            // What this round appended, as the events announced it. A round can take more than one
            // attempt - a reply cut and asked for the rest of, an empty reply asked again, a switch
            // cancelling the call it interrupts, an endpoint failure retrying the round - and every
            // attempt's rows go to this same sink, so the sink's own announcements are the only
            // complete account of the round: the `TurnOk` describes the attempt that ended it.
            let appended = self.reconcile(&mut sink, &ok.items);
            // The last round's prompt size is the session's context size, and the row is the only place it survives
            // a restart. Measured every round and for a local session too, and paired with the ledger the PROMPT had
            // rather than the one after the reply, or the ratio is of two moments and mostly reasoning.
            let rendered_at = {
                let rows = self.session.ledger.rows();
                let after = ok.items.len() + ok.steering_applied.len();
                match rows.len().checked_sub(after) {
                    Some(0) => self.session.prompt_prefix_len() as u64,
                    // The anchor is the prompt as the next request would SEND, so a tool result
                    // a provider door carries capped counts capped, never at the stored row's size.
                    Some(n) => self.sent_len_at(n),
                    None => self.sent_len(),
                }
            };
            // The pair rides the rows' own commit: a second fsync per round for one UPDATE was the larger half of the
            // round's write volume.
            let context_carried = self.persist_rows(
                &mut |_, _| {},
                Some((
                    ok.metrics.prompt_tokens,
                    ok.metrics.cached_tokens,
                    rendered_at,
                )),
            )?;
            // The request this round sent carried tools or it did not, and that is what decides whether its thought
            // was part of the prompt the provider counted.
            let echoed = self.echoes_reasoning();
            if ok.metrics.prompt_tokens > 0 {
                // This round's own prefill rate, for the ONE line a later fold prints about what its
                // new base costs to read again. Only a round that actually processed tokens has
                // one: a prompt served whole from the cache measured nothing.
                //
                // The frames first, where the door sent any: `prompt_ms` is one average over a
                // whole prompt, so a short round under-reads a server still warming up (800 where
                // it runs at 2,000), and a chat-completions door reports no `prompt_ms` at all.
                let windowed = prefill_window
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rate();
                if let Some(rate) = windowed {
                    self.prefill_rate = Some(rate);
                } else if ok.metrics.prompt_processed > 0 && ok.metrics.prompt_ms > 0.0 {
                    self.prefill_rate =
                        Some(ok.metrics.prompt_processed as f64 * 1000.0 / ok.metrics.prompt_ms);
                }
                // The same two facts kept PER DOOR, for the bar a later round on this door draws
                // before the door has said anything: how much of this conversation it holds, and how
                // fast it reads. Where it sends no frames and reports no `prompt_ms` - the door the
                // estimate exists for - the only measurement left is its first byte's wait against
                // the tokens it had to read to get there.
                if let Some(door) = self.estimate_door() {
                    self.door_cache = Some((door.clone(), ok.metrics.cached_tokens));
                    let read = ok
                        .metrics
                        .prompt_tokens
                        .saturating_sub(ok.metrics.cached_tokens);
                    match windowed.or_else(|| {
                        (ok.metrics.prompt_processed > 0 && ok.metrics.prompt_ms > 0.0).then(|| {
                            ok.metrics.prompt_processed as f64 * 1000.0 / ok.metrics.prompt_ms
                        })
                    }) {
                        Some(rate) => prefill_estimate::learn_rate(&door, rate),
                        None if read > 0 => {
                            if let Some(ms) = ok.metrics.first_byte_ms {
                                prefill_estimate::learn(&door, read, ms);
                            }
                        }
                        None => {}
                    }
                }
                self.wall_anchor = Some(WallAnchor {
                    transcript: self.session.transcript_id.clone(),
                    ledger: rendered_at,
                    provider: ok.metrics.prompt_tokens,
                    measured: true,
                    scale: sent_scale(
                        &self.session.ledger,
                        &self.session.items,
                        &self.sent_sizes(),
                        rendered_at,
                        self.session.late_tokens().len() as u64,
                        ok.metrics.prompt_tokens,
                        self.provider.is_some(),
                        echoed,
                    ),
                });
                let was_unscaled = self.cfg.ledger_scale.is_none();
                self.cfg.ledger_scale = Some((rendered_at, ok.metrics.prompt_tokens));
                // The provider's own count of this conversation, input plus the output it generated, at
                // the ledger length that held both. A switch clears the ratio; this is what the wall's
                // estimate rolls from until the new model reports, so a switch is not a fold on bytes.
                self.reported = Some(crate::config::ReportedUsage {
                    transcript: self.session.transcript_id.clone(),
                    ledger: self.sent_len(),
                    tokens: ok.metrics.prompt_tokens + ok.metrics.predicted_tokens,
                });
                self.measure_resident();
                if was_unscaled && !self.counts_are_estimated() {
                    self.publish_settings_quietly();
                }
                // The measurement the wall controller waits for: the first round on a folded base is where did the fold
                // make room is answered, by the provider's own count. Not the summary turn's rounds, which count the
                // history being folded.
                if !self.compacting {
                    self.observe_wall(ok.metrics.prompt_tokens);
                }
            }
            // Persisted beside the count, so a restart recovers the pair instead of pairing the count with whatever
            // ledger it has then. Not fatal: a measurement a busy store refused must not end the whole turn, and the
            // next round writes a fresh one.
            if !context_carried && let Err(e) = self.persist_context(&ok.metrics, rendered_at) {
                eprintln!("  store: {e}");
                self.hub.warn(
                    "context_not_stored",
                    format!(
                        "this round's context size was not written to the session row: {e}. \
                         The turn goes on; the next round's measurement replaces it."
                    ),
                );
            }
            truncated |= ok.truncated;
            // A steering message injected at the step boundary is already in the
            // transcript, and its own `TranscriptAppended` came through the same
            // sink, so `reconcile` picked it up above.
            let calls: Vec<ToolCall> = appended
                .iter()
                .filter_map(|i| match i {
                    TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.clone()),
                    _ => None,
                })
                .flatten()
                .collect();
            let text = visible_text(&appended);
            // The offer is settled here, where the round's calls are known, and logged whichever way it went. A round
            // that ends the turn with no calls settles with an empty list, which is an untaken offer recorded as one.
            // A `/retry` composes no new offer, so it settles none.
            if !retrying {
                offers.settle(&self.cfg.daemon_logs(), &self.cfg.session_id, &calls);
                skill_offers.settle(&self.cfg.daemon_logs(), &self.cfg.session_id, &calls);
                waits.settle(&self.cfg.daemon_logs(), &self.cfg.session_id, &calls);
                done.settle(&self.cfg.daemon_logs(), &self.cfg.session_id, &calls);
                // On the record: a model that was told its brief looks done and went to look is how a
                // session ends a minute old with nothing built.
                if let Some(offer) = done.took() {
                    crate::start_record::say(format!(
                        "done offer taken on {}, score {:.3}",
                        offer.label, offer.score
                    ));
                }
                // The recall hint's take-up: the round's own `transcript`/`digest` call, matched on the
                // term the hint named. Logged either way, because the ratio is what tunes the floor.
                recall.settle(&self.cfg.daemon_logs(), &self.cfg.session_id, &calls);
            }
            // What the agent says it is doing, recorded before its calls are adjudicated: the sentence in front of its
            // tool calls is what the guard is missing when the operator's instruction names a goal rather than a file.
            // Never an authorisation and never citable.
            self.trail.claims(&text);
            self.meter_round(&ok.metrics, rendered_at);
            // The first token of a live round after a wall hit is what the wait was waiting for; a
            // summary round's token is the fold's, not an answer to the wall.
            if !self.compacting {
                self.meter_window_full(&ok.metrics, round);
            }
            metrics.push(ok.metrics);

            // The context claim, judged once per round against what the daemon measured, so the log has
            // every claim, and in the reasoning too. A claim found only there is told, never forced; a round
            // that asks to compact is judged, logged and quiet.
            let compacting = calls.iter().any(|c| {
                use letibot_tools::builtins::session_self::{COMPACT, RESEAT};
                c.name == COMPACT || c.name == RESEAT
            });
            let (context_claim, claim_in_reasoning) =
                match self.judge_context_claim(&mut context_check, &text, false, compacting) {
                    Some((line, facts)) => (Some((line, facts)), false),
                    None => {
                        let thought = reasoning_text(&ok.items);
                        match self.judge_context_claim(
                            &mut context_check,
                            &thought,
                            true,
                            compacting,
                        ) {
                            Some((line, facts)) => (Some((line, facts)), true),
                            None => (None, false),
                        }
                    }
                };

            // The round's ending, as the wire's `ends_turn`. A round that proposed calls has another
            // round owed to it; a round that proposed none is decided by the checks below, which are
            // this loop's own convergence and the only thing that knows whether the turn goes on.
            if calls.is_empty() {
                // Taken rather than read: `after` describes THIS turn, and a later turn begins on a
                // record only if something folded again between them.
                let after = *after_a_record.get_or_insert_with(|| self.after_the_fold());
                // A model that stopped because the context is full when it is not: first, ahead of the intent check,
                // since the excuse is usually why a promise was not kept. It goes through `append_notice`, because the
                // turn is over and the loop continuing is what makes it a correction rather than a report.
                let mut notices: Vec<(Facts, String)> = Vec::new();
                let mut goes_on = false;
                if context_claim.is_some() {
                    goes_on = !claim_in_reasoning;
                }
                // The turn's end, as one decision. The harness's two detectors run first, with per-turn budgets,
                // and a `steer_` layer's answer replaces theirs. The claim correction and a queued operator
                // message are not continue-or-stop decisions, and a cheap wake is never offered to a layer.
                if !goes_on && !self.cheap_turn {
                    let here = letibot_plugin::steer::Here {
                        continues_left: nudges_left,
                        interrupted: ok.truncated,
                    };
                    // Not on a round cut short: an interrupt is the turn being ENDED, and a nudge
                    // that continued it would be the harness overruling the stop.
                    let mut native: Option<String> = None;
                    let mut intent = None;
                    if !ok.truncated {
                        // The turn boundary the error signal is about: a turn ending with no tool call is a model that
                        // said it would start something and forgot. The diff runs before the reply leaves, on the rows
                        // just appended.
                        intent = (nudges_left > 0)
                            .then(|| self.close_the_turn(&ok.turn_id, &appended))
                            .flatten();
                        // The shadow's turn_end job, when on and answering, decides after the turn:
                        // the regex nudge is held for it and goes out only if the shadow falls back.
                        if self.shadow_takes_turn_end() {
                            self.shadow_held = intent.take();
                            self.submit_turn_end(&text);
                        }
                        native = intent.clone();
                        if intent.is_some() {
                            // The one continuation a turn has, spent where it always was.
                            nudges_left -= 1;
                        }
                        // The branch is the deliverable, after the intent check, so a turn that
                        // promised work and did not start it hears about the promise first.
                        if native.is_none() {
                            native = end_of_work.at_turn_end(self.deliverable.as_ref());
                        }
                    }
                    let decided = self.steer_at_the_turn_end(
                        TurnEnd {
                            reply: &text,
                            claim: &context_claim,
                            native: native.clone(),
                            intent,
                            stall_rounds: progress.stalled_run(),
                            after,
                        },
                        &here,
                    );
                    // One `Stop` ends the turn the harness would have carried on; `None` is the
                    // layer saying nothing the host can use, and the harness's own answer stands.
                    let said = match decided {
                        Some(letibot_plugin::steer::Decision::Continue(sentence)) => {
                            // A continuation the harness would not have taken is the turn's one
                            // continuation, so it spends the budget; one that repeats the
                            // harness's own leaves the harness's own accounting alone.
                            if native.is_none() {
                                nudges_left = 0;
                            }
                            Some(sentence)
                        }
                        Some(letibot_plugin::steer::Decision::Stop) => None,
                        None => native,
                    };
                    if let Some(said) = said {
                        notices.push((Facts::Steer, said));
                        goes_on = true;
                    }
                }
                // A message queued while the head was running is a prompt, not a footnote: the engine appends what it
                // finds at the step boundary, and a turn that made no tool call must not return with the message
                // answered by nobody. The loop continues, and a round with nothing queued returns below.
                if !goes_on && !ok.steering_applied.is_empty() {
                    goes_on = true;
                }
                // A claim in the reasoning does not continue the turn, so its line is only worth saying when something
                // else does: appended to a turn that then ended it is the last item in the transcript, read at the
                // head of the next, unrelated turn.
                if goes_on && let Some((steer, facts)) = &context_claim {
                    notices.insert(0, (facts.clone(), steer.clone()));
                }
                // Said from the decision rather than from the calls: a round nudged into another one is not
                // the turn's end, and a head told it was drew `Responded` and then `Responding` again.
                sink.finish(goes_on);
                // Through `append_notice` rather than the steering queue: the turn is over, and a message queued for
                // the next step boundary of a turn that has ended would arrive after the reply the operator waits for.
                // The loop continuing is what makes it a correction.
                for (facts, steer) in &notices {
                    self.append_notice(facts, steer)?;
                }
                if goes_on {
                    continue;
                }
                self.publish_jobs();
                return Ok(Reply {
                    text,
                    metrics,
                    rounds: round + 1,
                    tool_calls,
                    truncated,
                });
            }

            // A round that proposed calls is not the turn's end: the next one answers them.
            sink.finish(true);

            tool_calls += calls.len();
            let turn_id = ok.turn_id.clone();
            let (results, backgrounded) =
                self.run_the_rounds_calls(&calls, &turn_id, &mut progress);
            let round_verdict = progress.end_round();
            // An accepted compaction is the model handing the context to the harness, which is
            // what the line would ask of it: none for the rest of the turn either.
            if crate::context_claim::accepted_compaction(&results) {
                context_check.compaction_accepted();
            }
            self.after_the_round(
                &results,
                &turn_id,
                &appended,
                context_claim,
                &mut nudges_left,
            )?;

            // A backgrounded job gives the floor back to the OPERATOR, not to the model: ending only the `bash` call
            // handed control straight back, and the model's next move was a bounded wait. So the turn ends here, and
            // their prompt is not consumed as steering, so the worker answers it as a turn of its own.
            if backgrounded && self.hub.has_queued_prompt() {
                self.publish_jobs();
                return Ok(Reply {
                    text,
                    metrics,
                    rounds: round + 1,
                    tool_calls,
                    truncated,
                });
            }

            // The stop, and it is two-stage on purpose: one round before the bound the model is told what the
            // detector sees, so a turn that was working can say so and carry on, and only the next stalled round
            // stops it. Cutting a working turn has cost two sessions; one extra round costs one round.
            // The repeat breaker rides the same two stages, each once: told at the third call in a row, stopped
            // at the fourth, in its own words.
            if round_verdict == crate::progress::Round::Stalled {
                if progress.exhausted() || progress.repeats_exhausted() {
                    let evidence = if progress.exhausted() {
                        progress.evidence(round + 1, self.cfg.max_tool_rounds)
                    } else {
                        progress.repeat_evidence(round + 1, self.cfg.max_tool_rounds)
                    };
                    return Err(HarnessError::NoProgress { evidence });
                }
                if let Some(steer) = progress.nudge().or_else(|| progress.repeat_nudge()) {
                    let facts = Facts::Stall { rounds: round + 1 };
                    self.say_mid_turn(&facts, &steer);
                }
            }
        }
        // Unreachable while unbounded - `usize::MAX` rounds is not a number this
        // process reaches - and honest if the bound is ever set back.
        Err(HarnessError::LoopBound { rounds: backstop })
    }

    /// What happens once the round's results are in: they are appended in one batch, the gate's
    /// admissions are said after them, the doors a running turn holds shut are answered at this
    /// boundary, and the two corrections ride the next step - the intent diff and a context claim.
    pub(crate) fn after_the_round(
        &mut self,
        results: &[TranscriptItem],
        turn_id: &str,
        appended: &[TranscriptItem],
        context_claim: Option<(String, Facts)>,
        nudges_left: &mut usize,
    ) -> Result<(), HarnessError> {
        let bounded = self.bounded_items(results);
        let results = bounded.as_deref().unwrap_or(results);
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, results, &mut sink)?;
        self.reconcile(&mut sink, results);
        // Stored before the boundary's side work: the head run and the review pass can run for
        // minutes, and a row a head has already drawn must not live only in memory through them.
        self.persist()?;
        // And the calls this round's gate admitted without asking anybody, said after the results and never
        // between them: a notice between a call and its result closes the pairing window.
        self.flush_gate_admissions()?;
        self.flush_usage_notices()?;
        // And the door's price window, at the same boundary and for the same reason: a turn can run
        // across one, and the operator must see the expensive hours begin before its next call.
        self.flush_price();
        // A round can have started or ended a job; refill the mailbox now so a
        // pane opened mid-turn answers with this round's table, not last
        // round's. Cheap: the list is filtered before it is built.
        self.publish_jobs();
        // And a mode change the operator made while this turn was running: it sat in the queue until the turn
        // ended, so `/mode` moved nothing while the turn went on asking under the old point. Applied here, the
        // very next call is governed by it.
        self.apply_queued_mode();
        // And a tool the operator ran while this turn was running, which is what the door is FOR: the operator
        // drops the doc in and the next round of this same turn reads it, rather than waiting out a turn that can
        // run for minutes.
        self.apply_queued_head_run();
        // And the merge-queue reviews this session hosts, at the same boundary: they are work whose point is to
        // happen DURING a turn, and the door that would take them is the one this turn holds shut. One indexed
        // `SELECT` against a round that is a generation.
        let served = self.serve_reviews();
        if served > 0 {
            eprintln!(
                "  {} · reviews -> {served} gatekeeper(s)",
                self.hub.session_id()
            );
        }
        self.shadow_during_round();
        // The calls of this round have run; if the model revised its plan,
        // the store and the heads hear about it now, at the round boundary  -
        // not when the turn ends, which is after the work the plan describes.
        self.flush_todos()?;
        // A turn that ran tools also gets the diff, since a completion marked done while nothing succeeded is
        // just as much the error signal. It goes through the steering queue, because the loop is about to
        // generate again.
        if *nudges_left > 0
            && let Some(steer) = self.close_the_turn(turn_id, appended)
        {
            *nudges_left -= 1;
            self.say_mid_turn(&Facts::Steer, &steer);
        }
        // And a context claim made by a round that went on to call tools: the model is
        // still working, so the correction rides the step boundary like the nudge above.
        if let Some((steer, facts)) = context_claim {
            self.say_mid_turn(&facts, &steer);
        }
        Ok(())
    }

    /// The `ssh` calls this session has already made, each with the transcript row it is on
    ///. Read from the hub's retained rows, because a row is the text a call
    /// was: the operand is read out of it by the same reader the predicates use, and the call
    /// this round is running now is left out of its own history.
    fn earlier_ssh_calls(
        &self,
        current: &[ToolCall],
    ) -> Vec<letibot_tools::exec::predicate::SshCall> {
        ssh_calls_in(&self.hub.retained(), current)
    }

    /// The round's calls, each as its appended row. Independent calls run in one pool, whatever
    /// their access class; a barrier - a write, an exclusive tool, an unknown name - runs
    /// alone with the batches on either side of it waiting. Rows keep call order, because GLM's
    /// template sorts results by it and any other order rewrites cached bytes. Answers the rows
    /// and whether one gave the floor back to the operator. `pub(crate)` because the pooling is a
    /// property of this loop and its tests are elsewhere in the crate.
    pub(crate) fn run_the_rounds_calls(
        &mut self,
        calls: &[ToolCall],
        turn_id: &str,
        progress: &mut crate::progress::ProgressDetector,
    ) -> (Vec<TranscriptItem>, bool) {
        self.sync_immediate_modes();
        // The model proposed these calls at one moment, and a call a barrier held has spent that
        // wait before it began: the clock a foreground budget counts from.
        let proposed = Instant::now();
        // the ssh calls this session has already made, each with its
        // transcript row, so a `pgrep -f` that matches a client one of them left behind says
        // WHICH call it was (a `nohup` launcher lingers, and its argv is that call's operand).
        self.runtime.set_ssh_calls(self.earlier_ssh_calls(calls));
        let mut backgrounded = false;
        let mut results = Vec::with_capacity(calls.len());
        // The person's half of a question, held back until every result is in: a non-`tool` row closes
        // `pair_tool_calls`' answering window, so a `User` row inserted before the result makes the model read
        // *no result was recorded* beside the real one.
        let mut asked: Vec<TranscriptItem> = Vec::new();
        let batches = self.runtime.batches(calls);
        for (at, range) in batches.iter().enumerate() {
            // A call in the next batch is waiting for this one: its row says what it waits behind
            // rather than sitting `proposed` with no reason.
            if let Some(ahead) = calls.get(range.end - 1)
                && let Some(waiting) = batches.get(at + 1)
            {
                for call in &calls[waiting.clone()] {
                    self.tool_sink.emit(ToolEvent::Progress {
                        turn_id: turn_id.to_string(),
                        call_id: call.id.clone(),
                        note: format!("queued behind {}", ahead.name),
                    });
                }
            }
            let batch = &calls[range.clone()];
            // A parent that narrowed since the last batch governs this one.
            self.follow_its_parent();
            // The slot is emptied immediately before the batch runs, so nothing an earlier call left can be read
            // as this one's answer. A pooled batch holds no writes, and none of them fills it.
            self.asked.lock().unwrap_or_else(|e| e.into_inner()).take();
            let mark = self.hub.last_settled();
            // A command file's `allowed-tools` refuses a call before it reaches the tool.
            let refused: Vec<Option<String>> = batch
                .iter()
                .map(|c| {
                    self.turn_tools
                        .as_ref()
                        .and_then(|t| t.refusal(&c.name, &c.arguments))
                })
                .collect();
            let ran = self.run_this_batch(turn_id, batch, &refused, proposed);
            // Settled in call order whatever order the pool finished in.
            for (call, (r, started)) in batch.iter().zip(ran) {
                let mut item = self.settle_call(call, &r, started, progress, &mut asked);
                stamp_decision(&self.hub, &mut item, mark.as_deref());
                if matches!(
                    &item,
                    TranscriptItem::ToolResult {
                        outcome: letibot_transcript::ToolOutcome::Backgrounded { .. },
                        ..
                    }
                ) {
                    backgrounded = true;
                }
                results.push(item);
            }
        }
        results.extend(asked);
        self.hand_over_guidance(calls);
        (results, backgrounded)
    }

    /// One batch's calls, each on a thread of its own, at most `POOL_WIDTH` at once, answered in
    /// call order. A call still running at the session's threshold - counted from the proposal,
    /// and never one whose tool keeps its own clock (`bash`) - is moved to the background: the
    /// round answers it `Backgrounded` and the turn goes on, while the thread's own result reaches
    /// the model as a message when it ends.
    fn run_this_batch(
        &mut self,
        turn_id: &str,
        batch: &[ToolCall],
        refused: &[Option<String>],
        proposed: Instant,
    ) -> Vec<(letibot_tools::result::ToolResult, Instant)> {
        use letibot_tools::result::ToolResult;
        use std::sync::atomic::{AtomicBool, Ordering};
        let width = letibot_tools::runtime::POOL_WIDTH;
        let mut out: Vec<Option<(ToolResult, Instant)>> = (0..batch.len()).map(|_| None).collect();
        for (chunk_at, chunk) in batch.chunks(width).enumerate() {
            let base = chunk_at * width;
            if chunk_at > 0 {
                // Past the pool's width a call has no thread yet: it says what holds its slot.
                for (offset, call) in chunk.iter().enumerate() {
                    let ahead = batch[base - width + offset].name.as_str();
                    self.tool_sink.emit(ToolEvent::Progress {
                        turn_id: turn_id.to_string(),
                        call_id: call.id.clone(),
                        note: format!("queued behind {ahead}"),
                    });
                }
            }
            struct Pending {
                at: usize,
                call: ToolCall,
                late: Arc<AtomicBool>,
                started: Instant,
                deadline: Option<Instant>,
            }
            let started = Instant::now();
            let (tx, rx) = std::sync::mpsc::channel::<(usize, ToolResult, Instant)>();
            let mut pending: Vec<Pending> = Vec::new();
            for (offset, call) in chunk.iter().enumerate() {
                let i = base + offset;
                if let Some(why) = refused.get(i).cloned().flatten() {
                    let r = self.runtime.refuse(turn_id, call, &mut self.tool_sink, why);
                    out[i] = Some((r, started));
                    continue;
                }
                let detachable =
                    self.background_after.is_some() && !self.runtime.owns_its_clock(&call.name);
                let deadline = self
                    .background_after
                    .filter(|_| detachable)
                    .map(|d| proposed + d);
                let late = Arc::new(AtomicBool::new(false));
                let rt = Arc::clone(&self.runtime);
                let mut sink: Box<dyn ToolEventSink + Send> = Box::new(self.tool_sink.clone());
                let call_owned = call.clone();
                let turn = turn_id.to_string();
                let late_thread = Arc::clone(&late);
                let hub = Arc::clone(&self.hub);
                let me = self.cfg.session_id.clone();
                let tx = tx.clone();
                let ran_at = Instant::now();
                self.call_pool.spawn(move || {
                    // A call the round had queued when the operator stopped the turn is answered
                    // rather than begun: a turn that ended starts no new work. A call that
                    // had already begun is the tool's to end - `bash` leaves a background or kept
                    // job running and kills a turn-scoped one.
                    let stopped = rt.not_started_if_stopped(&turn, &call_owned, sink.as_mut());
                    let r = match stopped {
                        Some(r) => r,
                        None => rt.invoke_from(&turn, &call_owned, sink.as_mut(), proposed),
                    };
                    let ran_for = ran_at.elapsed();
                    if late_thread.load(Ordering::SeqCst) {
                        // The round answered this call with a `Backgrounded` row already: its
                        // result reaches the model as a message now that it has ended.
                        deliver_a_late_result(&hub, &me, &call_owned, &r, ran_for);
                    } else {
                        let _ = tx.send((i, r, ran_at));
                    }
                });
                pending.push(Pending {
                    at: i,
                    call: call.clone(),
                    late,
                    started: ran_at,
                    deadline,
                });
            }
            drop(tx);
            loop {
                if pending.is_empty() {
                    break;
                }
                // Whatever is past its deadline now moves to the background.
                let now = Instant::now();
                let overdue: Vec<usize> = pending
                    .iter()
                    .filter(|p| p.deadline.is_some_and(|d| d <= now))
                    .map(|p| p.at)
                    .collect();
                for at in overdue {
                    if let Some(p) = pending.iter().find(|p| p.at == at) {
                        p.late.store(true, Ordering::SeqCst);
                        let ran_for = now.saturating_duration_since(proposed);
                        let r = detached_result(&p.call, ran_for);
                        self.hub
                            .publish(letibot_sessionlog::from_tool_event(detached_event(
                                turn_id, &r,
                            )));
                        out[at] = Some((r, p.started));
                    }
                    pending.retain(|p| p.at != at);
                }
                if pending.is_empty() {
                    break;
                }
                let next_deadline = pending.iter().filter_map(|p| p.deadline).min();
                let msg = match next_deadline {
                    Some(at) => {
                        match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                            Ok(m) => Ok(Some(m)),
                            // The deadline passed: the sweep above takes it next turn.
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(()),
                        }
                    }
                    None => match rx.recv() {
                        Ok(m) => Ok(Some(m)),
                        Err(_) => Err(()),
                    },
                };
                match msg {
                    Ok(Some((at, r, ran_for))) => {
                        out[at] = Some((r, ran_for));
                        pending.retain(|p| p.at != at);
                    }
                    Ok(None) => {}
                    // A thread ended without an answer: answer its call rather than hang.
                    Err(()) => {
                        for p in pending.drain(..) {
                            out[p.at] = Some((no_answer_result(&p.call), Instant::now()));
                        }
                        break;
                    }
                }
            }
        }
        out.into_iter()
            .zip(batch)
            .map(|(slot, call)| slot.unwrap_or_else(|| (no_answer_result(call), Instant::now())))
            .collect()
    }

    /// One finished call made into its row: metered, the person's half of a question set aside, the
    /// plugin layer and `pr_watch` applied, and the progress detector fed.
    fn settle_call(
        &mut self,
        call: &ToolCall,
        r: &letibot_tools::result::ToolResult,
        started: Instant,
        progress: &mut crate::progress::ProgressDetector,
        asked: &mut Vec<TranscriptItem>,
    ) -> TranscriptItem {
        self.meter.tool(&self.cfg.session_id, r, started);
        let mut item = ToolRuntime::transcript_item(r);
        // A question the model asked is an exchange with a person, and the
        // person's half of it is theirs. The tool returns the answer; the
        // session writes it down, here, where every other result is appended.
        if call.name == ASK_USER_QUESTION {
            asked.extend(self.settle_asked(&mut item));
        }
        // A plugin layer sees the result before the model does ,
        // and before the harness's own intercept below: the layer is about what the
        // CALL produced, and `pr_watch`'s sentence is the harness's own reading of it.
        if let TranscriptItem::ToolResult {
            outcome, payload, ..
        } = &mut item
        {
            // A successful result only. A call that failed did nothing to react to,
            // and its result is the failure's own words - which the model has to read
            // exactly, not through a layer's opinion of them.
            let how = match outcome {
                letibot_transcript::ToolOutcome::Ok => Some(letibot_plugin::tool_result::OK),
                letibot_transcript::ToolOutcome::Backgrounded { .. } => {
                    Some(letibot_plugin::tool_result::BACKGROUNDED)
                }
                _ => None,
            };
            if let Some(how) = how {
                self.plugin_result(call, how, payload);
            }
        }
        // A pull request this call opened is watched from here on (`pr_watch`), and
        // the call's own result says so.
        if let TranscriptItem::ToolResult {
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload,
            ..
        } = &mut item
            && let Some((url, n)) = crate::pr_watch::opened(call, payload)
        {
            let said = self.watch_opened_pr(&url, n);
            payload.push_str(&said);
        }
        // The progress encoder reads the *rendered* result, which is the
        // string the model will actually get to read. Digesting anything
        // else would measure novelty the model never saw.
        if let TranscriptItem::ToolResult {
            outcome, payload, ..
        } = &item
        {
            progress.observe(call, outcome, payload);
        }
        item
    }

    /// The `AGENTS.md` of every directory this round's calls touched, for a subagent and once (see
    /// `crate::harness::guidance`). Said through the mid-turn queue: a row appended here would land
    /// between a tool call and its result.
    fn hand_over_guidance(&mut self, calls: &[letibot_transcript::ToolCall]) {
        if calls.is_empty() {
            return;
        }
        let root = self
            .runtime
            .backend
            .workspace_path()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.cfg.workspace.clone());
        let taken = self.guidance.take(&*self.runtime.backend, &root, calls);
        for (path, text) in taken {
            let lines = text.lines().filter(|l| !l.trim().is_empty()).count();
            let facts = Facts::Guidance {
                path: path.clone(),
                lines,
            };
            self.say_mid_turn(&facts, &crate::harness::guidance::notice(&path, &text));
        }
    }

    /// What a round's own failure means. Two arms carry a notice the model answers and the
    /// loop goes on; two end the turn - one of them as the wall the provider itself named, which is
    /// the only measurement of a session whose box set no window.
    fn judge_the_round(
        &mut self,
        outcome: Result<TurnOk, TurnFailure>,
        ladder: &letibot_http::retry::Ladder,
        round: usize,
    ) -> Result<RoundEnd, HarnessError> {
        let ok: TurnOk = match outcome {
            Ok(ok) => ok,
            // A cheap turn's silence is its expected end: a cap or a reasoning stop is not
            // argued with, and nothing was kept, so nothing is lost.
            Err(
                TurnFailure::EmptyLength { metrics, .. }
                | TurnFailure::UnfinishedReasoning { metrics, .. }
                | TurnFailure::BatchTruncated { metrics, .. },
            ) if self.cheap_turn => return Ok(RoundEnd::Silent(metrics)),
            Err(TurnFailure::Guard { trip, .. })
                if self.cheap_turn && trip.code == letibot_turn::PREFILL_STEERED =>
            {
                return Ok(RoundEnd::Yielded);
            }
            // Nothing was committed, so there is no tool-call row to answer and the notice is a user item. Bounded
            // by the engine's own salvage budget: the round after this one either succeeds or comes back as
            // `SalvageExhausted`.
            Err(TurnFailure::BatchTruncated { notices, .. }) => {
                self.append_notice(&Facts::Salvage, &notices.join("\n"))?;
                return Ok(RoundEnd::Again);
            }
            // The operator's own sentence, because it is the only one with evidence: three machine notices
            // produced three more empty turns, and one imperative line produced the work. So: no question and no
            // condition, naming the behaviour rather than the mechanism.
            Err(TurnFailure::EmptyLength { .. }) => {
                self.append_notice(
                    &Facts::Nudge,
                    "Your reply was all reasoning and nothing was kept. Make the tool call \
                     or give the answer now.",
                )?;
                return Ok(RoundEnd::Again);
            }
            // The turn stopped inside its own reasoning and said nothing. GLM's end-of-turn token doubles as a
            // nameable string, so this is self-inflicted, and the answer is the same shape as the arms above:
            // tell the model and let the loop run, bounded by the same salvage budget.
            Err(TurnFailure::UnfinishedReasoning { .. }) => {
                // this arm is the turn ending INSIDE its reasoning, not running out.
                self.append_notice(
                    &Facts::Nudge,
                    "Your reply ended inside reasoning with no output. Make the tool call \
                     or give the answer now.",
                )?;
                return Ok(RoundEnd::Again);
            }
            Err(TurnFailure::Http(e)) => {
                // A context-length refusal IS the wall: the provider owns the window and has said the prompt does
                // not fit, and every recovery `Sessions` has is gated on `ContextWall`. The error carries this
                // box's own counts and the warning names the provider's two beside them, never a blend.
                if let letibot_turn::HttpError::Status { body, .. } = &e
                    && let Some(refusal) = letibot_turn::context_length_refusal(body)
                {
                    let r = self.measure_resident().tokens;
                    let resident = self.sent_len();
                    let window = self
                        .cfg
                        .planning_window()
                        .or(self.cfg.context_window)
                        .unwrap_or(0);
                    let (w, h) = self.cfg.shown_wall();
                    let unit = self.token_unit();
                    let theirs = match (refusal.requested, refusal.limit) {
                        (Some(req), Some(lim)) => format!(
                            " The provider's own count: {req} tokens against a {lim} \
                             window."
                        ),
                        (Some(req), None) => {
                            format!(
                                " The provider's own count: {req} tokens; it did \
                                 not name its window."
                            )
                        }
                        (None, Some(lim)) => format!(
                            " The provider named a {lim}-token window but not this \
                             prompt's size."
                        ),
                        (None, None) => String::new(),
                    };
                    let no_window = if self.cfg.context_window.is_none() {
                        " This box has no --context-window set, so its own checks \
                             could not have seen this coming; the provider's refusal \
                             is the first measurement of this session's wall."
                    } else {
                        ""
                    };
                    let work = Worktree::of(std::path::Path::new(&self.cfg.workspace));
                    self.hub.warn(
                        "context_wall",
                        format!(
                            "stopping this turn after {round} round(s): the PROVIDER \
                             refused the prompt for length. This box counts {r} \
                             of {w} {unit} resident with {h} reserved for the next \
                             round.{theirs}{no_window} {} The session compacts before the next \
                             turn — this is the wall, not a failure of the work.",
                            work.said()
                        ),
                    );
                    eprintln!(
                        "  {}: context wall: the provider refused the prompt for \
                         length after {round} round(s) at {r} of {w} {unit} ({resident} \
                         of {window} ledger tokens)",
                        self.cfg.session_id
                    );
                    self.hit_the_wall("refused", round, r, w, unit.clone());
                    return Err(HarnessError::ContextWall {
                        rounds: round,
                        resident: r,
                        window: w,
                        unit,
                        ledger: (resident, window),
                        work,
                    });
                }
                // The whole account of the failure, not just the last call of it: the ladder knows how many times
                // it tried and for how long, so the ending is its sentence rather than one call's error under
                // `FAILED` with no count. The typed cause rides along, since `switch_back_notice` asks which 4xx.
                // A round whose door never sent a first byte is the bound's account and not the ladder's,
                // because the ladder counted none of those sends; that sentence names the setting.
                // A door that was not there at all is its own account: it names the address.
                return Err(HarnessError::Endpoint {
                    said: self
                        .connect_ending
                        .take()
                        .or_else(|| self.first_byte_ending.take())
                        .unwrap_or_else(|| ladder.ending(&e)),
                    cause: e,
                });
            }
            Err(e) => return Err(e.into()),
        };
        Ok(RoundEnd::Go(Box::new(ok)))
    }

    /// One round as the provider took it, plus the retry ladder. Endpoint failures retry here, not in `rounds`, since a retry produced nothing and must not spend a round.
    /// `key_asks` is the turn's refused-key budget, handed back.
    fn take_the_round(
        &mut self,
        round: usize,
        sink: &mut CapturingSink,
        key_asks: &mut usize,
        retry: Option<&RetryRequest>,
    ) -> Result<(Result<TurnOk, TurnFailure>, letibot_http::retry::Ladder), HarnessError> {
        // A prompt arriving while parked waits unsent: the provider's clock has not reached the reset,
        // and the prompt is already a row the reset's turn answers. A session moved off the parked model
        // owes nothing to its clock, so this round continues the parked turn and the park is lifted.
        let unparked = self.unpark_after_a_switch().is_some();
        if !unparked && let Some(said) = self.still_parked_on_the_door() {
            return Err(HarnessError::LimitParked { said });
        }
        if !unparked
            && let Some(park) = self.limit_park.clone()
            && park.until_ms > self.limit_now_ms()
        {
            return Err(HarnessError::LimitParked {
                said: format!(
                    "this session is paused until {} on the {} limit, so nothing was sent: the \
                     prompt above waits for the reset, and the daemon answers it then with the \
                     turn the limit stopped.",
                    park.until_words(),
                    park.model
                ),
            });
        }
        let mut tried_fallbacks: Vec<String> = Vec::new();
        // A limit's move taken up HERE rather than at the turn's end: the limit's own sentence,
        // which names the model it moved off and the reset. The round that hit the limit is asked
        // again on the new model ONCE - a second move, or a failure there, ends the turn naming
        // both halves rather than the last call's alone.
        let mut limit_rerun: Option<String> = None;
        // One steering per round, outside the retry loop. A failed attempt
        // hands what it took back to this value, and the retried attempt's greedy poll
        // must find it there; one built per pass dropped it on the floor. A retry re-asks
        // the failed request as it stood, so it takes no steering text at all.
        let mut steering = if self.retry_quiet {
            RoundSteering::None
        } else {
            let mut hub = self.steering();
            hub.opening = true;
            RoundSteering::Hub(hub)
        };
        // The ladder this turn walks, and the only thing that decides whether a round is taken again. It is
        // also what the turn's ending is said from, since the count and the waiting are nobody else's to
        // report and a failure with no count is the report this was written for.
        let mut ladder = letibot_http::retry::Ladder::new(
            letibot_http::retry::Policy::new(self.cfg.http_retries)
                .offline_for(self.cfg.http_offline_budget),
        );
        // How many of the LONG waits this round has taken - a rate limit that named no instant is
        // worth a few five-minute beats and not an afternoon. Bounded by `limit_retry_rounds`.
        let mut limit_retries = 0u32;
        // How many of the long waits after a spent ladder on a failing server this round has taken.
        let mut endpoint_waits = 0usize;
        // The operator's own door - a self-hosted provider or the local endpoint - is usually our
        // server restarting, so an outage is waited out instead of failing fast.
        let self_door = super::comeback::is_our_door(self.provider.as_deref(), &self.cfg);
        // How many times this round has been sent because the door never sent a first byte.
        // Its own count, and not the ladder's: see the arm under the failure.
        let mut first_byte_misses = 0u32;
        // Whether `endpoint_refused` has been said this round for an address the box cannot
        // reach at all. That class waits on the offline ladder, which can ask a hundred times in
        // an hour, and the sentence is said once.
        let mut refusal_said = false;
        // How many calls this round has made to an address with nothing behind it, and how
        // long it has waited between them. This is its own brief bound, not the ladder's 31 s and
        // not the self door's minute waits: nothing starts a listener by waiting.
        let mut unreachable_attempts = 0u32;
        let mut unreachable_waited = std::time::Duration::ZERO;
        // Whether the one "the model server is restarting" notice has been said this round.
        let mut restart_said = false;
        // Health probes this round has made, so each new wait does not start fast again.
        let mut probes = 0u32;
        // Set when a self door's wait ran out: the turn is parked on the door, not failed.
        let mut door_spent = false;
        // A self door answering `NoSlot`: its own backoff and bound, said once.
        let mut seat_attempts = 0u32;
        let mut seat_waited = std::time::Duration::ZERO;
        let mut seat_said = false;
        // The ending a spent bound decides, said by `judge_the_round` in place of the ladder's,
        // which counted none of these attempts. Cleared here so it cannot outlive this round.
        self.first_byte_ending = None;
        // And the same for a door that was not there at all.
        self.connect_ending = None;
        let outcome = loop {
            self.sync_immediate_modes();
            self.settle_queued_mode_asks();
            // An edited deadline is the next attempt's, not only the next round's.
            self.follow_leticode();
            // The operator's own line, answered before the attempt rather than after
            // it - the window they type in. What comes back says when the switch
            // takes; nothing about this attempt moves.
            if self.apply_queued_model() {
                // A when-word read at a boundary switched the session: the new window's wall is the
                // existing door's, before a call goes out against it.
                self.stop_the_turn_at_the_wall(round)?;
            }
            // And a card answered or a shortcut taken since the last read, through the same door.
            if self.read_the_asked_switch(ReadAs::Boundary)? {
                self.stop_the_turn_at_the_wall(round)?;
            }
            // A door already known not to pay is not worth a request. The vendor's refusal is kept
            // for the sentence; next is the same model on a sibling door inside this turn, or an
            // ending with nothing sent.
            //
            // A person's own prompt is the exception: it is the one call that can prove a top-up.
            // Every unbid turn - a child's, a continuation, a nag, a seat's line - is refused.
            if !self.a_person_opened_this_turn()
                && let Some((why, kept)) = self.a_door_that_cannot_pay()
            {
                match self.fall_back_from(&kept, &mut tried_fallbacks) {
                    Some(next) if self.take_the_fallbacks_move_now(&next) => {
                        // This turn is the round a fallback would be owed: the switch is made and
                        // the round is asked again here, so the continuation armed for it must not
                        // open a second turn that asks the same work twice.
                        self.take_fallback_continuation();
                        let notice = out_of_balance_notice(&why, &next);
                        self.hub.warn("model_fallback", notice);
                        // The new window's wall, before a call goes out against it: the same door a
                        // limit's move and a boundary switch use.
                        self.stop_the_turn_at_the_wall(round)?;
                        ladder = letibot_http::retry::Ladder::new(
                            letibot_http::retry::Policy::new(self.cfg.http_retries)
                                .offline_for(self.cfg.http_offline_budget),
                        );
                        continue;
                    }
                    _ => {
                        // A move that could not be taken now - an operator's own line took the
                        // pending switch - is not owed a continuation either, or the ending below
                        // would be followed by a turn the sentence never promised.
                        self.take_fallback_continuation();
                        // Published under this id: a stale one leaves the round running in the hub's
                        // view, and the head's spinner with it.
                        self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                        return Err(HarnessError::Endpoint {
                            said: format!(
                                "{why}, so this round was NOT sent: the daemon refuses at once \
                                 rather than spending a call on a bill that cannot be paid, and no \
                                 other door here serves that model. Nothing was recorded by the \
                                 round that did not happen; `/models` moves this session to a door \
                                 whose key can pay."
                            ),
                            cause: kept,
                        });
                    }
                }
            }
            // A door whose SERVER reports every seat working is not sent into. The count is
            // read there rather than from this daemon, because a fleet is several hosts driving one
            // box and the queue a round joins is inside the server, invisible to every head. The
            // wait says so on the trouble line and sends the round the moment a seat frees; its
            // bound is the answer to a server that will not say honestly — past it the round goes
            // anyway, said as an overrun rather than held for ever on a reading nobody confirms.
            match self.wait_for_a_seat()? {
                crate::harness::seats::SeatWait::Free
                | crate::harness::seats::SeatWait::Overran => {}
                // A head command answered during the wait: whatever it moved, the checks above are
                // the ones to ask again, and the wait is not owed the rest of its bound.
                crate::harness::seats::SeatWait::Reask => {
                    ladder = letibot_http::retry::Ladder::new(
                        letibot_http::retry::Policy::new(self.cfg.http_retries)
                            .offline_for(self.cfg.http_offline_budget),
                    );
                    continue;
                }
                // The whole stop, as the ladder's own arm does it: the subtree first, this turn's id
                // set, the outage settled. Nothing was recorded by a round that never went out.
                crate::harness::seats::SeatWait::Stopped => {
                    let (reason, by) = self.hub.take_queued_interrupt().unwrap_or_default();
                    stop_children_first(
                        Some(&self.subagents),
                        &self.hub,
                        crate::stop_cause::into_stop_by(by),
                    );
                    self.stopped.store(true, Ordering::SeqCst);
                    self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                    self.settle_outage(false);
                    return Err(HarnessError::SeatWait {
                        said: format!(
                            "{} stopped while it waited for a seat on `{}`: no round was sent, so \
                             nothing is recorded by a turn that did not happen.",
                            if reason.is_empty() {
                                "the turn"
                            } else {
                                reason.trim()
                            },
                            self.model_name(),
                        ),
                    });
                }
            }
            // The placement log's request row, said HERE because this is the moment the door
            // is final and its seats are known - the last point at which the round could still have
            // gone elsewhere. A retried attempt is another request and gets another row.
            self.placement_request(round);
            // Start watching BEFORE the round, so the wait itself is covered.
            // The host is `Some` only on the metered route - a local prefill's
            // silence is progress, not a hang; see `SilenceWatch`.
            let cloud_host = silence_host(self.provider.as_deref());
            // The stall's own streak, computed before the round because the watchdog thread is the
            // one that knows whether a stall happened - and it cannot read this harness.
            let stalls = if self.trouble_kind == "stall" {
                self.trouble_count
            } else {
                0
            };
            let spoke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            sink.note_speech_to(spoke.clone());
            // The same speech as a COUNT: `spoke` says a round has begun and nothing more, and the
            // silence on a stream that has begun is the gap between two deltas.
            let spoken = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            sink.note_speech_count_to(spoken.clone());
            let started = std::sync::Arc::new(std::sync::Mutex::new(None));
            sink.note_turn_to(started.clone());
            let streamed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            sink.note_stream_to(streamed.clone());
            let progress = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            sink.note_progress_to(progress.clone());
            // The door has said SOMETHING about this round - a prefill frame on its stream, or a
            // queue depth its watch read - which is not an answer and so is not `spoke`.
            let said = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            sink.note_said_to(said.clone());
            // First: a reading it takes sets `spoke`, which the silence watch reads.
            // The door this round is watched on is the door the estimated bar is drawn for: a
            // self-hosted provider's authority, and nothing for a metered door or the local server.
            let prefill_door = self.estimate_door();
            let prefill = super::prefill_watch::PrefillWatch::start(
                self.hub.clone(),
                prefill_door.clone(),
                // A server we run was asked for `return_progress`, so its own stream carries the
                // prefill and this must poll nothing. A door that says nothing there is
                // remembered and probed on the next round, once.
                self.provider
                    .as_deref()
                    .is_some_and(|p| p.progress_on_the_stream()),
                super::prefill_watch::Round {
                    turn: started,
                    spoke: spoke.clone(),
                    streamed: streamed.clone(),
                    progress,
                    said: said.clone(),
                    // The prompt this round sends and what this door holds of it: the bar a door
                    // that answers neither `return_progress` nor a progress endpoint still gets.
                    estimate: prefill_door
                        .as_deref()
                        .and_then(|d| self.prefill_estimate(d)),
                },
                self.cfg
                    .deadlines_for(self.cfg.provider.as_ref())
                    .prefill_poll,
            );
            // The stall reading is this attempt's own: cleared here so a stall a PREVIOUS
            // attempt measured cannot let a plain `/models` line cut a healthy call,
            // and set by this attempt's watch when its silence passes the threshold.
            self.stalled
                .store(false, std::sync::atomic::Ordering::SeqCst);
            let watch = SilenceWatch::start(
                self.hub.clone(),
                cloud_host,
                self.cfg
                    .deadlines_for(self.cfg.provider.as_ref())
                    .slow_notice,
                self.model_name(),
                stalls,
                // Cloned, because the round's own failure reads it afterwards: whether anything
                // arrived at all is what makes a timeout a first byte's rather than the answer
                // budget's, and the watch moves nothing.
                spoke.clone(),
                // And the door's own word that it is busy with this prompt: a prefill bar or a queue
                // depth on the screen is the progress the stall claim was contradicting.
                said,
                // And, once the round has begun answering, the gap between its deltas: a seat
                // waiting on the round has to hear a stopped stream before its deadline ends it.
                spoken,
                self.stalled.clone(),
            );
            // The prompt is about to go out and nothing has come back. Said BEFORE the send, so the
            // head's row names what is happening instead of `Responding` - and the door it
            // names is kept, because THIS attempt's failure must be filed against the host that took
            // it, which a switch taken at the boundary before `outage_failed` no longer is.
            let attempt_host = self.announce_first_byte(first_byte_misses + 1);
            // A local prefill is a read blocked on a server that has said nothing yet, and the
            // stream's per-frame door cannot reach a frame that has not come: until this round
            // speaks, its read carries the cancel the operator's Esc, or their next line, raises.
            let prefill_stop = (self.provider.is_none()
                && !spoke.load(std::sync::atomic::Ordering::SeqCst))
            .then(|| {
                let lines_cut = matches!(steering, RoundSteering::Hub(_));
                self.watch_the_prefill_for_a_stop(spoke.clone(), streamed.clone(), lines_cut)
            });
            let sent_at = std::time::Instant::now();
            let attempted = match &self.provider {
                None => self
                    .engine
                    .run_turn_steered(&mut self.session, sink, &mut steering),
                // A cloud turn: the transcript as messages, the ledger as the
                // record. Same events, same verdicts, same TurnOk.
                Some(p) => {
                    // This round owes an answer: a reply cut at its cap is asked for the rest, and
                    // an empty reply is asked again once. Cleared when the round is back, so it
                    // cannot reach a compaction summary on this engine, whose cap is its budget. A
                    // cheap wake's round is capped by design and its silence is the answer.
                    self.engine.expect_an_answer = !self.cheap_turn;
                    // And how many times it is owed: a session's own bound, so a door that answers at
                    // its cap every round is not a turn that never ends, and a person who wants the
                    // answer kept whole can raise it.
                    self.engine.length_continuations = self.cfg.length_continuations;
                    let provider_system = self.provider_system();
                    let system = retry
                        .map(|r| r.system.as_str())
                        .unwrap_or(provider_system.as_str());
                    let tools_json = retry
                        .map(|r| r.tools_json.as_slice())
                        .unwrap_or(self.prefix.tools_json.as_slice());
                    let cap = match self.cheap_turn {
                        true => Some(CHEAP_WAKE_TOKENS),
                        false => self.cfg.round_output_cap(),
                    };
                    let was_thinking = self.engine.thinking;
                    if let Some(r) = retry {
                        self.engine.thinking = r.thinking;
                    }
                    let attempted = self.engine.run_turn_messages(
                        &mut self.session,
                        sink,
                        &mut steering,
                        p.as_ref(),
                        system,
                        tools_json,
                        cap,
                    );
                    self.engine.thinking = was_thinking;
                    self.engine.expect_an_answer = false;
                    attempted
                }
            };
            // The round has produced something or failed, either way the silence
            // is over and the watchdog has nothing left to say.
            prefill.finish();
            if let Some(w) = prefill_stop {
                self.end_the_prefill_watch(w);
            }
            if watch.finish() {
                self.trouble_kind = "stall".into();
                self.trouble_count = stalls + 1;
            }
            self.seat.called(
                letibot_sessionlog::event::now_ms(),
                match &attempted {
                    Err(TurnFailure::Http(e)) => Some(one_line(&e.to_string(), 160)),
                    _ => None,
                },
            );
            if attempted.is_ok() {
                self.limit_episodes_over();
            }
            // The round came back with this session's own cancel heard: the urgent message the
            // steering source handed the engine was a switch's `now` and not a stop, and `aborted` is
            // taken here so an interrupt's round never reads as a switch's.
            if self.switch_ask.take_aborted() {
                match &attempted {
                    // The cloud path: nothing was committed, so the switch stands and this round is
                    // asked again ONCE, on a fresh ladder. The provider's own failures after that
                    // are the ladder's business and not a second cancel.
                    Err(TurnFailure::Guard { .. }) => {
                        self.read_the_asked_switch(ReadAs::Cancelled)?;
                        self.stop_the_turn_at_the_wall(round)?;
                        ladder = letibot_http::retry::Ladder::new(
                            letibot_http::retry::Policy::new(self.cfg.http_retries)
                                .offline_for(self.cfg.http_offline_budget),
                        );
                        continue;
                    }
                    // The local path keeps the half answer and ends the turn with it, as any interrupt
                    // does: the switch is recorded for that end.
                    Ok(ok) if ok.truncated => self.the_call_was_kept_for_a_switch(),
                    // The call finished before the poll heard the cancel: nothing to cancel, and the
                    // switch stands for the next call.
                    _ => {
                        self.read_the_asked_switch(ReadAs::Boundary)?;
                    }
                }
            }
            // The operator typed before the round had produced anything: nothing was committed and
            // the line is back in `steering`, so the round is asked again at once with it. A cheap
            // turn ends instead, and the line opens a full turn of its own.
            if let Err(TurnFailure::Guard { trip, .. }) = &attempted
                && trip.code == letibot_turn::PREFILL_STEERED
            {
                if self.cheap_turn {
                    break attempted;
                }
                continue;
            }
            let Err(TurnFailure::Http(e)) = attempted else {
                // The new model answered, which is the whole of what a switch had
                // to prove - there is nothing to go back to any more. A round that came back
                // without a provider failure also ends any run of them.
                self.switch_back = None;
                self.trouble_kind.clear();
                self.trouble_count = 0;
                self.door_back();
                if attempted.is_ok() {
                    self.a_round_answered();
                }
                break attempted;
            };
            // A switch the operator made during this attempt is answered here and nothing else changes: it is
            // not this round's to apply, so the ladder goes on against the model the turn started on. Answered
            // before the key arm, since a 401 from the model they are leaving is no reason to ask for its key.
            if self.apply_queued_model() {
                self.stop_the_turn_at_the_wall(round)?;
            }
            // A refused key is asked for again, on the same card, and the round is taken again, since nothing
            // was recorded. Only a key this session can replace: one from the environment or `--api-key` wins
            // over the file, so a typed one would be saved and ignored.
            if let letibot_turn::HttpError::Status {
                code: code @ (401 | 403),
                body,
                ..
            } = &e
                && self.provider.is_some()
                && *key_asks < 2
                && let Some(pc) = self.cfg.provider.clone()
                && key_is_replaceable(&pc, self.cfg.providers_file.as_deref())
            {
                *key_asks += 1;
                let why = format!("{} refused the key ({code}): {body}", pc.name);
                self.provider = None;
                self.key_wanted = Some(pc);
                if let Err(e) = self.obtain_key(Some(why)) {
                    // The turn ends here, so the outage does too. Left in the field it
                    // would be continued by the NEXT turn's first failure, carrying this
                    // one's start time into a duration that never happened.
                    self.settle_outage(false);
                    return Err(e);
                }
                continue;
            }
            // The outage's record changes here and is published nowhere: the row is written once
            // when the outage ends. After the key arm, since a refused key is that card's news. The
            // host is the one the attempt was SENT to: a boundary `/models` moves `self.provider`.
            //
            // A self door that is restarting - refused, reset before the first byte, or a 503
            // while it loads - waits out its own bound instead of three quick tries. Read here
            // because the outage row's bound depends on it.
            let spoke_now = spoke.load(Ordering::SeqCst);
            // A router's `502` for a request its backend held for a while is that backend going down
            // under it. A quick one is a backend that was not there, which no prompt caused.
            let backend_died = matches!(&e, letibot_turn::HttpError::Status { code: 502, .. })
                && sent_at.elapsed() >= BACKEND_HELD_IT;
            let closed_mid = backend_died || closed_mid_request(&e, spoke_now);
            // A self door with every slot working is up and busy: a seat wait, not a refusal.
            let seat_wait = self_door
                && self.cfg.http_retries > 0
                && letibot_http::retry::Policy::is_out_of_slots(&e);
            // A cut is waited out however often it happens. A door in front of a pool restarts,
            // drains and loses boxes, and every one of those cuts is the door's, not this
            // prompt's: a count of them is not evidence that the prompt is what the server dies
            // on, and the turn it ends is a turn nobody asked to end. What bounds the wait is the
            // restart window below, and its end is a park the session takes up again.
            let restart_wait = self_door
                && self.cfg.http_retries > 0
                && !seat_wait
                && (restarting_door(&e, spoke_now) || self.the_door_is_out(&e));
            // Any other HTTP answer means the door is back; the wait's notice comes down
            // before this failure's own notice replaces it.
            if !restart_wait {
                self.door_back();
            }
            self.outage_failed(&e, &attempt_host, restart_wait);
            // A door that is not there is not a SLOW one. A refused connection (and a name
            // that does not resolve, and an address no route reaches) answers in microseconds:
            // there is nothing on the other end to be working on the prompt, so no first-byte
            // deadline in the tree can outlast it and waiting one out is waiting for somebody
            // else to start a server. Said here, in the words the operator reads - and it is also
            // what takes the head's wait row down, since a row counting silence up to `5m00s`
            // reads as a door thinking when the truth is an empty port.
            let nothing_listens = letibot_http::retry::Policy::nothing_listens(&e);
            // A refused connection is said on every attempt of its short ladder; a name or a
            // route the box cannot reach at all waits on the offline budget, which can ask a
            // hundred times in an hour, and that one is said once. A restarting self door is
            // also said once: its notice is the one that carries the waiting.
            let every_attempt = !letibot_http::retry::Policy::is_offline(&e) && !restart_wait;
            if nothing_listens && !restart_wait && (every_attempt || !refusal_said) {
                refusal_said = true;
                self.hub.warn(
                    "endpoint_refused",
                    format!(
                        "{}. Nothing was recorded by the round that failed.",
                        nothing_listens_sentence(&self.model_name(), &attempt_host, &e)
                    ),
                );
                self.note_provider_trouble();
            }
            // The door said nothing at all. The ladder counts calls and each endpoint wait starts
            // a fresh one, so a slow prefill would be re-sent indefinitely, each send closing the
            // connection mid-work. A first-byte miss gets its own bound, said once per retry, and
            // a deadline that widens: a server mid-prefill answers later, not inside the same
            // silence. A stream that opened and then sent nothing is bound the same way.
            let first_byte_miss = !spoke.load(Ordering::SeqCst)
                && matches!(
                    &e,
                    letibot_turn::HttpError::Io(io)
                        if io.kind() == std::io::ErrorKind::TimedOut
                );
            if first_byte_miss {
                first_byte_misses += 1;
            }
            // Zero when the session retries nothing at all: a daemon that retries nothing means it,
            // the same reading `Policy::offline_for` gives a zero `retries`. The bound is then not
            // this failure's rule, and the ladder runs on it exactly as it always did.
            let first_byte_budget = if self.cfg.http_retries == 0 {
                0
            } else {
                FIRST_BYTE_ATTEMPTS
            };
            let d = self.cfg.deadlines_for(self.cfg.provider.as_ref());
            let wait = if restart_wait {
                // The operator's own door is restarting: probed quickly at first, then every few
                // seconds, until `self_door_restart_budget` is spent. The notice is said once.
                unreachable_attempts += 1;
                if !restart_said {
                    restart_said = true;
                    self.note_door_down(&attempt_host);
                    let model = self.model_name();
                    let partial = if spoke_now {
                        "What it had begun to answer is discarded and asked for again."
                    } else {
                        "Nothing was recorded by the round that failed."
                    };
                    self.hub.warn(
                        "self_door_waiting",
                        format!(
                            "the model server for {model} at {attempt_host} is not answering; \
                             waiting for it to come back, for up to {} before the turn is \
                             parked and goes on by itself later. esc esc stops the turn. {partial}",
                            crate::restart::span(self.cfg.self_door_restart_budget)
                        ),
                    );
                    self.note_provider_trouble();
                }
                let left = self
                    .cfg
                    .self_door_restart_budget
                    .saturating_sub(unreachable_waited);
                if left.is_zero() {
                    door_spent = true;
                    self.connect_ending = Some(restart_ending(
                        &self.model_name(),
                        &attempt_host,
                        &e,
                        unreachable_attempts,
                        unreachable_waited,
                    ));
                    None
                } else {
                    // A `503` naming its `Retry-After` is waited for at least that long.
                    let asked = match &e {
                        letibot_turn::HttpError::Status {
                            retry_after: Some(s),
                            ..
                        } => std::time::Duration::from_secs(*s),
                        _ => std::time::Duration::ZERO,
                    };
                    // A cut cost the door no work - it had the request and lost it - so the round
                    // goes out again on the ladder's first step and whatever the door asked for,
                    // not on a growing backoff: the wait is short so a box that is back is used,
                    // and a box that is down is not sent anything at all, because the probe below
                    // holds the round until it answers.
                    let again = if closed_mid {
                        letibot_http::retry::Policy::new(self.cfg.http_retries)
                            .after(&e, 0)
                            .unwrap_or(letibot_http::retry::self_door_probe(0))
                    } else {
                        // A door that came back and failed again backs off; the first failure of
                        // an outage is probed at once.
                        match unreachable_attempts {
                            1 => letibot_http::retry::self_door_probe(0),
                            n => letibot_http::retry::self_door_backoff(n - 1),
                        }
                    };
                    let w = again.max(asked).min(left);
                    unreachable_waited += w;
                    // Wait the door out here: the round goes out again only once the probe
                    // answers, and a window that is spent falls through to the ladder's ending
                    // (or a `[fallback]` move) with the restart ending already set.
                    match self.wait_for_the_door(
                        w,
                        unreachable_attempts,
                        &mut unreachable_waited,
                        &mut probes,
                        &attempt_host,
                        &e,
                    ) {
                        DoorWait::Back => continue,
                        DoorWait::Spent(ending) => {
                            door_spent = true;
                            self.connect_ending = Some(ending);
                            None
                        }
                        DoorWait::Ended(Waited::Reask) => {
                            ladder = letibot_http::retry::Ladder::new(
                                letibot_http::retry::Policy::new(self.cfg.http_retries)
                                    .offline_for(self.cfg.http_offline_budget),
                            );
                            continue;
                        }
                        DoorWait::Ended(Waited::Closed) => {
                            self.provider_down = None;
                            break Err(TurnFailure::Http(e));
                        }
                        DoorWait::Ended(Waited::Interrupted) => {
                            let (reason, by) = self.hub.take_queued_interrupt().unwrap_or_default();
                            self.provider_down = None;
                            stop_children_first(
                                Some(&self.subagents),
                                &self.hub,
                                crate::stop_cause::into_stop_by(by),
                            );
                            self.stopped.store(true, Ordering::SeqCst);
                            self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                            self.settle_outage(false);
                            return Err(HarnessError::Endpoint {
                                said: stopped_in_the_wait(&reason, &ladder, &e),
                                cause: e,
                            });
                        }
                        DoorWait::Ended(Waited::Out) => unreachable!("the door wait only ends out"),
                    }
                }
            } else if seat_wait {
                seat_attempts += 1;
                let door = self
                    .cfg
                    .provider
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                if !seat_said {
                    seat_said = true;
                    self.hub.warn(
                        "model_seat_wait",
                        format!(
                            "waiting for a seat on `{door}`: {} at {attempt_host} has no free \
                             slot, so the round is sent again when one frees, for up to {}. \
                             esc esc stops the turn. Nothing was recorded by the round that \
                             failed.",
                            self.model_name(),
                            crate::restart::span(self.cfg.self_door_restart_budget)
                        ),
                    );
                }
                let left = self
                    .cfg
                    .self_door_restart_budget
                    .saturating_sub(seat_waited);
                if left.is_zero() {
                    door_spent = true;
                    self.connect_ending = Some(format!(
                        "{} at {attempt_host}: every slot stayed busy. waited {} \
                         ({seat_attempts} sends), so the turn is parked and goes on by itself; a \
                         prompt sent meanwhile waits with it",
                        self.model_name(),
                        crate::restart::span(seat_waited)
                    ));
                    None
                } else {
                    let w = letibot_http::retry::self_door_backoff(seat_attempts).min(left);
                    seat_waited += w;
                    Some(w)
                }
            } else if refused_connection(&e) {
                // A port with nothing behind it is retried briefly and then the turn ends
                // naming it (or moves to `[fallback]`). Every further call reaches the same empty
                // port in microseconds, so a ladder or an endpoint wait buys nothing. A name that
                // does not resolve or a route the box cannot reach keeps the offline budget
                // (`[provider] offline_budget`), which is its own bounded wait.
                unreachable_attempts += 1;
                let cap = UNREACHABLE_ATTEMPTS.min(self.cfg.http_retries.saturating_add(1));
                if unreachable_attempts >= cap {
                    self.connect_ending = Some(unreachable_ending(
                        &self.model_name(),
                        &attempt_host,
                        &e,
                        unreachable_attempts,
                        unreachable_waited,
                    ));
                    None
                } else {
                    let w = UNREACHABLE_WAITS
                        [(unreachable_attempts as usize - 1).min(UNREACHABLE_WAITS.len() - 1)];
                    unreachable_waited += w;
                    Some(w)
                }
            } else if !first_byte_miss || first_byte_budget == 0 {
                ladder.failed(&e)
            } else if first_byte_misses >= first_byte_budget {
                // The bound is spent. The ladder gets no say either: a rung here is the fourth
                // send of the very prompt this rule exists to stop, and the long waits below are
                // gated off by the same sentence. What is left is the limit rule's, the fallback's,
                // and then the turn's ending - which names the setting that would have let it be.
                self.first_byte_ending = Some(first_byte_ending(
                    &self.model_name(),
                    self.cfg.first_byte_said(self.cfg.provider.as_ref()),
                    d.first_byte,
                    self.provider
                        .as_ref()
                        .and_then(|p| p.first_byte_deadline())
                        .unwrap_or(d.first_byte),
                    first_byte_misses,
                ));
                None
            } else {
                // Said once, and the next attempt's deadline widened BEFORE it goes out: the
                // server may be half way through the prompt, and the same deadline again is a
                // retry written to expire.
                let was = self
                    .provider
                    .as_ref()
                    .and_then(|p| p.first_byte_deadline())
                    .unwrap_or(d.first_byte);
                let next = self
                    .provider
                    .as_mut()
                    .and_then(|p| p.widen_first_byte(d.answer))
                    .unwrap_or(was);
                self.hub.warn(
                    "first_byte_retry",
                    format!(
                        "no first byte from {} in {}, retry {} of {}: the next attempt is given {} \
                         for it, since a server still working through a long prompt answers later \
                         and not inside the same silence again. Nothing was recorded by the round \
                         that failed.",
                        self.model_name(),
                        crate::restart::span(was),
                        first_byte_misses + 1,
                        first_byte_budget,
                        crate::restart::span(next),
                    ),
                );
                Some(first_byte_backoff(first_byte_misses))
            };
            let Some(wait) = wait else {
                // The ladder is spent, and what comes next is the limit rule's to say: the rule is
                // that a provider which named its reset never costs a session its turn.
                self.record_refusal(&e);
                if !letibot_http::retry::Policy::standard()
                    .class(&e)
                    .retryable()
                {
                    let n = self.refused_run.0 + 1;
                    self.refused_run = (n, Some(std::time::Instant::now()));
                    eprintln!(
                        "  {} · plan-check held {}h: the provider refused {n} turn(s) in a row",
                        self.cfg.session_id,
                        super::nags::refused_backoff(n).as_secs() / 3600,
                    );
                }
                let (e, stated_by_the_plan) = self.with_the_plans_reset(e);
                let here = self.model_name();
                match self.after_the_ladder(&e, &mut tried_fallbacks, stated_by_the_plan) {
                    limit::AfterTheLadder::Parked { said } => {
                        // The provider's own trouble, as a type, with the reset on it: this is what
                        // tells a head and the bridge `limited until X`.
                        self.publish_trouble(&e, None);
                        // Nothing is retrying any more, so the line the reader was watching goes - and
                        // the park's own warning is the news that replaces it.
                        if let Some(o) = self.outage.take() {
                            self.end_outage(&o, Ended::GaveUp);
                        }
                        // The ending is published under this id: a stale one leaves the round
                        // running in the hub's view, and the head's spinner with it.
                        self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                        return Err(HarnessError::LimitParked { said });
                    }
                    limit::AfterTheLadder::Again => {
                        self.publish_trouble(&e, None);
                        ladder = letibot_http::retry::Ladder::new(
                            letibot_http::retry::Policy::new(self.cfg.http_retries),
                        );
                        continue;
                    }
                    limit::AfterTheLadder::Stopped { said } => {
                        self.publish_trouble(&e, None);
                        if let Some(o) = self.outage.take() {
                            self.end_outage(&o, Ended::GaveUp);
                        }
                        // A restart window that was already spent at the first failure set its
                        // own ending; it is the one the turn ends on, and the watch arms on it.
                        let said = self.connect_ending.take().unwrap_or(said);
                        return Err(HarnessError::Endpoint { said, cause: e });
                    }
                    limit::AfterTheLadder::Retry if limit_retries < self.cfg.limit_retry_rounds => {
                        limit_retries += 1;
                        self.publish_trouble(&e, None);
                        self.hub.warn(
                            "limit_retry",
                            format!(
                                "the provider is rate limiting this session and named no instant \
                                 to wait for, so the daemon waits {} and takes the round again \
                                 ({} of {}). Nothing was recorded by the round that failed.",
                                crate::restart::span(self.cfg.limit_retry_wait),
                                limit_retries,
                                self.cfg.limit_retry_rounds,
                            ),
                        );
                        match self.wait_through_retry(self.cfg.limit_retry_wait) {
                            Waited::Out | Waited::Reask => {
                                ladder = letibot_http::retry::Ladder::new(
                                    letibot_http::retry::Policy::new(self.cfg.http_retries)
                                        .offline_for(self.cfg.http_offline_budget),
                                );
                                continue;
                            }
                            Waited::Closed => break Err(TurnFailure::Http(e)),
                            Waited::Interrupted => {
                                let (reason, by) =
                                    self.hub.take_queued_interrupt().unwrap_or_default();
                                // The same stop the steering door makes, cause and all: this session
                                // was stopped, so its children go with it - and by whoever stopped
                                // THIS one, which the interrupt carried.
                                stop_children_first(
                                    Some(&self.subagents),
                                    &self.hub,
                                    crate::stop_cause::into_stop_by(by),
                                );
                                self.stopped.store(true, Ordering::SeqCst);
                                self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                                self.settle_outage(false);
                                return Err(HarnessError::Endpoint {
                                    said: format!(
                                        "stopped while waiting out a rate limit: {reason}. The \
                                         provider said {e} and named no instant, so the daemon was \
                                         waiting before taking the round again. Nothing was \
                                         recorded by the round that failed."
                                    ),
                                    cause: e,
                                });
                            }
                        }
                    }
                    other => {
                        // A move the limit rule earned, or today's path: a failure that is not a
                        // limit, or a limit with no rounds left, where a quota or a 5xx may still
                        // earn one. The sentence and the row are the same either way.
                        let moved_by_a_limit = matches!(other, limit::AfterTheLadder::Moved { .. });
                        let (next, why) = match other {
                            limit::AfterTheLadder::Moved { next, why } => (Some(next), Some(why)),
                            _ => (self.fall_back_from(&e, &mut tried_fallbacks), None),
                        };
                        // No model to move to and a server of ours still out: the turn is parked, and
                        // the session takes it up again once the door answers.
                        if next.is_none() && door_spent {
                            self.publish_trouble(&e, None);
                            if let Some(o) = self.outage.take() {
                                self.end_outage(&o, Ended::GaveUp);
                            }
                            let said = self.connect_ending.take().unwrap_or_default();
                            self.park_on_the_door(&attempt_host, &said);
                            self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                            return Err(HarnessError::LimitParked { said });
                        }
                        // No model to move to and a server that may come back: wait and take the
                        // round again, on a growing step, so a turn is not lost to an outage that
                        // passes while nobody watches.
                        //
                        // Not when the first-byte bound is spent: each wait starts a fresh ladder,
                        // and re-sending what the door cannot answer in time only buys a prefill
                        // the server throws away. And not for an address nothing answers at: the
                        // ladder runs for minutes, and waiting starts no listener.
                        let wait_cap = if self_door {
                            self.cfg.endpoint_waits.len().min(SELF_DOOR_ENDPOINT_WAITS)
                        } else {
                            self.cfg.endpoint_waits.len()
                        };
                        let next_wait = (endpoint_waits < wait_cap)
                            .then(|| self.cfg.endpoint_waits.get(endpoint_waits).copied())
                            .flatten();
                        // And never for an address nothing answers at, whoever hosts it: that
                        // class takes `UNREACHABLE_ATTEMPTS` short tries and then fails or moves.
                        if next.is_none()
                            && self.first_byte_ending.is_none()
                            && !nothing_listens
                            && letibot_http::retry::Policy::standard()
                                .class(&e)
                                .retryable()
                            && let Some(wait) = next_wait
                        {
                            endpoint_waits += 1;
                            self.publish_trouble(&e, None);
                            let detail = format!(
                                "the model server kept failing ({}), so the daemon waits {} \
                                 and takes the round again ({} of {}); esc esc stops the \
                                 turn. Nothing was recorded by the round that failed.",
                                limit::said_one_line(&e.to_string(), 160),
                                crate::restart::span(wait),
                                endpoint_waits,
                                wait_cap,
                            );
                            self.hub.warn("endpoint_wait", detail);
                            match self.wait_through_retry(wait) {
                                Waited::Out | Waited::Reask => {
                                    ladder = letibot_http::retry::Ladder::new(
                                        letibot_http::retry::Policy::new(self.cfg.http_retries)
                                            .offline_for(self.cfg.http_offline_budget),
                                    );
                                    continue;
                                }
                                Waited::Closed => break Err(TurnFailure::Http(e)),
                                Waited::Interrupted => {
                                    let (reason, by) =
                                        self.hub.take_queued_interrupt().unwrap_or_default();
                                    stop_children_first(
                                        Some(&self.subagents),
                                        &self.hub,
                                        crate::stop_cause::into_stop_by(by),
                                    );
                                    self.stopped.store(true, Ordering::SeqCst);
                                    self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                                    self.settle_outage(false);
                                    return Err(HarnessError::Endpoint {
                                        said: format!(
                                            "stopped while waiting for the model server to come \
                                             back: {reason}. It said {e}. Nothing was recorded by \
                                             the round that failed."
                                        ),
                                        cause: e,
                                    });
                                }
                            }
                        }
                        // The provider's own trouble, as a type, here and not per attempt: a ladder of five
                        // attempts on one 429 is one fact, and an automation wakes once for it.
                        self.publish_trouble(&e, next.clone());
                        if let Some(next) = next {
                            // The session is moving: the old door's watch is not this model's, and
                            // a door that answers later has nothing here to offer.
                            self.provider_down = None;
                            let was = here;
                            // A limit's move, and this round has not been re-issued for one yet:
                            // the switch is made NOW rather than kept for the turn's end, because
                            // the round that hit the limit produced nothing and is asked again
                            // here. `false` - a switch that cannot be made - leaves the ending
                            // the base has always made, on the model that refused.
                            let reruns_here = moved_by_a_limit
                                && limit_rerun.is_none()
                                && self.take_the_fallbacks_move_now(&next);
                            // Whether a turn was armed decides what may be promised: this turn is the continuation a
                            // fallback earns when one is already running, and then no second turn is opened, so the
                            // sentence must not say one is. A round re-run here opens no turn either.
                            let opens_a_turn = !reruns_here && self.fallback_continuation.is_some();
                            // The outage is this notice's to tell: one row per outage, and this is it, since the session
                            // is moving and the count belongs in that sentence. Taken, so `settle_outage` finds nothing.
                            let outage = self.outage.take();
                            // And the line the reader has been watching goes: this ending is not the ladder's, so
                            // the move's own row is the whole of the news and a `retrying` line left behind would
                            // say the session was still trying.
                            if let Some(o) = outage.as_ref() {
                                self.end_outage(o, Ended::GaveUp);
                            }
                            let notice = match why.as_ref() {
                                Some(why) => limit_fallback_notice(
                                    why,
                                    if reruns_here {
                                        WorkGoes::ThisRound
                                    } else if opens_a_turn {
                                        WorkGoes::NextTurn
                                    } else {
                                        WorkGoes::NextSend
                                    },
                                ),
                                None => fallback_notice(
                                    &was,
                                    &next,
                                    &e,
                                    opens_a_turn,
                                    outage.as_ref(),
                                    // The first-byte bound and not the ladder's is what ended this
                                    // round, and the sentence says which.
                                    self.first_byte_ending.is_some(),
                                    // A port with nothing behind it says its own sentence,
                                    // naming the model, the address and the cause.
                                    refused_connection(&e).then(|| {
                                        unreachable_ending(
                                            &was,
                                            &attempt_host,
                                            &e,
                                            unreachable_attempts,
                                            unreachable_waited,
                                        )
                                    }),
                                ),
                            };
                            self.hub.warn("model_fallback", notice);
                            if reruns_here {
                                // The turn a fallback would be owed is THIS one: the notice armed
                                // for it opens a second turn that asks the same work again, and
                                // the round is being asked now. Taken, so it cannot open later.
                                self.take_fallback_continuation();
                                limit_rerun = Some(why.unwrap_or_default());
                                // The new window's wall, before the re-send: a fallback narrower
                                // than the model it replaces compacts first rather than refusing
                                // the same prompt for length. The same door a boundary switch uses.
                                self.stop_the_turn_at_the_wall(round)?;
                                ladder = letibot_http::retry::Ladder::new(
                                    letibot_http::retry::Policy::new(self.cfg.http_retries)
                                        .offline_for(self.cfg.http_offline_budget),
                                );
                                continue;
                            }
                        }
                        // The round already WAS the re-run a limit earned: the ending is both
                        // halves. The limit's words alone read as though the fallback never got
                        // the call; this failure's alone, as though there had been no limit.
                        if let Some(limit_said) = limit_rerun.take() {
                            // A length refusal is the wall's own sentence and the wall's own
                            // recovery, so it goes on being said by `judge_the_round` whole.
                            let at_the_wall = matches!(
                                &e,
                                letibot_turn::HttpError::Status { body, .. }
                                    if letibot_turn::context_length_refusal(body).is_some()
                            );
                            if !at_the_wall {
                                // The trouble of this failure was published above, as every
                                // failure's is; what is left is the outage's live line, which an
                                // early return would otherwise leave saying `retrying`.
                                if let Some(o) = self.outage.take() {
                                    self.end_outage(&o, Ended::GaveUp);
                                }
                                self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                                return Err(HarnessError::Endpoint {
                                    said: format!(
                                        "{limit_said}; the round that hit it was asked again \
                                         there once, and {} Nothing was recorded by either call.",
                                        ladder.ending(&e),
                                    ),
                                    cause: e,
                                });
                            }
                        }
                        // The door was not there, so the ending names the address and the
                        // ladder's own account of how many times it was asked. `judge_the_round`
                        // says this in place of the ladder's sentence, which cannot name a door.
                        // NOT when the no-network budget is what ran out: `Ladder::ending` already
                        // says `no network for 3s: name resolution failed, ...` for that, and the
                        // box with no route is its sentence and not the address's.
                        let offline_ending =
                            letibot_http::retry::Policy::is_offline(&e) && ladder.out_of_network();
                        if nothing_listens && !offline_ending && self.connect_ending.is_none() {
                            self.connect_ending = Some(format!(
                                "{}. {}",
                                nothing_listens_sentence(&self.model_name(), &attempt_host, &e),
                                ladder.ending(&e)
                            ));
                        }
                        break Err(TurnFailure::Http(e));
                    }
                }
            };
            // The one row moves to say when the next send goes; it is still one row, not one per attempt.
            self.announce_wait(wait);
            match self.wait_through_retry(wait) {
                Waited::Out => {}
                Waited::Reask => {
                    ladder = letibot_http::retry::Ladder::new(
                        letibot_http::retry::Policy::new(self.cfg.http_retries)
                            .offline_for(self.cfg.http_offline_budget),
                    );
                    continue;
                }
                Waited::Closed => {
                    // The session is going away: nothing is watched after the turn it ends.
                    self.provider_down = None;
                    break Err(TurnFailure::Http(e));
                }
                // The stop is the news, not the endpoint: the ladder stops where it is,
                // since taking the round again spends another wait on an answer the person
                // has already given up on.
                Waited::Interrupted => {
                    let (reason, by) = self.hub.take_queued_interrupt().unwrap_or_default();
                    // A person stopped the turn: no watch and no offer follows a stop.
                    self.provider_down = None;
                    // The whole stop, not only this wait's end: the steering door that takes an
                    // interrupt stops the subtree and tells the turn's ending, and a stop taken
                    // here is the same act arriving at a different door - the same cause too, which
                    // the interrupt carries.
                    stop_children_first(
                        Some(&self.subagents),
                        &self.hub,
                        crate::stop_cause::into_stop_by(by),
                    );
                    self.stopped.store(true, Ordering::SeqCst);
                    // This turn's own id, before the early return: the failure it becomes is
                    // published from this field, and a stale one is a failure no head can place.
                    self.last_turn_id = sink.turn_id.clone().unwrap_or_default();
                    self.settle_outage(false);
                    return Err(HarnessError::Endpoint {
                        said: stopped_in_the_wait(&reason, &ladder, &e),
                        cause: e,
                    });
                }
            }
        };
        Ok((outcome, ladder))
    }

    /// This session's steering source: the head's queue, the intent findings and a monitor that fires mid-turn.
    /// Rebuilt per round, but what it must SHARE is the trail, the injected queue and the monitor cursor, so a
    /// firing is not delivered twice. The boundary is also where a `/mode` and a door call are taken.
    fn apply_queued_head_run(&mut self) {
        while let Some(cmd) = self.hub.try_head_run_command() {
            // WHO this door knows acted, read off the queue's own command and this session's
            // hub: a line a program's head typed is not a person's act, and the parked and the
            // immediate paths below must agree about it.
            let by = Voice::of_command(&cmd, Some(&self.hub)).operator_actor();
            // The operator's shell line is taken by the same picker and runs the same way, but it is not a door
            // call and has no admission to note, so the two kinds are separated before the bookkeeping starts.
            // Unless a run is already in flight, since one operator run per session is the rule: it parks instead.
            if let CommandKind::OperatorShell { line, who } = &cmd.kind {
                let (line, who) = (line.clone(), who.clone());
                if self.bang_in_flight() {
                    self.park_bang_line(line, who, by);
                    continue;
                }
                if let Err(e) = self.run_operator_shell_by(&line, &who, by) {
                    // Said, not swallowed: the run had no caller to answer, so the
                    // log is the only place the failure can land (the door's arm
                    // below does the same for its own runs).
                    self.import_note(
                        "operator_shell_failed",
                        format!(
                            "`{who}` ran `{line}` from their own console and it could not be \
                             recorded: {e}. The command may have run; what is missing is the \
                             row the next turn would have read."
                        ),
                    );
                }
                continue;
            }
            let CommandKind::OperatorCall {
                call_id,
                name,
                arguments,
                who,
                ..
            } = &cmd.kind
            else {
                // The picker matched an `OperatorCall` or an `OperatorShell`; anything else is a bug in the picker,
                // and returning rather than panicking leaves the command queued for the worker, where it belongs.
                return;
            };
            let (call_id, name, arguments, who) = (
                call_id.clone(),
                name.clone(),
                arguments.clone(),
                who.clone(),
            );
            // Noted and taken around a synchronous run, as the worker's path does: the note is normally a no-op,
            // but keeping the pair means a head that detaches during the run still gets the sentence.
            self.hub
                .note_operator_call(&call_id, &cmd.head_id, &name, &who);
            let said = self.run_operator_call_by(&call_id, &name, &arguments, &who, by);
            self.hub.take_operator_call(&call_id);
            if let Err(e) = said {
                // Said, because there is nothing to return it to: this path has no caller to answer, so the failure
                // goes on the log or nowhere, and a call that ran with its row unpinned is the silence to avoid.
                self.import_note(
                    "transcript_store",
                    format!(
                        "`{who}` ran `{name}` from their own console and the transcript could not be written: {e}. The call ran; what is missing is the record of it, which is what the next turn would have read."
                    ),
                );
            }
        }
    }

    /// Answer the asks for the `allow-all` in force that were queued before this turn began, which
    /// the hub's immediate door never saw. The rest wait for the reader.
    fn settle_queued_mode_asks(&self) {
        use letibot_sessionlog::hub::CommandKind;
        use letibot_tools::mode::Mode;
        if self.cfg.mode.name != Mode::ALLOW_ALL_HERE.name {
            return;
        }
        let in_force = |kind: &CommandKind| {
            matches!(kind, CommandKind::ModeConfirm { name, .. }
                if Mode::parse(name).is_ok_and(|m| m.name == Mode::ALLOW_ALL.name))
        };
        while let Some(cmd) = self.hub.try_command_for_running_turn(in_force) {
            super::settle_if_in_force(
                &self.hub,
                Mode::ALLOW_ALL,
                self.cfg.mode,
                &cmd.head_id,
                &cmd.client_request_id,
            );
        }
    }

    pub(crate) fn apply_queued_mode(&mut self) {
        self.settle_queued_mode_asks();
        while let Some(cmd) = self.hub.try_mode_command() {
            let letibot_sessionlog::hub::CommandKind::Mode { name, consented } = &cmd.kind else {
                continue;
            };
            let mode = match letibot_tools::mode::Mode::parse(name) {
                Ok(m) => m,
                Err(e) => {
                    self.hub.warn("mode_unknown", e);
                    continue;
                }
            };
            match self.move_mode_for(&cmd.head_id, mode, *consented) {
                Ok(said) => {
                    let applied = self.cfg.mode;
                    self.hub
                        .warn("mode_set", format!("{said}. {}", applied.summary));
                }
                Err(why) => {
                    self.hub.warn(
                        "mode_set_refused",
                        format!("this session stays at `{}`: {why}", self.cfg.mode.name),
                    );
                }
            }
        }
    }

    /// A `/models` the operator typed while this turn was running: taken and answered here, and RECORDED rather
    /// than applied, since the reply says what will happen and when. `mid_turn_switch_ok` refuses the two switches
    /// that re-seat the conversation, because a fork under a turn in flight has rows still to reconcile.
    ///
    /// `pub(crate)` for one test's reason: a session forwards a model choice to each running child as a line in
    /// the child's queue, and the only door that proves the child reads the MOMENT out of it is this one.
    pub(crate) fn apply_queued_model(&mut self) -> bool {
        self.apply_queued_model_in(false)
    }

    /// [`Harness::apply_queued_model`] with `plain_asks`: a plain person's `/models NAME` typed
    /// while the retry ladder waits is a question too, not a silent pend for the turn's end.
    pub(crate) fn apply_queued_model_in(&mut self, plain_asks: bool) -> bool {
        // A when-word read here has no call to wait for: `next-round` and `now` both stand at once,
        // and the caller checks the new window's wall. That is what `made` says.
        let mut made = false;
        while let Some(cmd) = self.take_queued_model() {
            let letibot_sessionlog::hub::CommandKind::Slash { line } = &cmd.kind else {
                continue;
            };
            let line = line.clone();
            let parsed = crate::slash::Slash::parse(&line);
            let when = match &parsed {
                crate::slash::Slash::ModelsSet { when, .. } => *when,
                _ => crate::slash::ModelsWhen::TurnEnd,
            };
            let subagents = matches!(
                &parsed,
                crate::slash::Slash::ModelsSet {
                    subagents: true,
                    ..
                }
            );
            let by = crate::nag_pause::NagBy::from_identity(&cmd.identity, &self.cfg.session_id);
            // The picker's `when` is a question, and the card is its reply: asked from its own
            // thread, since the question door blocks its caller until it is answered. The moment is
            // RESOLVED and RECORDED here, though, not left to the card: this door has `&mut self`,
            // so a conversation switch is pended for the turn's end before the card is posed, and a
            // line this turn would refuse is answered here rather than dropped. The card's
            // answer, when one comes, promotes or replaces what stands.
            let asks = when == crate::slash::ModelsWhen::Ask
                || (plain_asks
                    && when == crate::slash::ModelsWhen::Unasked
                    && by == crate::nag_pause::NagBy::Operator
                    && !subagents);
            if asks {
                match crate::harness::switch_ask::resolve_line(
                    &line,
                    self.cfg.providers_file.as_deref(),
                ) {
                    Err(why) => {
                        self.hub.warn(
                            "slash_refused",
                            format!("/{}\n{why}", crate::slash::echo(&line)),
                        );
                    }
                    // The children's moment: the card is the whole of it, and this session's own
                    // turns do not move, so nothing is pended for them.
                    Ok((_, _, true)) => {
                        if let Err(why) = self.switch_ask.ask_when(&self.hub, line.clone(), false) {
                            self.hub.warn("model_switch_not_asked", why);
                        }
                    }
                    // This conversation's switch: recorded for the turn's end first, so the moment
                    // stands even if the card goes unanswered, then asked - the card only chooses a
                    // different moment, which promotes what already waits.
                    Ok((choice, target, false)) => {
                        self.pend_switch_at(choice, target, SwitchWhen::TurnEnd);
                        if let Err(why) = self.switch_ask.ask_when(&self.hub, line.clone(), false) {
                            self.hub.warn("model_switch_not_asked", why);
                        }
                    }
                }
                continue;
            }
            // A shortcut's moment. The turn's end is recorded and the pending switch stands now, so
            // the turn's end - the door `end_turn_clock` uses - finds it there. A moment that is NOT
            // the turn's end is recorded here and said in the pending line's own words, and the round
            // reads it at its next boundary - a `now` also raises the abort that cancels the call in
            // flight. This is the mid-turn door, so a `now` or `next-round` is RECORDED rather than
            // applied: the ladder goes on against the model the turn started on, and said now - or a
            // shortcut that answered nothing for a minute reads as a click nobody heard.
            if let Some(moment) = SwitchWhen::of_line(when) {
                // Resolved and its door's seats read before it is promised: an explicit switch is
                // never refused (the operator's ruling, 2027-01-02), and a full target door is said
                // in the answer with the numbers the round will wait behind.
                match super::switch_ask::line_to_promise(
                    &line,
                    self.cfg.providers_file.as_deref(),
                    &self.model_name(),
                    &self.hub,
                    moment,
                ) {
                    Err(why) => {
                        self.hub.warn(
                            "slash_refused",
                            format!("/{}\n{why}", crate::slash::echo(&line)),
                        );
                        continue;
                    }
                    Ok(promised) => {
                        self.switch_ask.stash_line(line.clone(), moment);
                        // A fold's moment is recorded the way the turn's end is: read here, so it is
                        // pended and said ONCE. The `else` says the pending line's words itself and
                        // leaves the round to read the stashed line at its boundary, which would say
                        // them a second time.
                        if matches!(moment, SwitchWhen::TurnEnd | SwitchWhen::OnCompaction) {
                            made |= self
                                .read_the_asked_switch(ReadAs::Boundary)
                                .unwrap_or(false);
                        } else {
                            let now = self.model_name();
                            self.hub.warn(
                                "model_switch_pending",
                                super::models::pending_said_with(
                                    &now,
                                    &promised.target,
                                    moment,
                                    promised.full,
                                ),
                            );
                            made = true;
                        }
                    }
                }
                continue;
            }
            let reply = match crate::slash::Slash::parse(&line) {
                crate::slash::Slash::ModelsSet {
                    provider,
                    model,
                    key,
                    when,
                    subagents,
                    max_turns,
                } => self.apply_models_line(
                    &provider,
                    model.as_deref(),
                    key.as_deref(),
                    subagents,
                    SwitchWhen::of_line(when),
                    max_turns,
                ),
                // The picker only says yes to a model switch, so this is a bug in the predicate rather than a verb.
                // Answered rather than dropped: the command has been taken out of the queue, and a command that
                // vanishes without a word is the failure this tree keeps deleting.
                _ => crate::slash::SlashReply {
                    lines: vec![format!(
                        "/{}: not a model switch this turn can apply, so nothing moved",
                        crate::slash::echo(&line)
                    )],
                    ok: false,
                },
            };
            // The reply the worker would have published - the same two codes and
            // the same body, so "what did my switch do" does not depend on which thread
            // happened to apply it. `apply_queued_mode`'s rule, one verb along.
            let (code, detail) = reply.warning(&line);
            self.hub.warn(code, detail);
        }
        made
    }

    /// The picker half of [`Harness::apply_queued_model`]: the next queued command
    /// this running turn can carry out, with the verb's own grammar answering.
    fn take_queued_model(&self) -> Option<letibot_sessionlog::hub::QueuedCommand> {
        let foreign = self.on_foreign_weights();
        self.hub.try_command_for_running_turn(|kind| match kind {
            letibot_sessionlog::hub::CommandKind::Slash { line } => {
                crate::slash::mid_turn_switch_ok(line, foreign)
            }
            _ => false,
        })
    }

    /// The prompt is OUT on this attempt and nothing has come back, published before the send so
    /// a head can say what is happening instead of `Responding`. One event per send; a head takes
    /// it down on the first thing that proves the door answered.
    ///
    /// `cold` is the one cache claim this daemon is entitled to: a door absent from
    /// [`Harness::doors_sent`] has never seen these bytes. A warm door says nothing rather than
    /// guessing.
    ///
    /// Answers the host this attempt goes to, which the round keeps: a failure is filed against the
    /// door that TOOK the request, and by the time one is filed a switch may have moved the session.
    fn announce_first_byte(&mut self, attempt: u32) -> String {
        let host = retry_host(self.provider.as_deref(), &self.cfg.endpoint);
        let cold = !self.doors_sent.contains(&host);
        let tokens = self
            .measured_prompt()
            .unwrap_or_else(|| self.wall_count(self.sent_len()));
        // The round's own bound, which `take_the_round` counts in and the head only draws: a
        // session that retries nothing says one, and a door with no first-byte knob (the local
        // one, whose silence is its own prefill) has no deadline to show.
        let budget = if self.cfg.http_retries == 0 {
            1
        } else {
            FIRST_BYTE_ATTEMPTS
        };
        let deadline_ms = self
            .provider
            .as_ref()
            .and_then(|p| p.first_byte_deadline())
            .map(|d| d.as_millis() as u64);
        self.doors_sent.insert(host.clone());
        self.hub.publish(SessionEvent::FirstByte {
            model: self.model_name(),
            host: host.clone(),
            tokens,
            cold,
            attempt,
            of: budget,
            deadline_ms,
        });
        host
    }

    /// Records a failed attempt on the outage. The host named is the one contacted, not the local endpoint:
    /// `host` is what the ATTEMPT was sent to, read before the request left, because a switch taken at the
    /// boundary between the send and this call moves `self.provider` and the failure still belongs to the
    /// door that took it.
    /// From the second failure it moves the session's ONE live line - never a row: the line is withdrawn when
    /// the ladder ends, and a failure the ladder never retried is not an outage at all.
    fn outage_failed(&mut self, e: &letibot_turn::HttpError, host: &str, restarting: bool) {
        let host = host.to_string();
        let now = letibot_sessionlog::event::now_ms();
        let reason = letibot_http::retry::Policy::brief(e);
        // One line per failed attempt for the popup, with the clock when there is one: an attempt that
        // cannot say when it happened still says what happened.
        let stamp = |reason: &str| match outage_clock(now) {
            Some(at) => format!("{at} · {reason}"),
            None => reason.to_string(),
        };
        // A failure against a DIFFERENT host is a different outage: `/models` and a fallback both move this, and two
        // endpoints' attempts are not one counter. The line it displaces is withdrawn, since left live it would say
        // `retrying` for a host this session no longer fails against.
        let displaced = match &mut self.outage {
            Some(o) if o.host == host => {
                o.attempts += 1;
                o.last_ms = now;
                o.said = e.to_string();
                o.reason = reason.clone();
                o.log.push(stamp(&reason));
                None
            }
            slot => slot.replace(Outage {
                host: host.clone(),
                attempts: 1,
                began_ms: now,
                last_ms: now,
                said: e.to_string(),
                reason: reason.clone(),
                log: vec![stamp(&reason)],
                // The bound a refused connect is retried to, so the line says `retry n/N`.
                // A restarting self door is not bounded by a count, so its line says the
                // count alone.
                unreachable_of: (refused_connection(e) && !restarting)
                    .then(|| UNREACHABLE_ATTEMPTS.min(self.cfg.http_retries.saturating_add(1))),
                shown: false,
            }),
        };
        if let Some(old) = displaced {
            // The session moved to another door; this one did not give up. Its own outcome, so the
            // row does not blame a host for a call that belonged to another.
            self.end_outage(&old, Ended::Moved);
        }
        if let Some(o) = self.outage.as_mut()
            && (o.attempts >= 2 || o.unreachable_of.is_some_and(|of| of > 1))
        {
            o.shown = true;
        }
        if let Some(o) = self.outage.as_ref().filter(|o| o.shown) {
            self.publish_live(o, None);
        }
    }

    /// The ladder is about to wait: the line moves to say when it sends again. From the first
    /// failure, so a 429's wait is on the screen at once and not after the second attempt fails.
    fn announce_wait(&mut self, wait: std::time::Duration) {
        let Some(o) = self.outage.as_mut() else {
            return;
        };
        o.shown = true;
        let next = letibot_sessionlog::event::now_ms().saturating_add(wait.as_millis() as u64);
        if let Some(o) = self.outage.as_ref() {
            self.publish_live(o, Some(next));
        }
    }

    /// The line's current value, published: the ladder is still trying, so there is no ending on it.
    /// The wire still has a field for one - a daemon ahead of this build may settle a line - and this
    /// build ends one only by withdrawing it.
    fn publish_live(&self, outage: &Outage, next_ms: Option<u64>) {
        self.hub.publish(SessionEvent::ModelRetry {
            host: outage.host.clone(),
            attempts: outage.attempts,
            said: outage.retrying(),
            log: outage.log.clone(),
            ended: None,
            gone: false,
            next_ms,
        });
    }

    /// The line is over and leaves nothing on the screen: the endpoint came back, or the one row that
    /// says the news is filed beside it. A head drops the line rather than settling it, because a
    /// recovered retry is not a finding and a spent ladder has a row of its own.
    fn withdraw_series(&self, outage: &Outage) {
        if !outage.shown {
            return;
        }
        self.hub.publish(SessionEvent::ModelRetry {
            host: outage.host.clone(),
            attempts: outage.attempts,
            said: outage.retrying(),
            log: outage.log.clone(),
            ended: None,
            gone: true,
            next_ms: None,
        });
    }

    /// The outage is over: takes the record, withdraws the line, and files the ONE row it is worth.
    /// `answered` is any round ending on something other than an HTTP failure.
    fn settle_outage(&mut self, answered: bool) {
        let Some(outage) = self.outage.take() else {
            return;
        };
        self.end_outage(
            &outage,
            if answered {
                Ended::Answered
            } else {
                Ended::GaveUp
            },
        );
        // The endpoint came back, and that is not news: a retry that worked asks nothing of the
        // reader. The count is in `metrics.db` and on the turn's own record, where a question about
        // the ladder belongs.
        if answered {
            return;
        }
        // A failure the ladder never retried (`http_retries = 0`) is not an outage: `turn_failed` is
        // the whole news, and no line was ever published for it.
        if outage.attempts < 2 {
            return;
        }
        self.hub
            .warn("model_endpoint_retry", outage.did_not_answer());
        self.note_provider_trouble();
    }

    /// The outage is over and something else is the news: the count goes to `metrics.db` and the
    /// line leaves the screen. One function because `settle_outage` is not the only ending.
    fn end_outage(&mut self, outage: &Outage, ended: Ended) {
        self.meter.retry(
            &self.cfg.session_id,
            &outage.host,
            outage.attempts,
            outage.began_ms,
            outage.last_ms,
            ended.word(),
        );
        self.withdraw_series(outage);
    }

    /// A limit's or a refusal's own words, kept where a later diagnosis can read them: the
    /// warning is a developer code, so it lands in the daemon log as well as on the session.
    fn record_refusal(&self, e: &letibot_turn::HttpError) {
        if let Some(letibot_http::retry::Trouble::Quota) = letibot_http::retry::Policy::trouble(e)
            && let Some(pc) = &self.cfg.provider
        {
            let code = match e {
                letibot_turn::HttpError::Status { body, .. } => letibot_http::zai::code(body),
                _ => None,
            };
            let now = letibot_sessionlog::event::now_ms();
            let kept = super::door_limits::Kept::of(e, now);
            super::door_limits::note_refused(&pc.name, code, now);
            // And the door, when it is money. A balance is the one refusal no wait and no second
            // call changes, so the fact is kept for the daemon's life and every later spawn and
            // turn checks it before spending a request.
            if letibot_http::retry::Policy::is_out_of_money(e)
                && let Some(kept) = kept.clone()
            {
                super::door_limits::note_out_of_balance(&pc.name, kept.clone());
                // And the ACCOUNT, which is the wider half: a `402` is the key's, not one model's,
                // so every preset that routes to it is out until a call on it succeeds. This is the
                // fact `fall_back_from` filters by, and it is written before the chooser runs.
                if let Some(account) = self.account_of(&pc.name) {
                    super::door_limits::note_account_out(&account, kept);
                }
            }
        }
        let worth = letibot_http::retry::Policy::trouble(e).is_some()
            || !letibot_http::retry::Policy::standard().class(e).retryable();
        if !worth {
            return;
        }
        let key = self
            .cfg
            .provider
            .as_ref()
            .and_then(|p| p.api_key.as_deref());
        let secrets: Vec<&str> = key.into_iter().collect();
        if let Some(r) = super::refusal::Refusal::of(e, &secrets) {
            self.hub.warn(
                "provider_refusal_body",
                format!("{} said {}", self.model_name(), r.line()),
            );
        }
        // A door that does not carry the model names none of its own, and "model not found" is
        // the refusal with no fix in it: the catalogue's list and the door's default are the fix,
        // and they are said only where the catalogue has the evidence.
        if let Some(pc) = &self.cfg.provider
            && let Ok(preset) =
                letibot_provider::registry::lookup(&pc.name, self.cfg.providers_file.as_deref())
            && let Some(said) = letibot_provider::name::unknown_model(
                preset,
                pc.model.as_deref().unwrap_or_default(),
                self.cfg.providers_file.as_deref(),
                &letibot_provider::catalogue::Catalogue::load(),
            )
        {
            self.hub.warn("model_not_carried", said);
        }
    }

    fn publish_trouble(&mut self, e: &letibot_turn::HttpError, switched_to: Option<String>) {
        let Some(trouble) = letibot_http::retry::Policy::trouble(e) else {
            return;
        };
        let kind = trouble.name().to_string();
        self.trouble_count = if self.trouble_kind == kind {
            self.trouble_count + 1
        } else {
            1
        };
        self.trouble_kind = kind.clone();
        let quota = kind == "quota";
        self.hub.publish(SessionEvent::ProviderTrouble {
            kind,
            // The model the round was on, named before any switch is applied: the fact is about the
            // provider that failed, and `switched_to` is the answer to where the session went instead.
            model: self.model_name(),
            detail: one_line(&e.to_string(), 240),
            reset_ms: letibot_http::retry::Policy::reset_ms(e, letibot_sessionlog::event::now_ms()),
            count: self.trouble_count,
            switched_to,
        });
        // A spent account is the one trouble filed as a warning a head holds standing; the other
        // kinds are the live line's and are lifted by its own ending.
        if quota {
            self.note_provider_trouble();
        }
    }

    /// Is the model itself the likely fault? A refusal, a spent account, a server that is down, or a run
    /// of timeouts long enough to stop reading as weather. The first two are the provider's own words; a
    /// timeout says nothing about the model on its own, which is why it has to repeat - EXCEPT the one
    /// timeout the daemon has already bounded out of the turn, which needs no repetition.
    fn worth_moving_for(&self, e: &letibot_turn::HttpError) -> bool {
        use letibot_http::retry::Trouble;
        match letibot_http::retry::Policy::trouble(e) {
            Some(Trouble::Quota | Trouble::RateLimit) => true,
            Some(Trouble::Timeout) => {
                let this_one = if self.trouble_kind == "timeout" {
                    self.trouble_count + 1
                } else {
                    1
                };
                // A door that failed to send a first byte three times this turn has said all a
                // timeout can say, and the first-byte bound will not send this prompt there again:
                // what is left is the fallback or an ended turn. Every other timeout keeps the
                // count, since one timeout says nothing about the model.
                self.first_byte_ending.is_some()
                    || this_one >= self.cfg.fallback_after_timeouts.max(1)
            }
            // A stall is a round that is slow, and a round that is slow may still answer; a 5xx is
            // `model_refused`'s and was the original rule - EXCEPT a 5xx that names the template
            // rule, which is a fact about the conversation's SHAPE that the door has just learned
            // from: the provider flips that door to `as_user` for the daemon's life, so the next
            // round on it is sent differently, and moving the session away would spend a metered
            // model on a refusal this door can now serve.
            // An address with nothing behind it is the model being out, whether or not the
            // wire failure says so: `[fallback]` is the answer to a server nobody started.
            Some(Trouble::Stall) | None => {
                letibot_http::retry::Policy::nothing_listens(e)
                    || (model_refused(e) && !named_a_template_exception(e))
            }
        }
    }

    /// The model is out and a `[fallback] models` entry exists, tried once each. Records the move
    /// without making it: a re-issued round carries the old turn's rest, which a thinking-mode
    /// provider refuses. One move makes it at once rather than at the turn's end - the LIMIT's, in
    /// `take_the_round`, where the round that hit the limit recorded nothing and is asked again on
    /// the model that answers; a dead endpoint's move keeps the turn-end shape, because its
    /// notice says so and the turn a refusal ends is owed a continuation. Triggers: provider
    /// refusal, spent account, 5xx, or a long timeout run. Metered names only.
    pub(crate) fn fall_back_from(
        &mut self,
        e: &letibot_turn::HttpError,
        tried: &mut Vec<String>,
    ) -> Option<String> {
        let here = self.model_name();
        // A model a person or a seat chose waits for its moment: `[fallback]` does not replace it.
        // A limit takes it up at once instead (`after_the_ladder`).
        if self.chosen_switch_waiting().is_some() {
            return None;
        }
        let mut list =
            crate::leticode_config::fallback_for(&self.cfg.fallback_for, &self.cfg.fallback, &here)
                .to_vec();
        // A refusal about MONEY is the same model's question, not another model's. The account
        // behind this door cannot pay, and a sibling door of the same vendor (`glm-coding` for `glm`,
        // `deepseek-anthropic` for `deepseek`) is the SAME model on a different bill - the move that
        // keeps the conversation together and the one the operator made by hand when four spawns
        // died on `429 (1113)`. Ahead of `[fallback]`'s names, which are about a model being out.
        if letibot_http::retry::Policy::is_out_of_money(e) {
            let mut siblings = self.the_same_model_elsewhere();
            siblings.append(&mut list);
            list = siblings;
        }
        if !self.worth_moving_for(e) || list.is_empty() {
            return None;
        }
        if let letibot_turn::HttpError::Status { body, .. } = e
            && letibot_turn::context_length_refusal(body).is_some()
        {
            return None;
        }
        for name in list {
            // Once each, never the model that just refused. Skipped: a spent name, the one answering (a
            // no-op switch), and one the provider has put a time on - a limited fallback is no fallback.
            if tried.contains(&name) || name == here {
                continue;
            }
            if self.limited_until(&name).is_some() {
                self.fallback_skip(
                    &name,
                    "the provider has already put a time on this model's own limit, so a switch \
                     there would meet the same refusal",
                );
                continue;
            }
            // And one behind a key that cannot pay. A `402` is the ACCOUNT's: the operator's
            // `deepseek-flash` answered it, the list went on to `deepseek-v4-flash`, and that is
            // the same empty account. Every preset that routes to it is out, daemon-wide, until a
            // call on it succeeds.
            if let Some(why) = self.account_out_of(&name) {
                self.fallback_skip(&name, &why);
                continue;
            }
            // And a door already marked out of balance in its own name: the account is the wider
            // fact, and a `providers.toml` door is not in `presets::ALL`, so this is the half the
            // account rule cannot see.
            if let Some(why) = self.door_out_of_balance(&name) {
                self.fallback_skip(&name, &why);
                continue;
            }
            // A smaller window is taken with a fold at the move, unless that fold already
            // failed for this session: then it would fail again every turn.
            if self.move_fold_failed
                && let Some((resident, window)) = self.too_small_for_it_by_name(&name)
            {
                self.fallback_skip(
                    &name,
                    &format!(
                        "this conversation holds about {resident} tokens and that door's window \
                         is {window}, and a fold to fit a smaller window already failed for this \
                         session"
                    ),
                );
                continue;
            }
            // And one whose server says every seat is working. A fallback exists to escape a
            // door that cannot answer, and a seat this box cannot get is that same wait wearing a
            // new name — with the count read at the server, so the sessions other hosts are running
            // there are in it. `switch_on_a_refusal` would refuse it anyway; saying it here is what
            // puts the numbers in the skip line instead of in a build failure.
            if let Some((busy, capacity)) = self.no_seat_for_by_name(&name) {
                self.fallback_skip(
                    &name,
                    &format!(
                        "all {capacity} of its seats are working ({busy}/{capacity} busy on the \
                         server), so a round moved there would queue inside it"
                    ),
                );
                continue;
            }
            tried.push(name.clone());
            match self.switch_on_a_refusal(&name, e) {
                Ok(target) => return Some(target),
                Err(why) => self.fallback_skip(&name, &why),
            }
        }
        None
    }

    /// The account behind a switch name - `deepseek` of `deepseek/deepseek-v4-flash`, then
    /// [`letibot_provider::registry::lookup`] for the door's host and key variable. `None` for a
    /// name that resolves to no door, which the switch below refuses by name anyway. Reads the
    /// providers file, so it is asked only of a refusal, of a fallback's candidates, and of an
    /// answered round while some account is out (`limit::a_round_answered`).
    pub(super) fn account_of(&self, door: &str) -> Option<String> {
        letibot_provider::registry::lookup(door, self.cfg.providers_file.as_deref())
            .ok()
            .map(|p| p.account())
    }

    /// Why `name` is no fallback: the key behind its door cannot pay. `None` when the account can.
    pub(super) fn account_out_of(&self, name: &str) -> Option<String> {
        if !super::door_limits::any_account_out() {
            return None;
        }
        let door = super::door_limits::door_of(name);
        let account = self.account_of(door)?;
        let said = super::door_limits::account_out(&account)?;
        Some(super::door_limits::account_out_words(
            door,
            &said,
            letibot_sessionlog::event::now_ms(),
        ))
    }

    /// Why a round must not be sent to `name`'s door: this daemon has already been told the account
    /// behind it cannot pay. Both halves, the door's own mark and the account's - the door is what a
    /// spawn or a turn names, and the account is what every door on one key shares.
    pub(crate) fn door_out_of_balance(&self, name: &str) -> Option<String> {
        let door = super::door_limits::door_of(name);
        super::door_limits::why_not(
            door,
            &|| self.account_of(door),
            letibot_sessionlog::event::now_ms(),
        )
    }

    /// Why this session's own door must not be sent a request, with the refusal the daemon kept
    /// so the sentence can carry the vendor's own words. `None` in the ordinary case - and the cheap
    /// question first, since nothing here reads the providers file while no door is out.
    fn a_door_that_cannot_pay(&self) -> Option<(String, letibot_turn::HttpError)> {
        let pc = self.cfg.provider.as_ref()?;
        if !super::door_limits::any_door_out_of_balance() && !super::door_limits::any_account_out()
        {
            return None;
        }
        let why = self.door_out_of_balance(&pc.name)?;
        let kept = super::door_limits::cannot_pay(&pc.name, &|| self.account_of(&pc.name))?;
        Some((why, kept.again()))
    }

    /// The same model on another door of the same vendor, as `/models` spellings - empty when this
    /// session is not on a metered model. `glm/glm-5.4` answers `glm-coding/glm-5.4` and
    /// `glm-coding-cn/glm-5.4`, in `presets::ALL`'s order; which of them CAN take it is the
    /// chooser's to say, since only the door's key and its catalogue window can answer that.
    fn the_same_model_elsewhere(&self) -> Vec<String> {
        let Some(pc) = &self.cfg.provider else {
            return Vec::new();
        };
        let Ok(door) =
            letibot_provider::registry::lookup(&pc.name, self.cfg.providers_file.as_deref())
        else {
            return Vec::new();
        };
        let model = pc.model.clone().unwrap_or_else(|| {
            let cat = letibot_provider::catalogue::Catalogue::load();
            letibot_provider::name::default_model(door, None, &cat)
        });
        door.family_doors()
            .into_iter()
            .filter(|p| p.name != door.name)
            .map(|p| format!("{}/{model}", p.name))
            .collect()
    }

    /// Move this session to `name` after a refusal, and arm the continuation that carries the
    /// turn there. `Err` is why `name` cannot be taken; nothing has changed then.
    pub(crate) fn switch_on_a_refusal(
        &mut self,
        name: &str,
        e: &letibot_turn::HttpError,
    ) -> Result<String, String> {
        let here = self.model_name();
        let (provider, model) = crate::slash::split_model_name(name);
        // The resolver's own notes are dropped on the success arm, deliberately: a
        // fallback is a switch nobody typed, so the sentence that has to be right is
        // `fallback_notice`'s, said by the caller with the provider's refusal in it.
        let (choice, _notes) = match crate::slash::models_choice(
            &provider,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        ) {
            Ok(x) => x,
            Err(lines) => return Err(lines.join(" ")),
        };
        let crate::slash::ModelChoice::Metered(pc) = choice else {
            return Err(
                "a metered model is the only thing an automatic switch may land on, and \
                 this one is the daemon's own server or a fleet model — either can re-render the \
                 conversation into a fork, which is not something the daemon's own switch \
                 should do unbidden"
                    .into(),
            );
        };
        // The note the `models_choice` resolver came back with is not carried: a
        // fallback is a switch nobody typed, so the sentence that matters is
        // `fallback_notice`'s, said by the caller with the provider's own refusal in it.
        let target = model_name_of(&Some(pc.clone()));
        self.refused_door = Some(here.clone());
        self.pend_switch_at_said(Some(pc), target.clone(), SwitchWhen::TurnEnd, true, true);
        // A move made for MONEY leaves the way home open: the door it left is out of the way the
        // moment a call on its account succeeds, and the next turn is decided again
        // (`reconsider_the_fallback_home`). Other refusals have no such fact to wait on, so their
        // move stands until a person or another refusal moves it.
        if letibot_http::retry::Policy::is_out_of_money(e) {
            self.fallback_home = Some(here.clone());
        }
        // Nobody chose this one, so a pick the limit's way back held no longer says what answers.
        self.a_forced_switch_leaves_the_pick();
        // The work goes on: `run_turn` opens this turn after the refused one ends, with the notice as
        // its user item. Not when this turn is already a continuation, or a fallback chain would
        // ping-pong between two names for ever.
        if !self.in_fallback_continuation() {
            // The sentence goes through the one door HERE, where the two models it names are in
            // hand: `continue_after_fallback` says what this decided, and the turn opens with it.
            let said = fallback_continuation_notice(&here, &target, e);
            let facts = Facts::Fallback {
                was: here.clone(),
                now: target.clone(),
            };
            self.fallback_continuation = Some(self.say_kept(&facts, said));
        }
        Ok(target)
    }

    /// A fallback name that could not be taken, said. Its own code and not the spent ladder's: the
    /// round is still being taken again, and what this adds is why it is not going *there*.
    fn fallback_skip(&self, name: &str, why: &str) {
        self.hub.warn(
            "model_fallback_skip",
            format!(
                "`[fallback]` names `{name}` and this session cannot take it: {why}. \
                 Trying the next name."
            ),
        );
    }

    pub(crate) fn steering(&self) -> HubSteering {
        HubSteering {
            hub: self.hub.clone(),
            trail: Some(self.trail.clone()),
            // The same stack the turn's own sentences are offered to, so a bell, a parent's message
            // or an answer that arrives MID-turn is offered to the layers that own its kind.
            host: self.plugin_host(),
            injected: self.injected.clone(),
            monitors: self.monitors.clone(),
            monitor_cursor: self.monitor_cursor.clone(),
            // The session's own set, read by the rules: what the work waits on at the
            // round boundary, the held batch only past the cap.
            deliveries: self.deliveries(),
            // And the session's own children, so a stop takes them with it. See the
            // interrupt arm of `try_next`.
            subagents: Some(self.subagents.clone()),
            held: self.handed_back.clone(),
            // And the claims a `Message` with an intent behind it registers, for the same reason.
            claims: self.intents.claims(),
            // And the same for a stop: the turn's ending reads it, and a `HubSteering` built per
            // round would report a round's stop as nothing at all.
            stopped: self.stopped.clone(),
            // And the stall reading, for `switch_asked`'s reason: a plain `/models` line is taken
            // up mid-round only while the round is stalled, as it cuts the call like `now`.
            stalled: self.stalled.clone(),
            // The one fact `mid_turn_switch_ok` reads, so the stalled round's pickup refuses
            // exactly the lines the attempt boundary would.
            on_foreign_weights: self.on_foreign_weights(),
            // And the unsaved buffers this prompt carried, for `held`'s reason: a mark the reply
            // makes is anchored to them, and the round that reads them is not the one that took them.
            unsaved: self.unsaved.clone(),
            // And the board, so the operator's answer lands mid-turn. See the `AnswerTodo` arm.
            todos: Some(self.todos.clone()),
            // And this session's own parent, so a message's sentence says which way the edge
            // runs - the same field `submit_a_parents_message` reads, so the two doors word it
            // identically.
            parent: self.cfg.parent_session_id.clone(),
            at_boundary: false,
            opening: false,
            cheap: self.cheap_turn,
            switch_ask: Some(self.switch_ask.clone()),
            blobs: self.cfg.blob_dir(),
        }
    }

    /// The `steer_` input's `after`, off the flag a compaction's fork leaves. Taken, so it describes
    /// one turn: the next turn begins on a record only if something folded again between them.
    pub(crate) fn after_the_fold(&mut self) -> letibot_plugin::steer::After {
        if std::mem::take(&mut self.folded) {
            letibot_plugin::steer::After::Compaction
        } else {
            letibot_plugin::steer::After::Turn
        }
    }

    /// The turn's end offered to a `steer_` layer, with the harness's own detectors as the facts
    /// it reads to overrule them. `None` is *no layer decided* - no layer on the stack, a trap, or an
    /// answer the host refused - and the harness's own answer then stands.
    fn steer_at_the_turn_end(
        &self,
        at: TurnEnd<'_>,
        here: &letibot_plugin::steer::Here,
    ) -> Option<letibot_plugin::steer::Decision> {
        use letibot_plugin::steer;
        let host = self.plugin_host()?;
        // Asked before the facts are gathered: a session with no layer must not pay a `git status`
        // for a deliverable nothing reads.
        if !host.answers(steer::HOOK) {
            return None;
        }
        let input = steer::Input {
            v: letibot_plugin::V,
            reply_tail: reply_tail(at.reply),
            open_rows: self.plan_rows(),
            native: at.native,
            intent: at.intent,
            deliverable: self
                .deliverable
                .as_ref()
                .and_then(|d| d.uncommitted())
                .map(|uncommitted| steer::Deliverable { uncommitted }),
            claim: at.claim.as_ref().and_then(|(line, facts)| match facts {
                Facts::ContextClaim { resident, window } => Some(steer::Claim {
                    line: line.clone(),
                    resident: *resident,
                    window: *window,
                }),
                _ => None,
            }),
            stall_rounds: at.stall_rounds,
            after: at.after,
            budget: steer::Budget {
                continues_left: here.continues_left,
            },
        };
        host.steer(&self.hub, &input, here)
    }

    /// The intent diff at a turn boundary, or `None` when there is nothing to say, which is the common case. Two
    /// questions, both asking whether the turn stopped with something it said it would do still open: the ledger's
    /// declared intentions and the model's own plan. Both are true and are joined. The prose half is opt-in.
    fn close_the_turn(&self, turn_id: &str, items: &[TranscriptItem]) -> Option<String> {
        // The plan is not checked here any more: the turn boundary is for a claim about the turn that just ended,
        // while the plan is a standing fact about the session, and checking it here gave both failure modes at once.
        // It is delivered by the idle clock instead, and `None` here is what makes that true.
        self.close_the_turn_with(turn_id, items)
    }

    /// The intent finding for a turn that has just ended: a named function because it is the seam the tests reach,
    /// and now the whole of the turn-boundary check. The plan's finding is not joined here, so a reader looking for
    /// the todo check will not find it at this layer: it is `nag_turn`, on the idle clock.
    fn close_the_turn_with(&self, turn_id: &str, items: &[TranscriptItem]) -> Option<String> {
        // one plan tool per seat. Where it is `todo_write`, the intent ledger's own
        // board is empty and the check reads the `todo_write` board instead.
        let seated = tool_names(&self.prefix.tools_json);
        let plan = (seated.contains("todo_write") && !seated.contains("todo"))
            .then(|| intent_tools::ledger::Board::of_plan(&self.todos.snapshot()));
        let prose = self.cfg.prose_nudge(&self.model_name()).0;
        steer_for_turn_over(&self.intent, prose, turn_id, items, plan)
    }

    /// One round's context claim, judged, logged and warned about. The line for the MODEL is returned, for the
    /// caller to deliver where the round's shape says it goes: a notice after a turn that ended, the step boundary
    /// for one still calling tools.
    fn judge_context_claim(
        &mut self,
        check: &mut crate::context_claim::Check,
        text: &str,
        reasoning: bool,
        compacting: bool,
    ) -> Option<(String, Facts)> {
        use crate::context_claim::{REPEATED, Verdict};
        if text.trim().is_empty() {
            return None;
        }
        let fill = self.context_fill();
        // The numbers the sentence is about, handed with it: the door's facts and the verdict's own
        // measurement are the same reading, taken once.
        let facts = Facts::ContextClaim {
            resident: fill.map(|f| f.resident).unwrap_or(0),
            window: fill.map(|f| f.window).unwrap_or(0),
        };
        let mut finding = match reasoning {
            false => check.judge(text, fill)?,
            true => check.judge_reasoning(text, fill)?,
        };
        // with auto-compaction off, "the harness handles it" is false - nothing compacts
        // at the wall (`turn_tail` says so when the turn stops there) - so the model is told
        // nothing, and the operator is not told it was. The claim is still logged and measured.
        if !self.cfg.auto_compact || compacting {
            finding.verdict = Verdict::Quiet;
        }
        finding.log(&self.cfg.daemon_logs(), &self.cfg.session_id);
        crate::instruments::context_claim(&self.cfg.session_id, &finding);
        match finding.verdict {
            Verdict::Slap(line) => Some((line, facts)),
            Verdict::Repeated(detail) => {
                self.hub.warn(REPEATED, detail);
                None
            }
            Verdict::Quiet => None,
        }
    }

    /// The session's fill, as the wall judges it: the one place a claim's measurement is read, so the day the wall's
    /// measurement changes this changes with it. The verdict is the wall's own predicate, and the numbers are in the
    /// units the head shows. `None` when the window is unknown, since not knowing is not a measurement.
    fn context_fill(&mut self) -> Option<crate::context_claim::Fill> {
        // The count, the one the head and the wall show: `measure_resident` refreshes the scale from the
        // provider's last count plus what was sent since, so every reader below takes that one number rather than the
        // ledger's reasoning-heavy length.
        self.measure_resident();
        self.cfg.planning_window()?;
        let resident = self.sent_len();
        Some(crate::context_claim::Fill {
            resident: self.wall_count(resident),
            // The window as it was GIVEN (`shown_wall`, the rule for a line), not
            // `shown_tokens(planning_window())` - a round trip through the ratio, which is where
            // every row of the log got `999999` for a 1,000,000-token window.
            window: self.cfg.shown_wall().0,
            at_wall: self.cfg.at_the_wall(resident),
        })
    }

    /// File a round's offer lines, once. A round asked again over the same rows composes the same
    /// offers, so a line no answer has followed yet is not filed twice.
    pub(crate) fn file_offer_lines(
        &mut self,
        mut lines: Vec<TranscriptItem>,
    ) -> Result<(), HarnessError> {
        let unanswered = self
            .session
            .items
            .iter()
            .rposition(|i| matches!(i, TranscriptItem::Assistant { .. }))
            .map_or(0, |at| at + 1);
        for l in &mut lines {
            if let (Some(o), TranscriptItem::Notice { text, .. }) = (Offered::of(l), &*l) {
                let body = match o.offer {
                    OfferKind::Skill => self.skills.load(&o.target),
                    OfferKind::Note => crate::standing_notes::Reader::new(
                        &*self.runtime.backend,
                        &self.cfg.workspace,
                    )
                    .with_notes(self.cfg.project_notes())
                    .read(std::path::Path::new(&o.target)),
                    _ => None,
                };
                if let Some(body) = body {
                    *l = o.with_body(&body).row(text.clone());
                }
            }
        }
        lines.retain(|l| !self.session.items[unanswered..].contains(l));
        self.append_offer_rows(&mut lines)
    }

    /// File staged offer rows at a round boundary, after the results: a row between a call and its
    /// result closes the pairing window.
    pub(crate) fn append_offer_rows(
        &mut self,
        staged: &mut Vec<TranscriptItem>,
    ) -> Result<(), HarnessError> {
        if staged.is_empty() {
            return Ok(());
        }
        let items = std::mem::take(staged);
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session.append_items(&self.engine, &items, &mut sink)?;
        self.reconcile(&mut sink, &items);
        self.persist()
    }

    /// Tell this session's model something the HARNESS found, without running a turn: a plugin failure is a fact
    /// the model can fix and only the harness can put in front of it. It is `append_notice` and not a turn, because a
    /// layer that failed to load is no reason to spend a generation.
    pub(crate) fn note_to_model(&mut self, text: &str) -> Result<(), HarnessError> {
        // Not through the `notice` hook, on purpose: this is a plugin layer's own failure, and a layer that traps
        // inside the hook that reports trapping would be a loop with a model at the end of it.
        self.record_notice(text)
    }

    /// The one door a model-facing sentence goes through: offered to the `notice_<kind>` layer, and
    /// `None` when a layer dropped a droppable kind. With no layer the sentence is the harness's own.
    pub(crate) fn say(&self, facts: &Facts, text: &str) -> Option<String> {
        say(self.plugin_host().as_deref(), &self.hub, facts, text)
    }

    /// [`Harness::say`] for a kind the model is owed: a must-see notice cannot be dropped, so this
    /// answers the sentence itself. A kind that is NOT must-see must go through `say`, or the
    /// `Option` it answers would be thrown away here.
    pub(crate) fn say_kept(&self, facts: &Facts, text: String) -> String {
        match self.say(facts, &text) {
            Some(said) => said,
            // Unreachable while the kind is must-see, and the harness's own words are the right
            // answer if that ever changes: a fact the model is owed is not lost to a bug.
            None => text,
        }
    }

    /// [`Harness::say`] over the batch a wake composed from one source - the queue's sentences, the
    /// monitor firings, the jobs that settled.
    fn say_all(&self, facts: &Facts, lines: Vec<String>) -> Vec<String> {
        if lines.is_empty() {
            return lines;
        }
        let host = self.plugin_host();
        lines
            .into_iter()
            .filter_map(|line| say(host.as_deref(), &self.hub, facts, &line))
            .collect()
    }

    /// [`Harness::say`] for a sentence a RUNNING turn reads at its next step boundary: queued only if
    /// a layer left it standing, which a `steer`, a `stall` and a `context_claim` may not.
    fn say_mid_turn(&self, facts: &Facts, text: &str) {
        queue_mid_turn(
            self.plugin_host().as_deref(),
            &self.hub,
            &self.injected,
            facts,
            text,
        );
    }

    /// A notice this harness injects, said once and dropped if a layer dropped it.
    ///
    /// The kinds are `letibot_plugin::notice`'s; the sentence is the site's own.
    fn append_notice(&mut self, facts: &Facts, text: &str) -> Result<(), HarnessError> {
        let Some(text) = self.say(facts, text) else {
            return Ok(());
        };
        self.record_notice(&text)
    }

    /// The row itself, whoever decided the sentence.
    /// The policy skills the shadow saw applying, delivered as rules in a notice that stays in the
    /// transcript: a required rule must outlive the round, which an offer's tail line does not.
    fn deliver_required_policies(
        &mut self,
        required: &[(String, String)],
    ) -> Result<(), HarnessError> {
        if required.is_empty() {
            return Ok(());
        }
        let live = self.skills.model_skills();
        for (name, quote) in required {
            let Some(skill) = live.iter().find(|s| s.name == *name && s.policy) else {
                continue;
            };
            if !self.policy_held.mark(name) {
                continue;
            }
            let at = format!(
                "what this session is doing now (the shadow reviewer saw it apply: {quote:?})"
            );
            self.record_notice(&crate::policy_skills::rules(skill, &at))?;
        }
        Ok(())
    }

    pub(super) fn record_notice(&mut self, text: &str) -> Result<(), HarnessError> {
        // The harness talking to itself, recorded as such, so a salvage notice or an intent nudge can never be read
        // back as the operator authorising the action it is about: the whole reason `Speaker` has three values.
        self.trail.say(Speaker::Agent, text, Some(Instant::now()));
        let item = TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        };
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, std::slice::from_ref(&item), &mut sink)?;
        self.reconcile(&mut sink, std::slice::from_ref(&item));
        self.persist()
    }

    /// Say the calls the gate admitted without asking anybody, one row each, at the round boundary: the one point
    /// in a turn where a row can be appended without landing between a tool call and its result. A session with no
    /// admission sink pays one lock.
    fn flush_gate_admissions(&mut self) -> Result<(), HarnessError> {
        let lines: Vec<String> = {
            let mut q = self
                .gate_admissions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        for line in lines {
            self.append_notice(&Facts::Gate, &line)?;
        }
        Ok(())
    }

    /// Attach content to the rows the log already announced, and say what this round appended: the
    /// sink holds each row with its id off the one event, so nothing is paired by position.
    pub(crate) fn reconcile(
        &mut self,
        sink: &mut CapturingSink,
        items: &[TranscriptItem],
    ) -> Vec<TranscriptItem> {
        // What this session now holds, restated here because this is the one function every append goes through,
        // so the census's number is a walk of the transcript as it is and not a counter that can drift from it.
        self.restate_footprint();
        let announced = reconcile_rows(&self.hub, sink, items);
        // When each of those rows went out on the log: the clock the store keeps as the row's
        // `created_at`, read here because the sink saw it on the envelope as it left.
        self.row_times.extend(sink.take_times());
        // The trail's denominator, counted where every appended batch passes.
        // `messages_scanned` has to be what was looked at, and this is the one
        // place that knows how much there is.
        self.trail.note_items(announced.len());
        self.forget_what_was_read(&announced);
        // And what each reply cited, read now - the moment it landed.
        for (id, item) in &announced {
            self.publish_citations(id, item);
        }
        announced.into_iter().map(|(_, item)| item).collect()
    }

    /// A `job_output` that answered is the model reading the job itself: the job's completion, if it
    /// ended and is still owed, is not said to it again later. Read over the rows the round
    /// ANNOUNCED, so a result appended by an attempt that a retry then replaced still counts as read.
    fn forget_what_was_read(&self, rows: &[(String, TranscriptItem)]) {
        let Some(watch) = self.job_watch.as_ref() else {
            return;
        };
        for (_, item) in rows {
            let TranscriptItem::ToolResult {
                call_id,
                name,
                outcome,
                ..
            } = item
            else {
                continue;
            };
            if name != "job_output" || !matches!(outcome, letibot_transcript::ToolOutcome::Ok) {
                continue;
            }
            let job = self.session.items.iter().rev().find_map(|i| match i {
                TranscriptItem::Assistant { tool_calls, .. } => tool_calls
                    .iter()
                    .find(|c| &c.id == call_id)
                    .and_then(|c| serde_json::from_str::<serde_json::Value>(&c.arguments).ok())
                    .and_then(|v| v.get("job").and_then(|j| j.as_str()).map(str::to_string)),
                _ => None,
            });
            if let Some(job) = job {
                watch.forget_read(&job);
            }
        }
    }

    /// The lines a reply cites, published after its row: the stored snapshot if any (a restored or
    /// forked reply shows what it cited when written), else the file now or this turn's unsaved
    /// buffer, which is what the model read. Silent for a row that cites nothing.
    pub(crate) fn publish_citations(&self, item_id: &str, item: &TranscriptItem) {
        let TranscriptItem::Assistant { text, .. } = item else {
            return;
        };
        let cited = crate::citations::cited_fences(text);
        if cited.is_empty() {
            return;
        }
        let hash = hex32(&Sha256::digest(text.as_bytes()).into());
        let session = &self.cfg.session_id;
        let stored = self
            .store
            .as_ref()
            .and_then(|s| s.citations(session, &hash).ok().flatten())
            .and_then(|j| serde_json::from_str::<Vec<letibot_sessionlog::Citation>>(&j).ok());
        let citations = match stored {
            Some(c) => c,
            None => {
                let backend = &self.runtime.backend;
                let read = |p: &str| backend.read(p).map_err(|e| e.to_string());
                // The prompt's own captures, taken when it was submitted: a mark on an article
                // nobody has saved lands on the buffer's lines, not on the file's stale ones.
                let held = self
                    .unsaved
                    .lock()
                    .map(|h| h.clone())
                    .unwrap_or_else(|e| e.into_inner().clone());
                let fresh: Vec<letibot_sessionlog::Citation> = cited
                    .iter()
                    .map(|c| crate::citations::snapshot(c, &held, read))
                    .collect();
                if let Some(s) = self.store.as_ref()
                    && let Ok(json) = serde_json::to_string(&fresh)
                    && let Err(e) = s.put_citations(
                        session,
                        &hash,
                        &json,
                        letibot_sessionlog::registry::now_ms(),
                    )
                {
                    eprintln!("  {session} · a reply's citations were not stored: {e}");
                }
                fresh
            }
        };
        self.hub
            .publish(letibot_sessionlog::SessionEvent::Citations {
                item_id: item_id.to_string(),
                citations,
            });
    }

    /// Run the summary turn as the compaction's progress line. Its rows are never announced: they are the old
    /// transcript's, the fork replaces them, and the record is read from the `compacted` row.
    pub(crate) fn run_summary_turn(
        engine: &mut TurnEngine,
        session: &mut Session,
        sink: &mut CapturingSink,
        ladder: &mut letibot_http::retry::Ladder,
        door: &super::comeback::SummaryDoor<'_>,
        ask: Option<&letibot_turn::SummaryAsk<'_>>,
        // The session's last measured `(ledger, model)` pair, so the progress line's size is the
        // MODEL's count of the fold's prompt while its own round has not reported one.
        measured: Option<(u64, u64)>,
    ) -> Result<(CompactionOutcome, Option<u64>), HarnessError> {
        // The summary turn is a provider call, so it walks the same ladder and its failure is said with the count
        // in it: a compaction that failed on a blip must not end the session's only chance to fold, with no way to
        // tell one attempt from six.
        loop {
            let failed = match letibot_turn::run_compaction_as_progress(
                engine,
                session,
                sink,
                door.answerer,
                ladder,
                ask,
                measured,
            ) {
                Ok(done) => return Ok(done),
                Err(e) => e,
            };
            return Err(match failed {
                TurnFailure::Http(e) if door.came_back(&e) => {
                    *ladder = letibot_http::retry::Ladder::new(ladder.policy());
                    continue;
                }
                TurnFailure::Http(e) => HarnessError::Endpoint {
                    said: ladder.ending(&e),
                    cause: e,
                },
                other => HarnessError::Turn(other),
            });
        }
    }

    /// Write every ledger row that has not reached the store yet, and persist and announce the todo list if the
    /// model wrote one. Called at every round boundary, so the pane moves with the work. The `_or_say` half is for
    /// the doors that must say the failure, not only `eprintln!` it.
    pub(crate) fn flush_todos_or_say(&mut self, what: &str) {
        if let Err(e) = self.flush_todos() {
            eprintln!("  todos: {what} could not be written down: {e}");
            self.import_note(
                "todos_not_stored",
                format!(
                    "the plan moved ({what}) and the store did not take it: {e}. The board you \
                     see is right for this daemon's life; after a restart it comes back as the \
                     store last held it."
                ),
            );
        }
    }

    pub(crate) fn flush_todos(&mut self) -> Result<(), HarnessError> {
        let v = self.todos.version();
        if v == self.todos_version {
            return Ok(());
        }
        let items = self.todos.snapshot();
        // Patient, and only then marked written: the version was recorded BEFORE the write, so a failed write left
        // the next flush seeing nothing moved and returning without writing, and a restart then reverted the
        // operator's answers and consumed conditions. A busy store is waited out, and the version moves last.
        if self.store.is_some() {
            let session = self.cfg.session_id.clone();
            self.store_patiently("todos", |store| store.put_todos(&session, &items))?;
        }
        self.todos_version = v;
        // And say it loudly when a person starts or stops being waited on: compared across flushes, so each
        // question is announced once when asked and once when settled. The settings row moves with it, because that
        // is what a head attaching later reads.
        let waiting = crate::operator_ask::waiting(&items);
        if waiting != self.asks_said {
            for (row, question) in waiting.iter().filter(|w| !self.asks_said.contains(w)) {
                self.hub.warn(
                    "waiting_on_operator",
                    crate::operator_ask::asked_words(row, question),
                );
            }
            for (row, question) in self.asks_said.iter().filter(|w| !waiting.contains(w)) {
                self.hub.warn(
                    "operator_question_settled",
                    // And WHY it stopped - an answer, a take-back and a row that closed are
                    // three different facts, and the person who was asked can only tell their own
                    // answer landed if the notice says so. See `operator_ask::settled_words`.
                    crate::operator_ask::settled_words(&items, row, question),
                );
            }
            self.asks_said = waiting;
            self.publish_settings();
        }
        let todos: Vec<TodoEntry> = items.into_iter().map(Self::todo_entry).collect();
        self.seat.todos(&todos);
        if let Some(room) = self.room_link() {
            room.todos_changed(&todos);
        }
        self.hub.publish(SessionEvent::TodosUpdated { todos });
        Ok(())
    }

    /// The store's todo shape, as the wire spells it: two types because the two crates cannot share one, and one
    /// conversion because the two shapes hold the same words.
    pub(crate) fn todo_entry(t: TodoItem) -> TodoEntry {
        TodoEntry {
            content: t.content,
            // The store's condition, as the WIRE spells it: a `match` rather than a pass-through, because the two
            // crates keep their own copy on purpose, so a variant is spelled on both sides and an unevaluable
            // condition is a compile error rather than a row that waits for ever.
            when: t.when.map(|c| match c {
                letibot_tokencore::store::TodoCondition::Job { handle } => {
                    letibot_sessionlog::event::TodoCondition::Job { handle }
                }
            }),
            // And its EDGES, by the same rule and for a second reason: the `match` is the compile-time half, and the
            // field is what lets the pane CARRY an edge rather than only draw one.
            needs: t
                .needs
                .into_iter()
                .map(|need| match need {
                    letibot_tokencore::store::TodoNeed::Row { content } => {
                        letibot_sessionlog::event::TodoNeed::Row { content }
                    }
                    // The child's id travels verbatim, the same rule `TodoBy::Parent`'s author
                    // string keeps: it is the handle `task_result` collects by, so a head that
                    // shortened it would hand the model a name nothing answers to.
                    letibot_tokencore::store::TodoNeed::Child { id } => {
                        letibot_sessionlog::event::TodoNeed::Child { id }
                    }
                    // And the job handle travels verbatim too, for the same reason one layer
                    // down: it is the name `job_output` and `job_kill` are given, and the pane has
                    // to be able to carry an edge into a job rather than only draw one.
                    letibot_tokencore::store::TodoNeed::Job { handle } => {
                        letibot_sessionlog::event::TodoNeed::Job { handle }
                    }
                    // A pid crosses with its start time, the pair that makes it exact: a head that
                    // dropped the second half would draw another process after a reuse.
                    letibot_tokencore::store::TodoNeed::Pid { pid, start } => {
                        letibot_sessionlog::event::TodoNeed::Pid { pid, start }
                    }
                    letibot_tokencore::store::TodoNeed::Monitor { name } => {
                        letibot_sessionlog::event::TodoNeed::Monitor { name }
                    }
                    // The room's item number crosses verbatim, the same rule the child's id and
                    // the job handle keep: it is what `room`'s `done`, `beat` and `abandon` take,
                    // and the head draws the edge so a person can see the row is quiet on purpose.
                    letibot_tokencore::store::TodoNeed::Room { item, working } => {
                        letibot_sessionlog::event::TodoNeed::Room { item, working }
                    }
                    // An unknown kind stays unknown on the wire, so a head that does not know one passes it back to a
                    // daemon that does rather than dropping the edge. The operator's question travels whole, since its
                    // options are what the card offers and an answer is checked against them.
                    letibot_tokencore::store::TodoNeed::Operator { question, options } => {
                        letibot_sessionlog::event::TodoNeed::Operator { question, options }
                    }
                    letibot_tokencore::store::TodoNeed::Answered {
                        question,
                        reply,
                        ask,
                    } => letibot_sessionlog::event::TodoNeed::Answered {
                        question,
                        reply,
                        ask,
                    },
                    // The ask's id, target and room travel verbatim: the id is what the room's
                    // settle is matched on, and the words are what the row draws while it waits.
                    letibot_tokencore::store::TodoNeed::Ask {
                        ask,
                        of,
                        room,
                        question,
                    } => letibot_sessionlog::event::TodoNeed::Ask {
                        ask,
                        of,
                        room,
                        question,
                    },
                    letibot_tokencore::store::TodoNeed::Owed { ask } => {
                        letibot_sessionlog::event::TodoNeed::Owed { ask }
                    }
                    // Something outside the machine, in the row's own words: the head draws it as
                    // `waits on <what>` and holds no table behind it.
                    letibot_tokencore::store::TodoNeed::External { what, since_ms } => {
                        letibot_sessionlog::event::TodoNeed::External { what, since_ms }
                    }
                    // Another board's row: the seat and the row's words cross verbatim, because
                    // they are what the head draws and what the sweep frees the wait by.
                    letibot_tokencore::store::TodoNeed::Todo { seat, content } => {
                        letibot_sessionlog::event::TodoNeed::Todo { seat, content }
                    }
                    // A merge-queue row, by the id `queue enqueue` answered.
                    letibot_tokencore::store::TodoNeed::Queue { id } => {
                        letibot_sessionlog::event::TodoNeed::Queue { id }
                    }
                    // Only a seat's board carries one, so it crosses as words and the wire is
                    // unchanged; a head drawing it says what it waits for.
                    letibot_tokencore::store::TodoNeed::Placement { id, .. } => {
                        letibot_sessionlog::event::TodoNeed::External {
                            what: format!("placement hold {id}"),
                            since_ms: None,
                        }
                    }
                    letibot_tokencore::store::TodoNeed::Unknown => {
                        letibot_sessionlog::event::TodoNeed::Unknown
                    }
                })
                .collect(),
            by: match t.by {
                letibot_tokencore::store::TodoBy::Model => letibot_sessionlog::event::TodoBy::Model,
                letibot_tokencore::store::TodoBy::Operator => {
                    letibot_sessionlog::event::TodoBy::Operator
                }
                // The author string TRAVELS: `Parent s-…` is the same string in the store and
                // on the wire, which is what lets a head or a `sqlite3` reader name the session
                // that wrote a child's row without a second lookup.
                letibot_tokencore::store::TodoBy::Parent(who) => {
                    letibot_sessionlog::event::TodoBy::Parent(who)
                }
                // The queue's own word, and it is the same word on both sides - the fourth
                // author is a name and not a string, so there is nothing to carry. A head that
                // predates it cannot decode it, which is what moved `PROTOCOL_VERSION` to 42.
                letibot_tokencore::store::TodoBy::Queue => letibot_sessionlog::event::TodoBy::Queue,
                letibot_tokencore::store::TodoBy::Peer(handle) => {
                    letibot_sessionlog::event::TodoBy::Peer(handle)
                }
            },
            status: match t.status {
                letibot_tokencore::store::TodoStatus::Pending => WireTodoStatus::Pending,
                letibot_tokencore::store::TodoStatus::InProgress => WireTodoStatus::InProgress,
                letibot_tokencore::store::TodoStatus::Completed => WireTodoStatus::Completed,
                letibot_tokencore::store::TodoStatus::Postponed => WireTodoStatus::Postponed,
                letibot_tokencore::store::TodoStatus::Cancelled => WireTodoStatus::Cancelled,
            },
            // Both cross verbatim, the same rule `TodoBy::Peer`'s handle keeps: a head that lost
            // the priority could not order the board, and one that lost the raiser draws a row
            // whose ask the operator has nobody to go and ask.
            priority: t.priority,
            raised_by: t.raised_by,
        }
    }

    /// The database enforces append-only, so ledger/store divergence is a failed INSERT.
    /// Waits unless the session is going away or a stop was asked: `Waited` names which, since a stop must not abandon a store write but must end a retry. Sliced so a stopping daemon is not held.
    fn sleep_unless_closed(&self, total: std::time::Duration) -> Waited {
        let slice = std::time::Duration::from_millis(250);
        let deadline = std::time::Instant::now() + total;
        loop {
            if self.hub.is_closed() {
                return Waited::Closed;
            }
            // A person pressing stop ends the wait: the retry ladder's is the provider's own
            // `Retry-After` as much as its rungs, and watching only the daemon's own closure left
            // them waiting out a minute they had already given up on.
            if self.hub.has_queued_interrupt() {
                return Waited::Interrupted;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Waited::Out;
            }
            std::thread::sleep(slice.min(deadline - now));
        }
    }

    /// Wait out a self-hosted door that is down, probing its health at a growing gap. The round goes
    /// out again only once the door answers, and at once then.
    fn wait_for_the_door(
        &mut self,
        first: std::time::Duration,
        attempts: u32,
        waited: &mut std::time::Duration,
        probes: &mut u32,
        host: &str,
        e: &letibot_turn::HttpError,
    ) -> DoorWait {
        let mut w = first;
        loop {
            match self.wait_through_retry(w) {
                Waited::Out => {}
                other => return DoorWait::Ended(other),
            }
            if self.the_door_answers() {
                // The probe that answered is proof for every session on this door: the ones that
                // are not waiting it out here get their standing notice lifted now.
                self.lift_provider_trouble(false);
                return DoorWait::Back;
            }
            let left = self.cfg.self_door_restart_budget.saturating_sub(*waited);
            if left.is_zero() {
                return DoorWait::Spent(restart_ending(
                    &self.model_name(),
                    host,
                    e,
                    attempts,
                    *waited,
                ));
            }
            *probes += 1;
            w = letibot_http::retry::self_door_probe(*probes).min(left);
            *waited += w;
        }
    }

    /// The retry ladder's wait: the same stop and closure, and every head command queued in the
    /// meantime is answered here, where the Harness is in hand. A switch that answers `now`
    /// returns `Reask` so the round goes out on the new door without waiting out the rung.
    /// [`super::seats`] waits on it for the same reason: a seat held by another host must not
    /// swallow the operator's own line about moving somewhere else.
    pub(crate) fn wait_through_retry(&mut self, total: std::time::Duration) -> Waited {
        let slice = std::time::Duration::from_millis(50);
        let deadline = std::time::Instant::now() + total;
        loop {
            if self.hub.is_closed() {
                return Waited::Closed;
            }
            if self.hub.has_queued_interrupt() {
                return Waited::Interrupted;
            }
            if self.service_head_commands() {
                return Waited::Reask;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Waited::Out;
            }
            std::thread::sleep(slice.min(deadline - now));
        }
    }

    pub(crate) fn persist(&mut self) -> Result<(), HarnessError> {
        self.persist_reporting(&mut |_, _| {})?;
        self.tend_shadow();
        Ok(())
    }

    /// Store the rows a stopped turn left in memory, on the daemon's idle pass. Without a pass they
    /// wait for the next store write, and a restart before it loses them while their deliveries are
    /// still owed. `true` when something was owed and is now stored.
    pub(crate) fn persist_owed(&mut self) -> bool {
        if self.persisted >= self.session.ledger.rows().len() {
            return false;
        }
        match self.persist() {
            Ok(()) => true,
            Err(e) => {
                eprintln!("  {} · owed rows not stored: {e}", self.cfg.session_id);
                false
            }
        }
    }

    /// A wait on the store, said on this session and on every other one this daemon holds: the
    /// worker runs one turn at a time, so the others' commands queue behind this write and their
    /// heads would show `queued` with no reason at all.
    fn say_the_store_is_busy(&self, detail: String) {
        say_store_busy(
            &self.hub,
            &self.session_registry,
            &self.cfg.session_id,
            detail,
        );
    }

    /// The turn path's watch on the store's own busy waits, on this thread while the guard lives:
    /// a stop or a closed session ends one at the next poll (250 ms at most), and a wait past a
    /// second is said once, on the clock `said` shares with the caller's own notices.
    fn watch_store_waits(&self, what: &str, said: Arc<Mutex<Option<Instant>>>) -> WatchGuard {
        let stop_hub = self.hub.clone();
        let hub = self.hub.clone();
        let registry = self.session_registry.clone();
        let sid = self.cfg.session_id.clone();
        let what = what.to_string();
        watch_busy_waits(Watch {
            stop: Box::new(move || stop_hub.is_closed() || stop_hub.has_queued_interrupt()),
            waiting: Box::new(move |d| {
                if d < STORE_WAIT_SAID_AFTER {
                    return;
                }
                let mut at = said.lock().unwrap_or_else(|e| e.into_inner());
                if at.is_some_and(|t| t.elapsed() < STORE_WAIT_SAID_EVERY) {
                    return;
                }
                *at = Some(Instant::now());
                drop(at);
                say_store_busy(
                    &hub,
                    &registry,
                    &sid,
                    format!(
                        "the session store is busy — another daemon holds its write lock. The \
                         {what} write waits for it; this session is waiting, not failing ({}s so \
                         far). Esc stops the wait.",
                        d.as_secs()
                    ),
                );
            }),
        })
    }

    /// One store write, with the patience `persist_reporting` has: the store's own minute of busy retries, and past
    /// that a wait stated every two minutes until the store frees, the session closes, or `STORE_BUSY_PATIENCE` runs
    /// out. Anything that is not busy is returned at once. `f` must be safe to run again, since a busy write wrote nothing.
    pub(crate) fn store_patiently<T>(
        &self,
        what: &str,
        mut f: impl FnMut(&Store) -> letibot_tokencore::store::Result<T>,
    ) -> Result<T, HarnessError> {
        let Some(store) = &self.store else {
            return Err(HarnessError::Store(format!(
                "{what}: this session has no store"
            )));
        };
        let mut first_busy: Option<std::time::Instant> = None;
        let said: Arc<Mutex<Option<Instant>>> = Arc::default();
        let _watch = self.watch_store_waits(what, said.clone());
        loop {
            match f(store) {
                Ok(t) => return Ok(t),
                Err(e) if e.is_busy() => {
                    let since = *first_busy.get_or_insert_with(std::time::Instant::now);
                    let waited = since.elapsed();
                    if waited >= STORE_BUSY_PATIENCE {
                        return Err(HarnessError::Store(format!(
                            "{what}: {e} — still busy after waiting {}s",
                            waited.as_secs()
                        )));
                    }
                    if said_due(&said) {
                        self.say_the_store_is_busy(format!(
                            "the session store is busy (`{e}`) — another daemon holds its write \
                             lock. The {what} write is kept in memory and made when it frees; this \
                             session is waiting, not failing ({}s so far).",
                            waited.as_secs()
                        ));
                    }
                    match busy_after(self.sleep_unless_closed(std::time::Duration::from_secs(5))) {
                        BusyWait::Again => {}
                        // A person's stop is not waited out: this write cannot be made
                        // later by anybody else, so it fails - saying the stop, not the closure.
                        BusyWait::Leave => {
                            return Err(HarnessError::Store(format!(
                                "{what}: {e} — this session was stopped while it waited for the store"
                            )));
                        }
                        BusyWait::Gone => {
                            return Err(HarnessError::Store(format!(
                                "{what}: {e} — the session closed while waiting for the store"
                            )));
                        }
                    }
                }
                Err(e) => return Err(HarnessError::Store(format!("{what}: {e}"))),
            }
        }
    }

    /// The rows not yet written, in chunks of `PERSIST_CHUNK`, one transaction each, with `progress` told after
    /// every chunk. `persisted` advances only after a chunk commits, so a failure retries from the last real row, and
    /// a busy store is waited out here rather than failed on.
    pub(crate) fn persist_reporting(
        &mut self,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), HarnessError> {
        self.persist_rows(progress, None).map(|_| ())
    }

    /// [`Harness::persist_reporting`], with the round's context pair written in the last chunk's commit. `true` when
    /// that commit carried it; `false` when there was no row or no store to carry it, and the caller writes it alone.
    fn persist_rows(
        &mut self,
        progress: &mut dyn FnMut(u64, u64),
        context: Option<(u64, u64, u64)>,
    ) -> Result<bool, HarnessError> {
        let Some(store) = &self.store else {
            self.persisted = self.session.ledger.rows().len();
            self.hub.prompts_stored(&self.held_prompts());
            return Ok(false);
        };
        let rows = self.session.ledger.rows();
        let start = self.persisted;
        let mut carried = false;
        let total = rows.len().saturating_sub(start) as u64;
        // The patience is measured from the FIRST busy chunk, not from the call: a long transcript
        // that wrote for twenty minutes before the store wedged has not spent its budget.
        let mut first_busy: Option<std::time::Instant> = None;
        let said: Arc<Mutex<Option<Instant>>> = Arc::default();
        let _watch = self.watch_store_waits("transcript", said.clone());
        while self.persisted < rows.len() {
            let from = self.persisted;
            let to = (from + PERSIST_CHUNK).min(rows.len());
            let mut chunk: Vec<(&TranscriptItem, &letibot_tokencore::LedgerRow, &[_])> =
                Vec::with_capacity(to - from);
            for (i, row) in rows.iter().enumerate().take(to).skip(from) {
                let item = self.session.items.get(i).ok_or_else(|| {
                    HarnessError::Store(format!(
                        "ledger row {i} ({}) has no item; the two are supposed to be \
                         appended together",
                        row.item_id
                    ))
                })?;
                let tokens = self
                    .session
                    .ledger
                    .item_tokens(i)
                    .ok_or_else(|| HarnessError::Store(format!("no tokens for row {i}")))?;
                chunk.push((item, row, tokens));
            }
            let with = context.filter(|_| to == rows.len());
            let sid = self.cfg.session_id.as_str();
            // The clock each row was announced at: the store keeps it as `created_at`, so the row
            // is dated when it happened and history replays the fence the stream sent for it. A row
            // this harness never saw announced (none, for the rows a round writes) is stored at now.
            let times: Vec<u64> = rows[from..to]
                .iter()
                .map(|row| self.row_times.get(&row.item_id).copied().unwrap_or(0))
                .collect();
            // The intents these rows are the delivery of, marked in this same commit (`intents::Marks`).
            let marks = self.intents.marks_for(from, to, &self.session.items);
            let marked = !marks.is_empty();
            match store.append_items_delivering(
                &self.transcript_id,
                from as u32,
                chunk,
                letibot_tokencore::store::Landing {
                    context: with.map(|(t, c, l)| (sid, Some(t), Some(c), Some(l))),
                    marks: &marks,
                    mark_ms: letibot_sessionlog::registry::now_ms(),
                    at: &times,
                },
            ) {
                Ok(()) => {
                    carried |= with.is_some();
                    if marked {
                        self.intents.stored(from, to, &self.session.items);
                    }
                    for row in &rows[from..to] {
                        self.row_times.remove(&row.item_id);
                    }
                    self.persisted = to;
                    first_busy = None;
                    progress((to - start) as u64, total);
                }
                // A busy store is waited for, never died of: the store has already retried for a minute, and past that
                // the turn WAITS, says so on the session's own log, and gives up only when the session is going away or
                // the wait passes `STORE_BUSY_PATIENCE`, since a store wedged half an hour is a fault to report.
                Err(e) if e.is_busy() => {
                    // A chunk is one transaction and a busy one committed nothing, but the
                    // store is the authority: resume from what it holds, or the next attempt
                    // re-sends a row and the append-only trigger refuses it.
                    if let Ok(n) = store.item_count(&self.transcript_id) {
                        self.persisted = (n as usize).clamp(from, rows.len());
                    }
                    let at = self.persisted;
                    let waited = first_busy
                        .get_or_insert_with(std::time::Instant::now)
                        .elapsed();
                    if waited >= STORE_BUSY_PATIENCE {
                        return Err(HarnessError::Store(format!(
                            "row {at}: {e} — still busy after waiting {}s; nothing from row \
                             {at} on is stored",
                            waited.as_secs()
                        )));
                    }
                    if said_due(&said) {
                        self.say_the_store_is_busy(format!(
                            "the session store is busy (`{e}`) — another daemon holds its write \
                             lock. Rows from {at} on are kept in memory and written when it frees; \
                             this session is waiting, not failing ({}s so far).",
                            waited.as_secs()
                        ));
                    }
                    match busy_after(self.sleep_unless_closed(std::time::Duration::from_secs(5))) {
                        BusyWait::Again => {}
                        // A person's stop does not wait the store out, and it is not a write: the
                        // rows stay in the ledger from `persisted` for the next persist, and nothing
                        // that acks on a stored row may run. The stop is spent here.
                        BusyWait::Leave => {
                            let (reason, _) = self.hub.take_queued_interrupt().unwrap_or_default();
                            self.stopped.store(true, Ordering::SeqCst);
                            return Err(HarnessError::Store(format!(
                                "row {at}: {e} — stopped while waiting for the store ({reason}); \
                                 rows from {at} on are kept in memory and written by the next \
                                 store write"
                            )));
                        }
                        BusyWait::Gone => {
                            return Err(HarnessError::Store(format!(
                                "row {at}: {e} — the session closed while waiting for the store"
                            )));
                        }
                    }
                }
                Err(e) => {
                    if let Ok(n) = store.item_count(&self.transcript_id) {
                        self.persisted = (n as usize).clamp(from, rows.len());
                    }
                    return Err(HarnessError::Store(format!(
                        "rows {from}..{to} ({}..): {e}",
                        rows[from].item_id
                    )));
                }
            }
        }
        self.seal_fork();
        // Every row is stored, so the prompts the turn took are in the transcript, but for the
        // steers a refused round handed back.
        self.hub.prompts_stored(&self.held_prompts());
        Ok(carried)
    }

    /// The request ids of the prompts handed back by a refused round, which no row holds yet.
    fn held_prompts(&self) -> Vec<String> {
        self.handed_back
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(|m| m.prompts.iter().cloned())
            .collect()
    }

    /// The round's prompt size onto the session row. See the call in `run_rounds`
    /// for why this is the number a head shows as the session's context.
    fn persist_context(&self, metrics: &TurnMetrics, rendered_at: u64) -> Result<(), HarnessError> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        store
            .set_context(
                &self.cfg.session_id,
                Some(metrics.prompt_tokens),
                Some(metrics.cached_tokens),
                // The same ledger the in-memory anchor just used, so a restart recovers what this daemon had rather
                // than a second opinion: the ledger length of the PROMPT the count measured, which the reply came after.
                Some(rendered_at),
            )
            .map_err(|e| HarnessError::Store(format!("context: {e}")))
    }

    /// The door an estimated prefill bar is drawn for: a self-hosted provider's authority. `None` on
    /// a metered door - another company's hardware is not this box's speed to guess - and `None` on
    /// the daemon's own server, which reports its prefill itself.
    pub(crate) fn estimate_door(&self) -> Option<String> {
        (!self.cloud_cache())
            .then(|| silence_host(self.provider.as_deref()))
            .flatten()
    }

    /// What this session knows about the prompt the round is about to send, for the bar a door that
    /// answers neither `return_progress` nor a progress endpoint still gets: the size from the
    /// ledger as the next request will send it, and the cached prefix THIS door last reported - `0`
    /// for a door a model switch just moved the session to, which is the whole of the operator's
    /// complaint: a 140 000-token prompt arriving on a door that holds none of it, with nothing on
    /// the screen to say so.
    pub(crate) fn prefill_estimate(&self, door: &str) -> Option<prefill_estimate::Estimate> {
        let total = self.shown_ledger_tokens();
        let cache = self
            .door_cache
            .as_ref()
            .filter(|(d, _)| d == door)
            .map_or(0, |(_, c)| *c);
        (total > 0).then_some(prefill_estimate::Estimate { total, cache })
    }
}

/// How long a backend must have held a request for a router's `502` to count as its crash.
const BACKEND_HELD_IT: std::time::Duration = std::time::Duration::from_secs(2);

/// How many times a round is re-attempted when the model endpoint fails: the default for `Config::http_retries`
/// and only that, since the RULE is `letibot_http::retry::Policy`. Five, doubling from a second, which is the
/// measured cold reload the ladder exists for. A caller that knows the port is dead sets it to 0.
pub const MAX_HTTP_RETRIES: u32 = letibot_http::retry::STANDARD_RETRIES;

/// The steering source a round uses: the session's own, or none for a retry that must ask
/// the failed request again with nothing spliced into it.
#[allow(clippy::large_enum_variant)] // one per round; boxing a HubSteering buys nothing here
enum RoundSteering {
    Hub(HubSteering),
    None,
}

impl letibot_turn::SteeringSource for RoundSteering {
    fn try_next(&mut self) -> Option<SteeringMessage> {
        match self {
            RoundSteering::Hub(h) => h.try_next(),
            RoundSteering::None => None,
        }
    }
    fn try_withdraw(&mut self) -> bool {
        match self {
            RoundSteering::Hub(h) => h.try_withdraw(),
            RoundSteering::None => false,
        }
    }
    fn give_back(&mut self, msgs: Vec<SteeringMessage>) {
        if let RoundSteering::Hub(h) = self {
            h.give_back(msgs);
        }
    }
    fn at_a_step_boundary(&mut self) {
        if let RoundSteering::Hub(h) = self {
            h.at_a_step_boundary();
        }
    }
    fn a_line_waits(&mut self) -> bool {
        match self {
            RoundSteering::Hub(h) => h.a_line_waits(),
            RoundSteering::None => false,
        }
    }
}

/// How many times ONE round is sent to a door that never returned a first byte. Three, then
/// the turn ends and says so: a server still working its way through a long prompt answers on the
/// widened second or third attempt, and a door that is down does not answer at all, so past three
/// the only honest thing left is the sentence. This is NOT the ladder's count — the ladder counts
/// CALLS, and the long endpoint waits started it again under this same failure, which is how one
/// 212k-token prompt reached 48 sends inside one turn. Zero when `http_retries` is zero: a daemon
/// that retries nothing means it, the reading [`letibot_http::retry::Policy::offline_for`] gives.
pub const FIRST_BYTE_ATTEMPTS: u32 = 3;

/// The wait before the next send of a round whose door said nothing: doubling from a second, the
/// ladder's shape, and deliberately short — the thing that has to grow for a doomed retry to stop
/// being doomed is the deadline, not the gap between sends.
fn first_byte_backoff(misses: u32) -> std::time::Duration {
    std::time::Duration::from_secs(1u64 << misses.saturating_sub(1).min(5))
}

/// A door that is not there, in the words that name it and the address it was asked at.
/// [`letibot_http::retry::Policy::nothing_listens`] decides when this sentence is the right one and
/// nothing else does, so the sentence and the rule cannot drift apart. Three failures, three
/// sentences: a name that resolves to nothing is not a port that refused a connection, and saying
/// so is the difference between "start the server" and "fix the name".
fn nothing_listens_sentence(model: &str, host: &str, e: &letibot_turn::HttpError) -> String {
    match letibot_http::retry::Policy::what(e) {
        "name resolution failed" => {
            format!("{model} could not resolve {host} — nothing answers to that name")
        }
        "the host could not be reached" => {
            format!("{model} could not reach {host} — no route to it")
        }
        _ => format!("{model} refused the connection at {host} — nothing listens there"),
    }
}

/// A refused connect, and only that: a name that does not resolve or a route the box
/// cannot reach has the offline budget (`Policy::is_offline`), which is a bounded wait of its own.
fn refused_connection(e: &letibot_turn::HttpError) -> bool {
    letibot_http::retry::Policy::what(e) == "the connection was refused"
}

/// A failure a restarting self-hosted door produces: a refused connection, a reset before
/// the first byte, the `503` of a server still loading, or a request the server closed mid-way (an
/// in-band `PeerClosed`, a stream that broke after it began). Every one of them is waited out and
/// sent again, by the round and by the summary turn alike (see [`super::comeback::SummaryDoor`]);
/// the restart window is the bound, and the round's end of it is a park.
pub(crate) fn restarting_door(e: &letibot_turn::HttpError, spoke: bool) -> bool {
    if refused_connection(e) || closed_mid_request(e, spoke) {
        return true;
    }
    match e {
        letibot_turn::HttpError::Io(_) => {
            !spoke && letibot_http::retry::Policy::what(e) == "the connection was reset"
        }
        letibot_turn::HttpError::Status { code, .. } => matches!(code, 502 | 503),
        letibot_turn::HttpError::Malformed(_) => false,
    }
}

/// The server closed this request after taking it: its own word (`PeerClosed`), an SSE `error`
/// event that names no `4xx` (the stream's status is already `200`), a connection cut while the
/// request was in the door's queue, or a transport that broke once the answer had begun. Read only
/// on a self door.
fn closed_mid_request(e: &letibot_turn::HttpError, spoke: bool) -> bool {
    letibot_http::retry::Policy::is_peer_closed(e)
        || matches!(e, letibot_turn::HttpError::Status { code, .. } if *code < 300)
        || matches!(e, letibot_turn::HttpError::Io(io)
            if letibot_provider::queue_position::is_lost(io.kind()))
        || (spoke && letibot_http::retry::Policy::closed_mid_answer(e))
}

/// An address with nothing behind it, in the sentence a turn's ending and a `[fallback]`
/// notice carry: the model, the address, and why nothing answered.
fn unreachable_ending(
    model: &str,
    host: &str,
    e: &letibot_turn::HttpError,
    tries: u32,
    waited: std::time::Duration,
) -> String {
    let cause = match letibot_http::retry::Policy::what(e) {
        "name resolution failed" => {
            "the host name does not resolve - the model server's address is wrong"
        }
        "the host could not be reached" => {
            "no route to the host - the model server is not reachable from this box"
        }
        // The restarting self door's own failures, said as what they are. Only a refused
        // connect, a pre-first-byte reset and a 503 reach these arms: every other caller of this
        // sentence hands it a name, a route or a refusal.
        "the connection was reset" => "connection reset - the model server is restarting",
        "the provider said to try again" => "the server answered 503 - it is still loading",
        _ => "connection refused - the model server is not running",
    };
    format!(
        "{model} at {host}: {cause}. tried {tries} times over {}, then gave up",
        crate::restart::span(waited)
    )
}

/// The turn's ending when a self-hosted door stayed down for the whole restart window: what
/// happened, and that the session takes the turn up again by itself.
fn restart_ending(
    model: &str,
    host: &str,
    e: &letibot_turn::HttpError,
    tries: u32,
    waited: std::time::Duration,
) -> String {
    let cause = match letibot_http::retry::Policy::what(e) {
        "the connection was reset" => "connection reset - the model server is restarting",
        "the provider said to try again" => match e {
            letibot_turn::HttpError::Status { code: 502, .. } => {
                "the router answered 502 - no backend behind it is up"
            }
            _ => "the server answered 503 - it is still loading",
        },
        "the host could not be reached" | "the connection timed out" => {
            "the host does not answer - the box or its network is down"
        }
        "the server closed the request before it answered" => {
            "the server closed the request - the model server is restarting"
        }
        _ if closed_mid_request(e, true) => "the answer broke off - the model server is restarting",
        _ if refused_connection(e) => "connection refused - the model server is not running",
        _ => "the model server does not answer",
    };
    let sends = if tries == 1 {
        "1 send".to_string()
    } else {
        format!("{tries} sends")
    };
    format!(
        "{model} at {host}: {cause}. waited {} ({sends}), so the turn is parked; the session keeps \
         watching for the server and goes on by itself when it is back. A prompt sent meanwhile \
         waits with it, esc ends the turn",
        crate::restart::span(waited)
    )
}

/// The turn's ending once a door has failed to send a first byte `attempts` times: why it
/// stopped, and the one number that would have let the prompt through. `Ladder::ending` cannot say
/// this, because the ladder counted none of those sends; its words about a failure it never saw
/// would read as "1 call, no waiting" over a turn that made three of them.
fn first_byte_ending(
    model: &str,
    (from, raise): (String, String),
    configured: std::time::Duration,
    last: std::time::Duration,
    attempts: u32,
) -> String {
    use crate::restart::span;
    let widened = if last == configured {
        format!(
            "{attempts} attempts in a row, each given {} of silence",
            span(configured)
        )
    } else {
        format!(
            "{attempts} attempts in a row, each given longer than the last ({} up to {})",
            span(configured),
            span(last)
        )
    };
    format!(
        "{model} sent no first byte at all — {widened} — and the turn ends here rather than send \
         the same prompt again. Each attempt closed the connection while the server was still \
         working through the prompt, so the server started that prompt over from nothing. The \
         first-byte deadline in force is {}, from {from}. Raise {raise} (the next round \
         follows the file), or send a shorter prompt.",
        span(configured)
    )
}

/// Did the MODEL refuse, rather than the wire failing? A 429 or a 5xx and nothing else: a 408 is the server
/// waiting too long for US, which is the route, and a transport failure says nothing about the model. The argument
/// lives in `letibot_http::retry::Policy::the_model_refused`, beside the retry rule.
fn model_refused(e: &letibot_turn::HttpError) -> bool {
    letibot_http::retry::Policy::the_model_refused(e)
}

/// Did the server's own chat template refuse the conversation's shape? The one detection is
/// `letibot_http::retry::Policy::names_a_template_exception`'s, so the retry rule and the
/// fallback rule cannot disagree about what this refusal is.
fn named_a_template_exception(e: &letibot_turn::HttpError) -> bool {
    match e {
        letibot_turn::HttpError::Status { body, .. } => {
            letibot_http::retry::Policy::names_a_template_exception(body)
        }
        _ => false,
    }
}

/// How an outage ended. Three answers and not a bool, because `model.retry`'s outcome is a claim
/// about a HOST: a session that moved to another door while this one was failing never gave up on
/// it, and `gave_up` would blame the wrong endpoint at the wrong instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The door answered: a retry that worked.
    Answered,
    /// The ladder was spent with nothing on it. This host did not answer.
    GaveUp,
    /// The session moved to another door while this one was still being retried - an operator's
    /// `/models`, a `[fallback]`. The count stays: what it counts is this host's failed attempts.
    Moved,
}

impl Ended {
    /// The word `model.retry` carries, which is what a reader queries the metrics db by.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Ended::Answered => "answered",
            Ended::GaveUp => "gave_up",
            Ended::Moved => "moved",
        }
    }
}

/// One outage of one model endpoint: one live line whose count moves, published as
/// [`SessionEvent::ModelRetry`], since a head files each warning as a new row. It ends withdrawn:
/// a recovery leaves nothing, a spent ladder one `model_endpoint_retry` row.
///
/// A failure never retried is no outage; `turn_failed` is the news. [`Harness::settle_outage`]
/// takes the record, so no path tells one outage twice; a second outage is a second record.
pub(crate) struct Outage {
    /// The host that did not answer, as [`retry_host`] spelled it. A failure against a DIFFERENT
    /// host is a different outage - the operator's `/models` and a `[fallback]` both move this,
    /// and two endpoints' attempts are not one count.
    host: String,
    /// How many attempts of this outage have failed.
    attempts: u32,
    /// When the first one did, Unix ms - the outage's start, for the duration.
    began_ms: u64,
    /// When the last one did, Unix ms - the `last at 10:31:25`.
    last_ms: u64,
    /// The provider's own sentence for the LAST attempt: the text a bug report wants.
    said: String,
    /// The last failure in the four words the row counts attempts in - `429 rate limited` - because
    /// one row that moves has space for a phrase per attempt and not for a sentence.
    reason: String,
    /// Every failed attempt as `<clock> · <reason>`, oldest first: the popup's list, so the reader
    /// who wants the shape of the outage has it on one click and not in six rows.
    log: Vec<String>,
    /// The bound an address with nothing behind it is retried to, so the live line reads
    /// `provider unreachable, retry n/N` rather than a count with no end in sight.
    unreachable_of: Option<u32>,
    /// The live line was published, so its ending has to withdraw it.
    shown: bool,
}

impl Outage {
    /// The row while the ladder is still trying: the count, the last reason, and how long. Terse
    /// on purpose, since a frame at eighty columns keeps about thirty of these characters; the span
    /// is as of the attempt that closed the count, since only a publish can move a row.
    fn retrying(&self) -> String {
        let span = outage_span(self.last_ms.saturating_sub(self.began_ms));
        if let Some(of) = self.unreachable_of {
            return format!(
                "provider unreachable, retry {n}/{of}: {reason}, {span}",
                n = self.attempts,
                reason = self.reason,
            );
        }
        format!(
            "retrying: {n} {word}, {reason}, {span}",
            n = self.attempts,
            word = attempts_word(self.attempts),
            reason = self.reason,
        )
    }

    /// The row for an outage that ended without an answer: the count, when the last attempt was, and the provider's
    /// own words, so the head's one-line card keeps the count and the time before the cut and the sentence behind
    /// the click.
    fn did_not_answer(&self) -> String {
        format!(
            "the model endpoint at {host} did not answer (attempt {n}{last}): {said}",
            host = self.host,
            n = self.attempts,
            last = self.last_at(),
            said = self.said,
        )
    }

    /// `, last at 10:31:25`, or nothing when the clock cannot be read - an empty parenthesis is
    /// worse than the count alone.
    fn last_at(&self) -> String {
        match outage_clock(self.last_ms) {
            Some(at) => format!(", last at {at}"),
            None => String::new(),
        }
    }
}

/// A wall clock, `10:31:25`, for the sentence that says when the last attempt failed. `None` when the clock cannot
/// be read, and the caller then says the count without the time. The `localtime_r` form, since a harness is opened
/// from more than one thread.
fn outage_clock(ms: u64) -> Option<String> {
    let secs = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here.
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    ok.then(|| format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec))
}

/// How long an outage lasted, in the words a sentence reads with: `14s`, `2m 14s`, `1h 02m`.
fn outage_span(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// `attempt` or `attempts`, in one place: the live line, the two endings and the durable
/// warning all count the same attempts, and a sentence that says `after 1 attempts` is what a
/// second copy of this rule looks like.
fn attempts_word(n: u32) -> &'static str {
    if n == 1 { "attempt" } else { "attempts" }
}

/// The retry notice for a session that moves because the model is OUT: what refused, what it said, where the
/// session goes and WHEN, and how to come back. The WHEN is the part that matters, since the switch takes at the
/// end of this turn and the notice must not promise the round continues. The WORK continues, which is the daemon's.
fn fallback_notice(
    was: &str,
    now: &str,
    e: &letibot_turn::HttpError,
    opens_a_turn: bool,
    outage: Option<&Outage>,
    first_byte_bound_spent: bool,
    unreachable: Option<String>,
) -> String {
    // One continuation per fallback, so this branch is real: a chain whose second name is also
    // out moves the session again and opens nothing, and a sentence promising a turn nobody will
    // run is the kind of lie this tree keeps deleting.
    let on = if opens_a_turn {
        format!(
            "the daemon opens the next turn itself, on {now}, and the work goes on without you."
        )
    } else {
        format!(
            "the daemon opens no second turn of its own — this one was already the continuation a \
             fallback earns — so the next thing you send is what goes to {now}."
        )
    };
    // The count, when there is one to give - this notice IS the outage's row when a
    // fallback fires (`Harness::settle_outage` finds the record taken), so the number the
    // retry row would have carried belongs in the sentence that says the ladder is over.
    let after = match outage {
        Some(o) if o.attempts > 1 => format!(" after {} attempts{}", o.attempts, o.last_at()),
        _ => String::new(),
    };
    // WHAT ran out. The ladder counts CALLS, and a door that never sent a first byte is bounded
    // outside it, so the ladder's count must not be cited as the reason that round ended -
    // it made none of the sends that ended it. The bound is what says what the daemon decided.
    let ran_out = if first_byte_bound_spent {
        "it has stopped answering inside its first-byte deadline, and the daemon will not send \
         this prompt to that lane again"
            .to_string()
    } else if unreachable.is_some() {
        format!("the daemon stopped retrying an address with nothing behind it{after}")
    } else {
        format!("the retry ladder has nothing left to wait for{after}")
    };
    // The provider's own words, and - for a refusal about money - what they mean in English: the
    // vendor's message often arrives in another language, and a row a person reads has to say whether
    // the answer is *wait* or *top up*.
    let said = match (unreachable, super::refusal::billing_words(e)) {
        (Some(said), _) => said,
        (None, Some(words)) => format!("{e} — {words}"),
        (None, None) => e.to_string(),
    };
    format!(
        "the model at {was} is out — {said} — and {ran_out}, so this turn ends here and the session \
         moves to {now}, the first name that answers: the same model on another door of that vendor \
         when the refusal was money (R509), else the first in `[fallback]`. The switch takes when the \
         turn ends and not inside it, because a new model's first request has to follow a user \
         message: {on} Nothing was recorded by the turn that failed. `/models` moves the session \
         back, and the list is in `[fallback] models` in providers.toml."
    )
}

/// The `[fallback]` notice for a move a limit earned: the limit's own sentence, which already
/// names both models and the reset, and what happens to the work.
fn limit_fallback_notice(why: &str, goes: WorkGoes) -> String {
    let on = match goes {
        WorkGoes::NextTurn => "The daemon opens the next turn there by itself.",
        WorkGoes::NextSend => "The next thing you send goes there.",
        WorkGoes::ThisRound => {
            "The round that hit the limit is asked again there now, in this same turn."
        }
    };
    format!("[fallback] {why}. {on}")
}

/// The row for a round that was NOT SENT to a door this daemon already knows cannot pay, and is
/// asked again on `now` inside the same turn. The limit's own notice cannot be borrowed: it says the
/// round HIT something, and a sentence about a call that never went out would send the reader looking
/// for it.
fn out_of_balance_notice(why: &str, now: &str) -> String {
    format!(
        "[fallback] {why}, so this round was not sent to it at all and is asked again on {now} now, \
         in this same turn. Nothing was recorded by a call that never happened."
    )
}

/// Where a `[fallback]` notice says the work goes. Three claims, not a bool: a row that
/// promises a turn the daemon never opens is worse than one that says nothing about it.
enum WorkGoes {
    /// A second turn the daemon opens on the new model after the refused one ends.
    NextTurn,
    /// Nothing is opened: the next thing the person sends lands on the new model.
    NextSend,
    /// This round, asked again on the new model inside the turn that hit the limit.
    ThisRound,
}

/// What the harness's own detectors saw at a turn's end, gathered for the `steer_` layer that may
/// overrule them. Borrowed rather than owned: every field is something the loop already holds.
struct TurnEnd<'a> {
    reply: &'a str,
    claim: &'a Option<(String, Facts)>,
    /// The sentence the harness itself would append, or `None` when it decided to end the turn.
    native: Option<String>,
    /// The intent detector's finding on its own, which the native sentence may or may not be.
    intent: Option<String>,
    stall_rounds: usize,
    after: letibot_plugin::steer::After,
}

/// The reply's tail, clipped: enough for a layer to read the promises in it, and not so much that a
/// long answer becomes the layer's whole context.
fn reply_tail(text: &str) -> String {
    const TAIL_CHARS: usize = 1_500;
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(TAIL_CHARS)..]
        .iter()
        .collect()
}

/// The ending for a turn somebody stopped while the retry ladder was waiting: the stop is the
/// news, and the count says how far the ladder had got before they pressed it.
/// A store wait is said once it has run this long, and again every [`STORE_WAIT_SAID_EVERY`].
const STORE_WAIT_SAID_AFTER: std::time::Duration = std::time::Duration::from_secs(1);
const STORE_WAIT_SAID_EVERY: std::time::Duration = std::time::Duration::from_secs(120);

/// Is a store-wait notice due on this clock? Marks it said when it is.
fn said_due(said: &Mutex<Option<Instant>>) -> bool {
    let mut at = said.lock().unwrap_or_else(|e| e.into_inner());
    if at.is_some_and(|t| t.elapsed() < STORE_WAIT_SAID_EVERY) {
        return false;
    }
    *at = Some(Instant::now());
    true
}

/// A wait on the store, said on this session and on every other one this daemon holds: the
/// worker runs one turn at a time, so the others' commands queue behind this write.
fn say_store_busy(
    hub: &Hub,
    registry: &letibot_sessionlog::registry::Registry,
    session_id: &str,
    detail: String,
) {
    hub.warn("store_busy_wait", detail.clone());
    for id in registry.held_ids() {
        if id == session_id {
            continue;
        }
        let Some(other) = registry.get(&id) else {
            continue;
        };
        other.warn(
            "store_busy_queue",
            format!(
                "this daemon serves one turn at a time, and `{session_id}` is waiting on the \
                 session store — your next command waits behind that write. {detail}"
            ),
        );
    }
}

fn stopped_in_the_wait(
    reason: &str,
    ladder: &letibot_http::retry::Ladder,
    e: &letibot_turn::HttpError,
) -> String {
    format!(
        "stopped while the retry was waiting: {reason}. The ladder had called the model {} \
         time(s) over {}, and the last of them said {e}. Nothing was recorded by the turn that \
         failed, so your next message goes to the same model.",
        ladder.attempts(),
        crate::restart::span(ladder.waited())
    )
}

/// The notice that OPENS the turn a fallback earned: the model's own copy, as a user item in the harness's voice.
/// The register is the harness's, so a reader can tell it from the operator's words, and it carries what the model
/// cannot recover from the transcript: what refused, where it is now, and that nothing was lost.
fn fallback_continuation_notice(was: &str, now: &str, e: &letibot_turn::HttpError) -> String {
    // A refusal about money says what the vendor said and what it MEANS: the model's own copy of the
    // news has to name the wallet and not a status code.
    let said = match super::refusal::billing_words(e) {
        Some(words) => format!("{}; {words}", refusal_word(e)),
        None => refusal_word(e),
    };
    format!(
        "[fallback] {was} refused ({said}); continuing this task on {now}. The turn before this one \
         ended on that refusal and nothing it did was lost — its tool results are above. Pick the \
         work up where it stopped and carry on; do not repeat what is already done."
    )
}

/// The refusal in the few words a notice can afford: `http 429`, or the kind of failure for one that is not a
/// status at all. Deliberately NOT the provider's body, which goes to the operator where it is worth the tokens.
fn refusal_word(e: &letibot_turn::HttpError) -> String {
    match e {
        letibot_turn::HttpError::Status { code, .. } => format!("http {code}"),
        letibot_turn::HttpError::Io(_) => "the connection failed".to_string(),
        letibot_turn::HttpError::Malformed(_) => "the answer did not parse".to_string(),
    }
}

/// The host a retry warning names, for the route this turn is on. Split out so the choice is testable, because the
/// wrong answer here is expensive and invisible to a passing build: the loop named `cfg.endpoint`, the LOCAL one, on
/// a path that also serves cloud turns, and sent the operator to debug the component that was working.
fn retry_host(provider: Option<&dyn letibot_backend::MessagesBackend>, local: &Endpoint) -> String {
    match provider {
        None => local.authority(),
        Some(p) => p.authority(),
    }
}

/// What a context-length refusal told us, in the door's own numbers - [`letibot_turn::ContextLengthRefusal`],
/// whose parser the turn crate keeps so a rolling fold reads the same two numbers the daemon does.
pub(crate) use letibot_turn::ContextLengthRefusal;

/// The HTTP status a failure names, when it is a provider refusing what was SENT: 4xx is that class, while 429 is
/// the ladder's, 408 is the route, and 5xx or transport is a fact about the endpoint. Two shapes, because a failure
/// reaches a caller either as it left the engine or as the ladder's account of it.
pub(crate) fn provider_refusal(e: &HarnessError) -> Option<u16> {
    e.http_cause()
        .and_then(letibot_http::retry::Policy::refusal_of_what_was_sent)
}

/// The context-length refusal underneath a failure, with the two numbers the door gave. The FOLD
/// asks this of its own failure: the refused request was the fold's, so its prompt size and the
/// door's window together say how much to take off the next plan.
pub(crate) fn context_refusal_of(e: &HarnessError) -> Option<ContextLengthRefusal> {
    let letibot_turn::HttpError::Status { body, .. } = e.http_cause()? else {
        return None;
    };
    letibot_turn::context_length_refusal(body)
}

/// The row the daemon's restart sentence opens a turn with. Every sentence `restart.rs`
/// builds stands on this header, and requiring it is what makes the fold safe to do by text: a row
/// that carries it is the daemon talking about itself, which is the one message the re-seat's
/// sentence belongs inside rather than beside.
fn is_restart_notice(item: &TranscriptItem) -> bool {
    matches!(item, TranscriptItem::User { speaker, parts }
        if *speaker == letibot_transcript::Speaker::Agent
            && parts.iter().any(|part| matches!(part,
                UserPart::Text { text } if text.contains("[restart] The daemon restarted"))))
}

/// Fold a sentence into a row as a paragraph of its own, in the part that already holds words. A row
/// with no text part gains one: the restart row always has one, and a message that must carry a
/// sentence is not one that gets to lose it.
fn append_as_a_paragraph(row: &mut TranscriptItem, text: &str) {
    if let TranscriptItem::User { parts, .. } = row {
        for part in parts.iter_mut() {
            if let UserPart::Text { text: had } = part {
                had.push_str("\n\n");
                had.push_str(text);
                return;
            }
        }
        parts.push(UserPart::Text {
            text: text.to_string(),
        });
    }
}

/// A row in this session's own voice: what the re-seat's sentence opens a turn with when there is no
/// restart row to fold it into, which is every turn but the one after a restart.
fn agent_said(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Agent,
        parts: vec![UserPart::Text {
            text: text.to_string(),
        }],
    }
}

/// Whether a silence notice applies at all, and about which host. `None` for the local route, and that is policy:
/// a local round is silent for 29-31 s reloading a cold GGUF and for minutes on a long prefill, both of which this
/// tree calls progress. Split from `SilenceWatch` so the decision is testable without a thread.
fn silence_host(provider: Option<&dyn letibot_backend::MessagesBackend>) -> Option<String> {
    provider.map(|p| p.authority())
}

/// The notice for a cloud round that has produced nothing, when one is warranted: pure, with no clock and no
/// thread, so the decision is testable on its own. Nothing here can see the status, so it claims nothing about the
/// request: it says the round has produced nothing and names the host it waits on.
fn silence_notice(
    host: &str,
    silent: std::time::Duration,
    threshold: std::time::Duration,
) -> Option<String> {
    if silent < threshold {
        return None;
    }
    Some(format!(
        "no answer from {host} yet: this round has produced nothing in {}s. It is not a \
         failure — a provider that is slow to start answering looks exactly like this, and \
         so does one that has gone away. The retry ladder is what reports the second, so \
         nothing is being restarted and the request is still open.",
        silent.as_secs(),
    ))
}

/// The notice for a stream that has gone quiet after it began. `silence_notice` with the opposite
/// claim: this round HAS produced an answer, so it cannot be told it produced nothing.
fn stream_silence_notice(
    host: &str,
    quiet: std::time::Duration,
    threshold: std::time::Duration,
) -> Option<String> {
    if quiet < threshold {
        return None;
    }
    Some(format!(
        "no new token from {host} in {}s: the stream is open and has gone quiet. It is not a \
         failure — a door that is thinking looks exactly like this, and so does one that has \
         stopped sending. The round's silence deadline is what ends it, so nothing is being \
         restarted and the request is still open.",
        quiet.as_secs(),
    ))
}

/// What the silence watch reads of a round on each look, with the time handed in: the thread in
/// [`SilenceWatch`] owns the real clock, and a test owns its own.
struct SilenceClock {
    host: String,
    threshold: std::time::Duration,
    started: std::time::Instant,
    /// The delta count last read, and the look that last saw it move.
    seen: u64,
    since_speech: std::time::Instant,
}

/// What one look at the round decided.
#[derive(Debug, PartialEq, Eq)]
enum SilenceLook {
    /// Nothing to say yet: look again within this long.
    Again(std::time::Duration),
    /// The round is speaking or its door is, so there is no first-byte silence left to watch.
    Over,
    /// The round is silent past the threshold: the warning's code and its sentence.
    Say(&'static str, String),
}

impl SilenceClock {
    fn new(host: String, threshold: std::time::Duration, started: std::time::Instant) -> Self {
        SilenceClock {
            host,
            threshold,
            started,
            seen: 0,
            since_speech: started,
        }
    }

    /// `spoken`, `spoke` and `said` are the round's flags as [`SilenceWatch::start`] names them.
    fn look(
        &mut self,
        now: std::time::Instant,
        spoken: u64,
        spoke: bool,
        said: bool,
    ) -> SilenceLook {
        if spoken != self.seen {
            self.seen = spoken;
            self.since_speech = now;
        }
        if self.seen == 0 {
            // A round that has spoken is not silent, whatever its clock says - and the
            // prefill watch can set `spoke` from a READING, which is why the count and not
            // `spoke` is what starts the stream's clock. Nor is a round the door has said
            // something about: a prefill counter, or its place in the slot queue.
            if spoke || said {
                return SilenceLook::Over;
            }
            let silent = now.duration_since(self.started);
            return match silence_notice(&self.host, silent, self.threshold) {
                Some(detail) => SilenceLook::Say("model_slow_first_byte", detail),
                None => SilenceLook::Again(self.threshold.saturating_sub(silent)),
            };
        }
        // After the first delta, the same reading one delta at a time. What ENDS a stream
        // that has stopped sending is `beat::silent_body`; this says so while it is open.
        let quiet = now.duration_since(self.since_speech);
        match stream_silence_notice(&self.host, quiet, self.threshold) {
            Some(detail) => SilenceLook::Say("model_stream_stalled", detail),
            None => SilenceLook::Again(self.threshold.saturating_sub(quiet)),
        }
    }
}

/// Say something WHILE a cloud round is silent: a thread, because the provider blocks the round inside `complete`,
/// so nothing on this thread could notice. It REPORTS and does not abort, since a first-byte deadline would fail a
/// round that was going to succeed. Cloud only, since a local round is legitimately silent.
struct SilenceWatch {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// Whether the round stalled past the threshold, which the watchdog is the only one to know. Read
    /// by `finish`, so the harness can carry the run of stalls rather than guess at it.
    stalled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl SilenceWatch {
    /// Start watching, or return an inert watcher when there is nothing to say.
    /// `host` is `Some` only for a metered route. `model` and `streak` go into the typed event.
    /// `spoke` is the round's own word that it has started answering, set by the sink it streams through.
    /// `said` is the door's word that it is busy with this prompt - a prefill frame on its stream, or a
    /// reading its watch took - which is not an answer and so is not `spoke`.
    /// `spoken` counts the deltas the sink has delivered: at zero the round is judged from its
    /// start; after it the watch names a stall when the gap between two deltas passes the
    /// threshold.
    /// `stalled` is the session's own flag, set here when the notice fires: the steering poll reads
    /// it to decide whether a plain `/models` line cuts THIS call rather than waits.
    // One per flag the watch reads, and they are three subjects: the round's speech, the door's
    // word about this prompt, the session's stall. A struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    fn start(
        hub: std::sync::Arc<letibot_sessionlog::hub::Hub>,
        host: Option<String>,
        threshold: std::time::Duration,
        model: String,
        streak: u32,
        spoke: std::sync::Arc<std::sync::atomic::AtomicBool>,
        said: std::sync::Arc<std::sync::atomic::AtomicBool>,
        spoken: std::sync::Arc<std::sync::atomic::AtomicU64>,
        stalled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let Some(host) = host else {
            // Inert: the flag is already set, so `finish` is a no-op and no thread
            // exists to join.
            stop.store(true, Ordering::SeqCst);
            return SilenceWatch {
                stop,
                handle: None,
                stalled,
            };
        };
        let flag = stop.clone();
        let was = stalled.clone();
        let handle = std::thread::spawn(move || {
            // A short slice rather than one sleep of `threshold`, so the round can end
            // promptly without this thread outliving it - the flag is checked between
            // slices, and the thread exits within one slice of the round finishing.
            let slice = std::time::Duration::from_millis(100);
            let mut clock = SilenceClock::new(host, threshold, std::time::Instant::now());
            loop {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                let count = spoken.load(Ordering::SeqCst);
                let look = clock.look(
                    std::time::Instant::now(),
                    count,
                    spoke.load(Ordering::SeqCst),
                    said.load(Ordering::SeqCst),
                );
                match look {
                    SilenceLook::Again(within) => std::thread::sleep(slice.min(within)),
                    SilenceLook::Over => return,
                    // The trouble, in both forms: the prose for the person watching the turn, the
                    // type for the automation that branches on it. Said once, whatever follows.
                    SilenceLook::Say(code, detail) => {
                        was.store(true, Ordering::SeqCst);
                        hub.warn(code, detail.clone());
                        hub.publish(letibot_sessionlog::SessionEvent::ProviderTrouble {
                            kind: letibot_http::retry::Trouble::Stall.name().into(),
                            model: model.clone(),
                            detail,
                            reset_ms: None,
                            count: streak + 1,
                            switched_to: None,
                        });
                        return;
                    }
                }
            }
        });
        SilenceWatch {
            stop,
            handle: Some(handle),
            stalled,
        }
    }

    /// Stop watching and wait for the thread to notice, answering whether the round stalled. Cheap: it
    /// is asleep on a 100 ms slice, so this costs at most that - and nothing at all for the local route,
    /// where no thread was started.
    fn finish(self) -> bool {
        use std::sync::atomic::Ordering;
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle {
            let _ = h.join();
        }
        self.stalled.load(Ordering::SeqCst)
    }
}

/// One line, at most `n` characters, with the newlines folded - a log row inside a sentence.
pub(crate) fn one_line(s: &str, n: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        let cut: String = flat.chars().take(n).collect();
        format!("{cut}…")
    }
}

/// Calls an assistant row asked for that no row ever answered, `(call_id, name)`, in order: the sweep's judgement,
/// apart from the plumbing so it is tested alone. It reads ONE transcript, since a row naming a call is the request
/// and a `ToolResult` with that id is the answer. Linear on purpose, since this runs on the worker.
pub fn abandoned_calls(items: &[TranscriptItem]) -> Vec<(String, String)> {
    SweptCalls::default().sweep(items)
}

/// The sweep's memory of the transcript it has already read. A turn appends a round to a
/// transcript that only grows, and the sweep runs after every turn: reading it whole each time is
/// one pass per turn over the whole conversation.
#[derive(Default)]
pub(crate) struct SweptCalls {
    /// How many of the transcript's rows have been read - the cursor the next sweep starts at.
    upto: usize,
    /// Calls asked and not yet answered, in the order they were asked.
    asked: Vec<(String, String)>,
    /// The ids an answer settled since the last sweep, dropped from `asked` by it.
    answered: std::collections::HashSet<String>,
    /// When this transcript was last read, or `None` for one no sweep has looked at.
    last: Option<std::time::Instant>,
}

impl SweptCalls {
    /// Whether a sweep of `rows` rows could find anything: rows no earlier sweep has read (or a
    /// transcript that SHRANK, which the next sweep re-reads from the top), or a call still waiting
    /// for an answer. O(1), so a pass over every session the daemon holds costs a compare each
    /// rather than a walk - the rule `Sessions::sweep_abandoned_calls` spends its pass by.
    pub(crate) fn has_work(&self, rows: usize) -> bool {
        self.upto != rows || !self.asked.is_empty()
    }

    /// When this transcript was last read, or `None` for one no sweep has looked at yet.
    pub(crate) fn last_swept(&self) -> Option<std::time::Instant> {
        self.last
    }

    /// The unanswered calls, having read only the rows no earlier sweep has.
    pub(crate) fn sweep(&mut self, items: &[TranscriptItem]) -> Vec<(String, String)> {
        // A compaction replaces the transcript with a summary and a tail, so a cursor into the old
        // one would skip rows that exist and keep calls whose rows are gone. Start over instead.
        if self.upto > items.len() {
            *self = SweptCalls::default();
        }
        for item in &items[self.upto..] {
            probe_row();
            match item {
                TranscriptItem::Assistant { tool_calls, .. } => {
                    for c in tool_calls {
                        if !self.asked.iter().any(|(id, _)| id == &c.id) {
                            self.asked.push((c.id.clone(), c.name.clone()));
                        }
                    }
                }
                TranscriptItem::ToolResult { call_id, .. } => {
                    self.answered.insert(call_id.clone());
                }
                _ => {}
            }
        }
        self.upto = items.len();
        self.last = Some(std::time::Instant::now());
        // A call asked twice and answered once is answered: the set difference, not a count - and
        // an answer that arrives after its call settles it whichever sweep reads which row.
        let answered = std::mem::take(&mut self.answered);
        self.asked.retain(|(id, _)| {
            probe_answer();
            !answered.contains(id)
        });
        self.asked.clone()
    }
}

// Answer lookups this thread's sweeps made, readable by tests.
// The sweep runs after every turn: one probe per asked call, one row read per row appended since the last sweep.
#[cfg(test)]
thread_local! {
    pub(crate) static ANSWER_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static SWEPT_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One answer lookup - counted under test, and nothing at all in a shipped build.
#[inline(always)]
fn probe_answer() {
    #[cfg(test)]
    ANSWER_PROBES.with(|n| n.set(n.get() + 1));
}

/// One transcript row read - counted under test, nothing in a shipped build.
#[inline(always)]
fn probe_row() {
    #[cfg(test)]
    SWEPT_ROWS.with(|n| n.set(n.get() + 1));
}

/// The decision that gated this call, put on its row so a head that restarts or resyncs still draws
/// it. Only one settled since `mark`, taken before the batch ran: call ids repeat by round.
pub(crate) fn stamp_decision(hub: &Hub, item: &mut TranscriptItem, mark: Option<&str>) {
    if let TranscriptItem::ToolResult {
        call_id, decision, ..
    } = item
        && let Some(d) = hub.settled_after(mark, call_id)
    {
        *decision = serde_json::to_value(d).ok();
    }
}

#[cfg(test)]
mod endpoint_retry {
    //! When the model server is not answering, take the round again. The retry rule's own tests are the policy's,
    //! beside it in `crates/http/src/retry.rs`, since that is one subject with one home. What is left in this module
    //! is what the DAEMON does with an answer: which host a warning names, what a fallback says, when silence matters.
    use super::{
        CapturingSink, Outage, SilenceClock, SilenceLook, SilenceWatch,
        fallback_continuation_notice, fallback_notice, model_refused, outage_span, retry_host,
        silence_host, silence_notice, stream_silence_notice,
    };
    use letibot_turn::{Endpoint, HttpError};

    fn letibot_leticode_config_for_test(
        file: &std::path::Path,
    ) -> crate::leticode_config::LeticodeConfig {
        crate::leticode_config::LeticodeConfig::load(file).expect("test config parses")
    }

    fn status(code: u16) -> HttpError {
        HttpError::Status {
            code,
            body: String::new(),
            retry_after: None,
        }
    }

    /// The exception is the whole point: a credential the server rejected is rejected identically every time, so a
    /// minute of backoff buries the cause under six notices. The sweep's judgement, for a call whose executor and
    /// process both vanished: it sat `running` for eight minutes while `esc esc` did nothing.
    mod abandoned_call_sweep {
        use crate::harness::abandoned_calls;
        use crate::harness::turns::{ANSWER_PROBES, SWEPT_ROWS};
        use letibot_transcript::{ToolCall, ToolOutcome, TranscriptItem, UserPart};

        fn assistant(call_id: &str, name: &str) -> TranscriptItem {
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: call_id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                }],
                truncated: false,
            }
        }

        fn result_for(call_id: &str) -> TranscriptItem {
            TranscriptItem::ToolResult {
                call_id: call_id.into(),
                name: "grep".into(),
                outcome: ToolOutcome::Ok,
                payload: "ok".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }
        }

        /// The case that cost the operator eight minutes: asked, never answered.
        #[test]
        fn a_call_with_no_result_is_abandoned() {
            let items = vec![assistant("c1", "grep")];
            assert_eq!(
                abandoned_calls(&items),
                vec![("c1".to_string(), "grep".to_string())],
                "a call nothing answered is the whole of what this looks for"
            );
        }

        /// And the case it must NOT touch. An answered call is the ordinary one, and a sweep
        /// that flagged it would rewrite every finished round in the transcript.
        #[test]
        fn an_answered_call_is_not() {
            let items = vec![assistant("c1", "grep"), result_for("c1")];
            assert!(
                abandoned_calls(&items).is_empty(),
                "the result answers the call"
            );
        }

        /// BY ID, not by position and not by name. Two calls to the same tool are two calls, and
        /// answering the first must not discharge the second - the mistake a name-keyed check makes
        /// silently, because both rows read `grep`.
        #[test]
        fn answering_one_call_does_not_discharge_another_of_the_same_tool() {
            let items = vec![
                assistant("c1", "grep"),
                result_for("c1"),
                assistant("c2", "grep"),
            ];
            assert_eq!(
                abandoned_calls(&items),
                vec![("c2".to_string(), "grep".to_string())],
                "the second grep is still unanswered"
            );
        }

        /// The set difference and not a count: a call asked twice and answered once IS answered.
        #[test]
        fn a_call_asked_twice_and_answered_once_is_answered() {
            let items = vec![
                assistant("c1", "grep"),
                assistant("c1", "grep"),
                result_for("c1"),
            ];
            assert!(abandoned_calls(&items).is_empty());
        }

        /// The sweep's cost, pinned as a count - the reason a quadratic pass cannot come back
        /// unnoticed: it is one probe per asked call however many results the transcript holds.
        #[test]
        fn the_sweep_probes_the_answers_once_per_asked_call() {
            const CALLS: usize = 4_000;
            let items: Vec<TranscriptItem> = (0..CALLS)
                .flat_map(|i| {
                    [
                        assistant(&format!("c{i}"), "grep"),
                        result_for(&format!("c{i}")),
                    ]
                })
                .collect();
            ANSWER_PROBES.with(|n| n.set(0));
            assert!(abandoned_calls(&items).is_empty());
            let probes = ANSWER_PROBES.with(|n| n.get());
            assert_eq!(
                probes, CALLS,
                "{probes} probes for {CALLS} asked calls over {CALLS} answers: the answers are a \
                 set read once per call, not a list walked once per call"
            );
        }

        /// A transcript with no tool calls at all - the common case - costs nothing and says nothing.
        #[test]
        fn a_conversation_with_no_calls_is_abandoned_by_nothing() {
            let items = vec![
                TranscriptItem::User {
                    parts: vec![UserPart::Text { text: "hi".into() }],
                    speaker: Default::default(),
                },
                TranscriptItem::Assistant {
                    text: "hello".into(),
                    tool_calls: Vec::new(),
                    truncated: false,
                },
            ];
            assert!(abandoned_calls(&items).is_empty());
        }

        /// The sweep reads only what no earlier sweep has. A turn appends a round to a
        /// transcript that only grows, and the sweep runs after every turn: reading it whole each
        /// time is one pass over the whole conversation per turn, on the worker.
        #[test]
        fn a_second_sweep_reads_the_rows_since_the_first() {
            let mut swept = crate::harness::turns::SweptCalls::default();
            let mut items: Vec<TranscriptItem> = (0..2_000)
                .flat_map(|i| {
                    [
                        assistant(&format!("c{i}"), "grep"),
                        result_for(&format!("c{i}")),
                    ]
                })
                .collect();
            SWEPT_ROWS.with(|n| n.set(0));
            assert!(swept.sweep(&items).is_empty());
            assert_eq!(
                SWEPT_ROWS.with(|n| n.get()),
                items.len(),
                "the first sweep has nothing to remember and reads the transcript"
            );

            items.push(assistant("late", "grep"));
            SWEPT_ROWS.with(|n| n.set(0));
            assert_eq!(
                swept.sweep(&items),
                vec![("late".to_string(), "grep".to_string())],
                "the new call is the answer"
            );
            let read = SWEPT_ROWS.with(|n| n.get());
            assert_eq!(
                read, 1,
                "{read} rows read for one new row: the sweep remembers where it stopped"
            );
        }

        /// A transcript that SHRANK is a different conversation - a compaction forks onto a
        /// summary and a tail - so the cursor starts over, and a call whose row is gone is not
        /// reported as abandoned.
        #[test]
        fn a_transcript_that_shrank_is_read_again_from_the_top() {
            let mut swept = crate::harness::turns::SweptCalls::default();
            let full = vec![assistant("c-old", "grep"), result_for("c-old")];
            assert!(swept.sweep(&full).is_empty());
            assert!(swept.sweep(&full).is_empty(), "and it stays answered");

            // The fork: the summary row, and the one call this turn asked. `c-unanswered` was in
            // the folded half and its row is not here any more.
            let mut before = full.clone();
            before.push(assistant("c-unanswered", "bash"));
            assert_eq!(
                swept.sweep(&before),
                vec![("c-unanswered".to_string(), "bash".to_string())]
            );
            let compacted = vec![
                TranscriptItem::User {
                    parts: vec![UserPart::Text {
                        text: "summary".into(),
                    }],
                    speaker: Default::default(),
                },
                assistant("c-new", "grep"),
            ];
            assert_eq!(
                swept.sweep(&compacted),
                vec![("c-new".to_string(), "grep".to_string())],
                "the call whose row the fork dropped is not the sweep's business"
            );
        }
    }

    /// The model is out is a narrower question than is this worth waiting for, and the difference decides whether a
    /// session MOVES: too wide an answer moves a conversation over a failure that had nothing to do with the model,
    /// and too narrow leaves a quota exhaustion ending a turn.
    #[test]
    fn a_model_is_out_only_when_the_model_says_so() {
        // Out: the two the operator's plan produces, and any 5xx.
        assert!(model_refused(&status(429)), "a quota, a rate limit, a plan");
        assert!(model_refused(&status(500)));
        assert!(model_refused(&status(502)));
        assert!(
            model_refused(&status(503)),
            "a server reloading is still out"
        );
        // Not out: the wire, which the ladder waits on and this must not act on.
        assert!(!model_refused(&HttpError::Io(std::io::Error::other(
            "refused"
        ))));
        assert!(!model_refused(&HttpError::Malformed("truncated".into())));
        // And the two that look like timing and are not about the model: 408 is the
        // server waiting too long for US, and a 400 is the request.
        assert!(!model_refused(&status(408)));
        assert!(!model_refused(&status(400)));
        assert!(
            letibot_http::retry::Policy::standard()
                .after(&status(408), 0)
                .is_some(),
            "408 stays on the waiting side, which is exactly why it is not here"
        );
    }

    /// The fallback sentence, in the words the operator needed: what refused, where the session goes, when, and how
    /// to come back, and never promising the round continues. Two verdicts, because the usual case opens the
    /// continuation turn and a chain whose second name is also out opens nothing.
    #[test]
    fn a_fallback_names_the_way_back_and_says_when_the_switch_takes() {
        let out = || HttpError::Status {
            code: 429,
            body: "Weekly/Monthly Limit Exhausted".into(),
            retry_after: None,
        };
        let moved = fallback_notice(
            "glm-coding/glm-5.3 (metered)",
            "deepseek/deepseek-flash",
            &out(),
            true,
            None,
            false,
            None,
        );
        assert!(moved.contains("deepseek/deepseek-flash"), "{moved}");
        assert!(
            moved.contains("Weekly/Monthly Limit Exhausted"),
            "what the provider actually said: {moved}"
        );
        assert!(
            moved.contains("[fallback]"),
            "where the choice came from: {moved}"
        );
        assert!(
            moved.contains("when the turn ends"),
            "and when it takes, which is the whole of the change: {moved}"
        );
        assert!(
            moved.contains("the daemon opens the next turn itself"),
            "and that the work goes on without the operator — the 2026-10-12 ruling: {moved}"
        );
        assert!(
            !moved.contains("the round is being taken again"),
            "a round is not re-issued on the new model any more: {moved}"
        );
        assert!(
            moved.contains("/models"),
            "and how a person undoes it: {moved}"
        );

        // And the case where no turn is opened says so: the session still moves, and the
        // sentence names what actually happens next at the operator's hand.
        let again = fallback_notice(
            "glm/glm-4.6",
            "grok/grok-4",
            &out(),
            false,
            None,
            false,
            None,
        );
        assert!(
            !again.contains("the daemon opens the next turn itself"),
            "a turn nobody will run was promised: {again}"
        );
        assert!(
            again.contains("the daemon opens no second turn of its own")
                && again.contains("the next thing you send is what goes to grok/grok-4"),
            "and the operator is told what does happen: {again}"
        );

        // And the count, when the ladder has one to give - this notice IS the outage's row
        // when a fallback fires, so the number the retry row would have carried is here.
        let outage = Outage {
            host: "open.bigmodel.cn".into(),
            attempts: 3,
            began_ms: 0,
            last_ms: 0,
            said: "http 429: Weekly/Monthly Limit Exhausted".into(),
            reason: "429 rate limited".into(),
            log: Vec::new(),
            unreachable_of: None,
            shown: false,
        };
        let counted = fallback_notice(
            "glm/glm-4.6",
            "grok/grok-4",
            &out(),
            true,
            Some(&outage),
            false,
            None,
        );
        assert!(
            counted.contains("nothing left to wait for after 3 attempts"),
            "the ladder's own count belongs in the sentence that says it is over: {counted}"
        );
    }

    /// A round bounded out of the turn by the first-byte rule never saw the ladder run
    /// on those sends, so the notice must not report the ladder as what ran out. It says the bound
    /// instead, and still names where the session went and that the work goes on.
    #[test]
    fn a_move_after_a_spent_first_byte_bound_names_the_bound_and_not_the_ladder() {
        let silence = HttpError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "operation timed out",
        ));
        let outage = Outage {
            host: "127.0.0.1:8083".into(),
            attempts: 3,
            began_ms: 0,
            last_ms: 0,
            said: "http io: operation timed out".into(),
            reason: "timeout".into(),
            log: Vec::new(),
            unreachable_of: None,
            shown: false,
        };
        let moved = fallback_notice(
            "darwin/darwin-180b",
            "glm/glm-4.6",
            &silence,
            true,
            Some(&outage),
            true,
            None,
        );
        assert!(
            moved.contains("stopped answering inside its first-byte deadline"),
            "what ran out is the bound: {moved}"
        );
        assert!(
            moved.contains("will not send this prompt to that lane again"),
            "and that the lane is left, which is the whole point of moving: {moved}"
        );
        assert!(
            !moved.contains("retry ladder has nothing left to wait for"),
            "the ladder counted none of those sends, so it is not what ran out: {moved}"
        );
        assert!(
            !moved.contains("after 3 attempts"),
            "nor is its count: {moved}"
        );
        assert!(
            moved.contains("glm/glm-4.6") && moved.contains("[fallback]"),
            "where it went and where that came from: {moved}"
        );
        assert!(
            moved.contains("the daemon opens the next turn itself"),
            "and that the work goes on without the operator: {moved}"
        );
    }

    /// The one row a spent ladder is worth: the count, when the last attempt was, and the provider's
    /// own words. The clock is the machine's, so the test asserts the SHAPE the card cuts at rather
    /// than a literal time.
    #[test]
    fn a_spent_ladder_is_one_row_that_carries_its_count() {
        let outage = Outage {
            host: "api.deepseek.com".into(),
            attempts: 3,
            began_ms: 0,
            last_ms: 0,
            said: "http 502: bad gateway".into(),
            reason: "502 server error".into(),
            log: Vec::new(),
            unreachable_of: None,
            shown: false,
        };
        let failed = outage.did_not_answer();
        assert!(
            failed.starts_with("the model endpoint at api.deepseek.com did not answer ")
                && failed.contains("(attempt 3, last at "),
            "the count and when the last attempt was, in the clause a head cuts at: {failed}"
        );
        assert!(
            failed.ends_with("): http 502: bad gateway"),
            "and the provider's own sentence behind it, whole: {failed}"
        );
    }

    /// The line a ladder draws, in both of its values: the count and the reason move on the same line,
    /// and one attempt is a word rather than a count of one.
    #[test]
    fn a_series_of_retries_is_one_line_that_moves() {
        let outage = Outage {
            host: "api.deepseek.com".into(),
            attempts: 3,
            began_ms: 1_000,
            last_ms: 42_000,
            said: "http 502: bad gateway".into(),
            reason: "502 server error".into(),
            log: vec![
                "10:31:22 · 502 server error".into(),
                "10:31:41 · timeout".into(),
                "10:32:03 · 502 server error".into(),
            ],
            unreachable_of: None,
            shown: false,
        };
        assert_eq!(
            outage.retrying(),
            "retrying: 3 attempts, 502 server error, 41s",
            "the line while the ladder runs: the count, the last reason and how long"
        );
        // One attempt is a word, not a count of one.
        let once = Outage {
            attempts: 1,
            ..outage
        };
        assert_eq!(
            once.retrying(),
            "retrying: 1 attempt, 502 server error, 41s"
        );
    }

    /// The duration in the words a sentence reads with - `14s`, `2m 14s`, `1h 02m`.
    #[test]
    fn an_outage_span_is_read_as_a_person_reads_it() {
        assert_eq!(outage_span(0), "0s");
        assert_eq!(outage_span(14_000), "14s");
        assert_eq!(outage_span(134_000), "2m 14s");
        assert_eq!(outage_span(3_720_000), "1h 02m");
    }

    /// The notice that OPENS the turn a fallback earned, in the harness's own register  -
    /// `[fallback]`, like `[todo]`, `[workspace]` and `[reseat]`, because a head draws the row and
    /// a reader has to be able to tell the daemon's words from the operator's.
    #[test]
    fn the_continuation_notice_names_the_refusal_the_new_model_and_that_nothing_was_lost() {
        let notice = fallback_continuation_notice(
            "glm-coding/glm-5.3",
            "glm/glm-4.6",
            &HttpError::Status {
                code: 429,
                body: "Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-10-12 \
                       15:01:48."
                    .into(),
                retry_after: None,
            },
        );
        assert!(
            notice.starts_with("[fallback] "),
            "the register is the harness's, and it is spelled the way every other notice is: \
             {notice}"
        );
        assert!(
            notice.contains("glm-coding/glm-5.3 refused (http 429)"),
            "what refused, by name and status: {notice}"
        );
        assert!(
            notice.contains("continuing this task on glm/glm-4.6"),
            "where the work goes on: {notice}"
        );
        assert!(
            notice.contains("nothing it did was lost"),
            "and that the failed round's tool results are still the work's state: {notice}"
        );
        assert!(
            !notice.contains("reset at"),
            "the provider's body is the OPERATOR's copy, not the model's — it is in \
             `fallback_notice`: {notice}"
        );
        assert!(
            notice.contains("do not repeat what is already done"),
            "and what to do with it: {notice}"
        );
    }

    /// The notice fires only past the threshold, and says what it knows: the number in the sentence is the measured
    /// silence and not the threshold, since the operator needs to know how long they waited.
    #[test]
    fn the_silence_notice_needs_the_threshold_passed() {
        let t = std::time::Duration::from_secs(15);
        assert!(
            silence_notice("api.deepseek.com", std::time::Duration::from_secs(14), t).is_none()
        );
        let n = silence_notice("api.deepseek.com", std::time::Duration::from_secs(22), t)
            .expect("past the threshold there is something to say");
        assert!(
            n.contains("api.deepseek.com"),
            "the host is the whole point: {n}"
        );
        assert!(n.contains("22s"), "the measured silence belongs in it: {n}");
        // And it must not claim to know what it cannot: nothing here sees the HTTP
        // status, so `accepted` would be an invention.
        assert!(!n.contains("accepted"), "{n}");
    }

    /// A round that has produced nothing publishes exactly one notice: a degraded provider took 12.44 s to its
    /// first byte and a non-streaming request returned nothing in 25, and neither could be told from a provider that
    /// was gone. Once, not once per slice, so a slow minute does not fill the session.
    #[test]
    fn a_silent_cloud_round_publishes_one_notice() {
        use letibot_sessionlog::SessionEvent;
        let hub = letibot_sessionlog::hub::Hub::new("silence-cloud");
        let watch = SilenceWatch::start(
            hub.clone(),
            Some("api.deepseek.com".into()),
            std::time::Duration::from_millis(50),
            "deepseek/deepseek-flash".into(),
            0,
            // Never set: this round says nothing at all, and the door says nothing about it either.
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // spoke
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // said
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),      // spoken
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // stalled
        );
        // Long enough for several 100 ms slices - so a version that published per
        // slice would be caught here rather than in production.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let said: Vec<String> = hub
            .retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning { code, detail, .. } if code == "model_slow_first_byte" => {
                    Some(detail.clone())
                }
                _ => None,
            })
            .collect();
        watch.finish();
        assert_eq!(said.len(), 1, "one notice, not one per slice: {said:?}");
        assert!(said[0].contains("api.deepseek.com"), "{}", said[0]);
    }

    /// The silence threshold is the session's provider's: a `[provider.glm]` table moves it for GLM and
    /// leaves every other provider on the built-in 15 s, and a `/models` switch changes which one is read.
    #[test]
    fn the_silence_notice_uses_the_providers_configured_threshold() {
        use letibot_sessionlog::SessionEvent;
        let dir = std::env::temp_dir().join(format!("silence-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("leticode.toml");
        std::fs::write(
            &file,
            "[provider.glm]\nslow_notice_seconds = 1\n[provider.deepseek]\nslow_notice_seconds = 90\n",
        )
        .unwrap();
        let mut cfg = crate::config::Config::for_this_box(&dir);
        cfg.leticode = letibot_leticode_config_for_test(&file);
        let pc = |name: &str| crate::config::ProviderConfig {
            name: name.into(),
            model: None,
            api_key: None,
            thinking: false,
        };
        assert_eq!(cfg.deadlines_for(None).slow_notice.as_secs(), 15);
        assert_eq!(
            cfg.deadlines_for(Some(&pc("deepseek")))
                .slow_notice
                .as_secs(),
            90
        );
        let threshold = cfg.deadlines_for(Some(&pc("glm"))).slow_notice;
        assert_eq!(threshold.as_secs(), 1);
        let hub = letibot_sessionlog::hub::Hub::new("silence-cfg");
        let watch = SilenceWatch::start(
            hub.clone(),
            Some("api.z.ai".into()),
            threshold,
            "glm".into(),
            0,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // spoke
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // said
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),      // spoken
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // stalled
        );
        let said = || {
            hub.retained()
                .iter()
                .filter(|e| {
                    matches!(&e.event, SessionEvent::Warning { code, .. } if code == "model_slow_first_byte")
                })
                .count()
        };
        // Polled: a loaded box runs the watcher's thread late, and the claim is the 1 s
        // threshold firing, not 90 s; the 10 s deadline stays far below the other provider's.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while said() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let said = said();
        watch.finish();
        assert_eq!(said, 1, "the configured 1 s threshold fired");
    }

    /// `provider_timeout`, when a caller sets it, is the answer budget over the file's, and the first
    /// byte never outlasts the answer.
    #[test]
    fn the_provider_gets_both_deadlines_from_the_config() {
        let dir = std::env::temp_dir().join(format!("deadline-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("leticode.toml");
        std::fs::write(
            &file,
            "[provider.glm]\nfirst_byte_seconds = 120\nanswer_seconds = 900\n",
        )
        .unwrap();
        let mut cfg = crate::config::Config::for_this_box(&dir);
        cfg.leticode = letibot_leticode_config_for_test(&file);
        let glm = crate::config::ProviderConfig {
            name: "glm".into(),
            model: None,
            api_key: Some("k".into()),
            thinking: false,
        };
        let d = cfg.deadlines_for(Some(&glm));
        assert_eq!((d.first_byte.as_secs(), d.answer.as_secs()), (120, 900));
        // build_provider hands both to the provider, neither resetting the other.
        let hub = letibot_sessionlog::hub::Hub::new("deadline-cfg");
        let built = crate::harness::open::build_provider(
            &glm,
            None,
            crate::harness::open::provider_notes(&hub),
            d,
            None,
            None,
            letibot_provider::budget::Budget::NONE,
            Some("deadline-cfg"),
            None,
            letibot_provider::priority::Waiting::nobody(),
            None,
        );
        assert!(built.is_ok(), "{:?}", built.err());
        cfg.provider_timeout = Some(std::time::Duration::from_secs(30));
        let d = cfg.deadlines_for(Some(&glm));
        assert_eq!((d.first_byte.as_secs(), d.answer.as_secs()), (30, 30));
    }

    /// `gemini` gets the GenAI client, which refuses a schema Gemini cannot read before any request;
    /// the OpenAI-shaped client would pass it through. The one offline observable telling them apart.
    #[test]
    fn a_gemini_provider_is_the_genai_client_and_not_the_chat_completions_one() {
        use letibot_backend::{BackendError, StreamFlow};
        let pc = crate::config::ProviderConfig {
            name: "gemini".into(),
            model: None,
            api_key: Some("k".into()),
            thinking: false,
        };
        let hub = letibot_sessionlog::hub::Hub::new("gemini-fork");
        let built = crate::harness::open::build_provider(
            &pc,
            None,
            crate::harness::open::provider_notes(&hub),
            crate::leticode_config::Deadlines {
                slow_notice: std::time::Duration::from_secs(15),
                first_byte: std::time::Duration::from_secs(60),
                stream_silence: std::time::Duration::from_secs(60),
                answer: std::time::Duration::from_secs(600),
                prefill_poll: std::time::Duration::from_secs(1),
            },
            None,
            None,
            letibot_provider::budget::Budget::NONE,
            Some("gemini-fork"),
            None,
            letibot_provider::priority::Waiting::nobody(),
            None,
        )
        .expect("a gemini provider");
        assert_eq!(built.name(), "gemini");
        let tools = vec![
            r##"{"type":"function","function":{"name":"t","parameters":
                 {"type":"object","properties":{"x":{"$ref":"definitions/x"}}}}}"##
                .to_string(),
        ];
        let items = [letibot_transcript::TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text { text: "hi".into() }],
        }];
        let req = letibot_backend::TurnRequest {
            system: "",
            tools_json: &tools,
            items: &items,
            tail: &[],
            max_output_tokens: None,
            thinking: None,
            json: false,
        };
        match built.complete(&req, &mut |_| StreamFlow::Continue) {
            Err(BackendError::Malformed(m)) => {
                assert!(
                    m.contains("$ref"),
                    "the GenAI client refused the schema: {m}"
                );
            }
            other => panic!("the chat-completions client would have posted it: {other:?}"),
        }
    }

    /// A round that is STREAMING is not silent: what keeps the watch's clock moving is the delta
    /// COUNT, not the fact that one delta ever arrived. The test's own clock, so a loaded box
    /// cannot put a gap between two deltas that the stream did not have.
    #[test]
    fn a_streaming_round_is_not_named_silent() {
        use letibot_turn::{DeltaTarget, EventSink, TurnEvent};
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        let spoke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spoken = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        // The real path: the flags are the ones the sink the engine streams through sets.
        let mut sink = CapturingSink::new(letibot_sessionlog::hub::Hub::new("silence-stream"));
        sink.note_speech_to(spoke.clone());
        sink.note_speech_count_to(spoken.clone());
        let threshold = Duration::from_secs(15);
        let mut now = std::time::Instant::now();
        let mut clock = SilenceClock::new("api.deepseek.com".into(), threshold, now);
        let mut look = |now| {
            clock.look(
                now,
                spoken.load(Ordering::SeqCst),
                spoke.load(Ordering::SeqCst),
                false,
            )
        };
        // Every gap is just under the threshold, and the round runs to eight times it.
        for delta in 0..8 {
            sink.emit(TurnEvent::Delta {
                turn_id: "t#1".into(),
                target: DeltaTarget::Text,
                text: "Hel".into(),
            });
            assert_eq!(
                look(now),
                SilenceLook::Again(threshold),
                "delta {delta} did not start the wait over"
            );
            now += threshold - Duration::from_millis(1);
            assert_eq!(
                look(now),
                SilenceLook::Again(Duration::from_millis(1)),
                "a streaming round was named silent after delta {delta}"
            );
        }
        // The control: the same clock does name the round once the deltas stop.
        now += Duration::from_millis(1);
        assert!(
            matches!(look(now), SilenceLook::Say("model_stream_stalled", _)),
            "the deltas stopped for the whole threshold and nothing was said"
        );
    }

    /// The other half: a stream that BEGAN and then stopped sending. The round has produced an
    /// answer, so the notice cannot say it produced nothing - and the silence is said as a stall.
    #[test]
    fn a_stream_that_goes_quiet_is_said_as_a_stall() {
        use letibot_sessionlog::SessionEvent;
        use letibot_turn::{DeltaTarget, EventSink, TurnEvent};
        let hub = letibot_sessionlog::hub::Hub::new("silence-mid-stream");
        let spoken = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stalled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut sink = CapturingSink::new(hub.clone());
        sink.note_speech_to(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            false,
        )));
        sink.note_speech_count_to(spoken.clone());
        let watch = SilenceWatch::start(
            hub.clone(),
            Some("api.deepseek.com".into()),
            std::time::Duration::from_millis(50),
            "deepseek/deepseek-flash".into(),
            0,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // spoke
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // said
            spoken.clone(),
            stalled.clone(),
        );
        sink.emit(TurnEvent::Delta {
            turn_id: "t#1".into(),
            target: DeltaTarget::Text,
            text: "Hel".into(),
        });
        // And then nothing, for eight slices. The count is what says so: one delta, and no more.
        std::thread::sleep(std::time::Duration::from_millis(400));
        let notices: Vec<String> = hub
            .retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning { code, detail, .. } if code == "model_stream_stalled" => {
                    Some(detail.clone())
                }
                _ => None,
            })
            .collect();
        let troubles: Vec<String> = hub
            .retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::ProviderTrouble { kind, detail, .. } if kind == "stall" => {
                    Some(detail.clone())
                }
                _ => None,
            })
            .collect();
        let fired = watch.finish();
        assert_eq!(spoken.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            notices.len(),
            1,
            "one notice, not one per slice: {notices:?}"
        );
        assert!(
            notices[0].contains("api.deepseek.com"),
            "the notice names the door: {}",
            notices[0]
        );
        assert!(
            !notices[0].contains("has produced nothing"),
            "the round DID produce something, and the first byte's sentence says it did not: {}",
            notices[0]
        );
        assert_eq!(
            troubles.len(),
            1,
            "the same fact as a type, once: a seat's `wait --until attention` reads this"
        );
        assert!(
            fired && stalled.load(std::sync::atomic::Ordering::SeqCst),
            "a stalled stream is the session's stall too: a plain `/models` line cuts THIS call (R421)"
        );
    }

    /// The mid-stream sentence on its own: the same shape as the first byte's, and a claim that
    /// cannot say the round produced nothing, because it did.
    #[test]
    fn the_mid_stream_notice_names_the_stream_and_not_an_empty_round() {
        use std::time::Duration;
        assert!(
            stream_silence_notice(
                "api.deepseek.com",
                Duration::from_secs(1),
                Duration::from_secs(15)
            )
            .is_none(),
            "a gap under the threshold is not news"
        );
        let n = stream_silence_notice(
            "api.deepseek.com",
            Duration::from_secs(30),
            Duration::from_secs(15),
        )
        .expect("a gap past the threshold");
        assert!(n.contains("api.deepseek.com"), "{n}");
        assert!(n.contains("30s"), "{n}");
        assert!(!n.contains("has produced nothing"), "{n}");
    }

    /// A progress frame ends the silence watch, and `spoke` still says the round has not
    /// answered: the two flags differ on purpose. A prefill streaming `prompt_progress` is not a
    /// stall. The first-byte ladder keeps reading `spoke`, so a round that showed a prefill and
    /// then timed out still produced nothing and is not re-sent on the ordinary rung.
    #[test]
    fn a_progress_frame_ends_the_silence_watch() {
        use letibot_sessionlog::SessionEvent;
        use letibot_turn::{EventSink, TurnEvent};
        let hub = letibot_sessionlog::hub::Hub::new("silence-prefill");
        let spoke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut sink = CapturingSink::new(hub.clone());
        sink.note_speech_to(spoke.clone());
        let progress = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        sink.note_progress_to(progress.clone());
        let door_said = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        sink.note_said_to(door_said.clone());
        let watch = SilenceWatch::start(
            hub.clone(),
            // A `hosting = "self"` door is a PROVIDER route, so it is on this side of the fork.
            Some("10.0.0.7:8080".into()),
            std::time::Duration::from_millis(50),
            "darwin/qwen3.8-flash-next".into(),
            0,
            spoke.clone(),
            door_said.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        sink.emit(TurnEvent::PromptProgress {
            turn_id: "t#1".into(),
            progress: letibot_turn::PromptProgress {
                total: 40_000,
                cache: 0,
                processed: 8_000,
                time_ms: 3_000,
            },
        });
        std::thread::sleep(std::time::Duration::from_millis(400));
        let said = hub
            .retained()
            .iter()
            .filter(|e| {
                matches!(&e.event,
                    SessionEvent::Warning { code, .. } if code == "model_slow_first_byte")
            })
            .count();
        assert!(progress.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            door_said.load(std::sync::atomic::Ordering::SeqCst),
            "a prefill frame is the door speaking about the round"
        );
        assert!(
            !spoke.load(std::sync::atomic::Ordering::SeqCst),
            "a prefill frame is not an ANSWER: R451's first-byte ladder reads `spoke`"
        );
        assert!(
            !watch.finish(),
            "a round with a prefill on the screen is not a stalled round, and the streak must not grow"
        );
        assert_eq!(
            said, 0,
            "a round whose prefill is arriving was named silent beside its own counters"
        );
    }

    /// The daemon's own reading of a prefill: the sink samples the frames into the window the round
    /// loop holds, and the round's rate comes out of it - the measurement a chat-completions door has
    /// no `prompt_ms` to give.
    #[test]
    fn a_progress_frame_feeds_the_daemons_prefill_window() {
        use letibot_turn::{EventSink, TurnEvent};
        let hub = letibot_sessionlog::hub::Hub::new("prefill-window");
        let mut sink = CapturingSink::new(hub);
        let window = std::sync::Arc::new(std::sync::Mutex::new(
            letibot_sessionlog::prefill::PrefillWindow::new(),
        ));
        sink.note_prefill_to(window.clone());
        for (processed, time_ms) in [(2_000u64, 1_000u64), (4_000, 2_000)] {
            sink.emit(TurnEvent::PromptProgress {
                turn_id: "t#1".into(),
                progress: letibot_turn::PromptProgress {
                    total: 40_000,
                    cache: 0,
                    processed,
                    time_ms,
                },
            });
        }
        let rate = window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rate()
            .expect("two frames a second apart are a rate");
        assert!((rate - 2_000.0).abs() < 1.0, "{rate}");
    }

    /// And a local round is never nagged about silence: a cold GGUF reload is 29-31 s and a long prefill is minutes,
    /// both progress. Two halves, since they are two mistakes: `silence_host` decides whether the route qualifies,
    /// and `SilenceWatch` decides what to do once it does.
    #[test]
    fn a_local_round_is_not_told_its_silence_is_suspicious() {
        use letibot_backend::{BackendCaps, BackendError, Completion, MessagesBackend, StreamFlow};
        use letibot_sessionlog::SessionEvent;

        struct Cloud(&'static str);
        impl MessagesBackend for Cloud {
            fn caps(&self) -> BackendCaps {
                BackendCaps::METERED_API
            }
            fn name(&self) -> &str {
                "deepseek"
            }
            fn model(&self) -> &str {
                "deepseek-flash"
            }
            fn authority(&self) -> String {
                self.0.into()
            }
            fn complete(
                &self,
                _req: &letibot_backend::TurnRequest<'_>,
                _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> StreamFlow,
            ) -> Result<Completion, BackendError> {
                unreachable!("this test is about the route decision, not the round")
            }
        }

        // The decision, first: the local route is not a silence to report.
        assert_eq!(silence_host(None), None, "a local prefill is progress");
        let cloud = Cloud("api.deepseek.com");
        assert_eq!(
            silence_host(Some(&cloud)).as_deref(),
            Some("api.deepseek.com")
        );
        // And it follows the backend's own URL, so a proxy is named as itself.
        assert_eq!(
            silence_host(Some(&Cloud("10.0.0.7:8443"))).as_deref(),
            Some("10.0.0.7:8443")
        );

        // And the mechanism: an inert watch says nothing however long it runs.
        let hub = letibot_sessionlog::hub::Hub::new("silence-local");
        let watch = SilenceWatch::start(
            hub.clone(),
            silence_host(None),
            std::time::Duration::from_millis(50),
            "deepseek/deepseek-flash".into(),
            0,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // spoke
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // said
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),      // spoken
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), // stalled
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        let said = hub
            .retained()
            .iter()
            .filter(|e| {
                matches!(&e.event,
                    SessionEvent::Warning { code, .. } if code == "model_slow_first_byte")
            })
            .count();
        watch.finish();
        assert_eq!(said, 0, "a local prefill is not a fault");
    }

    /// A retry notice must name the host actually contacted: the loop named the LOCAL endpoint on a path that also
    /// serves cloud turns, so the operator debugged a server answering 200 while the failure was a resolver lookup
    /// against a provider host the message never named. The override comes from the backend, so a proxy is named.
    #[test]
    fn a_retry_names_the_host_that_was_contacted_and_not_the_local_one() {
        use letibot_backend::{BackendCaps, BackendError, Completion, MessagesBackend, StreamFlow};

        struct Cloud(&'static str);
        impl MessagesBackend for Cloud {
            fn caps(&self) -> BackendCaps {
                BackendCaps::METERED_API
            }
            fn name(&self) -> &str {
                "deepseek"
            }
            fn model(&self) -> &str {
                "deepseek-flash"
            }
            fn authority(&self) -> String {
                self.0.into()
            }
            fn complete(
                &self,
                _req: &letibot_backend::TurnRequest<'_>,
                _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> StreamFlow,
            ) -> Result<Completion, BackendError> {
                unreachable!("this test is about the notice, not the round")
            }
        }

        let local = Endpoint::new("127.0.0.1", 8080);
        // The local route keeps naming the local endpoint, which is what it is.
        assert_eq!(retry_host(None, &local), "127.0.0.1:8080");
        // A cloud route names ITS host - not the local one, which was the bug.
        let cloud = Cloud("api.deepseek.com");
        assert_eq!(retry_host(Some(&cloud), &local), "api.deepseek.com");
        assert_ne!(retry_host(Some(&cloud), &local), "127.0.0.1:8080");
        // And it follows the backend's own URL, so a moved endpoint is named as itself.
        let proxy = Cloud("10.0.0.7:8443");
        assert_eq!(retry_host(Some(&proxy), &local), "10.0.0.7:8443");
    }
}

/// The `ssh` calls in a session's rows, each with the row it is on: a live
/// client an earlier call left behind carries its operand, so a notice that flags the match can
/// name the call. `current` is this round's calls, which are not their own history.
fn ssh_calls_in(
    rows: &[letibot_sessionlog::event::Envelope],
    current: &[ToolCall],
) -> Vec<letibot_tools::exec::predicate::SshCall> {
    let mine: std::collections::BTreeSet<&str> = current.iter().map(|c| c.id.as_str()).collect();
    let mut out = Vec::new();
    for env in rows {
        let letibot_sessionlog::SessionEvent::TranscriptAppended {
            item: Some(item), ..
        } = &env.event
        else {
            continue;
        };
        let TranscriptItem::Assistant { tool_calls, .. } = &**item else {
            continue;
        };
        for call in tool_calls {
            if call.name != "bash" || mine.contains(call.id.as_str()) {
                continue;
            }
            let Some((target, operand)) =
                serde_json::from_str::<serde_json::Value>(&call.arguments)
                    .ok()
                    .and_then(|v| v.get("command")?.as_str().map(str::to_string))
                    .and_then(|c| letibot_tools::exec::predicate::ssh_in(&c))
            else {
                continue;
            };
            out.push(letibot_tools::exec::predicate::SshCall {
                seq: env.seq,
                target,
                operand,
            });
        }
    }
    out
}

/// What a call the round moved to the background answers with: still running, with no job
/// handle to wait on, because its result is delivered as a message once it ends.
fn detached_result(
    call: &ToolCall,
    ran_for: std::time::Duration,
) -> letibot_tools::result::ToolResult {
    let handle = format!("call-{}", call.id);
    let payload = format!(
        "`{}` was still running {:.0}s after the model proposed it, so the round moved it to the \
         background and went on. Its result is delivered to you as a message when the call ends; \
         nothing it read or changed is lost.",
        call.name,
        ran_for.as_secs_f32()
    );
    let next = format!(
        "wait for the message: `{handle}` is not a job, so there is no verb to read or stop it"
    );
    letibot_tools::result::ToolResult::new(
        call.id.clone(),
        call.name.clone(),
        letibot_transcript::ToolOutcome::Backgrounded {
            handle,
            ran_for_ms: ran_for.as_millis() as u64,
            how: letibot_transcript::Backgrounding::Promoted,
            next,
        },
    )
    .with_payload(payload)
}

/// The [`ToolEvent::Finished`] of a detached call. Published to the hub directly rather than through
/// the session's sink: `JobWatchSink` watches every `Backgrounded` handle as a job, and this one
/// names a call.
fn detached_event(turn_id: &str, r: &letibot_tools::result::ToolResult) -> ToolEvent {
    let rendered = r.render();
    ToolEvent::Finished {
        turn_id: turn_id.to_string(),
        call_id: r.call_id.clone(),
        outcome: r.outcome.clone(),
        payload_digest: letibot_tools::events::payload_digest(&rendered),
        inline_bytes: rendered.len() as u64,
        full_bytes: rendered.len() as u64,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    }
}

/// A call whose worker thread ended without answering: an answer rather than a silence.
fn no_answer_result(call: &ToolCall) -> letibot_tools::result::ToolResult {
    letibot_tools::result::ToolResult::new(
        call.id.clone(),
        call.name.clone(),
        letibot_transcript::ToolOutcome::Failed {
            reason: "the call's thread ended without an answer".into(),
        },
    )
    .with_payload(
        "this call's thread ended without an answer, so this call has no result. Nothing is known \
         about whether it ran."
            .to_string(),
    )
}

/// A detached call's own result, delivered to the model as a prompt of its own once it ends: the
/// turn it came from has gone on.
fn deliver_a_late_result(
    hub: &Arc<Hub>,
    me: &str,
    call: &ToolCall,
    r: &letibot_tools::result::ToolResult,
    ran_for: std::time::Duration,
) {
    let rendered = r.render();
    let text = format!(
        "[background call] `{}` (call {}) ended after {:.1}s in the background - it outlived the \
         foreground threshold, so the round moved it aside and went on. Its result:\n\n{rendered}",
        call.name,
        call.id,
        ran_for.as_secs_f32()
    );
    hub.submit_daemon(
        format!("agent:{me}"),
        format!("background-call-{}", call.id),
        letibot_sessionlog::hub::CommandKind::Prompt {
            text,
            attachments: Vec::new(),
            context: None,
            from: Some(me.to_string()),
            delivery: letibot_sessionlog::protocol::PromptDelivery::Queue,
        },
    );
}

/// The threads a round's calls run on, reused for the life of one harness.
///
/// Not a fresh thread per call: a sandboxed command's parent is the THREAD that forked it, and
/// bwrap's `--die-with-parent` (`PR_SET_PDEATHSIG`) kills the command when that thread exits. A
/// thread that ran one `bash` call and exited took the job the call had just backgrounded with it,
/// as a SIGKILL no layer of this tree had sent. A worker lives until the harness is dropped, so the
/// parent of a command outlives every call it runs.
pub(super) struct CallPool {
    shared: Arc<CallPoolShared>,
}

struct CallPoolShared {
    queue: std::sync::Mutex<CallQueue>,
    cv: std::sync::Condvar,
}

struct CallQueue {
    jobs: std::collections::VecDeque<Box<dyn FnOnce() + Send>>,
    idle: usize,
    workers: usize,
    closing: bool,
}

impl CallPool {
    pub(super) fn new() -> CallPool {
        CallPool {
            shared: Arc::new(CallPoolShared {
                queue: std::sync::Mutex::new(CallQueue {
                    jobs: std::collections::VecDeque::new(),
                    idle: 0,
                    workers: 0,
                    closing: false,
                }),
                cv: std::sync::Condvar::new(),
            }),
        }
    }

    /// Hand one call to a worker, starting one up to `POOL_WIDTH` when all are busy.
    pub(super) fn spawn(&self, f: impl FnOnce() + Send + 'static) {
        let start = {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.jobs.push_back(Box::new(f));
            let width = letibot_tools::runtime::POOL_WIDTH;
            let start = q.idle == 0 && q.workers < width;
            if start {
                q.workers += 1;
            }
            start
        };
        if start {
            let shared = Arc::clone(&self.shared);
            let _ = std::thread::Builder::new()
                .name("call-worker".into())
                .spawn(move || call_worker(shared));
        }
        self.shared.cv.notify_one();
    }
}

/// One worker: run jobs as they come, wait while the queue is empty, and leave when the harness
/// that owns the pool has gone.
fn call_worker(shared: Arc<CallPoolShared>) {
    loop {
        let job = {
            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            while q.jobs.is_empty() && !q.closing {
                q.idle += 1;
                q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                q.idle -= 1;
            }
            match q.jobs.pop_front() {
                Some(job) => job,
                // Closing and nothing left: this thread's work is done.
                None => {
                    q.workers -= 1;
                    return;
                }
            }
        };
        job();
    }
}

impl Drop for CallPool {
    fn drop(&mut self) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closing = true;
        self.shared.cv.notify_all();
    }
}

#[cfg(test)]
mod ssh_history_tests {
    use super::*;

    fn row(seq: u64, id: &str, name: &str, arguments: &str) -> letibot_sessionlog::event::Envelope {
        letibot_sessionlog::event::Envelope {
            session_id: "s-history".into(),
            seq,
            ts: 0,
            event: letibot_sessionlog::SessionEvent::TranscriptAppended {
                item_id: format!("i{seq}"),
                kind: "assistant".into(),
                ledger_head: String::new(),
                item: Some(Box::new(TranscriptItem::Assistant {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: id.into(),
                        name: name.into(),
                        arguments: arguments.into(),
                    }],
                    truncated: false,
                })),
                body_bytes: 0,
            },
        }
    }

    /// the history that names an earlier call is read from the rows, and
    /// this round's own call is not its own history.
    #[test]
    fn an_earlier_ssh_call_is_named_by_its_row_and_the_current_round_is_not() {
        let rows = [
            row(
                40,
                "c-old",
                "bash",
                r#"{"command":"ssh -p 22 arango 'pgrep -f arangod'"}"#,
            ),
            row(41, "c-now", "bash", r#"{"command":"pgrep -f arangod"}"#),
            row(42, "c-read", "read", r#"{"path":"x"}"#),
        ];
        let current = vec![ToolCall {
            id: "c-now".into(),
            name: "bash".into(),
            arguments: String::new(),
        }];
        let calls = ssh_calls_in(&rows, &current);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].seq, 40);
        assert_eq!(calls[0].target, "arango");
        assert_eq!(calls[0].operand, "pgrep -f arangod");
    }
}
#[cfg(test)]
mod restarting_door_tests {
    use super::*;

    fn io(kind: std::io::ErrorKind) -> letibot_turn::HttpError {
        letibot_turn::HttpError::Io(std::io::Error::new(kind, "the wire said"))
    }

    fn status(code: u16) -> letibot_turn::HttpError {
        letibot_turn::HttpError::Status {
            code,
            body: String::new(),
            retry_after: None,
        }
    }

    /// Refused always, a reset, a 503 while it loads. A request the server closed mid-way is
    /// one too: a reset after the first byte, an in-band `PeerClosed` or SSE `error` event. A `4xx`,
    /// a `500`, a timeout and a garbled chunk are not.
    #[test]
    fn a_restarting_door_is_refused_a_reset_a_503_or_a_request_closed_mid_way() {
        assert!(restarting_door(
            &io(std::io::ErrorKind::ConnectionRefused),
            false
        ));
        assert!(restarting_door(
            &io(std::io::ErrorKind::ConnectionRefused),
            true
        ));
        assert!(restarting_door(
            &io(std::io::ErrorKind::ConnectionReset),
            false
        ));
        assert!(restarting_door(
            &io(std::io::ErrorKind::ConnectionReset),
            true
        ));
        // A place in the door's queue lost with its connection, before any output.
        let lost = io(letibot_provider::queue_position::LOST_KIND);
        assert!(restarting_door(&lost, false) && closed_mid_request(&lost, false));
        let in_band = |body: &str| letibot_turn::HttpError::Status {
            code: 200,
            body: body.into(),
            retry_after: None,
        };
        assert!(restarting_door(&in_band("PeerClosed"), false));
        assert!(restarting_door(&in_band("decode failed"), true));
        assert!(!restarting_door(&status(400), true));
        assert!(restarting_door(&status(503), false));
        assert!(!restarting_door(&status(500), false));
        assert!(!restarting_door(&status(429), false));
        assert!(!restarting_door(&io(std::io::ErrorKind::TimedOut), false));
        assert!(!restarting_door(
            &letibot_turn::HttpError::Malformed("stopped".into()),
            false
        ));
    }
}

/// The store's row as the wire's, for the two words that arrived at 99: a head that lost the
/// priority cannot order the board, and one that lost the raiser draws a row whose ask nobody can
/// be pointed at.
#[cfg(test)]
mod todo_row_words_tests {
    use super::*;

    #[test]
    fn a_rows_priority_and_raiser_cross_into_the_wire_row() {
        let row = letibot_tokencore::store::TodoItem {
            content: "the gate is red".into(),
            status: letibot_tokencore::store::TodoStatus::InProgress,
            by: letibot_tokencore::store::TodoBy::Peer("cc@rano".into()),
            when: None,
            needs: Vec::new(),
            priority: Some(letibot_tokencore::store::TODO_PRIORITY_URGENT),
            raised_by: Some("cc@letibot".into()),
        };
        let wire = Harness::todo_entry(row.clone());
        assert_eq!(wire.priority, row.priority, "the head can order on it");
        assert_eq!(wire.raised_by, row.raised_by, "and name who raised the row");
        // The plain row stays plain: nothing is invented on the way out.
        let plain = Harness::todo_entry(letibot_tokencore::store::TodoItem {
            priority: None,
            raised_by: None,
            ..row
        });
        assert_eq!((plain.priority, plain.raised_by), (None, None));
    }
}
