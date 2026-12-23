//! Which of the box's server queues this session's model calls join: llama-server's
//! `X-Llama-Priority` - `interactive` while a person is waiting on the answer, `batch` otherwise.
//!
//! R723 sharpened the question from "is a head attached" to "can a person SEE it". A head says so
//! itself (`ClientFrame::HeadVisibility`: terminal focus, `document.visibilitychange`), the hub
//! keeps the word, and the grace below covers the moment between looking and not-looking that
//! nobody reports. A head that never says anything is read as looked at while it is attached,
//! which is the rule every build up to protocol 95 ran by.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use letibot_provider::priority::{Priority, Waiting};
use letibot_sessionlog::hub::{HeadWord, Hub};

/// Nobody has said a person is waiting: the heads decide.
const NOBODY: u8 = 0;
/// The row that opened this turn is a person's own words.
const A_PERSON: u8 = 1;
/// A side call is running inside the turn: a summary is nobody's wait, whoever is watching.
const A_SIDE_CALL: u8 = 2;

/// How long a head's last word that a person WAS looking is worth. A turn that is still running
/// when somebody alt-tabs is a turn they still want the answer to, and a focus report can arrive a
/// beat after the person has already come back; two minutes covers both without letting a window
/// nobody has touched for a while keep claiming the front queue. Measured against the last
/// POSITIVE sign - a report that says they are looking, or a prompt they typed there - so a hidden
/// page that keeps pinging changes nothing.
pub(crate) const ATTENDED_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// The operator's own word about which queue this session's requests join, from `/priority` and the
/// session's row. It outranks every fact the daemon can read, including a terminal that says a
/// person is looking at it: the setting exists precisely for the times the reading is not what the
/// operator wants ("sometimes I don't care, even with the TUI open").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrioritySet {
    /// The rule: the front queue while a head says a person is looking, the batch queue otherwise.
    Auto,
    /// Every request this session makes claims the front queue, a side call included.
    Interactive,
    /// Every request claims the batch queue, however watched the session is.
    Background,
}

impl PrioritySet {
    const AUTO: u8 = 0;
    const INTERACTIVE: u8 = 1;
    const BACKGROUND: u8 = 2;

    /// The word the session's row, `/priority` and the settings row speak. `auto` is the absence
    /// of a setting, and what a session that never set one reads as.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            PrioritySet::Auto => "auto",
            PrioritySet::Interactive => "interactive",
            PrioritySet::Background => "background",
        }
    }

    /// The word back into a setting. Anything that is not one of the three is no word at all, so
    /// a caller cannot store a typo as a rule.
    pub(crate) fn of_word(w: &str) -> Option<Self> {
        match w.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(PrioritySet::Auto),
            "interactive" => Some(PrioritySet::Interactive),
            "background" => Some(PrioritySet::Background),
            _ => None,
        }
    }

    fn of(v: u8) -> Self {
        match v {
            Self::INTERACTIVE => PrioritySet::Interactive,
            Self::BACKGROUND => PrioritySet::Background,
            _ => PrioritySet::Auto,
        }
    }

    fn code(&self) -> u8 {
        match self {
            PrioritySet::Auto => Self::AUTO,
            PrioritySet::Interactive => Self::INTERACTIVE,
            PrioritySet::Background => Self::BACKGROUND,
        }
    }
}

/// This session's own state, as its provider reads it at every request: what its heads say they
/// are being looked at is the hub's live fact, the two flags are the turn's, and the third is the
/// operator's word.
#[derive(Clone)]
pub(crate) struct PersonWaiting {
    hub: Arc<Hub>,
    state: Arc<AtomicU8>,
    /// `/priority`, mirrored in an atomic so the door's reading takes no lock and a door built at
    /// open sees a verb spoken later. The session's row is the record; this is the live copy.
    set: Arc<AtomicU8>,
}

impl PersonWaiting {
    pub(crate) fn new(hub: Arc<Hub>) -> Self {
        PersonWaiting {
            hub,
            state: Arc::new(AtomicU8::new(NOBODY)),
            set: Arc::new(AtomicU8::new(PrioritySet::AUTO)),
        }
    }

    /// The reading a door takes: every half is live, so a head that attached a moment ago counts,
    /// a focus lost a minute ago still counts, and so does a line typed since the turn began. Only
    /// a head that means somebody is waiting counts: the bridge holds a `remote` head on every
    /// package, and that is a program watching.
    pub(crate) fn reading(&self) -> Waiting {
        let hub = self.hub.clone();
        let state = self.state.clone();
        let set = self.set.clone();
        Waiting::new(move || {
            read(
                &hub.head_words_where(a_waiting_head),
                state.load(Ordering::Relaxed),
                PrioritySet::of(set.load(Ordering::Relaxed)),
                letibot_sessionlog::event::now_ms(),
            )
        })
    }

