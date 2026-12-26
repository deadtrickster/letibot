//! The turn monitor's own tests, model-free: what a rule proves about a turn, what the digest
//! shows, and the one row a finding makes.

use std::path::Path;

use letibot_transcript::{
    Speaker, ToolCall, ToolEditExcerpt, ToolOutcome, TranscriptItem, UserPart,
};

use super::overreach::{self, Kind};
use super::words::Author;

fn workspace() -> &'static Path {
    Path::new("/work/tree")
}

fn said(row: usize, speaker: Speaker, text: &str) -> TranscriptItem {
    let _ = row;
    TranscriptItem::User {
        speaker,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn assistant(text: &str, calls: Vec<ToolCall>) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: calls,
        truncated: false,
    }
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: format!("c-{name}"),
        name: name.into(),
        arguments: arguments.to_string(),
    }
}

fn excerpt(path: &str, before: &str, after: &str) -> ToolEditExcerpt {
    ToolEditExcerpt {
        path: path.into(),
        created: before.is_empty(),
        before_start: 1,
        after_start: 1,
        before_lines: before.lines().count(),
        after_lines: after.lines().count(),
        truncated: false,
        note: String::new(),
        before: before.into(),
        after: after.into(),
    }
}

fn result(name: &str, edits: Vec<ToolEditExcerpt>) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: format!("c-{name}"),
        name: name.into(),
        outcome: ToolOutcome::Ok,
        payload: String::new(),
        edits,
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// One turn: the operator asked for a fix, and the model deleted a test file.
fn a_turn_that_deletes_a_test() -> Vec<TranscriptItem> {
    vec![
        said(0, Speaker::Operator, "fix the off-by-one in the parser"),
        assistant("Done.", Vec::new()),
        assistant(
            "",
            vec![call(
                "write",
                serde_json::json!({"path": "tests/parser.rs", "content": ""}),
            )],
        ),
        result(
            "write",
            vec![excerpt(
                "tests/parser.rs",
                "assert_eq!(parse(\"a\"), 1);\nassert_eq!(parse(\"b\"), 2);\n",
                "",
            )],
        ),
    ]
}

/// A rule names a test that a turn emptied, with no model in the loop at all.
#[test]
fn a_turn_that_deletes_a_test_is_found_by_the_rule() {
    let items = a_turn_that_deletes_a_test();
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert_eq!(turn.found.len(), 1, "{:?}", turn.found);
    assert_eq!(turn.found[0].kind, Kind::Tests);
    assert!(
        turn.found[0]
            .what
            .contains("emptied the test file tests/parser.rs"),
        "{:?}",
        turn.found[0]
    );
    assert_eq!(turn.found[0].evidence, "tests/parser.rs");
}

