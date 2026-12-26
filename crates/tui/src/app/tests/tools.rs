//! Tool calls and results: cards, diffs, payloads, outcomes.

use super::*;

/// The control: a model's row is unmarked and its paint has not moved - `origin:
/// None` is a call the MODEL proposed, so the mark reads `origin` and not tool rows
/// in general. The header is pinned literally, because that is a claim about bytes.
#[test]
fn a_models_tool_row_is_unmarked_and_its_paint_has_not_moved() {
    let body: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let theirs = item_rows(
        true,
        TranscriptItem::ToolResult {
            call_id: "bang-1".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: body,
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    assert!(
        !theirs[0].contains('▌'),
        "a call the MODEL proposed is not the person's act: {:?}",
        theirs[0]
    );
    assert_eq!(
        theirs[0],
        "  \u{1b}[2m▾\u{1b}[0m\u{1b}[2m Ran \u{1b}[0m(bang-1)\u{1b}[2m · ok\u{1b}[0m\
             \u{1b}[2m\u{1b}[0m\u{1b}[1m · 60 lines\u{1b}[0m",
        "the model's header is the one it has always been"
    );
}

#[test]
fn a_running_tool_call_shows_how_long_it_has_been_running_and_what_it_last_said() {
    // All three were derivable from events the head was already reading;
    // `Envelope::ts` is on every one of them and `ToolProgress { note }` was
    // being dropped on the floor.
    let mut a = app();
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        testing::proposed("t1", "c1", "bash"),
    )));
    a.apply(ServerFrame::Event(env_at(
        3,
        2_000,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        4,
        6_200,
        SessionEvent::ToolProgress {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            note: "compiling letibot-tui".into(),
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    // The tense says "wait" without a colour or a glyph.
    assert!(screen.contains("Running"), "{screen}");
    assert!(screen.contains("4.2s"), "{screen}");
    assert!(screen.contains("compiling letibot-tui"), "{screen}");

    a.apply(ServerFrame::Event(env_at(
        5,
        9_500,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 214,
            full_bytes: 214,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("Ran"),
        "past tense once it is done: {screen}"
    );
    assert!(screen.contains("7.5s"), "{screen}");
}

#[test]
fn content_this_head_did_not_write_cannot_reconfigure_the_terminal() {
    use letibot_transcript::{
        ReasoningField, SystemOrigin, ToolCall, ToolOutcome, TranscriptItem as T, UserPart,
    };
    let rows: Vec<(&str, String)> = vec![
        (
            "model prose, settled",
            render_one(T::Assistant {
                text: format!("an answer {EVIL} with a sequence in it\nand a second line"),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        ),
        (
            "model reasoning",
            render_one(T::Reasoning {
                text: format!("thinking {EVIL} about it\nsecond line"),
                field: ReasoningField::ReasoningContent,
                truncated: false,
            }),
        ),
        (
            "the operator's own paste",
            render_one(T::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: format!("I pasted {EVIL} out of a log\nsecond line"),
                }],
            }),
        ),
        (
            "a system row",
            render_one(T::System {
                text: format!("bootstrap {EVIL}\nsecond line"),
                origin: SystemOrigin::Bootstrap,
            }),
        ),
        (
            "a tool payload",
            render_one(T::ToolResult {
                call_id: "call_0".into(),
                name: "bash".into(),
                outcome: ToolOutcome::Ok,
                payload: format!("$ ls\n{EVIL}\nfile.rs"),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        ),
        (
            "a tool's failure reason",
            render_one(T::ToolResult {
                call_id: "call_1".into(),
                name: "bash".into(),
                outcome: ToolOutcome::Failed {
                    reason: format!("the command wrote {EVIL} to stderr"),
                },
                payload: "$ false".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        ),
        (
            "the raw markup behind ctrl-x",
            render_one(T::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_2".into(),
                    name: "read".into(),
                    arguments: format!("{{\"path\":\"{EVIL}\"}}"),
                }],
                truncated: false,
            }),
        ),
        (
            "both sides of a diff read off disk",
            render_one(T::ToolResult {
                call_id: "call_3".into(),
                name: "edit".into(),
                outcome: ToolOutcome::Ok,
                payload: "1 replacement".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        ),
    ];
    for (what, row) in rows {
        assert!(
            !row.contains(EVIL_HEAD),
            "{what}: a window-title request reached the row: {row:?}"
        );
        assert!(
            !row.contains('\u{7}'),
            "{what}: a BEL survived into the row: {row:?}"
        );
        // …and the row is still a row: the sequence went whole, leaving the text
        // standing rather than blanking the line.
        assert!(
            !row.trim().is_empty(),
            "{what}: the row was blanked by the sanitiser: {row:?}"
        );
        assert!(
            !row.contains("]0;pwned"),
            "{what}: an OSC's body was left as text: {row:?}"
        );
    }
}

// The sanitiser's other half lives with the functions, in `letibot_ui::text`'s own
// tests: a single-line sanitiser applied to a document collapses every paragraph,
// and the pair of functions is where that is pinned.

/// The number beside a running call comes from a clock that keeps moving, and it is
/// the same clock as the spinner: a call timed from the last event's timestamp froze
/// through a silent build, and the frozen duration read as a dead turn.
#[test]
fn a_running_call_counts_up_while_the_daemon_says_nothing() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        testing::proposed_on("t1", "c1", "bash", "\"cargo build\""),
    )));
    a.clock(2_000);
    a.apply(ServerFrame::Event(env_at(
        3,
        2_000,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));

    // The premise: nothing else arrives. Every assertion below is about a clock that
    // moved with no event to carry it, so an event in between would let the test pass
    // against a head that never fixed anything.
    let last_event = a.last_event_at;

    // Two hundred milliseconds in, nothing said: the call counts from when it
    // actually started, not from the last thing the daemon said.
    a.clock(2_200);
    let early = a.screen(120, 24).join("\n");
    assert!(early.contains("Running \"cargo build\""), "{early}");
    assert!(
        early.contains("200ms"),
        "a running call did not count up with the head's own clock: {early}"
    );
    assert_eq!(a.last_event_at, last_event, "the premise: no event arrived");

    // And thirty seconds of a silent build, which is the case the operator was
    // looking at. Coarse on purpose - tenths, because that is what a person reads.
    a.clock(32_000);
    let late = a.screen(120, 24).join("\n");
    assert!(
        late.contains("30.0s"),
        "thirty silent seconds and the number did not move: {late}"
    );
    assert_eq!(a.last_event_at, last_event, "and still nothing arrived");

    // The spinner and the number are one clock now. They were not before, and
    // that is the whole of this defect: a row whose spinner turns while its
    // duration sits still reads as a stalled turn with a working clock beside it.
    assert!(
        late.contains("Running bash"),
        "the border's own spinner is the comparison: {late}"
    );

    // A call with no anchor keeps the log's clock: a `--replay` applies every frame
    // before it sets a clock, so there is nothing to measure against and the recorded
    // span is the only honest number. Here the log says 1.0s.
    let mut b = app();
    b.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    b.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        testing::proposed_on("t1", "c1", "bash", "\"cargo build\""),
    )));
    b.apply(ServerFrame::Event(env_at(
        3,
        2_000,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    assert_eq!(b.now_ms, 0, "the premise: nobody told this head the time");
    b.apply(ServerFrame::Event(env_at(
        4,
        3_000,
        SessionEvent::ToolProgress {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            note: "Compiling".into(),
        },
    )));
    let replayed = b.screen(120, 24).join("\n");
    assert!(
        replayed.contains("1.0s"),
        "a replayed call keeps the log's own span: {replayed}"
    );
}

#[test]
fn a_call_from_a_snapshot_has_no_duration_rather_than_a_zero_one() {
    // A snapshot carries no timestamps. `0.0s` is a measurement that was never
    // taken rendered as one that was.
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    hub.publish(testing::proposed("t1", "c1", "read"));
    hub.publish(SessionEvent::ToolFinished {
        turn_id: "t1".into(),
        call_id: "c1".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload_digest: "fnv1a:1".into(),
        inline_bytes: 40,
        full_bytes: 40,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    });
    let mut a = app();
    a.apply(ServerFrame::Resync {
        reason: "test".into(),
        dropped: 0,
        snapshot: Box::new(hub.snapshot()),
        scrubbed: Default::default(),
    });
    let card: Vec<String> = a
        .screen(120, 24)
        .into_iter()
        .filter(|l| l.trim_start().starts_with('\u{25cf}'))
        .collect();
    assert_eq!(card.len(), 1, "{card:?}");
    assert!(card[0].contains("Read"), "{card:?}");
    assert!(
        !card[0].contains("0ms") && !card[0].contains("0.0s"),
        "a snapshot has no clock, so it must show no duration: {card:?}"
    );
}

/// A tool's output cannot reconfigure the operator's terminal: a payload is whatever
/// the command wrote, and a mode reset in it turns mouse reporting off - folding back
/// cannot undo what the terminal was already told.
#[test]
fn an_expanded_tool_payload_cannot_turn_the_mouse_off() {
    let mut a = app();
    a.tools = Fold::Open;
    let esc = '\u{1b}';
    // Exactly the shapes found in the store: a mode reset, a cursor move and
    // an SGR colour.
    let payload = format!("before{esc}[?1002l{esc}[?1006l\n{esc}[1;1Hmoved\n{esc}[0;90mdim\nafter");
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("i1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "i1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload,
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let screen = a.screen(100, 30).join("\n");
    // The ESC is what makes a sequence a command: `[?1002l` as literal text is
    // harmless, so this asserts the pairing and not the substring - and deliberately
    // not "no ESC anywhere", because the head's own colour is made of them.
    for bad in ["[?1002", "[?1006", "[?1049", "[?2004", "[1;1H"] {
        let seq = format!("{esc}{bad}");
        assert!(
            !screen.contains(&seq),
            "a payload's `ESC{bad}` reached the terminal: {screen:?}"
        );
    }
    // And the text itself survives, which is the point of showing it at all.
    assert!(screen.contains("before"), "{screen}");
    assert!(screen.contains("moved"), "{screen}");
    assert!(screen.contains("after"), "{screen}");
}

#[test]
fn a_spilled_result_reads_as_the_harness_working_not_as_damage() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed("t1", "c1", "grep"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 8192,
            full_bytes: 480_000,
            spill: Some("9fa3c1".into()),
            repairs: 0,
            edits: Vec::new(),
        },
    )));
    let screen = a.screen(160, 12).join("\n");
    assert!(screen.contains("8.0 KB of 468.8 KB"), "{screen}");
    assert!(screen.contains("read_blob id=9fa3c1"), "{screen}");
    assert!(screen.contains("the rest is kept"), "{screen}");
}

#[test]
fn a_running_tool_call_says_what_it_is_running_on() {
    // The whole difference between a tool list that is useful and
    // one that is decorative.
    let mut a = app();
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        testing::proposed_on("t1", "c1", "bash", "\"cargo test --workspace\""),
    )));
    a.apply(ServerFrame::Event(env_at(
        3,
        2_000,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("Running \"cargo test --workspace\""),
        "a running call renders its argument, not just its verb:\n{screen}"
    );
}

/// A settled call is one row, not two: the assistant row's call line and the result row
/// said the same thing with an outcome attached, so four calls cost eight rows before any
/// output was on screen.
#[test]
fn a_settled_call_is_one_row_and_the_row_is_the_one_with_the_result_on_it() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("r.a", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "r.a".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "call_0".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"TODO.md"}"#.into(),
                }],
                truncated: false,
            }),
        },
    )));
    let before = a.screen(120, 40).join("\n");
    assert_eq!(
        before.matches("TODO.md").count(),
        1,
        "a call with no result yet is announced exactly once:\n{before}"
    );
    assert!(
        before.contains("no result"),
        "and says it has none:\n{before}"
    );

    a.apply(ServerFrame::Event(env(
        3,
        testing::appended("r.t", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::TranscriptContent {
            item_id: "r.t".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "call_0".into(),
                name: "read".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "# rano TODO\n".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let after = a.screen(120, 40).join("\n");
    // The proposal does not stay beside the result - and the markdown card a Read of a `.md`
    // draws above its payload names the file a second time (`¶ TODO.md · 1 line`), which is the
    // document's own header, not a second row for the call. Count the call's rows, not the name.
    assert_eq!(
        after.lines().filter(|l| l.contains("Read TODO.md")).count(),
        1,
        "and once the result lands the proposal does not stay beside it:\n{after}"
    );
    assert!(after.contains("▸ Read TODO.md · ok"), "{after}");
    assert!(
        !after.contains("no result"),
        "a call that returned does not still read as one that did not:\n{after}"
    );
}

/// A subject that does not fit takes the shortening, and the outcome does not.
#[test]
fn a_subject_too_long_for_the_row_never_pushes_the_outcome_off_it() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("t", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "t".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "call_0".into(),
                name: "ask_code".into(),
                outcome: letibot_transcript::ToolOutcome::NotRun {
                    why: "no retrieval backend is attached to this session".into(),
                },
                payload: "a\nb\nc\n".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    // The subject comes from the round's assistant row; here there is none, so
    // it is the correlation id - long enough to matter once the row narrows.
    let screen = a.screen(60, 24).join("\n");
    assert!(screen.contains("not run"), "{screen}");
    assert!(
        screen.contains("no retrieval backend"),
        "the reason wraps in the body rather than being cut off a header:\n{screen}"
    );
}

/// The other half of the same table: a result whose round is not on the screen
/// borrows nothing. `(call_0)` is a correlation key and reads as one; a
/// neighbour's path reads as a fact.
#[test]
fn a_result_whose_round_the_head_cannot_see_says_so_rather_than_borrowing() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("t.0", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "t.0".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "call_0".into(),
                name: "read".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "hello\n".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    assert!(screen.contains("(call_0)"), "{screen}");
}

/// A snapshot that carries a finished call is seated, and counts as nothing executing:
/// `App::load` seats every call's state out of the daemon's folded turn. The control is
/// the other half - a genuinely executing call must count as executing.
#[test]
fn a_snapshot_that_carries_a_finished_call_is_seated_and_counts_as_nothing_executing() {
    /// The call as the daemon proposes and starts it.
    fn started(hub: &Hub) {
        hub.publish(testing::turn_started("r1"));
        hub.publish(testing::proposed_on("r1", "c1", "bash", "\"cargo test\""));
        hub.publish(SessionEvent::ToolStarted {
            turn_id: "r1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        });
    }

    // The daemon's own session, whose one call has finished - the `ToolFinished` the runtime
    // publishes from inside the call (`crates/tools/src/runtime.rs`), with no result row appended
    // yet, which is the frame a call's row is one frame away from.
    let hub = Hub::new("s");
    started(&hub);
    hub.publish(SessionEvent::ToolFinished {
        turn_id: "r1".into(),
        call_id: "c1".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload_digest: "d".into(),
        inline_bytes: 36,
        full_bytes: 36,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    });
    let snap = hub.snapshot();
    let turn = snap.turn.as_ref().expect("the daemon keeps the turn");
    assert!(
        matches!(turn.calls[0].state, CallState::Finished { .. }),
        "the daemon did not fold the finish: {:?}",
        turn.calls[0].state
    );
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", true)], snap));
    assert!(
        matches!(
            a.turn.as_ref().expect("the seated pane").calls[0].state,
            CallState::Finished { .. }
        ),
        "the snapshot's call state was not seated at all"
    );
    assert_eq!(
        a.live_work_now().running,
        0,
        "a finished call out of a snapshot is counted as executing"
    );

    // The control: the same daemon one event earlier, with the call still executing.
    let hub = Hub::new("s");
    started(&hub);
    let mut b = app();
    b.apply(hello("s", vec![brief("s", "one", true)], hub.snapshot()));
    assert_eq!(
        b.live_work_now().running,
        1,
        "a snapshot's executing call is not counted, so the assertion above is vacuous"
    );
}

/// A settled row takes its register from the ONE outcome mapping, and only `ok` is
/// overruled - faint, because a green line under every command says nothing. Every
/// other outcome is drawn as the mapping says, so a refusal is not a malfunction.
#[test]
fn a_settled_rows_register_comes_from_the_outcome_not_from_a_not_ok_test() {
    use letibot_transcript::ToolOutcome as O;
    // A refusal is something to look at, not something that failed.
    let denied = O::Denied {
        req_id: "d1".into(),
    };
    assert_eq!(outcome_role(&denied), Role::Attention);
    // An abstention needs no person: a search that matched nothing is the model's to read.
    let abstained = O::Abstained {
        reason: "nothing to do".into(),
    };
    assert_eq!(outcome_role(&abstained), Role::Info);
    // A backgrounded call is neither loud nor lit: finished work whose product is a job.
    assert_eq!(
        outcome_role(&O::Backgrounded {
            handle: "j1".into(),
            ran_for_ms: 1,
            how: letibot_transcript::Backgrounding::Asked,
            next: "read it".into(),
        }),
        Role::Faint,
        "the call is over the moment it is backgrounded — the JOB is what runs on"
    );
    // A real failure is still loud, and `ok` is the quiet case this head chose.
    assert_eq!(
        outcome_role(&O::Failed {
            reason: "boom".into()
        }),
        Role::Failure
    );
    assert_eq!(outcome_role(&O::Ok), Role::Faint);
    // A `not run` is the mapping's own answer, whatever it is - the point is that it comes
    // from there rather than from a second spelling here.
    assert_eq!(
        outcome_role(&O::NotRun {
            why: "the scope closed".into()
        }),
        display_outcome(&O::NotRun {
            why: "the scope closed".into()
        })
        .role()
    );
}

/// The three lines read as one paragraph: prose, marker, report, no blank line between. Run with
/// `--nocapture` to see it. A run of hidden rows neither count describes says `[1 head event]`,
/// never `[]`, and that clause appears only when the other two counts are empty.
///
/// One call, one word, live or settled: one place decides the outcome word, and this table pins
/// every outcome so the live card and the landed row cannot disagree.
#[test]
fn one_call_reads_the_same_word_whatever_row_draws_it() {
    use letibot_transcript::ToolOutcome as O;
    let cases: Vec<(O, &str, Option<&str>)> = vec![
        (O::Ok, "ok", None),
        (
            O::Abstained {
                reason: "no answer in the corpus".into(),
            },
            "ABSTAINED",
            Some("no answer in the corpus"),
        ),
        (
            O::Failed {
                reason: "exit 101".into(),
            },
            "failed",
            Some("exit 101"),
        ),
        (
            O::Denied {
                req_id: "req_1".into(),
            },
            "REFUSED",
            Some("the call was denied (req_1)"),
        ),
        (O::Timeout, "timeout", None),
        (
            O::NotRun {
                why: "the turn was interrupted".into(),
            },
            "not run",
            Some("the turn was interrupted"),
        ),
        (
            O::Backgrounded {
                handle: "j4".into(),
                ran_for_ms: 400,
                how: letibot_transcript::Backgrounding::Operator {
                    identity: "dead".into(),
                },
                next: "`/job j4 out` to read it".into(),
            },
            "backgrounded",
            Some("as `j4` after 0.4s"),
        ),
        (
            O::Backgrounded {
                handle: "j5".into(),
                ran_for_ms: 0,
                how: letibot_transcript::Backgrounding::Asked,
                next: "`job_output` with job=\"j5\" reads it".into(),
            },
            "backgrounded",
            Some("as `j5`"),
        ),
    ];
    for (outcome, word, why) in cases {
        // The live card's word, which is the card's own one list.
        assert_eq!(
            display_outcome(&outcome).word(),
            word,
            "the live card's word for {outcome:?}"
        );
        // The settled row's, which now asks the same place.
        assert_eq!(
            outcome_word(&outcome),
            word,
            "the settled row's word for {outcome:?}"
        );
        assert_eq!(
            outcome_why(&outcome).as_deref(),
            why,
            "and the reason behind it, for {outcome:?}"
        );
        assert_eq!(
            display_outcome(&outcome).reason(),
            why,
            "the card's reason is the row's reason, for {outcome:?}"
        );
    }
}

/// The diff layout setting. `/diff` bare
/// is a card; `/diff NAME` is the same function the card calls.
#[test]
fn the_diff_card_offers_both_styles_and_sets_the_one_taken() {
    let mut a = app();
    assert!(a.diff_split, "side by side is the default");
    assert_eq!(a.command("diff"), None);
    assert!(a.pick == Some(Pick::Diff));
    assert_eq!(a.mode_sel, 1, "the cursor starts on the style in force");
    let screen = a.screen(120, 40).join("\n");
    for (value, why) in DIFF_VALUES {
        assert!(
            screen.contains(value),
            "`{value}` is not on the card:\n{screen}"
        );
        // The card draws a backticked run as code, so the mark is gone from its text.
        let lead: String = why.chars().take(30).collect::<String>().replace('`', "");
        assert!(
            screen.contains(&lead),
            "the card does not say what `{value}` looks like:\n{screen}"
        );
    }
    let row = screen
        .lines()
        .find(|l| l.contains("split") && l.contains('▸'))
        .expect("the style in force is on the card");
    assert!(row.contains("← now"), "{row}");
    assert!(
        screen.contains("every edit card, drawn and future"),
        "the card does not say what it reaches:\n{screen}"
    );
    a.key(Key::Up); // split -> unified
    assert_eq!(a.mode_sel, 0);
    assert_eq!(a.key(Key::Enter), None);
    assert!(a.pick.is_none(), "taking a value closes the card");
    assert!(!a.diff_split, "the card set the style");
    let notice = a.notice.clone().unwrap();
    assert!(notice.contains("diff unified"), "{notice}");
}

/// A change reaches the rows already drawn, which is the difference between a setting
/// and a preference for what comes next: the history holds rendered rows, so the whole buffer
/// is stale at the moment the style changes.
#[test]
fn the_diff_verb_sets_the_style_and_redraws_what_is_already_drawn() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed("t1", "c1", "edit"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 64,
            full_bytes: 64,
            spill: None,
            repairs: 0,
            edits: vec![edit_excerpt()],
        },
    )));
    // The diff is the ROW's: the pane draws a call's head only, so the change is drawn by the row
    // that replaces the card - which is what makes the trade between the two cost no line.
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("r1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        5,
        SessionEvent::TranscriptContent {
            item_id: "r1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "edit".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: String::new(),
                edits: vec![edit_excerpt()],
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let split = a.screen(120, 30).join("\n");
    assert!(
        split.contains("1 - fn a() {}"),
        "the two-panel diff is not drawn:\n{split}"
    );
    // The typed name, not the card: the same setting through the same function.
    assert_eq!(a.command("diff unified"), None);
    assert!(!a.diff_split);
    let unified = a.screen(120, 30).join("\n");
    assert!(
        !unified.contains("1 - fn a() {}"),
        "the row already drawn kept its old style:\n{unified}"
    );
    assert!(unified.contains("x();"), "{unified}");
    assert!(unified.contains('+'), "{unified}");
    // A name that is not a style is refused BY NAME, listing the two - the shape `/verbosity`
    // already had, so a typo reads as a refusal and not as silence.
    assert_eq!(a.command("diff sideways"), None);
    let notice = a.notice.clone().unwrap();
    assert!(notice.contains("not a diff style"), "{notice}");
    assert!(
        notice.contains("unified") && notice.contains("split"),
        "the refusal does not name what it would have taken: {notice}"
    );
    assert!(!a.diff_split, "a refusal changed the setting");
    // The spellings the SHARED preference file accepts are taken here too: the file is
    // read by both heads, so a verb with a list of its own would refuse a value the file
    // had already accepted - the same word lands the same way at either door.
    for (typed, want) in [
        ("auto", crate::prefs::DiffPref::Split),
        ("side-by-side", crate::prefs::DiffPref::Split),
        ("single", crate::prefs::DiffPref::Unified),
        ("unified", crate::prefs::DiffPref::Unified),
    ] {
        assert_eq!(
            crate::prefs::DiffPref::parse(typed),
            Some(want),
            "`{typed}` is a spelling the shared file takes"
        );
        a.diff_split = matches!(want, crate::prefs::DiffPref::Unified);
        assert_eq!(a.command(&format!("diff {typed}")), None);
        assert_eq!(
            a.diff_split,
            matches!(want, crate::prefs::DiffPref::Split),
            "`/diff {typed}` did not set what the file's parser says it means"
        );
    }
}

/// The file is named once: a header that names it drops the diff's own name line, and a
/// header that could not name it - a call id in its place - keeps that line, which is
/// what it was added for.
#[test]
fn an_edit_card_names_its_file_once() {
    let count = |rows: &[String]| rows.iter().filter(|l| l.contains("a.rs")).count();
    let named = call_card(
        &edit_row(Some(edit_excerpt())),
        &plain_cfg(120),
        0,
        Fold::Open,
        true,
    );
    assert_eq!(count(&named), 1, "{}", named.join("\n"));

    let mut unnamed_row = edit_row(Some(edit_excerpt()));
    unnamed_row.target = String::new();
    let unnamed = call_card(&unnamed_row, &plain_cfg(120), 0, Fold::Open, true);
    assert_eq!(
        count(&unnamed),
        1,
        "a header with no file keeps the diff's name line:\n{}",
        unnamed.join("\n")
    );

    assert!(header_names_the_file("a.rs", "a.rs"));
    assert!(header_names_the_file("src/a.rs", "/w/src/a.rs"));
    assert!(!header_names_the_file("a.rs", "/w/ba.rs"));
    assert!(!header_names_the_file("", "a.rs"));
}

/// A settled edit row, its result carrying `edit` and the row's payload being the tool's prose -
/// the shape the sweep's first turn left.
fn settled_edit_row(name: &str, payload: &str, edit: letibot_transcript::ToolEditExcerpt) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // The assistant row that proposed the call: the row's header names its target from here.
    a.apply(ServerFrame::Event(env(
        0,
        testing::appended("r0", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TranscriptContent {
            item_id: "r0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "here is the change:".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: name.into(),
                    arguments: format!("{{\"path\": \"{}\"}}", edit.path),
                }],
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        testing::appended("r1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::TranscriptContent {
            item_id: "r1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: name.into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits: vec![edit],
                origin: None,
                media: None,
                ran_ms: Some(3),
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    a
}

/// The sweep's US-52: `Wrote test_calc.py · ok · 3ms · 1 line` for a 28-line file, and `Edited
/// calc.py · 9 lines` for a two-line insertion. rano's count is the PAYLOAD's - one line of prose
/// however long the file - and an edit's payload is not drawn at all, so the header now counts the
/// change: a created file by its length, an edit by what it added and removed.
#[test]
fn an_edit_rows_header_counts_its_change_and_not_the_tools_prose() {
    let file: String = (1..=28)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut wrote = settled_edit_row(
        "write",
        "wrote test_calc.py",
        letibot_transcript::ToolEditExcerpt {
            path: "test_calc.py".into(),
            created: true,
            before_start: 1,
            after_start: 1,
            before_lines: 0,
            after_lines: 28,
            truncated: false,
            before: String::new(),
            after: file,
            note: String::new(),
        },
    );
    let screen = wrote.screen(120, 30);
    let header = screen
        .iter()
        .find(|l| l.contains("Wrote test_calc.py"))
        .unwrap_or_else(|| panic!("no write row:\n{}", screen.join("\n")))
        .clone();
    let plain = without_control_lines(&header);
    assert!(
        plain.contains("· 28 lines"),
        "a 28-line file is not one line of prose: {plain}"
    );

    // The sweep's own edit: two lines inserted into `div` after its `if`, context either side.
    let context = "def div(a, b):\n    if b == 0:\n    return a / b";
    let inserted = "def div(a, b):\n    if b == 0:\n        raise ValueError('b must be non-zero')\n        return None\n    return a / b";
    let mut edited = settled_edit_row(
        "edit",
        "edited calc.py: 9 lines of prose\nabout the edit\nthat nobody reads",
        letibot_transcript::ToolEditExcerpt {
            path: "calc.py".into(),
            created: false,
            before_start: 4,
            after_start: 4,
            before_lines: 7,
            after_lines: 9,
            truncated: false,
            before: context.into(),
            after: inserted.into(),
            note: String::new(),
        },
    );
    let screen = edited.screen(120, 30);
    let header = screen
        .iter()
        .find(|l| l.contains("Edited calc.py"))
        .unwrap_or_else(|| panic!("no edit row:\n{}", screen.join("\n")))
        .clone();
    let plain = without_control_lines(&header);
    assert!(
        plain.contains("· +2 lines"),
        "the header counts the prose, not the two inserted lines: {plain}"
    );
    // And the row is still one row wide: a clause that grew took its columns from the subject.
    assert!(
        visible_width(&plain) <= 120,
        "the rewritten header overflows: {plain}"
    );
}

#[test]
fn an_edit_call_renders_the_two_panel_diff_when_it_is_on() {
    let rows = call_card(
        &edit_row(Some(edit_excerpt())),
        &plain_cfg(120),
        0,
        Fold::Open,
        true,
    );
    let joined = rows.join("\n");
    assert!(
        joined.contains('│'),
        "two panels with a separator: {joined}"
    );
    assert!(
        joined.contains('-') && joined.contains("fn a() {}"),
        "{joined}"
    );
    assert!(joined.contains('+') && joined.contains("x();"), "{joined}");
    // The removed and added first lines share one row - the change reads
    // across - and the two added lines that have no old counterpart get
    // their own rows with an empty left panel.
    assert!(
        rows.iter()
            .any(|r| r.contains('-') && r.contains('+') && r.contains('│')),
        "{joined}"
    );
    assert!(
        rows.iter().filter(|r| r.contains('│')).any(|r| r
            .split_once('│')
            .unwrap()
            .0
            .trim()
            .is_empty()
            && r.contains("x();")),
        "{joined}"
    );
}

/// The toggle is the whole gate: off is a unified diff at any width, on is a split at
/// any width. A narrow pane gets a narrow split, because an edit drawn cramped is still
/// an edit the operator can read, and the width gate's other answer was no diff at all.
#[test]
fn the_diff_toggle_alone_picks_split_or_unified_at_any_width() {
    let off = call_card(
        &edit_row(Some(edit_excerpt())),
        &plain_cfg(120),
        0,
        Fold::Open,
        false,
    );
    let text = off.join("\n");
    assert!(!text.contains('│'), "switched off: {off:?}");
    assert!(
        text.contains("+    x();") || text.contains("+x();"),
        "no unified diff: {off:?}"
    );
    assert!(
        !text.contains("64 B"),
        "the byte count came back instead of a diff: {off:?}"
    );

    // Narrow and switched on: still a split. The panels are cramped; the
    // renderer wraps and degrades, and the change is on the screen.
    let narrow = call_card(
        &edit_row(Some(edit_excerpt())),
        &plain_cfg(80),
        0,
        Fold::Open,
        true,
    );
    let text = narrow.join("\n");
    assert!(text.contains('│'), "narrow pane drew no split: {narrow:?}");
    assert!(
        text.contains("x();"),
        "narrow pane lost the change: {narrow:?}"
    );
}

/// A restarted head still draws the last turn's edit panels: the excerpt rides
/// `ToolFinished`, the snapshot's turn carries the calls, and `App::load` seeds
/// `call_edits` from it. This row carries no excerpt, so the map is the only carrier.
#[test]
fn a_restarted_head_still_draws_the_last_turns_edit_panels() {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    hub.publish(testing::proposed("t1", "c1", "edit"));
    hub.publish(SessionEvent::ToolStarted {
        turn_id: "t1".into(),
        call_id: "c1".into(),
        name: "edit".into(),
        access: "write".into(),
        holds: None,
    });
    hub.publish(SessionEvent::ToolFinished {
        turn_id: "t1".into(),
        call_id: "c1".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload_digest: "fnv1a:1".into(),
        inline_bytes: 12,
        full_bytes: 12,
        spill: None,
        repairs: 0,
        edits: vec![edit_excerpt()],
    });
    hub.publish(testing::appended("s.1", "tool_result"));
    hub.record_item(
        "s.1",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "edit".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "done".into(),
            // A row from before the field existed: the seeded map is the
            // only carrier here, which is the point of this test.
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    hub.publish(testing::turn_finished("t1"));

    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    // The operator watches tool output open; the fold is a preference, not
    // the bug. The bug is the excerpt the snapshot carried and the head
    // dropped.
    a.tools = Fold::Open;

    let screen = a.screen(120, 40).join("\n");
    assert!(
        screen.contains("x();"),
        "the edit's after-side must render after a restart:\n{screen}"
    );
}

/// A resumed daemon's rows draw their panels with no turn on the wire: the seed needs
/// the snapshot's turn, and a daemon resumed from the store publishes none, so the row
/// carries the excerpt itself - no turn, no event, no map.
#[test]
fn a_row_from_a_resumed_daemon_draws_its_panel_without_a_turn() {
    let hub = Hub::new("s");
    // Rows only, as a resumed daemon's republish() emits them: no
    // TurnStarted, no ToolStarted, no ToolFinished. The store has the
    // transcript, and the excerpt rides the row.
    hub.publish(testing::appended("s.1", "tool_result"));
    hub.record_item(
        "s.1",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "edit".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "done".into(),
            edits: vec![edit_excerpt()],
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );

    let mut a = app();
    let snap = hub.snapshot();
    assert!(
        snap.turn.is_none(),
        "a resumed daemon's snapshot has no turn"
    );
    a.apply(hello("s", vec![brief("s", "one", false)], snap));
    a.tools = Fold::Open;

    let screen = a.screen(120, 40).join("\n");
    assert!(
        screen.contains("x();"),
        "the edit's after-side must render from the row alone:\n{screen}"
    );
}

/// A split row must not exceed the frame: the turn block steps the whole card in by the
/// activity indent after the card has rendered, so a diff built for the body width leaves
/// the frame too wide and loses the panel's tail at the terminal edge.
#[test]
fn the_split_diff_fits_after_the_indent_the_caller_applies() {
    let w = 209; // a 211-column terminal minus the gutter
    let e = letibot_sessionlog::event::ToolEdit {
        before: format!("{}\n", "y".repeat(300)),
        after: format!("{}\n", "x".repeat(300)),
        before_lines: 1,
        after_lines: 1,
        ..edit_excerpt()
    };
    let cfg = plain_cfg(w);
    let rows = step_in(
        call_card(&edit_row(Some(e)), &cfg, 0, Fold::Open, true),
        activity_indent(w),
    );
    let joined = rows.join("\n");
    assert!(
        rows.iter().all(|r| r.chars().count() <= w),
        "a diff row outgrew the frame the card is drawn in: {joined}"
    );
    // And the width was not paid for by the content: both panels wrap
    // their long line whole, so the change is on the screen, not cut.
    assert_eq!(joined.matches('x').count(), 300, "{joined}");
    assert_eq!(joined.matches('y').count(), 300, "{joined}");
}

#[test]
fn a_created_file_renders_as_all_right_panel_and_a_cap_says_so() {
    let created = letibot_sessionlog::event::ToolEdit {
        created: true,
        before: String::new(),
        before_lines: 0,
        ..edit_excerpt()
    };
    let rows = call_card(
        &edit_row(Some(created)),
        &plain_cfg(120),
        0,
        Fold::Open,
        true,
    );
    let body: Vec<&str> = rows
        .iter()
        .filter(|r| r.contains('│'))
        .map(String::as_str)
        .collect();
    assert!(!body.is_empty(), "{rows:?}");
    for r in &body {
        let (left, _right) = r.split_once('│').unwrap();
        assert!(left.trim().is_empty(), "created: no left panel: {r:?}");
    }

    let capped = letibot_sessionlog::event::ToolEdit {
        truncated: true,
        ..edit_excerpt()
    };
    let rows = call_card(
        &edit_row(Some(capped)),
        &plain_cfg(120),
        0,
        Fold::Open,
        true,
    );
    assert!(
        rows.iter().any(|r| r.contains("the excerpt was capped")),
        "{rows:?}"
    );
}

/// The verb decides the HEADER; the pair decides the BODY: a `bash` call that rewrites a
/// file carries both sides deliberately, so a gate on the name drew the note and no diff.
/// A call draws a panel for the pair it holds and is still drawn under its own verb.
#[test]
fn a_call_draws_a_panel_for_the_pair_it_carries_and_never_for_one_it_does_not() {
    // No pair, whatever the verb: no panel.
    let mut row = edit_row(None);
    row.name = "grep".into();
    let rows = call_card(&row, &plain_cfg(120), 0, Fold::Open, true);
    assert!(!rows.join("\n").contains('│'), "{rows:?}");

    // A pair on a call whose verb is not an edit - the shape `bash` arrives in - draws it,
    // and the header still says what the call was rather than claiming `Edited`.
    let mut row = edit_row(Some(edit_excerpt()));
    row.name = "bash".into();
    row.target = "python3 - <<'PYEOF' …".into();
    let rows = call_card(&row, &plain_cfg(120), 0, Fold::Open, true);
    let text = rows.join("\n");
    assert!(text.contains('│'), "no panel for the pair: {rows:?}");
    assert!(
        text.contains("x();"),
        "the change is not on screen: {rows:?}"
    );
    assert!(
        text.contains("Ran"),
        "the verb is still the call's own: {rows:?}"
    );
}

#[test]
fn the_live_event_path_feeds_the_two_panel_view() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed("t1", "c1", "edit"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 64,
            full_bytes: 64,
            spill: None,
            repairs: 0,
            edits: vec![edit_excerpt()],
        },
    )));
    // The diff is the ROW's: the pane draws a call's head only, so the change is drawn by the row
    // that replaces the card - which is what makes the trade between the two cost no line.
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("r1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        5,
        SessionEvent::TranscriptContent {
            item_id: "r1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "edit".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: String::new(),
                edits: vec![edit_excerpt()],
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    // The diff body, not the byte-count fallback: the added line is on
    // the screen. (The screen always contains `│` - the composer's box  -
    // so the separator proves nothing; the code does.)
    assert!(screen.contains("x();"), "{screen}");
    assert!(screen.contains("fn a() {}"), "{screen}");
    // And the setting the pane flips is the one the card reads: off, the
    // same change is drawn as a unified diff - signed, still there.
    flip_diff_view(&mut a);
    let screen = a.screen(120, 24).join("\n");
    assert!(screen.contains("x();"), "{screen}");
    assert!(screen.contains("+"), "{screen}");
    assert!(
        !screen.contains("64 B"),
        "the byte count came back: {screen}"
    );
}

/// The settled row draws the diff, folded and open, and keeps drawing it after the next
/// turn starts: the live card is replaced the moment the result row lands, so a diff drawn
/// only there exists for the gap between `ToolFinished` and `TranscriptAppended`.
#[test]
fn a_settled_edit_row_draws_the_diff_and_keeps_it_across_turns() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed("t1", "c1", "edit"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 64,
            full_bytes: 64,
            spill: None,
            repairs: 0,
            edits: vec![edit_excerpt()],
        },
    )));
    // The transcript takes the call over: the row lands, then its body.
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("t1.r1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
            5,
            SessionEvent::TranscriptContent {
                item_id: "t1.r1".into(),
                item: Box::new(TranscriptItem::ToolResult {
                    call_id: "c1".into(),
                    name: "edit".into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: "a.rs: 1 replacement(s). lines 1-3\n\n     1| fn a() {\n     2|     x();\n     3| }\n".into(),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    ran_ms: None,
                    decision: None, blobs: Vec::new(),
                }),
            },
        )));
    let screen = a.screen(120, 30).join("\n");
    assert!(
        screen.contains("x();"),
        "settled row lost the diff:\n{screen}"
    );
    assert!(
        !screen.contains("1 replacement(s)"),
        "the tool's prose was drawn instead of the diff:\n{screen}"
    );

    // The next turn takes the pane away; the settled row still has its pair.
    a.apply(ServerFrame::Event(env(6, testing::turn_started("t2"))));
    let screen = a.screen(120, 30).join("\n");
    assert!(
        screen.contains("x();"),
        "the diff vanished when the next turn started:\n{screen}"
    );

    // Narrow: unified, and still the change.
    let screen = a.screen(80, 30).join("\n");
    assert!(
        screen.contains("x();"),
        "narrow settled row lost the change:\n{screen}"
    );
    // The toggle reaches the settled row too, not only the live pane.
    let split = a.screen(120, 30).join("\n");
    assert!(
        split.contains('│') && split.contains("1 - fn a() {}"),
        "{split}"
    );
    flip_diff_view(&mut a);
    let unified = a.screen(120, 30).join("\n");
    assert!(
        unified.contains("-fn a() {}") || unified.contains("- fn a() {}"),
        "{unified}"
    );
    assert!(
        !unified.contains("1 - fn a() {}                                          │"),
        "still split after the flip:\n{unified}"
    );
    if std::env::var("LETIBOT_SHOW").is_ok() {
        eprintln!("=== 120 unified ===\n{unified}");
    }
}

