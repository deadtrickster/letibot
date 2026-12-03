//! One prefill's last few seconds, as a rate.
//!
//! A server's own `processed / time_ms` is an average from the request's start, so everything
//! before its first token is in the divisor - the queue at the server, the cache restore, the first
//! batch a GPU is not warm for - and the number climbs for as long as the prompt runs, from ~800 to
//! the server's real speed. Two readers want the rate it is running at NOW, not the average: the
//! head's row, and the daemon's sentence about what a fold's new base costs to read again. So one
//! window over the frames themselves, and they read the same arithmetic.

use std::collections::VecDeque;

use crate::event::PromptProgress;

/// How much of the prefill a rate is read over: long enough that one frame's jitter does not move
/// it, short enough to follow a server that is still warming up. A local server sends a frame a
/// batch, so five seconds is several frames even on a fast prompt.
pub const WINDOW_MS: u64 = 5_000;

/// The shortest span worth dividing by: two frames 50 ms apart are two samples, not a rate.
pub const MIN_SPAN_MS: u64 = 400;

/// The shortest `time_ms` a one-frame average is read over - the floor a head had before the
/// window, kept so the first frame of a prefill still shows a number.
pub const MIN_AVERAGE_MS: u64 = 50;

/// The frames of one prefill inside [`WINDOW_MS`], and the two numbers a reader takes from them.
///
/// `time_ms` is the frame's own stamp rather than the head's clock: it rides the frame, so the
/// rate is measured on the same clock the counters were taken on even when the head's frame is
/// late. On a chat-completions door it is the request's elapsed time, on the local `/completion`
/// door the server's own prompt clock - either way a difference of two frames is a duration, and
/// dividing one by the other is the server's speed over that span.
#[derive(Debug, Clone, Default)]
pub struct PrefillWindow {
    /// The last frame, as the bar draws it. Kept here too, so the rate and the counts a row shows
    /// are the same frame.
    frame: Option<PromptProgress>,
    /// `(processed, time_ms)` of the frames inside the window, oldest first.
    samples: VecDeque<(u64, u64)>,
    /// How long the server took to say anything at all, once it has.
    waited_ms: Option<u64>,
}

