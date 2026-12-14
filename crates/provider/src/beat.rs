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
//! knowing before reading an `Aborted` as a cancelled call (R537):
//!
//! - a request already queued at a single-slot door is SERVED and thrown away, so the next one
//!   queues behind it - a wasted prefill, never a lock;
//! - the thread and its socket live until the agent's own deadlines end them, and they are the
//!   ones the round was going to spend anyway: `timeout_recv_response` (the first byte) for the
//!   POST half, `timeout_recv_body` - a total, not per read - for the body. Both are set from the
//!   session's config where the agent is built, so an abandoned exchange ends there, not at Esc.

use letibot_backend::{BackendError, Delta, StreamFlow};

/// How long a silent wait goes before the caller is asked whether to stop.
pub(crate) const BEAT: std::time::Duration = std::time::Duration::from_millis(250);

/// Run a blocking exchange on a thread of its own and wait for it in beats, saying
/// [`Delta::Idle`] at each: a `Stop` leaves the thread to finish on its own and answers `Aborted`.
pub(crate) fn off_thread<T: Send + 'static>(
    on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BackendError> {
    let (tx, rx) = std::sync::mpsc::channel();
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