/// Ctrl+O guards the command, not the turn: the gate asked whether the TURN was running,
/// and a terminal turn state can still hold a call the daemon is executing - so a
/// `Running` card was refused a promotion it should have had.
#[test]
fn ctrl_o_promotes_a_running_command_even_after_the_turn_went_terminal() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(0, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        1,
        testing::proposed("t1", "c1", "bash"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    // Mid-call, with the turn still running: promote, as it always did.
    assert_eq!(a.key(Key::CtrlO), Some(Action::Promote));

    // Now the turn goes terminal with the call still executing - the state the
    // `TurnFinished` arm's own comment describes, and which the engine reaches
    // on every interrupt path.
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::TurnInterrupted {
            turn_id: "t1".into(),
            reason: "steering_urgent".into(),
            partial_kept: false,
            park: None,
        },
    )));
    // Two different questions: the turn is terminal - nothing is generating - and the head
    // is still BUSY, because the call the daemon is executing belongs to it. Every gate that
    // asked the state name for "is the model working" got `false` here.
    assert!(!a.turn_generating(), "the turn is terminal");
    assert!(a.turn_busy(), "and the head is still working on its call");
    assert!(
        a.running_call().is_some(),
        "and the command is still running"
    );
    assert_eq!(
        a.key(Key::CtrlO),
        Some(Action::Promote),
        "the command is what gets promoted, so the command is what is asked about"
    );
}

