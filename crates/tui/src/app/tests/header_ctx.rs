//! The header's context after a fork: the new base the daemon sized, in both the snapshot arm and
//! the live arm, whatever kind of fork it was.

use super::*;
use letibot_sessionlog::event::Envelope;

fn finished(hub: &Hub, prompt_tokens: u64) -> Envelope {
    hub.publish(testing::turn_started("t1"));
    hub.publish(SessionEvent::TurnFinished {
        turn_id: "t1".into(),
        finish_reason: letibot_sessionlog::event::FinishReason::Eos,
        usage: Usage {
            prompt_tokens,
            cached_tokens: prompt_tokens / 2,
            predicted_tokens: 300,
            cost_micros_usd: None,
            ..Default::default()
        },
        timings: Default::default(),
        ends_turn: true,
        prefix_check: None,
        dialect_template_sha: String::new(),
    })
}

/// Built from the wire's JSON, as a daemon sends it.
fn forked(transcript_id: &str, parent_id: &str, tokens: u64) -> SessionEvent {
    serde_json::from_value(serde_json::json!({
        "event": "transcript_forked",
        "transcript_id": transcript_id,
        "parent_id": parent_id,
        "context_after": {"tokens": tokens, "estimated": true},
    }))
    .expect("a fork event")
}

#[test]
fn a_snapshot_after_an_idle_compaction_shows_the_new_base_in_the_header() {
    let hub = Hub::new("s");
    finished(&hub, 90_000);
    hub.publish(forked("s#t1", "s#t0", 12_000));
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    let header = a.header_line(200);
    assert!(header.contains("12.0k ctx"), "{header}");
    assert!(!header.contains("90.0k"), "{header}");
    assert!(
        !header.contains("% cached"),
        "no round ran on the new base: {header}"
    );
}

#[test]
fn a_clear_moves_the_header_ctx() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    a.apply(ServerFrame::Event(finished(&hub, 180_000)));
    assert!(a.header_line(200).contains("180.0k ctx"));
    a.apply(ServerFrame::Event(
        hub.publish(forked("s#t1", "s#t0", 2_400)),
    ));
    a.apply(ServerFrame::Event(
        hub.publish(SessionEvent::Warning {
            code: "cleared".into(),
            detail:
                "conversation cleared: s#t0 → s#t1. The new conversation is message zero plus a \
                 9-line orientation built from this session's board, jobs, subagents and queue \
                 — 2400 tokens, down from 180000. Nothing of the old conversation was summarised \
                 or carried; it is still in the store as s#t0."
                    .into(),
            compaction: None,
        }),
    ));
    let header = a.header_line(200);
    assert!(header.contains("2400 ctx"), "{header}");
    assert!(!header.contains("180.0k"), "{header}");
}

/// A re-ingest says `re-seated:` and a bare re-seat names no arrow: the fork's own figure is what
/// moves the header, not the sentence.
#[test]
fn a_reingest_and_a_reseat_move_the_header_ctx() {
    for (code, detail) in [
        (
            "reseated",
            "re-seated: 64000 tokens of conversation carried onto the new prompt as they are, \
             on transcript s#t1. Nothing was summarised and nothing was dropped.",
        ),
        (
            "reseated",
            "this compaction also re-seated: the new prompt announces the tools this daemon \
             seats now",
        ),
    ] {
        let hub = Hub::new("s");
        let mut a = app();
        a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
        a.apply(ServerFrame::Event(finished(&hub, 70_000)));
        a.apply(ServerFrame::Event(
            hub.publish(forked("s#t1", "s#t0", 64_000)),
        ));
        a.apply(ServerFrame::Event(hub.publish(SessionEvent::Warning {
            code: code.into(),
            detail: detail.into(),
            compaction: None,
        })));
        let header = a.header_line(200);
        assert!(header.contains("64.0k ctx"), "{detail}: {header}");
    }
}

