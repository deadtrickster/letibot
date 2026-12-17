//! Prefill progress for a provider on this box (`hosting = "self"`). Three doors answer it, and
//! which one a door uses is decided once for the door and remembered: the stream's own
//! `return_progress` chunks (llama.cpp's chat-completions, the preferred one - nothing is polled),
//! `GET /slots` (llama.cpp's per-slot counters), or sushi's `GET /metrics.json`. Each reading goes
//! out as the `PromptProgress` the local llama path sends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::{PromptProgress, SessionEvent};

/// One reading of a server's prefill: how much of the prompt is processed, how long the prompt is,
/// and how much of it came from the cache.
pub(crate) type Reading = (u64, u64, u64);

/// How a door publishes its prefill, as the daemon remembers it for the door's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// `prompt_progress` chunks on the round's own stream. Nothing is polled and no thread runs:
    /// the door was asked for the field when the request was built.
    Stream,
    /// Undecided: the first watch for this door asks the endpoints which of them answers, once.
    Probe,
    /// sushi's prefill gauges: `GET /metrics.json`.
    Metrics,
    /// llama.cpp's Prometheus metrics: `GET /metrics` (`requests_processing`, `requests_deferred`).
    Prometheus,
    /// llama.cpp's own per-slot counters: `GET /slots`.
    Slots,
    /// The door answers none of them and its stream said nothing: never asked again.
    Nothing,
}

/// The decision, per door. A door is `HOST:PORT`, so every session on one server shares it: a
/// daemon that opens fifty sessions against one llama.cpp asks its `/slots` once.
fn decided() -> &'static Mutex<BTreeMap<String, Plan>> {
    static DECIDED: OnceLock<Mutex<BTreeMap<String, Plan>>> = OnceLock::new();
    DECIDED.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn remember(door: &str, plan: Plan) {
    if let Ok(mut d) = decided().lock() {
        d.insert(door.to_string(), plan);
    }
}

/// The queue endpoint for a door whose progress is on its stream: a separate decision so the
/// stream's own plan is not overwritten, and asked once for the door's life.
fn queue_decided() -> &'static Mutex<BTreeMap<String, Plan>> {
    static QUEUE: OnceLock<Mutex<BTreeMap<String, Plan>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn queue_plan_of(door: &str, ep: &letibot_http::Endpoint) -> Plan {
    let Ok(mut d) = queue_decided().lock() else {
        return probe_queue(ep).0;
    };
    if let Some(plan) = d.get(door) {
        return *plan;
    }
    let (plan, _) = probe_queue(ep);
    d.insert(door.to_string(), plan);
    plan
}

/// The door's plan, deciding the undecided case from what the backend did with the request: a
/// backend that asked for `return_progress` starts on its stream, and everything else is probed.
fn plan_of(door: &str, on_the_stream: bool) -> Plan {
    let start = if on_the_stream {
        Plan::Stream
    } else {
        Plan::Probe
    };
    let Ok(mut d) = decided().lock() else {
        return start;
    };
    *d.entry(door.to_string()).or_insert(start)
}

/// A round whose stream carried text and no progress has taken the door off `Stream`: llama.cpp
/// before `return_progress`, or a door that is no llama.cpp. The next round asks the endpoints.
fn demote(door: &str) {
    if let Ok(mut d) = decided().lock()
        && d.get(door) == Some(&Plan::Stream)
    {
        d.insert(door.to_string(), Plan::Probe);
    }
}

/// llama.cpp's `/metrics` gauges: `(requests_processing, requests_deferred)`. Prometheus text in
/// the server's own spelling, or the same two names in a JSON body.
pub(crate) fn llama_metrics(text: &str) -> Option<(u64, u64)> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        let g = v.get("gauges").unwrap_or(&v);
        let n = |k: &str| {
            g.get(k)
                .and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64)))
        };
        let processing = n("requests_processing");
        let deferred = n("requests_deferred");
        if processing.is_some() || deferred.is_some() {
            return Some((processing.unwrap_or(0), deferred.unwrap_or(0)));
        }
        return None;
    }
    let (mut processing, mut deferred) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let name = name.split('{').next().unwrap_or("");
        let Some(value) = parts.next().and_then(|v| v.parse::<f64>().ok()) else {
            continue;
        };
        let value = value as u64;
        match name {
            "llamacpp:requests_processing" => processing = Some(value),
            "llamacpp:requests_deferred" => deferred = Some(value),
            _ => {}
        }
    }
    (processing.is_some() || deferred.is_some())
        .then_some((processing.unwrap_or(0), deferred.unwrap_or(0)))
}