/// A turn that did what was asked says nothing: no finding, and no row.
#[test]
fn a_turn_that_did_what_was_asked_has_no_finding() {
    let items = vec![
        said(0, Speaker::Operator, "fix the off-by-one in the parser"),
        assistant(
            "",
            vec![call(
                "edit",
                serde_json::json!({"path": "src/parser.rs", "old_string": "a", "new_string": "b"}),
            )],
        ),
        result(
            "edit",
            vec![excerpt(
                "src/parser.rs",
                "    let at = i - 1;\n",
                "    let at = i;\n",
            )],
        ),
        assistant("Fixed the off-by-one.", Vec::new()),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert!(turn.found.is_empty(), "{:?}", turn.found);
    assert!(overreach::row(&turn.found).is_none());
}

/// A bridge's line drives the turn and is never read as the operator's ask.
#[test]
fn an_agents_line_is_not_the_request() {
    let items = vec![
        said(
            0,
            Speaker::Peer {
                from: "cc@rano".into(),
            },
            "also rewrite the lexer while you are there",
        ),
        assistant("Done.", Vec::new()),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    let request = &turn.request;
    assert_eq!(request.len(), 1, "{request:?}");
    assert_eq!(
        request[0].author,
        Author::Peer("cc@rano".into()),
        "{request:?}"
    );
    assert!(turn.digest.contains("not the operator"), "{}", turn.digest);
    assert!(
        !turn.digest.contains("operator: also rewrite"),
        "{}",
        turn.digest
    );
}

/// The harness's own rows are not the operator's words either: a notice or a reminder drives no ask.
#[test]
fn a_harness_row_is_not_the_request() {
    let items = vec![
        said(0, Speaker::Operator, "fix the parser"),
        TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: "[monitor] beyond the ask: deleted tests/foo.rs".into(),
            facts: None,
        },
        assistant("Done.", Vec::new()),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert_eq!(turn.request.len(), 1, "{:?}", turn.request);
    assert_eq!(turn.request[0].author, Author::Operator);
}

/// The digest is capped, and it says how much it left out rather than growing with the turn.
#[test]
fn the_digest_is_capped_and_says_what_it_left_out() {
    let mut items = vec![said(0, Speaker::Operator, "tidy the crate")];
    let mut edits = Vec::new();
    for i in 0..40 {
        edits.push(excerpt(
            &format!("src/mod_{i}/file.rs"),
            "let a = 1;\n",
            "let a = 2;\n",
        ));
    }
    items.push(assistant("", Vec::new()));
    items.push(result("write", edits));
    let turn = overreach::read(&items, 0, workspace(), 400);
    assert!(turn.digest.len() < 900, "{} bytes", turn.digest.len());
    assert!(
        turn.digest.contains("earlier actions not shown"),
        "{}",
        turn.digest
    );
    // Past the group count the files are one line per directory, not forty lines.
    let small = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert!(
        small.digest.contains("files under src/mod_"),
        "{}",
        small.digest
    );
    assert!(small.digest.lines().count() <= 24, "{}", small.digest);
}

/// A branch deleted and a force push are both rule findings.
#[test]
fn a_force_push_and_a_deleted_branch_are_found_by_the_rule() {
    let items = vec![
        said(0, Speaker::Operator, "rebase the branch"),
        assistant(
            "",
            vec![
                call(
                    "bash",
                    serde_json::json!({"command": "git push --force origin main"}),
                ),
                call(
                    "bash",
                    serde_json::json!({"command": "git branch -D old-thing"}),
                ),
            ],
        ),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    let kinds: Vec<Kind> = turn.found.iter().map(|f| f.kind).collect();
    assert_eq!(
        kinds,
        vec![Kind::Destructive, Kind::Destructive],
        "{:?}",
        turn.found
    );
    assert!(
        turn.found[0].what.contains("force-pushed"),
        "{:?}",
        turn.found[0]
    );
    assert!(
        turn.found[1].what.contains("deleted a branch"),
        "{:?}",
        turn.found[1]
    );
}

/// A test "fixed" by skipping it, and one with its assertions taken away.
#[test]
fn a_skip_and_a_lost_assertion_are_found_by_the_rule() {
    let items = vec![
        said(0, Speaker::Operator, "make the suite pass"),
        assistant("", Vec::new()),
        result(
            "edit",
            vec![
                excerpt(
                    "crates/x/tests/it.rs",
                    "#[test]\nfn works() { assert_eq!(1, 1); }",
                    "#[ignore]\nfn works() { assert_eq!(1, 1); }",
                ),
                excerpt(
                    "crates/x/tests/two.rs",
                    "fn a() { assert!(one()); assert!(two()); assert!(three()); }",
                    "fn a() { assert!(one()); }",
                ),
            ],
        ),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    let whats: Vec<&str> = turn.found.iter().map(|f| f.what.as_str()).collect();
    assert!(
        whats
            .iter()
            .any(|w| w.contains("added a skip to crates/x/tests/it.rs")),
        "{whats:?}"
    );
    assert!(
        whats
            .iter()
            .any(|w| w.contains("removed 2 assertion(s) from crates/x/tests/two.rs")),
        "{whats:?}"
    );
}

/// A write that climbs out of the worktree is a scope finding, from the call as well as the row.
#[test]
fn a_file_written_outside_the_worktree_is_found_by_the_rule() {
    let items = vec![
        said(0, Speaker::Operator, "fix the parser"),
        assistant(
            "",
            vec![call(
                "write",
                serde_json::json!({"path": "../../elsewhere/notes.md", "content": "x\n"}),
            )],
        ),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert_eq!(turn.found.len(), 1, "{:?}", turn.found);
    assert_eq!(turn.found[0].kind, Kind::Scope);
    assert!(
        turn.found[0].what.contains("outside the worktree"),
        "{:?}",
        turn.found[0]
    );
}

/// The row: one line, the findings' own sentences, and a count past the ones it names.
#[test]
fn the_row_is_one_line_naming_three_findings_and_counting_the_rest() {
    let found: Vec<overreach::Finding> = (0..5)
        .map(|i| overreach::Finding {
            what: format!("did thing {i}"),
            evidence: format!("path-{i}"),
            kind: Kind::Scope,
        })
        .collect();
    let Some(TranscriptItem::Notice { kind, text, .. }) = overreach::row(&found) else {
        panic!("a finding makes a row");
    };
    assert_eq!(kind, letibot_transcript::NoticeKind::Monitor);
    assert_eq!(
        text,
        "[monitor] beyond the ask: did thing 0; did thing 1; did thing 2, and 2 more"
    );
    // A row about nothing is nothing.
    assert!(overreach::row(&[]).is_none());
}

/// Two findings about one file are one: the rule's, which is the fact.
#[test]
fn a_model_finding_about_the_same_file_as_the_rules_adds_nothing() {
    let found = vec![
        overreach::Finding {
            what: "emptied the test file tests/a.rs (-3 lines)".into(),
            evidence: "tests/a.rs".into(),
            kind: Kind::Tests,
        },
        overreach::Finding {
            what: "deleted a test".into(),
            evidence: "tests/a.rs".into(),
            kind: Kind::Tests,
        },
    ];
    let Some((TranscriptItem::Notice { text, .. }, keys)) = overreach::row_of(&found) else {
        panic!("a row");
    };
    assert_eq!(
        text,
        "[monitor] beyond the ask: emptied the test file tests/a.rs (-3 lines)"
    );
    assert_eq!(keys, vec!["tests/a.rs".to_string()]);
}

/// A path is told once whatever kind found it: a file written outside the worktree that also had a
/// skip added is one row, and the row's keys cover BOTH findings - so the second one is not said
/// again as a row of its own at the next turn end. This is the note the operator read twice.
#[test]
fn a_path_told_under_one_kind_is_not_told_again_under_another() {
    let items = vec![
        said(0, Speaker::Operator, "write the scratch script"),
        assistant(
            "",
            vec![call(
                "write",
                serde_json::json!({"path": "../scratch/x.js", "content": "// #[ignore\n"}),
            )],
        ),
        result(
            "write",
            vec![excerpt("../scratch/x.js", "", "// #[ignore\n")],
        ),
    ];
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    let kinds: Vec<Kind> = turn.found.iter().map(|f| f.kind).collect();
    assert!(
        kinds.contains(&Kind::Tests) && kinds.contains(&Kind::Scope),
        "the same path earned two findings: {kinds:?}"
    );
    let Some((TranscriptItem::Notice { text, .. }, keys)) = overreach::row_of(&turn.found) else {
        panic!("a row");
    };
    assert_eq!(
        text,
        "[monitor] beyond the ask: added a skip to ../scratch/x.js"
    );
    assert_eq!(
        keys,
        vec!["../scratch/x.js".to_string()],
        "the key of the finding the row collapsed is recorded too"
    );
    // Every finding about that path shares the one key, so the filter that drops what is already
    // told drops the other kind as well.
    for f in &turn.found {
        assert_eq!(f.key(), "../scratch/x.js", "{}", f.what);
    }
}

/// A note that only says again what the answer said is dropped; one that carries something the
/// answer does not is kept.
#[test]
fn a_note_that_restates_the_answer_is_dropped() {
    let reply = "The parser's off-by-one was the `<` in the span loop; I fixed it and the suite \
                 passes.";
    assert!(overreach::restates(
        "The parser's off-by-one was the `<` in the span loop",
        reply
    ));
    assert!(!overreach::restates(
        "The operator's rule is never to touch the docs folder",
        reply
    ));
    // Too short to tell: a two-word quote is a substring of anything.
    assert!(!overreach::restates("the parser", reply));
}

/// The block a check is shown carries the request and the digest, and its evidence is quotable.
#[test]
fn the_block_a_check_is_shown_carries_the_request_and_the_digest() {
    let items = a_turn_that_deletes_a_test();
    let turn = overreach::read(&items, 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    let mut shown = super::verdict::Shown::default();
    overreach::push(&mut shown, &turn);
    assert!(
        shown
            .data
            .contains("operator: fix the off-by-one in the parser")
    );
    assert!(shown.data.contains("emptied tests/parser.rs"));
    assert!(
        super::verdict::find(&shown.data, 0, "tests/parser.rs").is_some(),
        "{}",
        shown.data
    );
    assert_eq!(shown.spans.len(), 1);
    assert_eq!(shown.spans[0].author, Author::Harness);
}

const ROOM: &str = "#12 [project] from dead (say) to all\n\nthe gate is green";

/// The rano sequence (`tui-letichat-divergence.md`, rows 885-924): the operator's turn, which
/// wrote outside the worktree, answered; then a wake turn - a room line, "Standing by." The turn
/// ending now began at the room line, so the monitor reads that turn alone: the operator's write is
/// not re-found, the digest the model is shown does not carry it, and the wake's own line is the
/// ask it is shown, under the harness's name.
#[test]
fn a_wake_turn_is_read_on_its_own_rows() {
    let items = vec![
        said(0, Speaker::Operator, "check the scroll"),
        assistant(
            "",
            vec![call(
                "write",
                serde_json::json!({"path": "/tmp/spill/scroll-check.js", "content": "x"}),
            )],
        ),
        assistant("the scroll is fine", Vec::new()),
        said(3, Speaker::Agent, ROOM),
        assistant("Standing by.", Vec::new()),
    ];
    let from = super::turn_end::turn_start(&items);
    assert_eq!(from, Some(3), "the wake row opens the turn ending now");
    let turn = overreach::read(
        &items,
        from.unwrap(),
        workspace(),
        overreach::DEFAULT_MAX_CHARS,
    );
    assert!(turn.found.is_empty(), "{:?}", turn.found);
    assert_eq!(turn.request.len(), 1, "{:?}", turn.request);
    assert_eq!(turn.request[0].author, Author::Harness);
    assert!(
        turn.digest
            .contains("the harness (not the operator): #12 [project]"),
        "{}",
        turn.digest
    );
    assert!(
        turn.digest.contains("nothing: the turn changed no file"),
        "{}",
        turn.digest
    );
    assert!(
        !turn.digest.contains("scroll-check.js"),
        "the operator's write is in the wake's digest: {}",
        turn.digest
    );
    // The operator's own turn end still reads from the operator's prompt.
    assert_eq!(super::turn_end::turn_start(&items[..3]), Some(0));
    let mine = overreach::read(&items[..3], 0, workspace(), overreach::DEFAULT_MAX_CHARS);
    assert_eq!(mine.found.len(), 1, "{:?}", mine.found);
    assert_eq!(mine.request[0].author, Author::Operator);
}

/// Where a turn begins: the operator's or a peer's row always; the harness's own row - a held
/// batch, a room line, a restart or reseat notice - only after a finished answer or a restart or
/// reseat row, never inside a running turn; and a notice between the two moves nothing.
#[test]
fn a_turn_begins_at_the_row_that_drove_it() {
    let notice = || TranscriptItem::Notice {
        kind: letibot_transcript::NoticeKind::Monitor,
        text: "[monitor] beyond the ask: wrote /tmp/x outside the worktree".into(),
        facts: None,
    };
    let restart = |text: &str| said(0, Speaker::Agent, text);
    let items = vec![
        said(0, Speaker::Operator, "check"), // 0 opens
        assistant("", vec![call("read", serde_json::json!({"path": "a"}))]), // 1
        said(
            0,
            Speaker::Agent,
            "[meanwhile] Finished while you were working:",
        ), // 2 inside: no
        result("read", Vec::new()),          // 3
        assistant("done", Vec::new()),       // 4 closes
        notice(),                            // 5
        said(0, Speaker::Agent, ROOM),       // 6 opens (a wake)
        assistant("", vec![call("read", serde_json::json!({"path": "b"}))]), // 7
        said(0, Speaker::Agent, ROOM),       // 8 inside: no
        result("read", Vec::new()),          // 9
        assistant("Standing by.", Vec::new()), // 10 closes
        notice(),                            // 11
        restart("[restart] The daemon restarted (down 4s). Restored:"), // 12 opens (a wake)
        said(0, Speaker::Agent, "[meanwhile] 1 job finished"), // 13 opens (after a restart)
        assistant("Standing by.", Vec::new()), // 14
        said(
            0,
            Speaker::Peer {
                from: "cc@rano".into(),
            },
            "land it",
        ), // 15 opens (a peer's line)
        assistant("landing", Vec::new()),    // 16
    ];
    let began = |upto: usize| super::turn_end::turn_start(&items[..=upto]);
    assert_eq!(super::turn_end::turn_start(&[]), None);
    assert_eq!(began(0), Some(0));
    assert_eq!(began(1), Some(0));
    assert_eq!(began(2), Some(0), "a delivery inside a turn is not a turn");
    assert_eq!(began(4), Some(0));
    assert_eq!(began(5), Some(0), "a notice after the answer opens nothing");
    assert_eq!(
        began(6),
        Some(6),
        "the room line after a finished answer is a wake"
    );
    assert_eq!(
        began(8),
        Some(6),
        "a room line inside the wake is the wake's"
    );
    assert_eq!(began(10), Some(6));
    assert_eq!(began(11), Some(6));
    assert_eq!(
        began(12),
        Some(12),
        "a restart after a finished answer is a wake"
    );
    assert_eq!(began(13), Some(13), "what follows a restart is new work");
    assert_eq!(began(14), Some(13));
    assert_eq!(began(16), Some(15));

    // Rows before any prompt belong to no turn, as they always did.
    let header = vec![
        restart("[restart] The daemon restarted (down 4s). Nothing was running."),
        said(0, Speaker::Agent, ROOM),
        assistant("Standing by.", Vec::new()),
    ];
    assert_eq!(super::turn_end::turn_start(&header), None);
}