/// The window and the mark, as `harnessd` publishes them: two rows, because the head holds no
/// window and never invents one.
fn the_windows_rows(window: u64, mark: u64) -> ServerFrame {
    use letibot_sessionlog::protocol::{CONTEXT_MARK_KEY, CONTEXT_WINDOW_KEY};
    ServerFrame::Settings {
        rows: [(CONTEXT_WINDOW_KEY, window), (CONTEXT_MARK_KEY, mark)]
            .into_iter()
            .map(|(key, value)| letibot_sessionlog::protocol::SettingRow {
                key: key.into(),
                value: value.to_string(),
                source: "the wall this session plans against".into(),
                editable: String::new(),
                choices: Vec::new(),
                tools: Vec::new(),
            })
            .collect(),
    }
}

/// A long turn is several rounds, and EVERY round ends with its own `TurnFinished`: the header's
/// context size moves after each one rather than waiting for the turn's end, is drawn AGAINST the
/// window, and turns at the mark the round's reserve decides by.
#[test]
fn every_round_moves_the_headers_context_against_the_window_and_the_mark_colours_it() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    // 262,144 of window and the mark a round's eighth leaves: 229,376.
    a.apply(the_windows_rows(262_144, 229_376));
    assert_eq!(
        a.at_the_context_mark(),
        crate::ui::header::Mark::None,
        "no round has counted anything yet"
    );
    // Round one: 120k of 262.1k, room to spare.
    a.apply(ServerFrame::Event(finished(&hub, 120_000)));
    let round_one = a.header_line(200);
    assert!(
        round_one.contains("120.0k/262.1k ctx"),
        "the count is drawn against the window after the FIRST round: {round_one}"
    );
    assert_eq!(a.at_the_context_mark(), crate::ui::header::Mark::Under);
    // Round two of the same turn: 240k, past the mark and not yet at the window.
    a.apply(ServerFrame::Event(finished(&hub, 240_000)));
    let round_two = a.header_line(200);
    assert!(
        round_two.contains("240.0k/262.1k ctx"),
        "the number moved with the round: {round_two}"
    );
    assert!(
        !round_two.contains("120.0k"),
        "and the round before it is gone: {round_two}"
    );
    assert_eq!(
        a.at_the_context_mark(),
        crate::ui::header::Mark::Near,
        "a round at 240k of a 262.1k window is inside the reserve"
    );
    // The colour, read off the drawn row: the ctx fact carries the near-the-wall role.
    use letibot_ui::painter::Sgr;
    a.cfg.color = true;
    let palette = a.cfg.palette();
    let drawn = a.header_row(200).0;
    let warn = palette.sgr(rano::style::Role::Warning);
    assert!(
        !warn.is_empty() && drawn.contains(warn),
        "the context fact is drawn in the near-the-wall role: {drawn:?}"
    );
    // And the plain-text header keeps the same words, so a pipe and a replay are unchanged.
    a.cfg.color = false;
    assert!(a.header_line(200).contains("240.0k/262.1k ctx"));
    // A round that fills the window says so in the louder role.
    a.apply(ServerFrame::Event(finished(&hub, 262_144)));
    assert_eq!(a.at_the_context_mark(), crate::ui::header::Mark::Over);
    a.cfg.color = true;
    let drawn = a.header_row(200).0;
    assert!(
        drawn.contains(palette.sgr(rano::style::Role::Failure)),
        "at the window itself the fact is the failure role: {drawn:?}"
    );
}

