//! The terminal pane.

use super::*;

/// `!term <command>` is the pane, and nothing else stops being what it was. The verb is a whole
/// word: `!terminal x` and `!terms x` are ordinary `!` lines. And `!term mc` is the case the `!`
/// refusal must not take - a plain run's pty is a capture, so a screen program waits forever.
#[test]
fn a_term_line_opens_the_pane_and_an_ordinary_bang_line_is_still_a_shell_command() {
    let mut a = app();
    assert_eq!(
        pane(&mut a, b"mc"),
        Action::TermOpen {
            line: "!term mc".into()
        }
    );
    assert!(a.pane_open());

    for line in ["!terminal x", "!terms x", "!term-x", "! ls ."] {
        let mut b = app();
        typed(&mut b, line);
        assert_eq!(
            b.key(Key::Enter),
            Some(Action::OperatorShell { line: line.into() }),
            "`{line}` is not the verb and is still the operator's shell line"
        );
        assert!(!b.pane_open(), "`{line}` opened a pane");
    }

    // The verb with nothing after it ATTACHES, and it is not a request for `$SHELL` either: it is
    // the pane this session already has. The head opens the rectangle and sends the bare line; the
    // daemon answers with what is running and with the screen it kept.
    let mut c = app();
    typed(&mut c, "!term");
    assert_eq!(
        c.key(Key::Enter),
        Some(Action::TermOpen {
            line: "!term".into()
        }),
        "a bare `!term` is an attach, and the line goes over as typed"
    );
    assert!(
        c.pane_open(),
        "the rectangle is up before the daemon answers"
    );
    assert_eq!(c.input(), "", "the line left the composer — it was sent");
}

/// The pane takes the conversation's rectangle and gives it back, exactly: it is resized to the
/// rectangle it is given and returns that many rows (`letibot_ui::ansi::pane_rows`). Asserted
/// against the frame this head drew WITHOUT a pane, not a hand-written picture, which would rot.
#[test]
fn the_pane_keeps_the_header_the_composer_and_the_status_their_rows() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    shell_row(
        &mut a,
        3,
        "u2",
        "user",
        operator_row("what is in this tree?"),
    );

    let before = a.screen(80, 24);
    pane(&mut a, b"\x1b[2J\x1b[Hhello from mc\r\n");
    let during = a.screen(80, 24);
    // `size().0`, and not `rows()` - on this screen `rows()` hands back the cells of
    // every row (`Chunks<Cell>`), and the number the pane was given is the size. The
    // rectangle is what this test is about, so it is asked for by name.
    let room = a.term.as_ref().expect("a pane").screen.size().0;

    assert_eq!(
        during.len(),
        before.len(),
        "the frame is the terminal's height, pane or no pane"
    );
    assert_eq!(during[0], before[0], "the header keeps its row");
    assert_eq!(
        &during[1 + room..],
        &before[1 + room..],
        "the composer and the status keep their rows"
    );
    assert!(
        during.iter().any(|r| r.contains("hello from mc")),
        "the program is drawn in the rectangle: {during:?}"
    );
    assert!(!before.iter().any(|r| r.contains("hello from mc")));
    assert!(room >= 1, "the pane got a rectangle");
}

/// The pane's rows are exactly `room`, at every size - the property `vt-one` is
/// preserving, asserted from the head's side rather than from the screen's.
#[test]
fn the_pane_draws_exactly_the_rows_it_is_given() {
    for h in [8usize, 24, 40] {
        let mut a = app();
        a.session_id = "s".into();
        shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
        pane(&mut a, b"\x1b[2Jone\r\ntwo\r\n");
        let frame = a.screen(80, h);
        assert_eq!(frame.len(), h, "a {h}-row terminal is a {h}-row frame");
        let room = a.term.as_ref().unwrap().screen.size().0;
        assert_eq!(
            a.term.as_ref().unwrap().screen.size().1,
            80 - 2 * App::gutter(80),
            "the pane is the conversation's own width, gutter excluded"
        );
        assert!(
            room <= h,
            "the pane cannot be taller than the frame: {room} of {h}"
        );
    }
}

/// Keys are forwarded as bytes, and the way out is not one of them: decoding `ESC O A` into
/// `Key::Up` would send `ESC [ A`, a different string. `ctrl-\` is found in the stream first, so the
/// program never receives it, and the act is a DETACH - the pane is kept for `!term` to come back to.
#[test]
fn the_panes_keys_go_down_verbatim_and_ctrl_backslash_detaches() {
    let mut a = app();
    pane(&mut a, b"mc");

    let keys = vec![0x1b, b'O', b'A', 0x03, b'x', 0xe2];
    assert_eq!(
        a.pane_keys(&keys),
        vec![Action::TermInput {
            pane: 1,
            bytes: keys.clone()
        }],
        "the bytes, and not a key this head understood"
    );

    assert_eq!(
        a.pane_keys(b"hi\x1cz"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"hi".to_vec()
        }],
        "the bytes before the way out are the last the program gets, the key itself is never \
             one of them, and NOTHING ELSE is sent — no frame of any kind ends anything"
    );
    assert!(
        !a.pane_open(),
        "the rectangle comes back: the pane is hidden"
    );
    assert!(
        a.term.is_some(),
        "and the pane is KEPT — the program is still running, which is what `!term` attaches \
             back to"
    );
    assert_eq!(a.input(), "", "the composer saw none of it");
    // The disclosure is the chrome line, and it is drawn while it is true - see
    // [`App::detach`] for why the sentence is not a notice as well: a notice cannot be taken
    // back, and this one would have outlived the pane.
    let frame = a.screen(80, 24);
    assert!(
        frame.iter().any(|r| r.contains("a pane is running")
            && r.contains("!term mc")
            && r.contains("`!term close` ends it")),
        "the screen says the program is still running, and names both ways on: {frame:?}"
    );
    assert!(
        a.notes.is_empty(),
        "a detach files no row: it ends nothing, so there is no ending to disclose"
    );

    // A detached pane forwards nothing, the other half of it not being on the screen: the keys are
    // the composer's again, and a byte written into a pane nobody is drawing would be a keystroke
    // the operator aimed at the composer.
    assert!(
        a.pane_keys(b"more").is_empty(),
        "a detached pane takes no keys"
    );

    // The control that makes the interception mean something: with no pane, the same bytes
    // are the composer's and `0x1c` is a way out of nothing.
    let mut b = app();
    assert!(!b.pane_open());
    assert!(b.pane_keys(&keys).is_empty());
    assert!(b.pane_keys(b"\x1c").is_empty());
}

