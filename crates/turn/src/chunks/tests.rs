use super::*;
use letibot_transcript::{Speaker, ToolCall};

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        parts: vec![UserPart::Text { text: text.into() }],
        speaker: Speaker::Operator,
    }
}

fn call(id: &str, name: &str, args: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.into(),
        }],
        truncated: false,
    }
}

fn result(id: &str, name: &str, ok: bool, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: name.into(),
        outcome: if ok {
            ToolOutcome::Ok
        } else {
            ToolOutcome::Failed {
                reason: "exit 1".into(),
            }
        },
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        blobs: Vec::new(),
        ran_ms: None,
        decision: None,
    }
}

fn said(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

#[test]
fn a_chunk_never_splits_a_call_from_its_result() {
    let items = vec![
        user("go"),
        call("c1", "read", r#"{"path":"/a.rs"}"#),
        result("c1", "read", true, "body"),
        said("done"),
    ];
    let sizes = vec![1, 1, 10, 1];
    // Size 2 is reached after the call, but the seam is after its result.
    let c = next_chunk(&items, &sizes, 0, 2).expect("closes");
    assert_eq!((c.from, c.to, c.tokens), (0, 3, 12));
    assert_eq!(next_chunk(&items, &sizes, 0, 100), None, "not full yet");
}

#[test]
fn a_chunk_ends_at_an_exchange_start_and_never_between_a_prompt_and_its_answer() {
    let items = vec![
        user("a"),
        said("x"),
        user("b"),
        said("y"),
        user("c"),
        said("z"),
        user("d"),
    ];
    let sizes = vec![5, 5, 5, 5, 5, 5, 5];
    // Full at 10 (after "x"): the next row starts an exchange, so the chunk ends there.
    let c = next_chunk(&items, &sizes, 0, 10).expect("closes");
    assert_eq!(c.to, 2);
    // Full at 15 (after "b"): never right after a prompt; the next exchange start is at 4.
    let c = next_chunk(&items, &sizes, 0, 15).expect("closes");
    assert_eq!(c.to, 4);
}

#[test]
fn a_chunk_is_eligible_three_exchanges_later() {
    let mut items = vec![user("a"), said("x")];
    let c = Chunk {
        from: 0,
        to: 2,
        tokens: 2,
    };
    for n in 0..EXCHANGES_AFTER {
        assert!(!eligible(&items, &c), "{n} exchanges after is too young");
        items.push(user("more"));
        items.push(said("y"));
    }
    assert!(eligible(&items, &c));
}

#[test]
fn the_head_counts_frozen_segments_and_the_facts_item() {
    let items = vec![
        segment_item(&render_segment(1, "## Decisions\n- a", "", "")),
        segment_item(&render_segment(2, "## Decisions\n- b", "", "")),
        facts_item("## Facts the harness recorded"),
        user("go"),
    ];
    assert_eq!(
        head(&items),
        Head {
            segments: 2,
            raw_from: 3
        }
    );
    let folded = vec![
        TranscriptItem::System {
            text: format!("{FOLD_RECORD_LEAD} (full history: `transcript` tool).\n\nrecord"),
            origin: SystemOrigin::Update,
        },
        user("go"),
    ];
    assert_eq!(
        head(&folded),
        Head {
            segments: 1,
            raw_from: 1
        },
        "today's fold record is carried as a frozen segment"
    );
    assert_eq!(head(&[user("go")]).raw_from, 0);
}

#[test]
fn a_segment_renders_the_same_bytes_every_time() {
    let a = render_segment(3, "## Decisions\n- x\n", "- keep it", "- `bash` ls");
    let b = render_segment(3, "## Decisions\n- x\n", "- keep it", "- `bash` ls");
    assert_eq!(a, b);
    assert!(a.starts_with("Summary of an earlier part of this conversation (part 3)."));
    assert!(is_segment(&segment_item(&a)));
}

#[test]
fn a_later_call_on_the_same_subject_supersedes_and_an_unrelated_success_does_not() {
    let items = vec![
        call("c1", "read", r#"{"path":"/a.rs"}"#),
        result("c1", "read", true, "old"),
        call("c2", "bash", r#"{"command":"cargo test -p x"}"#),
        result("c2", "bash", false, "error[E0308]"),
        call("c3", "bash", r#"{"command":"cargo build"}"#),
        result("c3", "bash", true, "ok"),
        call("c4", "read", r#"{"path":"/a.rs"}"#),
        result("c4", "read", true, "new"),
    ];
    let c = Chunk {
        from: 0,
        to: 4,
        tokens: 4,
    };
    let s = superseded(&items, &c);
    assert_eq!(s, vec!["`read` /a.rs".to_string()]);
}

#[test]
fn operator_lines_are_verbatim_and_the_oldest_are_cut_with_a_pointer() {
    let items = vec![
        user("first: never push to main"),
        said("ok"),
        user("second: use the worktree"),
        TranscriptItem::User {
            parts: vec![UserPart::Text {
                text: "a job ended".into(),
            }],
            speaker: Speaker::Agent,
        },
    ];
    let all = operator_said(&items, 1000);
    assert_eq!(
        all,
        "- first: never push to main\n- second: use the worktree"
    );
    let cut = operator_said(&items, 30);
    assert!(cut.starts_with("- 1 earlier operator message(s)"), "{cut}");
    assert!(cut.ends_with("- second: use the worktree"), "{cut}");
}

#[test]
fn the_gate_sends_back_a_record_missing_what_the_next_exchanges_used() {
    let items = vec![
        user("fix it"),
        call("c1", "read", r#"{"path":"/src/wal.rs"}"#),
        result("c1", "read", true, "fn flush()"),
        said("wal flush is the bug"),
        user("next"),
        call("c2", "edit", r#"{"path":"/src/wal.rs"}"#),
        result("c2", "edit", true, "edited"),
        user("more"),
        user("more"),
    ];
    let c = Chunk {
        from: 0,
        to: 4,
        tokens: 4,
    };
    let bare = render_segment(1, "## Decisions\n- look at the log", "", "");
    let v = judge(&items, &c, "", &bare, "");
    assert!(!v.passed());
    assert!(
        v.forward_misses.contains(&"/src/wal.rs".to_string()),
        "{:?}",
        v.forward_misses
    );
    assert!(v.ask_again().unwrap().contains("/src/wal.rs"));

    let named = render_segment(1, "## Files\n- /src/wal.rs: read, flush is the bug", "", "");
    let v = judge(&items, &c, "", &named, "");
    assert!(v.passed(), "{v:?}");
    assert_eq!(
        v.ask_again(),
        None,
        "a short record is never sent back for length"
    );
}

#[test]
fn a_failing_command_written_as_established_is_a_contradiction() {
    let items = vec![
        user("test"),
        call("c1", "bash", r#"{"command":"cargo test -p wal"}"#),
        result("c1", "bash", false, "1 failed"),
    ];
    let c = Chunk {
        from: 0,
        to: 3,
        tokens: 3,
    };
    let rec = render_segment(
        1,
        "## Established\n- cargo test -p wal passes\n## Failed\n",
        "",
        "",
    );
    let v = judge(&items, &c, "", &rec, "");
    assert_eq!(v.contradictions, vec!["cargo test -p wal".to_string()]);
    assert!(!v.passed());
    let rec = render_segment(1, "## Failed\n- cargo test -p wal: 1 failed\n", "", "");
    assert!(judge(&items, &c, "", &rec, "").contradictions.is_empty());
}

#[test]
fn the_budget_is_an_eighth_between_one_and_four_thousand() {
    assert_eq!(chunk_budget(16_000), 2_000);
    assert_eq!(chunk_budget(2_000), 1_000);
    assert_eq!(chunk_budget(64_000), 4_000);
    assert_eq!(chunk_size(262_144, CHUNK_TOKENS), CHUNK_TOKENS);
    assert_eq!(chunk_size(131_072, CHUNK_TOKENS), 8_192);
}

#[test]
fn the_instruction_scopes_the_record_to_its_part() {
    let items = vec![user("first line"), said("answer"), user("later")];
    let c = Chunk {
        from: 0,
        to: 2,
        tokens: 2,
    };
    let text = instruction(1, &items, &c, 2_000, &["`read` /a.rs".into()]);
    assert!(text.contains("part 1 of this conversation only"));
    assert!(text.contains("\"first line\" to \"answer\""));
    for (heading, _) in CHUNK_SECTIONS {
        assert!(text.contains(heading));
    }
    assert!(text.contains("`read` /a.rs"));
    assert!(!text.contains("## Next Move"));
}

#[test]
fn a_long_command_is_covered_by_its_head_and_a_gap_alone_is_not_refused() {
    let long = format!(
        "cd /srv/app && cargo test --offline -j 8 {}",
        "x".repeat(200)
    );
    let args = serde_json::json!({ "command": long }).to_string();
    let items = vec![
        user("run it"),
        call("c1", "bash", &args),
        result("c1", "bash", true, "ok"),
        user("again"),
        call("c2", "bash", &args),
        result("c2", "bash", true, "ok"),
        user("more"),
        user("more"),
    ];
    let c = Chunk {
        from: 0,
        to: 3,
        tokens: 3,
    };
    // The record names nothing; the harness's call map carries the command clipped.
    let calls = call_map(&items[..3], 1_000);
    let rec = render_segment(1, "## Decisions\n- none", "", &calls);
    let v = judge(&items, &c, "", &rec, "");
    assert!(v.forward_misses.is_empty(), "{:?}", v.forward_misses);

    let bare = render_segment(1, "## Decisions\n- none", "", "");
    let v = judge(&items, &c, "", &bare, "");
    assert!(!v.passed());
    assert!(!v.refuses(), "a gap is asked about, then kept");
}

#[test]
fn what_the_harness_carries_counts_as_named_and_is_never_invented() {
    let items = vec![
        user("go"),
        call("c1", "read", r#"{"path":"/src/wal.rs"}"#),
        result("c1", "read", true, "fn flush()"),
        user("next"),
        call("c2", "edit", r#"{"path":"/src/wal.rs"}"#),
        result("c2", "edit", true, "edited"),
        user("more"),
        user("more"),
    ];
    let c = Chunk {
        from: 0,
        to: 3,
        tokens: 3,
    };
    let rec = render_segment(1, "## Decisions\n- none", "", "");
    let carried = "## Facts the harness recorded\n- `/src/wal.rs` read\n- job j999 running";
    let v = judge(&items, &c, "", &rec, carried);
    assert!(v.forward_misses.is_empty(), "{:?}", v.forward_misses);
    assert!(
        v.fidelity.introduced.is_empty(),
        "{:?}",
        v.fidelity.introduced
    );
    assert!(v.passed(), "{v:?}");
}

#[test]
fn a_job_handle_used_later_is_not_asked_for() {
    let items = vec![
        user("start the build"),
        call("c1", "bash", r#"{"command":"make"}"#),
        result("c1", "bash", true, "started job j11965"),
        user("next"),
        said("waiting on j11965"),
        user("more"),
        user("more"),
    ];
    let c = Chunk {
        from: 0,
        to: 3,
        tokens: 3,
    };
    let rec = render_segment(1, "## Decisions\n- build started", "", "- `bash` make");
    let v = judge(&items, &c, "", &rec, "");
    assert!(v.forward_misses.is_empty(), "{:?}", v.forward_misses);
    assert!(v.passed(), "{v:?}");
}

/// A chunk record keeps every heading and may leave most of them empty; the headings alone, or the
/// instruction quoted back, are no record.
#[test]
fn a_record_in_a_thought_may_leave_sections_empty() {
    let record =
        "## Decisions\n## Established\n- `cargo test` passes\n## Unresolved\n## Failed\n## Files";
    for after in ["", "\n</parameter>\n</function>", "\n\nThat is all of it."] {
        assert_eq!(
            record_in_thought(&format!("Let me write it.\n\n{record}{after}")).as_deref(),
            Some(record),
            "{after}"
        );
    }
    let bare: Vec<&str> = CHUNK_SECTIONS.iter().map(|(h, _)| *h).collect();
    assert_eq!(record_in_thought(&bare.join("\n")), None);
    let quoted: Vec<String> = CHUNK_SECTIONS
        .iter()
        .map(|(h, ask)| format!("{h}\n{ask}"))
        .collect();
    assert_eq!(record_in_thought(&quoted.join("\n")), None);
    assert_eq!(
        record_in_thought("## Decisions\n- one\n## Files\n- a.rs"),
        None
    );
}
