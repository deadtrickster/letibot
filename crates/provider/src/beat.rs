//! The beat: how a provider waits for a silent door without going deaf.
//!
//! `ureq` blocks: a plain `post.send()` sits in the socket until the door answers, and nothing in
//! this process runs in between. The engine asks its callback only at a delta
//! ([`letibot_backend::Delta::Idle`] is "may I stop?"), so a backend that never reaches one never
//! asks, and an interrupt - Esc, `/models --abort now`, a line typed mid-round - lands at the next
//! byte instead of now; minutes of it on a door holding the request for a slot. The beat is 250 ms
//! with one `Idle` each, over both halves: the POST, and a body that sent headers and is thinking.
//!
//! **What a `Stop` does NOT do is cancel the request.** The thread is left to finish and the
//! connection closes when the door next answers: ureq owns the socket and hands out no way to shut
//! it down, so an abandoned exchange cannot be recalled from here. Two consequences are worth
//! knowing before reading an `Aborted` as a cancelled call:
//!
//! - a request already queued at a single-slot door is SERVED and thrown away, so the next one
//!   queues behind it - a wasted prefill, never a lock;
//! - the thread and its socket live until the agent's own deadlines end them, and they are the
//!   ones the round was going to spend anyway: `timeout_recv_response` (the first byte, grown by
//!   the prompt's size on a door we host) for the POST half, the silence bound for the body.
//!
//! A body has two bounds and no total, since a long answer is progress: [`silent_body`] is how long
//! it may go without a byte, and [`Progress`] how long its bytes may carry nothing.

use std::time::{Duration, Instant};

use letibot_backend::{BackendError, Delta, StreamFlow};
use serde_json::Value;

use crate::clock::Clock;

/// How long a silent wait goes before the caller is asked whether to stop.
pub(crate) const BEAT: std::time::Duration = std::time::Duration::from_millis(250);

/// The answer budget: how long an open stream may go without progress. Bytes that only keep the
/// socket open - an SSE comment, a ping, a prefill counter that stands still - are not progress.
pub(crate) struct Progress {
    budget: Duration,
    at: Instant,
    /// The last prefill counter seen.
    processed: Option<u64>,
    clock: Clock,
}

impl Progress {
    pub(crate) fn new(budget: Duration, clock: Clock) -> Progress {
        Progress {
            budget,
            at: clock.start(),
            processed: None,
            clock,
        }
    }

    /// The request moved on.
    pub(crate) fn moved(&mut self) {
        let now = self.clock.now();
        self.moved_at(now);
    }

    /// The request moved on at `now`: one clock read per beat, so a thread preempted between two
    /// reads cannot turn a beat that just moved into one that made no progress.
    pub(crate) fn moved_at(&mut self, now: Instant) {
        self.at = now;
    }

    /// Take one event, once it is handled, so a slow caller is not counted as the door's silence.
    pub(crate) fn saw(&mut self, event: &Value) -> Result<(), BackendError> {
        let now = self.clock.now();
        self.saw_at(event, now)
    }

    /// [`Progress::saw`] at `now`.
    pub(crate) fn saw_at(&mut self, event: &Value, now: Instant) -> Result<(), BackendError> {
        if self.is_progress(event) {
            self.moved_at(now);
        }
        self.check_at(now)
    }

    /// Whether `event` is progress: anything but a keepalive or a prefill counter said again. An
    /// event with no words in it counts, since a server sends those while it holds a call back.
    fn is_progress(&mut self, event: &Value) -> bool {
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("ping" | "keepalive")
        ) {
            return false;
        }
        let processed = event
            .get("prompt_progress")
            .and_then(|p| p.get("processed"))
            .and_then(Value::as_u64);
        processed.is_none() || std::mem::replace(&mut self.processed, processed) != processed
    }

    /// The failure of a stream that made no progress for the budget.
    pub(crate) fn check(&self) -> Result<(), BackendError> {
        let now = self.clock.now();
        self.check_at(now)
    }

    /// [`Progress::check`] at `now`.
    pub(crate) fn check_at(&self, now: Instant) -> Result<(), BackendError> {
        if now.saturating_duration_since(self.at) < self.budget {
            return Ok(());
        }
        Err(BackendError::unreachable(
            format!(
                "mid-stream: the answer made no progress for its budget of {}s",
                self.budget.as_secs()
            ),
            Some(std::io::ErrorKind::TimedOut),
        ))
    }
}

/// The silence bound of an open stream: never past the answer budget, and that budget when there is
/// none of its own.
pub(crate) fn silence_bound(silence: Duration, answer: Duration) -> Duration {
    if silence.is_zero() {
        answer
    } else {
        silence.min(answer)
    }
}

/// A non-2xx answer's body. Bounded by its silence, since no request carries a body total, and by
/// ureq's own 10 MB.
pub(crate) fn error_text(body: ureq::Body, silence: Duration) -> String {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    match silent_body(body.into_reader(), silence)
        .take(10 * 1024 * 1024)
        .read_to_end(&mut bytes)
    {
        Ok(_) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => format!("(unreadable body: {e})"),
    }
}

