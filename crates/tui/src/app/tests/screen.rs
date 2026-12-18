//! The frame: header, hint bar, the fit, the gutter, the cursor, the title.

use super::*;

/// The window title is the session's name and the folder, follows a rename, falls
/// back to the short id for an untitled session, and carries no control character from
/// a hostile title - the terminal would execute it.
#[test]
fn the_window_title_names_the_session_and_follows_a_rename() {
    let mut a = app();
    assert_eq!(
        a.window_title(),
        "letibot",
        "before a session there is only the program"
    );
    a.apply(hello(
        "s-1791387240666068000",
        vec![brief("s-1791387240666068000", "", false)],
        Hub::new("s-1791387240666068000").snapshot(),
    ));
    // After the hello, which carries the daemon's own workspace.
    a.wiring.workspace = "/Users/dead/Projects/thing".into();
    let untitled = a.window_title();
    assert!(
        untitled.starts_with("thing · "),
        "the folder leads until there is a name: {untitled}"
    );
    assert!(!untitled.contains("leticode"), "{untitled}");
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::SessionRenamed {
            title: "port the parser".into(),
        },
    )));
    assert_eq!(a.window_title(), "port the parser · thing");
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::SessionRenamed {
            title: "evil\u{1b}]0;pwned\u{7}\u{9b}31m title".into(),
        },
    )));
    let written = rano::term::terminal::window_title_text(&a.window_title());
    assert!(
        !written.chars().any(|c| c.is_control()),
        "a control character would reach the terminal: {written:?}"
    );
    assert!(written.starts_with("evil]0;pwned"), "{written:?}");
}

/// The header line shows the session's own printed handle `name@box`, and `/rename` moves it live.
#[test]
fn the_header_shows_the_sessions_printed_handle_and_follows_a_rename() {
    let mut a = app();
    let id = "s-1791387240666068000";
    a.apply(hello(
        id,
        vec![brief(id, "rano", false)],
        Hub::new(id).snapshot(),
    ));
    let header = a.header_line(200);
    assert!(
        header.contains("rano@lab2x1"),
        "the header shows the session's own handle: {header}"
    );
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::SessionRenamed {
            title: "port the parser".into(),
        },
    )));
    let header = a.header_line(200);
    assert!(
        header.contains("port-the-parser@lab2x1"),
        "a title rename updates the handle live: {header}"
    );
}

/// The keymap line is centred, measured on the visible width of an already-painted bar, so the
/// assertion is a BALANCE within one column - an odd remainder has to sit on one side and naming a
/// side would be a rule nobody asked for. An over-long bar centres to itself and keeps its head.
#[test]
fn the_keymap_line_is_centred() {
    let a = app();
    for w in [40usize, 60, 80, 100, 120, 210] {
        let bar = a.hint_bar(w);
        let left = bar.chars().take_while(|c| *c == ' ').count();
        let right = w.saturating_sub(visible_width(&bar));
        assert!(
            left.abs_diff(right) <= 1,
            "w={w}: {left} left, {right} right — the bar is not centred: {bar:?}"
        );
    }
    // And the over-long case keeps its head rather than losing both ends to the middle.
    let narrow = a.hint_bar(20);
    assert_eq!(visible_width(&narrow), 20, "{narrow:?}");
    assert!(narrow.starts_with("ctrl-s"), "the head went: {narrow:?}");
}

/// The branch is on the header, beside the workspace it is a fact about. Both halves matter: a
/// field that is set draws, and a repository this head could not read draws nothing rather than a
/// blank that reads like a clean tree - a lie in the one row nobody checks.
#[test]
fn the_header_carries_the_workspace_branch_and_nothing_when_there_is_none() {
    let mut a = app();
    a.session_id = "s".into();
    a.wiring.workspace = "/home/dead/Projects/letibot".into();
    // The field as the READER leaves it: the state, rendered through the format in force.
    a.git_state = Some(crate::gitfield::GitState {
        branch: "main".into(),
        detached: false,
        behind: None,
        ahead: Some(2),
        stash: None,
        action: None,
        conflict: None,
        staged: None,
        unstaged: Some(1),
        untracked: None,
    });
    a.apply_git_format();
    let header = a.header_line(200);
    assert!(
        header.contains("main") && header.contains("⇡2") && header.contains("!1"),
        "the segments are on the row, gitstatus's own glyphs: {header}"
    );
    // Beside the path and not instead of it: the path is still on the row.
    assert!(header.contains("letibot"), "{header}");

    // Absent draws nothing at all, which is the whole rule: no marks, no placeholder.
    let mut b = app();
    b.session_id = "s".into();
    b.wiring.workspace = "/home/dead/Projects/letibot".into();
    b.git = None;
    assert!(
        !b.header_line(200).contains('⇡'),
        "a header with no reading claims nothing: {}",
        b.header_line(200)
    );
    // And a workspace that is not set draws none of it either.
    let mut c = app();
    c.session_id = "s".into();
    c.git_state = a.git_state.clone();
    c.apply_git_format();
    assert!(
        !c.header_line(200).contains("main"),
        "{}",
        c.header_line(200)
    );
}

