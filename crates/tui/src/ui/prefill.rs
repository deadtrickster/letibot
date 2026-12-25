//! The prefill's segment of the status row: the bar, and the numbers a reader acts on.
//!
//! The bar and the shape are rano's, and so is the whole row around this; the numbers are the
//! window's (`letibot_sessionlog::prefill`) because rano's `rate()` divides the round's work by the
//! clock since the request started, so it drags for as long as the server ramps and it cannot say
//! that the server took twelve seconds to answer at all.

use letibot_sessionlog::prefill::PrefillWindow;
use rano::agent::header::thousands;
use rano::agent::text::duration;
use rano::agent::turn_status::{Prefill, bar};
use rano::render::{Line, Span};

use crate::ui::render::trim_to;

/// A prefill rate as the rows say it: rano's compact number, tokens a second. Shared with the
/// fold's row, whose frames are a prefill of the summary turn's own.
pub(crate) fn rate_text(rate: f64) -> String {
    format!("{} tok/s", thousands(rate as u64))
}

/// The segment, fullest first: bar, rate, estimate, then the first-progress wait - and without the
/// wait, the estimate, the rate, bar alone, and `prefill N%`. The wait goes first because it is about
/// the past rather than the now; the label never goes.
/// `clock` is the turn's own running time: the one number that moves while the server is between
/// frames, so a prefill that went quiet is not drawn as a frozen row.
pub(crate) fn line(p: &Prefill, seen: &PrefillWindow, cols: usize, clock: Option<u64>) -> Line {
    let clock = clock.map(duration);
    let pct = (p.fraction() * 100.0).round() as u64;
    let head = format!("prefill {pct}%");
    let rate = seen.rate().map(rate_text);
    let eta = seen
        .eta_ms()
        .filter(|_| p.processed < p.total)
        .map(|ms| format!("~{} left", duration(ms)));
    let barw = 20usize.min(cols / 3);
    let with = |extra: &[&Option<String>]| {
        let mut l = Line::raw(format!("{head} "));
        l.spans.extend(bar(p, barw));
        for e in extra.iter().filter_map(|e| e.as_ref()) {
            l.push(Span::raw(format!(" · {e}")));
        }
        l
    };
    for c in [
        with(&[&clock, &rate, &eta]),
        with(&[&clock, &rate]),
        with(&[&clock]),
        with(&[]),
        Line::raw(head.clone()),
    ] {
        if c.width() <= cols {
            return c;
        }
    }
    Line::raw(trim_to(&head, cols))
}

