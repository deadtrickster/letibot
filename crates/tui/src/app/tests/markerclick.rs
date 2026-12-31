//! A run's marker opens by its parts: a click on the tool calls or the thinking section of
//! `[7 tool calls, 11 thinking lines]` expands that part, and Esc folds it back.

use super::*;

/// One chord under test: its label and the two keys (forward, back) it stands for.
type Chord<'a> = (&'a str, Box<dyn Fn() -> Key>, Box<dyn Fn() -> Key>);

/// The shape of `a_run_of_hidden_rows_draws_one_line_under_the_sentence`: prose ending in
/// a colon, one reasoning row, four tool results - at the conversation rung, one marker.
fn a_run() -> App {
    a_run_of(
        "let me check the file\nand then the other one\nand then the tests",
        0,
    )
}

/// The same run, its reasoning `think` and every result `extra` lines longer.
fn a_run_of(think: &str, extra: usize) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // The operator's own shape: an answer that ENDS IN A COLON, then the work. An
    // assistant row is the conversation, so it is kept - and the marker has to read as
    // the continuation of the sentence it points at.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TranscriptAppended {
            item_id: "s.0".into(),
            kind: "assistant".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    // The row carries the calls as well as the prose - the shape the daemon writes, and the only
    // place a row's target survives: `targets_before` reads the nearest assistant row's
    // `tool_calls` arguments, so proposals alone would leave every target empty.
    let calls: Vec<(&str, &str, &str)> = vec![
        ("c0", "read", "crates/tui/src/app.rs"),
        ("c1", "grep", "ctrl-t"),
        ("c2", "edit", "crates/tui/src/chrome.lisp"),
        ("c3", "read", "crates/tui/src/term.rs"),
    ];
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "here is what I am about to do:".into(),
                tool_calls: calls
                    .iter()
                    .map(|(id, name, arg)| letibot_transcript::ToolCall {
                        id: (*id).into(),
                        name: (*name).into(),
                        arguments: format!("{{\"path\": \"{arg}\"}}"),
                    })
                    .collect(),
                truncated: false,
            }),
        },
    )));
    // One reasoning block, then four tool results - all hidden, all contiguous.
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::TranscriptAppended {
            item_id: "s.1".into(),
            kind: "reasoning".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::TranscriptContent {
            item_id: "s.1".into(),
            item: Box::new(TranscriptItem::Reasoning {
                text: think.into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            }),
        },
    )));
    for (i, (call, name, _arg)) in calls.iter().enumerate() {
        let id = format!("s.{}", i + 2);
        a.apply(ServerFrame::Event(env(
            (i as u64) * 2 + 5,
            testing::appended(&id, "tool_result"),
        )));
        a.apply(ServerFrame::Event(env(
            (i as u64) * 2 + 6,
            SessionEvent::TranscriptContent {
                item_id: id.clone(),
                item: Box::new(TranscriptItem::ToolResult {
                    call_id: (*call).into(),
                    name: (*name).into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: std::iter::once(format!("CONTENTS-{i}"))
                        .chain((0..extra).map(|j| format!("LINE-{i}-{j}")))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    ran_ms: None,
                    decision: None,
                    blobs: Vec::new(),
                }),
            },
        )));
    }
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    a
}