/// A pane's program is never sent the operator's mouse: the head turns on SGR mouse reporting for
/// its own clicks and wheel, so a notch over `!term bash` typed `ESC[<64;30;12M` at the prompt. The
/// reports are stripped, and the keys around them still go down byte for byte.
#[test]
fn the_pane_is_never_sent_the_operators_mouse() {
    let mut a = app();
    pane(&mut a, b"bash");
    // A wheel notch alone sends nothing at all.
    assert!(a.pane_keys(b"\x1b[<64;30;12M").is_empty());
    // A drag and a release around typed keys: the keys survive, in order.
    let mut read = b"l".to_vec();
    read.extend_from_slice(b"\x1b[<32;4;5M\x1b[<0;4;5m");
    read.extend_from_slice(b"s\x1b[M !!\r");
    assert_eq!(
        a.pane_keys(&read),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"ls\r".to_vec()
        }]
    );
    // An ordinary escape sequence is not a report and goes down as it came. An unfinished `ESC [ <`
    // at the end of a read is HELD, since that is the start of a report cut in half far more often
    // than anything else, and goes down as it was the moment the next read shows it was not one.
    assert_eq!(
        a.pane_keys(b"\x1b[A\x1b[<"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[A".to_vec()
        }],
        "an arrow, and the start of a report held for the next read"
    );
    assert_eq!(
        a.pane_keys(b"q"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[<q".to_vec()
        }],
        "not a report after all, so it goes down as the bytes it was"
    );
}

/// The head asks the outer terminal for its focus reports (`?1004`), so `ESC [ I` and `ESC [ O`
/// land on the raw stream of every read. A pane's program that never asked for them must not
/// receive them as typed input: `bash` at a prompt would show `^[[I` where the cursor was.
#[test]
fn a_pane_that_never_asked_for_focus_events_is_sent_no_focus_report() {
    let mut a = app();
    pane(&mut a, b"bash");
    for report in [b"\x1b[I".as_slice(), b"\x1b[O"] {
        assert!(
            a.pane_keys(report).is_empty(),
            "a program that never set ?1004 was sent {} as input",
            String::from_utf8_lossy(report)
        );
    }
    // A report between typed keys: the keys survive, the report does not.
    assert_eq!(
        a.pane_keys(b"l\x1b[Os\r"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"ls\r".to_vec()
        }]
    );
    // `ESC O A` is the application-mode up arrow, which `ESC O` also begins, and goes down as it
    // came; `ESC [ 2 I` is a tab with a parameter, which is not a report either.
    for not_a_report in [b"\x1bOA".as_slice(), b"\x1b[2I"] {
        assert_eq!(
            a.pane_keys(not_a_report),
            vec![Action::TermInput {
                pane: 1,
                bytes: not_a_report.to_vec()
            }],
            "{} is not a focus report and is the program's",
            String::from_utf8_lossy(not_a_report)
        );
    }
    // A read that ended inside `ESC [` is held for the next one, and the completion is still one
    // report: the halves are never typed at the program, and the whole of it is dropped.
    assert!(a.pane_keys(b"\x1b[").is_empty());
    assert!(
        a.pane_keys(b"O").is_empty(),
        "the held `ESC [` and this `O` are one report, and not the program's"
    );
}

/// A program that asked for focus events — `vim`'s autocommands, a `tmux` running in the pane —
/// gets exactly the bytes the outer terminal sent, and stops getting them the moment it turns the
/// mode back off.
#[test]
fn a_pane_that_asked_for_focus_events_is_sent_them() {
    let mut a = app();
    pane(&mut a, b"\x1b[?1004h$ ");
    for report in [b"\x1b[I".as_slice(), b"\x1b[O"] {
        assert_eq!(
            a.pane_keys(report),
            vec![Action::TermInput {
                pane: 1,
                bytes: report.to_vec()
            }],
            "the program asked for these, so they go down as they came"
        );
    }
    // Between typed keys, and the keys around it are untouched.
    assert_eq!(
        a.pane_keys(b"l\x1b[Is\r"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"l\x1b[Is\r".to_vec()
        }]
    );
    // A report the read cut in half goes down whole once the next read completes it.
    assert!(a.pane_keys(b"\x1b[").is_empty(), "half a report is held");
    assert_eq!(
        a.pane_keys(b"I"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[I".to_vec()
        }],
        "the halves are one report, sent whole"
    );
    // It gave them back: the next report is the head's news about its window again.
    a.apply(ServerFrame::TermOutput {
        pane: 1,
        bytes: b"\x1b[?1004l".to_vec(),
    });
    assert!(
        a.pane_keys(b"\x1b[I").is_empty(),
        "?1004 off means the report is not the program's"
    );
    // The mode is this pane's own: a second head's pane is a different program's screen.
    let mut b = app();
    pane(&mut b, b"mc");
    assert!(b.pane_keys(b"\x1b[O").is_empty());
}

