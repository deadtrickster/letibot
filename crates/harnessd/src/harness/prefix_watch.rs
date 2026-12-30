//! Where a live session's prompt stopped being the bytes the turn before sent.
//!
//! The prompt is a byte prefix and the server caches it, so the one expensive thing a build can do
//! to a running conversation is change the bytes in front of it: everything behind re-prefills.
//! Until now the cost arrived as a slow turn and the only trace was a `reseated` row on the seats
//! the daemon was allowed to move (measured 2026-12-30: 93k tokens re-prefilled on one live
//! session, 54 s of prompt eval, to land one reworded rule). This compares the head this turn
//! would send with the head the last turn sent and says ONCE, in one line, at which offset they
//! part, which part moved, and the bytes on each side of the cut. The row is `prefix_break`: the
//! hub shows it and the metrics tap counts it.

/// The head as one turn sent it, in the parts a door's template renders and in that order: the
/// effort word (a template that prints it puts it at byte 0), the fixed rules text, the tool
/// schemas, then tier 3. The parts are compared one after another with a running offset, so a cut
/// is placed in the whole head rather than inside one part.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Sent {
    /// The canonical effort word this session sends, if it sends one. A door whose chat template
    /// prints it — DeepSeek V4.1 and the qwen4 deploy both do — renders it into the first system
    /// block, so a turn that changes it moves every byte behind it. A door that ignores the word
    /// reads as a break that is not one: a line nobody asked for is the cheap half of the deal.
    pub effort: String,
    /// The fixed head: the rules text this session was seated with.
    pub head: String,
    /// The tool schemas in send order.
    pub tools: String,
    /// Tier 3: the seat lines, the standing notes and everything else per-session.
    pub late: String,
    /// The conversation's resident tokens as the last turn read them: the number the operator
    /// reads off the window bar, which the offset is said against. `None` before anything is
    /// measured, and for a session nobody has counted yet.
    pub resident: Option<u64>,
}

/// The four parts, in wire order, named the way the line reads them.
fn parts(s: &Sent) -> [(&'static str, &str); 4] {
    [
        ("effort", s.effort.as_str()),
        ("rules", s.head.as_str()),
        ("tools", s.tools.as_str()),
        ("the late tier", s.late.as_str()),
    ]
}

/// One cut: where two turns' heads part, and what each side says there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Break {
    /// Which part of the head the cut falls in.
    pub part: &'static str,
    /// The byte offset of the cut from the start of the head.
    pub at: usize,
    /// The same offset read as tokens, with the box's own bytes-per-token.
    pub tokens: u64,
    /// The conversation's resident token count, when one has been measured: what the index is said
    /// against, because it is the number the operator reads off the window bar.
    pub of_tokens: Option<u64>,
    /// The bytes either side of the cut, as the previous turn sent them.
    pub was: String,
    /// And as this turn would send them.
    pub now: String,
}

impl Break {
    /// The ONE line: the offset, the part, and the bytes on each side of it. Newlines fold, so a
    /// cut inside a multi-line section still arrives as one line.
    pub(crate) fn line(&self) -> String {
        let at = match self.of_tokens {
            Some(of) => format!("byte {} (~token {} of {of})", self.at, self.tokens,),
            None => format!("byte {} (~token {})", self.at, self.tokens),
        };
        format!(
            "prefix moved at {at} in {}: was `{}` now `{}`",
            self.part, self.was, self.now
        )
    }
}

/// The head this turn would send against the head the last turn sent: the first place their bytes
/// part, or `None` while they are the same bytes. Every byte of the head is in the server's cached
/// prefix, so any cut in it re-prefills the conversation behind it. `ids_a_token` is the box's own
/// bytes-per-token (`crate::config::ledger_ids_a_token`), the same conversion every other token
/// number the daemon shows is made with.
pub(crate) fn diff(was: &Sent, now: &Sent, ids_a_token: u64) -> Option<Break> {
    let mut at = 0usize;
    let now_parts = parts(now);
    for (i, (part, before)) in parts(was).into_iter().enumerate() {
        let after = now_parts[i].1;
        if before == after {
            at += before.len();
            continue;
        }
        let byte = common_prefix(before, after);
        return Some(Break {
            part,
            at: at + byte,
            tokens: (at + byte) as u64 / ids_a_token.max(1),
            of_tokens: was.resident,
            was: window_around(before, byte),
            now: window_around(after, byte),
        });
    }
    None
}