/// Ctrl+O on a call whose tool does not consume the promote flag: the flag would sit
/// until the NEXT `bash` call took it by mistake, so the move is refused here, in one line, and
/// no `Promote` is sent. A running `digest` is the other tool that can be moved.
#[test]
fn ctrl_o_on_a_call_that_cannot_be_moved_says_so_and_sends_nothing() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(0, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        1,
        testing::proposed("t1", "c1", "read"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "read".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    assert_eq!(
        a.key(Key::CtrlO),
        None,
        "the promote flag is not sent to a tool that would not take it"
    );
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("cannot be moved to the background")),
        "the refusal is one line, and it names the call: {:?}",
        a.notice
    );
    // A running digest CAN be moved: its fold carries the remaining parts to a job.
    let mut b = app();
    b.apply(ServerFrame::Event(env(0, testing::turn_started("t1"))));
    b.apply(ServerFrame::Event(env(
        1,
        testing::proposed("t1", "c1", "digest"),
    )));
    b.apply(ServerFrame::Event(env(
        2,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "digest".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    assert_eq!(
        b.key(Key::CtrlO),
        Some(Action::Promote),
        "a running digest's fold is a movable call, as a command is"
    );
}

/// A grep that matched nothing: its payload restates the reason the row already prints, and the
/// fold's count skips that line the way the drawn row does, so a two-line rest is not called three.
#[test]
fn a_folded_rows_rest_skips_the_reason_the_row_already_prints() {
    let why = "`a|b` does not occur in the 1 file(s) searched";
    let it = letibot_sessionlog::view::SnapshotItem {
        item_id: "t1.r1".into(),
        kind: "tool_result".into(),
        ledger_head: String::new(),
        ts: 0,
        item: Some(TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "grep".into(),
            outcome: letibot_transcript::ToolOutcome::Abstained { reason: why.into() },
            payload: format!("tool: grep\nreason: {why}\nsearched 1 file(s)\nrelaxations tried\n"),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        }),
        citations: Vec::new(),
    };
    assert_eq!(crate::ui::folded_rest(&it, 40), 2);
}

/// A `write` over a file that already held exactly that content: the tool wrote nothing, so the
/// card does not say `Wrote` - and the reason it gives is on the row without `/t`, folded or not.
#[test]
fn a_write_that_changed_nothing_says_unchanged_and_shows_its_reason() {
    const PATH: &str = "/build/orafuzz/fix/workspace.conf";
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("s.0", "assistant"),
    )));
    // The row that carries the call's target: a result row names only its call, so the path a
    // card is titled with arrives with the narration that proposed it.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "write".into(),
                    arguments: format!("{{\"path\": \"{PATH}\", \"content\": \"x\"}}"),
                }],
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        3,
        testing::proposed_on("t1", "c1", "write", PATH),
    )));
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("s.1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        5,
        SessionEvent::TranscriptContent {
            item_id: "s.1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "write".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                // The runtime's own rendering of the no-op: the note, then the sentence saying
                // why nothing was written.
                payload: format!(
                    "[note] no write was performed, so nothing that watches this file was woken.\n\
                     `{PATH}` already has exactly that content; the file was not touched.\n"
                ),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));

    assert_eq!(a.tools, Fold::Folded, "the fold this is measured folded at");
    let folded = a.screen(120, 40).join("\n");
    assert!(
        folded.contains(&format!("▸ Unchanged {PATH}")),
        "the verb says what happened:\n{folded}"
    );
    assert!(
        !folded.contains("Wrote"),
        "and it does not say Wrote:\n{folded}"
    );
    assert!(
        folded.contains("already has exactly that content"),
        "the reason is on the row without /t:\n{folded}"
    );

    a.tools = Fold::Open;
    a.refold();
    let open = a.screen(120, 40).join("\n");
    assert!(
        open.contains(&format!("Unchanged {PATH}"))
            && open.contains("already has exactly that content"),
        "open, the same verb and the same reason:\n{open}"
    );
    assert!(
        open.contains("nothing that watches this file was woken"),
        "and the note the tool sent is not thrown away:\n{open}"
    );
}

