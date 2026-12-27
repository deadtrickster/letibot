//! The shown-lines gate's refusal is per LINE, and a batch refusal is ONE message.
//! A range that mixes lines the session read with lines it never saw must say which lines
//! were not shown (and only name them), never "changed since shown" for a line it read and
//! that has not moved; and a batch refused at several steps must list every step's range in
//! one refusal, so one round of reads fixes the whole batch.

use crate::testing::writable_harness;

/// A range of 3 lines where line 1 was read and lines 2-3 were never shown: the refusal names
/// 2-3 as not shown, not the whole range, and never says "changed" — nothing changed.
#[test]
fn a_range_mixing_shown_and_never_shown_lines_is_refused_only_for_its_never_shown_part() {
    let mut h = writable_harness();
    h.write_file("mixed.md", "first line\nsecond line\nthird line\n");
    h.call("read", r#"{"path":"mixed.md","offset":1,"limit":1}"#);

    let r = h.call(
        "edit",
        r#"{"path":"mixed.md","old_string":"first line\nsecond line\nthird line","new_string":"x"}"#,
    );
    assert!(!r.is_grounded(), "{}", r.render());
    let out = r.render();
    // The never-shown part, by its own numbers.
    assert!(out.contains("not been shown lines 2-3"), "{out}");
    // Line 1 WAS shown and has not moved: the refusal must not lump it in, and must not
    // reach for "changed" when nothing changed.
    assert!(!out.contains("lines 1-3"), "{out}");
    assert!(
        !out.contains("changed since this session was shown them"),
        "{out}"
    );
    assert_eq!(
        h.read_file("mixed.md"),
        "first line\nsecond line\nthird line\n"
    );
}

/// Line 1 was read and unchanged, lines 2-3 were shown only by a search hit since gone stale.
/// The reason is per line: line 1 is fine, lines 2-3 were last shown by a hit.
#[test]
fn a_mixed_range_with_stale_search_hit_lines_never_says_changed_for_a_line_it_read() {
    let mut h = writable_harness();
    h.write_file("hits.md", "first line\nsecond line\nthird line\n");
    let g = h.call(
        "grep",
        r#"{"pattern":"second line|third line","path":"hits.md"}"#,
    );
    assert!(g.is_grounded(), "{}", g.render());
    // Somebody rewrites the hit lines under the session; line 1 does not move.
    h.write_file(
        "hits.md",
        "first line\nSECOND line rewritten\nthird line rewritten\n",
    );
    h.call("read", r#"{"path":"hits.md","offset":1,"limit":1}"#);

    let r = h.call(
        "edit",
        r#"{"path":"hits.md","old_string":"first line\nSECOND line rewritten\nthird line rewritten","new_string":"x"}"#,
    );
    assert!(!r.is_grounded(), "{}", r.render());
    let out = r.render();
    assert!(out.contains("lines 2-3"), "{out}");
    assert!(out.contains("last shown by a search hit"), "{out}");
    assert!(
        !out.contains("changed since this session was shown them"),
        "{out}"
    );
    assert!(!out.contains("lines 1-3"), "{out}");
    assert_eq!(
        h.read_file("hits.md"),
        "first line\nSECOND line rewritten\nthird line rewritten\n"
    );
}

/// A batch with unshown steps 1 and 3 lists BOTH in a single refusal, each with its own
/// on-disk lines and `read offset=/limit=`, and still writes nothing.
#[test]
fn a_batch_refusal_lists_every_unshown_step_in_one_message() {
    let mut h = writable_harness();
    let body: String = (1..=12)
        .map(|i| format!("line {i} of the file\n"))
        .collect();
    h.write_file("many.rs", &body);
    // Only line 2 has ever been shown: steps 1 and 3 aim at lines this session never saw.
    h.call("read", r#"{"path":"many.rs","offset":2,"limit":1}"#);

    let r = h.call(
        "edit",
        r#"{"path":"many.rs","edits":[
             {"old_string":"line 1 of the file","new_string":"one"},
             {"old_string":"line 2 of the file","new_string":"two"},
             {"old_string":"line 9 of the file","new_string":"nine"}
           ]}"#,
    );
    assert!(!r.is_grounded(), "{}", r.render());
    let out = r.render();
    // Both refused steps, in this one message.
    assert!(out.contains("step 1"), "{out}");
    assert!(out.contains("step 3"), "{out}");
    assert!(out.contains("lines 1-1"), "{out}");
    assert!(out.contains("lines 9-9"), "{out}");
    // Each with the read that fixes it, given as the call, aimed at the file on disk.
    assert!(
        out.contains(r#"{"path": "many.rs", "offset": 1, "limit": 1}"#),
        "{out}"
    );
    assert!(
        out.contains(r#"{"path": "many.rs", "offset": 9, "limit": 1}"#),
        "{out}"
    );
    // The step that was shown is not refused.
    assert!(!out.contains("step 2"), "{out}");
    assert!(out.contains("Nothing was written"), "{out}");
    assert_eq!(
        h.read_file("many.rs"),
        body,
        "a refused batch wrote nothing"
    );
}

/// A refusal is what was refused and the call that fixes it: a batch of one says nothing about
/// batches.
#[test]
fn a_one_step_refusal_is_two_lines_and_never_mentions_the_batch() {
    let mut h = writable_harness();
    h.write_file("one.rs", "first line\nsecond line\n");

    let single = h.call(
        "edit",
        r#"{"path":"one.rs","old_string":"second line","new_string":"x"}"#,
    );
    let batch = h.call(
        "edit",
        r#"{"path":"one.rs","edits":[{"old_string":"second line","new_string":"x"}]}"#,
    );
    let want = "this session has not been shown lines 2-2 (`bash` output does not count): \
                `read` them first";
    for r in [&single, &batch] {
        let letibot_transcript::ToolOutcome::Failed { reason } = &r.outcome else {
            panic!("{}", r.render());
        };
        assert_eq!(reason, want);
        assert_eq!(
            r.payload,
            "call `read` with {\"path\": \"one.rs\", \"offset\": 2, \"limit\": 1} and edit again. \
             Nothing was written."
        );
    }
}

/// The all-or-nothing rule is said once, and only when there was more than one step.
#[test]
fn a_refused_batch_of_several_steps_says_the_batch_rule_once() {
    let mut h = writable_harness();
    h.write_file("two.rs", "first line\nsecond line\n");
    let r = h.call(
        "edit",
        r#"{"path":"two.rs","edits":[
             {"old_string":"first line","new_string":"a"},
             {"old_string":"second line","new_string":"b"}
           ]}"#,
    );
    let out = r.render();
    assert_eq!(out.matches("all-or-nothing").count(), 1, "{out}");
    // One line per refused step, and one for the rule.
    assert_eq!(r.payload.lines().count(), 3, "{out}");
}
