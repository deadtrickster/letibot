//! A display-only jitter buffer for streamed model text.
//!
//! A self-hosted server stalls a writer for a moment whenever another request's prompt is
//! prefilled in pieces. Text released straight from the wire freezes for each of those moments.
//! [`Pacer`] releases a little slower than text arrives, so a short backlog builds up and the
//! stall is drawn from it. It changes when text reaches the pane, never what reaches it.

use std::collections::VecDeque;

/// Which pane buffer a piece of text belongs to. Order across the two is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Text,
    Reasoning,
}

/// Arrival rate window: long enough to span a stall, short enough to follow a slowing server.
const WINDOW_MS: u64 = 2_000;
/// The window is never read as shorter than this, so the first few chunks do not read as a burst.
const MIN_SPAN_MS: u64 = 400;
/// Release this share of the arrival rate while the backlog is below target.
const BASE_SHARE: f64 = 0.6;
/// The slowest release, in chars a second: about 18 tokens a second.
const FLOOR_CPS: f64 = 72.0;
/// Backlog, in seconds at the base rate, above which release speeds up.
const TARGET_S: f64 = 0.8;
/// How much faster per second of backlog over target.
const CATCH_UP: f64 = 2.0;
/// The most text held back, in seconds of arrival: past it the excess is released at once.
const MAX_LAG_S: f64 = 2.0;
/// Backlog, in seconds of arrival, past which the pane is behind. Steady pacing holds about 0.7.
const BEHIND_S: f64 = 1.5;
/// How often the loop should come back while text is held.
pub const PACE_MS: u64 = 25;
/// How long after the last arrival the loop keeps the fast pace, so a stall's first frames are timely.
const LINGER_MS: u64 = 600;

#[derive(Debug, Default)]
pub struct Pacer {
    queue: VecDeque<(Channel, String)>,
    /// Chars in `queue`.
    backlog: usize,
    arrivals: VecDeque<(u64, usize)>,
    /// Fractional chars owed to the next release.
    credit: f64,
    last_ms: u64,
    last_arrival_ms: u64,
    started: bool,
}