    /// The reading in force RIGHT NOW, for anything that has to say what the next request will
    /// claim rather than claim it: the `priority.effective` settings row the head API's status
    /// route answers with.
    pub(crate) fn effective(&self) -> Priority {
        read(
            &self.hub.head_words_where(a_waiting_head),
            self.state.load(Ordering::Relaxed),
            PrioritySet::of(self.set.load(Ordering::Relaxed)),
            letibot_sessionlog::event::now_ms(),
        )
    }

    /// The operator's word, as `/priority` and the session's row give it.
    pub(crate) fn priority(&self) -> PrioritySet {
        PrioritySet::of(self.set.load(Ordering::Relaxed))
    }

    /// Take the operator's word in - at open, from the session's row, and from there by `/priority`.
    pub(crate) fn set_priority(&self, set: PrioritySet) {
        self.set.store(set.code(), Ordering::Relaxed);
    }

    /// A turn began: nobody has spoken yet, and whoever is watching is the hub's to say.
    pub(crate) fn a_turn_begins(&self) {
        self.state.store(NOBODY, Ordering::Relaxed);
    }

    /// The line that opened this turn is a person's own typing. Read by the balance rule (R509): a
    /// door this daemon has been told cannot pay is not sent a turn UNBIDDEN, and a person's own
    /// prompt is the one call that can prove a top-up - it is their act, not the daemon's.
    pub(crate) fn a_person_opened_this_turn(&self) -> bool {
        self.state.load(Ordering::Relaxed) == A_PERSON
    }

    /// The line that opened this turn is a person's own typing - at one of their heads, or on
    /// their own command line - so somebody is waiting on the answer even with no head attached to
    /// this session. A seat's line never comes here: see [`a_persons_head`].
    pub(crate) fn a_person_spoke(&self) {
        self.state.store(A_PERSON, Ordering::Relaxed);
    }

    /// A side call is about to run: from here until the guard drops, no request claims
    /// `interactive`.
    pub(crate) fn a_side_call(&self) -> SideCall {
        SideCall {
            state: self.state.clone(),
            was: self.state.swap(A_SIDE_CALL, Ordering::Relaxed),
        }
    }
}

/// The state a side call borrowed; dropped after it, the turn's own claim is in force again.
pub(crate) struct SideCall {
    state: Arc<AtomicU8>,
    was: u8,
}

impl Drop for SideCall {
    fn drop(&mut self) {
        self.state.store(self.was, Ordering::Relaxed);
    }
}

/// The class one request claims, from the facts the daemon holds. In order:
///
/// - the operator's word, which is not an inference about who is watching and therefore outranks
///   every fact below it - even a side call, because `/priority interactive` is the operator
///   saying this session's requests are the ones to run first;
/// - a side call inside the turn, which is nobody's wait whatever the room looks like;
/// - a turn a person opened from their own line, which is theirs whether or not a window is open;
/// - a head that says a person is looking at it, or said so within [`ATTENDED_GRACE`];
/// - and otherwise the batch queue, which is what a headless child's turn has always taken.
fn read(heads: &[HeadWord], state: u8, set: PrioritySet, now_ms: u64) -> Priority {
    match set {
        PrioritySet::Interactive => return Priority::Interactive,
        PrioritySet::Background => return Priority::Batch,
        PrioritySet::Auto => {}
    }
    match state {
        A_SIDE_CALL => Priority::Batch,
        A_PERSON => Priority::Interactive,
        _ if heads.iter().any(|h| attended(h, now_ms)) => Priority::Interactive,
        _ => Priority::Batch,
    }
}

/// Whether one head says a person is looking at it: what it last said, or - for a head that said
/// it lost them a moment ago - the grace. A head that has never said anything is looked at while
/// it is attached: an older build, or a terminal that does not report focus, is not evidence that
/// nobody is there.
fn attended(head: &HeadWord, now_ms: u64) -> bool {
    match head.visible {
        Some(true) => true,
        Some(false) => now_ms.saturating_sub(head.seen_ms) <= ATTENDED_GRACE.as_millis() as u64,
        None => true,
    }
}

/// The head kinds a person types at: rano's terminal, and an editor's ACP client (Zed and the
/// like), which is a person typing in an editor. Every other kind is a program's - the bridge's
/// `remote` seat and the TUI's own one-shot commands, `flowy` - and a program's line is not a
/// person waiting, whoever hands it the keyboard.
///
/// The LIST lives in `letibot_sessionlog::stop::a_persons_head`, because the door that decides a
/// stop's cause reads it too (R535): one list, so what a person's head is cannot be one thing here
/// and another where a stop is recorded.
pub(crate) fn a_persons_head(kind: &str) -> bool {
    letibot_sessionlog::stop::a_persons_head(kind)
}