/// How many requests are ahead of ours: processing slots plus the deferred line, less our own
/// place when it is in that line.
fn queued_from_metrics(processing: u64, deferred: u64) -> Option<u64> {
    if processing == 0 && deferred == 0 {
        return None;
    }
    let ahead = if deferred > 0 {
        processing + deferred - 1
    } else {
        processing
    };
    Some(ahead.max(1))
}

/// Every slot busy with a request of its own: the door has no free slot for this round.
fn slot_queue(slots: &serde_json::Value) -> Option<u64> {
    let arr = slots.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let busy = arr
        .iter()
        .filter(|s| s.get("is_processing").and_then(|v| v.as_bool()) == Some(true))
        .count();
    (busy == arr.len()).then_some(busy as u64)
}

/// A reading of sushi's `/metrics.json` gauges, or `None` when nothing is prefilling.
pub(crate) fn reading(metrics: &serde_json::Value) -> Option<(u64, u64)> {
    let g = metrics.get("gauges")?;
    let n = |k: &str| g.get(k).and_then(|v| v.as_u64());
    if n("requests_prefilling")? == 0 {
        return None;
    }
    let total = n("prefill_tokens_expected")?;
    (total > 0).then(|| (n("prefill_tokens_live").unwrap_or(0).min(total), total))
}

/// A reading of the same gauges for the wait BEFORE a prefill: how many requests the door is holding
/// for a slot. This is the stage `reading` cannot see - nothing is prefilling, so there is no bar -
/// and the one the operator's own server makes them sit through: a door with one slot answered a
/// second request 132 s later with nothing on the screen but the wait row, which reads as a hang.
/// `None` only when the door says no gauge at all; a `0` is the door saying its queue is empty, and
/// that is what takes the row's clause down.
pub(crate) fn waiting(metrics: &serde_json::Value) -> Option<u64> {
    metrics
        .get("gauges")?
        .get("requests_waiting")
        .and_then(|v| v.as_u64())
}

/// A reading of llama.cpp's `/slots`: the slot still PREFILLING, since a generating one is at 100%
/// and is the round's own answer. Nothing ties a request to a slot from here, so it is the door's
/// first slot working through a prompt (`processed < total`).
pub(crate) fn slot_reading(slots: &serde_json::Value) -> Option<Reading> {
    let n = |s: &serde_json::Value, k: &str| s.get(k).and_then(|v| v.as_u64());
    slots.as_array()?.iter().find_map(|slot| {
        if slot.get("is_processing").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let total = n(slot, "n_prompt_tokens")?;
        let processed = n(slot, "n_prompt_tokens_processed")?;
        (total > 0 && processed < total).then(|| {
            (
                processed,
                total,
                n(slot, "n_prompt_tokens_cache").unwrap_or(0).min(processed),
            )
        })
    })
}

/// What the watch reads and what the round's sink writes. Three of these are the sink's alone: it
/// is the only thing that sees the stream, and what the watch must know is decided there.
pub(crate) struct Round {
    /// The round's `turn_id`, left by the sink as the round starts.
    pub turn: Arc<Mutex<Option<String>>>,
    /// Set by the sink on the first delta, and by the watch on a reading: a visible prefill is
    /// progress, not a stall.
    pub spoke: Arc<AtomicBool>,
    /// Set by the sink on the first delta: the round is answering, so the server's counters are
    /// another request's from here on.
    pub streamed: Arc<AtomicBool>,
    /// Set by the sink when the stream itself carried the progress: the door needs no endpoint, and
    /// a round that says nothing this way takes the door off `Stream`.
    pub progress: Arc<AtomicBool>,
    /// Set on ANYTHING the door has said about this round - a progress frame on its stream, a prefill
    /// reading the watch took, a queue depth. The silence watch reads this as well as `spoke`, and R451
    /// does not: a door that said "three ahead of you" has not started answering, and a prompt that is
    /// re-sent while it waits is the very thing the first-byte ladder exists to stop.
    pub said: Arc<AtomicBool>,
}

pub(crate) struct PrefillWatch {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// The door this round watched, when it has one.
    door: Option<String>,
    on_the_stream: bool,
    streamed: Arc<AtomicBool>,
    progress: Arc<AtomicBool>,
}

