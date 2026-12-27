//! An operator's stop is one transcript row, written where the stopped turn ended. The next turn's
//! live rows come and go under it and never move it.

use super::*;

const STOP: &str = "stopped by you (no partial answer)";

fn row(a: &mut App, seq: u64, id: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env(
        seq,
        SessionEvent::TranscriptAppended {
            item_id: id.into(),
            kind: match item {
                TranscriptItem::User { .. } => "user",
                _ => "assistant",
            }
            .into(),
            ledger_head: String::new(),
            item: Some(Box::new(item)),
            body_bytes: 0,
        },
    )));
}

fn started(a: &mut App, seq: u64, id: &str, began: u64) {
    a.apply(ServerFrame::Event(env_at(
        seq,
        began,
        SessionEvent::TurnStarted {
            turn_id: id.into(),
            model: "deepseek/deepseek-flash".into(),
            ledger_head: String::new(),
            began_ms: Some(began),
        },
    )));
}

/// The engine's own order for a stop: the interrupt, the round's aborted finish, and the guard's
/// failure, all three for the stopped turn.
fn stop(a: &mut App, seq: u64, id: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        SessionEvent::TurnInterrupted {
            turn_id: id.into(),
            reason: "steering_urgent".into(),
            partial_kept: false,
            park: None,
        },
    )));
    let mut fin = finished_costing(id, None);
    if let SessionEvent::TurnFinished { finish_reason, .. } = &mut fin {
        *finish_reason = letibot_sessionlog::event::FinishReason::Aborted;
    }
    a.apply(ServerFrame::Event(env(seq + 1, fin)));
    a.apply(ServerFrame::Event(env(
        seq + 2,
        SessionEvent::TurnFailed {
            turn_id: id.into(),
            error: "steering_urgent: aborted".into(),
            partial_kept: false,
        },
    )));
}

fn tool_started(a: &mut App, seq: u64, turn: &str, call: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        SessionEvent::ToolStarted {
            turn_id: turn.into(),
            call_id: call.into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
}

/// The rows the stop line is on, at every frame: one row per frame, all the same.
fn stop_rows(a: &mut App, frames: &mut Vec<(usize, String)>) {
    let rows = a.screen(120, 40);
    let hits: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains(STOP))
        .map(|(i, _)| i)
        .collect();
    let all = rows.join("\n");
    assert_eq!(hits.len(), 1, "one stop line:\n{all}");
    frames.push((hits[0], all));
}

/// The stop, then the session going on without a prompt (a wake), with a call running. Each frame
/// draws the stop line once, at the same row, above the new turn's work.
fn the_stop_line_holds_its_row(late: bool) {
    let mut a = app();
    a.clock(1_000);
    row(&mut a, 1, "s.0", operator_row("first prompt"));
    started(&mut a, 2, "t1", 1_000);
    a.apply(ServerFrame::Event(env(
        3,
        testing::reasoning("t1", "one\ntwo\nthree\n"),
    )));
    if late {
        // The next round's start reaches the head before the stopped round's own ending.
        started(&mut a, 4, "t2", 5_000);
        stop(&mut a, 5, "t1");
    } else {
        stop(&mut a, 4, "t1");
        started(&mut a, 7, "t2", 5_000);
    }
    let mut frames = Vec::new();
    stop_rows(&mut a, &mut frames);
    a.apply(ServerFrame::Event(env(
        10,
        testing::reasoning("t2", "looking\n"),
    )));
    stop_rows(&mut a, &mut frames);
    a.apply(ServerFrame::Event(env(
        11,
        testing::proposed_on(
            "t2",
            "c1",
            "bash",
            "\"cat ~/.config/systemd/user/plasma-kwin\"",
        ),
    )));
    stop_rows(&mut a, &mut frames);
    a.apply(ServerFrame::Event(env(
        12,
        testing::turn_finished_round("t2"),
    )));
    tool_started(&mut a, 13, "t2", "c1");
    stop_rows(&mut a, &mut frames);
    a.clock(3_500);
    stop_rows(&mut a, &mut frames);
    let first = frames[0].0;
    for (at, screen) in &frames {
        assert_eq!(*at, first, "the stop line moved:\n{screen}");
        let lines: Vec<&str> = screen.lines().collect();
        let first_live = lines
            .iter()
            .position(|l| l.contains("looking") || l.contains("plasma-kwin"));
        if let Some(live) = first_live {
            assert!(*at < live, "the stop line is under the new work:\n{screen}");
        }
        // A stop is the stopped turn's, not the running one's: no footer of the live turn.
        assert!(!screen.contains("interrupted"), "{screen}");
    }
}

