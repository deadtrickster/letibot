//! The header's rate and clock: none from an instant round, and the clock is the whole turn's.

use super::*;

fn ended(predicted_tokens: u64, predicted_ms: f64, wall_ms: u64) -> App {
    let mut a = app();
    a.session_id = "s".into();
    a.sessions = vec![brief("s", "audit", false)];
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: "deepseek/deepseek-flash".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        9_000,
        SessionEvent::TurnFinished {
            turn_id: "t1".into(),
            finish_reason: letibot_sessionlog::event::FinishReason::Eos,
            usage: Usage {
                prompt_tokens: 900,
                cached_tokens: 0,
                predicted_tokens,
                ..Default::default()
            },
            timings: letibot_sessionlog::event::Timings {
                prompt_ms: 1.0,
                predicted_ms,
                wall_ms,
            },
            ends_turn: true,
            prefix_check: None,
            dialect_template_sha: String::new(),
        },
    )));
    a
}

#[test]
fn an_instant_round_draws_no_rate_and_the_clock_is_the_turns() {
    let a = ended(9, 0.01, 1);
    let mut shots = Vec::new();
    for w in [80, 120, 200] {
        let line = a.header_line(w);
        assert!(!line.contains("tok/s"), "{w}: {line}");
        assert!(!line.contains(" ms"), "{w}: {line}");
        shots.push(format!("{w}: {}", line.trim_end()));
    }
    assert!(
        a.header_line(200).contains("8.0s"),
        "{}",
        a.header_line(200)
    );
    let shot = shots.join("\n");
    assert_eq!(golden("header-rate.txt", shot.clone()), shot);
}

#[test]
fn a_measured_round_still_draws_its_rate() {
    let a = ended(500, 5_000.0, 6_000);
    let line = a.header_line(200);
    assert!(line.contains("100 tok/s"), "{line}");
}