/// The estimated form of the segment, for a self-hosted door that says nothing about its own
/// prefill: the daemon knows how big the prompt is and how fast this door has read one before, and
/// that is a bar - but it has to say so. `est.` is the difference between a wait a person can plan
/// around and a number the harness invented beside their own hardware.
///
/// The tokens are the ones that have to be READ, not the prompt: the cached prefix costs nothing and
/// saying 140 000 for a 400-token tool round is the wrong fact. The estimate is the whole prefill's
/// cost at the door's speed, not what is left of it - the elapsed seconds beside it say how far in
/// the round is. With no speed measured for the door yet there is nothing to advance the bar by, so
/// it sits on the cached prefix and the row says `est. ?` and keeps the clock.
pub(crate) fn estimated(p: &Prefill, cols: usize, clock: Option<u64>) -> Line {
    let head = format!(
        "prefill ~{} tok",
        thousands(p.total.saturating_sub(p.cache))
    );
    let to_read = p.total.saturating_sub(p.cache);
    let est = Some(match p.rate() {
        Some(rate) => format!("est. {}", duration((to_read as f64 * 1000.0 / rate) as u64)),
        None => "est. ?".to_string(),
    });
    let clock = clock.map(duration);
    let barw = 20usize.min(cols / 3);
    let with = |extra: &[&Option<String>]| {
        let mut l = Line::raw(format!("{head} "));
        l.spans.extend(bar(p, barw));
        for e in extra.iter().filter_map(|e| e.as_ref()) {
            l.push(Span::raw(format!(" · {e}")));
        }
        l
    };
    for c in [
        with(&[&est, &clock]),
        with(&[&est]),
        with(&[]),
        Line::raw(head.clone()),
    ] {
        if c.width() <= cols {
            return c;
        }
    }
    Line::raw(trim_to(&head, cols))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> PrefillWindow {
        let mut w = PrefillWindow::new();
        for (i, processed) in [
            400u64, 800, 1_200, 1_600, 2_000, 4_000, 6_000, 8_000, 10_000, 12_000,
        ]
        .into_iter()
        .enumerate()
        {
            w.observe(
                letibot_sessionlog::PromptProgress {
                    total: 40_000,
                    cache: 0,
                    processed,
                    time_ms: 1_000 * (i as u64 + 1),
                    estimated: false,
                },
                112_000,
                100_000,
            );
        }
        w
    }

    fn drawn(cols: usize) -> String {
        let p = Prefill {
            total: 40_000,
            cache: 0,
            processed: 12_000,
            time_ms: 10_000,
        };
        line(&p, &window(), cols, Some(14_200)).plain()
    }

    /// The ramp the operator reported, drawn: the last window's rate, the estimate at that rate, and
    /// the wait before the first frame as its own number.
    #[test]
    fn the_row_says_the_windows_rate_and_not_the_wait() {
        let l = drawn(120);
        assert!(l.contains("prefill 30%"), "{l}");
        assert!(l.contains("2000 tok/s"), "not the 1200 average: {l}");
        // 28,000 tokens left at 2,000 a second.
        assert!(l.contains("~14.0s left"), "{l}");
        assert!(!l.contains("waited"), "the bar says the wait is over: {l}");
        assert!(
            l.contains("14.2s"),
            "the turn's clock, which moves between frames: {l}"
        );
    }

    /// Every narrower form is still one row, and the wait is the first piece given up.
    #[test]
    fn a_narrow_row_still_fits() {
        for w in [24usize, 40, 60, 80] {
            let l = drawn(w);
            assert!(l.chars().count() <= w, "w={w}: {l}");
        }
        let narrow = drawn(30);
        assert!(!narrow.contains("waited"), "{narrow}");
        assert!(narrow.contains("prefill"), "the label never goes: {narrow}");
    }

    /// The operator's case, drawn: a 140 000-token prompt arriving on a door that holds 102 000 of
    /// it and has been seen reading at 1 667 tokens a second. A guess, and the row says so - no
    /// percentage, no `tok/s`, and the round's own clock beside the estimate.
    #[test]
    fn the_estimated_row_says_it_is_a_guess() {
        let p = Prefill {
            total: 140_000,
            cache: 102_000,
            processed: 112_000,
            time_ms: 6_000,
        };
        let l = estimated(&p, 120, Some(6_200)).plain();
        assert!(l.contains("prefill ~38.0k tok"), "the tokens to READ: {l}");
        assert!(l.contains("est. 22.8s"), "38 000 at 1667 a second: {l}");
        assert!(l.contains("6.2s"), "the round's clock, which moves: {l}");
        assert!(!l.contains("tok/s"), "a guess claims no measured rate: {l}");
        assert!(
            !l.contains("prefill 8") && !l.contains("%"),
            "no percentage, which is the measured row's claim: {l}"
        );
    }

    /// No speed measured for this door yet - the first round on it - so the bar has nothing to
    /// advance by and the row says the size and the wait, not a guess at either.
    #[test]
    fn an_estimate_with_no_rate_yet_says_so_and_keeps_the_clock() {
        let p = Prefill {
            total: 140_000,
            cache: 0,
            processed: 0,
            time_ms: 31_000,
        };
        let l = estimated(&p, 120, Some(31_000)).plain();
        assert!(l.contains("est. ?"), "{l}");
        assert!(
            l.contains("31.0s"),
            "the elapsed seconds are still the fact: {l}"
        );
        assert!(l.contains("prefill ~140.0k tok"), "{l}");
    }

    /// A narrow screen keeps the label, the size and the `est.`: what a reader needs to know is that
    /// the round is reading a prompt and that the number is a guess.
    #[test]
    fn a_narrow_estimated_row_still_fits() {
        let p = Prefill {
            total: 140_000,
            cache: 102_000,
            processed: 112_000,
            time_ms: 6_000,
        };
        for w in [18usize, 24, 30, 40, 60] {
            let l = estimated(&p, w, Some(6_200));
            assert!(l.width() <= w, "w={w}: {}", l.plain());
            assert!(l.plain().contains("prefill"), "the label never goes: {w}");
        }
        let tight = estimated(&p, 30, Some(6_200)).plain();
        assert!(tight.contains("~38.0k tok"), "{tight}");
    }
}