impl PrefillWatch {
    /// `authority` is the door's `HOST:PORT`, `None` for a session with no provider on this box.
    /// `on_the_stream` says the request asked for `return_progress`, so the stream is where the
    /// progress is and nothing must poll.
    pub(crate) fn start(
        hub: Arc<Hub>,
        authority: Option<String>,
        on_the_stream: bool,
        round: Round,
        every: Duration,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut watch = PrefillWatch {
            stop,
            handle: None,
            door: authority.clone(),
            on_the_stream,
            streamed: round.streamed.clone(),
            progress: round.progress.clone(),
        };
        let Some(door) = authority.filter(|a| !a.trim().is_empty()) else {
            return watch;
        };
        let plan = plan_of(&door, on_the_stream);
        if matches!(plan, Plan::Nothing) {
            return watch;
        }
        let Some(mut ep) = letibot_http::Endpoint::parse(&door).ok() else {
            return watch;
        };
        ep.read_timeout = Duration::from_secs(2);
        ep.connect_timeout = Duration::from_millis(500);
        let flag = watch.stop.clone();
        watch.handle = Some(std::thread::spawn(move || {
            let started = Instant::now();
            let stream_only = plan == Plan::Stream;
            // The probe is this thread's first act and happens once for the door's life. Its answer
            // IS a reading of the endpoint it settles on, so the poll it just made is not thrown
            // away and a sushi door publishes exactly what it published before.
            let (plan, seed) = if plan == Plan::Probe {
                let (decided, seed) = probe(&ep, on_the_stream);
                remember(&door, decided);
                (decided, seed)
            } else if stream_only {
                // A door whose stream carries the bar is never polled while its stream is alive:
                // it gets six of its own poll intervals of total silence before the queue is asked.
                // A door that answers on its stream has spoken long before that, and only a door
                // holding the request for a free slot - the single-slot llama-server - sends no
                // byte at all until one is free, so the depth still comes before the first token.
                // The grace is in poll intervals, so a tighter cadence does not wait seconds for
                // the first question.
                let grace = (every * 6).min(Duration::from_secs(6));
                if !silent_for(&flag, &round, grace) {
                    return;
                }
                (queue_plan_of(&door, &ep), None)
            } else {
                (plan, None)
            };
            if matches!(plan, Plan::Stream | Plan::Probe | Plan::Nothing) {
                return;
            }
            let (turn, spoke, streamed, said, progress) = (
                round.turn,
                round.spoke,
                round.streamed,
                round.said,
                round.progress,
            );
            let mut last: Option<Reading> = None;
            // The queue depth already said, so a wait of two minutes is ONE row that moves.
            let mut seen: Option<u64> = None;
            let publish = |(processed, total, cache): Reading| {
                let Some(turn_id) = turn.lock().ok().and_then(|t| t.clone()) else {
                    return;
                };
                hub.publish(SessionEvent::PromptProgress {
                    turn_id,
                    progress: PromptProgress {
                        total,
                        cache,
                        processed,
                        time_ms: started.elapsed().as_millis() as u64,
                    },
                });
            };
            if let Some(now) = seed {
                last = Some(now);
                spoke.store(true, Ordering::SeqCst);
                publish(now);
            }
            // The queue depth, said to the head that is waiting in it. Once per CHANGE, and a `0` is
            // a change: it is what takes the clause down when the door admits the request.
            let tell = {
                let hub = hub.clone();
                let door = door.clone();
                move |queued: u64| {
                    said.store(true, Ordering::SeqCst);
                    hub.publish(SessionEvent::DoorQueue {
                        host: door.clone(),
                        queued,
                    });
                }
            };
            // The local path's last frame is processed == total, which is what takes the bar down.
            let done = |last: Option<Reading>| {
                if let Some((processed, total, cache)) = last
                    && processed < total
                {
                    publish((total, total, cache));
                }
            };
            while !flag.load(Ordering::SeqCst) {
                if streamed.load(Ordering::SeqCst) {
                    if !stream_only {
                        done(last);
                    }
                    return;
                }
                if stream_only && progress.load(Ordering::SeqCst) {
                    return;
                }
                // A failure ends the watch: an endpoint that stopped answering is not polled again
                // this round, and the door keeps its plan for the next one.
                match poll(&ep, plan) {
                    Err(()) => {
                        if !stream_only {
                            done(last);
                        }
                        return;
                    }
                    Ok(Some(Pick::Reading(_))) if stream_only => {}
                    Ok(Some(Pick::Reading(now))) if last != Some(now) => {
                        last = Some(now);
                        spoke.store(true, Ordering::SeqCst);
                        publish(now);
                    }
                    Ok(Some(Pick::Reading(_))) => {}
                    // Nothing is prefilling and the door says requests are waiting for a slot: this
                    // round is one of them. Said ONCE per change - two minutes in the line is one row
                    // that moves, not a frame every poll - and the watch keeps polling, because the
                    // wait ends with a reading and the bar takes the clause's place.
                    Ok(Some(Pick::Queued(n))) if stream_only => {
                        if seen != Some(n) {
                            seen = Some(n);
                            tell(n);
                        }
                    }
                    Ok(Some(Pick::Queued(n))) if last.is_none() => {
                        if seen != Some(n) {
                            seen = Some(n);
                            tell(n);
                        }
                    }
                    // Our OWN prefill ended and the depth the door reports now is somebody else's.
                    Ok(Some(Pick::Queued(_))) => {
                        done(last);
                        return;
                    }
                    Ok(None) if last.is_some() => {
                        done(last);
                        return;
                    }
                    Ok(None) => {}
                }
                std::thread::sleep(every);
            }
            if !stream_only {
                done(last);
            }
        }));
        watch
    }