impl PrefillWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// One frame, and the clock it arrived on. `started_ms` is the turn's own start on THAT clock,
    /// or 0 when nobody measured it - the wait before the first frame is then not claimed.
    pub fn observe(&mut self, frame: PromptProgress, arrived_ms: u64, started_ms: u64) {
        if self.waited_ms.is_none() && started_ms > 0 && arrived_ms >= started_ms {
            self.waited_ms = Some(arrived_ms - started_ms);
        }
        // A server sends a 0% frame when the slot starts - `cache == processed`, no work in it -
        // and it is the marker the wait is measured from, never a sample: a rate needs two counts.
        let worked = frame.processed > frame.cache;
        self.frame = Some(frame);
        if !worked {
            return;
        }
        self.samples.push_back((frame.processed, frame.time_ms));
        // Held to the window, and never below two: a window of one frame has no span to read.
        while self.samples.len() > 2
            && self
                .samples
                .front()
                .is_some_and(|(_, t)| frame.time_ms.saturating_sub(*t) > WINDOW_MS)
        {
            self.samples.pop_front();
        }
    }

    /// The last frame, whatever it carried.
    pub fn frame(&self) -> Option<PromptProgress> {
        self.frame
    }

    /// Tokens a second over the window, or `None` when it cannot support a rate: a span too short to
    /// divide, or frames that advanced nothing (a server that has stopped).
    ///
    /// A window of one frame falls back to the average since the request started, which is all one
    /// frame can support and what a head had before this.
    pub fn rate(&self) -> Option<f64> {
        let (Some(&(newest, to)), Some(&(oldest, from))) =
            (self.samples.back(), self.samples.front())
        else {
            return self.average();
        };
        if self.samples.len() < 2 || to.saturating_sub(from) < MIN_SPAN_MS {
            return self.average();
        }
        // Two counts over a real span ARE the rate, so a span that advanced nothing is no rate at
        // all rather than the stale average: a server that has stopped must not read as a speed.
        (newest > oldest).then(|| (newest - oldest) as f64 * 1000.0 / (to - from) as f64)
    }

    /// The last frame's own average, from the request's start: the number a head had before the
    /// window, kept for the first frame of a prefill.
    fn average(&self) -> Option<f64> {
        let frame = self.frame?;
        let computed = frame.processed.saturating_sub(frame.cache);
        (frame.time_ms >= MIN_AVERAGE_MS && computed > 0)
            .then_some(computed as f64 * 1000.0 / frame.time_ms as f64)
    }

    /// Milliseconds to the end of the prefill at [`Self::rate`]: everything past `processed` has to
    /// be computed, and `processed` already holds the cache.
    pub fn eta_ms(&self) -> Option<u64> {
        let frame = self.frame?;
        let rate = self.rate()?;
        let left = frame.total.saturating_sub(frame.processed);
        if left == 0 {
            return Some(0);
        }
        Some((left as f64 * 1000.0 / rate) as u64)
    }

    /// The first-progress latency: from the turn's start to the first frame, on the daemon's clock.
    /// Its own number, because it is a wait and not a speed - and it is what makes an early average
    /// read slow.
    pub fn waited_ms(&self) -> Option<u64> {
        self.waited_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(cache: u64, processed: u64, time_ms: u64) -> PromptProgress {
        PromptProgress {
            total: 40_000,
            cache,
            processed,
            time_ms,
        }
    }

    /// The defect the window exists for: a server ramping from 400 to 2,000 tok/s reads as the
    /// average from the request's start, so the head says 1,200 for as long as the prompt runs.
    #[test]
    fn a_ramp_reads_as_the_window_and_not_as_the_average() {
        let mut w = PrefillWindow::new();
        for (i, processed) in [
            400u64, 800, 1_200, 1_600, 2_000, 4_000, 6_000, 8_000, 10_000, 12_000,
        ]
        .into_iter()
        .enumerate()
        {
            w.observe(frame(0, processed, 1_000 * (i as u64 + 1)), 0, 0);
        }
        let average: f64 = 12_000.0 * 1000.0 / 10_000.0;
        assert!((average - 1_200.0).abs() < 1.0, "{average}");
        let rate = w.rate().expect("a window of five seconds' frames");
        assert!((rate - 2_000.0).abs() < 1.0, "the last window: {rate}");
    }

    /// A flat server reads the same number however many frames are in the window.
    #[test]
    fn a_flat_prefill_reads_its_own_rate() {
        let mut w = PrefillWindow::new();
        for i in 0..6u64 {
            w.observe(frame(0, 2_000 * (i + 1), 1_000 * (i + 1)), 0, 0);
        }
        assert!((w.rate().expect("a rate") - 2_000.0).abs() < 1.0);
        // What is left at that rate: 40,000 - 12,000, a second's worth a frame.
        assert_eq!(w.eta_ms(), Some(14_000));
    }

    /// The 0% frame is the wait's marker and not a sample, and the wait is its own number.
    #[test]
    fn a_late_first_frame_is_a_wait_and_not_a_slow_rate() {
        let mut w = PrefillWindow::new();
        w.observe(frame(5_000, 5_000, 12_000), 112_000, 100_000);
        assert_eq!(w.waited_ms(), Some(12_000));
        assert_eq!(w.rate(), None, "one frame with no work in it is no rate");
        for (i, processed) in [7_000u64, 9_000, 11_000].into_iter().enumerate() {
            w.observe(frame(5_000, processed, 13_000 + 1_000 * i as u64), 0, 0);
        }
        let rate = w.rate().expect("a rate");
        assert!((rate - 2_000.0).abs() < 1.0, "the gap is not in it: {rate}");
        // And the wait did not move when later frames arrived.
        assert_eq!(w.waited_ms(), Some(12_000));
    }

    /// One frame is the average, which is what a head had before the window: the first frame of a
    /// prefill must still say something.
    #[test]
    fn one_frame_falls_back_to_the_average() {
        let mut w = PrefillWindow::new();
        w.observe(frame(100, 1_900, 900), 0, 0);
        // 1,800 computed in 900 ms.
        assert!((w.rate().expect("a rate") - 2_000.0).abs() < 1.0);
        // A clock too short to divide by is no rate at all, not an enormous one.
        let mut w = PrefillWindow::new();
        w.observe(frame(0, 10, 10), 0, 0);
        assert_eq!(w.rate(), None);
    }

    /// A server that has stopped advancing has no rate, rather than a stale one: two frames with
    /// the same count over a real span are zero tokens, and a row must not claim otherwise.
    #[test]
    fn a_window_that_advanced_nothing_has_no_rate() {
        let mut w = PrefillWindow::new();
        w.observe(frame(0, 4_000, 2_000), 0, 0);
        w.observe(frame(0, 4_000, 3_200), 0, 0);
        assert_eq!(w.rate(), None);
    }
}