/// The money meter: `micros_usd` was computed by the daemon and read only by the one-shot printer,
/// so a session driven from a head never saw it. The header is where a session's facts live, so the
/// meter belongs there rather than on a surface the operator is not using.
#[test]
fn a_metered_turn_puts_its_cost_on_the_header_and_the_total_accumulates() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // A free turn lights nothing: free and unpriced are both "no number",
    // and a `$0.0000` on a local session would be noise on every header.
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(2, finished_costing("t1", None))));
    assert!(!a.header_line(200).contains('$'), "{}", a.header_line(200));

    // Two metered turns, summed.
    a.apply(ServerFrame::Event(env(3, testing::turn_started("t2"))));
    a.apply(ServerFrame::Event(env(4, finished_costing("t2", Some(33)))));
    a.apply(ServerFrame::Event(env(5, testing::turn_started("t3"))));
    a.apply(ServerFrame::Event(env(
        6,
        finished_costing("t3", Some(12_345)),
    )));
    let h = a.header_line(200);
    assert!(h.contains("$0.0124"), "33 + 12345 micro-USD: {h}");

    // The total is the conversation's, not the head's: switching sessions
    // must not carry one session's bill onto another's header.
    a.apply(hello(
        "s2",
        vec![brief("s", "one", false)],
        Hub::new("s2").snapshot(),
    ));
    assert!(!a.header_line(200).contains('$'), "{}", a.header_line(200));
}

#[test]
fn the_quit_card_can_stop_the_daemon_and_can_be_taken_back() {
    let mut a = app();
    a.clock(1_000);
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    a.key(Key::Down);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::StopDaemon),
        "the second row"
    );

    // By number, without moving the cursor: the digit marks the row, and the answer
    // is the Enter after it - a digit that quit on its own stopped the daemon on the first
    // character of a line somebody was typing.
    let mut b = app();
    b.clock(1_000);
    b.key(Key::CtrlC);
    b.key(Key::CtrlC);
    assert_eq!(b.key(Key::Char('2')), None, "the digit marks");
    assert_eq!(b.key(Key::Enter), Some(Action::StopDaemon));

    // Esc takes it back. A card opened by a habit keystroke has to have
    // an answer that is not an exit.
    let mut c = app();
    c.clock(1_000);
    c.key(Key::CtrlC);
    c.key(Key::CtrlC);
    assert!(c.quit_card);
    assert_eq!(c.key(Key::Esc), None);
    assert!(!c.quit_card, "esc closed it");
    assert!(!c.quit, "and the head is staying");
}

#[test]
fn esc_twice_interrupts_a_running_turn_and_says_so_when_nothing_is_running() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    assert_eq!(a.key(Key::Esc), None, "one press arms, it does not fire");
    // …and the hint changes, which is the entire mechanism by which anybody
    // learns the double-tap exists.
    assert!(a.hint_bar(120).contains("again"), "{}", a.hint_bar(120));
    assert!(matches!(a.key(Key::Esc), Some(Action::Interrupt(_))));

    let mut a = app();
    a.clock(1_000);
    a.key(Key::Esc);
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.screen(100, 20).join("\n").contains("nothing is running"));
}

#[test]
fn the_composer_is_a_field_with_a_caret_in_it_and_no_prose() {
    // Three things have to be true of an empty composer: it is inside a container, the caret is in
    // it, and there is no prose in the field telling you to type - a field that says "ask
    // something..." is one nothing says is a text input.
    let mut a = app();
    let screen = a.screen(80, 20);
    let (row, col) = a.cursor().expect("a composer always has a caret");
    assert!(screen[row].contains('│'), "walls: {:?}", screen[row]);
    assert!(screen[row - 1].contains('╭'), "top: {:?}", screen[row - 1]);
    assert!(
        screen[row + 1].contains('╰'),
        "bottom: {:?}",
        screen[row + 1]
    );
    assert!(
        !screen[row].contains("ask something"),
        "no prose inside the field: {:?}",
        screen[row]
    );
    // The caret sits just past the prompt glyph, in an otherwise empty field  -
    // and the field itself sits one gutter in from the terminal's edge.
    assert_eq!(col, 4 + App::GUTTER, "{:?}", screen[row]);

    // And it moves with the text.
    typed(&mut a, "why did the cache miss");
    let screen = a.screen(80, 20);
    let (row2, col2) = a.cursor().unwrap();
    assert_eq!(col2, 4 + App::GUTTER + "why did the cache miss".len());
    assert!(screen[row2].contains("why did the cache miss"));
}

