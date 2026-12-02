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
        // Nothing to do and nothing to ask: the stream carries it, or the door was asked already
        // and answered that it has none.
        if matches!(plan, Plan::Stream | Plan::Nothing) {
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
            // The probe is this thread's first act and happens once for the door's life. Its answer
            // IS a reading of the endpoint it settles on, so the poll it just made is not thrown
            // away and a sushi door publishes exactly what it published before.
            let (plan, seed) = if plan == Plan::Probe {
                let (decided, seed) = probe(&ep, on_the_stream);
                remember(&door, decided);
                (decided, seed)
            } else {
                (plan, None)
            };
            if matches!(plan, Plan::Stream | Plan::Probe | Plan::Nothing) {
                return;
            }
            let (turn, spoke, streamed) = (round.turn, round.spoke, round.streamed);
            let mut last: Option<Reading> = None;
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
                    return done(last);
                }
                // A failure ends the watch: an endpoint that stopped answering is not polled again
                // this round, and the door keeps its plan for the next one.
                let Ok(now) = poll(&ep, plan) else {
                    return done(last);
                };
                match now {
                    Some(now) if last != Some(now) => {
                        last = Some(now);
                        spoke.store(true, Ordering::SeqCst);
                        publish(now);
                    }
                    Some(_) => {}
                    None if last.is_some() => return done(last),
                    None => {}
                }
                std::thread::sleep(every);
            }
            done(last);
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

/// One poll of a decided endpoint, or `Err` when it stopped answering.
fn poll(ep: &letibot_http::Endpoint, plan: Plan) -> Result<Option<Reading>, ()> {
    let path = match plan {
        Plan::Metrics => "/metrics.json",
        Plan::Slots => "/slots",
        _ => return Err(()),
    };
    let v = answers(ep, path).ok_or(())?;
    Ok(match plan {
        Plan::Metrics => reading(&v).map(|(processed, total)| (processed, total, 0)),
        _ => slot_reading(&v),
    })
}

/// The body of a `GET` on `path`, when it is JSON at all.
fn answers(ep: &letibot_http::Endpoint, path: &str) -> Option<serde_json::Value> {
    let body = letibot_http::get(ep, path).ok()?;
    let text = body.read_to_string().ok()?;
    serde_json::from_str(&text).ok()
}

/// Which endpoint publishes this door's progress, asked once: a chat-completions door whose stream
/// said nothing is llama.cpp, so `/slots` is asked first and `/metrics.json` is not touched; anything
/// else is sushi, whose `/metrics.json` is asked first. The reading it answered with comes back too.
fn probe(ep: &letibot_http::Endpoint, on_the_stream: bool) -> (Plan, Option<Reading>) {
    let order: [(&str, Plan); 2] = if on_the_stream {
        [("/slots", Plan::Slots), ("/metrics.json", Plan::Metrics)]
    } else {
        [("/metrics.json", Plan::Metrics), ("/slots", Plan::Slots)]
    };
    for (path, plan) in order {
        let Some(v) = answers(ep, path) else { continue };
        // The SHAPE, not a reading: an idle server publishes zeros and is still the one to ask.
        let shaped = match plan {
            Plan::Slots => v.is_array(),
            _ => v.get("gauges").is_some(),
        };
        if shaped {
            let seed = match plan {
                Plan::Slots => slot_reading(&v),
                _ => reading(&v).map(|(processed, total)| (processed, total, 0)),
            };
            return (plan, seed);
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
