//! Prefill progress for a provider on this box (`hosting = "self"`). Three doors answer it, and
//! which one a door uses is decided once for the door and remembered: the stream's own
//! `return_progress` chunks (llama.cpp's chat-completions, the preferred one - nothing is polled),
//! `GET /slots` (llama.cpp's per-slot counters), or sushi's `GET /metrics.json`. Each reading goes
//! out as the `PromptProgress` the local llama path sends. A door that answers none of them - a
//! TensorFold route that ignores `return_progress` and serves no endpoint at all - still gets a bar:
//! the one [`super::prefill_estimate`] guesses from the prompt size and the speed this door showed.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::{PromptProgress, SessionEvent};

use super::prefill_estimate::{self, Estimate};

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

/// Sessions whose door reports the request's own place (`x-llama-queue-position`), by
/// `(session, door)`: `true` while in line. The endpoint's depth is anyone's, so it stands down.
fn placed() -> &'static Mutex<BTreeMap<(String, String), bool>> {
    static PLACED: OnceLock<Mutex<BTreeMap<(String, String), bool>>> = OnceLock::new();
    PLACED.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(crate) fn door_said_its_place(session: &str, place: &letibot_provider::queue_position::Place) {
    use letibot_provider::queue_position::Seen;
    let in_line = matches!(place.seen, Seen::Queued { .. } | Seen::Restoring { .. });
    if let Ok(mut p) = placed().lock() {
        p.insert((session.to_string(), place.host.clone()), in_line);
    }
}

pub(crate) fn door_place_over(session: &str, door: &str) {
    if let Ok(mut p) = placed().lock() {
        p.remove(&(session.to_string(), door.to_string()));
    }
}

