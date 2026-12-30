//! Which doors put a byte on the wire while they still have no answer. On such a door silence means
//! the connection died; a door that never speaks is only ever silent and must not be cut. A door
//! that RESTATES a queued request's place must keep it posted. Facts are filed by `host:port`.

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