/// The head asks the outer terminal for its surface reports (mode 2033: Ghostty's occlusion,
/// kitty's), so `ESC [ ? 999 ; 1 n` and `; 2 n` land on the raw stream of every read. A pane's
/// program that never asked for them must not receive them as typed input: at a `bash` prompt
/// they would draw as text where the cursor was, exactly as a focus report does.
#[test]
fn a_pane_that_never_asked_for_surface_reports_is_sent_none() {
    let mut a = app();
    pane(&mut a, b"bash");
    for report in [b"\x1b[?999;1n".as_slice(), b"\x1b[?999;2n"] {
        assert!(
            a.pane_keys(report).is_empty(),
            "a program that never set ?2033 was sent {} as input",
            String::from_utf8_lossy(report)
        );
    }
    // A report between typed keys: the keys survive, the report does not.
    assert_eq!(
        a.pane_keys(b"l\x1b[?999;2ns\r"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"ls\r".to_vec()
        }]
    );
    // A report the read cut in half is held for the next one and then dropped whole. Half of it
    // typed at a prompt is `^[[?999;`, and the rest would follow as the report's own bytes.
    assert!(
        a.pane_keys(b"\x1b[?999;").is_empty(),
        "half a report is held"
    );
    assert!(
        a.pane_keys(b"1n").is_empty(),
        "the held `ESC [ ? 999 ;` and this completion are one report, and not the program's"
    );
    // Not every private status report is a surface report. The `?998 n` a program asks the
    // terminal with, the mode-2031 theme report and a report with a value nobody sends are
    // bytes this head claims nothing about, and they go down as they came.
    for not_a_report in [b"\x1b[?998n".as_slice(), b"\x1b[?997;1n", b"\x1b[?999;3n"] {
        assert_eq!(
            a.pane_keys(not_a_report),
            vec![Action::TermInput {
                pane: 1,
                bytes: not_a_report.to_vec()
            }],
            "{} is not a surface report and is the program's",
            String::from_utf8_lossy(not_a_report)
        );
    }
}

/// A program that asked for surface reports — a nested head, a terminal-multiplexer running in
/// the pane — gets exactly the bytes the outer terminal sent, and stops getting them the moment it
/// turns the mode back off. The head has read the same report as news about its own window either
/// way (`App::terminal_reports`): whose the bytes are is a separate question.
#[test]
fn a_pane_that_asked_for_surface_reports_is_sent_them() {
    let mut a = app();
    pane(&mut a, b"\x1b[?2033h$ ");
    for report in [b"\x1b[?999;1n".as_slice(), b"\x1b[?999;2n"] {
        assert_eq!(
            a.pane_keys(report),
            vec![Action::TermInput {
                pane: 1,
                bytes: report.to_vec()
            }],
            "the program asked for these, so they go down as they came"
        );
    }
    // Between typed keys, and the keys around it are untouched.
    assert_eq!(
        a.pane_keys(b"l\x1b[?999;2ns\r"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"l\x1b[?999;2ns\r".to_vec()
        }]
    );
    // A report the read cut in half goes down whole once the next read completes it.
    assert!(
        a.pane_keys(b"\x1b[?999").is_empty(),
        "half a report is held"
    );
    assert_eq!(
        a.pane_keys(b";1n"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[?999;1n".to_vec()
        }],
        "the halves are one report, sent whole"
    );
    // It gave them back: the next report is the head's news about its window again.
    a.apply(ServerFrame::TermOutput {
        pane: 1,
        bytes: b"\x1b[?2033l".to_vec(),
    });
    assert!(
        a.pane_keys(b"\x1b[?999;1n").is_empty(),
        "?2033 off means the report is not the program's"
    );
    // Two modes and not one: a program that asked for focus events has not thereby asked for
    // surface ones, and each is this pane's own screen's state.
    let mut b = app();
    pane(&mut b, b"\x1b[?1004h mc");
    assert!(
        b.pane_keys(b"\x1b[?999;2n").is_empty(),
        "?1004 does not buy a program ?2033"
    );
    assert_eq!(
        b.pane_keys(b"\x1b[I"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[I".to_vec()
        }],
        "and the focus report it did ask for still goes down"
    );
}

/// Leaving gives the conversation back, and the ending stays as a row: the drawing is gone from
/// the rectangle, the transcript is back, and the ending is a row carrying the line and the daemon's
/// own sentence ([`Note::Pane`]). A detach files no row; a program's own exit is the `×`.
#[test]
fn ending_the_pane_gives_the_conversation_back_and_the_ending_stays_as_a_row() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    shell_row(
        &mut a,
        3,
        "u2",
        "user",
        operator_row("what is in this tree?"),
    );
    let before = a.screen(80, 24);

    pane(&mut a, b"\x1b[2J\x1b[Hmc's screen\r\n");
    assert_ne!(
        a.screen(80, 24),
        before,
        "the pane really did replace the conversation"
    );

    // The operator ends it deliberately: `!term close` is typed at the composer (which a
    // drawn pane owns, so this is the DETACHED case - the head has the pane and the card
    // names it), then confirmed with the one key that means yes.
    a.detach();
    typed(&mut a, "!term close");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "the verb asks; it does not end anything on its own"
    );
    assert!(a.term_ask.is_some(), "the confirmation is up");
    assert_eq!(
        a.key(Key::Char('y')),
        Some(Action::TermClose { pane: 1 }),
        "and `y` is the yes"
    );

    a.apply(ServerFrame::TermEnded {
        pane: Some(1),
        reason: "you closed the terminal".into(),
    });
    assert!(!a.pane_open(), "the pane is over");
    assert!(
        a.notice.is_none(),
        "an ending is not a notice: it is a row that is still there a minute later, and \
             the notice is what used to carry it and fade: {:?}",
        a.notice
    );
    let after = a.screen(80, 24);
    // The program's own drawing is gone from the rectangle, and the only copy of it is the ending's
    // own quote of its last rows. Asserted that way rather than as *the text is nowhere*, because
    // the row deliberately carries what the program printed, and the rectangle is the conversation's.
    let heading = after
        .iter()
        .position(|r| r.contains("!term mc"))
        .expect("the ending is a row");
    assert!(
        after[heading].contains("you closed the terminal"),
        "the ending row carries the daemon's own sentence: {after:?}"
    );
    assert_eq!(
        after[heading + 1].trim(),
        "mc's screen",
        "and the program's last rows are quoted under it, indented — not drawn as the \
             rectangle they filled a moment ago: {after:?}"
    );
    assert_eq!(
        after.iter().filter(|r| r.contains("mc's screen")).count(),
        1,
        "one copy of what the program printed, and it is the ending's: {after:?}"
    );
    assert!(
        after.iter().any(|r| r.contains("! ls -la")),
        "and the transcript is back: {after:?}"
    );
}