/// Where `needle` starts on the screen, as (x, y).
fn find(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate() {
        let cells: String = crate::app::keyhints::cells(l).into_iter().collect();
        if let Some(x) = cells.find(needle) {
            let x = cells[..x].chars().count();
            return (x as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", screen.join("\n"));
}

/// Where the LAST `needle` starts on the screen - for a frame holding two markers of the same
/// shape, where the test means the lower one.
fn find_last(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate().rev() {
        let cells: String = crate::app::keyhints::cells(l).into_iter().collect();
        if let Some(x) = cells.rfind(needle) {
            let x = cells[..x].chars().count();
            return (x as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", screen.join("\n"));
}

#[test]
fn a_click_on_the_tool_calls_opens_them_and_esc_folds_them_back() {
    let mut a = a_run();
    let screen = a.screen(200, 40);
    let (x, y) = find(&screen, "4 tool calls");
    assert_eq!(a.key(Key::Click { x: x + 1, y }), None);
    let open = a.screen(200, 40).join("\n");
    assert!(
        open.contains("CONTENTS-0"),
        "the tool calls are open:\n{open}"
    );
    assert!(
        !open.contains("let me check the file"),
        "and only the tool calls:\n{open}"
    );
    assert_eq!(a.key(Key::Esc), None);
    let folded = a.screen(200, 40).join("\n");
    assert!(
        !folded.contains("CONTENTS-0"),
        "esc folds them back:\n{folded}"
    );
    assert!(
        folded.contains("[4 tool calls, 3 thinking lines]"),
        "{folded}"
    );
}

/// The sweep's US-114: the marker counted WRAPPED screen lines, so one run read `[84 thinking
/// lines]` at 80 columns and `[47]` at 200, and `[13]` became `[5]` when the round's rows
/// regrouped, the live buffer and the settled row each wrapped to the frame. The count is of the
/// lines the model wrote: it moves with the thinking and with nothing else.
#[test]
fn the_markers_thinking_count_is_the_models_own_lines_whatever_the_width() {
    // One paragraph the model wrote as ONE line, 400-odd columns of it.
    let long = "one long paragraph of thought that the model wrote as a single line ".repeat(6);
    for w in [80usize, 120, 200] {
        let mut a = a_run_of(long.trim_end(), 0);
        let screen = a.screen(w, 40).join("\n");
        assert!(
            screen.contains("[4 tool calls, 1 thinking line]"),
            "w={w}: the count moved with the terminal: {screen}"
        );
    }
}

#[test]
fn a_click_on_the_thinking_lines_opens_them() {
    let mut a = a_run();
    let screen = a.screen(200, 40);
    let (x, y) = find(&screen, "3 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40).join("\n");
    assert!(
        open.contains("let me check the file"),
        "the thinking is open:\n{open}"
    );
    assert!(
        open.contains("CONTENTS-0"),
        "and the calls it announced are under it, not folded into the header:\n{open}"
    );
}

/// Two steps of one turn in the order the engine writes them: a thought, the calls it announced
/// and their results, the next thought - at the rung that hides the working.
fn two_steps() -> App {
    let thought = |text: &str| TranscriptItem::Reasoning {
        text: text.into(),
        field: letibot_transcript::ReasoningField::ReasoningContent,
        truncated: false,
    };
    let call = |id: &str, path: &str| letibot_transcript::ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: format!("{{\"path\": \"{path}\"}}"),
    };
    let said = |text: &str, calls: Vec<letibot_transcript::ToolCall>| TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: calls,
        truncated: false,
    };
    let result = |call: &str| TranscriptItem::ToolResult {
        call_id: call.into(),
        name: "read".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: format!("RESULT-{call}"),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "reasoning",
        thought("THOUGHT-A let me look at these two"),
    );
    shell_row(
        &mut a,
        3,
        "s.1",
        "assistant",
        said("", vec![call("c0", "a.rs"), call("c1", "b.rs")]),
    );
    shell_row(&mut a, 5, "s.2", "tool_result", result("c0"));
    shell_row(&mut a, 7, "s.3", "tool_result", result("c1"));
    shell_row(
        &mut a,
        9,
        "s.4",
        "reasoning",
        thought("THOUGHT-B now the third one"),
    );
    shell_row(
        &mut a,
        11,
        "s.5",
        "assistant",
        said("", vec![call("c2", "c.rs")]),
    );
    shell_row(&mut a, 13, "s.6", "tool_result", result("c2"));
    shell_row(
        &mut a,
        15,
        "s.7",
        "assistant",
        said("all done.", Vec::new()),
    );
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    a
}

/// A run lifted on its thinking draws the calls too, each thought followed by the calls it
/// announced - the transcript's own order, which is the order the model worked in. A thought that
/// ends "let me look here:" has its call under it, not the NEXT thought. Collapsed is one header
/// still.
#[test]
fn a_thinking_lift_draws_each_thought_and_then_the_calls_it_announced() {
    let mut a = two_steps();
    let closed = a.screen(200, 40).join("\n");
    assert!(
        closed.contains("[3 tool calls, 2 thinking lines]"),
        "the premise: one marker, collapsed:\n{closed}"
    );
    for hidden in [
        "THOUGHT-A",
        "THOUGHT-B",
        "RESULT-c0",
        "RESULT-c1",
        "RESULT-c2",
    ] {
        assert!(
            !closed.contains(hidden),
            "{hidden} is drawn while the run is folded:\n{closed}"
        );
    }
    let (x, y) = find(&a.screen(200, 40), "2 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40);
    let frame = open.join("\n");
    assert!(
        frame.contains("[3 tool calls, 2 thinking lines]"),
        "the header still counts the whole run:\n{frame}"
    );
    let mut above = find(&open, "[3 tool calls").1;
    for needle in [
        "THOUGHT-A",
        "RESULT-c0",
        "RESULT-c1",
        "THOUGHT-B",
        "RESULT-c2",
        "all done.",
    ] {
        let row = find(&open, needle).1;
        assert!(
            row > above,
            "{needle:?} is not under what precedes it:\n{frame}"
        );
        above = row;
    }
}

/// The pointer over a part lights that part, as over any other clickable thing.
#[test]
fn hovering_a_part_of_the_marker_lights_it() {
    let mut a = a_run();
    let screen = a.screen(200, 40);
    let (x, y) = find(&screen, "4 tool calls");
    a.key(Key::Hover { x: x + 1, y });
    let lit = a.screen(200, 40);
    assert!(
        lit[y as usize].contains("\x1b[22m"),
        "{:?}",
        lit[y as usize]
    );
}

/// No light is left on what a click opened: the light comes from the frame that is drawn, so the
/// rows a click put under the pointer are lit only if they are clickable. The marker IS drawn again
/// - an open run's header and its clauses are the toggle - and only the content it opened stays dark.
///
/// The marker's ROW moves with the run: closed at the foot it takes the frame's air (`App::marker_row`),
/// and open it is the header of the rows the click lifted. So the pointer, which the click left where
/// the marker was, is aimed at the marker's own row before the last question is asked - and nothing
/// under the old pointer is lit, because nothing there is clickable.
#[test]
fn a_click_that_opens_a_run_leaves_no_light_on_what_it_opened() {
    let mut a = a_run();
    let screen = a.screen(200, 40);
    let (x, y) = find(&screen, "3 thinking lines");
    a.key(Key::Hover { x: x + 1, y });
    assert!(
        a.screen(200, 40)[y as usize].contains("\x1b[22m"),
        "the premise"
    );
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40);
    let (mx, marker) = find(&open, "thinking lines");
    for (i, l) in open.iter().enumerate() {
        if i == marker as usize {
            continue;
        }
        assert!(
            !l.contains("\x1b[22m"),
            "row {i} is lit after the click, and nothing there is clickable: {l:?}"
        );
    }
    // The marker, drawn again as the header of the rows the click lifted: the one row a light may be.
    a.key(Key::Hover {
        x: mx + 1,
        y: marker,
    });
    let open = a.screen(200, 40);
    for (i, l) in open.iter().enumerate() {
        if i == marker as usize {
            continue;
        }
        assert!(
            !l.contains("\x1b[22m"),
            "row {i} is lit after the click: {l:?}"
        );
    }
    assert!(
        open[marker as usize].contains("\x1b[22m"),
        "the clause under the pointer is a button and does not say so: {:?}",
        open[marker as usize]
    );
}

/// A run opened by a click still scrolls, both ways and to both ends. The click names the run in
/// `payload_sel`, which is also how an open ctrl-v window is named, so a scroll key asking only
/// `payload_sel.is_some()` sent the run's wheel and page keys to a window that is not there.
fn opened_run_scrolls(clause: &str, shown: &str) {
    let think: Vec<String> = (0..132).map(|i| format!("THINK-{i:03}")).collect();
    let mut a = a_run_of(&think.join("\n\n"), 3);
    let (w, h) = (100usize, 16usize);
    let screen = a.screen(w, h);
    let (x, y) = find(&screen, clause);
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(w, h).join("\n");
    assert!(open.contains(shown), "the run is open:\n{open}");
    // And the bar does not offer a window's keys for a run that has no window.
    assert!(
        !open.contains("page the result") && open.contains("esc folds the run back"),
        "{open}"
    );
    let (wx, wy) = find(&a.screen(w, h), shown);
    let top = "here is what I am about to do";
    // The run's last row is its last call's card, whichever clause opened it: a thinking lift
    // draws the calls too.
    let bottom = "CONTENTS-3";
    let mut keys: Vec<Chord> = vec![
        (
            "the wheel",
            Box::new(move || Key::Wheel {
                up: true,
                x: wx,
                y: wy,
            }),
            Box::new(move || Key::Wheel {
                up: false,
                x: wx,
                y: wy,
            }),
        ),
        (
            "the wheel keys",
            Box::new(|| Key::WheelUp),
            Box::new(|| Key::WheelDown),
        ),
        (
            "the page keys",
            Box::new(|| Key::PageUp),
            Box::new(|| Key::PageDown),
        ),
        ("the arrows", Box::new(|| Key::Up), Box::new(|| Key::Down)),
    ];
    for (name, up, down) in keys.drain(..) {
        let start = a.screen(w, h).join("\n");
        assert!(
            !start.contains(top),
            "{name} starts at the bottom:\n{start}"
        );
        for _ in 0..200 {
            a.key(up());
            if a.screen(w, h).join("\n").contains(top) {
                break;
            }
        }
        let at_top = a.screen(w, h).join("\n");
        assert!(at_top.contains(top), "{name} reaches the top:\n{at_top}");
        let mut moved = false;
        for _ in 0..200 {
            let before = a.screen(w, h).join("\n");
            a.key(down());
            let s = a.screen(w, h).join("\n");
            moved |= s != before;
            if s.contains(bottom) && s == before {
                break;
            }
        }
        let at_bottom = a.screen(w, h).join("\n");
        assert!(moved, "{name} moved the view down");
        assert!(
            at_bottom.contains(bottom) && !at_bottom.contains(top),
            "{name} reaches the bottom:\n{at_bottom}"
        );
        assert!(a.following(), "{name} at the bottom follows again");
        assert!(a.run_is_open(), "{name} leaves the run open");
    }
}

/// The open run's rows unfold on a click, so the pointer is the hand over them.
#[test]
fn the_rows_of_an_open_run_show_the_hand() {
    let mut a = a_run();
    let screen = a.screen(200, 40);
    let (x, y) = find(&screen, "4 tool calls");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40);
    let (cx, cy) = find(&open, "CONTENTS-0");
    a.take_pointer();
    a.key(Key::Hover { x: cx, y: cy });
    a.screen(200, 40);
    assert_eq!(
        a.take_pointer(),
        Some(true),
        "no hand over an open run's row"
    );
    a.key(Key::Hover { x: 0, y: 0 });
    assert_eq!(a.take_pointer(), Some(false));
}

#[test]
fn a_run_opened_on_its_thinking_scrolls_to_both_ends() {
    opened_run_scrolls("thinking lines", "CONTENTS-3");
}

#[test]
fn a_run_opened_on_its_tool_calls_scrolls_to_both_ends() {
    opened_run_scrolls("tool calls", "CONTENTS-3");
}

// ───────────────── one switch: the click, the chord and esc ─────────────────

/// A head at `read-edits` with a turn in flight that has thought and committed no row - the
/// state the operator's click is made in. The rung hides the working, so the live pane draws its
/// own marker and the thinking is behind it; that is the marker whose thinking clause they click.
fn a_live_thought(thought: &str) -> App {
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        SessionEvent::TurnStarted {
            turn_id: "r1".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        2,
        1_100,
        testing::reasoning("r1", thought),
    )));
    a
}

/// The frame, as a person reads it.
fn frame(a: &mut App) -> String {
    a.screen(100, 30).join("\n")
}

/// A click on the thinking clause and `ctrl-r` flip one state. The click lifts a run, `ctrl-r` moved
/// a `Fold` - two fields, so neither key could reach the other's, and the lift had no key that
/// closed it at all. They are one state now, asked of what is drawn, and every door goes through it.
#[test]
fn a_click_on_thinking_and_ctrl_r_are_one_verb() {
    const THOUGHT: &str = "THINK-LIVE the round's thinking, no row yet";
    let mut a = a_live_thought(THOUGHT);
    assert!(
        !frame(&mut a).contains(THOUGHT),
        "the premise: it starts closed"
    );

    // The click opens it.
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert!(
        frame(&mut a).contains(THOUGHT),
        "the click opened the thinking:\n{}",
        frame(&mut a)
    );
    assert!(a.thinking_open());

    // `ctrl-r` closes what a click opened.
    a.key(Key::CtrlR);
    assert!(!a.thinking_open(), "ctrl-r left the state open");
    assert!(
        !frame(&mut a).contains(THOUGHT),
        "ctrl-r did not close what the click opened:\n{}",
        frame(&mut a)
    );

    // And it opens what the click closed - the newest run there is, at a rung that hides the
    // thinking and so cannot express it any other way.
    a.key(Key::CtrlR);
    assert!(a.thinking_open(), "ctrl-r did not open it again");
    assert!(
        frame(&mut a).contains(THOUGHT),
        "ctrl-r opened nothing:\n{}",
        frame(&mut a)
    );

    // `esc` returns to the default from either spelling of open.
    a.key(Key::Esc);
    assert!(!a.thinking_open(), "esc left the state open");
    assert!(
        !frame(&mut a).contains(THOUGHT),
        "esc did not return it to the default:\n{}",
        frame(&mut a)
    );
    // And the exit is on the screen: the marker that names the state is drawn again.
    assert!(
        frame(&mut a).contains("thinking line"),
        "the marker the reader clicks is not on the screen:\n{}",
        frame(&mut a)
    );
}

/// The pane's half of the same rule: a turn in flight lifted on its thinking draws the call it is
/// running under the thought, not folded into the marker - each thought, then the calls it made.
#[test]
fn a_live_thinking_lift_draws_the_running_call_under_the_thought() {
    const THOUGHT: &str = "THINK-LIVE-CALL the round's thinking, no row yet";
    let mut a = a_live_thought(THOUGHT);
    // The round's first call, proposed and started, with no result row yet.
    a.apply(ServerFrame::Event(env_at(
        3,
        1_150,
        testing::proposed("r1", "c9", "read"),
    )));
    a.apply(ServerFrame::Event(env_at(
        4,
        1_160,
        SessionEvent::ToolStarted {
            turn_id: "r1".into(),
            call_id: "c9".into(),
            name: "read".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    let closed = frame(&mut a);
    assert!(
        !closed.contains(THOUGHT) && !closed.contains("Reading"),
        "the premise: the thought and the call are both behind the marker:\n{closed}"
    );
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(100, 30);
    let thought = find(&open, THOUGHT).1;
    let call = find(&open, "Reading").1;
    assert!(
        call > thought,
        "the running call is not under the thought it announced:\n{}",
        open.join("\n")
    );
}

/// A second click on the same clause puts it back, on a LANDED run with a real `Key::Click`: the case
/// that needs the marker to still be drawn while the run is open, because an open run's marker is
/// its header and therefore the toggle. A click that only sets the lift cannot put it back.
#[test]
fn a_second_click_on_the_same_clause_puts_it_back() {
    let mut a = a_run();
    let (x, y) = find(&a.screen(200, 40), "3 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40).join("\n");
    assert!(
        open.contains("let me check the file"),
        "the first click opens the thinking:\n{open}"
    );
    // The marker is still on the screen, and its clause is still a target - that is what makes
    // the second press a click at all.
    let (x, y) = find(&a.screen(200, 40), "3 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    assert!(!a.thinking_open(), "the second click did not close it");
    let closed = a.screen(200, 40).join("\n");
    assert!(
        !closed.contains("let me check the file"),
        "and it is off the screen:\n{closed}"
    );
    assert_eq!(a.lift, None);
}

/// The marker is drawn while the run it opened is open: it is the counts line that says what is open
/// and the only thing on the frame that toggles it back. Both walks must ask for it even when the
/// run is closed, or a click lifts the run and its marker vanishes with it.
#[test]
fn an_open_runs_marker_is_drawn_over_the_rows_it_lifted() {
    let mut a = a_run();
    let before = a.screen(200, 40).join("\n");
    assert!(
        before.contains("[4 tool calls, 3 thinking lines]"),
        "the premise: one marker, closed:\n{before}"
    );
    let (x, y) = find(&a.screen(200, 40), "3 thinking lines");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 40).join("\n");
    assert!(
        open.contains("[4 tool calls, 3 thinking lines]"),
        "the marker went away when the run opened:\n{open}"
    );
    assert!(
        open.contains("let me check the file"),
        "and the rows it stands over are drawn under it:\n{open}"
    );
    // The header comes first - it is the run's first line, not a line under its content.
    let header = open
        .lines()
        .position(|l| l.contains("4 tool calls"))
        .expect("the marker is on the screen");
    let body = open
        .lines()
        .position(|l| l.contains("let me check the file"))
        .expect("the thinking is on the screen");
    assert!(
        header < body,
        "the marker is under the rows it lifted:\n{open}"
    );
}

/// Esc on a ctrl-v window closes the window and nothing else: the arm once ended in
/// `set_thinking(false)`, which at a drawing rung goes through `set_verbosity` - so closing an
/// unrelated window folded the reasoning and rewrote `head.toml`. The fold's Esc is a later arm.
#[test]
fn esc_on_a_window_does_not_fold_the_thinking() {
    const THOUGHT: &str = "THINK-WINDOW a thought the reader opened";
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: THOUGHT.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    // A long result, so `ctrl-v` has a window to open (`newest_payload_row`).
    shell_row(
        &mut a,
        3,
        "s.t1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "LINE-0\nLINE-1\nLINE-2\nLINE-3".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a.key(Key::CtrlR);
    assert!(
        a.thinking_open(),
        "the premise: the reader opened the thinking"
    );
    a.key(Key::CtrlV);
    assert!(a.payload_window_open(), "the premise: a window is up");
    a.key(Key::Esc);
    assert!(!a.payload_window_open(), "esc closed the window");
    assert!(
        a.thinking_open(),
        "closing a window folded the thinking with it"
    );
    // And the next press is the fold's own - the general arm, which is what `esc` means when no
    // panel is in front of it.
    a.key(Key::Esc);
    assert!(!a.thinking_open(), "the second esc did not close the fold");
}

/// `ctrl-r` will not open a run that holds no thinking: it is the thinking's key, and a CALLS-ONLY
/// run is what its own `tool calls` clause opens. The press is refused, with words.
#[test]
fn ctrl_r_will_not_open_a_run_that_holds_no_thinking() {
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    // A run of calls and nothing else: three results, no reasoning row at all.
    for i in 0..3u64 {
        let id = format!("s.{i}");
        a.apply(ServerFrame::Event(env(
            1 + i * 2,
            testing::appended(&id, "tool_result"),
        )));
        a.apply(ServerFrame::Event(env(
            2 + i * 2,
            SessionEvent::TranscriptContent {
                item_id: id,
                item: Box::new(TranscriptItem::ToolResult {
                    call_id: format!("c{i}"),
                    name: "bash".into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload: format!("CONTENTS-{i}"),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    ran_ms: None,
                    decision: None,
                    blobs: Vec::new(),
                }),
            },
        )));
    }
    let before = a.screen(100, 30).join("\n");
    assert!(
        before.contains("[3 tool calls]"),
        "the premise: a calls-only run, folded:\n{before}"
    );
    a.key(Key::CtrlR);
    assert_eq!(
        a.lift, None,
        "the press lifted a run with no thinking in it"
    );
    let after = a.screen(100, 30).join("\n");
    assert!(
        after.contains("[3 tool calls]"),
        "the run's marker is gone and nothing is in its place:\n{after}"
    );
    assert!(
        after.contains("nothing to open"),
        "the press said nothing, so it reads as a key that does not work:\n{after}"
    );
}

/// A new round drops the pane's lift even when the boundary carries no clock: `same_turn`'s `None`
/// arm asks whether the previous pane still reads `Running`, so a wake turn over a running turn is
/// indistinguishable from another round - and a lift on the live tail is the round that is over.
#[test]
fn a_new_round_drops_the_panes_lift_without_a_clock() {
    const THOUGHT: &str = "THINK-WAKE the round that is over";
    let mut a = a_live_thought(THOUGHT);
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert_eq!(
        a.lift,
        Some(Show::Thinking),
        "the premise: the click lifted it"
    );
    a.apply(ServerFrame::Event(env_at(
        3,
        1_200,
        SessionEvent::TurnStarted {
            turn_id: "r2".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            // No clock: a turn the daemon ran without stamping it.
            began_ms: None,
        },
    )));
    assert_eq!(a.lift, None, "the pane's lift followed into the next round");
}

/// The pane's own marker opens a PANEL, not a ctrl-v window: `payload_sel` names both, and
/// `run_open_at` answers *is this row of the open run*, which for the live tail's sentinel is no row
/// at all - so `App::run_is_open` answers the sentinel itself rather than either extreme.
#[test]
fn the_live_markers_panel_is_a_run_and_not_a_window() {
    const THOUGHT: &str = "THINK-PANEL the round's thinking";
    let mut a = a_live_thought(THOUGHT);
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert!(
        a.run_is_open(),
        "the panel on the pane's own marker does not read as a run"
    );
    // One sentinel for one panel: what the click stored is what the chord addresses.
    assert_eq!(
        a.payload_sel.as_deref(),
        a.newest_openable().as_deref(),
        "a click and `ctrl-t` address the live tail by different strings"
    );
    assert!(
        !a.payload_window_open(),
        "and it reads as a ctrl-v window, which it is not"
    );
    let open = frame(&mut a);
    assert!(
        open.contains("esc folds the run back"),
        "the exit is not named:\n{open}"
    );
    assert!(
        !open.contains("page the result"),
        "a window's keys for a window that is not there:\n{open}"
    );
}

/// A panel opened on the pane's own counter scrolls the conversation, not a phantom window: the
/// click sets the live-tail sentinel, `run_open_at` answers no for every row, and without
/// `run_is_open` answering the sentinel the page keys and the wheel would page a window nobody draws.
#[test]
fn a_panel_on_the_live_counter_scrolls_the_conversation() {
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    // Rows above the pane to scroll back into. The view scrolls by ROW, so a transcript of
    // nothing but the live pane has nowhere to go: this is the history a reader is reading when
    // they reach for the wheel.
    let mut seq = 1u64;
    for i in 0..20 {
        let id = format!("s.u{i}");
        a.apply(ServerFrame::Event(env(seq, testing::appended(&id, "user"))));
        a.apply(ServerFrame::Event(env(
            seq + 1,
            SessionEvent::TranscriptContent {
                item_id: id,
                item: Box::new(operator_row(&format!("question number {i}"))),
            },
        )));
        seq += 2;
    }
    a.apply(ServerFrame::Event(env_at(
        seq,
        1_000,
        SessionEvent::TurnStarted {
            turn_id: "r1".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        seq + 1,
        1_100,
        testing::reasoning("r1", "THINK-ONE the round's thinking"),
    )));
    let (w, h) = (100usize, 16usize);
    let (x, y) = find(&a.screen(w, h), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    // The state facts first: one panel, and it is a run.
    assert!(a.run_is_open(), "the panel does not read as a run");
    assert!(
        !a.payload_window_open(),
        "the panel reads as a ctrl-v window, which it is not"
    );
    let open = a.screen(w, h).join("\n");
    assert!(
        open.contains("esc folds the run back"),
        "the exit is not named:\n{open}"
    );
    assert!(
        !open.contains("page the result"),
        "a window's keys for a window that is not there:\n{open}"
    );
    // And the keys move the conversation. `following()` is the honest predicate here - the
    // view holds a ROW, and `scroll` is recomputed from it at the next draw - and a key that paged
    // a payload window instead leaves the view exactly where it was.
    assert!(a.following(), "the premise: the view is at the tail");
    for (name, up, down) in [
        ("up/down", Key::Up, Key::Down),
        ("page-up/down", Key::PageUp, Key::PageDown),
        ("the wheel", Key::WheelUp, Key::WheelDown),
    ] {
        a.key(up);
        assert!(!a.following(), "{name} did not move the conversation");
        a.key(down);
        assert!(a.following(), "{name} did not bring it back to the tail");
    }
}

/// A click on a different run's counter does not leave the first one latched - one panel, one
/// kind, one run: the lift names the run it was thrown on, and the run before it is drawn as the
/// rung draws it.
#[test]
fn a_click_on_another_runs_counter_does_not_leave_the_first_open() {
    const FIRST: &str = "THINK-FIRST the earlier run's thinking";
    const SECOND: &str = "THINK-SECOND the later run's thinking";
    let mut a = app();
    a.visibility = Visibility::of(Profile::READ_EDITS);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("s.u1", "user"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.u1".into(),
            item: Box::new(operator_row("first question")),
        },
    )));
    shell_row(
        &mut a,
        3,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: FIRST.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    // A drawn row between them ends the first run, so the second is a run of its own.
    shell_row(
        &mut a,
        5,
        "s.a1",
        "assistant",
        TranscriptItem::Assistant {
            text: "the first answer".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    shell_row(
        &mut a,
        7,
        "s.r2",
        "reasoning",
        TranscriptItem::Reasoning {
            text: SECOND.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    // Both clauses are on the screen as markers; click the FIRST one.
    let screen = a.screen(100, 30);
    let (x, y) = find(&screen, "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert!(frame(&mut a).contains(FIRST), "the first run opened");
    assert_eq!(a.lift, Some(Show::Thinking));
    // And now a click on the SECOND run's thinking clause - the lower of the two markers, which
    // is why the locator is `find_last`: both say `1 thinking line`, and the first run's header
    // stays on the screen now that it is open.
    let screen = a.screen(100, 30);
    let (x, y) = find_last(&screen, "thinking line");
    a.key(Key::Click { x: x + 1, y });
    let now = frame(&mut a);
    assert!(
        !now.contains(FIRST),
        "the first run is still latched open:\n{now}"
    );
    assert!(now.contains(SECOND), "the second run is open:\n{now}");
}

/// A click does not follow the operator into the next turn: the click opens the pane's thinking, the
/// round's rows land and the panel follows them (`carry_live_open` moves the ADDRESS, never the
/// value), and a new TURN starts at the default. A lift re-applied every round's end latched.
#[test]
fn a_click_does_not_follow_into_the_next_turn() {
    const FIRST: &str = "THINK-FIRST the turn the reader clicked";
    const SECOND: &str = "THINK-SECOND the turn after it";
    let mut a = a_live_thought(FIRST);
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    assert!(
        frame(&mut a).contains(FIRST),
        "the premise: the click opened it"
    );
    // The round's thinking lands as a row and the turn ends: the panel follows the rows it became.
    shell_row(
        &mut a,
        3,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: FIRST.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    a.apply(ServerFrame::Event(env_at(
        5,
        1_400,
        finished_costing("r1", None),
    )));
    assert_eq!(
        a.lift,
        Some(Show::Thinking),
        "the panel is still open on the rows the work became"
    );
    // The next turn. No key, no click: the operator typed a prompt.
    a.apply(ServerFrame::Event(env_at(
        6,
        2_000,
        SessionEvent::TurnStarted {
            turn_id: "r2".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(2_000),
        },
    )));
    assert_eq!(a.lift, None, "the click followed into the next turn");
    a.apply(ServerFrame::Event(env_at(
        7,
        2_100,
        testing::reasoning("r2", SECOND),
    )));
    let now = frame(&mut a);
    assert!(
        !now.contains(SECOND),
        "the next turn's thinking is drawn open:\n{now}"
    );
    assert!(
        now.contains("thinking line"),
        "and its marker is drawn:\n{now}"
    );
}

/// A round boundary does not touch the thinking: two rounds of one turn, no input between them,
/// draw it the same way in both - folded, behind the marker. The oscillation was the lift's pane
/// half re-applied at each round's end; the fold itself is never written by a boundary.
#[test]
fn a_round_boundary_does_not_touch_the_thinking() {
    const ONE: &str = "THINK-ONE the first round";
    const TWO: &str = "THINK-TWO the second round of the same turn";
    let mut a = a_live_thought(ONE);
    let first = frame(&mut a);
    assert!(!first.contains(ONE), "round one draws it folded:\n{first}");
    assert_eq!(
        a.reasoning,
        Fold::Folded,
        "and the fold is where it started"
    );
    // The round's thinking lands, the turn continues: a second round of the SAME turn.
    shell_row(
        &mut a,
        3,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: ONE.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    a.apply(ServerFrame::Event(env_at(
        5,
        1_400,
        finished_costing("r1", None),
    )));
    a.apply(ServerFrame::Event(env_at(
        6,
        1_500,
        SessionEvent::TurnStarted {
            turn_id: "r2".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        7,
        1_600,
        testing::reasoning("r2", TWO),
    )));
    let second = frame(&mut a);
    assert!(
        !second.contains(TWO),
        "round two draws it open, having drawn round one folded:\n{second}"
    );
    assert_eq!(a.reasoning, Fold::Folded, "and no boundary moved the fold");
    assert_eq!(a.lift, None, "and no boundary threw the switch");
}

/// A frame changes nothing - three draws with no input are the same lines, and a click that has
/// been made is the same state on every frame after it. A state re-derived or re-applied at DRAW
/// time is the shape that made one session latch and another oscillate.
#[test]
fn frames_with_no_input_do_not_move_the_switch() {
    const THOUGHT: &str = "THINK-STEADY the round's thinking";
    let mut a = a_live_thought(THOUGHT);
    let closed = [frame(&mut a), frame(&mut a), frame(&mut a)];
    assert_eq!(closed[0], closed[1], "two frames of one state differ");
    assert_eq!(closed[1], closed[2], "two frames of one state differ");

    // One click, and the state it sets is the same on every frame drawn after it.
    let (x, y) = find(&a.screen(100, 30), "thinking line");
    a.key(Key::Click { x: x + 1, y });
    let open = [frame(&mut a), frame(&mut a), frame(&mut a)];
    assert_eq!(open[0], open[1], "the click is re-applied per frame");
    assert_eq!(open[1], open[2], "the click is re-applied per frame");
    assert!(open[0].contains(THOUGHT), "the click opened nothing");
    assert_ne!(closed[0], open[0], "the click changed nothing at all");
}

/// `ctrl-r` above the bottom rung is still the fold - `terse` draws the reasoning rows (folded)
/// and the ladder can draw them open, so the chord must move the fold there and not look for a run
/// to lift. The two spellings are chosen by what the rung DRAWS, and `terse` draws the thinking.
#[test]
fn ctrl_r_at_terse_still_moves_the_fold() {
    const THOUGHT: &str = "THINK-TERSE a thought with a row of its own";
    let mut a = app();
    a.visibility = Visibility::of(Profile::TERSE);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: THOUGHT.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    assert!(!frame(&mut a).contains(THOUGHT), "terse draws it folded");
    a.key(Key::CtrlR);
    assert_eq!(a.reasoning, Fold::Open, "ctrl-r did not move the fold");
    assert!(a.thinking_open());
    assert!(frame(&mut a).contains(THOUGHT), "and it is drawn open");
    a.key(Key::CtrlR);
    assert_eq!(a.reasoning, Fold::Folded, "ctrl-r did not move it back");
    assert!(!frame(&mut a).contains(THOUGHT));
}

/// `esc` returns the thinking to the default from the chord's spelling too - a landed thought,
/// the fold opened with `ctrl-r`, and one Esc.
#[test]
fn esc_returns_the_fold_to_its_default() {
    const THOUGHT: &str = "THINK-LANDED a thought with a row of its own";
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.r1",
        "reasoning",
        TranscriptItem::Reasoning {
            text: THOUGHT.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        },
    );
    assert!(!frame(&mut a).contains(THOUGHT), "it starts folded");
    a.key(Key::CtrlR);
    assert!(a.thinking_open(), "ctrl-r opened it");
    assert!(frame(&mut a).contains(THOUGHT), "and it is drawn");
    a.key(Key::Esc);
    assert!(!a.thinking_open(), "esc left it open");
    assert!(
        !frame(&mut a).contains(THOUGHT),
        "esc did not return it to the default:\n{}",
        frame(&mut a)
    );
    assert_eq!(a.reasoning, Fold::Folded, "and the fold itself is closed");
}

// ───────────────── the open run's rows: `/t`, a click, esc ─────────────────

/// A run of long results opened on its tool calls, folded to the first line of each.
fn an_open_run_of_long_results() -> App {
    let mut a = a_run_of("one thought", 6);
    let (x, y) = find(&a.screen(200, 60), "4 tool calls");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 60).join("\n");
    assert!(open.contains("CONTENTS-0"), "{open}");
    assert!(!open.contains("LINE-0-5"), "the rows start folded:\n{open}");
    a
}

#[test]
fn slash_t_on_an_open_run_unfolds_its_rows_and_keeps_it_open() {
    let mut a = an_open_run_of_long_results();
    assert_eq!(a.command("t"), None);
    assert!(a.run_is_open(), "/t closed the run");
    assert!(!a.tools.is_open(), "/t moved the transcript-wide fold");
    let open = a.screen(200, 60).join("\n");
    assert!(
        open.contains("LINE-0-5"),
        "the rows did not unfold:\n{open}"
    );
    // Again folds them, still open.
    a.command("t");
    assert!(a.run_is_open());
    assert!(!a.screen(200, 60).join("\n").contains("LINE-0-5"));
}

#[test]
fn a_click_on_a_cards_header_unfolds_only_that_card() {
    let mut a = an_open_run_of_long_results();
    // The header is a door, and it moves that card alone.
    let (x, y) = find(&a.screen(200, 60), "crates/tui/src/app.rs");
    a.key(Key::Click { x: x + 1, y });
    assert!(a.run_is_open(), "the click closed the run");
    assert!(!a.tools.is_open());
    let open = a.screen(200, 60).join("\n");
    assert!(
        open.contains("LINE-0-5"),
        "the clicked card did not unfold:\n{open}"
    );
    assert!(
        !open.contains("LINE-1-5"),
        "another card unfolded with it:\n{open}"
    );
}

/// The 2026-12-31 phone report: the row under a card's header is part of that card. A click there
/// unfolds it and no other. Selection is untouched by this - a drag, a double click and a triple
/// click are answered before the act (`App::release`) - so what is left for a plain click on a
/// card is the card's own verb.
#[test]
fn a_click_on_a_cards_body_row_unfolds_only_that_card() {
    let mut a = an_open_run_of_long_results();
    let (bx, by) = find(&a.screen(200, 60), "CONTENTS-1");
    a.key(Key::Click { x: bx, y: by });
    assert!(a.run_is_open(), "the click closed the run");
    let open = a.screen(200, 60).join("\n");
    assert!(
        open.contains("LINE-1-5"),
        "a click on a card's body row unfolded nothing:\n{open}"
    );
    assert!(
        !open.contains("LINE-0-5"),
        "another card unfolded with it:\n{open}"
    );
}

/// The hover reads the click's table over an OPEN RUN too, and the card is one door at every row
/// it was drawn in: its header, the payload line a folded card shows, and its seam.
#[test]
fn hovering_an_open_runs_card_lights_the_whole_card() {
    let mut a = an_open_run_of_long_results();
    let screen = a.screen(200, 60);
    let (x, header) = find(&screen, "crates/tui/src/app.rs");
    let (bx, body) = find(&screen, "CONTENTS-0");
    let lit = |a: &App| -> Vec<usize> {
        a.hovered
            .as_ref()
            .map(|h| h.rows.iter().map(|(r, _)| *r).collect())
            .unwrap_or_default()
    };

    a.hover_at(x + 1, header);
    let rows = lit(&a);
    assert!(
        rows.contains(&usize::from(header)) && rows.contains(&usize::from(body)),
        "the card's own rows are not one light: {rows:?}"
    );
    a.hover_at(bx + 1, body);
    assert_eq!(
        lit(&a),
        rows,
        "pointing at the body is a different door from pointing at the header"
    );
}

#[test]
fn esc_folds_an_unfolded_run_back_and_the_next_one_starts_folded() {
    let mut a = an_open_run_of_long_results();
    a.command("t");
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.run_is_open());
    assert!(!a.screen(200, 60).join("\n").contains("LINE-0-5"));
    let (x, y) = find(&a.screen(200, 60), "4 tool calls");
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(200, 60).join("\n");
    assert!(
        !open.contains("LINE-0-5"),
        "the new run kept the fold:\n{open}"
    );
}

#[test]
fn slash_t_with_no_run_open_is_still_the_whole_fold() {
    let mut a = a_run_of("one thought", 6);
    a.command("t");
    assert!(a.tools.is_open());
}

/// `ctrl-v` on the live tail opens the sentinel with no kind lifted. When the round ended nothing
/// moved the address off it, so `run_is_open` said no for a name that is no row and the bar offered
/// to page a result there was none of.
#[test]
fn ctrl_v_on_the_live_tail_leaves_no_window_on_a_sentinel() {
    const THOUGHT: &str = "THINK-CTRLV the round's thinking";
    let mut a = a_live_thought(THOUGHT);
    a.key(Key::CtrlV);
    assert_eq!(a.lift, None, "the premise: the chord lifts no kind");
    assert_eq!(
        a.payload_sel.as_deref(),
        Some(crate::app::runclick::LIVE_RUN),
        "the premise: the chord opened the live tail"
    );
    assert!(!a.payload_window_open(), "the premise: it reads as a run");
    // The round ends, and no run of rows takes the pane's place.
    a.apply(ServerFrame::Event(env_at(
        3,
        1_200,
        finished_costing("r1", None),
    )));
    assert_ne!(
        a.payload_sel.as_deref(),
        Some(crate::app::runclick::LIVE_RUN),
        "the panel was left on a sentinel that names no row"
    );
    assert!(!a.payload_window_open(), "a window on nothing is up");
    let open = frame(&mut a);
    assert!(
        !open.contains("page the result"),
        "a window's keys for a window that is not there:\n{open}"
    );
}
