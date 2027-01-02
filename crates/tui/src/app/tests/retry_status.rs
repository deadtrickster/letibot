//! One retry count for an outage: the status row counts what the notice counts.

use super::*;

fn series(attempts: u32) -> SessionEvent {
    SessionEvent::ModelRetry {
        host: "api.deepseek.com".into(),
        attempts,
        said: format!("retrying: {attempts} attempts, 503 server error, 1m51s"),
        log: (1..=attempts)
            .map(|i| format!("01:10:{i:02} · 503 server error"))
            .collect(),
        ended: None,
        gone: false,
        next_ms: None,
    }
}

fn first_byte(attempt: u32) -> SessionEvent {
    SessionEvent::FirstByte {
        model: "deepseek/deepseek-flash".into(),
        host: "api.deepseek.com".into(),
        tokens: 42_000,
        cold: false,
        attempt,
        of: 3,
        deadline_ms: Some(60_000),
    }
}

/// A retry ladder that has failed several attempts, with the next send out on its clock.
fn outage() -> App {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(2, 2_000, first_byte(1))));
    a.apply(ServerFrame::Event(env_at(3, 50_000, series(2))));
    a.apply(ServerFrame::Event(env_at(4, 100_000, series(11))));
    a.apply(ServerFrame::Event(env_at(5, 106_000, first_byte(1))));
    a.clock(110_000);
    a
}

#[test]
fn the_status_row_counts_the_series_not_the_send() {
    let a = outage();
    for w in [80, 120, 200] {
        let row = a.turn_status(w);
        assert!(!row.contains("attempt 1 of 3"), "{w}: {row}");
        assert!(row.contains("retry 11"), "{w}: {row}");
        assert_eq!(
            golden(&format!("retry-status-{w}.txt"), row.clone()),
            row,
            "{w}"
        );
    }
    assert!(
        a.turn_status(120)
            .contains("retry 11 · 503 server error · sent again 4s"),
        "{}",
        a.turn_status(120)
    );
}

#[test]
fn between_sends_the_row_says_how_long_ago_the_attempt_failed() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(2, 2_000, first_byte(1))));
    a.apply(ServerFrame::Event(env_at(3, 50_000, series(2))));
    a.clock(57_000);
    assert!(
        a.turn_status(120)
            .contains("retry 2 · 503 server error · failed 7s ago"),
        "{}",
        a.turn_status(120)
    );
}

#[test]
fn a_withdrawn_series_gives_the_row_back() {
    let mut a = outage();
    let SessionEvent::ModelRetry {
        host,
        attempts,
        said,
        log,
        ..
    } = series(11)
    else {
        unreachable!()
    };
    a.apply(ServerFrame::Event(env_at(
        6,
        108_000,
        SessionEvent::ModelRetry {
            host,
            attempts,
            said,
            log,
            ended: None,
            gone: true,
            next_ms: None,
        },
    )));
    let row = a.turn_status(120);
    assert!(row.contains("attempt 1 of 3"), "{row}");
}

/// A 429 on the first send: the daemon says when it sends again, and the row says it at once.
#[test]
fn a_rate_limit_shows_when_the_next_send_goes_from_the_first_failure() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(2, 2_000, first_byte(1))));
    a.apply(ServerFrame::Event(env_at(
        3,
        3_000,
        SessionEvent::ModelRetry {
            host: "api.deepseek.com".into(),
            attempts: 1,
            said: "retrying: 1 attempt, 429 rate limited, 0s".into(),
            log: vec!["01:10:01 · 429 rate limited".into()],
            ended: None,
            gone: false,
            next_ms: Some(123_000),
        },
    )));
    a.clock(5_000);
    for w in [80, 120, 200] {
        let row = a.turn_status(w);
        assert!(!row.contains("attempt 1 of 3"), "{w}: {row}");
        assert!(row.contains("retry 1 · 429 rate limited"), "{w}: {row}");
    }
    let row = a.turn_status(120);
    assert!(
        row.contains("again at ") && row.contains("(in 1m58s)"),
        "{row}"
    );
}