impl Pacer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take `text` arriving at `now_ms`. The first piece of a stream is handed straight back, so
    /// pacing adds nothing to the time to first token; later pieces wait for [`Pacer::release`].
    pub fn push(&mut self, now_ms: u64, channel: Channel, text: &str) -> Vec<(Channel, String)> {
        if text.is_empty() {
            return Vec::new();
        }
        let n = text.chars().count();
        self.arrivals.push_back((now_ms, n));
        self.last_arrival_ms = now_ms;
        if !self.started {
            self.started = true;
            self.last_ms = now_ms;
            return vec![(channel, text.to_string())];
        }
        match self.queue.back_mut() {
            Some((c, s)) if *c == channel => s.push_str(text),
            _ => self.queue.push_back((channel, text.to_string())),
        }
        self.backlog += n;
        Vec::new()
    }

    /// Chars a second arriving over the last [`WINDOW_MS`], stalls included.
    pub fn arrival_cps(&mut self, now_ms: u64) -> f64 {
        while self
            .arrivals
            .front()
            .is_some_and(|(t, _)| now_ms.saturating_sub(*t) > WINDOW_MS)
        {
            self.arrivals.pop_front();
        }
        let Some((first, _)) = self.arrivals.front() else {
            return 0.0;
        };
        let span = now_ms.saturating_sub(*first).max(MIN_SPAN_MS) as f64 / 1000.0;
        let chars: usize = self.arrivals.iter().map(|(_, n)| n).sum();
        chars as f64 / span
    }

    /// What is due on screen at `now_ms`.
    pub fn release(&mut self, now_ms: u64) -> Vec<(Channel, String)> {
        let dt = now_ms.saturating_sub(self.last_ms);
        self.last_ms = now_ms;
        if self.backlog == 0 {
            self.credit = 0.0;
            return Vec::new();
        }
        let arrival = self.arrival_cps(now_ms);
        let base = (arrival * BASE_SHARE).max(FLOOR_CPS);
        let held_s = self.backlog as f64 / base;
        let rate = base * (1.0 + CATCH_UP * (held_s - TARGET_S).max(0.0));
        self.credit += rate * dt as f64 / 1000.0;
        let mut due = self.credit.floor() as usize;
        // A burst after a long stall never leaves the screen more than MAX_LAG_S behind.
        let cap = (arrival.max(FLOOR_CPS) * MAX_LAG_S) as usize;
        if self.backlog > cap {
            due = due.max(self.backlog - cap);
        }
        let due = due.min(self.backlog);
        self.credit = (self.credit - due as f64).max(0.0);
        self.take(due)
    }

    /// Everything held, at once: the turn ended, was interrupted, or something other than text
    /// arrived and must be drawn after the text before it.
    pub fn flush(&mut self) -> Vec<(Channel, String)> {
        self.backlog = 0;
        self.credit = 0.0;
        self.queue.drain(..).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.backlog == 0
    }

    pub fn backlog(&self) -> usize {
        self.backlog
    }

    /// The held text of `channel`, in order: what the pane will show next.
    pub fn held(&self, channel: Channel) -> String {
        self.queue
            .iter()
            .filter(|(c, _)| *c == channel)
            .map(|(_, s)| s.as_str())
            .collect()
    }

    /// Whether more is held than steady pacing keeps: over [`BEHIND_S`] of arrival.
    pub fn behind(&self, now_ms: u64) -> bool {
        let recent = self
            .arrivals
            .iter()
            .filter(|(t, _)| now_ms.saturating_sub(*t) <= WINDOW_MS);
        let (first, chars) = recent.fold((None, 0), |(f, n), (t, c)| (f.or(Some(*t)), n + c));
        let Some(first) = first else {
            return false;
        };
        let span = now_ms.saturating_sub(first).max(MIN_SPAN_MS) as f64 / 1000.0;
        let cps = (chars as f64 / span).max(FLOOR_CPS);
        self.backlog as f64 > cps * BEHIND_S
    }

    /// How long the loop may sleep before the next release, or `None` when nothing is held and
    /// nothing arrived lately.
    pub fn wait_ms(&self, now_ms: u64) -> Option<u64> {
        let recent = self.started && now_ms.saturating_sub(self.last_arrival_ms) < LINGER_MS;
        (self.backlog > 0 || recent).then_some(PACE_MS)
    }

    fn take(&mut self, mut n: usize) -> Vec<(Channel, String)> {
        let mut out = Vec::new();
        while n > 0 {
            let Some((c, s)) = self.queue.front_mut() else {
                break;
            };
            let len = s.chars().count();
            if len <= n {
                n -= len;
                self.backlog -= len;
                let (c, s) = self.queue.pop_front().expect("front exists");
                out.push((c, s));
            } else {
                let at = s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
                let head: String = s.drain(..at).collect();
                self.backlog -= n;
                out.push((*c, head));
                n = 0;
            }
        }
        out
    }
}

/// Gaps over `limit_ms` between consecutive visible updates, per minute of the span they cover.
pub fn stalls_per_minute(updates_ms: &[u64], limit_ms: u64) -> (usize, f64) {
    let stalls = updates_ms
        .windows(2)
        .filter(|w| w[1].saturating_sub(w[0]) > limit_ms)
        .count();
    let span = match (updates_ms.first(), updates_ms.last()) {
        (Some(a), Some(b)) if b > a => (b - a) as f64 / 60_000.0,
        _ => return (stalls, 0.0),
    };
    (stalls, stalls as f64 / span)
}

