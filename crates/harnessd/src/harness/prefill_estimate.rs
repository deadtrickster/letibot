//! The prefill bar for a door that says nothing about its own prefill. Doors that report progress
//! have a measured bar (`super::prefill_watch`) and always win with it; a door that reports nothing
//! leaves a blank screen that reads as a hang, so this guesses from prompt size and learned speed.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use letibot_sessionlog::PromptProgress;

/// How long a round gives the door to say something about its own prefill before the daemon starts
/// drawing a bar it guessed. Short enough that a minute-long prefill is not a blank screen; long
/// enough that a door which does answer never has a guessed frame in front of its own.
pub(crate) const ESTIMATE_AFTER: Duration = Duration::from_millis(1500);

/// The shortest wait worth dividing a token count by: a first byte that arrives almost at once
/// says nothing about a door's prefill speed, and a rate invented from it moves the bar wrongly.
const MIN_MEASURE_MS: u64 = 250;

/// At most this many rounds go into one door's speed. A door that gets slower under load is followed
/// rather than averaged away into a number from an hour ago.
const MAX_SAMPLES: u32 = 8;

/// What the session knows about the prompt this round is sending, before the door answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Estimate {
    /// Prompt tokens, in the units this session counts what it sends in.
    pub total: u64,
    /// How much of it this door was last seen to hold: the `cached_tokens` it reported for THIS
    /// conversation, and `0` for a door that has never served it - which is the model-switch case
    /// this exists for.
    pub cache: u64,
}

impl Estimate {
    /// The tokens the door has to read: the prompt less the prefix it already holds.
    pub(crate) fn to_read(self) -> u64 {
        self.total.saturating_sub(self.cache.min(self.total))
    }

    /// The frame at `elapsed` from the round's start, advancing at `rate` tokens a second. With no
    /// rate yet the bar does not move: `processed` stays on the cached prefix, which is the
    /// indeterminate form a head draws as "we know the size, not the speed".
    pub(crate) fn frame(&self, rate: Option<f64>, elapsed: Duration) -> PromptProgress {
        let cache = self.cache.min(self.total);
        let ms = elapsed.as_millis() as u64;
        let worked = rate
            .filter(|r| *r > 0.0)
            .map(|r| (r * ms as f64 / 1000.0) as u64)
            .unwrap_or(0);
        PromptProgress {
            total: self.total,
            cache,
            processed: cache.saturating_add(worked).min(self.total),
            time_ms: ms,
            estimated: true,
        }
    }

    /// The frame that ends the bar: the prompt whole, at the round's own elapsed. The head takes the
    /// row down on the round's first delta whatever this says; it is here so the last frame a head
    /// read is the end of the prefill and not a half-finished guess.
    pub(crate) fn done(&self, elapsed: Duration) -> PromptProgress {
        PromptProgress {
            total: self.total,
            cache: self.cache.min(self.total),
            processed: self.total,
            time_ms: elapsed.as_millis() as u64,
            estimated: true,
        }
    }
}

/// One door's prefill speed and how many rounds measured it.
#[derive(Debug, Clone, Copy)]
struct Speed {
    rate: f64,
    samples: u32,
}

/// The measured speeds, per door. A door is `HOST:PORT`, so every session against one server shares
/// its number, which is the point: the operator's box runs at one speed.
fn speeds() -> &'static Mutex<BTreeMap<String, Speed>> {
    static SPEEDS: OnceLock<Mutex<BTreeMap<String, Speed>>> = OnceLock::new();
    SPEEDS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// What one round taught: this door read `tokens` uncached prompt tokens in `ms`. A door that
/// sends its own frames is measured by `PrefillWindow` and arrives through [`learn_rate`]; a
/// silent one by time to first token, which waits on any queue ahead of us: a floor on the speed.
pub(crate) fn learn(door: &str, tokens: u64, ms: u64) {
    if door.trim().is_empty() || tokens == 0 || ms < MIN_MEASURE_MS {
        return;
    }
    learn_rate(door, tokens as f64 * 1000.0 / ms as f64);
}