/// The reason the tool gives for the refused rows: `todo_write`'s own words for a field the daemon
/// decides, which is what made the operator's card say the same thing twice.
const REFUSED: &str = "entry 1 has an unknown field `by`";

/// The exchange the two card tests below are about: an assistant row that asked `todo_write` for two
/// rows, one of them carrying a field the tool refuses, and its result row with `payload` - the
/// refusal and the tool's own guidance, and never the rows themselves.
fn asked_two_rows(a: &mut App, payload: String) {
    a.apply(ServerFrame::Event(env(0, testing::turn_started("t1"))));
    shell_row(
        a,
        1,
        "s.a1",
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "todo_write".into(),
                arguments: r#"{"todos":[{"content":"FIX THE CARD","status":"pending","by":"agent"},{"content":"FILE THE ROW","status":"in_progress"}]}"#.into(),
            }],
            truncated: false,
        },
    );
    shell_row(
        a,
        3,
        "s.t1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "todo_write".into(),
            outcome: letibot_transcript::ToolOutcome::Failed {
                reason: REFUSED.into(),
            },
            payload,
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a.apply(ServerFrame::Event(env(5, testing::turn_finished("t1"))));
}

/// A failed `todo_write` card says the refusal once and lists the rows the call carried under it.
/// The seam, the key and the pointer keep ONE rule: the `+N lines` is what `folded_rest` counts, so
/// `ctrl-v opens it` lights the hand and a click opens the same window the key does.
#[test]
fn a_failed_todo_write_card_says_the_refusal_once_and_lists_the_rows_it_asked_for() {
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    asked_two_rows(
        &mut a,
        format!(
            "outcome: failed — {REFUSED}\n**`by` is not yours to send**: the daemon decides \
             it.\nRemove it and send the call again.\n"
        ),
    );
    let screen = a.screen(120, 40);
    let rows: Vec<String> = screen
        .iter()
        .map(|l| crate::app::keyhints::cells(l).into_iter().collect())
        .collect();
    let said = rows.iter().filter(|l| l.contains("unknown field")).count();
    assert_eq!(
        said,
        1,
        "the refusal is on the card once, not once under the header and once again as the \
         envelope's own line:\n{}",
        rows.join("\n")
    );
    assert!(
        !rows.iter().any(|l| l.contains("outcome:")),
        "the envelope's `outcome:` key is the header's word, and is not drawn:\n{}",
        rows.join("\n")
    );
    // The rows the call asked for. They are nowhere in the payload - the result row has the
    // refusal and the tool's guidance, and the rows are on the assistant row above.
    assert!(
        rows.iter()
            .any(|l| l.contains("asked for 2 rows in `todos`:")),
        "the card names the list it refused:\n{}",
        rows.join("\n")
    );
    for want in ["· FIX THE CARD [pending]", "· FILE THE ROW [in_progress]"] {
        assert!(
            rows.iter().any(|l| l.contains(want)),
            "`{want}` is on the card without a key pressed:\n{}",
            rows.join("\n")
        );
    }
    // One rule for the seam, the key and the pointer: the count the card shows is the count the
    // pointer is lit from. Red without `folded_rest` applying the head's own filter too - there the
    // seam says one line and `folded_rest` counts two, and the hand promises a window the seam did
    // not say is there.
    let seam = rows
        .iter()
        .find(|l| l.contains("ctrl-v opens it"))
        .expect("the card still has a rest under a seam");
    let shown = seam
        .split('+')
        .nth(1)
        .map(|r| {
            r.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|n| n.parse::<usize>().ok())
        .expect("the seam counts its lines");
    let row = a
        .items
        .iter()
        .find(|it| it.item_id == "s.t1")
        .expect("the result row");
    assert_eq!(
        shown,
        crate::ui::folded_rest(row, a.cfg.budget.body_lines),
        "the `+N lines` on the seam is the rest the pointer and `ctrl-v` are lit from"
    );
    // And the click does what the card offers: the same window `ctrl-v` opens.
    let (_, y) = find(&rows, "todo_write");
    a.key(Key::Hover { x: 6, y });
    a.screen(120, 40);
    assert_eq!(
        a.take_pointer(),
        Some(true),
        "the hand is over the card that says `ctrl-v opens it`"
    );
    a.key(Key::Click { x: 6, y });
    assert!(
        a.payload_window_open(),
        "a click on the card opens its payload, the act the seam offers"
    );
    assert_eq!(a.payload_sel.as_deref(), Some("s.t1"));
    a.key(Key::Esc);
    assert!(!a.payload_window_open());
    a.key(Key::CtrlV);
    assert!(
        a.payload_window_open(),
        "and the key opens the same window the click did"
    );
}

/// The other side of that one rule: a card with nothing under a seam offers no key and lights
/// no hand, because the hand is a promise that the click opens something. Red without the head's
/// filter in `folded_rest` - the card drops the envelope's line and the count keeps it, so the card
/// offers nothing while the pointer still says there is a window behind it.
#[test]
fn a_card_with_nothing_under_its_seam_lights_no_hand() {
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    asked_two_rows(
        &mut a,
        format!(
            "outcome: failed — {REFUSED}\n**`by` is not yours to send**: the daemon decides it.\n"
        ),
    );
    let screen = a.screen(120, 40);
    let rows: Vec<String> = screen
        .iter()
        .map(|l| crate::app::keyhints::cells(l).into_iter().collect())
        .collect();
    assert!(
        !rows.iter().any(|l| l.contains("ctrl-v opens it")),
        "the card shows its whole payload, so it offers no key:\n{}",
        rows.join("\n")
    );
    let (_, y) = find(&rows, "todo_write");
    a.key(Key::Hover { x: 6, y });
    a.screen(120, 40);
    assert_ne!(
        a.take_pointer(),
        Some(true),
        "no seam, no hand: the card has nothing to open:\n{}",
        rows.join("\n")
    );
    a.key(Key::Click { x: 6, y });
    assert!(
        !a.payload_window_open(),
        "and a click opens nothing, the way the card offers nothing"
    );
}

/// Where `needle` starts on the screen, as (x, y) in terminal cells.
fn find(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate() {
        if let Some(x) = l.find(needle) {
            let x = l[..x].chars().count();
            return (x as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", screen.join("\n"));
}

// ----------------------------------------------------------------- the text a call carried and the row
// could not show: a brief sent to a child, a message sent to one already running.

/// A brief long enough for no header to hold, with a last sentence a cut line could never reach. Well
/// above `PROSE_MIN_CHARS`, the floor the row answers at.
const BRIEF: &str = "You are picking up a review the first pass left two gaps in. The first is that the \
tail plan drops an item bigger than its whole allowance instead of shrinking the allowance, and the \
second is that the summary turn opens reasoning the template never closes. Fix both in the branch you \
are given, re-run the fold tests, and tell me which of them you had to change and why you had to.";

/// One session's conversation holding a single call and its result, as the daemon hands them over: the
/// assistant row carrying the call, then the tool result the row is drawn from.
fn with_call(name: &str, arguments: &str) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c1".into(),
                name: name.into(),
                arguments: arguments.into(),
            }],
            truncated: false,
        },
    );
    shell_row(
        &mut a,
        3,
        "s.1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: name.into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "the child took it\n".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a
}

