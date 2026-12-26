//! While a card this turn asked waits on the operator, the status row says so instead of a rate.

use super::*;

fn generating_with_card(asked_ts: u64) -> App {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        2_000,
        SessionEvent::TokensGenerated {
            turn_id: "t1".into(),
            tokens: 900,
        },
    )));
    let mut d = decision_with(&[
        letibot_sessionlog::event::OptionKind::AllowOnce,
        letibot_sessionlog::event::OptionKind::RejectOnce,
    ]);
    d.asked_ts = asked_ts;
    a.open.push(d);
    a.clock(11_000);
    a
}

#[test]
fn an_open_card_reads_as_waiting_on_you_not_a_rate() {
    let a = generating_with_card(3_000);
    for w in [80, 120, 200] {
        let row = a.turn_status(w);
        assert!(!row.contains("tok/s"), "{w}: {row}");
        assert!(!row.contains("Responding"), "{w}: {row}");
        assert_eq!(
            golden(&format!("card-wait-{w}.txt"), row.clone()),
            row,
            "{w}"
        );
    }
    assert!(
        a.turn_status(120)
            .contains("waiting on you · the card above · 8s")
    );
}

#[test]
fn a_subagents_card_is_not_this_turns_wait() {
    let mut a = generating_with_card(3_000);
    a.open[0].subagent = Some(Default::default());
    assert!(
        a.turn_status(120).contains("Responding"),
        "{}",
        a.turn_status(120)
    );
}

#[test]
fn answering_the_card_brings_the_rate_back() {
    let mut a = generating_with_card(3_000);
    a.open.clear();
    assert!(
        a.turn_status(120).contains("Responding"),
        "{}",
        a.turn_status(120)
    );
}

/// A card that arrives live carries its envelope's clock, so the wait is counted from it.
#[test]
fn a_live_card_counts_its_wait_from_its_envelope() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    let d = decision_with(&[letibot_sessionlog::event::OptionKind::AllowOnce]);
    a.apply(ServerFrame::Event(env_at(
        2,
        4_000,
        SessionEvent::DecisionRequested {
            req_id: d.req_id,
            write_targets: Vec::new(),
            edits: Vec::new(),
            kind: d.kind,
            call_id: None,
            access: String::new(),
            summary: d.summary,
            target: String::new(),
            detail: String::new(),
            options: d.options,
            options_note: String::new(),
            choices: Vec::new(),
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: None,
            on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
        },
    )));
    a.clock(16_000);
    let row = a.turn_status(120);
    assert!(
        row.contains("waiting on you · the card above · 12s"),
        "{row}"
    );
}
