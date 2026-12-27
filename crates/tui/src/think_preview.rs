//! Which line a folded thinking block shows while it runs.
//!
//! The folded block draws one line of the thinking. Following the newest line as it streams makes
//! a model that alternates short and long lines flicker: a short line replaces a long one, then
//! the next line grows from nothing. The pacer's held text is a look-ahead, so a short line whose
//! successor is already known is passed over, and a shown line stays at least [`DWELL_MS`].

/// The least time a shown line stays, unless the pacer is behind.
pub const DWELL_MS: u64 = 400;
/// A line under this many chars is short at any width.
pub const SHORT_MIN: usize = 16;
/// A line of this many chars or more is never short, however wide the frame.
pub const SHORT_MAX: usize = 40;

/// Chars under which a line is short at preview width `width`: a third of it, clamped.
pub fn short_below(width: usize) -> usize {
    (width / 3).clamp(SHORT_MIN, SHORT_MAX)
}

#[derive(Debug, Default, Clone)]
pub struct Preview {
    /// Where the shown line starts, counted from the round's first byte of thinking.
    start: Option<usize>,
    since_ms: u64,
}

struct Line {
    at: usize,
    text: String,
    eligible: bool,
}

impl Preview {
    /// The line to draw. `shown` is the thinking on the screen, starting `base` bytes into the
    /// round; `ahead` is what the pacer holds after it. `hurry` waives the dwell.
    pub fn pick(
        &mut self,
        shown: &str,
        base: usize,
        ahead: &str,
        short: usize,
        now_ms: u64,
        hurry: bool,
    ) -> String {
        let lines = lines(shown, base, ahead, short);
        let current = self
            .start
            .and_then(|s| lines.iter().position(|l| l.at == s));
        let target = lines.iter().rposition(|l| l.eligible);
        let pick = match (current, target) {
            (Some(c), Some(t)) if t > c => {
                if hurry || now_ms.saturating_sub(self.since_ms) >= DWELL_MS {
                    Some(t)
                } else {
                    Some(c)
                }
            }
            (Some(c), _) => Some(c),
            (None, Some(t)) => Some(t),
            // Nothing qualifies yet: the newest words, rather than a blank row.
            (None, None) => lines.iter().rposition(|l| !l.text.is_empty()),
        };
        let Some(i) = pick else {
            return String::new();
        };
        if current != Some(i) {
            self.start = Some(lines[i].at);
            self.since_ms = now_ms;
        }
        lines[i].text.clone()
    }
}

/// Every line of `shown`, with whether it may be shown: not blank, and long, or the last thing
/// known with nothing held after it.
fn lines(shown: &str, base: usize, ahead: &str, short: usize) -> Vec<Line> {
    let mut out = Vec::new();
    let mut at = 0;
    let parts: Vec<&str> = shown.split('\n').collect();
    let n = parts.len();
    for (i, p) in parts.iter().enumerate() {
        let start = at;
        at += p.len() + 1;
        let text = p.trim();
        if text.is_empty() {
            continue;
        }
        let last = i + 1 == n;
        // The last line continues into the held text up to its newline; earlier lines are whole.
        let (rest, after) = if last {
            match ahead.split_once('\n') {
                Some((r, a)) => (r, a),
                None => (ahead, ""),
            }
        } else {
            ("", "")
        };
        let follows = if last {
            !after.trim().is_empty()
        } else {
            parts[i + 1..].iter().any(|l| !l.trim().is_empty()) || !ahead.trim().is_empty()
        };
        let long = text.chars().count() >= short;
        let eligible = long || (rest.is_empty() && !follows);
        out.push(Line {
            at: base + start,
            text: text.to_string(),
            eligible,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: usize = 20;

    #[test]
    fn a_short_line_with_a_successor_held_is_passed_over() {
        let mut p = Preview::default();
        let long = "the first long line of thinking";
        assert_eq!(p.pick(long, 0, "", SHORT, 0, false), long);
        let shown = format!("{long}\nHmm.");
        let got = p.pick(&shown, 0, "\nthe next long line", SHORT, 1_000, false);
        assert_eq!(got, long, "the short line is skipped");
    }

    #[test]
    fn a_short_line_with_nothing_after_it_is_shown() {
        let mut p = Preview::default();
        let long = "the first long line of thinking";
        p.pick(long, 0, "", SHORT, 0, false);
        let shown = format!("{long}\nDone.");
        assert_eq!(p.pick(&shown, 0, "", SHORT, 1_000, false), "Done.");
    }

    #[test]
    fn a_new_line_waits_for_the_dwell_unless_hurried() {
        let mut p = Preview::default();
        let a = "the first long line of thinking";
        let b = "the second long line of thinking";
        p.pick(a, 0, "", SHORT, 0, false);
        let shown = format!("{a}\n{b}");
        assert_eq!(p.pick(&shown, 0, "", SHORT, 100, false), a);
        assert_eq!(p.pick(&shown, 0, "", SHORT, 100, true), b);
    }

    #[test]
    fn a_line_handed_to_a_row_gives_way_at_once() {
        let mut p = Preview::default();
        let a = "the first long line of thinking\n";
        let b = "the second long line of thinking";
        p.pick(a, 0, "", SHORT, 0, false);
        assert_eq!(p.pick(b, a.len(), "", SHORT, 10, false), b);
    }
}
