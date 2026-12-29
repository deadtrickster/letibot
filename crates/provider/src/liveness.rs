//! Which doors put a byte on the wire while they still have no answer, and which of them keep a
//! queued request posted.
//!
//! A door that streams its own progress - llama.cpp's `prompt_progress`, a queue comment - talks
//! while it works. On such a door a connection from which no byte at all arrives for tens of
//! seconds says something: it died without closing, and no reset will ever arrive to say so. A door
//! that never speaks before its answer is only ever silent, so its silence proves nothing and must
//! not cut it - that is the long prefill the tree waits out on purpose.
//!
//! A queued request is where a door's silence is expected, so it takes the sharper fact: a door
//! that RESTATES a queued request's place (`: queued 3/7` said again, well inside a second) has
//! promised to keep its queued streams posted, and a queued stream that then goes dead silent has
//! lost its connection. A door that states its place once and waits quietly is not bound by that:
//! a door that is gone is told by its health, not by its queue.
//!
//! Filed by authority (`host:port`) for the whole process: it is a fact about the server listening
//! on that port, learned from one answer that streamed, and the next round - or the next session -
//! has no reason to be deaf to it.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

#[derive(Default)]
struct Facts {
    /// Doors heard putting a byte on the stream with no answer yet.
    speaking: HashSet<String>,
    /// Doors heard restating where a queued request stands.
    restating: HashSet<String>,
}

fn facts() -> &'static Mutex<Facts> {
    static FACTS: OnceLock<Mutex<Facts>> = OnceLock::new();
    FACTS.get_or_init(|| Mutex::new(Facts::default()))
}

fn note(which: &mut HashSet<String>, door: &str) {
    if !door.is_empty() {
        which.insert(door.to_string());
    }
}

fn heard(which: &HashSet<String>, door: &str) -> bool {
    !door.is_empty() && which.contains(door)
}

/// The door put a byte on the stream while it had no answer yet: a progress frame, or a comment
/// its queue wrote. From now on its silence is read as a fact about the connection.
pub fn heard_while_working(door: &str) {
    let mut facts = facts().lock().unwrap_or_else(|e| e.into_inner());
    note(&mut facts.speaking, door);
}

/// Whether this door has ever been heard doing that.
pub fn speaks_while_working(door: &str) -> bool {
    let facts = facts().lock().unwrap_or_else(|e| e.into_inner());
    heard(&facts.speaking, door)
}

/// The door said where a queued request stands a second time. It keeps its queued streams posted,
/// so from now on a queued stream of this door's that stops receiving bytes has lost its
/// connection rather than waited.
pub fn heard_restating_its_place(door: &str) {
    let mut facts = facts().lock().unwrap_or_else(|e| e.into_inner());
    note(&mut facts.restating, door);
}

/// Whether this door has ever been heard doing that.
pub fn restates_its_place(door: &str) -> bool {
    let facts = facts().lock().unwrap_or_else(|e| e.into_inner());
    heard(&facts.restating, door)
}