/// `!term close` asks before it ends anything, and only a deliberate yes ends it: the verb raises a
/// card and sends nothing. Enter is deliberately not the yes - it is the prompt card's key - so Esc
/// and every other key cancel, and a detach never asks because it ends nothing.
#[test]
fn a_term_close_asks_first_and_only_a_deliberate_yes_ends_anything() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    let _ = a.screen(80, 24);
    pane(&mut a, b"nano's screen\r\n");
    // The operator leaves first - a detach, and it raises no card at all.
    a.pane_keys(b"\x1c");
    assert!(!a.pane_open());
    assert!(
        a.term_ask.is_none(),
        "a detach ends nothing, so it asks nothing"
    );

    typed(&mut a, "!term close");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "the verb itself sends nothing: it is the ASK"
    );
    let ask = a.term_ask.as_ref().expect("the confirmation is up");
    assert_eq!(
        ask.line, "!term mc",
        "the card names the program in the operator's own spelling"
    );
    let card = a.screen(80, 24);
    assert!(
        card.iter()
            .any(|r| r.contains("end the pane") && r.contains("!term mc")),
        "and it says what it is about to end: {card:?}"
    );
    assert!(
        card.iter().any(|r| r.contains("y ends it")),
        "both keys, and which one is the default: {card:?}"
    );

    // Every key that is not a deliberate yes cancels, Enter included - and the program
    // is still running afterwards.
    for k in [Key::Enter, Key::Esc, Key::Char('n'), Key::Up] {
        let mut b = app();
        b.session_id = "s".into();
        let _ = b.screen(80, 24);
        pane(&mut b, b"mc");
        // Detached first, because that is the only state `!term close` is reachable from:
        // a drawn pane owns the keyboard.
        b.pane_keys(b"\x1c");
        typed(&mut b, "!term close");
        assert_eq!(
            b.key(Key::Enter),
            None,
            "the verb itself sends nothing: it is the ASK"
        );
        assert!(b.term_ask.is_some(), "the confirmation is up");
        assert_eq!(
            b.key(k.clone()),
            None,
            "`{k:?}` must not end a program: the safe default is the cancel"
        );
        assert!(b.term_ask.is_none(), "and the card is down");
        assert!(
            b.term.is_some(),
            "`{k:?}`: the pane is still here — nothing was ended"
        );
    }

    // And the yes: the frame leaves, and the pane's keys stop while the kill is in flight.
    assert_eq!(a.key(Key::Char('Y')), Some(Action::TermClose { pane: 1 }));
    assert!(a.term_ask.is_none());
    assert!(
        a.pane_keys(b"x").is_empty(),
        "an ending is on its way: a byte written into a pty whose program is being \
             signalled is a byte nobody will read"
    );
}

/// A close the head cannot answer from what it holds is ASKED FOR, not guessed: a session with no
/// pane (a sentence, nothing sent) and a pane the daemon says runs in a head that does not hold it
/// (a card naming what the daemon was handed). *Not asked yet* is a hold, not *no pane*.
#[test]
fn a_close_the_head_cannot_answer_is_asked_for_and_not_guessed() {
    // No pane at all: the daemon said so.
    let mut a = app();
    a.session_id = "s".into();
    a.apply(ServerFrame::TermStatus { panes: vec![] });
    typed(&mut a, "!term close");
    assert_eq!(a.key(Key::Enter), None, "nothing is sent");
    assert!(a.term_ask.is_none(), "and no card: there is nothing to end");
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("no pane to end")),
        "the head says why rather than staying silent: {:?}",
        a.notice
    );

    // A pane the DAEMON holds and this head does not: the card names it.
    let mut b = app();
    b.session_id = "s".into();
    b.apply(ServerFrame::TermStatus {
        panes: vec![letibot_sessionlog::PaneBrief {
            pane: 1,
            command: "mc /etc".into(),
        }],
    });
    typed(&mut b, "!term close");
    assert_eq!(b.key(Key::Enter), None);
    assert_eq!(
        b.term_ask.as_ref().map(|a| a.line.as_str()),
        Some("!term mc /etc"),
        "the card names what the daemon says is running"
    );
    assert_eq!(b.key(Key::Char('y')), Some(Action::TermClose { pane: 1 }));

    // Not asked yet: the read goes out and the line is HELD, then the same decision runs
    // on the answer. A head that read this as *no pane* would refuse to end a program the
    // operator can see.
    let mut c = app();
    c.session_id = "s".into();
    assert_eq!(c.term_fact, PaneFact::Unasked, "nothing has answered yet");
    typed(&mut c, "!term close");
    assert_eq!(
        c.key(Key::Enter),
        Some(Action::TermStatus),
        "the head asks rather than guessing"
    );
    assert!(c.close_pending, "and it holds the line");
    c.apply(ServerFrame::TermStatus {
        panes: vec![letibot_sessionlog::PaneBrief {
            pane: 1,
            command: "nano notes.txt".into(),
        }],
    });
    assert!(!c.close_pending, "the answer runs the decision");
    assert_eq!(
        c.term_ask.as_ref().map(|a| a.line.as_str()),
        Some("!term nano notes.txt"),
        "and the card is the one the answer implies"
    );
}

/// The pane's existence is drawn from the status read, and it is not a row: a head not drawing a
/// pane the daemon says is running draws one line above the composer naming the program and both
/// verbs, and files nothing; when the answer becomes `None` the line goes with it.
#[test]
fn the_pane_line_is_drawn_from_the_status_read_and_is_not_a_row() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    let _ = a.screen(80, 24);
    assert!(
        !a.screen(80, 24)
            .iter()
            .any(|r| r.contains("a pane is running")),
        "nothing is drawn before the daemon has said anything"
    );

    a.apply(ServerFrame::TermStatus {
        panes: vec![letibot_sessionlog::PaneBrief {
            pane: 1,
            command: "mc /etc".into(),
        }],
    });
    let frame = a.screen(80, 24);
    assert!(
        frame.iter().any(|r| r.contains("a pane is running")
            && r.contains("!term mc /etc")
            && r.contains("!term close")),
        "the line names what is running and both verbs: {frame:?}"
    );
    assert!(
        a.notes.is_empty(),
        "and it is NOT a row: a detach is not an event, so there is no ending to file"
    );

    // The daemon says there is nothing running any more: the line stops being true and goes.
    a.apply(ServerFrame::TermStatus { panes: vec![] });
    assert!(
        !a.screen(80, 24)
            .iter()
            .any(|r| r.contains("a pane is running")),
        "a fact that is no longer true is no longer drawn"
    );
}

