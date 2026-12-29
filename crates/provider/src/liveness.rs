//! Which doors put a byte on the wire while they still have no answer.
//!
//! A door that streams its own progress - llama.cpp's `prompt_progress`, a queue comment - talks
//! while it works. On such a door a connection from which no byte at all arrives for tens of
//! seconds says something: it died without closing, and no reset will ever arrive to say so. A
//! door that never speaks before its answer is only ever silent, so its silence proves nothing and
//! must not cut it - that is the long prefill the tree waits out on purpose.
//!
//! Filed by authority (`host:port`) for the whole process: it is a fact about the server listening
//! on that port, learned from one answer that streamed, and the next round - or the next session -
//! has no reason to be deaf to it.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

fn speaking() -> &'static Mutex<HashSet<String>> {
    static SPEAKING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SPEAKING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// The door put a byte on the stream while it had no answer yet: a progress frame, or a comment
/// its queue wrote. From now on its silence is read as a fact about the connection.
pub fn heard_while_working(door: &str) {
    if door.is_empty() {
        return;
    }
    speaking()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(door.to_string());
}

/// Whether this door has ever been heard doing that.
pub fn speaks_while_working(door: &str) -> bool {
    !door.is_empty()
        && speaking()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(door)
}
