//! The frames the 12-24 sweep's findings were judged by, written as ANSI for a pane screenshot:
//! `LETIBOT_SHOTS_DIR=/path cargo test -p letibot-tui --lib shots -- --ignored` writes one file per
//! scene per size (`<scene>-<w>x<h>.ansi`), each a frame the head drew in colour. Ignored by default:
//! it asserts nothing, and a gate that ran it would pass a test that proved nothing.

use super::*;

/// Every scene, drawn at the two sizes the sweep looked at.
fn scenes(a: &mut App, name: &str, dir: &std::path::Path) {
    for (w, h) in [(80usize, 24usize), (200, 60)] {
        a.cfg.color = true;
        let frame = a.screen(w, h).join("\n");
        std::fs::write(dir.join(format!("{name}-{w}x{h}.ansi")), frame).expect("the frame");
    }
}

fn turn_finished(hub: &Hub, prompt_tokens: u64) {
    hub.publish(testing::turn_started("t1"));
    hub.publish(SessionEvent::TurnFinished {
        turn_id: "t1".into(),
        finish_reason: letibot_sessionlog::event::FinishReason::Eos,
        usage: Usage {
            prompt_tokens,
            cached_tokens: prompt_tokens / 2,
            predicted_tokens: 1200,
            cost_micros_usd: None,
            ..Default::default()
        },
        timings: letibot_sessionlog::event::Timings {
            prompt_ms: 900.0,
            predicted_ms: 31_500.0,
            wall_ms: 32_300,
        },
        ends_turn: true,
        prefix_check: None,
        dialect_template_sha: String::new(),
    });
}

fn windows_rows(window: u64, mark: u64) -> ServerFrame {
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

/// A board whose rows wait on the operator, the shape the sweep's alt-h fold was filed on.
fn board(a: &mut App, rows: &[(&str, &str)]) {
    use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoNeed, TodoStatus};
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s".into(),
        todos: rows
            .iter()
            .map(|(content, question)| TodoEntry {
                content: (*content).into(),
                status: TodoStatus::Pending,
                by: TodoBy::Model,
                when: None,
                needs: vec![TodoNeed::Operator {
                    question: (*question).into(),
                    options: vec!["yes".into(), "no".into()],
                }],
                priority: None,
                raised_by: None,
            })
            .collect(),
    });
}

/// A session the way the sweep's was: a long workspace under /tmp, a dirty tree, a model, a
/// round that counted, and a context drawn against its window.
fn the_session() -> App {
    let hub = Hub::new("s");
    turn_finished(&hub, 36_400);
    let mut a = app();
    a.apply(hello(
        "s",
        vec![
            brief("s", "read-calc-py-and-tell-me", false),
            brief("s2", "", false),
        ],
        hub.snapshot(),
    ));
    // A settings frame replaces the whole table, so the window rows come last.
    a.apply(model_settings("darwin/darwin", &["darwin/darwin"]));
    a.apply(mode_settings("automode", &["automode", "read-only"]));
    a.apply(windows_rows(262_144, 229_376));
    use crate::gitfield::GitRole as R;
    a.git = Some(vec![
        ("master".into(), R::BranchDirty),
        ("!1".into(), R::Unstaged),
        ("?1".into(), R::Untracked),
    ]);
    a.git_dir = Some(std::path::PathBuf::from(
        "/tmp/claude-1000/s/x/story-tui-nUlZ/repo",
    ));
    a
}