/// A program that ends on its own is the same frame as a refusal to start, and the sentence is the
/// whole of the difference.
#[test]
fn a_pane_that_ends_on_its_own_closes_the_same_way_a_refusal_does() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    pane(&mut a, b"bye\r\n");
    a.apply(ServerFrame::TermEnded {
        pane: Some(1),
        reason: "the program exited with 3".into(),
    });
    assert!(!a.pane_open());
    assert!(
        a.screen(80, 24)
            .iter()
            .any(|r| r.contains("the program exited with 3")),
        "the ending is a row, and the reason the daemon gave is on it: {:?}",
        a.screen(80, 24)
    );

    // And a `TermEnded` for a pane this head never opened - a second head attached to the
    // same session, which the frames are fanned out to - is dropped rather than said: it is
    // not this head's pane and it has no rectangle to restore.
    let mut b = app();
    b.session_id = "s".into();
    b.apply(ServerFrame::TermEnded {
        pane: Some(1),
        reason: "the program exited with 0".into(),
    });
    assert!(b.notice.is_none(), "{:?}", b.notice);
    // The same for the bytes: a pane nobody opened is not opened by them.
    b.apply(ServerFrame::TermOutput {
        pane: 1,
        bytes: b"nobody's screen".to_vec(),
    });
    assert!(!b.pane_open());
}

/// The sessions pane's tree, as a picture - an instrument, not an assertion. The fixtures cannot
/// reach two things an instrument is for: a GRANDCHILD, and a three-digit row number.
///
/// ```text
/// cargo test -p letibot-tui --lib -- --ignored --nocapture show_the_sessions_pane_tree
/// ```
#[test]
#[ignore]
fn show_the_sessions_pane_tree() {
    let mut grand = brief("s-grand", "the grandchild", false);
    grand.parent_session_id = Some("s-child-a".into());
    let mut child_a = brief("s-child-a", "the first child", true);
    child_a.parent_session_id = Some("s-root".into());
    let mut child_b = brief("s-child-b", "the second child", false);
    child_b.parent_session_id = Some("s-root".into());
    let mut far = brief("s-other-sub", "somebody else's child", false);
    far.parent_session_id = Some("s-other".into());
    // A hundred roots, so the numbering reaches three digits. `grand` is in this list: an instrument
    // that forgot it drew two frames that looked like pane defects and were the fixture lying -
    // which is the argument for printing rather than asserting, since an assertion would match.
    let mut family = vec![
        brief("s-root", "this conversation", false),
        child_a,
        grand,
        child_b,
        brief("s-other", "another conversation", false),
        far,
    ];
    for i in 0..100 {
        family.push(brief(&format!("s-filler-{i:03}"), "a conversation", false));
    }

    let mut a = app();
    a.apply(hello(
        "s-root",
        family.clone(),
        Hub::new("s-root").snapshot(),
    ));
    a.push_surface(Surface::Picker);
    // A ruler, because the question here is COLUMNS. *Does the pane render the tree*
    // is a question about which column a row's name starts in, and an eyeball on a frame
    // answers it wrongly at one column per level - which is what the first look did.
    let ruler: String = (0..96)
        .map(|i| char::from_digit((i % 10) as u32, 10).unwrap())
        .collect();
    let show = |label: &str, a: &App| {
        eprintln!("\n──── {label} ────");
        eprintln!("|{ruler}");
        for l in a.picker_lines(96) {
            eprintln!("|{l}");
        }
    };

    show(
        "collapsed — 104 roots, and this one has two children folded into it",
        &a,
    );
    a.set_row_fold("s-child-a", true);
    show("s-child-a expanded — the grandchild at depth 2", &a);
    a.set_row_fold("s-root", true);
    show(
        "the root expanded too — both children, then the grandchild",
        &a,
    );
    a.set_row_fold("s-child-a", false);
    a.set_row_fold("s-root", false);
    a.session_id = "s-grand".into();
    show(
        "standing IN the grandchild — the family view, not the daemon",
        &a,
    );
}

/// The newest agent is on top: the daemon's list is oldest first and the children this head watched
/// spawn were appended after it, so the child just started landed at the bottom of its group. Two
/// running children, because a mixed fixture would pass on the running-above-finished rule alone.
#[test]
fn the_newest_agent_is_at_the_top_of_the_pane() {
    let mut a = app();
    let mut older = brief("s-sub-old", "the older one", true);
    older.parent_session_id = Some("s".into());
    older.created_ms = 1_000;
    let mut newer = brief("s-sub-new", "the newer one", true);
    newer.parent_session_id = Some("s".into());
    newer.created_ms = 2_000;
    // The daemon's order, which is the order the pane must not keep: oldest first.
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true), older, newer],
        Hub::new("s").snapshot(),
    ));
    assert_eq!(
        a.subagents
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s-sub-new", "s-sub-old"],
        "the newest child is not first in the pane's list"
    );
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24);
    let at = |needle: &str| {
        screen
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} is not on the pane:\n{}", screen.join("\n")))
    };
    assert!(
        at("the newer one") < at("the older one"),
        "the pane drew the older agent above the newer one:\n{}",
        screen.join("\n")
    );

    // A row nobody can date sorts LAST, not first: `created_ms` is `0` for a replay and for
    // a brief from a daemon that does not stamp the row, and an undated row belongs at the
    // bottom rather than at the top pretending to be the newest thing in the pane.
    let mut b = app();
    let mut dated = brief("s-sub-dated", "the dated one", true);
    dated.parent_session_id = Some("s".into());
    dated.created_ms = 5;
    let mut undated = brief("s-sub-undated", "the undated one", true);
    undated.parent_session_id = Some("s".into());
    // `created_ms` stays `0`, which is the whole of this half.
    b.apply(hello(
        "s",
        vec![brief("s", "parent", true), undated, dated],
        Hub::new("s").snapshot(),
    ));
    assert_eq!(
        b.subagents
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s-sub-dated", "s-sub-undated"],
        "a row nobody can date sorted above one somebody can"
    );
}