/// The arguments of a message to a child: the prose under `text`, the child under `task`.
fn a_message_to(task: &str, text: &str) -> String {
    format!(
        "{{\"task\":\"{task}\",\"text\":{}}}",
        serde_json::json!(text)
    )
}

/// A call whose arguments carry prose says what its row cut: how big the text is, and the two doors
/// onto it. The row keeps what it always said above the clause.
#[test]
fn a_call_whose_arguments_are_prose_says_its_row_cut_them_short() {
    let mut a = with_call("task_message", &a_message_to("fold-tests", BRIEF));
    let glass = a.screen(110, 30).join("\n");
    // The size the clause states is the size of the text the popup holds, read off the same function
    // that drew it - the prose plus the rest of the call under it, which is what the door opens.
    let at = a
        .items
        .iter()
        .rposition(|it| matches!(it.item, Some(TranscriptItem::ToolResult { .. })))
        .expect("the call's result row");
    let brief = crate::ui::transcript::tool_result::call_brief(&a.items, at)
        .expect("a row whose arguments are prose has a brief to open");
    let clause = crate::ui::transcript::tool_result::call_clause(brief.text.chars().count());
    assert!(
        super::redcard::holds(&glass, &clause),
        "the row says nothing about the text it cut:\n{glass}"
    );
    assert_eq!(
        a.brief_rows.len(),
        1,
        "the clause is one row and its own door: {:?}",
        a.brief_rows
    );
    assert!(
        glass.contains("ok"),
        "the row lost the outcome it always showed:\n{glass}"
    );
}

