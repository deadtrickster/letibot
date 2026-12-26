//! A failed or interrupted turn's ending stays in the transcript once the next turn starts.

use super::*;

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

fn failed(a: &mut App, seq: u64, id: &str, error: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        SessionEvent::TurnFailed {
            turn_id: id.into(),
            error: error.into(),
            partial_kept: false,
        },
    )));
}

/// A 503 that failed the first prompt, an esc that stopped the second, then a third prompt.
fn three_prompts() -> App {
    let mut a = app();
    a.clock(1_000);
    row(&mut a, 1, "s.0", operator_row("first prompt"));
    started(&mut a, 2, "t1", 1_000);
    failed(&mut a, 3, "t1", "It said http 503 upstream overloaded");
    row(&mut a, 4, "s.1", operator_row("second prompt"));
    started(&mut a, 5, "t2", 2_000);
    a.apply(ServerFrame::Event(env(
        6,
        SessionEvent::TurnInterrupted {
            turn_id: "t2".into(),
            reason: "operator pressed esc twice".into(),
            partial_kept: false,
            park: None,
        },
    )));
    row(&mut a, 7, "s.2", operator_row("third prompt"));
    started(&mut a, 8, "t3", 3_000);
    a
}

#[test]
fn a_failed_and_an_interrupted_ending_stay_after_the_next_prompt() {
    let mut a = three_prompts();
    for w in [80, 120, 200] {
        let rows = a.screen(w, 30);
        let all = rows.join("\n");
        let fail = all.find("http 503").unwrap_or_else(|| panic!("{w}: {all}"));
        let stop = all
            .find("interrupted")
            .unwrap_or_else(|| panic!("{w}: {all}"));
        // Each ending sits under its own prompt and above the next one.
        let p1 = all.find("first prompt").expect("p1");
        let p2 = all.find("second prompt").expect("p2");
        let p3 = all.find("third prompt").expect("p3");
        assert!(p1 < fail && fail < p2, "{w}: {all}");
        assert!(p2 < stop && stop < p3, "{w}: {all}");
        assert_eq!(all.matches("http 503").count(), 1, "{w}: {all}");
        let trimmed: Vec<&str> = rows.iter().map(|r| r.trim_end()).collect();
        let at = trimmed
            .iter()
            .position(|r| r.contains("first prompt"))
            .expect("p1 row");
        let end = trimmed
            .iter()
            .position(|r| r.contains("third prompt"))
            .expect("p3 row");
        let shot = trimmed[at..=end].join("\n");
        assert_eq!(golden(&format!("kept-endings-{w}.txt"), shot.clone()), shot);
    }
}

#[test]
fn a_repaint_keeps_the_endings() {
    let mut a = three_prompts();
    a.screen(120, 30);
    a.key(Key::CtrlL);
    let all = a.screen(120, 30).join("\n");
    assert!(all.contains("http 503"), "{all}");
    assert!(all.contains("interrupted"), "{all}");
}

#[test]
fn a_clean_ending_files_nothing() {
    let mut a = app();
    a.clock(1_000);
    row(&mut a, 1, "s.0", operator_row("first prompt"));
    started(&mut a, 2, "t1", 1_000);
    a.apply(ServerFrame::Event(env(2, finished_costing("t1", None))));
    row(&mut a, 4, "s.1", operator_row("second prompt"));
    started(&mut a, 5, "t2", 2_000);
    assert!(
        !a.notes.iter().any(|(_, n)| matches!(n, Note::Ended { .. })),
        "{:?}",
        a.notes
    );
}

#[test]
fn a_second_round_of_the_same_prompt_files_nothing() {
    let mut a = app();
    a.clock(1_000);
    row(&mut a, 1, "s.0", operator_row("first prompt"));
    started(&mut a, 2, "t1", 1_000);
    failed(&mut a, 3, "t1", "It said http 503");
    started(&mut a, 4, "t1b", 1_000);
    assert!(
        !a.notes.iter().any(|(_, n)| matches!(n, Note::Ended { .. })),
        "{:?}",
        a.notes
    );
}
