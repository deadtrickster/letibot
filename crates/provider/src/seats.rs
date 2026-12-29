//! What a model server says about its own seats, and how often it is asked.
//!
//! A self-hosted llama.cpp server holds a few seats, and a request that arrives when all of them
//! are working does not fail — it queues inside the server, where nothing about it reaches the
//! session that sent it. Five sessions told to share a three-seat box therefore spend their rounds
//! waiting on a queue nobody can see, and a fold's prefill, which holds its seat for minutes, does
//! the same to the next round. The server itself knows the answer, and this module reads it once per
//! couple of seconds per address, so that a check before a round costs one local request instead of
//! a stall.
//!
//! The busy count comes from `GET /metrics`, not from the slot list. A server run
//! `--parallel 1 --parallel-max 2` opens its second seat when a request arrives for it, so `/slots`
//! and `/props` `total_slots` list ONE until the box is already full: they say what exists now and
//! never the maximum, and a door capped on them behaves as one seat while its operator asked for
//! two. `llamacpp:requests_processing` counts what the server is serving and
//! `llamacpp:requests_deferred` the line behind it; those two describe the queue whatever the seat
//! count is. The capacity is the operator's `max_concurrent`, capped by `/props` `parallel_max` —
//! the most seats this server will ever open — when it publishes one.
//!
//! A server that answers no `/metrics`, or answers it with something that is not gauges, is read
//! from `/slots` instead, with the slot list's own cap: there the list is the only claim the server
//! makes about how many seats it has.
//!
//! The count is the SERVER's, not this box's. A fleet is several hosts driving one server, and a
//! counter kept here would know about one of them.
//!
//! The counter is nonetheless this box's own job: [`take`] holds one seat per request the box has
//! open, from the moment the request is decided until it comes back. `max_concurrent` is a promise
//! about THIS box, the server's reading is up to [`FRESH`] stale, and the sends a check-then-send
//! race hides behind a cached reading are exactly the ones only this count can see — that is how
//! one daemon came to show `7/4 busy` on a four-seat door.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The path every llama.cpp build answers with its slots.
pub const SLOT_PATH: &str = "/slots";

/// The path a llama.cpp build answers with its Prometheus gauges.
pub const METRIC_PATH: &str = "/metrics";

/// The path every llama.cpp build answers with the properties it started with.
pub const PROPS_PATH: &str = "/props";

/// How long a reading is believed: long enough that a session's own turns do not each spend a
/// request, short enough that a seat freed by another host is taken within a beat.
const FRESH: Duration = Duration::from_secs(2);

/// How long an unanswered question is left alone. A box with no `/slots` is not probed once per
/// round for ever; a box that comes back is noticed within this.
const STALE_QUESTION: Duration = Duration::from_secs(60);

/// How often a server is asked its `/props` for `parallel_max`. It is a startup flag: it changes
/// when the server restarts, so an hour would be too long to notice and a beat is far too often to
/// ask — the body carries the whole chat template. A server that does not publish it is remembered
/// as not publishing it for the same window, so the absence costs one request per server and not
/// one per round.
const PROPS_FRESH: Duration = Duration::from_secs(60);

/// What the server said about its seats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// `GET /metrics` answered its gauges: `working` requests are being served, `queued` wait in
    /// the server's own line, and `max` is `/props` `parallel_max` — the most seats this server will
    /// ever open — when it says.
    Metrics {
        working: usize,
        queued: usize,
        max: Option<usize>,
    },
    /// No gauges to read, so the `/slots` list: `slots` seats and `busy` of them working. Both
    /// shapes llama.cpp has ever served are read: an object with a `slots` array, and a bare array.
    /// A seat is working when `is_processing` is true, or — on a build that does not carry the
    /// field — when it holds a task.
    Seats { busy: usize, slots: usize },
    /// Nothing was learned: the address is not an http URL, the server is unreachable, it answered
    /// neither its gauges nor a slot list, or it lists no slots at all. A server built with
    /// `-np 0` answers `[]` and runs every request against one shared context, which is not a
    /// statement about seats this module may act on — today's behaviour is the honest answer.
    Unknown,
}

impl Reading {
    /// How many of the door's seats are spoken for under a stated `max_concurrent` of `limit`.
    ///
    /// The gauges path takes the key as the capacity: the server creates a seat when a request needs
    /// one, so the seats it lists are not the seats it has. `/props` `parallel_max` caps it from
    /// above when the server publishes one, because past that number no seat will ever open. The
    /// slot-list path is the exception: a server with no gauges is asked how
    /// many seats it has, and the list is what it answered. `None` is the reading that said nothing.
    pub fn capacity_at(self, limit: usize) -> Option<usize> {
        match self {
            Reading::Unknown => None,
            Reading::Metrics { max, .. } => Some(max.map_or(limit, |max| limit.min(max))),
            Reading::Seats { slots, .. } => Some(limit.min(slots)),
        }
    }

