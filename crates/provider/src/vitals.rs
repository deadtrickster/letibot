//! Whether a server we host is still there while it says nothing. A box that lost power or a
//! network path closes no connection, so its silence reads like a long prefill; its health does not.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use crate::clock::Clock;

/// The longest a silence goes before the door's health is asked.
const EVERY: Duration = Duration::from_secs(10);

/// The gap between a failed check and the one that confirms it.
const RECHECK: Duration = Duration::from_secs(5);

pub(crate) struct Vitals {
    url: String,
    /// Zero never asks.
    every: Duration,
    check_at: Instant,
    check: Option<Receiver<bool>>,
    /// Checks failed in a row since the door last spoke.
    unwell: u32,
}

impl Vitals {
    /// Watch `url` through silences of up to `silence`, the deadline they would otherwise run to.
    /// On a driven clock (a test's) the health is never asked: the probe's own cadence is the wall
    /// clock's, and a verdict must not turn on how fast a loaded box answered it.
    pub(crate) fn new(url: &str, silence: Duration, clock: Clock) -> Vitals {
        let every = if clock.is_driven() {
            Duration::ZERO
        } else {
            (silence / 4).min(EVERY)
        };
        Vitals {
            url: url.to_string(),
            every,
            check_at: Instant::now() + every,
            check: None,
            unwell: 0,
        }
    }

    /// The door spoke, so it is there.
    pub(crate) fn heard(&mut self) {
        self.check_at = Instant::now() + self.every;
        self.check = None;
        self.unwell = 0;
    }

    /// Whether the door is gone: two checks failed in a row. Never blocks, a check runs on a thread
    /// of its own.
    pub(crate) fn gone(&mut self, now: Instant) -> bool {
        if self.every.is_zero() {
            return false;
        }
        if let Some(check) = &self.check {
            let gone = match check.try_recv() {
                Ok(gone) => gone,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => false,
            };
            self.check = None;
            if gone {
                self.unwell += 1;
                self.check_at = now + RECHECK.min(self.every);
            } else {
                self.unwell = 0;
                self.check_at = now + self.every;
            }
        } else if now >= self.check_at {
            let (tx, rx) = channel();
            let url = self.url.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::reach::gone(&url));
            });
            self.check = Some(rx);
        }
        self.unwell >= 2
    }
}
