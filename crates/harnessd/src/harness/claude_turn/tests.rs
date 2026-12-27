use super::*;
use crate::claude_engine::user_message;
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
        metrics_of("t1", &f, true, Instant::now(), None, None).finish_reason,
        FinishReason::Aborted
    );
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

/// The limit of a turn is read off the stream's structure first: a limit seen on the way with its
/// reset, a result whose own error class is a rate limit with no words to match. The words stay
/// the fallback, for an older CLI.
#[test]
fn a_limit_is_read_off_the_structure_before_the_words() {
    use crate::claude_engine::Limit;
    let now = 1_798_000_000_000u64;
    let at = 1_798_401_600_000u64;
    let seen = Finish {
        limit: Some(Limit {
            detail: "seven_day limit".into(),
            reset_ms: Some(at),
        }),
        text: "done".into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&seen, now), Some(Some(at)));
    let classed = Finish {
        is_error: true,
        api_error: Some("rate_limit_error".into()),
        api_error_status: Some(429),
        text: "Something went wrong".into(),
        limit: Some(Limit {
            detail: "Something went wrong".into(),
            reset_ms: None,
        }),
        ..Default::default()
    };
    assert_eq!(limit_of(&classed, now), Some(None));
    let words = "Claude AI usage limit reached|1798401600";
    let older = Finish {
        is_error: true,
        text: words.into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&older, now), Some(Some(at)));
    let classed_with_words = Finish {
        limit: Some(Limit {
            detail: String::new(),
            reset_ms: None,
        }),
        text: words.into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&classed_with_words, now), Some(Some(at)));
    let fine = Finish {
        text: "done".into(),
        ..Default::default()
    };
    assert_eq!(limit_of(&fine, now), None);
}