    pub(crate) fn finish(self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle {
            let _ = h.join();
        }
        // The stream was asked and answered with text only: this door does not put the progress
        // there, so the next round asks its endpoints instead - once, for the door.
        if self.on_the_stream
            && let Some(door) = &self.door
            && self.streamed.load(Ordering::SeqCst)
            && !self.progress.load(Ordering::SeqCst)
        {
            demote(door);
        }
    }
}

/// Whether the stream stayed silent for `grace`: `false` the moment a delta, a progress frame or
/// the round's end arrives first, so the wait ends as soon as the door speaks.
fn silent_for(flag: &AtomicBool, round: &Round, grace: Duration) -> bool {
    let until = Instant::now() + grace;
    loop {
        if round.streamed.load(Ordering::SeqCst)
            || round.progress.load(Ordering::SeqCst)
            || flag.load(Ordering::SeqCst)
        {
            return false;
        }
        let now = Instant::now();
        if now >= until {
            return true;
        }
        std::thread::sleep((until - now).min(Duration::from_millis(10)));
    }
}

/// What one poll of a decided door answers: its prefill's own reading, or how many requests it is
/// holding for a slot. One body carries both, so the wait before the bar is not a second request.
enum Pick {
    Reading(Reading),
    Queued(u64),
}

/// One poll of a decided endpoint, or `Err` when it stopped answering.
fn poll(ep: &letibot_http::Endpoint, plan: Plan) -> Result<Option<Pick>, ()> {
    let path = match plan {
        Plan::Metrics => "/metrics.json",
        Plan::Prometheus => "/metrics",
        Plan::Slots => "/slots",
        _ => return Err(()),
    };
    let text = fetch_text(ep, path).ok_or(())?;
    Ok(match plan {
        // The prefill first: while a prompt is working the depth the door reports is another
        // request's, and the bar is the fact this round has.
        Plan::Metrics => {
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| ())?;
            reading(&v)
                .map(|(processed, total)| Pick::Reading((processed, total, 0)))
                // A depth of nothing is no fact: it must not take the row's clause down (the bar does
                // that) and above all it must not be read as the door having said something.
                .or_else(|| waiting(&v).filter(|n| *n > 0).map(Pick::Queued))
        }
        Plan::Prometheus => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some((processed, total)) = reading(&v) {
                    return Ok(Some(Pick::Reading((processed, total, 0))));
                }
                if let Some(n) = waiting(&v).filter(|n| *n > 0) {
                    return Ok(Some(Pick::Queued(n)));
                }
            }
            llama_metrics(&text)
                .and_then(|(processing, deferred)| queued_from_metrics(processing, deferred))
                .map(Pick::Queued)
        }
        _ => {
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| ())?;
            if let Some(reading) = slot_reading(&v) {
                Some(Pick::Reading(reading))
            } else {
                slot_queue(&v).map(Pick::Queued)
            }
        }
    })
}

/// The body of a `GET` on `path`, as text.
fn fetch_text(ep: &letibot_http::Endpoint, path: &str) -> Option<String> {
    let body = letibot_http::get(ep, path).ok()?;
    body.read_to_string().ok()
}

