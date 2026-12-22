//! What a model server says about its own seats, and how often it is asked.
//!
//! A self-hosted llama.cpp server with `-np N` holds N slots, and a request that arrives when all
//! of them are working does not fail — it queues inside the server, where nothing about it reaches
//! the session that sent it. Five sessions told to share a three-seat box therefore spend their
//! rounds waiting on a queue nobody can see, and a fold's prefill, which holds its seat for
//! minutes, does the same to the next round. The server itself knows the answer: `GET /slots`
//! lists every seat and which one is working. This module reads it, once per couple of seconds per
//! address, so that a check before a round costs one local request instead of a stall.
//!
//! The count is the SERVER's, not this box's. A fleet is several hosts driving one server, and a
//! counter kept here would know about one of them.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The path every llama.cpp build answers with its slots.
pub const SLOT_PATH: &str = "/slots";

/// How long a reading is believed: long enough that a session's own turns do not each spend a
/// request, short enough that a seat freed by another host is taken within a beat.
const FRESH: Duration = Duration::from_secs(2);

/// How long an unanswered question is left alone. A box with no `/slots` is not probed once per
/// round for ever; a box that comes back is noticed within this.
const STALE_QUESTION: Duration = Duration::from_secs(60);

/// What the server said about its seats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// The server lists `slots` seats and `busy` of them are working right now.
    Seats { busy: usize, slots: usize },
    /// Nothing was learned: the address is not an http URL, the server is unreachable, it answered
    /// with something other than a slot list, or it lists no slots at all. A server built with
    /// `-np 0` answers `[]` and runs every request against one shared context, which is not a
    /// statement about seats this module may act on — today's behaviour is the honest answer.
    Unknown,
}

impl Reading {
    /// Whether a round would find no seat under a limit of `limit` seats. The limit is a cap on
    /// what the SERVER has, never on what it could be made to have: three sessions on a one-slot
    /// box is one seat and a queue, so the capacity is the smaller of the two numbers. `Unknown`
    /// is never full — a question nobody answered does not stop a turn.
    pub fn full_at(self, limit: usize) -> bool {
        match self {
            Reading::Unknown => false,
            Reading::Seats { busy, slots } => busy >= limit.min(slots),
        }
    }

    /// The numbers a sentence about this reading carries: `(busy, capacity)`, with the limit
    /// already folded in. `None` when the server said nothing.
    pub fn numbers(self, limit: usize) -> Option<(usize, usize)> {
        match self {
            Reading::Unknown => None,
            Reading::Seats { busy, slots } => Some((busy, limit.min(slots))),
        }
    }
}

/// What `/slots` says, as a `Reading`. Both shapes llama.cpp has ever served are read: an object
/// with a `slots` array, and a bare array. A seat is working when `is_processing` is true, or —
/// on a build that does not carry the field — when it holds a task. Anything else is no answer.
pub fn parse(body: &str) -> Reading {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Reading::Unknown;
    };
    let list = match v.get("slots").or_else(|| v.as_array().map(|_| &v)) {
        Some(list) => list,
        None => return Reading::Unknown,
    };
    let Some(slots) = list.as_array() else {
        return Reading::Unknown;
    };
    if slots.is_empty() {
        return Reading::Unknown;
    }
    let busy = slots
        .iter()
        .filter(|s| match s.get("is_processing") {
            Some(on) => on.as_bool().unwrap_or(false),
            // An older build says only whether the slot holds a task; -1 is the idle marker.
            None => s
                .get("id_task")
                .and_then(Value::as_i64)
                .is_some_and(|t| t >= 0),
        })
        .count();
    Reading::Seats {
        busy,
        slots: slots.len(),
    }
}

/// The address to ask for a door's URL: the origin, with the door's `/v1` and anything deeper
/// dropped. Two doors naming the same server share one reading.
pub fn seats_url(url: &str) -> Option<String> {
    crate::openai::origin_of(url).map(|origin| format!("{origin}{SLOT_PATH}"))
}

/// Ask the server at `url` right now. A door that is not http, does not answer, or does not answer
/// with a slot list is `Unknown`, said as a value rather than an error: the caller is about to run
/// a round either way, and the question is not worth a failure.
pub fn probe(url: &str) -> Reading {
    let Some(at) = seats_url(url) else {
        return Reading::Unknown;
    };
    let resp = crate::agent::build(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            // This is asked in front of a round: a server too slow to say how busy it is must not
            // be able to hold the round for its own patience.
            .timeout_connect(Some(Duration::from_secs(1)))
            .timeout_global(Some(Duration::from_secs(2)))
            .build(),
    )
    .get(&at)
    .call();
    let Ok(resp) = resp else {
        return Reading::Unknown;
    };
    if !(200..300).contains(&resp.status().as_u16()) {
        return Reading::Unknown;
    }
    match resp.into_body().read_to_string() {
        Ok(text) => parse(&text),
        Err(_) => Reading::Unknown,
    }
}

/// Every address this process has asked, and when. One reading per address, not per door: the
/// server is the thing that has seats.
fn cache() -> &'static Mutex<HashMap<String, (Reading, Instant)>> {
    static CACHE: LazyLock<Mutex<HashMap<String, (Reading, Instant)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &CACHE
}

/// The addresses this process has already told someone about an unanswered question, so the
/// sentence is said once per server and not once per round.
fn said() -> &'static Mutex<HashSet<String>> {
    static SAID: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
    &SAID
}

/// What the server at `url` says about its seats, having asked at most once every [`FRESH`] — or
/// every [`STALE_QUESTION`] when the last answer was nothing. The round check goes through this so
/// that a fleet of sessions on one box spends a request per box per beat, not per turn.
pub fn seats(url: &str) -> Reading {
    let Some(at) = seats_url(url) else {
        return Reading::Unknown;
    };
    let now = Instant::now();
    let stale = {
        let held = cache().lock().unwrap_or_else(|e| e.into_inner());
        match held.get(&at) {
            Some((reading, at_last)) => match reading {
                Reading::Unknown => now.duration_since(*at_last) >= STALE_QUESTION,
                _ => now.duration_since(*at_last) >= FRESH,
            },
            None => true,
        }
    };
    if !stale {
        let held = cache().lock().unwrap_or_else(|e| e.into_inner());
        return held
            .get(&at)
            .map(|(reading, _)| *reading)
            .unwrap_or(Reading::Unknown);
    }
    let reading = probe(url);
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(at, (reading, now));
    reading
}

/// Whether this process may say the "the server says nothing" sentence for `url` — true the first
/// time it is asked and the answer was nothing, false every time after. The caller says the line
/// only when this returns true, so an unreachable server is mentioned once and not every round.
pub fn first_saying_unknown(url: &str) -> bool {
    let Some(at) = seats_url(url) else {
        return false;
    };
    let mut held = said().lock().unwrap_or_else(|e| e.into_inner());
    held.insert(at)
}

/// Forget every reading and every sentence said. A test that serves one fake server on an address,
/// changes its answer, and asks again would otherwise read the cached one.
pub fn forget() {
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    said().lock().unwrap_or_else(|e| e.into_inner()).clear();
}
