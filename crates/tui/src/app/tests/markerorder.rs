//! A round's counts (`[n tool calls, m thinking lines]`) are drawn after its reply, never above
//! it or backfilled.

use super::*;

fn conversation() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a
}

fn said(a: &mut App, seq: u64, id: &str, text: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::appended(id, "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::Assistant {
                text: text.into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    )));
}

fn result(a: &mut App, seq: u64, id: &str, call: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::proposed_on("t1", call, "bash", "\"cargo test\""),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: call.into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "d".into(),
            inline_bytes: 1,
            full_bytes: 1,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        seq + 2,
        testing::appended(id, "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 3,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: call.into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "ok".into(),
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

fn line_of(screen: &[String], needle: &str) -> usize {
    screen
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", screen.join("\n")))
}

/// Work after the model's reply is drawn after it, and the marker above keeps its own count.
#[test]
fn work_after_a_reply_is_drawn_below_it_and_not_folded_into_the_run_above() {
    let mut a = conversation();
    said(&mut a, 2, "s.0", "Looking:");
    result(&mut a, 4, "s.1", "c1");
    said(&mut a, 8, "s.2", "here is what I found:");
    // The next round's call, in flight.
    a.apply(ServerFrame::Event(env(
        10,
        testing::proposed_on("t1", "c2", "bash", "\"cargo build\""),
    )));
    let screen = a.screen(120, 30);
    let text = screen.join("\n");
    let reply = line_of(&screen, "here is what I found:");
    let above = line_of(&screen, "Looking:");
    let marker = screen
        .iter()
        .position(|l| l.contains("[1 tool call]"))
        .unwrap_or_else(|| panic!("the marker above is missing:\n{text}"));
    assert!(
        marker > above && marker < reply,
        "the marker above keeps its own one call on a row of its own:\n{text}"
    );
    assert!(
        screen[marker - 1].trim().is_empty() && screen[marker + 1].trim().is_empty(),
        "the marker above has no blank line each side:\n{text}"
    );
    let live = screen
        .iter()
        .rposition(|l| l.contains("tool call"))
        .expect("the work in flight is drawn");
    assert!(
        live >= reply,
        "the work in flight is at or below the reply:\n{text}"
    );
    assert_ne!(live, above, "and not folded into the marker above:\n{text}");
}

/// While the reply is still streaming, the counts sit ABOVE it - where the thinking happened, not
/// under the answer it preceded.
#[test]
fn the_live_counts_sit_above_the_reply_that_is_streaming() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Text,
            text: "Now I will run the build:".into(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        3,
        testing::proposed_on("t1", "c1", "bash", "\"cargo build\""),
    )));
    let screen = a.screen(120, 30);
    let text = screen.join("\n");
    let reply = line_of(&screen, "Now I will run the build:");
    let marker = line_of(&screen, "tool call");
    assert!(
        marker < reply,
        "the counts are not above the streaming reply:\n{text}"
    );
    assert_eq!(
        reply,
        marker + 1,
        "the answer is not the line directly under the counts:\n{text}"
    );
    assert!(
        marker > 0 && screen[marker - 1].trim().is_empty(),
        "the air above the counts is gone:\n{text}"
    );
}