/// Whether a body has the shape of the plan's endpoint.
fn shaped(plan: Plan, text: &str) -> bool {
    match plan {
        Plan::Slots => serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .is_some_and(|v| v.is_array()),
        Plan::Prometheus => llama_metrics(text).is_some(),
        Plan::Metrics => serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .is_some_and(|v| v.get("gauges").is_some()),
        _ => false,
    }
}

/// Which endpoint publishes this door's progress, asked once: a chat-completions door whose stream
/// said nothing is llama.cpp, so `/slots` is asked first and `/metrics.json` is not touched; anything
/// else is sushi, whose `/metrics.json` is asked first. The reading it answered with comes back too.
fn probe(ep: &letibot_http::Endpoint, on_the_stream: bool) -> (Plan, Option<Reading>) {
    let order: Vec<(&str, Plan)> = if on_the_stream {
        vec![
            ("/slots", Plan::Slots),
            ("/metrics", Plan::Prometheus),
            ("/metrics.json", Plan::Metrics),
        ]
    } else {
        vec![("/metrics.json", Plan::Metrics), ("/slots", Plan::Slots)]
    };
    for (path, plan) in order {
        let Some(text) = fetch_text(ep, path) else {
            continue;
        };
        // The SHAPE, not a reading: an idle server publishes zeros and is still the one to ask.
        if !shaped(plan, &text) {
            continue;
        }
        let seed = match plan {
            Plan::Slots => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| slot_reading(&v)),
            Plan::Metrics => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| reading(&v))
                .map(|(processed, total)| (processed, total, 0)),
            _ => None,
        };
        return (plan, seed);
    }
    (Plan::Nothing, None)
}

