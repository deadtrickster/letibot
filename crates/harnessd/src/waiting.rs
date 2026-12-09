//! Which of the box's server queues this session's model calls join: llama-server's
//! `X-Llama-Priority` - `interactive` while a person is waiting on the answer, `batch` otherwise.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use letibot_provider::priority::{Priority, Waiting};
use letibot_sessionlog::hub::Hub;

/// Nobody has said a person is waiting: the head count decides.
const NOBODY: u8 = 0;
/// The row that opened this turn is a person's own words.
const A_PERSON: u8 = 1;
/// A side call is running inside the turn: a summary is nobody's wait, whoever is watching.
const A_SIDE_CALL: u8 = 2;

/// This session's own state, as its provider reads it at every request: the head count is the
/// hub's live fact, and the two flags are the turn's.
#[derive(Clone)]
pub(crate) struct PersonWaiting {
    hub: Arc<Hub>,
    state: Arc<AtomicU8>,
}

impl PersonWaiting {
    pub(crate) fn new(hub: Arc<Hub>) -> Self {
        PersonWaiting {
            hub,
            state: Arc::new(AtomicU8::new(NOBODY)),
        }
    }

    /// The reading a door takes: both halves are live, so a head that attached a moment ago counts
    /// and so does a line typed since the turn began.
    pub(crate) fn reading(&self) -> Waiting {
        let hub = self.hub.clone();
        let state = self.state.clone();
        Waiting::new(move || read(hub.attached_heads(), state.load(Ordering::Relaxed)))
    }

    /// A turn began: nobody has spoken yet, and whoever is watching is the hub's to say.
    pub(crate) fn a_turn_begins(&self) {
        self.state.store(NOBODY, Ordering::Relaxed);
    }

    /// The line that opened this turn is a person's own - the operator's, or a seat's - so somebody
    /// is waiting on the answer even with no head attached to this session.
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

/// The class one request claims, from the facts the daemon holds: a head attached, or a person's
/// own line opening the turn, is somebody waiting - and a side call inside that turn is not.
fn read(heads: usize, state: u8) -> Priority {
    match state {
        A_SIDE_CALL => Priority::Batch,
        A_PERSON => Priority::Interactive,
        _ if heads > 0 => Priority::Interactive,
        _ => Priority::Batch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A head is a person at a keyboard with the conversation drawn: whoever the turn was opened
    /// for, the answer is being waited for.
    #[test]
    fn a_session_with_a_head_attached_is_interactive() {
        assert_eq!(read(1, NOBODY), Priority::Interactive);
        assert_eq!(read(2, NOBODY), Priority::Interactive);
    }

    /// A child nobody is watching - a subagent, a queue session - is work for the fleet, and it
    /// must not take a seat an operator's turn is waiting on.
    #[test]
    fn a_headless_sessions_turn_is_batch() {
        assert_eq!(read(0, NOBODY), Priority::Batch);
    }

    /// A Claude Code seat has no head of this daemon's attached, and the person at it typed the
    /// line: they are waiting, so the turn is interactive.
    #[test]
    fn a_persons_own_line_is_interactive_without_a_head() {
        assert_eq!(read(0, A_PERSON), Priority::Interactive);
    }

    /// A compaction summary or a fold runs inside a turn somebody is watching, and it is not what
    /// they are waiting for: `batch` wins over both other facts.
    #[test]
    fn a_side_call_inside_an_attended_turn_is_batch() {
        assert_eq!(read(1, A_SIDE_CALL), Priority::Batch);
        assert_eq!(read(0, A_PERSON | A_SIDE_CALL), Priority::Batch);
    }

    /// The guard gives the turn's own claim back, so the rounds after a summary are interactive
    /// again - and a side call nested in a side call does not leave `batch` behind.
    #[test]
    fn a_side_call_gives_the_turn_its_claim_back() {
        let state = Arc::new(AtomicU8::new(A_PERSON));
        let waiting = PersonWaiting {
            hub: Hub::new("s-priority"),
            state: state.clone(),
        };
        {
            let _side = waiting.a_side_call();
            assert_eq!(state.load(Ordering::Relaxed), A_SIDE_CALL);
        }
        assert_eq!(state.load(Ordering::Relaxed), A_PERSON);
        waiting.a_turn_begins();
        assert_eq!(state.load(Ordering::Relaxed), NOBODY);
    }
}