/// Replay arrival times through a pacer ticking every `tick_ms`: the times at which the screen
/// changes, and the time at which the last char is shown.
pub fn replay(arrivals: &[(u64, usize)], tick_ms: u64) -> (Vec<u64>, u64) {
    let mut p = Pacer::new();
    let mut shown = Vec::new();
    let mut i = 0;
    let mut now = arrivals.first().map_or(0, |a| a.0);
    loop {
        let mut changed = false;
        while i < arrivals.len() && arrivals[i].0 <= now {
            let text = "x".repeat(arrivals[i].1);
            changed |= !p.push(now, Channel::Text, &text).is_empty();
            i += 1;
        }
        changed |= !p.release(now).is_empty();
        if changed {
            shown.push(now);
        }
        // The stream ended: the turn's end, right behind the last token, flushes what is left.
        if i >= arrivals.len() {
            if !p.flush().is_empty() && shown.last() != Some(&now) {
                shown.push(now);
            }
            break;
        }
        now += tick_ms;
    }
    let last = shown.last().copied().unwrap_or(0);
    (shown, last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steady(p: &mut Pacer, from: u64, to: u64, every: u64, chars: usize) -> Vec<u64> {
        let mut shown = Vec::new();
        let mut t = from;
        while t < to {
            let a = p.push(t, Channel::Text, &"y".repeat(chars));
            let b = p.release(t);
            if !a.is_empty() || !b.is_empty() {
                shown.push(t);
            }
            t += every;
        }
        shown
    }

    #[test]
    fn the_first_piece_is_shown_at_once() {
        let mut p = Pacer::new();
        let out = p.push(1_000, Channel::Text, "Hello");
        assert_eq!(out, vec![(Channel::Text, "Hello".to_string())]);
        assert!(p.is_empty());
        assert!(p.push(1_010, Channel::Text, " world").is_empty());
        assert_eq!(p.backlog(), 6);
    }

    #[test]
    fn a_steady_stream_builds_a_backlog_of_well_under_a_second_and_holds_it() {
        // 50 tok/s at 4 chars a token, one token every 20 ms, ticked with each arrival.
        let mut p = Pacer::new();
        steady(&mut p, 0, 10_000, 20, 4);
        let cps = 200.0;
        let lag_s = p.backlog() as f64 / cps;
        assert!((0.3..=1.0).contains(&lag_s), "lag {lag_s}s");
    }

    #[test]
    fn a_half_second_stall_is_drawn_from_the_backlog() {
        let mut p = Pacer::new();
        let mut shown = steady(&mut p, 0, 6_000, 20, 4);
        // 550 ms of nothing arriving, ticked every 25 ms.
        let mut t = 6_000;
        while t < 6_550 {
            if !p.release(t).is_empty() {
                shown.push(t);
            }
            t += PACE_MS;
        }
        shown.extend(steady(&mut p, 6_550, 9_000, 20, 4));
        let after_warmup: Vec<u64> = shown.into_iter().filter(|t| *t > 1_000).collect();
        let (stalls, _) = stalls_per_minute(&after_warmup, 150);
        assert_eq!(stalls, 0);
    }

    #[test]
    fn flush_hands_back_everything_in_order() {
        let mut p = Pacer::new();
        p.push(0, Channel::Reasoning, "a");
        p.push(5, Channel::Reasoning, "bc");
        p.push(6, Channel::Text, "de");
        p.push(7, Channel::Reasoning, "f");
        let out = p.flush();
        assert_eq!(
            out,
            vec![
                (Channel::Reasoning, "bc".to_string()),
                (Channel::Text, "de".to_string()),
                (Channel::Reasoning, "f".to_string()),
            ]
        );
        assert!(p.is_empty());
    }

    #[test]
    fn release_splits_on_char_boundaries() {
        let mut p = Pacer::new();
        p.push(0, Channel::Text, "x");
        p.push(1, Channel::Text, "ééééé");
        let mut got = String::new();
        let mut t = 1;
        while !p.is_empty() {
            t += 10;
            for (_, s) in p.release(t) {
                got.push_str(&s);
            }
        }
        assert_eq!(got, "ééééé");
    }

    #[test]
    fn a_long_burst_never_leaves_the_screen_more_than_the_cap_behind() {
        let mut p = Pacer::new();
        p.push(0, Channel::Text, "x");
        p.push(10, Channel::Text, &"z".repeat(20_000));
        p.release(20);
        let cps = p.arrival_cps(20);
        assert!(p.backlog() as f64 <= cps * MAX_LAG_S + 1.0);
    }

    #[test]
    fn the_loop_is_asked_back_soon_while_text_is_held() {
        let mut p = Pacer::new();
        assert_eq!(p.wait_ms(0), None);
        p.push(0, Channel::Text, "a");
        p.push(1, Channel::Text, "b");
        assert_eq!(p.wait_ms(2), Some(PACE_MS));
        p.flush();
        assert_eq!(p.wait_ms(5_000), None);
    }
}