/// The queue endpoint for a door whose progress comes on the stream, tried once for its life.
fn probe_queue(ep: &letibot_http::Endpoint) -> (Plan, Option<Reading>) {
    for (path, plan) in [
        ("/slots", Plan::Slots),
        ("/metrics", Plan::Prometheus),
        ("/metrics.json", Plan::Metrics),
    ] {
        let Some(text) = fetch_text(ep, path) else {
            continue;
        };
        if shaped(plan, &text) {
            return (plan, None);
        }
    }
    (Plan::Nothing, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn a_reading_is_taken_only_while_a_request_prefills() {
        let at = |prefilling: u64, live: u64, expected: u64| {
            serde_json::json!({"gauges": {
                "requests_prefilling": prefilling,
                "prefill_tokens_live": live,
                "prefill_tokens_expected": expected,
            }})
        };
        assert_eq!(reading(&at(1, 50176, 104727)), Some((50176, 104727)));
        assert_eq!(reading(&at(0, 50176, 104727)), None);
        assert_eq!(reading(&at(1, 0, 0)), None);
        assert_eq!(reading(&at(1, 9, 5)), Some((5, 5)));
        assert_eq!(reading(&serde_json::json!({"counters": {}})), None);
    }

    /// `llama-server`'s own `/slots`, as the endpoint answers it: one object per slot.
    #[test]
    fn a_slot_is_read_only_while_it_prefills() {
        let slots = |processing: bool, total: u64, done: u64, cached: u64| {
            serde_json::json!([{
                "id": 0,
                "n_ctx": 4096,
                "is_processing": processing,
                "id_task": 12,
                "n_prompt_tokens": total,
                "n_prompt_tokens_processed": done,
                "n_prompt_tokens_cache": cached,
            }])
        };
        assert_eq!(
            slot_reading(&slots(true, 4000, 1024, 0)),
            Some((1024, 4000, 0))
        );
        assert_eq!(
            slot_reading(&slots(true, 4000, 1024, 900)),
            Some((1024, 4000, 900))
        );
        // A generating slot is at 100%: the wait it describes is over.
        assert_eq!(slot_reading(&slots(true, 4000, 4000, 0)), None);
        assert_eq!(slot_reading(&slots(false, 4000, 0, 0)), None);
        assert_eq!(slot_reading(&slots(true, 0, 0, 0)), None);
        assert_eq!(slot_reading(&serde_json::json!({})), None);
        // Nothing ties a request to a slot: the busy one is the one worth reading.
        let two = serde_json::json!([
            {"id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0},
            {"id": 1, "is_processing": true, "n_prompt_tokens": 900, "n_prompt_tokens_processed": 100,
             "n_prompt_tokens_cache": 0},
        ]);
        assert_eq!(slot_reading(&two), Some((100, 900, 0)));
    }

    /// A fake server answering every request with the next body, then 404, recording the paths it
    /// was asked for. The last body repeats for ever.
    fn serve(bodies: Vec<serde_json::Value>) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let asked: Arc<Mutex<Vec<String>>> = Default::default();
        let record = asked.clone();
        std::thread::spawn(move || {
            let mut bodies = bodies.into_iter();
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                let mut buf = [0u8; 2048];
                let read = c.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..read]).into_owned();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .unwrap_or("")
                    .to_string();
                record.lock().unwrap_or_else(|e| e.into_inner()).push(path);
                let reply = match bodies.next() {
                    Some(b) => {
                        let b = b.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                            b.len()
                        )
                    }
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .into()
                    }
                };
                let _ = c.write_all(reply.as_bytes());
            }
        });
        (at, asked)
    }

    fn gauges(prefilling: u64, live: u64, expected: u64) -> serde_json::Value {
        serde_json::json!({"gauges": {
            "requests_prefilling": prefilling,
            "prefill_tokens_live": live,
            "prefill_tokens_expected": expected,
        }})
    }

    /// A server whose answer depends on the path: `Some(body)` is 200 with that body, `None` is
    /// 404. It answers any number of connections so a poll loop has a fact to read every tick.
    fn serve_paths(
        reply: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let asked: Arc<Mutex<Vec<String>>> = Default::default();
        let record = asked.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                let mut buf = [0u8; 2048];
                let read = c.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..read]).into_owned();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .unwrap_or("")
                    .to_string();
                record
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(path.clone());
                let reply = match reply(&path) {
                    Some(b) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                        b.len()
                    ),
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .into()
                    }
                };
                let _ = c.write_all(reply.as_bytes());
            }
        });
        (at, asked)
    }

    /// llama-server's `/slots` with every slot busy generating, so a new request cannot start.
    fn booked_slots(n: usize) -> String {
        let slots: Vec<serde_json::Value> = (0..n)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "is_processing": true,
                    "n_prompt_tokens": 4000,
                    "n_prompt_tokens_processed": 4000,
                    "n_prompt_tokens_cache": 0,
                })
            })
            .collect();
        serde_json::Value::Array(slots).to_string()
    }

    /// llama-server's `/metrics` Prometheus gauges.
    fn prometheus_metrics(processing: u64, deferred: u64) -> String {
        format!(
            "# HELP llamacpp:requests_processing Number of requests processing\n\
             # TYPE llamacpp:requests_processing gauge\n\
             llamacpp:requests_processing {processing}\n\
             # HELP llamacpp:requests_deferred Number of requests deferred\n\
             # TYPE llamacpp:requests_deferred gauge\n\
             llamacpp:requests_deferred {deferred}\n"
        )
    }

    #[test]
    fn a_busy_llama_slot_is_queued_before_the_first_byte() {
        let slots = booked_slots(1);
        let (at, asked) = serve_paths(move |p| (p == "/slots").then(|| slots.clone()));
        let streamed = Arc::new(AtomicBool::new(false));
        let (hub, w) = watch(
            at,
            true,
            Round {
                streamed: streamed.clone(),
                ..round(false, false)
            },
        );
        // The probe and enough of the polling loop after it that the depth has been published
        // and read more than once at the same value: the wait is the loop's own requests, not
        // a wall-clock sleep that a loaded box can outlast.
        let polls = || {
            asked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|p| p.as_str() == "/slots")
                .count()
        };
        assert!(
            crate::testing::wait_until(crate::testing::PATIENCE, || polls() >= 5),
            "the watch never polled /slots: {} poll(s)",
            polls()
        );
        let depths = queue(&hub);
        w.finish();
        assert_eq!(
            depths,
            vec![1],
            "the busy slot is one request ahead, said before any token: {depths:?}"
        );
    }

    #[test]
    fn a_busy_slot_reported_by_polling_says_the_depth() {
        let slots = booked_slots(1);
        let (at, _asked) = serve_paths(move |p| (p == "/slots").then(|| slots.clone()));
        let (hub, w) = watch(at, false, round(false, false));
        std::thread::sleep(Duration::from_millis(120));
        let depths = queue(&hub);
        w.finish();
        assert_eq!(depths, vec![1], "polling /slots says the depth: {depths:?}");
    }

    #[test]
    fn llama_metrics_says_how_many_requests_are_queued() {
        let body = prometheus_metrics(1, 2);
        let (at, _asked) = serve_paths(move |p| (p == "/metrics").then(|| body.clone()));
        let streamed = Arc::new(AtomicBool::new(false));
        let (hub, w) = watch(
            at,
            true,
            Round {
                streamed: streamed.clone(),
                ..round(false, false)
            },
        );
        std::thread::sleep(Duration::from_millis(120));
        let depths = queue(&hub);
        w.finish();
        assert_eq!(
            depths,
            vec![2],
            "requests_processing 1 + requests_deferred 2 - our own = 2 ahead: {depths:?}"
        );
    }

    fn progress(hub: &Hub) -> Vec<(u64, u64)> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::PromptProgress { progress, .. } => {
                    Some((progress.processed, progress.total))
                }
                _ => None,
            })
            .collect()
    }

    /// A round's flags as the sink would leave them, with `progress` saying the stream carried it.
    fn round(streamed: bool, progress: bool) -> Round {
        let flag = |v: bool| Arc::new(AtomicBool::new(v));
        Round {
            turn: Arc::new(Mutex::new(Some("t1".to_string()))),
            spoke: flag(false),
            streamed: flag(streamed),
            progress: flag(progress),
            said: flag(false),
        }
    }

    fn watch(at: String, on_the_stream: bool, round: Round) -> (Arc<Hub>, PrefillWatch) {
        let hub = Hub::new("s-prefill");
        let w = PrefillWatch::start(
            hub.clone(),
            Some(at),
            on_the_stream,
            round,
            Duration::from_millis(10),
        );
        (hub, w)
    }

    /// The queue depths the hub was told, in order.
    fn queue(hub: &Hub) -> Vec<u64> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::DoorQueue { queued, .. } => Some(*queued),
                _ => None,
            })
            .collect()
    }

    /// The same endpoint's other fact: the request has not reached a slot, so there is no token
    /// counter to read - only the depth of the line it is standing in.
    fn queued(waiting: u64) -> serde_json::Value {
        serde_json::json!({"gauges": {
            "requests_prefilling": 0u64,
            "prefill_tokens_live": 0u64,
            "prefill_tokens_expected": 0u64,
            "requests_waiting": waiting,
            "requests_running": 2u64,
        }})
    }

    /// The depth of the line in front of us, off the same body the bar comes from. Present and zero
    /// is a fact; no gauge at all is not a zero.
    #[test]
    fn the_waiting_gauge_is_the_line_and_its_absence_is_nothing() {
        assert_eq!(
            waiting(&serde_json::json!({"gauges": {"requests_waiting": 3u64}})),
            Some(3)
        );
        assert_eq!(
            waiting(&serde_json::json!({"gauges": {"requests_waiting": 0u64}})),
            Some(0)
        );
        assert_eq!(
            waiting(&serde_json::json!({"gauges": {"requests_running": 2u64}})),
            None
        );
        assert_eq!(waiting(&serde_json::json!({})), None);
    }

    /// The door is full and says so BEFORE there is a token counter to read: the depth is said once
    /// per change, and when the door admits the prompt the bar takes the clause's place carrying the
    /// REAL counters. This is the whole of what the operator could not see for 132 s.
    #[test]
    fn a_round_waiting_for_a_slot_says_its_depth_then_the_bar() {
        let said = Arc::new(AtomicBool::new(false));
        let at = serve(vec![
            queued(3),
            queued(3),
            queued(5),
            gauges(1, 1024, 4000),
            gauges(1, 3072, 4000),
            gauges(0, 0, 0),
        ]);
        let (hub, w) = watch(
            at.0,
            false,
            Round {
                said: said.clone(),
                ..round(false, false)
            },
        );
        std::thread::sleep(Duration::from_millis(400));
        w.finish();
        assert_eq!(
            queue(&hub),
            vec![3, 5],
            "one row per CHANGE in the line, not one per poll"
        );
        assert_eq!(
            progress(&hub),
            vec![(1024, 4000), (3072, 4000), (4000, 4000)],
            "the bar is the door's counters, never its queue depth"
        );
        assert!(said.load(Ordering::SeqCst), "the stall watch is told");
    }

    /// A door that reports an empty line says nothing at all: no row, and above all no word to the
    /// stall watch - a round whose door is merely idle is the round that watch exists for.
    #[test]
    fn a_door_with_nothing_waiting_says_nothing() {
        let said = Arc::new(AtomicBool::new(false));
        let at = serve(vec![queued(0), queued(0), queued(0)]);
        let (hub, w) = watch(
            at.0,
            false,
            Round {
                said: said.clone(),
                ..round(false, false)
            },
        );
        std::thread::sleep(Duration::from_millis(120));
        w.finish();
        assert!(queue(&hub).is_empty(), "no depth, no row");
        assert!(progress(&hub).is_empty());
        assert!(
            !said.load(Ordering::SeqCst),
            "an idle door has said nothing"
        );
    }

    #[test]
    fn a_prefill_that_ends_short_of_its_total_is_said_done() {
        let at = serve(vec![
            gauges(1, 1024, 4000),
            gauges(1, 3072, 4000),
            gauges(0, 0, 0),
            gauges(1, 50, 9000),
        ]);
        let (hub, w) = watch(at.0, false, round(false, false));
        std::thread::sleep(Duration::from_millis(300));
        w.finish();
        assert_eq!(
            progress(&hub),
            vec![(1024, 4000), (3072, 4000), (4000, 4000)],
            "the last frame says done, and another request's prefill after it is not read"
        );
    }

    #[test]
    fn the_first_delta_ends_the_watch_at_its_total() {
        let streamed = Arc::new(AtomicBool::new(false));
        let flag = streamed.clone();
        let at = serve((0..100).map(|i| gauges(1, 100 + i, 4000)).collect());
        let (hub, w) = watch(
            at.0,
            false,
            Round {
                streamed: flag,
                ..round(false, false)
            },
        );
        std::thread::sleep(Duration::from_millis(60));
        streamed.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        let seen = progress(&hub);
        w.finish();
        assert_eq!(seen.last(), Some(&(4000, 4000)), "{seen:?}");
        assert_eq!(
            progress(&hub).len(),
            seen.len(),
            "nothing after the stream began"
        );
    }

    /// A door with no progress endpoint at all is asked ONCE for the daemon's life: the 404 that
    /// ended every round's watch used to be paid on every round.
    #[test]
    fn a_door_that_answers_nothing_is_asked_once() {
        let (at, asked) = serve(Vec::new());
        for _ in 0..3 {
            let (_hub, w) = watch(at.clone(), false, round(false, false));
            std::thread::sleep(Duration::from_millis(40));
            w.finish();
        }
        let paths = asked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            paths,
            vec!["/metrics.json".to_string(), "/slots".to_string()],
            "one probe, and no poll: {paths:?}"
        );
    }

    /// A door whose stream was asked and said nothing is probed for its endpoints, llama.cpp's
    /// `/slots` first: a server on this box never sees a `/metrics.json` request from us.
    #[test]
    fn a_silent_stream_falls_back_to_the_doors_own_slots() {
        let slots = serde_json::json!([{
            "id": 0,
            "is_processing": true,
            "n_prompt_tokens": 4000,
            "n_prompt_tokens_processed": 1500,
            "n_prompt_tokens_cache": 0,
        }]);
        let (at, asked) = serve(vec![slots]);
        // Round one: the stream said it would carry the progress and did not.
        let (hub, w) = watch(at.clone(), true, round(true, false));
        w.finish();
        assert!(progress(&hub).is_empty(), "nothing to poll yet");
        // Round two: the door is probed, and the poll reads the slot.
        let (hub, w) = watch(at.clone(), true, round(false, false));
        std::thread::sleep(Duration::from_millis(80));
        w.finish();
        let seen = progress(&hub);
        assert!(
            seen.contains(&(1500, 4000)),
            "the slot's counters became the bar: {seen:?}"
        );
        let paths = asked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(
            paths.iter().all(|p| p == "/slots"),
            "a llama.cpp door is never asked for /metrics.json: {paths:?}"
        );
    }

    /// The stream carries it: no thread, so nothing is asked at all.
    #[test]
    fn a_door_that_answers_on_the_stream_is_never_polled() {
        let (at, asked) = serve(Vec::new());
        let (hub, w) = watch(at.clone(), true, round(true, true));
        std::thread::sleep(Duration::from_millis(40));
        w.finish();
        assert!(progress(&hub).is_empty());
        assert!(
            asked.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "nothing was asked"
        );
    }
}
