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

/// Eleven failed attempts, and the twelfth send out for 4 s.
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
        },
    )));
    let row = a.turn_status(120);
    assert!(row.contains("attempt 1 of 3"), "{row}");
}