/// The clause's own row is the door: a click on it holds every word the call carried, with the rest of
/// the call under them.
#[test]
fn a_click_on_that_clause_opens_the_whole_of_what_the_call_carried() {
    let mut a = with_call("task_message", &a_message_to("fold-tests", BRIEF));
    a.screen(110, 30);
    let (y, _) = a.brief_rows[0];
    a.key(Key::Click { x: 10, y: y as u16 });
    assert!(
        a.diff_popup.is_some(),
        "a click on the clause opened nothing"
    );
    let whole = super::redcard::popup_text(&mut a);
    assert!(
        super::redcard::holds(&whole, BRIEF),
        "the popup does not hold every word:\n{whole}"
    );
    assert!(
        super::redcard::holds(&whole, "task: fold-tests"),
        "the call's other argument is not under the text:\n{whole}"
    );
}

/// `alt-t` is the same door with hands on the keyboard.
#[test]
fn alt_t_opens_the_same_text_from_the_keyboard() {
    let mut a = with_call("task_message", &a_message_to("fold-tests", BRIEF));
    a.screen(110, 30);
    a.key(Key::AltT);
    assert!(
        a.diff_popup.is_some(),
        "alt-t opened nothing where a row promised it"
    );
    assert!(super::redcard::holds(
        &super::redcard::popup_text(&mut a),
        BRIEF
    ));
}