/// The caret is on the body row even when a row has been added above the box. It is the one consumer
/// that computes against the composer's rows WITHOUT composing them, so its offset is
/// `chrome.len() + caret_row`, read after every row above the box is pushed - never a `+1` per site.
#[test]
fn the_caret_is_on_the_body_row_with_a_status_row_above_the_box() {
    let mut a = app();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: "m".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    let screen = a.screen(100, 30);
    let (row, _) = a.cursor().expect("a composer always has a caret");
    // The premise, and it is the whole point of the test: the extra row IS above the box.
    assert!(
        screen[row - 2].contains("Responding"),
        "the premise: the status row is up there: {:?}",
        screen[row - 2]
    );
    assert!(
        screen[row - 1].contains('╭'),
        "and the box's top edge is between it and the body: {:?}",
        screen[row - 1]
    );
    assert!(
        screen[row].contains('│'),
        "the caret is on the body row, between the walls: {:?}",
        screen[row]
    );
    assert!(
        screen[row + 1].contains('╰'),
        "and the bottom edge is below it: {:?}",
        screen[row + 1]
    );
}

/// The frame's rows are inset by one gutter, asserted on EVERY row rather than on the transcript:
/// fixing only the body leaves a header and a composer inset differently from the answer, which
/// reads worse than no margin at all.
#[test]
fn every_row_of_the_frame_starts_one_gutter_in() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::delta("t1", "a paragraph of answer that is long enough to wrap\n"),
    )));
    a.apply(ServerFrame::Event(env(3, testing::appended("s.0", "user"))));
    a.apply(ServerFrame::Event(env(4, testing::content("s.0", "why"))));
    for w in [60usize, 80, 100, 110, 120] {
        let rows = a.screen(w, 24);
        for l in rows.iter().filter(|l| !l.trim().is_empty()) {
            assert!(
                l.starts_with(&" ".repeat(App::GUTTER)),
                "at {w} columns a row is hard left: {l:?}"
            );
            assert!(
                line_width(l) <= w - App::GUTTER,
                "at {w} columns a row overran the right gutter ({}): {l:?}",
                line_width(l)
            );
        }
    }
}

/// A terminal too narrow to spare four columns gives the gutter up before it
/// gives up any content.
#[test]
fn a_very_narrow_terminal_keeps_its_content_and_drops_the_gutter() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(2, testing::delta("t1", "answer\n"))));
    let rows = a.screen(30, 20);
    assert!(
        rows.iter().any(|l| l.starts_with("answer")),
        "the gutter survived a 30-column terminal: {rows:?}"
    );
}

/// `esc` is "I did not mean to change that", which a card of values has to mean: the arrow
/// keys move the cursor and nothing else, and leaving has to leave the setting alone.
#[test]
fn esc_leaves_the_setting_alone() {
    let mut a = app();
    assert_eq!(a.command("verbosity"), None);
    a.key(Key::Down);
    a.key(Key::Down);
    assert_eq!(a.mode_sel, 0, "the cursor moved to the other end");
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.pick.is_none(), "esc closes the card");
    assert_eq!(
        a.visibility.profile(),
        Some(Profile::NORMAL),
        "esc changed the setting it was moving a cursor over"
    );
}

// The count labels on the composer's top edge, as click targets. Every test here draws a frame
// FIRST and aims the click at the columns that frame recorded, because the target is where the
// draw put it - a click against a test's own arithmetic would pass while the operator hit the border.

/// A click on the subagents label opens the subagents pane - `ctrl-g`'s act under the
/// pointer, aimed at the label the frame drew and not at a column the test computed.
#[test]
fn a_click_on_the_subagents_label_opens_the_subagents_pane() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    let screen = a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the frame drew the composer's top edge");
    let (col, w) = hits
        .subagents
        .expect("one subagent is running, so its label is drawn");
    // The frame the click is measured against really does carry the label on that row  -
    // the record and the glass agree, or the click below proves nothing.
    let row = screen
        .get(hits.row)
        .expect("the recorded edge row is in the frame");
    assert!(row.contains("1 subagent running"), "edge row: {row:?}");

    a.key(Key::Click {
        x: (col + w / 2) as u16,
        y: hits.row as u16,
    });
    assert!(
        a.is_open(Surface::Subagents),
        "the click opened the pane its count names"
    );
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("summarize ~/bin/letibot"), "{screen}");
}

