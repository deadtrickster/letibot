//! The operator's own `!` run while it is in flight: the head stays the operator's, the line's
//! row says `running` with a clock, and ctrl-o moves the run to the background. Measured
//! 2026-12-03: `! sudo <a two-minute test>` held the head for the whole two minutes - no key,
//! no scroll, no ctrl-o - while its row said `queued`.

use super::*;

/// A head that has typed a `!` line and has a clock: the echo is `queued`, as it is until the
/// daemon says the run started.
fn typed_bang(line: &str) -> App {
    let mut a = app();
    a.clock(T0);
    typed(&mut a, line);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::OperatorShell { line: line.into() }),
        "the line is sent as typed, bang included"
    );
    a
}

const T0: u64 = 1_000_000;

/// The daemon's word that the run started: the job and the command, bang off.
fn started(seq: u64, job: &str, command: &str) -> ServerFrame {
    ServerFrame::Event(env(
        seq,
        SessionEvent::OperatorShellStarted {
            job: job.into(),
            command: command.into(),
        },
    ))
}

/// The daemon's sentence for a run it cannot read - `sudo`'s, whose processes are root's.
fn unreadable(seq: u64, command: &str) -> ServerFrame {
    ServerFrame::Event(env(
        seq,
        SessionEvent::Warning {
            code: "operator_run_unreadable".into(),
            detail: format!(
                "`{command}` has been quiet for a beat and this daemon cannot tell whether it is \
                 waiting for a line: one of its processes belongs to another user, so `/proc` \
                 refuses for it. If it is waiting — the way in is `!send <line>`, which needs no \
                 card."
            ),
            compaction: None,
        },
    ))
}

/// Enough rows that the transcript scrolls in a 30-row screen.
fn forty_rows(a: &mut App) {
    for i in 0..40u64 {
        a.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "assistant"),
        )));
        a.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), &format!("row {i} says a thing")),
        )));
    }
}

/// The operator's report, replayed: a `sudo` run two minutes long, whose processes the daemon
/// cannot read. Every key is the operator's - the wheel scrolls, a typed line lands in the
/// composer - and nothing is left owning the keyboard.
#[test]
fn keys_and_scrolling_stay_the_operators_while_a_bang_run_is_in_flight() {
    let mut a = typed_bang("! sudo ~/bench/ramtest.sh");
    forty_rows(&mut a);
    a.screen(100, 30);
    a.apply(started(100, "j7", "sudo ~/bench/ramtest.sh"));
    // What the daemon says of a run it may not look at - and, from a daemon older than this
    // head, the card it used to raise for it.
    a.apply(unreadable(101, "sudo ~/bench/ramtest.sh"));
    a.apply(ServerFrame::Event(env(
        102,
        SessionEvent::PromptRequested {
            req_id: "prompt-s-9".into(),
            job: "j7".into(),
            command: "sudo ~/bench/ramtest.sh".into(),
            question: None,
            reading: letibot_sessionlog::PromptReading::Unreadable,
        },
    )));
    assert!(
        a.prompt.is_none(),
        "a card is up for the run, and it owns every key for as long as the run lasts"
    );

    // The wheel parks the view, and the banner says so.
    a.key(Key::WheelUp);
    assert!(!a.following(), "the wheel did not scroll: a card took it");
    let screen = a.screen(100, 30);
    assert!(
        screen.iter().any(|l| l.contains("holding your place")),
        "the parked banner is not up: {screen:#?}"
    );
    // And back to the stream.
    a.key(Key::Down);
    assert!(a.following(), "↓ did not return the reader to the stream");

    // A typed line is the operator's, in the composer, and not a card's field.
    typed(&mut a, "still mine");
    assert_eq!(
        a.input(),
        "still mine",
        "the keys went somewhere other than the composer"
    );
    a.clear_composer();

    // The row: the line as typed, `running`, and the clock since the daemon started it - rano's
    // duration, the one a call's card counts in.
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("running 0ms · ! sudo ~/bench/ramtest.sh"),
        "the run's row does not say it is running: {screen}"
    );
    assert!(
        !screen.contains("queued · !sudo"),
        "the row still says `queued` while the command runs: {screen}"
    );
    a.clock(T0 + 95_000);
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("running 1m35s · ! sudo ~/bench/ramtest.sh"),
        "the clock on the run's row: {screen}"
    );
    assert!(
        a.animating(),
        "a running row has a clock, so the head must keep drawing it"
    );
}