/// A `bash` command is prose too and nobody is asked to read it: the verbs this covers are the ones
/// whose arguments are a message to somebody.
#[test]
fn a_call_that_is_not_one_of_the_child_verbs_draws_no_clause() {
    let mut a = with_call(
        "bash",
        &format!("{{\"command\":{}}}", serde_json::json!(BRIEF)),
    );
    let glass = a.screen(110, 30).join("\n");
    assert!(
        !glass.contains("chars of it"),
        "a bash command grew a clause:\n{glass}"
    );
    assert!(
        a.brief_rows.is_empty(),
        "and a door with it: {:?}",
        a.brief_rows
    );
}

/// Short text was never cut, so the row makes no promise and `alt-t` has nothing to open.
#[test]
fn a_short_message_to_a_child_draws_no_clause_and_alt_t_says_so() {
    let mut a = with_call(
        "task_message",
        &a_message_to("fold-tests", "carry on where you left off"),
    );
    let glass = a.screen(110, 30).join("\n");
    assert!(
        !glass.contains("chars of it"),
        "a text that fit grew a clause:\n{glass}"
    );
    a.key(Key::AltT);
    assert!(
        a.diff_popup.is_none(),
        "alt-t opened a popup over a call that cut nothing"
    );
    assert!(
        a.notice.clone().unwrap_or_default().contains("no call"),
        "and it said nothing either: {:?}",
        a.notice
    );
}