/// A row landing in a later round of a run re-counts the marker the run's first round drew: the
/// marker sits on an earlier round's prose line, and a landing row rebuilt only from its own
/// round's head left the number stale until something unrelated rebuilt the line.
#[test]
fn a_row_landing_later_in_a_run_recounts_its_marker_at_once() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let mut seq = 1;
    let mut row = |a: &mut App, id: &str, kind: &str, item: TranscriptItem| {
        a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
        a.apply(ServerFrame::Event(env(
            seq + 1,
            SessionEvent::TranscriptContent {
                item_id: id.into(),
                item: Box::new(item),
            },
        )));
        seq += 2;
    };
    let assistant = |text: &str| TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    };
    let result = |call: &str| TranscriptItem::ToolResult {
        call_id: call.into(),
        name: "bash".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: "ok".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    row(&mut a, "s.0", "assistant", assistant("Looking:"));
    row(&mut a, "s.1", "tool_result", result("c1"));
    // The second round: a call-only assistant row (no prose), and its result.
    row(&mut a, "s.2", "assistant", assistant(""));
    row(&mut a, "s.3", "tool_result", result("c2"));
    // The marker stands at the foot in a row the frame keeps for it (`App::marker_row`), at the
    // conversation's left edge - it is NOT glued to the sentence above it, which is what put the
    // counts wherever that line ended.
    let marker = |screen: &[String]| -> String {
        screen
            .iter()
            .find(|l| l.contains("tool calls") || l.contains("thinking"))
            .cloned()
            .unwrap_or_default()
    };
    let screen = a.screen(120, 30);
    let line = marker(&screen);
    assert!(line.contains("[2 tool calls]"), "the premise: {line}");
    assert!(
        !screen
            .iter()
            .find(|l| l.contains("Looking:"))
            .unwrap()
            .contains('['),
        "the marker is glued to the sentence above it:\n{}",
        screen.join("\n")
    );
    // A later round's thinking lands - no turn is live, so nothing but the row can move it.
    row(&mut a, "s.4", "assistant", assistant(""));
    row(
        &mut a,
        "s.5",
        "reasoning",
        TranscriptItem::Reasoning {
            text: "one more look".into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    let screen = a.screen(120, 30);
    let line = marker(&screen);
    assert!(
        line.contains("thinking"),
        "the marker counts the row that landed, at once: {line}"
    );
}

/// The live marker clicks before its turn is sealed: a click on the pane's `thinking` clause shows
/// the thinking, on its `tool call` clause the call in flight, and the same clause again puts it
/// back.
#[test]
fn the_live_marker_clicks_before_the_turn_is_sealed() {
    let mut a = conversation();
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Reasoning,
            text: "first I should look at the build log\nthen decide".into(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        3,
        testing::proposed_on("t1", "c1", "bash", "\"cargo build --release\""),
    )));
    let screen = a.screen(120, 30);
    let text = screen.join("\n");
    assert!(
        !text.contains("look at the build log"),
        "hidden by the rung: {text}"
    );
    let y = line_of(&screen, "thinking line");
    let row: Vec<char> = crate::app::keyhints::cells(&screen[y]);
    let line: String = row.iter().collect();
    let x = line.find("thinking").expect("the clause") as u16;
    a.key(Key::Click { x, y: y as u16 });
    let text = a.screen(120, 30).join("\n");
    assert!(
        text.contains("look at the build log"),
        "the thinking is shown: {text}"
    );
    // The calls' clause shows the call in flight.
    let screen = a.screen(120, 30);
    let y = line_of(&screen, "tool call");
    let line: String = crate::app::keyhints::cells(&screen[y]).iter().collect();
    let x = line.find("tool call").expect("the clause") as u16;
    a.key(Key::Click { x, y: y as u16 });
    let text = a.screen(120, 30).join("\n");
    assert!(
        text.contains("cargo build --release"),
        "the call is shown: {text}"
    );
    // And again: back as the rung draws it.
    let screen = a.screen(120, 30);
    let y = line_of(&screen, "tool call");
    let line: String = crate::app::keyhints::cells(&screen[y]).iter().collect();
    let x = line.find("tool call").expect("the clause") as u16;
    a.key(Key::Click { x, y: y as u16 });
    assert_eq!(a.lift, None);
}

// ── R574: a new prompt's thinking stays below that prompt ──

fn row(a: &mut App, seq: u64, id: &str, kind: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(item),
        },
    )));
}

fn prompt_row(a: &mut App, seq: u64, id: &str, text: &str) {
    a.apply(ServerFrame::Event(env(seq, testing::appended(id, "user"))));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text { text: text.into() }],
            }),
        },
    )));
}

fn thinking(a: &mut App, seq: u64, turn: &str, text: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        SessionEvent::Delta {
            turn_id: turn.into(),
            target: DeltaTarget::Reasoning,
            text: text.into(),
        },
    )));
}

fn next_turn(a: &mut App, seq: u64, turn: &str, began: u64) {
    a.apply(ServerFrame::Event(env_at(
        seq,
        began,
        SessionEvent::TurnStarted {
            turn_id: turn.into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(began),
        },
    )));
}

/// A previous turn that ended on hidden reasoning and a tool call: `Looking: [1 tool call, 1 thinking line]`.
fn a_previous_turn_with_hidden_work() -> App {
    let mut a = conversation();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    said(&mut a, 2, "s.0", "Looking:");
    row(
        &mut a,
        4,
        "s.1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: "one prior thought".into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    result(&mut a, 6, "s.2", "c1");
    a.apply(ServerFrame::Event(env(
        10,
        testing::turn_finished_round("t1"),
    )));
    a.apply(ServerFrame::Event(env(11, testing::turn_ended("t1"))));
    a
}

fn row_index(screen: &[String], needle: &str) -> usize {
    screen
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", screen.join("\n")))
}

fn old_marker_row(screen: &[String], prompt: usize) -> String {
    let rows: Vec<String> = screen[..prompt]
        .iter()
        .filter(|l| {
            l.contains("tool call") || l.contains("thinking line") || l.contains("thinking lines")
        })
        .map(|l| {
            let l = l.trim();
            l.find('[')
                .map_or_else(|| l.to_string(), |at| l[at..].to_string())
        })
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "one old block above the prompt:\n{}",
        screen.join("\n")
    );
    rows[0].clone()
}