/// A named fill draws the bar, an unnamed bulk announcement is said, and a live append does
/// neither: only a fill big enough is worth a cat (`MIN_FILLING`), the sentence is not gated by it
/// (a small batch that never lands is what it is for), and a live append is body-less by design.
#[test]
fn a_named_fill_draws_the_bar_and_an_unnamed_snapshot_is_said_but_a_live_append_is_not() {
    // --- the bar, from the daemon.
    let mut a = app();
    a.clock(0);
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Filling {
            what: "carrying the conversation onto the new prompt".into(),
            unit: "rows".into(),
            done: 0,
            total: 2_702,
        },
    )));
    // Wide enough for the whole one-line form: at 80 columns the long label keeps the bar
    // and gives up the counts (`ui::progress_row`).
    let carried = a.screen(120, 20).join("\n");
    assert!(
        carried.contains("Carrying the conversation") && carried.contains("/2702 rows"),
        "a named fill draws the bar: {carried}"
    );
    // A small one draws no bar - under `MIN_FILLING` - and still no sentence, because
    // the daemon did name it.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Filling {
            what: "importing an opencode conversation".into(),
            unit: "rows".into(),
            done: 0,
            total: 40,
        },
    )));
    let small = a.screen(120, 20).join("\n");
    assert!(
        !small.contains("/40 rows") && !small.contains("Rows arriving"),
        "a 40-row fill gets no bar and needs no sentence: {small}"
    );

    // --- the sentence, from an unnamed SNAPSHOT.
    let mut b = app();
    b.clock(1_000);
    b.apply(snapshot_hello("snap", 4));
    let waiting = b.screen(80, 20).join("\n");
    assert!(
        waiting.contains("Rows arriving") && waiting.contains("0/4 rows"),
        "a snapshot with no bodies is a bulk announcement and is said: {waiting}"
    );
    // Past the patience it stops claiming to be progress - and this is the sentence
    // that found the operator a real daemon-side hole, so it is not gated by the bar's
    // threshold either.
    b.clock(1_000 + BODY_PATIENCE + 1);
    let stalled = b.screen(80, 20).join("\n");
    assert!(
        stalled.contains("4 row(s) never filled"),
        "after the patience it says they are not coming: {stalled}"
    );
    // And it NAMES them. A count is the least useful form of this fact and the ids are
    // what make it checkable; the head held them all along and printed only the number.
    assert!(
        stalled.contains("snap.0, snap.1, snap.2"),
        "the ids must be on the line, sorted, so the claim can be checked: {stalled}"
    );
    // And ALL of them on `/status`, because the line is trimmed to the frame. An
    // 80-column line holds a count and about three names; a pane holds the rest, and the
    // operator asked for the names rather than the count.
    typed(&mut b, "/status");
    b.key(Key::Enter);
    // Tall on purpose: the pane is longer than a screen and scrolls, and the row this
    // asserts is near its end. A short screen would assert the frame's height rather than
    // the pane's content.
    let pane = b.screen(120, 200).join("\n");
    assert!(
        pane.contains("unfilled"),
        "`/status` must carry the pair `orphan` was missing: {pane}"
    );
    for i in 0..4 {
        assert!(
            pane.contains(&format!("snap.{i}")),
            "every announced row must be named in the pane, not just counted: {pane}"
        );
    }
    b.key(Key::Esc);
    // And it must not claim a cause it cannot see.
    assert!(
        !stalled.contains("did not send them"),
        "a head sees what arrived and cannot know whether the daemon withheld or the \
             content was lost: {stalled}"
    );
    // And a body landing takes its id off the count, so the line goes.
    for i in 0..4 {
        b.apply(ServerFrame::Event(env(
            100 + i as u64,
            testing::content(&format!("snap.{i}"), "a row"),
        )));
    }
    let filed = b.screen(80, 20).join("\n");
    assert!(
        !filed.contains("never filled") && !filed.contains("Rows arriving"),
        "the bulk announcement is complete, so the line goes: {filed}"
    );

    // The defect: the sentence counts rows the snapshot never announced. The trigger is the
    // SNAPSHOT's body-less ids ([`Bulk`]) and the number drawn is every body-less row the head
    // holds, so a live body-less row inflates a count the sentence blames the daemon for.
    let mut d = app();
    d.clock(1_000);
    d.apply(snapshot_hello("good", 3));
    for i in 0..3 {
        d.apply(ServerFrame::Event(env(
            100 + i as u64,
            testing::content(&format!("good.{i}"), "a row"),
        )));
    }
    // The snapshot is complete, so the trigger is gone.
    let clean = d.screen(80, 20).join("\n");
    assert!(
        !clean.contains("never filled") && !clean.contains("Rows arriving"),
        "premise: {clean}"
    );

    // Now one live row, body-less, and no body ever comes.
    d.apply(ServerFrame::Event(env(
        200,
        testing::appended("live.0", "assistant"),
    )));
    d.clock(1_000 + BODY_PATIENCE + 1);
    let after = d.screen(80, 20).join("\n");
    assert!(
        !after.contains("never filled"),
        "a live body-less row is the R2 window, and the daemon never announced it in a \
             snapshot — the sentence must not blame the daemon for it:\n{after}"
    );

    // --- and the mixed case, which is the one that reached the operator's screen: one
    // snapshot row that never landed AND one live row with no body. The sentence's count
    // must be the snapshot's, not the total, or it attributes the live row to the daemon.
    let mut e = app();
    e.clock(2_000);
    e.apply(snapshot_hello("mixed", 2));
    // One of the two lands.
    e.apply(ServerFrame::Event(env(
        300,
        testing::content("mixed.0", "a row"),
    )));
    // And a live row with no body joins it.
    e.apply(ServerFrame::Event(env(
        301,
        testing::appended("live.1", "assistant"),
    )));
    e.clock(2_000 + BODY_PATIENCE + 1);
    let mixed = e.screen(80, 20).join("\n");
    assert!(
        mixed.contains("1 row(s) never filled"),
        "the count must be the SNAPSHOT's unlanded rows (1), not every body-less row the \
             head holds (2) — the extra one was never announced:\n{mixed}"
    );

    // --- and a live append is not a bulk announcement at all, however long it sits.
    let mut c = app();
    c.clock(0);
    for i in 0..4 {
        c.apply(ServerFrame::Event(env(
            i + 1,
            testing::appended(&format!("s.{i}"), "user"),
        )));
    }
    let ordinary = c.screen(80, 20).join("\n");
    assert!(
        !ordinary.contains("Rows arriving"),
        "a live body-less row is the R2 window, not a carry: {ordinary}"
    );
    c.clock(BODY_PATIENCE + 1);
    let ordinary_late = c.screen(80, 20).join("\n");
    assert!(
        !ordinary_late.contains("never filled"),
        "and it never becomes a stall however long it sits: {ordinary_late}"
    );
}