/// Run a blocking exchange on a thread of its own and wait for it in beats, saying
/// [`Delta::Idle`] at each: a `Stop` leaves the thread to finish on its own and answers `Aborted`.
/// A door whose `vitals` say it is gone is given up the same way, as a lost connection.
///
/// `dead` bounds the wait for a door that is known to put bytes on the stream while it has no
/// answer yet ([`crate::liveness`]): silence past it is a connection that died without closing.
/// `None` is the old wait, bounded only by the agent's own timeouts.
pub(crate) fn off_thread<T: Send + 'static>(
    on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    mut vitals: Option<crate::vitals::Vitals>,
    dead: Option<Duration>,
    clock: Clock,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BackendError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let began = clock.now();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    loop {
        match rx.recv_timeout(BEAT) {
            Ok(v) => return Ok(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if on_delta(&Delta::Idle) == StreamFlow::Stop {
                    return Err(BackendError::Aborted);
                }
                let now = clock.now();
                if vitals.as_mut().is_some_and(|v| v.gone(now)) {
                    return Err(BackendError::unreachable(
                        "the server went away before it answered: its health check fails",
                        Some(crate::queue_position::LOST_KIND),
                    ));
                }
                // Asked after the health, which has the better story when the box itself is gone:
                // this one is for a door that answers `/health` and went silent on THIS connection.
                // The waiting thread is left as an `Aborted` leaves its own: the agent's deadlines
                // end it, and the socket closes with it.
                if let Some(after) = dead
                    && now.saturating_duration_since(began) >= after
                {
                    return Err(dead_connection(after));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(BackendError::unreachable(
                    "the request's thread ended without an answer".to_string(),
                    None,
                ));
            }
        }
    }
}

/// The ending of a connection that took the request and then said nothing at all. `is_lost` is the
/// part the harness reads, and it is what sends the turn out again on a self door.
pub(crate) fn dead_connection(after: Duration) -> BackendError {
    BackendError::unreachable(
        format!(
            "the connection went dead: the door took the request and nothing at all came back for \
             {}s",
            after.as_secs()
        ),
        Some(crate::queue_position::LOST_KIND),
    )
}

/// The body's lines, read on a thread of its own: `None` at the end. Once the receiver is gone the
/// thread stops at the next line, which drops the connection.
pub(crate) fn lines_off_thread(
    body: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<Option<std::io::Result<String>>> {
    use std::io::BufRead as _;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(body).lines() {
            let stop = line.is_err();
            if tx.send(Some(line)).is_err() || stop {
                return;
            }
        }
        let _ = tx.send(None);
    });
    rx
}

/// The body, with a bound on its SILENCE: `idle` with no byte at all fails the read as
/// `io::ErrorKind::TimedOut`. ureq's `timeout_recv_body` is the body's total and not a per-read
/// one, and it flattens its own `Error::Timeout` into `io::Error::other`, so a gap in a stream
/// needs a bound of its own and a kind a caller can read.
///
/// The blocking read cannot be interrupted and ureq hands out no way to shut the socket, so it
/// runs on a thread and giving up drops it: the body goes with the receiver, and the connection
/// closes here rather than when the door next speaks.
pub(crate) fn silent_body(
    body: impl std::io::Read + Send + 'static,
    idle: std::time::Duration,
) -> impl std::io::Read {
    silent_body_unless(body, idle, Default::default())
}

/// [`silent_body`], with the bound lifted while `lifted` is set: a request in a door's queue is owed
/// no byte, and its reader has a bound of its own for that wait.
pub(crate) fn silent_body_unless(
    body: impl std::io::Read + Send + 'static,
    idle: std::time::Duration,
    lifted: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> impl std::io::Read {
    let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<Vec<u8>>>();
    std::thread::spawn(move || {
        let mut body = body;
        let mut buf = vec![0u8; 8192];
        loop {
            match body.read(&mut buf) {
                // The body is over. Dropping the sender is what the reader reads as EOF.
                Ok(0) => return,
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
    });
    SilentBody {
        rx,
        idle,
        lifted,
        held: Vec::new(),
    }
}

/// See [`silent_body`].
struct SilentBody {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    idle: std::time::Duration,
    /// Set while no silence is a failure.
    lifted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A chunk can be longer than the caller's buffer; what one read left over.
    held: Vec<u8>,
}

impl std::io::Read for SilentBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.held.is_empty() {
            // No bound given: the reader keeps one of its own.
            let next = if self.idle.is_zero() {
                self.rx.recv().ok()
            } else {
                loop {
                    match self.rx.recv_timeout(self.idle) {
                        Ok(v) => break Some(v),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if self.lifted.load(std::sync::atomic::Ordering::SeqCst) {
                                continue;
                            }
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                format!("the stream went silent for {} ms", self.idle.as_millis()),
                            ));
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
                    }
                }
            };
            // The reader thread is gone without a verdict, and it only ever leaves there at an EOF.
            let Some(v) = next else { return Ok(0) };
            self.held = v?;
        }
        let n = buf.len().min(self.held.len());
        buf[..n].copy_from_slice(&self.held[..n]);
        self.held.drain(..n);
        Ok(n)
    }
}