fn assert_after_prompt(screen: &[String], prompt: usize, needle: &str, what: &str) {
    let at = screen
        .iter()
        .enumerate()
        .skip(prompt + 1)
        .find(|(_, l)| l.contains(needle))
        .map(|(i, _)| i)
        .unwrap_or_else(|| {
            panic!(
                "{what}: no {needle:?} below the prompt:\n{}",
                screen.join("\n")
            )
        });
    assert!(at > prompt, "{what}:\n{}", screen.join("\n"));
}

#[test]
fn a_new_turns_reasoning_stays_below_its_prompt_and_off_the_old_block() {
    let mut a = a_previous_turn_with_hidden_work();
    let before = a.screen(120, 30);
    let old_before = row_index(&before, "[1 tool call, 1 thinking line]");
    assert!(old_before > 0, "the premise");
    typed(&mut a, "now the second question");
    let _ = a.key(Key::Enter);
    next_turn(&mut a, 20, "t2", 2_000);

    let check = |screen: &[String]| {
        let prompt = row_index(screen, "now the second question");
        assert_eq!(
            old_marker_row(screen, prompt),
            "[1 tool call, 1 thinking line]",
            "{}",
            screen.join("\n")
        );
        prompt
    };

    // The prompt is still a pending echo; the turn has begun. Its thinking is counted
    // below it, never on the block above it.
    thinking(&mut a, 21, "t2", "one");
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(&screen, prompt, "[1 thinking line]", "first thought");

    thinking(&mut a, 22, "t2", "\ntwo\nthree");
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(&screen, prompt, "[3 thinking lines]", "more thought");

    // The first tool call arrives: the new block carries both counts, still below the prompt.
    a.apply(ServerFrame::Event(env(
        23,
        testing::proposed_on("t2", "c2", "bash", "\"cargo test\""),
    )));
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(
        &screen,
        prompt,
        "[1 tool call, 3 thinking lines]",
        "the first call",
    );

    // And when the prompt's own row lands the blocks stay where they were.
    prompt_row(&mut a, 24, "u2", "now the second question");
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(
        &screen,
        prompt,
        "[1 tool call, 3 thinking lines]",
        "after the row lands",
    );
}

#[test]
fn a_new_turns_reasoning_then_plain_text_keeps_the_block_below_the_prompt() {
    let mut a = a_previous_turn_with_hidden_work();
    let before = a.screen(120, 30);
    assert!(
        before
            .iter()
            .any(|l| l.contains("[1 tool call, 1 thinking line]")),
        "the premise:\n{}",
        before.join("\n")
    );
    typed(&mut a, "answer this one");
    let _ = a.key(Key::Enter);
    next_turn(&mut a, 20, "t2", 2_000);

    let check = |screen: &[String]| {
        let prompt = row_index(screen, "answer this one");
        assert_eq!(
            old_marker_row(screen, prompt),
            "[1 tool call, 1 thinking line]",
            "{}",
            screen.join("\n")
        );
        assert!(
            !screen
                .iter()
                .skip(prompt + 1)
                .any(|l| l.contains("tool call")),
            "no tool call was made:\n{}",
            screen.join("\n")
        );
        prompt
    };

    thinking(&mut a, 21, "t2", "one\ntwo");
    a.apply(ServerFrame::Event(env(
        22,
        testing::delta("t2", "the answer is here"),
    )));
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(&screen, prompt, "[2 thinking lines]", "reasoning then text");
    assert_after_prompt(&screen, prompt, "the answer is here", "the answer");

    // The round commits its thinking row and answer: still one block below the prompt.
    prompt_row(&mut a, 23, "u2", "answer this one");
    row(
        &mut a,
        25,
        "r2",
        "reasoning",
        TranscriptItem::Reasoning {
            text: "one\ntwo".into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    row(
        &mut a,
        27,
        "a2",
        "assistant",
        TranscriptItem::Assistant {
            text: "the answer is here".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    let screen = a.screen(120, 30);
    let prompt = check(&screen);
    assert_after_prompt(
        &screen,
        prompt,
        "[2 thinking lines]",
        "the committed thought",
    );
}