    /// How many seats are taken: what the server is serving, plus what is queued behind it — a
    /// queued request holds no seat, but it is the reason the next round would get none either.
    pub fn taken(self) -> Option<usize> {
        match self {
            Reading::Unknown => None,
            Reading::Metrics {
                working, queued, ..
            } => Some(working + queued),
            Reading::Seats { busy, .. } => Some(busy),
        }
    }

    /// Whether a round would find no seat under a limit of `limit` seats. The limit is what the
    /// operator asked the machine for, capped by what the machine says it will ever open (see
    /// [`Reading::capacity_at`]). `Unknown` is never full — a question nobody answered does not
    /// stop a turn.
    pub fn full_at(self, limit: usize) -> bool {
        match (self.taken(), self.capacity_at(limit)) {
            (Some(taken), Some(capacity)) => taken >= capacity,
            _ => false,
        }
    }

    /// The numbers a sentence about this reading carries: `(taken, capacity)`, with the limit
    /// already folded in. `None` when the server said nothing.
    pub fn numbers(self, limit: usize) -> Option<(usize, usize)> {
        Some((self.taken()?, self.capacity_at(limit)?))
    }
}

/// What `/slots` says, as a `Reading`. This is the fallback: a server whose gauges answer is read
/// through [`parse_metrics`] instead, and keeps the slot list's cap precisely because the list is
/// all it said about its seats.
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

/// What `GET /metrics` says about the requests a server holds: `(working, queued)`, from
/// `llamacpp:requests_processing` and `llamacpp:requests_deferred`. Prometheus text is what a
/// llama.cpp build answers; the same two names in a JSON body are read too, which is how a proxy
/// republishes them. One gauge present is an answer with the other at none, and a gauge of 0 is a
/// real zero — but NEITHER gauge is no answer, so that an unparsable body falls back to the slots
/// rather than reading a proxy's page as an idle box.
pub fn parse_metrics(body: &str) -> Option<(usize, usize)> {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let g = v.get("gauges").unwrap_or(&v);
        let n = |k: &str| {
            g.get(k)
                .and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64)))
                .map(|x| x as usize)
        };
        let working = n("requests_processing");
        let queued = n("requests_deferred");
        return (working.is_some() || queued.is_some())
            .then_some((working.unwrap_or(0), queued.unwrap_or(0)));
    }
    let (mut working, mut queued) = (None, None);
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        // A sample carries its labels after the name: `llamacpp:requests_processing{model="m"} 1`.
        let name = name.split('{').next().unwrap_or("");
        let Some(value) = parts.next().and_then(|v| v.parse::<f64>().ok()) else {
            continue;
        };
        let value = value as usize;
        match name {
            "llamacpp:requests_processing" => working = Some(value),
            "llamacpp:requests_deferred" => queued = Some(value),
            _ => {}
        }
    }
    (working.is_some() || queued.is_some()).then_some((working.unwrap_or(0), queued.unwrap_or(0)))
}

/// What `/props` says about `parallel_max`: the most seats the server will open, whatever the
/// requests coming for it are. `None` when it does not say — every build before the fork that
/// publishes it — and for a 0, which no server runs with and which read as a capacity would park
/// every round on the door.
pub fn parse_parallel_max(body: &str) -> Option<usize> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return None;
    };
    v.get("parallel_max")
        .and_then(|n| n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)))
        .map(|n| n as usize)
        .filter(|n| *n > 0)
}

/// The address to ask on the server behind a door's URL: the origin, with the door's `/v1` and
/// anything deeper dropped. Two doors naming the same server share one reading.
fn at(url: &str, path: &str) -> Option<String> {
    crate::openai::origin_of(url).map(|origin| format!("{origin}{path}"))
}

/// The address to ask for a door's slot list.
pub fn seats_url(url: &str) -> Option<String> {
    at(url, SLOT_PATH)
}

/// The address to ask for a door's Prometheus gauges.
pub fn metrics_url(url: &str) -> Option<String> {
    at(url, METRIC_PATH)
}

/// The address to ask for a door's startup properties.
pub fn props_url(url: &str) -> Option<String> {
    at(url, PROPS_PATH)
}

/// The body of a `GET` on an absolute address, or `None` for anything that is not a 2xx body. This
/// is asked in front of a round: a server too slow to say how busy it is must not be able to hold
/// the round for its own patience, so the question is not worth a failure or a long wait.
fn ask(at: &str) -> Option<String> {
    let resp = crate::agent::build(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(1)))
            .timeout_global(Some(Duration::from_secs(2)))
            .build(),
    )
    .get(at)
    .call()
    .ok()?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return None;
    }
    resp.into_body().read_to_string().ok()
}

/// Ask the server at `url` right now. The gauges first: they count the requests, which is the fact,
/// where the slot list counts the seats that happen to exist. With no gauges to read the slot list
/// is asked, as it was before. A door that is not http, does not answer, or answers neither is
/// `Unknown`, said as a value rather than an error: the caller is about to run a round either way.
pub fn probe(url: &str) -> Reading {
    if let Some((working, queued)) = metrics_url(url)
        .and_then(|addr| ask(&addr))
        .and_then(|body| parse_metrics(&body))
    {
        return Reading::Metrics {
            working,
            queued,
            max: parallel_max(url),
        };
    }
    seats_url(url)
        .and_then(|addr| ask(&addr))
        .map_or(Reading::Unknown, |body| parse(&body))
}

