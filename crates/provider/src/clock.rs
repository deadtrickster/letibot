//! The time a provider's bounds are judged on: the wall clock in a daemon, and a clock a test moves
//! itself, so no bound a test proves is a fact about how loaded the box was.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// `now` and nothing else. A driven clock starts at zero and moves only where the test advances
/// it; the wall clock is what every real request reads.
#[derive(Clone)]
pub struct Clock {
    base: Instant,
    /// Milliseconds a driven clock has been advanced; `None` reads the wall clock.
    fake: Option<Arc<AtomicU64>>,
}

impl Clock {
    pub fn wall() -> Clock {
        Clock {
            base: Instant::now(),
            fake: None,
        }
    }

    /// A clock the caller moves with [`Clock::advance`]. A provider on it is not judged by a
    /// deadline the box's own speed decides.
    pub fn driven() -> Clock {
        Clock {
            base: Instant::now(),
            fake: Some(Arc::new(AtomicU64::new(0))),
        }
    }

    pub fn now(&self) -> Instant {
        match &self.fake {
            Some(ms) => self.base + Duration::from_millis(ms.load(Ordering::SeqCst)),
            None => Instant::now(),
        }
    }

    /// The instant a round started: on a driven clock its zero, so a scripted door's first step
    /// cannot land before the round was opened and shift what "elapsed" means.
    pub fn start(&self) -> Instant {
        match &self.fake {
            Some(_) => self.base,
            None => Instant::now(),
        }
    }

    /// Move a driven clock on by `ms`. A wall clock has nowhere to move, so this does nothing.
    pub fn advance(&self, ms: u64) {
        if let Some(offset) = &self.fake {
            offset.fetch_add(ms, Ordering::SeqCst);
        }
    }

    /// Whether this clock is the test's rather than the wall's.
    pub fn is_driven(&self) -> bool {
        self.fake.is_some()
    }
}
