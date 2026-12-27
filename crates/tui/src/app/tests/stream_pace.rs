//! Streamed text paced for a person: the first piece at once, the rest released on the clock,
//! everything flushed before any later fact, and only for the operator's own session.

use super::*;

fn paced_app() -> App {
    let mut a = app();
    a.stream_smoothing = true;
    a.session_id = "s".into();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a
}

fn shown(a: &App) -> String {
    a.turn
        .as_ref()
        .map(|t| t.text.raw().to_string())
        .unwrap_or_default()
}

/// A word a delta, arriving in one drain.
fn stream(a: &mut App, from_seq: u64, words: &[&str]) {
    for (i, w) in words.iter().enumerate() {
        a.apply(ServerFrame::Event(env_at(
            from_seq + i as u64,
            a.now_ms,
            testing::delta("t1", w),
        )));
    }
}

const WORDS: [&str; 12] = [
    "The ", "pane ", "is ", "drawn ", "from ", "a ", "short ", "backlog ", "so ", "stalls ",
    "stay ", "hidden.",
];

#[test]
fn the_first_piece_is_shown_at_once_and_the_rest_on_the_clock() {
    let mut a = paced_app();
    stream(&mut a, 2, &WORDS);
    assert_eq!(shown(&a), "The ", "the first piece adds no wait");
    assert!(a.animating(), "held text keeps the loop drawing");
    assert!(a.stream_wait().is_some(), "and asks the loop back soon");
    a.tick(1_200);
    let partial = shown(&a);
    assert!(partial.len() > 4, "the clock releases text: {partial:?}");
    assert!(
        partial.len() < WORDS.concat().len(),
        "but not all of it: {partial:?}"
    );
    for t in (1_200..20_000).step_by(25) {
        a.tick(t);
    }
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn the_rounds_end_flushes_everything_held() {
    let mut a = paced_app();
    stream(&mut a, 2, &WORDS);
    a.apply(ServerFrame::Event(env_at(
        20,
        1_010,
        testing::turn_finished("t1"),
    )));
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn an_interrupt_flushes_everything_held() {
    let mut a = paced_app();
    stream(&mut a, 2, &WORDS);
    a.apply(ServerFrame::Event(env_at(
        20,
        1_010,
        SessionEvent::TurnInterrupted {
            turn_id: "t1".into(),
            reason: "operator".into(),
            partial_kept: true,
            park: None,
        },
    )));
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn a_tool_call_flushes_the_text_before_it() {
    let mut a = paced_app();
    stream(&mut a, 2, &WORDS);
    a.apply(ServerFrame::Event(env_at(
        20,
        1_010,
        testing::proposed_on("t1", "c1", "bash", "\"ls\""),
    )));
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn a_childs_session_is_drawn_as_it_arrives() {
    let mut a = paced_app();
    let mut b = brief("s", "child", true);
    b.parent_session_id = Some("s-parent".into());
    a.sessions = vec![b];
    stream(&mut a, 2, &WORDS);
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn a_packages_session_is_drawn_as_it_arrives() {
    let mut a = paced_app();
    let mut b = brief("s", "package", true);
    b.origin = letibot_sessionlog::SessionOrigin::Package;
    a.sessions = vec![b];
    stream(&mut a, 2, &WORDS);
    assert_eq!(shown(&a), WORDS.concat());
}

#[test]
fn a_head_that_never_turned_it_on_draws_text_as_it_arrives() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    for (i, w) in WORDS.iter().enumerate() {
        a.apply(ServerFrame::Event(env(
            2 + i as u64,
            testing::delta("t1", w),
        )));
    }
    assert_eq!(shown(&a), WORDS.concat());
}

/// Display only: whatever the chunking and the clock, the pane ends with exactly the bytes sent,
/// reasoning and answer each in their own buffer.
#[test]
fn the_text_drawn_is_the_text_sent() {
    let mut a = paced_app();
    let mut sent = String::new();
    let mut thought = String::new();
    for i in 0..400u64 {
        let seq = 2 + i;
        let piece = format!("w{i}é ");
        let ev = if i % 7 == 3 {
            thought.push_str(&piece);
            testing::reasoning("t1", &piece)
        } else {
            sent.push_str(&piece);
            testing::delta("t1", &piece)
        };
        a.apply(ServerFrame::Event(env_at(seq, a.now_ms, ev)));
        // A stall every hundred pieces.
        let step = if i % 100 == 99 { 600 } else { 20 };
        a.tick(a.now_ms + step);
    }
    for t in 0..400u64 {
        a.tick(a.now_ms + 25 + t);
    }
    assert_eq!(shown(&a), sent);
    let t = a.turn.as_ref().unwrap();
    assert_eq!(t.reasoning.raw(), thought);
}

#[test]
fn a_new_round_shows_its_first_piece_at_once() {
    let mut a = paced_app();
    stream(&mut a, 2, &WORDS);
    a.apply(ServerFrame::Event(env_at(
        20,
        1_010,
        testing::turn_finished_round("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        21,
        1_020,
        testing::turn_started("t2"),
    )));
    a.apply(ServerFrame::Event(env_at(
        22,
        1_030,
        testing::delta("t2", "Next"),
    )));
    assert_eq!(shown(&a), "Next");
}

/// The round waits for a seat on a full self-hosted server: the row says so, with its clock,
/// until the round goes out.
#[test]
fn a_seat_wait_is_on_the_status_row_until_the_round_is_out() {
    let mut a = app();
    a.clock(10_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        10_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        10_000,
        SessionEvent::Warning {
            code: "model_seat_wait".into(),
            detail: "waiting for a seat on `mia` (4/4 busy)".into(),
            compaction: None,
        },
    )));
    a.clock(22_000);
    let row = a.turn_status(160);
    assert!(
        row.contains("waiting for a seat on mia (4/4 busy) · 12s"),
        "{row}"
    );
    a.apply(ServerFrame::Event(env_at(
        3,
        22_000,
        SessionEvent::FirstByte {
            model: "mia".into(),
            host: "192.168.1.168:8888".into(),
            tokens: 1_000,
            cold: false,
            attempt: 0,
            of: 0,
            deadline_ms: None,
        },
    )));
    let row = a.turn_status(160);
    assert!(!row.contains("seat"), "{row}");
}

/// A turn's first round has no pane until it is sent, so its wait for a seat has to be drawn
/// without one: a restart's or a fold's own turn would otherwise read as an idle session.
#[test]
fn a_seat_wait_before_the_turns_first_round_is_on_the_status_row() {
    let mut a = app();
    a.clock(10_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        10_000,
        SessionEvent::Warning {
            code: "model_seat_wait".into(),
            detail: "waiting for a seat on `mia` (4/4 busy)".into(),
            compaction: None,
        },
    )));
    assert!(a.turn.is_none(), "no round has started");
    a.clock(22_000);
    let row = a.turn_status(160);
    assert!(
        row.contains("waiting for a seat on mia (4/4 busy) · 12s"),
        "{row}"
    );
    a.apply(ServerFrame::Event(env_at(
        2,
        23_000,
        SessionEvent::TurnFailed {
            turn_id: String::new(),
            error: "stopped while it waited for a seat".into(),
            partial_kept: false,
        },
    )));
    let row = a.turn_status(160);
    assert!(!row.contains("waiting for a seat on mia"), "{row}");
}

#[test]
fn the_row_says_thinking_while_the_model_reasons() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_500,
        testing::reasoning("t1", "hm"),
    )));
    a.clock(4_000);
    let row = a.turn_status(160);
    assert!(row.contains("Thinking"), "{row}");
    a.apply(ServerFrame::Event(env_at(
        3,
        4_000,
        testing::tokens_generated("t1", 40),
    )));
    let row = a.turn_status(160);
    assert!(row.contains("Thinking · 40 tok"), "{row}");
    a.apply(ServerFrame::Event(env_at(
        4,
        4_100,
        testing::delta("t1", "Answer"),
    )));
    a.apply(ServerFrame::Event(env_at(
        5,
        4_100,
        testing::tokens_generated("t1", 41),
    )));
    let row = a.turn_status(160);
    assert!(row.contains("Responding · 41 tok"), "{row}");
}

#[test]
fn a_server_gone_quiet_mid_answer_says_for_how_long() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_100,
        testing::delta("t1", "Hi"),
    )));
    a.apply(ServerFrame::Event(env_at(
        3,
        1_100,
        testing::tokens_generated("t1", 1),
    )));
    a.apply(ServerFrame::Event(env_at(
        4,
        2_000,
        testing::tokens_generated("t1", 30),
    )));
    a.clock(2_500);
    assert!(!a.turn_status(160).contains("no token"));
    a.clock(5_200);
    let row = a.turn_status(160);
    assert!(row.contains("no token for 3s"), "{row}");
}