/// A click on the jobs label opens the jobs pane AND asks for its rows - exactly the chord's act,
/// not just the flag: `ctrl-q` returns `ListJobs` because the pane needs the daemon's table to
/// draw, and a click that only flipped the flag would open an empty pane.
#[test]
fn a_click_on_the_jobs_label_opens_the_jobs_pane_and_asks_for_its_table() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: "s".into(),
        jobs: vec![letibot_sessionlog::protocol::JobEntry {
            id: "j1".into(),
            command: "cargo build".into(),
            // Nobody named it: these tests are about the row the pane drew before slugs.
            slug: String::new(),
            child: String::new(),
            how: "asked".into(),
            state: "running".into(),
            running: true,
            never_ran: false,
            redirect: None,
            produced: 0,
            cgroup: String::new(),
            elapsed_ms: 10,
        }],
    });
    let screen = a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the frame drew the composer's top edge");
    let (col, w) = hits
        .jobs
        .expect("one job is running, so its label is drawn");
    let row = screen
        .get(hits.row)
        .expect("the recorded edge row is in the frame");
    assert!(row.contains("1 job running"), "edge row: {row:?}");

    assert_eq!(
        a.key(Key::Click {
            x: (col + w / 2) as u16,
            y: hits.row as u16,
        }),
        Some(Action::ListJobs),
        "the click ran the chord's act, table and all"
    );
    assert!(
        a.is_open(Surface::Jobs),
        "the click opened the pane its count names"
    );
}

/// A click one column outside a label opens nothing. The labels are targets because
/// the frame drew them there; the edge around them is furniture, and a click on it is a
/// click nobody claimed - it must not reach a pane by rounding, luck or the gutter.
#[test]
fn a_click_one_column_off_the_labels_opens_nothing() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // Attached first, then the spawn: a `Hello` replaces the whole view, so a live event
    // applied before it would be folded into nothing and the label would never draw.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "watched spawn".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.apply(ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: "s".into(),
        jobs: vec![letibot_sessionlog::protocol::JobEntry {
            id: "j1".into(),
            command: "cargo build".into(),
            // Nobody named it: these tests are about the row the pane drew before slugs.
            slug: String::new(),
            child: String::new(),
            how: "asked".into(),
            state: "running".into(),
            running: true,
            never_ran: false,
            redirect: None,
            produced: 0,
            cgroup: String::new(),
            elapsed_ms: 10,
        }],
    });
    a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the frame drew the composer's top edge");
    let (sub_col, _) = hits.subagents.expect("both labels are drawn");
    let (job_col, job_w) = hits.jobs.expect("both labels are drawn");
    // One column before the leftmost label and one after the rightmost: the fill of the
    // edge, on the labels' own row.
    for x in [sub_col.saturating_sub(1), job_col + job_w] {
        assert_eq!(
            a.key(Key::Click {
                x: x as u16,
                y: hits.row as u16
            }),
            None,
            "a click off every label acted"
        );
    }
    assert!(
        !a.is_open(Surface::Subagents) && !a.is_open(Surface::Jobs),
        "some pane opened anyway"
    );
}

/// A head with nothing in flight draws the edge but no label, and no click along it
/// opens anything. The counts are drawn only while they are true, so the click's target
/// is absent with them - the same frame, the same row, nothing to claim the pointer.
#[test]
fn a_head_with_nothing_running_has_no_label_to_click() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the edge itself is drawn — only its labels are absent");
    assert_eq!(hits.subagents, None, "a zero count drew a subagents target");
    assert_eq!(hits.jobs, None, "a zero count drew a jobs target");
    // And behaviourally: a sweep of the edge row opens neither pane.
    for x in (0..100u16).step_by(7) {
        assert_eq!(
            a.key(Key::Click {
                x,
                y: hits.row as u16
            }),
            None,
            "a click on a label-less edge opened something"
        );
    }
    assert!(!a.is_open(Surface::Subagents) && !a.is_open(Surface::Jobs));
}