/// What one round taught, already divided: the rate a door's own `prompt_progress` frames show
/// over the last seconds of its prefill, which beats any first byte's wait. A door keeps one
/// speed whichever way it was measured, under the same cap on how many rounds go into it.
pub(crate) fn learn_rate(door: &str, rate: f64) {
    if door.trim().is_empty() || !rate.is_finite() || rate <= 0.0 {
        return;
    }
    let Ok(mut s) = speeds().lock() else {
        return;
    };
    match s.get_mut(door) {
        // A running mean, capped: the last few rounds are the door's speed, not its whole history.
        Some(Speed { rate: r, samples }) if *samples >= MAX_SAMPLES => {
            *r = (*r * (MAX_SAMPLES - 1) as f64 + rate) / MAX_SAMPLES as f64;
        }
        Some(Speed { rate: r, samples }) => {
            *r = (*r * *samples as f64 + rate) / (*samples + 1) as f64;
            *samples += 1;
        }
        None => {
            s.insert(door.to_string(), Speed { rate, samples: 1 });
        }
    }
}

/// The door's speed, or `None` for a door no round has measured yet - the first round on a door, and
/// every round on a box that has just started.
pub(crate) fn rate_of(door: &str) -> Option<f64> {
    speeds()
        .lock()
        .ok()
        .and_then(|s| s.get(door).map(|v| v.rate))
}