#[test]
fn the_stop_line_stays_put_under_the_next_turns_work() {
    the_stop_line_holds_its_row(false);
}

#[test]
fn a_late_stop_lands_on_the_stopped_turn_not_the_running_one() {
    the_stop_line_holds_its_row(true);
}

fn content(a: &mut App, seq: u64, id: &str, kind: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(item),
        },
    )));
}

fn thought(text: &str) -> TranscriptItem {
    TranscriptItem::Reasoning {
        text: text.into(),
        field: letibot_transcript::ReasoningField::ReasoningContent,
        truncated: false,
    }
}

/// The operator's screen: a stopped turn whose thinking landed as a hidden run, then the session going
/// on with no prompt, its own thinking landing and a call running. The stop line is drawn once a
/// frame, under the stopped turn's own marker, above every line of the new turn, and at one row.
#[test]
fn the_stop_line_is_a_row_the_next_turns_work_never_crosses() {
    for profile in [Profile::CONVERSATION, Profile::TERSE] {
        let mut a = app();
        a.apply(hello(
            "s",
            vec![brief("s", "one", false)],
            Hub::new("s").snapshot(),
        ));
        a.visibility = Visibility::of(profile);
        a.clock(1_000);
        row(&mut a, 1, "s.0", operator_row("first prompt"));
        started(&mut a, 2, "t1", 1_000);
        a.apply(ServerFrame::Event(env(
            3,
            testing::reasoning("t1", "one\ntwo\nthree\n"),
        )));
        content(&mut a, 4, "t1.0", "reasoning", thought("one\ntwo\nthree"));
        stop(&mut a, 6, "t1");
        let mut frames: Vec<Vec<String>> = Vec::new();
        let mut shot = |a: &mut App| frames.push(a.screen(120, 30));
        shot(&mut a);
        started(&mut a, 10, "t2", 5_000);
        shot(&mut a);
        a.apply(ServerFrame::Event(env(
            11,
            testing::reasoning("t2", "look at kwin\n"),
        )));
        shot(&mut a);
        content(&mut a, 12, "t2.0", "reasoning", thought("look at kwin"));
        shot(&mut a);
        a.apply(ServerFrame::Event(env(
            14,
            testing::proposed_on("t2", "c1", "bash", KWIN),
        )));
        shot(&mut a);
        a.apply(ServerFrame::Event(env(
            15,
            testing::turn_finished_round("t2"),
        )));
        tool_started(&mut a, 16, "t2", "c1");
        a.clock(3_500);
        shot(&mut a);
        let mut at = None;
        for rows in &frames {
            let all = rows.join("\n");
            let hits: Vec<usize> = (0..rows.len())
                .filter(|i| rows[*i].contains(STOP))
                .collect();
            assert_eq!(hits.len(), 1, "{profile:?} one stop line:\n{all}");
            let line = hits[0];
            assert_eq!(
                *at.get_or_insert(line),
                line,
                "{profile:?} the line moved:\n{all}"
            );
            // The stopped turn's run says its own three lines, above the stop line.
            let marker = rows.iter().position(|r| r.contains("[3 thinking lines]"));
            assert!(
                marker.is_some_and(|m| m < line),
                "{profile:?} the stopped turn's marker is above the line:\n{all}"
            );
            // Nothing of the new turn is above the line.
            for (i, r) in rows.iter().enumerate().take(line) {
                assert!(
                    !r.contains("kwin") && !r.contains("tool call") && !r.contains("4 thinking"),
                    "{profile:?} row {i} of the new turn is above the line:\n{all}"
                );
            }
        }
    }
}

const KWIN: &str = "\"cat ~/.config/systemd/user/plasma-kwin\"";