/// Whether a head of this kind means somebody is WAITING on this answer - the queue priority's
/// question, one wider than [`a_persons_head`]'s: a chat is a person reading a reply and still
/// nobody's hand on a stop. A bridge's `remote` head is a seat's program and waits for nobody, and
/// saying it is looking does not change that: scaffolding is looked at by a program.
pub(crate) fn a_waiting_head(kind: &str) -> bool {
    a_persons_head(kind) || kind.trim() == letibot_sessionlog::peer::CHAT_HEAD_KIND
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The moment the tests measure from, so a grace is arithmetic and not a sleep.
    const T: u64 = 1_700_000_000_000;
    const SEC: u64 = 1_000;

    /// A head that has never said whether anyone is looking: an older build, or a terminal with no
    /// focus reporting.
    fn never_said() -> HeadWord {
        HeadWord {
            visible: None,
            seen_ms: 0,
        }
    }

    /// A head that said a person is looking at it, at `at`.
    fn looked_at(at: u64) -> HeadWord {
        HeadWord {
            visible: Some(true),
            seen_ms: at,
        }
    }

    /// A head that said a person is NOT looking at it. `seen_ms` is the last moment anything said
    /// they WERE: the report that says they are not does not move it.
    fn hidden_since(last_seen: u64) -> HeadWord {
        HeadWord {
            visible: Some(false),
            seen_ms: last_seen,
        }
    }

    /// A head is a person at a keyboard with the conversation drawn: whoever the turn was opened
    /// for, the answer is being waited for.
    #[test]
    fn a_session_with_a_head_attached_is_interactive() {
        assert_eq!(
            read(&[never_said()], NOBODY, PrioritySet::Auto, T),
            Priority::Interactive
        );
        assert_eq!(
            read(&[never_said(), never_said()], NOBODY, PrioritySet::Auto, T),
            Priority::Interactive
        );
    }

    /// A child nobody is watching - a subagent, a queue session - is work for the fleet, and it
    /// must not take a seat an operator's turn is waiting on.
    #[test]
    fn a_headless_sessions_turn_is_batch() {
        assert_eq!(read(&[], NOBODY, PrioritySet::Auto, T), Priority::Batch);
    }

    /// A person typed the line at their terminal and then walked away from it: nobody's head is
    /// attached, and the answer is still theirs.
    #[test]
    fn a_persons_own_line_is_interactive_without_a_head() {
        assert_eq!(
            read(&[], A_PERSON, PrioritySet::Auto, T),
            Priority::Interactive
        );
    }

    /// A person's typing is a person's whether their head is a terminal or an editor's agent, and
    /// a bridged seat (`remote`) or `flowy` is a program's.
    #[test]
    fn a_persons_head_is_the_terminal_and_the_editors_agent() {
        assert!(a_persons_head("tui"));
        assert!(a_persons_head(" tui "));
        assert!(a_persons_head("acp"));
        assert!(!a_persons_head("remote"));
        assert!(!a_persons_head("flowy"));
        assert!(!a_persons_head(""));
    }

    /// A compaction summary or a fold runs inside a turn somebody is watching, and it is not what
    /// they are waiting for: `batch` wins over both other facts.
    #[test]
    fn a_side_call_inside_an_attended_turn_is_batch() {
        assert_eq!(
            read(&[never_said()], A_SIDE_CALL, PrioritySet::Auto, T),
            Priority::Batch
        );
        assert_eq!(
            read(&[], A_PERSON | A_SIDE_CALL, PrioritySet::Auto, T),
            Priority::Batch
        );
        // Including a summary of a session whose head says a person is looking right now.
        assert_eq!(
            read(&[looked_at(T)], A_SIDE_CALL, PrioritySet::Auto, T),
            Priority::Batch
        );
    }

    /// The guard gives the turn's own claim back, so the rounds after a summary are interactive
    /// again - and a side call nested in a side call does not leave `batch` behind.
    #[test]
    fn a_side_call_gives_the_turn_its_claim_back() {
        let waiting = PersonWaiting::new(Hub::new("s-sidecall"));
        let state = waiting.state.clone();
        state.store(A_PERSON, Ordering::Relaxed);
        {
            let _side = waiting.a_side_call();
            assert_eq!(state.load(Ordering::Relaxed), A_SIDE_CALL);
        }
        assert_eq!(state.load(Ordering::Relaxed), A_PERSON);
        waiting.a_turn_begins();
        assert_eq!(state.load(Ordering::Relaxed), NOBODY);
    }

    /// A seat's head is a program watching, not a person waiting; a person's head is.
    #[test]
    fn a_bridges_head_does_not_wait_and_a_persons_head_does() {
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-heads"));
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let bridge = waiting.hub.attach("remote", "cc@seat", Caps::default(), 0);
        assert_eq!(waiting.reading().read(), Priority::Batch);
        // And saying it is being looked at does not make a seat's head a person: the kind is the
        // gate, not the word.
        waiting.hub.set_head_visible(&bridge.head_id, true);
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let _tui = waiting.hub.attach("tui", "dead@lab2x1", Caps::default(), 0);
        assert_eq!(waiting.reading().read(), Priority::Interactive);
        let other = PersonWaiting::new(Hub::new("s-heads-acp"));
        let _acp = other.hub.attach("acp", "zed", Caps::default(), 0);
        assert_eq!(other.reading().read(), Priority::Interactive);
    }

    /// The head API holds a `chat` head for a whole completion, so a chat turn is waited on and
    /// must not queue behind a batch. A chat that has never said anything is read as looked at,
    /// which is what an older LibreChat gets.
    #[test]
    fn a_chat_head_waits_for_the_answer() {
        use letibot_sessionlog::peer::CHAT_HEAD_KIND;
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-chat"));
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let _chat = waiting
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:work", Caps::default(), 0);
        assert_eq!(
            waiting.reading().read(),
            Priority::Interactive,
            "a person reading an answer in a chat window is waiting on it"
        );
        // The two lists are not the same list, and this is the only place that widens it.
        assert!(a_waiting_head(CHAT_HEAD_KIND));
        assert!(
            !a_persons_head(CHAT_HEAD_KIND),
            "a chat head is not a person's keyboard: the stop list is untouched"
        );
        assert!(
            !a_waiting_head("remote"),
            "a seat's head still waits for nobody"
        );
    }

    /// The fact R723 is for: a head that says nobody is looking, and has said nothing else for
    /// longer than the grace, is not somebody waiting. This is a background tab, and its turn is
    /// work for the fleet.
    #[test]
    fn a_head_that_says_nobody_is_looking_is_batch() {
        assert_eq!(
            read(&[hidden_since(T - 300 * SEC)], NOBODY, PrioritySet::Auto, T),
            Priority::Batch,
            "five minutes since the last sign of a person is past the grace"
        );
        // And one head's word says nothing about another's: a silent head is still read as looked
        // at while attached, which is the rule every build before protocol 95 ran by.
        assert_eq!(
            read(
                &[never_said(), hidden_since(T)],
                NOBODY,
                PrioritySet::Auto,
                T
            ),
            Priority::Interactive,
            "a head that never said anything keeps the old rule beside a hidden one"
        );
    }

    /// The other half: a head that says a person is looking is the front queue, and one hidden
    /// head does not cancel a focused one.
    #[test]
    fn a_head_that_says_a_person_is_looking_is_interactive() {
        assert_eq!(
            read(&[looked_at(T)], NOBODY, PrioritySet::Auto, T),
            Priority::Interactive
        );
        assert_eq!(
            read(
                &[hidden_since(T), looked_at(T)],
                NOBODY,
                PrioritySet::Auto,
                T
            ),
            Priority::Interactive,
            "any head a person is looking at is enough"
        );
    }

    /// The grace, at its edges: a person who alt-tabbed a minute ago still wants this answer, and
    /// one who has not been seen for five minutes does not. Measured from the last word that said
    /// they WERE looking, so the report of the loss does not extend it and a hidden page that
    /// pings again cannot hold the queue open.
    #[test]
    fn the_grace_runs_two_minutes_from_the_last_sign_of_a_person() {
        let hidden = [hidden_since(T)];
        assert_eq!(
            read(&hidden, NOBODY, PrioritySet::Auto, T + 119 * SEC),
            Priority::Interactive,
            "119 s after the last sign"
        );
        assert_eq!(
            read(&hidden, NOBODY, PrioritySet::Auto, T + 120 * SEC),
            Priority::Interactive,
            "the last second of the grace is still inside it"
        );
        assert_eq!(
            read(&hidden, NOBODY, PrioritySet::Auto, T + 121 * SEC),
            Priority::Batch,
            "and one second past it is not"
        );
    }

    /// A prompt is the other sign a person was at that window: it moves the clock even for a head
    /// that said it lost focus a moment ago, which is the hub's `note_head_spoke`.
    #[test]
    fn a_prompt_from_a_head_is_a_person_looking_at_it() {
        use letibot_sessionlog::peer::CHAT_HEAD_KIND;
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-spoke"));
        let chat = waiting
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:work", Caps::default(), 0);
        waiting.hub.set_head_visible(&chat.head_id, false);
        assert_eq!(
            waiting.reading().read(),
            Priority::Batch,
            "a page that says it is hidden is not waited on"
        );
        waiting.hub.note_head_spoke(&chat.head_id);
        assert_eq!(
            waiting.reading().read(),
            Priority::Interactive,
            "the same page typing a line is somebody waiting"
        );
    }

    /// A chat page pings its visibility on a connection of its own and the completion it is about
    /// is a DIFFERENT head: the word belongs to the identity, so the next head carries it.
    #[test]
    fn a_pings_word_outlives_the_head_that_carried_it() {
        use letibot_sessionlog::peer::CHAT_HEAD_KIND;
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-identity"));
        let ping = waiting
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:work", Caps::default(), 0);
        waiting.hub.set_head_visible(&ping.head_id, false);
        // The page's connection closes: the word it said is the session's to keep.
        waiting.hub.detach(&ping.head_id);
        // The page went away and came back as a new head, and it is still a hidden page.
        let _next = waiting
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:work", Caps::default(), 0);
        assert_eq!(
            waiting.reading().read(),
            Priority::Batch,
            "the word outlived the connection that said it"
        );
        // A DIFFERENT identity is a different window: one hidden page says nothing for another.
        let other = PersonWaiting::new(Hub::new("s-identity-2"));
        let _fresh = other
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:home", Caps::default(), 0);
        assert_eq!(other.reading().read(), Priority::Interactive);
    }

    /// `/priority background` is the operator saying this session waits its turn, and it is said
    /// precisely for the case where the daemon can see a person looking.
    #[test]
    fn the_operators_background_wins_over_a_focused_head() {
        assert_eq!(
            read(&[looked_at(T)], NOBODY, PrioritySet::Background, T),
            Priority::Batch
        );
        assert_eq!(
            read(&[never_said()], A_PERSON, PrioritySet::Background, T),
            Priority::Batch,
            "and over a turn a person opened themselves"
        );
    }

    /// `/priority interactive` is the operator saying this session goes first, and it is the whole
    /// answer: an empty room, a hidden window, and a side call inside a turn nobody opened.
    #[test]
    fn the_operators_interactive_wins_over_everything_the_daemon_can_see() {
        assert_eq!(
            read(&[], NOBODY, PrioritySet::Interactive, T),
            Priority::Interactive,
            "a headless session the operator put first"
        );
        assert_eq!(
            read(
                &[hidden_since(T - 3600 * SEC)],
                NOBODY,
                PrioritySet::Interactive,
                T
            ),
            Priority::Interactive
        );
        assert_eq!(
            read(&[looked_at(T)], A_SIDE_CALL, PrioritySet::Interactive, T),
            Priority::Interactive,
            "even a summary of a session the operator said goes first"
        );
    }

    /// The three words the verb and the row speak, and the refusal of anything else: a stored typo
    /// would be a rule nobody meant.
    #[test]
    fn the_operators_word_reads_back_as_it_is_written() {
        for set in [
            PrioritySet::Auto,
            PrioritySet::Interactive,
            PrioritySet::Background,
        ] {
            assert_eq!(PrioritySet::of_word(set.word()), Some(set));
            assert_eq!(PrioritySet::of(set.code()), set);
        }
        assert_eq!(
            PrioritySet::of_word("  Interactive "),
            Some(PrioritySet::Interactive)
        );
        assert_eq!(PrioritySet::of_word("front"), None);
        assert_eq!(PrioritySet::of_word(""), None);
        // An unset row is `auto`: the rule, not a setting.
        assert_eq!(PrioritySet::of(9), PrioritySet::Auto);
    }

    /// The override is live in a door built before it was spoken: the row is the record and the
    /// atomic is what the next request reads.
    #[test]
    fn a_door_built_before_the_verb_sees_it() {
        let waiting = PersonWaiting::new(Hub::new("s-override"));
        let door = waiting.reading();
        assert_eq!(door.read(), Priority::Batch);
        waiting.set_priority(PrioritySet::Interactive);
        assert_eq!(door.read(), Priority::Interactive);
        assert_eq!(waiting.priority(), PrioritySet::Interactive);
        assert_eq!(waiting.effective(), Priority::Interactive);
        waiting.set_priority(PrioritySet::Auto);
        assert_eq!(door.read(), Priority::Batch);
    }
}
