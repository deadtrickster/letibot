use super::*;
use letibot_transcript::{Speaker, UserPart};

fn user(speaker: Speaker, text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// The room digest the daemon puts before the words is context, never part of what was said.
#[test]
fn context_rows_go_apart_from_the_words() {
    let items = vec![
        user(Speaker::Operator, "old question"),
        TranscriptItem::Assistant {
            text: "old answer".into(),
            tool_calls: vec![],
            truncated: false,
        },
        user(Speaker::Agent, "#7477 [host] digest"),
        user(Speaker::Operator, "new question"),
    ];
    let (context, words) = trailing_rows(&items);
    assert_eq!(context, vec!["#7477 [host] digest".to_string()]);
    assert_eq!(words, "new question");
    let line: serde_json::Value = serde_json::from_str(&user_message(&context, &words)).unwrap();
    let blocks = line["message"]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(
        blocks[0]["text"]
            .as_str()
            .unwrap()
            .starts_with(crate::claude_engine::CONTEXT_MARK)
    );
    assert_eq!(blocks[1]["text"], "new question");
}

#[test]
fn metrics_carry_claude_codes_counts_and_cost() {
    let f = Finish {
        subtype: "success".into(),
        input_tokens: 4,
        cache_read: 100,
        cache_write: 20,
        output_tokens: 7,
        cost_usd: Some(0.25),
        ..Default::default()
    };
    let m = metrics_of(
        "t1",
        "claude/claude-opus-5",
        &f,
        false,
        Instant::now(),
        Some(250_000),
        Some(900_000),
    );
    assert_eq!(m.prompt_tokens, 124);
    assert_eq!(m.cached_tokens, 100);
    assert_eq!(m.predicted_tokens, 7);
    assert_eq!(m.cost.micros_usd, Some(250_000));
    assert_eq!(m.lifetime_cost_micros_usd, Some(900_000));
    assert_eq!(m.finish_reason, FinishReason::Eos);
    assert_eq!(
        m.model, "claude/claude-opus-5",
        "named for the door the session runs on, as TurnStarted names it"
    );
    assert_eq!(
        metrics_of("t1", "claude", &f, true, Instant::now(), None, None).finish_reason,
        FinishReason::Aborted
    );
}

/// A Claude Code result is one `round` row, so `letibot usage` sums it beside every other
/// door's: input counts the cache write and the cache read, cached is the read, the price is this
/// daemon's delta of Claude Code's lifetime total, and the provider names the engine. Before this
/// the turn wrote a `turn.end` row with an empty model and no tokens, and a Claude Code session
/// was invisible in every usage reading.
#[test]
fn a_claude_code_result_is_one_round_row_a_usage_report_can_sum() {
    let f = Finish {
        subtype: "success".into(),
        input_tokens: 4,
        cache_read: 100,
        cache_write: 20,
        output_tokens: 7,
        cost_usd: Some(0.25),
        ..Default::default()
    };
    let m = metrics_of(
        "s-1#t3",
        "claude/claude-opus-5",
        &f,
        false,
        Instant::now(),
        Some(250_000),
        Some(900_000),
    );
    let mut meter = crate::instruments::TurnMeter::default();
    let ((), got) = letibot_metrics::capture(|| {
        meter.begin("s-1", "prompt", 0, None);
        meter_claude_round(&mut meter, "s-1", "s-1#t0", &m);
    });
    let round = got
        .iter()
        .find(|e| e.kind == letibot_metrics::kind::ROUND)
        .expect("the result's round row");
    assert_eq!(round.name.as_deref(), Some("claude/claude-opus-5"));
    assert_eq!(round.session_id.as_deref(), Some("s-1"));
    assert_eq!(round.n, [Some(124), Some(100), Some(7)]);
    assert_eq!(round.get("cost_micros_usd"), Some(&250_000u64.into()));
    assert_eq!(round.get("provider"), Some(&"claude-code".into()));
    assert_eq!(round.get("ledger_tokens"), Some(&0u64.into()), "no ledger");
    // The turn's own end carries what its round did, instead of an empty model and zeros.
    let ((), got) = letibot_metrics::capture(|| {
        meter.end(
            "s-1",
            "s-1#t0",
            Some(&Ok(Reply {
                text: String::new(),
                metrics: vec![m.clone()],
                rounds: 1,
                tool_calls: 0,
                truncated: false,
            })),
            |_| None,
        );
    });
    let end = got
        .iter()
        .find(|e| e.kind == letibot_metrics::kind::TURN_END)
        .expect("the turn's end");
    assert_eq!(end.name.as_deref(), Some("claude/claude-opus-5"));
    assert_eq!(end.n, [Some(124), Some(100), Some(7)]);
    assert_eq!(end.get("cost_micros_usd"), Some(&250_000u64.into()));
}

#[test]
fn a_stop_with_background_work_is_a_question_first() {
    let SessionEvent::DecisionRequested { choices, kind, .. } = stop_card(2) else {
        panic!("a card")
    };
    assert_eq!(kind, "question");
    assert_eq!(choices.len(), 2);
}

/// The CLI's own spelling of a spent window carries its reset after a bar; prose without a limit
/// is no limit, and a limit with no time is still one.
#[test]
fn a_usage_limit_is_read_with_its_reset() {
    let now = 1_798_000_000_000u64;
    let at = now / 1000 + 3600;
    let f = Finish {
        is_error: true,
        text: format!("Claude AI usage limit reached|{at}"),
        ..Default::default()
    };
    assert_eq!(limit_of(&f, now), Some(Some(at * 1000)));
    let plain = Finish {
        text: "done".into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&plain, now), None);
    let unnamed = Finish {
        is_error: true,
        text: "usage limit reached".into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&unnamed, now), Some(None));
}
