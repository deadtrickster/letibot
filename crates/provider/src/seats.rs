//! What a model server says about its own seats, and how often it is asked. The busy count comes
//! from `GET /metrics`, not `/slots`: a server run `--parallel 1 --parallel-max 2` opens its second
//! seat only when a request needs it, so `/slots` and `/props` `total_slots` list ONE until the box
//! is already full, and a door capped on them behaves as one seat. A server with no gauges is read
//! from `/slots` instead, with the slot list's own cap.
//!
//! The count is the server's, not this box's; [`take`] holds one seat per request this box has
//! open, so `max_concurrent` stays a promise about this box and a spawn onto a full box reaches
//! the round wait.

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

/// How often a server is asked its `/props` for `parallel_max`. It is a startup flag, and the body
/// carries the whole chat template. A server that does not publish it is remembered as not
/// publishing it for the same window, so the absence costs one request per server.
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
    /// shapes are read: an object with a `slots` array, and a bare array. A seat is working when
    /// `is_processing` is true, or when it holds a task.
    Seats { busy: usize, slots: usize },
    /// Nothing was learned: the address is not an http URL, the server is unreachable, it answered
    /// neither its gauges nor a slot list, or it lists no slots at all. A server built with `-np 0`
    /// answers `[]` and runs every request on one shared context, which is not a seat statement.
    Unknown,
}

impl Reading {
    /// How many of the door's seats are spoken for under a stated `max_concurrent` of `limit`. The
    /// gauges path takes the key as the capacity, capped by `/props` `parallel_max` when published;
    /// the slot-list path uses the list. `None` is the reading that said nothing.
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

    /// Whether a round would find no seat under `limit` seats, capped by what the machine will ever
    /// open (see [`Reading::capacity_at`]). `Unknown` is never full: a question nobody answered
    /// does not stop a turn.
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
/// `llamacpp:requests_processing` and `llamacpp:requests_deferred`. A gauge of 0 is a real zero,
/// but neither gauge present is no answer, so an unparsable body falls back to the slots.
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
/// requests coming for it are. `None` when it does not say, and for a 0, which read as a capacity
/// would park every round on the door.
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

/// Ask the server at `url` right now. The gauges first: they count the requests, where the slot
/// list counts the seats that happen to exist. A door that is not http, does not answer, or answers
/// neither is `Unknown`, a value not an error: the caller runs a round either way.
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

/// Take one of the door's seats for one whole request. `None` limit counts nothing and gates
/// nothing; with a limit, while the box already holds as many open requests as the key allows,
/// this waits for one to come back. Every request the daemon posts takes this before the wire.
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
/// believes it holds, so a test that changes a fake server's answer does not read the cached one.
/// A [`Hold`] outliving this returns a seat no longer counted, the harmless direction.
pub fn forget() {
    cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    caps().lock().unwrap_or_else(|e| e.into_inner()).clear();
    said().lock().unwrap_or_else(|e| e.into_inner()).clear();
    open().lock().unwrap_or_else(|e| e.into_inner()).clear();
}