#[test]
#[ignore]
fn write_the_shots() {
    let Ok(dir) = std::env::var("LETIBOT_SHOTS_DIR") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).expect("the shots dir");

    // US-48: the alarm names its fault; US-55: /status in a person's words.
    let mut a = the_session();
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::Warning {
            code: "memory_creep".into(),
            detail: "this daemon's resident memory has grown on 3 readings running — rss 715 MiB \
                     against heap 135 MiB"
                .into(),
            compaction: None,
        },
    )));
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::Warning {
            code: "empty_reply_reasked".into(),
            detail: "darwin/darwin answered with nothing in it (no content, no tool call); the \
                     round is asked again with a line saying so"
                .into(),
            compaction: None,
        },
    )));
    scenes(&mut a, "alarm", &dir);
    a.command("status");
    scenes(&mut a, "status", &dir);
    a.command("status");
    a.command("notes");
    scenes(&mut a, "notes", &dir);
    a.key(Key::Esc);

    // US-117: the waiting line, then the fold that takes a line off the screen.
    let mut a = the_session();
    board(
        &mut a,
        &[(
            "story-tui test: choose the default rounding for div",
            "Round div results to 2 decimals, or leave them exact?",
        )],
    );
    scenes(&mut a, "waiting", &dir);
    a.key(Key::AltH);
    scenes(&mut a, "folded", &dir);
    a.key(Key::AltH);

    // US-55: /help.
    a.command("help");
    scenes(&mut a, "help", &dir);
    a.key(Key::Esc);

    // US-115: the session list.
    a.key(Key::CtrlS);
    scenes(&mut a, "sessions", &dir);
    a.key(Key::Esc);

    // US-114 and US-52: a run hidden behind its marker, and an edit row whose header counts its
    // change. One paragraph of thought the model wrote as a single line.
    let mut a = the_session();
    a.apply(ServerFrame::Event(env(
        3,
        testing::appended("r0", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::TranscriptContent {
            item_id: "r0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "Guard added in calc.py; here is the test file.".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "write".into(),
                    arguments: "{\"path\": \"test_calc.py\"}".into(),
                }],
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        5,
        testing::appended("r1", "tool_result"),
    )));
    let file: String = (1..=28)
        .map(|i| format!("line {i} of the test file"))
        .collect::<Vec<_>>()
        .join("\n");
    a.apply(ServerFrame::Event(env(
        6,
        SessionEvent::TranscriptContent {
            item_id: "r1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "write".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "wrote test_calc.py".into(),
                edits: vec![letibot_transcript::ToolEditExcerpt {
                    path: "test_calc.py".into(),
                    created: true,
                    before_start: 1,
                    after_start: 1,
                    before_lines: 0,
                    after_lines: 28,
                    truncated: false,
                    before: String::new(),
                    after: file,
                    note: String::new(),
                }],
                origin: None,
                media: None,
                ran_ms: Some(3),
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        7,
        testing::appended("r2", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        8,
        SessionEvent::TranscriptContent {
            item_id: "r2".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "And the guard itself:".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c2".into(),
                    name: "edit".into(),
                    arguments: "{\"path\": \"calc.py\"}".into(),
                }],
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        9,
        testing::appended("r3", "reasoning"),
    )));
    a.apply(ServerFrame::Event(env(
        10,
        SessionEvent::TranscriptContent {
            item_id: "r3".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: "one long paragraph of thought that the model wrote as a single line "
                    .repeat(6),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        11,
        testing::appended("r4", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        12,
        SessionEvent::TranscriptContent {
            item_id: "r4".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c2".into(),
                name: "edit".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "edited calc.py".into(),
                edits: vec![letibot_transcript::ToolEditExcerpt {
                    path: "calc.py".into(),
                    created: false,
                    before_start: 4,
                    after_start: 4,
                    before_lines: 7,
                    after_lines: 9,
                    truncated: false,
                    before: "def div(a, b):\n    if b == 0:\n    return a / b".into(),
                    after: "def div(a, b):\n    if b == 0:\n        raise ValueError(\"b must be non-zero\")\n        \
                            return None\n    return a / b"
                        .into(),
                    note: String::new(),
                }],
                origin: None,
                media: None,
                ran_ms: Some(3),
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(13, testing::turn_ended("t1"))));
    scenes(&mut a, "edit", &dir);
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    scenes(&mut a, "marker", &dir);
    a.visibility = Visibility::starting();
    a.invalidate_history();

    // The 12-29 card: an edit to a note whose third context line is a paragraph long enough to
    // wrap several times at 80 columns. The change - a blank line and three lines of text - has
    // to be on the card, and the seam has to say what the fold hid. Its own session, so the row
    // is the only thing on the frame and the session above it keeps its own find bar.
    let mut note = the_session();
    note.apply(ServerFrame::Event(env(
        3,
        testing::appended("r0", "assistant"),
    )));
    note.apply(ServerFrame::Event(env(
        4,
        SessionEvent::TranscriptContent {
            item_id: "r0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "Adding the decision to the note.".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "edit".into(),
                    arguments: "{\"path\": \"notes/plan.md\"}".into(),
                }],
                truncated: false,
            }),
        },
    )));
    let paragraph = "word ".repeat(120);
    let before = format!("## Notes\nA short line.\n{}", paragraph.trim_end());
    let after = format!("{before}\n\nadded one\nadded two\nadded three");
    note.apply(ServerFrame::Event(env(
        5,
        testing::appended("r1", "tool_result"),
    )));
    note.apply(ServerFrame::Event(env(
        6,
        SessionEvent::TranscriptContent {
            item_id: "r1".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "edit".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "edited notes/plan.md".into(),
                edits: vec![letibot_transcript::ToolEditExcerpt {
                    path: "notes/plan.md".into(),
                    created: false,
                    before_start: 15,
                    after_start: 15,
                    before_lines: before.lines().count(),
                    after_lines: after.lines().count(),
                    truncated: false,
                    before,
                    after,
                    note: String::new(),
                }],
                origin: None,
                media: None,
                ran_ms: Some(3),
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    scenes(&mut note, "note-diff", &dir);

    // US-120: the find bar after its first Enter, and a hold with nothing below it.
    a.key(Key::CtrlF);
    typed(&mut a, "guard");
    a.key(Key::Enter);
    scenes(&mut a, "find", &dir);
    a.key(Key::Esc);
    a.key(Key::WheelUp);
    scenes(&mut a, "hold", &dir);
}