/// How many leading bytes two strings share, never cutting inside a character: an offset a person
/// reads is a place in the text, and a byte in the middle of an é is not one.
fn common_prefix(a: &str, b: &str) -> usize {
    let n = a.len().min(b.len());
    let (ba, bb) = (&a.as_bytes()[..n], &b.as_bytes()[..n]);
    let mut i = 0;
    while i < n && ba[i] == bb[i] {
        i += 1;
    }
    while i > 0 && !a.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The bytes around a cut: 80 either side, clamped to character boundaries, folded to one line.
fn window_around(s: &str, at: usize) -> String {
    const SIDE: usize = 80;
    let mut from = at.saturating_sub(SIDE);
    while from < s.len() && !s.is_char_boundary(from) {
        from += 1;
    }
    let mut to = (at + SIDE).min(s.len());
    while to > from && !s.is_char_boundary(to) {
        to -= 1;
    }
    let lead = if from > 0 { "…" } else { "" };
    let tail = if to < s.len() { "…" } else { "" };
    let body = &s[from..to];
    let mut out = String::with_capacity(body.len() + 2);
    out.push_str(lead);
    for c in body.chars() {
        match c {
            '\n' => out.push('␊'),
            '\t' => out.push('⇥'),
            c if c.is_control() => out.push('·'),
            c => out.push(c),
        }
    }
    out.push_str(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(head: &str, late: &str) -> Sent {
        Sent {
            effort: "high".into(),
            head: head.into(),
            tools: "[tool]".into(),
            late: late.into(),
            resident: Some(60925),
        }
    }

    /// The divisor a byte-level vocab shows on this box.
    const IDS: u64 = 4;

    #[test]
    fn the_same_bytes_are_no_break() {
        assert_eq!(
            diff(&sent("rules", "seat"), &sent("rules", "seat"), IDS),
            None
        );
    }

    /// The measured break of 2026-12-30, in miniature: one worktree rule reworded in the seat
    /// lines, which is tier 3 and rides behind the head.
    #[test]
    fn a_reworded_seat_rule_names_the_late_tier_and_the_bytes_either_side() {
        let was = sent(
            "rules",
            "You work on a worktree branch: commit your work there. The merge queue lands it.",
        );
        let now = sent(
            "rules",
            "A worktree branch is landed by the merge queue; never push or merge one yourself.",
        );
        let b = diff(&was, &now, IDS).expect("the bytes part");
        assert_eq!(b.part, "the late tier");
        // The cut is where the late tier starts: effort, rules and tools are still the same bytes.
        assert_eq!(b.at, "high".len() + "rules".len() + "[tool]".len());
        assert!(b.was.starts_with("You work on a worktree"));
        assert!(b.now.starts_with("A worktree branch is landed"));
        // The offset is read in tokens against the conversation's own count, which is the number
        // the operator compares with the server's cache report.
        assert_eq!(b.tokens, b.at as u64 / IDS);
        assert_eq!(b.of_tokens, Some(60925));
        assert!(b.line().contains("in the late tier"));
    }

    #[test]
    fn the_earliest_part_to_move_is_the_one_named() {
        let was = sent("rules", "seat");
        let now = Sent {
            effort: "max".into(),
            head: "different rules".into(),
            ..was.clone()
        };
        let b = diff(&was, &now, IDS).expect("the bytes part");
        assert_eq!(b.part, "effort", "the effort line is byte 0 of the prompt");
        assert_eq!(b.at, 0);
        assert_eq!(b.was, "high");
        assert_eq!(b.now, "max");
    }

    #[test]
    fn a_tool_that_gained_a_field_is_the_tools() {
        let was = sent("rules", "seat");
        let now = Sent {
            tools: "[tool][tool2]".into(),
            ..was.clone()
        };
        let b = diff(&was, &now, IDS).expect("the bytes part");
        assert_eq!(b.part, "tools");
        // The cut is where the two schema blobs part, not where the tools part starts: the shared
        // `[tool]` prefix is still the same bytes, and it is still cached.
        assert_eq!(
            b.at,
            "high".len() + "rules".len() + "[tool]".len(),
            "the offset is in the whole head: {b:?}"
        );
        assert!(b.now.ends_with("[tool2]"));
    }

    #[test]
    fn a_rule_that_gained_a_line_at_the_end_of_the_head_is_a_break_too() {
        // Nothing in the head is outside the cached prefix, so growth at its end is exactly as
        // expensive as a rewording in the middle: the whole conversation behind it re-prefills.
        let was = sent("rules", "seat");
        let now = Sent {
            head: "rules\nA rule read live.".into(),
            ..was.clone()
        };
        let b = diff(&was, &now, IDS).expect("the bytes part");
        assert_eq!(b.part, "rules");
        assert_eq!(b.at, "high".len() + "rules".len());
    }

    #[test]
    fn a_window_of_one_line_keeps_its_shape() {
        let long = "a\nb\u{7}".repeat(200);
        let w = window_around(&long, 100);
        assert!(!w.contains('\n'), "one line");
        assert!(w.contains('␊') && w.contains('·'));
        assert!(w.starts_with('…') && w.ends_with('…'), "{w}");
        assert!(w.chars().count() <= 2 * 80 + 2);
    }

    #[test]
    fn a_cut_in_the_middle_of_a_character_is_not_a_cut() {
        // Two accents that share their lead byte: the bytes part inside one character, and a
        // person reading the offset needs a place in the text, not a byte of a two-byte é.
        let was = Sent {
            late: "ca\u{e9}".into(),
            ..sent("rules", "")
        };
        let now = Sent {
            late: "ca\u{e0}".into(),
            ..sent("rules", "")
        };
        let b = diff(&was, &now, IDS).expect("the bytes part");
        // The offset is in the whole head; inside the late tier the two share `ca` and part on the
        // accent's second byte, which is walked back to the character boundary.
        assert_eq!(
            b.at,
            "high".len() + "rules".len() + "[tool]".len() + "ca".len(),
            "{b:?}"
        );
        assert!(b.was.ends_with('\u{e9}'));
        assert!(b.now.ends_with('\u{e0}'));
    }
}