/// A truncated edge keeps only the labels it actually drew: the edge truncates from the right, so a
/// narrow terminal loses the jobs target and keeps the subagents one. The record is read off rano's
/// drawn line, not rebuilt from the counts - a target for a cut label is a click nobody can land.
#[test]
fn a_narrow_edge_keeps_only_the_labels_it_drew() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "watched spawn".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.apply(ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: "s".into(),
        jobs: vec![letibot_sessionlog::protocol::JobEntry {
            id: "j1".into(),
            command: "cargo build".into(),
            // Nobody named it: these tests are about the row the pane drew before slugs.
            slug: String::new(),
            child: String::new(),
            how: "asked".into(),
            state: "running".into(),
            running: true,
            never_ran: false,
            redirect: None,
            produced: 0,
            cgroup: String::new(),
            elapsed_ms: 10,
        }],
    });
    // 30 columns: no gutter, and an edge too narrow for both facts - the drawn line cuts
    // the jobs fact and keeps the subagents one.
    let screen = a.screen(30, 24);
    let hits = a
        .box_top_hits
        .expect("a narrow terminal still draws the edge");
    let row = screen
        .get(hits.row)
        .expect("the recorded edge row is in the frame");
    assert!(row.contains("1 subagent running"), "edge row: {row:?}");
    assert!(
        hits.subagents.is_some(),
        "the label the frame drew whole has no target"
    );
    assert!(
        hits.jobs.is_none(),
        "a target exists for a label the edge truncated away"
    );
}

/// A click while the pane is open runs the chord's act there too: the chord TOGGLES, and the click
/// is its spelling, not a one-way open. The arm sits after the pane handlers in the dispatch, so the
/// panes that do claim clicks keep them; the subagents pane claims none.
#[test]
fn a_click_on_the_label_of_an_open_pane_toggles_it_closed() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    assert!(a.is_open(Surface::Subagents));
    // The pane covers the conversation, not the composer: the edge and its label are
    // still drawn, and still recorded.
    let screen = a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the pane leaves the composer its edge");
    let (col, w) = hits
        .subagents
        .expect("the count is still true, so still drawn");
    assert!(screen.get(hits.row).unwrap().contains("1 subagent running"));
    a.key(Key::Click {
        x: (col + w / 2) as u16,
        y: hits.row as u16,
    });
    assert!(
        !a.is_open(Surface::Subagents),
        "the click ran the chord's toggle, not just its open"
    );
}

/// The help names the keys this head has, as they behave: a click on an edit row opens the diff
/// popup rather than rano, the wheel scrolls whatever is in front rather than the transcript, and
/// the pane chords are named.
#[test]
fn the_help_names_every_pane_chord_and_what_a_click_and_the_wheel_do() {
    let cfg = plain_cfg(200);
    let help = crate::ui::panes::help::help_lines(&cfg, 200, &Default::default()).join("\n");
    for needle in [
        "ctrl-g",
        "ctrl-q",
        "ctrl-o",
        "/queue",
        "/jobs",
        "/todos",
        "/subagents",
    ] {
        assert!(
            help.contains(needle),
            "help never mentions {needle}:\n{help}"
        );
    }
    assert!(help.contains("diff popup"), "{help}");
    assert!(
        !help.contains("wheel    scroll the transcript;")
            && !help.contains("scroll the transcript; shift+drag"),
        "the wheel's row still says it scrolls the transcript:\n{help}"
    );
}

/// The bar names the keys of the surface in front: the subagent output over the tree, a slash
/// listing and the ctrl-v window each have a mode of their own. With the output open over the
/// subagents pane, the bar must not say Enter opens a subagent while Enter re-reads the output.
#[test]
fn the_bar_names_the_keys_of_the_output_listing_and_window_in_front() {
    let mut a = app();
    a.push_surface(Surface::Subagents);
    a.sub_out = Some(SubOut {
        session_id: "sub-1".into(),
        lines: vec!["out".into()],
        degraded: false,
        scroll: 0,
        spill: None,
        dropped: 0,
    });
    a.push_surface(Surface::SubOut);
    let bar = a.hint_bar(200);
    assert!(!bar.contains("opens a subagent"), "{bar}");
    assert!(bar.contains("enter reads it again"), "{bar}");

    let mut a = app();
    a.slash_out = Some(("/notes".into(), vec!["a note".into()]));
    a.push_surface(Surface::Listing);
    let bar = a.hint_bar(200);
    assert!(bar.contains("↑↓ pgup/pgdn scroll"), "{bar}");
    assert!(!bar.contains("ctrl-s sessions"), "{bar}");

    let mut a = app();
    a.payload_sel = Some("r.0".into());
    let bar = a.hint_bar(200);
    assert!(bar.contains("page the result"), "{bar}");
    assert!(!bar.contains("ctrl-s sessions"), "{bar}");
}