/// The sweep's US-113, both halves. The git field and the tail ran together - `(master!1?1)1/156`,
/// tui-02 - because the pass that widens `ctx` took its extra columns out of the row's padding,
/// which at a full row was the one gap rano puts between the halves. And at 80 columns a long
/// workspace took the model and the context off the row entirely (tui-23): rano drops the tail's
/// facts against the WHOLE path and shortens the path only once the tail is gone. rano is told the
/// ctx width before it fits now, and the head gives the path's columns back until the model is on
/// the row.
#[test]
fn the_git_field_keeps_its_gap_from_the_tail_and_a_long_path_gives_up_columns_for_the_model() {
    use crate::gitfield::GitRole as R;
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    // A settings frame replaces the whole table, so the window rows come last.
    a.apply(model_settings("darwin/darwin", &["darwin/darwin"]));
    a.apply(ServerFrame::Event(finished(&hub, 36_400)));
    a.apply(the_windows_rows(262_144, 229_376));
    a.git = Some(vec![
        ("master".into(), R::BranchDirty),
        ("!1".into(), R::Unstaged),
        ("?1".into(), R::Untracked),
    ]);
    // The sweep's own path, 40 columns of it, and no repository lookup for it.
    a.git_dir = Some(std::path::PathBuf::from(
        "/tmp/claude-1000/s/x/story-tui-nUlZ/repo",
    ));
    // The model the header names is the live `TurnStarted`'s (the fixture's `qwen-3.8-flash-next?`),
    // newer than the settings row; whichever it is, it is on the row at every width.
    let model = a
        .header_view()
        .model
        .split(" · ")
        .next()
        .unwrap_or("")
        .to_string();
    assert!(!model.is_empty(), "the fixture names no model");
    for w in [80usize, 100, 120, 160, 200] {
        let l = a.header_line(w);
        let plain = without_control_lines(&l);
        assert!(line_width(&l) <= w, "w={w}: {} cols: {l}", line_width(&l));
        assert!(
            l.contains("36.4k/262.1k ctx"),
            "w={w}: the count against the window is gone: {l}"
        );
        // The gap: rano's one rule of this row, two columns at least, whatever the width.
        assert!(
            plain.contains(")  "),
            "w={w}: the git field and the tail touch: {plain}"
        );
        // And the count keeps the space its separator ends with.
        assert!(
            plain.contains(" · 36.4k/262.1k ctx"),
            "w={w}: the count is glued to its separator: {plain}"
        );
        assert!(l.contains(&model), "w={w}: the model is off the row: {l}");
    }
    // And the 80-column row is still one row, with the path shortened rather than the facts.
    let narrow = a.header_line(80);
    assert!(
        narrow.contains('…'),
        "the path gave up no columns: {narrow}"
    );
}

/// Under the Claude engine the window is the engine's own (1M for a 1M model, 200k otherwise), so
/// the header measures the count against it and does not colour a healthy session as near the wall.
#[test]
fn a_one_million_window_is_measured_against_itself_and_not_letibots() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    // 1M window, mark a round's headroom below it: 1M - (1M / 16) = 937,500.
    a.apply(the_windows_rows(1_000_000, 937_500));
    a.apply(ServerFrame::Event(finished(&hub, 120_000)));
    let header = a.header_line(200);
    assert!(header.contains("120.0k/1.00M ctx"), "{header}");
    assert_eq!(
        a.at_the_context_mark(),
        crate::ui::header::Mark::Under,
        "120k of 1M is well under the mark, not near a 524k wall"
    );
}

/// A resumed or forked Claude session's meter shows this daemon's delta from the first cumulative
/// total, while the lifetime total stays available in `/status`.
#[test]
fn a_resumed_sessions_cost_is_the_daemons_delta_and_its_lifetime_is_in_details() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TurnFinished {
            turn_id: "t1".into(),
            finish_reason: letibot_sessionlog::event::FinishReason::Eos,
            usage: Usage {
                prompt_tokens: 100,
                cached_tokens: 0,
                predicted_tokens: 10,
                cost_micros_usd: Some(160_000),
                lifetime_cost_micros_usd: Some(12_500_000),
                ..Default::default()
            },
            timings: Default::default(),
            ends_turn: true,
            prefix_check: None,
            dialect_template_sha: String::new(),
        },
    )));
    let header = a.header_line(200);
    assert!(
        header.contains("$0.1600"),
        "the delta, not the lifetime: {header}"
    );
    assert!(
        !header.contains("$12.5000"),
        "lifetime is not the meter: {header}"
    );
    let status = a.status_lines(200).join("\n");
    assert!(status.contains("$0.1600 this daemon"), "{status}");
    assert!(status.contains("$12.5000 lifetime"), "{status}");
}