/// The password card is the one thing that may take the keyboard during a `! sudo`, and only
/// while it is up: the moment the password is sent, the keys are the operator's again - for the
/// two minutes the command then runs.
#[test]
fn the_password_card_takes_the_keys_only_while_it_is_up() {
    let mut a = typed_bang("! sudo ~/bench/ramtest.sh");
    forty_rows(&mut a);
    a.screen(100, 30);
    a.apply(started(100, "j7", "sudo ~/bench/ramtest.sh"));
    a.apply(ServerFrame::Event(env(
        101,
        SessionEvent::SecretRequested {
            req_id: "secret-s-1".into(),
            prompt: "[sudo] password for dead: ".into(),
            command: "sudo ~/bench/ramtest.sh".into(),
            deadline: T0 + 120_000,
            for_what: String::new(),
            key: None,
            keep_ms: None,
            host: String::new(),
            waiting: 1,
        },
    )));
    // While it is up, the password field owns the keys: a typed character is the password.
    typed(&mut a, "not-a-word");
    assert!(a.input().is_empty(), "the password went into the composer");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Secret {
            req_id: "secret-s-1".into(),
            secret: Some("not-a-word".into()),
            keep_ms: None,
        })
    );
    a.apply(ServerFrame::Event(env(
        102,
        SessionEvent::SecretSettled {
            req_id: "secret-s-1".into(),
            given: true,
            by: "dead".into(),
        },
    )));

    // The command now runs for as long as it runs, and the head is the operator's.
    a.apply(unreadable(103, "sudo ~/bench/ramtest.sh"));
    a.key(Key::WheelUp);
    assert!(
        !a.following(),
        "the wheel did not scroll after the password"
    );
    a.key(Key::Down);
    typed(&mut a, "mine again");
    assert_eq!(a.input(), "mine again", "a card still owns the keys");
    a.clear_composer();
    assert_eq!(
        a.key(Key::CtrlO),
        Some(Action::Promote),
        "ctrl-o must reach the run once the password card is down"
    );
}

/// The row: `queued` until the daemon says the run started, then `running` with the seconds on
/// the head's own clock, and gone when the line's rows land.
#[test]
fn a_bang_line_goes_queued_then_running_with_a_clock_and_stands_down_on_its_rows() {
    let mut a = typed_bang("!sleep 30");
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("queued · !sleep 30"),
        "before the daemon says so, the line is an echo like any other: {screen}"
    );
    assert!(!a.animating(), "a queued echo has no clock to tick");

    a.apply(started(1, "j7", "sleep 30"));
    assert!(
        a.pending_prompts.is_empty(),
        "the echo left the queue when the run started: {:?}",
        a.pending_prompts
    );
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("running 0ms · !sleep 30"),
        "the row says the command is running: {screen}"
    );
    assert!(
        !screen.contains("queued"),
        "and no longer `queued`: {screen}"
    );
    assert!(a.animating(), "the row's clock keeps the head drawing");

    a.clock(T0 + 12_000);
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("running 12.0s · !sleep 30"),
        "the row counts the seconds since the daemon started it: {screen}"
    );

    // The settle: the line's `User` row and its result, and the running row is gone.
    bang_rows(&mut a, 2, "i1", "!sleep 30", "slept");
    assert!(
        a.operator_run.is_none(),
        "the rows landed and the run stood down"
    );
    let screen = a.screen(100, 30).join("\n");
    assert!(
        !screen.contains("running"),
        "the running row outlived its rows: {screen}"
    );
    assert!(
        screen.contains("!sleep 30"),
        "the line is still a row: {screen}"
    );
}

/// Ctrl+O on a `!` run is ctrl+O on any long command: the frame goes out, and the daemon's own
/// wait loop moves it. Before the run is known to have started there is nothing to move.
#[test]
fn ctrl_o_moves_a_running_bang_line_to_the_background() {
    let mut a = typed_bang("!sleep 30");
    assert_eq!(
        a.key(Key::CtrlO),
        None,
        "nothing has started: the line is only queued"
    );
    a.apply(started(1, "j7", "sleep 30"));
    assert_eq!(
        a.key(Key::CtrlO),
        Some(Action::Promote),
        "the run is in flight and ctrl-o must reach it"
    );
    assert_eq!(
        a.notice.as_deref(),
        Some("moving the running command to the background"),
        "the operator asked in the notice register: {:?}",
        a.notice
    );

    // And through the whole of a `sudo` run, which is the report's case.
    a.apply(unreadable(2, "sleep 30"));
    assert_eq!(a.key(Key::CtrlO), Some(Action::Promote));
}

