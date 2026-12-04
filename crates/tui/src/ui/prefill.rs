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

/// The shortest first-progress wait the row says: under a second there is no wait to report, and a
/// number that small spends columns a narrow row does not have.
pub(crate) const MIN_WAIT_MS: u64 = 1_000;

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
    let waited = seen
        .waited_ms()
        .filter(|ms| *ms >= MIN_WAIT_MS)
        .map(|ms| format!("waited {}", duration(ms)));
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
        with(&[&clock, &rate, &eta, &waited]),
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
    fn the_row_says_the_windows_rate_and_the_wait() {
        let l = drawn(120);
        assert!(l.contains("prefill 30%"), "{l}");
        assert!(l.contains("2000 tok/s"), "not the 1200 average: {l}");
        // 28,000 tokens left at 2,000 a second.
        assert!(l.contains("~14.0s left"), "{l}");
        assert!(l.contains("waited 12.0s"), "{l}");
        assert!(
            l.contains("14.2s"),
            "the turn's clock, which moves between frames: {l}"
        );
    }

    /// Every narrower form is still one row, and the wait is the first piece given up.
    #[test]
    fn a_narrow_row_gives_up_the_wait_first() {
        for w in [24usize, 40, 60, 80] {
            let l = drawn(w);
            assert!(l.chars().count() <= w, "w={w}: {l}");
        }
        let narrow = drawn(30);
        assert!(!narrow.contains("waited"), "{narrow}");
        assert!(narrow.contains("prefill"), "the label never goes: {narrow}");
    }
}