/// A call the turn was cut short in the middle of does not leave the screen. The live pane's
/// assistant rows draw none of their own unsettled calls, so if the pane stands down with a call
/// still unanswered nobody draws it, and the operator sees a turn that asked for files and no sign.
#[test]
fn a_call_the_turn_was_interrupted_in_the_middle_of_still_says_it_asked() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.apply(ServerFrame::Event(env(
        2,
        testing::appended("t1.0", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::TranscriptContent {
            item_id: "t1.0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "call_0".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"TODO.md"}"#.into(),
                }],
                truncated: false,
            }),
        },
    )));
    // While it is running the pane owns it and the row says nothing.
    assert!(
        !a.screen(120, 24).join("\n").contains("no result"),
        "not while it is still running"
    );
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::TurnInterrupted {
            turn_id: "t1".into(),
            reason: "operator pressed esc twice".into(),
            partial_kept: true,
            park: None,
        },
    )));
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("→ Read TODO.md · no result"),
        "and once nothing is drawing it, the row does:\n{screen}"
    );
}

/// A pane's Enter belongs to the pane, even with words in the composer: a keystroke aimed at the
/// pane must not become "send what I was typing". The words are held, not eaten, which is what makes
/// this safe to do to a half-written line.
#[test]
fn a_panes_enter_is_the_panes_even_with_words_in_the_composer() {
    let mut a = App::new(plain_cfg(80));
    a.session_id = "s1".into();
    a.apply(jobs_frame(
        "s1",
        vec![daemon_job("j1", "cargo test --workspace", true)],
    ));
    a.push_surface(Surface::Jobs);
    a.set_composer("\\");
    let act = a.key(Key::Enter);
    assert!(
        !matches!(act, Some(Action::Prompt(_))),
        "Enter in the jobs pane sent the composer instead of opening the job: {act:?}"
    );
    assert_eq!(
        a.editor.text(),
        "\\",
        "and the line is held where it was — a pane that ate it would lose the words \
             the operator had typed"
    );
    // And the pane's own act happened, which is what makes this ownership rather than suppression:
    // Enter is not swallowed while a pane is up, it is the pane's. A blanket swallow would pass the
    // checks above and be worse - a key that does nothing where the operator asked for something.
    assert!(
        a.job_out.as_ref().is_some_and(|j| j.job == "j1"),
        "Enter opened the job's output, which is what the pane's Enter means"
    );

    // The other half: with no pane up, Enter is still the composer's, since a rule that stopped a
    // bare prompt from sending would be worse than the defect it fixed. A fresh head, because the
    // one above has the job-output view open - and a view owning Enter is the same rule working.
    let mut b = App::new(plain_cfg(80));
    b.session_id = "s1".into();
    b.set_composer("\\");
    assert!(
        matches!(b.key(Key::Enter), Some(Action::Prompt(t)) if t == "\\"),
        "with no pane open, Enter sends the line"
    );
}

/// The frame's text with this head's own escapes taken out, one row per line - what a person
/// reads off the pane.
fn pane_text(a: &mut App) -> String {
    a.screen(80, 12)
        .iter()
        .map(|r| seen(r))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A program that prints past the pane's rectangle can be read back, by wheel: the notch moves the
/// view [`WHEEL_ROWS`](crate::app::term_pane::WHEEL_ROWS) rows back and sends the program nothing,
/// and the first key the operator types is the program's and puts the live screen back.
#[test]
fn a_wheel_over_a_pane_reads_back_what_scrolled_off_it() {
    let mut a = app();
    let mut out = Vec::new();
    for i in 1..=60 {
        out.extend_from_slice(format!("line {i:02}\r\n").as_bytes());
    }
    // The pane is drawn at its own size before the program prints, as a real one is: a resize
    // keeps the top of the grid, and the program - not this test - would redraw on `SIGWINCH`.
    pane(&mut a, b"");
    pane_text(&mut a);
    a.apply(ServerFrame::TermOutput {
        pane: 1,
        bytes: out,
    });
    let live = pane_text(&mut a);
    assert!(live.contains("line 60"), "{live}");
    assert!(!live.contains("line 40"), "{live}");

    // Wheel up, many notches, inside the pane: nothing for the program.
    for _ in 0..7 {
        assert!(
            a.pane_keys(b"\x1b[<64;10;5M").is_empty(),
            "a wheel notch over a program that asked for no mouse sends it nothing"
        );
    }
    let back = pane_text(&mut a);
    assert!(
        back.contains("line 40") && !back.contains("line 60"),
        "twenty-one rows back, the page shows what scrolled off: {back}"
    );

    // Wheel down comes forward, and a key snaps to the live screen and goes to the program.
    assert_eq!(
        a.pane_keys(b"x"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"x".to_vec()
        }]
    );
    let again = pane_text(&mut a);
    assert!(again.contains("line 60"), "{again}");
}