/// A run the daemon cannot read may be waiting on a line, and no card says so: a bare line is
/// held for the model rather than sent under the command, and `!send` is the way in.
#[test]
fn a_bare_line_is_held_while_the_run_may_be_waiting_and_send_line_answers_it() {
    let mut a = typed_bang("! sudo apt install mc");
    a.apply(started(1, "j9", "sudo apt install mc"));
    // Readable so far: a prompt goes to the model, as it always did.
    typed(&mut a, "y");
    assert_eq!(a.key(Key::Enter), Some(Action::Prompt("y".into())));

    a.apply(unreadable(2, "sudo apt install mc"));
    typed(&mut a, "y");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "the `y` was sent to the model while `apt` may be waiting for it"
    );
    assert_eq!(a.input(), "y", "the words are held in the composer");
    // The first prompt's echo is still pending its row; the held one added none.
    assert_eq!(a.pending_prompts, vec!["y".to_string()], "and not queued");
    assert!(
        a.notice.as_deref().is_some_and(|n| n.contains("!send")),
        "the sentence names the way in: {:?}",
        a.notice
    );
    a.clear_composer();
    // The way in itself: a `!send` line reaches the run.
    typed(&mut a, "!send y");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::SendLine { line: "y".into() })
    );
}

/// The daemon's sentence for a run it cannot read, from this daemon or an older one: said where
/// the person is looking, never raised as a card.
#[test]
fn an_unreadable_run_is_a_sentence_on_both_of_its_wire_shapes_and_never_a_card() {
    let mut a = typed_bang("! sudo apt install mc");
    a.apply(started(1, "j9", "sudo apt install mc"));
    a.apply(unreadable(2, "sudo apt install mc"));
    assert!(a.prompt.is_none(), "the warning raised a card");
    assert!(a.operator_run.as_ref().is_some_and(|r| r.unreadable));

    // The card an older daemon raises for the same fact: still no card, still the keys.
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::PromptRequested {
            req_id: "prompt-s-9".into(),
            job: "j9".into(),
            command: "sudo apt install mc".into(),
            question: None,
            reading: letibot_sessionlog::PromptReading::Unreadable,
        },
    )));
    assert!(
        a.prompt.is_none(),
        "a card raised on no reading was kept as one"
    );
    typed(&mut a, "x");
    assert_eq!(a.input(), "x", "a card took the keys");

    // And a card raised ON a reading is the card it always was: the program is asking.
    a.clear_composer();
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::PromptRequested {
            req_id: "prompt-s-10".into(),
            job: "j9".into(),
            command: "sudo apt install mc".into(),
            question: Some("Do you want to continue? [Y/n]".into()),
            reading: letibot_sessionlog::PromptReading::Blocked,
        },
    )));
    let screen = a.screen(100, 30).join("\n");
    assert!(screen.contains("your command is asking"), "{screen}");
    typed(&mut a, "y");
    assert!(
        a.input().is_empty(),
        "a real question owns the keys, as before"
    );
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::PromptAnswer {
            req_id: "prompt-s-10".into(),
            line: "y".into(),
        })
    );
}

/// A running line is not a queued one: alt-↑ does not recall it, since the hub cannot withdraw
/// a command that is already running. And a `!` line another head typed is that head's to draw.
#[test]
fn a_running_line_is_not_recalled_by_alt_up_and_another_heads_line_is_left_alone() {
    let mut a = typed_bang("!sleep 30");
    a.apply(started(1, "j7", "sleep 30"));
    a.key(Key::AltUp);
    assert!(
        a.editor.text().is_empty(),
        "alt-↑ recalled a line whose command is already running: {:?}",
        a.editor.text()
    );

    // A line this head never typed: another head's echo, and that head draws it.
    a.apply(started(2, "j8", "sleep 40"));
    assert_eq!(
        a.operator_run.as_ref().map(|r| r.job.as_str()),
        Some("j7"),
        "another head's run replaced this head's"
    );
}

/// The clock reads zero as no clock: a head that has not been told the time draws the word
/// alone rather than an elapsed it never measured.
#[test]
fn a_running_row_with_no_clock_says_running_and_no_elapsed() {
    let mut a = typed_bang("!sleep 30");
    a.apply(started(1, "j7", "sleep 30"));
    // The head is still on the clock it typed on; a row whose start was never stamped is the
    // replay's case, drawn the way a call's card is.
    a.operator_run.as_mut().expect("the run").started_at = 0;
    let screen = a.screen(100, 30).join("\n");
    assert!(
        screen.contains("running · !sleep 30"),
        "the word alone, with no elapsed it cannot know: {screen}"
    );
}