/// Every address this process has asked, and when. One reading per address, not per door: the
/// server is the thing that has seats.
fn cache() -> &'static Mutex<HashMap<String, (Reading, Instant)>> {
    static CACHE: LazyLock<Mutex<HashMap<String, (Reading, Instant)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &CACHE
}

/// What one origin's `/props` said about its seats, and when it was asked. `None` is a remembered
/// answer - the server does not publish the cap - and not a question still open.
type Cap = (Option<usize>, Instant);

/// The same, for each origin's `parallel_max`.
fn caps() -> &'static Mutex<HashMap<String, Cap>> {
    static CAPS: LazyLock<Mutex<HashMap<String, Cap>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &CAPS
}

/// The addresses this process has already told someone about an unanswered question, so the
/// sentence is said once per server and not once per round.
fn said() -> &'static Mutex<HashSet<String>> {
    static SAID: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
    &SAID
}

/// `/props` `parallel_max` for the server behind `url`: the most seats it will ever open, or `None`
/// when it does not say. Asked once per origin per [`PROPS_FRESH`] — it is a startup flag, so the
/// beat that re-reads the gauges does not re-read it, and its absence is remembered as an answer.
pub fn parallel_max(url: &str) -> Option<usize> {
    let at = props_url(url)?;
    let now = Instant::now();
    if let Some((max, at_last)) = caps().lock().unwrap_or_else(|e| e.into_inner()).get(&at)
        && now.duration_since(*at_last) < PROPS_FRESH
    {
        return *max;
    }
    let max = ask(&at).and_then(|body| parse_parallel_max(&body));
    caps()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(at, (max, now));
    max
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

/// The requests this process holds open on each origin: this box's own count of what it has put
/// on a server and not taken back. The gauges are the FLEET's count and can be [`FRESH`] old;
/// this one cannot be wrong about this box, and `max_concurrent` is a promise about this box.
fn open() -> &'static Mutex<HashMap<String, usize>> {
    static OPEN: LazyLock<Mutex<HashMap<String, usize>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &OPEN
}

/// Notified when a seat comes back, so a waiting [`take`] wakes on the release rather than
/// polling for one.
fn freed() -> &'static Condvar {
    static FREED: Condvar = Condvar::new();
    &FREED
}

/// One request's seat on its door. The seat returns when the guard is dropped, however the
/// request ended — answered, refused, timed out or unwound — so a resend asks for a seat of its
/// own and a cut cannot strand one.
#[derive(Debug)]
pub struct Hold {
    at: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(n) = open()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.at)
        {
            *n = n.saturating_sub(1);
        }
        freed().notify_all();
    }
}

/// How many requests this process is holding on the server behind `url` right now. `0` for a
/// server it never posted to and for an address that is not http.
pub fn held(url: &str) -> usize {
    let Some(at) = at(url, "") else { return 0 };
    *open()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&at)
        .unwrap_or(&0)
}

/// Take one of the door's seats for one whole request. `None` limit — the door states no
/// `max_concurrent`, or its address is not http — counts nothing and gates nothing: today's
/// request. With a limit the seat is the box's own: while the box already holds as many open
/// requests as its key allows, this WAITS for one to come back. Every request the daemon posts
/// to the door — a round, a retry of one, a fold pass, a chunk summary — takes this before the
/// wire, so all of them are counted and the box can never hold more of its own requests on the
/// door than the key allows.
///
/// The wait ends by itself: every held request carries its own first-byte, stream-silence and
/// answer deadlines, so the seat comes back no later than the slowest of them. Saying so is the
/// caller's job — the session's wait line is said by `Harness::wait_for_a_seat`, which reads
/// [`held`]; a background request waiting here is a queue, not a stall.
pub fn take(url: &str, limit: Option<usize>) -> Option<Hold> {
    let limit = limit?;
    let at = at(url, "")?;
    // The most seats the server will ever open, when it says: past `parallel_max` there is no
    // seat to hold, and this box's next request would only queue inside the server — which the
    // round's own reading calls full, so the box's share is capped there too.
    let capacity = limit.min(parallel_max(url).unwrap_or(limit));
    let mut counted = open().lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let n = counted.entry(at.clone()).or_insert(0);
        if *n < capacity {
            *n += 1;
            return Some(Hold { at });
        }
        counted = freed()
            .wait_timeout(counted, Duration::from_millis(250))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Forget every reading, every `parallel_max`, every sentence said, and every seat this process
/// believes it holds. A test that serves one fake server on an address, changes its answer, and
/// asks again would otherwise read the cached one. A [`Hold`] outliving this returns a seat that
/// is no longer counted, which is the harmless direction for a mistake.
pub fn forget() {
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    caps().lock().unwrap_or_else(|e| e.into_inner()).clear();
    said().lock().unwrap_or_else(|e| e.into_inner()).clear();
    open().lock().unwrap_or_else(|e| e.into_inner()).clear();
}