/// The estimated frame to publish at `since`, or `None` when there is nothing to estimate, the
/// door has begun to speak of its own accord, or the round has not been silent long enough.
/// `silent` is the caller's reading of the round's flags: no frame, no reading, no queue depth.
pub(crate) fn frame(
    estimate: Option<Estimate>,
    silent: bool,
    since: Duration,
    rate: Option<f64>,
) -> Option<PromptProgress> {
    let estimate = estimate.filter(|e| e.to_read() > 0)?;
    (silent && since >= ESTIMATE_AFTER).then(|| estimate.frame(rate, since))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A door key. One port per test, on purpose: the speed store is one process-wide map and
    /// these tests run on parallel threads, so a key derived from a name's LENGTH would make two
    /// unrelated tests measure the same door - one's unmeasured door the other's measured door.
    fn door(port: u16) -> String {
        format!("127.0.0.1:{port}")
    }

    /// The operator's case: a long prompt, nothing cached on the new door, and a door already
    /// seen reading at a steady speed, so the bar has a rate to extrapolate from.
    #[test]
    fn the_frame_advances_at_the_doors_own_speed() {
        let e = Estimate {
            total: 140_000,
            cache: 0,
        };
        let f = e.frame(Some(2_000.0), Duration::from_millis(6_000));
        assert!(f.estimated);
        assert_eq!(
            (f.total, f.cache, f.processed, f.time_ms),
            (140_000, 0, 12_000, 6_000)
        );
        // The head's own arithmetic off that frame: the rate it is drawn at, and the wait left.
        let rate = f.processed as f64 * 1000.0 / f.time_ms as f64;
        assert!((rate - 2_000.0).abs() < 1.0, "{rate}");
        let eta = (f.total - f.processed) as f64 * 1000.0 / rate;
        assert!((eta - 64_000.0).abs() < 1.0, "{eta}");
    }

    /// A door that has never served this conversation holds nothing: the whole prompt is the work.
    /// This is the switch from darwin to `mia`, where the last round's 139 000 cached tokens are
    /// ANOTHER door's cache and must not be subtracted.
    #[test]
    fn a_door_that_has_never_seen_the_conversation_prefills_all_of_it() {
        let e = Estimate {
            total: 140_000,
            cache: 0,
        };
        assert_eq!(e.to_read(), 140_000);
    }

    /// A tool-call round on the same door has almost nothing to read, and the bar says so rather
    /// than claiming a 140 000-token prefill for a 400-token one.
    #[test]
    fn the_cached_prefix_is_what_the_door_was_last_seen_to_hold() {
        let e = Estimate {
            total: 140_400,
            cache: 140_000,
        };
        assert_eq!(e.to_read(), 400);
        let f = e.frame(Some(2_000.0), Duration::from_millis(2_000));
        assert_eq!(
            f.processed, 140_400,
            "the estimate reaches the end and stops there"
        );
    }

    /// No rate yet is not zero speed drawn as a full bar: `processed` stays on the cached prefix,
    /// which is the frame a head draws as indeterminate.
    #[test]
    fn a_door_with_no_measured_speed_yet_has_a_bar_that_does_not_move() {
        let e = Estimate {
            total: 140_000,
            cache: 20_000,
        };
        let f = e.frame(None, Duration::from_millis(30_000));
        assert!(f.estimated);
        assert_eq!((f.processed, f.cache), (20_000, 20_000));
        assert_eq!(
            f.time_ms, 30_000,
            "the elapsed seconds are still the fact to show"
        );
    }

    /// A prompt the door already holds whole is not a prefill worth a bar.
    #[test]
    fn a_prompt_fully_cached_is_no_bar_at_all() {
        let e = Estimate {
            total: 4_000,
            cache: 4_000,
        };
        assert_eq!(
            frame(Some(e), true, Duration::from_secs(10), Some(2_000.0)),
            None
        );
    }

    #[test]
    fn the_guess_waits_for_the_door_and_stops_when_it_speaks() {
        let e = Estimate {
            total: 40_000,
            cache: 0,
        };
        assert!(
            frame(Some(e), true, Duration::from_millis(1_400), Some(1_000.0)).is_none(),
            "the door gets its own 1.5 s first"
        );
        assert!(frame(Some(e), true, Duration::from_millis(1_500), Some(1_000.0)).is_some());
        assert!(
            frame(Some(e), false, Duration::from_secs(9), Some(1_000.0)).is_none(),
            "a door that has said anything - a frame, a reading, a depth, a token - is measured"
        );
        assert!(frame(None, true, Duration::from_secs(9), Some(1_000.0)).is_none());
    }

    /// The rate is per door: the box that reads at 2 000 a second and the one that reads at 400 are
    /// two doors, and one session's switch must not carry the old door's speed to the new one.
    #[test]
    fn each_door_keeps_its_own_speed() {
        let (a, b) = (door(41_001), door(41_002));
        learn(&a, 20_000, 10_000);
        learn(&b, 1_000, 10_000);
        assert!((rate_of(&a).unwrap() - 2_000.0).abs() < 1.0);
        assert!((rate_of(&b).unwrap() - 100.0).abs() < 1.0);
        assert_eq!(
            rate_of(&door(41_003)),
            None,
            "an unmeasured door has no speed"
        );
    }

    /// A round's own measurement is `prompt_tokens - cached_tokens` over the wait the door took:
    /// the only pair a door that sends no frames gives anyone.
    #[test]
    fn the_first_bytes_wait_is_a_measurement() {
        let d = door(41_004);
        learn(&d, 38_000, 20_000);
        assert!((rate_of(&d).unwrap() - 1_900.0).abs() < 1.0);
    }

    /// Two rounds of the same door average; a wait too short to mean anything teaches nothing, so
    /// a prompt answered almost at once never becomes a door's speed.
    #[test]
    fn a_short_wait_teaches_nothing_and_two_rounds_average() {
        let d = door(41_005);
        learn(&d, 10, 80);
        assert_eq!(rate_of(&d), None, "80 ms is no rate");
        learn(&d, 10_000, 10_000);
        learn(&d, 30_000, 10_000);
        assert!((rate_of(&d).unwrap() - 2_000.0).abs() < 1.0);
    }
}