/// `Some(in_line)` when the door reports this session's place itself.
fn place_said(session: &str, door: &str) -> Option<bool> {
    placed()
        .lock()
        .ok()?
        .get(&(session.to_string(), door.to_string()))
        .copied()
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

/// llama.cpp's `/metrics` gauges: `(requests_processing, requests_deferred)`. The one reading of
/// those two numbers lives with the seat count; this is the same call in the widths the
/// queue's own arithmetic uses.
pub(crate) fn llama_metrics(text: &str) -> Option<(u64, u64)> {
    letibot_provider::seats::parse_metrics(text)
        .map(|(processing, deferred)| (processing as u64, deferred as u64))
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
    /// Set on anything the door has said about this round - a progress frame, a prefill reading,
    /// a queue depth. The silence watch reads this as well as `spoke`; the first-byte ladder does
    /// not, since a door that says "three ahead of you" has not started answering, and re-sending
    /// while it waits is what that ladder exists to stop.
    pub said: Arc<AtomicBool>,
    /// What the session knows about the prompt this round is sending, for the bar a door that says
    /// nothing gets anyway. `Some` only on a self-hosted door: [`super::prefill_estimate`].
    pub estimate: Option<Estimate>,
}

pub(crate) struct PrefillWatch {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// The door this round watched, when it has one.
    door: Option<String>,
    on_the_stream: bool,
    streamed: Arc<AtomicBool>,
    progress: Arc<AtomicBool>,
    /// The test's end of a driven pace; `None` on the wall clock.
    driver: Option<Driver>,
}

/// What the watch reads as "now". Production is the wall clock; a test drives a clock of its own so
/// nothing this module proves is a fact about how loaded the box was.
#[derive(Clone)]
struct Clock {
    base: Instant,
    /// Milliseconds a driven clock has been advanced; `None` reads the wall clock.
    fake: Option<Arc<AtomicU64>>,
}

impl Clock {
    fn wall() -> Clock {
        Clock {
            base: Instant::now(),
            fake: None,
        }
    }

    #[cfg(test)]
    fn driven() -> Clock {
        Clock {
            base: Instant::now(),
            fake: Some(Arc::new(AtomicU64::new(0))),
        }
    }

    fn now(&self) -> Instant {
        match &self.fake {
            Some(ms) => self.base + Duration::from_millis(ms.load(Ordering::SeqCst)),
            None => Instant::now(),
        }
    }

    /// Where a round's elapsed time starts: the clock's own zero, so a driven clock reads the same
    /// whether the watch thread started before or after the test moved it on.
    fn origin(&self) -> Instant {
        self.base
    }
}

/// How a watch spends the time between two polls, and what it reads as now. Production parks the
/// thread for the interval and is released by `finish`; a driven watch waits on a beat channel the
/// test sends, so every poll happens because the test asked for it.
struct Pace {
    every: Duration,
    clock: Clock,
    /// `None` in production. A driven watch receives one `go` per poll and answers with one `done`,
    /// which is how a test knows the poll it asked for has finished.
    beat: Option<Beat>,
}

struct Beat {
    go: Receiver<()>,
    done: SyncSender<()>,
}

/// The test's end of a driven [`Pace`]; held by the watch so `finish` closes it.
#[cfg_attr(not(test), allow(dead_code))]
struct Driver {
    go: SyncSender<()>,
    done: Receiver<()>,
    clock: Clock,
}

impl Pace {
    fn wall(every: Duration) -> Pace {
        Pace {
            every,
            clock: Clock::wall(),
            beat: None,
        }
    }

    /// Before a poll: production goes straight on; a driven watch waits for the test's beat.
    /// `false` is a stop: the round is over or the beat channel is closed.
    fn before(&self, stop: &AtomicBool) -> bool {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match &self.beat {
            None => true,
            Some(b) => b.go.recv().is_ok(),
        }
    }

    /// After a poll: production waits out the interval (interruptible by `finish`); a driven watch
    /// says the poll is done and goes back to its beat. Whether the round is over is read at the
    /// top of the loop, by `before`, so a stop that lands during the wait takes the same path as
    /// one that lands anywhere else - closing a bar the first token ended included.
    fn rest(&self, stop: &AtomicBool) {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match &self.beat {
            None => std::thread::park_timeout(self.every),
            Some(b) => {
                let _ = b.done.send(());
            }
        }
    }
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
        Self::start_paced(
            hub,
            authority,
            on_the_stream,
            round,
            Pace::wall(every),
            None,
        )
    }

    /// [`PrefillWatch::start`] with a pace the caller owns: a driven pace waits for the test's beat
    /// before every poll and reads the test's clock, so nothing here is timed by the box.
    fn start_paced(
        hub: Arc<Hub>,
        authority: Option<String>,
        on_the_stream: bool,
        round: Round,
        pace: Pace,
        driver: Option<Driver>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut watch = PrefillWatch {
            stop,
            handle: None,
            door: authority.clone(),
            on_the_stream,
            streamed: round.streamed.clone(),
            progress: round.progress.clone(),
            driver,
        };
        let Some(door) = authority.filter(|a| !a.trim().is_empty()) else {
            return watch;
        };
        let plan = plan_of(&door, on_the_stream);
        // The estimated bar needs this thread even where the polling plan has settled on `Nothing`,
        // and a door that answers no progress endpoint at all is exactly the one that decides
        // `Nothing` - which is how a 140 000-token round on such a door came to have no watch, and
        // no bar, from its second round on.
        let estimating = round.estimate.is_some_and(|e| e.to_read() > 0);
        if matches!(plan, Plan::Nothing) && !estimating {
            return watch;
        }
        let Some(mut ep) = letibot_http::Endpoint::parse(&door).ok() else {
            return watch;
        };
        ep.read_timeout = Duration::from_secs(2);
        ep.connect_timeout = Duration::from_millis(500);
        let flag = watch.stop.clone();
        watch.handle = Some(std::thread::spawn(move || {
            let started = pace.clock.origin();
            let stream_only = plan == Plan::Stream;
            if stream_only {
                // A door whose stream carries the bar is never polled while its stream is alive.
                // What this thread is for is the two facts a SILENT stream can still be given: the
                // depth of the line at the door, and the bar the session draws for itself.
                silent_stream(
                    Silent {
                        hub,
                        door,
                        ep,
                        stop: flag,
                        pace,
                        queue: None,
                    },
                    round,
                    started,
                );
                return;
            }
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
            if matches!(plan, Plan::Stream | Plan::Probe) {
                return;
            }
            if plan == Plan::Nothing {
                // The door answers none of them, so there is no depth to ask for and no counter to
                // read. A session that knows the size of what it sent still gets a bar.
                if estimating {
                    silent_stream(
                        Silent {
                            hub,
                            door,
                            ep,
                            stop: flag,
                            pace,
                            queue: Some(Plan::Nothing),
                        },
                        round,
                        started,
                    );
                }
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
            // False while the round has no turn id yet: the caller must not count the reading as
            // said, or a poll that beat the turn id is never published.
            let clock = pace.clock.clone();
            let publish = |(processed, total, cache): Reading| -> bool {
                let Some(turn_id) = turn.lock().ok().and_then(|t| t.clone()) else {
                    return false;
                };
                hub.publish(SessionEvent::PromptProgress {
                    turn_id,
                    progress: PromptProgress {
                        total,
                        cache,
                        processed,
                        time_ms: clock.now().saturating_duration_since(started).as_millis() as u64,
                        estimated: false,
                    },
                });
                true
            };
            if let Some(now) = seed {
                spoke.store(true, Ordering::SeqCst);
                if publish(now) {
                    last = Some(now);
                }
            }
            // The queue depth, said to the head that is waiting in it. Once per CHANGE, and a `0` is
            // a change: it is what takes the clause down when the door admits the request.
            let tell = {
                let hub = hub.clone();
                let door = door.clone();
                move |queued: u64| {
                    if place_said(&hub.session_id(), &door).is_some() {
                        return;
                    }
                    said.store(true, Ordering::SeqCst);
                    hub.publish(SessionEvent::DoorQueue {
                        host: door.clone(),
                        queued,
                        place: None,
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
                if !pace.before(&flag) {
                    break;
                }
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
                        spoke.store(true, Ordering::SeqCst);
                        if publish(now) {
                            last = Some(now);
                        }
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
                pace.rest(&flag);
            }
            if !stream_only {
                done(last);
            }
        }));
        watch
    }

    pub(crate) fn finish(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Closing the beat channel wakes a driven watch now, without the poll this round would
        // otherwise have waited for.
        self.driver.take();
        if let Some(h) = self.handle {
            h.thread().unpark();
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

    /// A watch whose polls and clock the test drives: each `beat` runs one poll to its end, so what
    /// the watch publishes is the same fact at any load. Only this module's tests build one.
    #[cfg(test)]
    fn start_driven(
        hub: Arc<Hub>,
        authority: Option<String>,
        on_the_stream: bool,
        round: Round,
        every: Duration,
    ) -> Self {
        let (go, go_rx) = std::sync::mpsc::sync_channel(0);
        let (done_tx, done) = std::sync::mpsc::sync_channel(1);
        let clock = Clock::driven();
        let pace = Pace {
            every,
            clock: clock.clone(),
            beat: Some(Beat {
                go: go_rx,
                done: done_tx,
            }),
        };
        Self::start_paced(
            hub,
            authority,
            on_the_stream,
            round,
            pace,
            Some(Driver { go, done, clock }),
        )
    }

    /// Run one poll to its end and wait for it. `false` when the watch has ended.
    #[cfg(test)]
    fn beat(&self) -> bool {
        let Some(driver) = &self.driver else {
            return false;
        };
        if driver.go.send(()).is_err() {
            return false;
        }
        driver.done.recv().is_ok()
    }

    /// Move a driven watch's clock on by `ms`.
    #[cfg(test)]
    fn advance(&self, ms: u64) {
        let Some(offset) = self.driver.as_ref().and_then(|d| d.clock.fake.as_ref()) else {
            panic!("a wall-clock watch cannot be advanced");
        };
        offset.fetch_add(ms, Ordering::SeqCst);
    }
}

/// One estimated frame a second: the bar moves at the door's speed and a head redraws the same
/// number in between, so anything finer is a frame nobody sees.
const ESTIMATE_TICK: Duration = Duration::from_secs(1);

/// Whether the door has put a REAL prefill on the wire for this round: a frame of its own, a
/// reading the watch took off an endpoint, or the first token. A queue depth is NOT one - a door
/// holding a prompt has not begun to read it - and neither is silence.
fn measured(round: &Round) -> bool {
    round.progress.load(Ordering::SeqCst)
        || round.spoke.load(Ordering::SeqCst)
        || round.streamed.load(Ordering::SeqCst)
}

/// Publish one frame under the round's own id, if the round has one yet.
fn publish(hub: &Hub, round: &Round, progress: PromptProgress) {
    let Some(turn_id) = round.turn.lock().ok().and_then(|t| t.clone()) else {
        return;
    };
    hub.publish(SessionEvent::PromptProgress { turn_id, progress });
}

/// What the silent-door thread needs that the round does not carry.
struct Silent {
    hub: Arc<Hub>,
    door: String,
    ep: letibot_http::Endpoint,
    stop: Arc<AtomicBool>,
    pace: Pace,
    /// Where the depth of the line is asked. `None` asks the door at the grace below; a door the
    /// caller has just watched answer nothing is `Some(Plan::Nothing)`, and is not asked again.
    queue: Option<Plan>,
}

/// A round whose stream has said nothing about its own prefill, which the operator reads as a
/// hang: a door that ignores `return_progress` and has no progress endpoint gives neither a bar
/// nor a queue depth.
///
/// Two things come out of that silence, in this order:
///
/// * the depth of the line at the door, after six of the door's own poll intervals. A door
///   holding the request for a free slot sends no byte until one is free, and "three ahead of
///   you" beats any guess at speed, so the bar stays down while the door says there is a line;
/// * the estimated bar, from [`prefill_estimate::ESTIMATE_AFTER`] of silence, once a second, until
///   the door speaks - a measured frame always takes over.
///
/// The first token closes the bar at `processed == total` and ends the thread; the head takes the
/// row down on the delta itself, whatever this last frame says.
fn silent_stream(s: Silent, round: Round, started: Instant) {
    let Silent {
        hub,
        door,
        ep,
        stop: flag,
        pace,
        mut queue,
    } = s;
    let every = pace.every;
    let elapsed = || pace.clock.now().saturating_duration_since(started);
    let estimate = round.estimate.filter(|e| e.to_read() > 0);
    if estimate.is_none() && queue == Some(Plan::Nothing) {
        return;
    }
    let rate = prefill_estimate::rate_of(&door);
    // The grace the watch kept before, unchanged: six of the door's own poll intervals. The estimate
    // does NOT push it out - a door holding every slot must still be asked on the cadence this watch
    // was tuned to, and the guess has its own, shorter, gate below.
    let grace = (every * 6).min(Duration::from_secs(6));
    let mut next = started + prefill_estimate::ESTIMATE_AFTER;
    let mut seen: Option<u64> = None;
    let mut queued = false;
    // Whether a guessed frame reached the head. The frame that ends the bar is only for a bar that
    // was drawn: a round whose door answered inside the gate must not have an estimated 100% frame
    // land beside its own, and a door measured by this watch never saw one at all.
    let mut published = false;
    loop {
        if !pace.before(&flag) {
            close_a_drawn_bar(&hub, &round, estimate, published, elapsed());
            return;
        }
        // The first token closes the bar, and it is checked BEFORE the round-over flag: a round that
        // ends between two ticks must still leave `processed == total` as the last frame the head
        // read, rather than a guess stranded at forty per cent while the answer streams.
        if round.streamed.load(Ordering::SeqCst) {
            close_a_drawn_bar(&hub, &round, estimate, published, elapsed());
            return;
        }
        if round.progress.load(Ordering::SeqCst) || flag.load(Ordering::SeqCst) {
            return;
        }
        if queue.is_none() && elapsed() >= grace {
            queue = Some(queue_plan_of(&door, &ep));
            if estimate.is_none() && queue == Some(Plan::Nothing) {
                return;
            }
        }
        if let Some(p) = queue.filter(|p| *p != Plan::Nothing) {
            match poll(&ep, p) {
                // An endpoint that stopped answering is not asked again this round - the bar it
                // would have read is gone, so the guess is what is left.
                Err(()) => queue = Some(Plan::Nothing),
                // A READING from an endpoint is not this round's: nothing ties a request to a slot
                // on a stream door, and its own stream is the source of truth. Said here, the depth
                // the door reports next tick is somebody else's.
                Ok(Some(Pick::Reading(_))) => queued = false,
                Ok(Some(Pick::Queued(_))) if place_said(&hub.session_id(), &door).is_some() => {}
                Ok(Some(Pick::Queued(n))) => {
                    queued = true;
                    if seen != Some(n) {
                        seen = Some(n);
                        round.said.store(true, Ordering::SeqCst);
                        hub.publish(SessionEvent::DoorQueue {
                            host: door.clone(),
                            queued: n,
                            place: None,
                        });
                    }
                }
                Ok(None) => queued = false,
            }
        }
        if pace.clock.now() >= next {
            next = pace.clock.now() + ESTIMATE_TICK;
            // No guessed bar while the door itself says the request is still in line.
            let in_line = place_said(&hub.session_id(), &door) == Some(true);
            if let Some(f) = prefill_estimate::frame(
                estimate,
                !measured(&round) && !queued && !in_line,
                elapsed(),
                rate,
            ) {
                published = true;
                publish(&hub, &round, f);
            }
        }
        pace.rest(&flag);
    }
}

/// Close a bar this watch has drawn at the round's first token: the last frame a head read is the
/// prompt whole, whichever way the thread leaves the loop - the token seen on a tick, or the round
/// ending while it waited.
fn close_a_drawn_bar(
    hub: &Hub,
    round: &Round,
    estimate: Option<Estimate>,
    published: bool,
    elapsed: Duration,
) {
    if round.streamed.load(Ordering::SeqCst)
        && published
        && let Some(e) = estimate
    {
        publish(hub, round, e.done(elapsed));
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
                let read = loop {
                    match c.read(&mut buf) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        r => break r.unwrap_or(0),
                    }
                };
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
                let read = loop {
                    match c.read(&mut buf) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        r => break r.unwrap_or(0),
                    }
                };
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
        // The door is asked only once the grace has passed, and then on every beat the watch is
        // given: the wait is the watch's own polls, not a wall-clock sleep the box can outlast.
        w.advance(60);
        assert!(w.beat(), "the watch never polled /slots");
        assert!(w.beat(), "the watch stopped polling a door that answers");
        let polls = || {
            asked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|p| p.as_str() == "/slots")
                .count()
        };
        assert!(polls() >= 2, "the watch polled /slots {} time(s)", polls());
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
        assert!(w.beat(), "the watch never polled the door");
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
        // The door is asked for its queue only after the grace has passed, and that poll is the
        // one that says the depth.
        w.advance(60);
        assert!(w.beat(), "the watch never polled /metrics");
        let depths = queue(&hub);
        w.finish();
        assert_eq!(
            depths,
            vec![2],
            "requests_processing 1 + requests_deferred 2 - our own = 2 ahead: {depths:?}"
        );
    }

    /// The operator's door: `return_progress` ignored, no `/slots`, no `/metrics.json`, and a round
    /// that knows how big its prompt is. The watch publishes a bar anyway - on the row's cadence, not
    /// the poll's - and closes it when the round's first token arrives.
    #[test]
    fn a_door_that_answers_nothing_still_gets_a_bar() {
        let (at, asked) = serve_paths(|_| None::<String>);
        let round = estimated(140_000, 0);
        let streamed = round.streamed.clone();
        let (hub, w) = watch(at, true, round);
        let guesses = |hub: &Hub| -> Vec<(u64, u64, u64)> {
            hub.retained()
                .iter()
                .filter_map(|e| match &e.event {
                    SessionEvent::PromptProgress { progress, .. } if progress.estimated => {
                        Some((progress.processed, progress.total, progress.time_ms))
                    }
                    _ => None,
                })
                .collect()
        };
        // The grace has passed and the door answers nothing, so the watch probes it once and then
        // draws the guess: the first frame is due at ESTIMATE_AFTER (1500 ms) of fake time.
        w.advance(60);
        assert!(w.beat(), "the watch never probed the door");
        w.advance(1_500);
        assert!(w.beat(), "the watch never drew its first guess");
        w.advance(1_000);
        assert!(w.beat(), "the watch never drew its second guess");
        let seen = guesses(&hub);
        assert_eq!(seen.len(), 2, "one guess a second: {seen:?}");
        assert!(
            seen.iter().all(|(_, total, _)| *total == 140_000),
            "the bar is the prompt the session is sending: {seen:?}"
        );
        assert!(
            seen[1].2 + 100 >= seen[0].2 + 1_000,
            "the guess moves once a second, not once a 10 ms tick: {seen:?}"
        );
        // The first token closes it: the last frame a head read is the prompt whole.
        streamed.store(true, Ordering::SeqCst);
        assert!(!w.beat(), "the first token ends the watch");
        assert!(
            guesses(&hub).last().is_some_and(|(p, t, _)| p == t),
            "the bar did not close on the first token: {:?}",
            guesses(&hub)
        );
        w.finish();
        // The three endpoints were asked ONCE for the door's life, not once per tick.
        let n = asked.lock().unwrap_or_else(|e| e.into_inner()).len();
        assert!(
            n <= 3,
            "a door that answers nothing is learned, not hammered: {n} asks"
        );
    }

    /// The first token and the round's end landing before the watch's next tick still close the
    /// bar: a stop that arrives while the thread waits ends it the same way a tick that sees the
    /// token does, and the last frame is the prompt whole. (The race the gate hit: the frame was
    /// lost when `finish` beat the next poll.)
    #[test]
    fn the_first_token_closes_a_drawn_bar_even_when_the_round_ends_with_it() {
        let flag = Arc::new(AtomicBool::new(false));
        let (at, _asked) = serve_paths(|_| None::<String>);
        let round = Round {
            streamed: flag.clone(),
            ..estimated(140_000, 0)
        };
        let (hub, w) = watch(at, true, round);
        // One guess, drawn by a tick the test asked for.
        w.advance(60);
        assert!(w.beat(), "the watch never probed the door");
        w.advance(1_500);
        assert!(w.beat(), "the watch never drew its first guess");
        let drawn = progress(&hub);
        assert_eq!(drawn.len(), 1, "one guess drawn: {drawn:?}");
        // The token lands and the round ends at once: no further tick is sent, so the watch learns
        // of both from the stop alone.
        flag.store(true, Ordering::SeqCst);
        w.finish();
        let seen = progress(&hub);
        assert!(
            seen.last().is_some_and(|(p, t)| p == t),
            "the bar did not close at the round's first token: {seen:?}"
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
            estimate: None,
        }
    }

    /// The same round with what the session knows about its prompt: the shape a self-hosted door
    /// is started with.
    fn estimated(total: u64, cache: u64) -> Round {
        Round {
            estimate: Some(Estimate { total, cache }),
            ..round(false, false)
        }
    }

    /// The state the estimated bar is drawn in, and the one flag that ends it: a round that knows its
    /// prompt's size but has nothing from the door. The door's own frame, a reading this watch took or
    /// the first token each count as measured, and the guess stops on any of them.
    #[test]
    fn a_round_that_knows_its_prompt_has_measured_nothing_yet() {
        let r = estimated(140_000, 102_000);
        assert_eq!(r.estimate.map(|e| e.to_read()), Some(38_000));
        assert!(
            !measured(&r),
            "the size is the session's own count, not the door's"
        );
        for flag in [&r.progress, &r.spoke, &r.streamed] {
            flag.store(true, Ordering::SeqCst);
            assert!(measured(&r), "a door that speaks ends the guess");
            flag.store(false, Ordering::SeqCst);
        }
    }

    /// A watch the test drives: its clock starts at zero and moves only where the test advances
    /// it, and every poll is one `beat` the test asked for.
    fn watch(at: String, on_the_stream: bool, round: Round) -> (Arc<Hub>, PrefillWatch) {
        let hub = Hub::new("s-prefill");
        let w = PrefillWatch::start_driven(
            hub.clone(),
            Some(at),
            on_the_stream,
            round,
            Duration::from_millis(10),
        );
        (hub, w)
    }

    /// The end of a round does not wait out the poll interval, on the polled door or the silent one.
    #[test]
    fn finishing_a_round_does_not_wait_for_the_next_poll() {
        for (on_the_stream, round) in [(false, round(false, false)), (true, estimated(9_000, 0))] {
            let (at, _asked) = serve_paths(|p| (p == "/slots").then(|| booked_slots(1)));
            let hub = Hub::new("s-prefill");
            // The poll interval is a minute: a watch that waited it out would never join here. A
            // driven watch waits on the test's beat, and `finish` closes that wait.
            let w = PrefillWatch::start_driven(
                hub,
                Some(at),
                on_the_stream,
                round,
                Duration::from_secs(60),
            );
            w.finish();
        }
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
        // One beat per reply the door gives: the probe takes the first, then each poll the next.
        for _ in 0..4 {
            assert!(w.beat(), "the watch stopped while the door was answering");
        }
        assert!(!w.beat(), "the last reading ends the watch at the total");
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
        // Two polls of a door that reports an empty line: nothing to publish on either of them,
        // and then the spent script's 404 ends the watch.
        assert!(w.beat(), "the watch never polled the door");
        assert!(w.beat(), "the watch stopped polling an idle door");
        assert!(!w.beat(), "the spent script ends the watch");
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
        assert!(w.beat(), "the watch never polled the door");
        assert!(!w.beat(), "the prefill's end closes the bar and the watch");
        w.finish();
        assert_eq!(
            progress(&hub),
            vec![(1024, 4000), (3072, 4000), (4000, 4000)],
            "the last frame says done, and another request's prefill after it is not read"
        );
    }

    /// A poll that lands before the round has its turn id is not counted as said: the same reading
    /// is published once the id is there.
    #[test]
    fn a_reading_taken_before_the_turn_id_is_published_once_it_exists() {
        let turn = Arc::new(Mutex::new(None));
        let at = serve((0..4).map(|_| gauges(1, 2048, 4000)).collect());
        let (hub, w) = watch(
            at.0,
            false,
            Round {
                turn: turn.clone(),
                ..round(false, false)
            },
        );
        // The probe's own reading beats the turn id: it is dropped, not published under a blank id.
        assert!(w.beat(), "the watch never polled the door");
        assert!(progress(&hub).is_empty(), "no turn id, nothing published");
        *turn.lock().unwrap() = Some("t1".to_string());
        // The same reading is published on the next poll, once the id is there.
        assert!(w.beat(), "the watch stopped polling the door");
        let seen = progress(&hub);
        w.finish();
        assert!(
            seen.contains(&(2048, 4000)),
            "the reading polled before the turn id was never published: {:?}",
            seen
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
        // One poll before the stream: the reading it took is the bar's first frame.
        assert!(w.beat(), "the watch never polled the door");
        assert!(
            !progress(&hub).is_empty(),
            "the watch published no reading before the stream"
        );
        streamed.store(true, Ordering::SeqCst);
        assert!(!w.beat(), "the first token ends the watch");
        let seen = progress(&hub);
        w.finish();
        assert_eq!(seen.last(), Some(&(4000, 4000)), "{seen:?}");
        assert_eq!(
            progress(&hub).len(),
            seen.len(),
            "nothing after the stream began"
        );
    }

    /// A door with no progress endpoint at all is asked once for the daemon's life, not a 404
    /// per round.
    #[test]
    fn a_door_that_answers_nothing_is_asked_once() {
        let (at, asked) = serve(Vec::new());
        for _ in 0..3 {
            let (_hub, w) = watch(at.clone(), false, round(false, false));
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
        w.finish();
        assert!(progress(&hub).is_empty());
        assert!(
            asked.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "nothing was asked"
        );
    }
}