/// A bash row's title is the command the shell ran, not its JSON escaping.
#[test]
fn a_bash_call_whose_command_has_quotes_and_backslashes_is_titled_unescaped() {
    let cmd = r#"grep -rn "command\b" crates/harnessd/src/skills_offer.rs"#;
    let args = serde_json::json!({ "command": cmd }).to_string();
    let mut a = with_call("bash", &args);
    let glass = a.screen(160, 30).join("\n");
    let title = glass
        .lines()
        .find(|l| l.contains(" Ran "))
        .unwrap_or_else(|| panic!("no bash row:\n{glass}"));
    assert!(
        title.contains(cmd),
        "the row title escaped the command: {title:?}"
    );
    assert!(
        !title.contains(r#"\"command"#),
        "the row title carries JSON escapes: {title:?}"
    );
}

/// A call the daemon has not started is not `Running`. A queued call says what holds it
/// with the empty marker, and only a started one is Running.
#[test]
fn a_queued_call_is_not_titled_running() {
    let mut a = app();
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        testing::proposed_on("t1", "c1", "bash", "\"ssh root@host\""),
    )));
    a.apply(ServerFrame::Event(env_at(
        3,
        1_000,
        SessionEvent::ToolProgress {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            note: "queued behind digest".into(),
        },
    )));
    let queued = a.screen(120, 24).join("\n");
    assert!(
        queued.contains("queued behind digest"),
        "the card says what the call waits behind:\n{queued}"
    );
    assert!(
        !queued.contains("Running"),
        "a call that has not started is not running:\n{queued}"
    );
    assert!(
        queued.contains('\u{25cb}'),
        "the not-yet-started marker is the empty circle:\n{queued}"
    );
    a.apply(ServerFrame::Event(env_at(
        4,
        1_100,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    let running = a.screen(120, 24).join("\n");
    assert!(
        running.contains("Running \"ssh root@host\""),
        "the call is Running only once it started:\n{running}"
    );
}

/// A mounted MCP tool's id is not a phrase a person reads, so its row wears the tool's own words
/// and keeps the exact id for the expanded row - the split the head-api fence makes too, where
/// `label` is the glance and `name` is the fact.
#[test]
fn an_mcp_tool_row_is_drawn_in_words_and_keeps_its_id_in_the_details() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("i1", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "i1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "mcp__github__create_issue".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "issue 6281 opened".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    let folded = a.screen(120, 24).join("\n");
    assert!(
        folded.contains("Create Issue"),
        "the row names the tool in its own words:\n{folded}"
    );
    assert!(
        !folded.contains("mcp__github__create_issue"),
        "the id is the detail, not the glance:\n{folded}"
    );
    a.tools = Fold::Open;
    a.refold();
    let open = a.screen(120, 24).join("\n");
    assert!(
        open.contains("mcp__github__create_issue"),
        "the unfolded row still says which tool it is, exactly:\n{open}"
    );
    assert!(
        open.contains("Create Issue"),
        "opening the row does not take the word away:\n{open}"
    );
}

/// A leticode room tool called from inside Claude Code answers in the bridge's JSON. Folded, the
/// row says what happened in one line; `/t` shows the JSON.
#[test]
fn a_leticode_room_tools_json_answer_is_drawn_as_one_line() {
    let said = r#"{"type":"said","id":"cc-81112-1","message":{"seq":4137,"ts":1,"room":"host","author":"mac-build-with-claude-de@mac1","kind":"session","text":"hello"},"woke":["letibot@lab2x1"]}"#;
    let inbox = r#"{"type":"inbox","rows":[{"seq":1,"room":"host","text":"a"},{"seq":2,"room":"host","text":"b"}]}"#;
    let mut a = app();
    for (n, (id, name, payload)) in [
        ("i1", "mcp__plugin_leticode_leticode__room_say", said),
        ("i2", "mcp__plugin_leticode_leticode__room_inbox", inbox),
    ]
    .into_iter()
    .enumerate()
    {
        let seq = 2 * n as u64 + 1;
        a.apply(ServerFrame::Event(env(
            seq,
            testing::appended(id, "tool_result"),
        )));
        a.apply(ServerFrame::Event(env(
            seq + 1,
            SessionEvent::TranscriptContent {
                item_id: id.into(),
                item: Box::new(TranscriptItem::ToolResult {
                    call_id: format!("c{n}"),
                    name: name.into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: payload.into(),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    ran_ms: None,
                    decision: None,
                    blobs: Vec::new(),
                }),
            },
        )));
    }
    let folded = a.screen(160, 24).join("\n");
    assert!(
        folded.contains("said #4137 in [host], woke: letibot@lab2x1"),
        "the say is one line:\n{folded}"
    );
    assert!(
        folded.contains("inbox: 2 rows"),
        "the inbox is counted:\n{folded}"
    );
    assert!(
        !folded.contains(r#"{"type""#),
        "no raw JSON on the folded rows:\n{folded}"
    );
    a.tools = Fold::Open;
    a.refold();
    let open = a.screen(160, 40).join("\n");
    assert!(
        open.contains(r#""type":"said""#),
        "/t shows the JSON:\n{open}"
    );
}

/// The live card and the settled row are one call: the word is chosen from the same table, so it
/// does not change when the call finishes.
#[test]
fn a_running_mcp_call_is_named_in_the_same_words_as_its_row() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::proposed("t1", "c1", "mcp__github__create_issue"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "mcp__github__create_issue".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("Create Issue"),
        "a call still running is named in words too:\n{screen}"
    );
    assert!(
        !screen.contains("mcp__github__create_issue"),
        "the live card is not a place to read an id either:\n{screen}"
    );
}