/// A program that asked for the mouse is sent it, at its own coordinates and in its own encoding -
/// `mc`'s click-to-select, the named cost of stripping reports from everything else. A program on
/// the alternate screen that asked for nothing gets a wheel notch as cursor keys, as `less` scrolls.
#[test]
fn a_program_that_asked_for_the_mouse_is_sent_it_translated_to_the_pane() {
    let mut a = app();
    // `mc`'s own request: button tracking, SGR encoding, on the alternate screen.
    pane(&mut a, b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[2Jpanels");
    a.screen(80, 12);
    let (ox, oy) = a.term.as_ref().unwrap().origin;
    // A press at the terminal's column 10, row 5 - the pane's column 10-ox, row 5-oy.
    let press = format!("\x1b[<0;{};{}M", 10, 5);
    assert_eq!(
        a.pane_keys(press.as_bytes()),
        vec![Action::TermInput {
            pane: 1,
            bytes: format!("\x1b[<0;{};{}M", 10 - ox, 5 - oy).into_bytes()
        }],
        "the click, at the pane's own column and row"
    );
    // `?1000` is presses and releases: a drag is not what it asked for.
    assert!(a.pane_keys(b"\x1b[<32;11;5M").is_empty());
    // A click on the header row is not on the pane at all.
    if oy > 0 {
        assert!(a.pane_keys(b"\x1b[<0;10;1M").is_empty());
    }

    // `less` asked for nothing and is on the alternate screen: a notch is three cursor keys.
    let mut b = app();
    pane(&mut b, b"\x1b[?1049h\x1b[2J(END)");
    b.screen(80, 12);
    assert_eq!(
        b.pane_keys(b"\x1b[<65;10;5M"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[B\x1b[B\x1b[B".to_vec()
        }]
    );
}

/// A mouse report the read cut in half still never reaches the program as text: the first half is
/// held, the second completes it, and only then is it decided - here, dropped, because `bash` asked
/// for no mouse.
#[test]
fn a_mouse_report_split_across_two_reads_is_put_back_together() {
    let mut a = app();
    pane(&mut a, b"$ ");
    a.screen(80, 12);
    assert_eq!(
        a.pane_keys(b"l\x1b[<0;30"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"l".to_vec()
        }]
    );
    assert_eq!(
        a.pane_keys(b";5Ms"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"s".to_vec()
        }],
        "the second half finished a report and was not typed"
    );
    // And a held start that turns out not to be a report goes down as what it was.
    assert!(a.pane_keys(b"\x1b[").is_empty());
    assert_eq!(
        a.pane_keys(b"A"),
        vec![Action::TermInput {
            pane: 1,
            bytes: b"\x1b[A".to_vec()
        }]
    );
}

/// Several panes, one drawn, each named by its number. The daemon numbers each pane and fans every
/// pane's frames out to every head, and a head draws one: keys typed before the number arrives wait
/// for it, another pane's bytes do not paint this one, and `!term close 2` asks about pane 2 only.
#[test]
fn a_head_draws_one_of_several_panes_and_closes_the_one_it_names() {
    let mut a = app();
    let _ = a.screen(80, 24);
    typed(&mut a, "!term mc");
    a.key(Key::Enter).expect("the pane opens");
    // Typed before the daemon numbered the pane: held, not sent unaddressed.
    assert!(a.pane_keys(b"ab").is_empty(), "no number yet, nothing sent");
    a.apply(ServerFrame::TermAttached {
        pane: 3,
        command: "mc".into(),
        opened: true,
    });
    assert_eq!(
        a.take_actions(),
        vec![Action::TermInput {
            pane: 3,
            bytes: b"ab".to_vec()
        }],
        "the held keys go down under the number, in order"
    );
    assert_eq!(
        a.pane_keys(b"c"),
        vec![Action::TermInput {
            pane: 3,
            bytes: b"c".to_vec()
        }]
    );

    // Another pane of the same session: its bytes are not this pane's screen.
    a.apply(ServerFrame::TermAttached {
        pane: 2,
        command: "nano".into(),
        opened: true,
    });
    a.apply(ServerFrame::TermOutput {
        pane: 2,
        bytes: b"NANO-SCREEN".to_vec(),
    });
    a.apply(ServerFrame::TermOutput {
        pane: 3,
        bytes: b"MC-SCREEN".to_vec(),
    });
    let frame = a.screen(80, 24).join("\n");
    assert!(
        frame.contains("MC-SCREEN") && !frame.contains("NANO-SCREEN"),
        "{frame}"
    );

    // Leave, and close with no number: the pane this head holds is the one meant, and with two
    // running the card says which by number. Cancelled - anything but `y` is.
    a.pane_keys(b"\x1c");
    typed(&mut a, "!term close");
    a.key(Key::Enter);
    let ask = a.term_ask.clone().expect("a card for the held pane");
    assert_eq!(ask.pane, 3);
    assert!(ask.line.starts_with("pane 3, !term mc"), "{}", ask.line);
    assert_eq!(a.key(Key::Esc), None);

    // A number picks the other one.
    typed(&mut a, "!term close 2");
    a.key(Key::Enter);
    let ask = a.term_ask.clone().expect("a card for pane 2");
    assert_eq!(ask.pane, 2);
    assert!(ask.line.contains("nano"), "{}", ask.line);
    assert_eq!(a.key(Key::Char('y')), Some(Action::TermClose { pane: 2 }));
    assert!(
        !a.term.as_ref().unwrap().closing,
        "ending pane 2 is not ending the pane this head holds"
    );

    // Pane 2's ending files no row here: it was never this head's to draw.
    a.apply(ServerFrame::TermEnded {
        pane: Some(2),
        reason: "you closed the terminal".into(),
    });
    assert!(a.holds_pane(), "this head's own pane is untouched");
    assert_eq!(
        a.term_fact,
        PaneFact::Running(vec![letibot_sessionlog::PaneBrief {
            pane: 3,
            command: "mc".into()
        }])
    );
}
