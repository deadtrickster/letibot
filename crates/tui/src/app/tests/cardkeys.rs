//! Keys, cards and popups agree: each case a key sequence that must not send an answer, a `/reseat`
//! or a quit the operator did not choose, pinned so it cannot come back.

use super::*;
use letibot_sessionlog::question::QuestionAnswer;

fn ask(a: &mut App, seq: u64, e: SessionEvent) {
    a.apply(ServerFrame::Event(env(seq, e)));
}

fn answer(req_id: &str, option_id: &str) -> Option<Action> {
    Some(Action::Answer {
        req_id: req_id.into(),
        option_id: option_id.into(),
        pattern: None,
        note: None,
    })
}

// ─────────────────────── the highlight follows the front card ───────────────────────

/// ↓ to deny, a second permission arrives behind the card on screen, Enter still denies.
#[test]
fn a_decision_arriving_behind_the_card_does_not_move_its_highlight() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert_eq!(a.key(Key::Down), None);
    ask(&mut a, 2, testing::requested("r2", "rm -rf"));
    assert_eq!(a.open[0].req_id, "r1", "the new card queues behind");
    assert_eq!(a.key(Key::Enter), answer("r1", "deny"));
}

/// Card A answered on its second row; card B comes up at its first, not A's.
#[test]
fn the_next_card_up_starts_at_its_own_top() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    ask(&mut a, 2, testing::requested("r2", "rm -rf"));
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), answer("r1", "deny"));
    ask(&mut a, 3, testing::answered("r1", "deny"));
    assert_eq!(a.open[0].req_id, "r2");
    assert_eq!(a.key(Key::Enter), answer("r2", "allow"));
}

/// A click marks a row of the card the FRAME drew, and of no other: a key earlier in the same
/// read can have answered that card and put another in the slot, and the row the frame
/// recorded then names a row the operator never saw.
#[test]
fn a_click_aimed_at_a_decision_marks_no_row_of_the_card_that_took_the_slot() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let frame = a.screen(100, 30);
    let y = frame
        .iter()
        .position(|l| l.contains("2  Deny"))
        .expect("the second rung is drawn") as u16;
    ask(&mut a, 2, testing::answered("r1", "deny"));
    ask(&mut a, 3, testing::requested("r2", "rm -rf"));
    assert_eq!(a.open[0].req_id, "r2");
    assert_eq!(a.key(Key::Click { x: 6, y }), None);
    assert_eq!(a.sel, 0, "a row index from r1's card marked a row of r2's");
}

// ───────────────── a question over typed words does not take them ─────────────────

/// A question that arrives while a prompt is half typed leaves the words where they are: the card
/// answers nothing until `tab` gives it the keys, Enter then answers its marked row, and the line is
/// still in the composer afterwards.
#[test]
fn a_question_arriving_over_typed_words_leaves_them_where_they_are() {
    let mut a = app();
    typed(&mut a, "check the logs first");
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    assert_eq!(a.input(), "check the logs first", "the card took the line");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("your line is yours"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.key(Key::Tab), None);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::choosing(0),
        }),
        "Enter answers the marked row, not the operator's prompt"
    );
    ask(&mut a, 2, testing::answered("q1", "main"));
    assert!(a.open.is_empty());
    assert_eq!(a.input(), "check the logs first", "the line never left");
}

/// Esc the question away, start typing, alt-a to reread it, Enter: the question is answered with
/// its marked row and the typed line survives - it was never the card's. Esc with the card's keys
/// is first the way back down to the prompt; the second one puts it away.
#[test]
fn a_question_brought_back_over_typed_words_holds_them() {
    let mut a = app();
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    assert_eq!(
        a.key(Key::Esc),
        None,
        "the card has the keys: esc is back to the prompt"
    );
    assert_eq!(a.open.len(), 1, "still up");
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.open.is_empty(), "put away");
    typed(&mut a, "check the logs first");
    a.key(Key::AltA);
    assert_eq!(a.open[0].req_id, "q1", "it came back");
    assert_eq!(
        a.input(),
        "check the logs first",
        "the line is the operator's and was never held"
    );
    assert!(a.card_focus, "alt-a opens the card with the keys");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::choosing(0),
        })
    );
    assert_eq!(a.input(), "check the logs first", "and the line survived");
    // Put away again instead: the words typed in its box still come back.
    let mut b = app();
    ask(
        &mut b,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    b.key(Key::Esc);
    b.key(Key::Esc);
    typed(&mut b, "my prompt");
    b.key(Key::AltA);
    assert_eq!(
        b.input(),
        "my prompt",
        "the held line is the operator's, never the card's"
    );
    b.key(Key::Down);
    b.key(Key::Down);
    typed(&mut b, "rel");
    assert_eq!(b.card_field.text(), "rel", "the card's own box");
    b.key(Key::Esc);
    assert_eq!(
        b.input(),
        "my prompt",
        "esc back to the prompt leaves the composer alone"
    );
    b.key(Key::Esc);
    b.key(Key::AltA);
    assert_eq!(
        b.card_field.text(),
        "rel",
        "the card's own draft comes back with it"
    );
    assert_eq!(b.input(), "my prompt");
}

// ──────────────── a row number marks a permission's row ────────────────

/// On a permission a row number marks the row it names - the numbers are drawn and the bar says
/// so - and only Enter answers. A question's rows carry no number: its digits are its answer.
#[test]
fn a_digit_on_a_permission_marks_its_numbered_row_and_enter_answers() {
    let mut b = app();
    ask(&mut b, 1, testing::requested("r1", "rm"));
    let card = b.decision_lines(&b.open[0].clone(), 80).join("\n");
    assert!(
        card.contains("▸ 1  Allow once") && card.contains("2  Deny"),
        "{card}"
    );
    assert!(b.hint_bar(200).contains("a row number marks"));
    assert_eq!(b.key(Key::Char('2')), None, "a digit answers nothing");
    assert_eq!(b.sel, 1, "it moved the mark");
    assert_eq!(b.key(Key::Enter), answer("r1", "deny"));
}

/// A line typed before a permission card is the operator's: the card leaves it where it is and
/// answers nothing until `tab` gives it the keys, and then it answers with no note - the line is
/// not the card's to spend. The reason a deny carries is typed in the card's own box, and a line
/// typed at a card that HAS the keys is a prompt on its way.
#[test]
fn a_permission_leaves_an_earlier_line_alone_and_takes_its_reason_from_the_box() {
    let mut b = app();
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    typed(&mut b, "the next prompt");
    ask(&mut b, 1, testing::requested("r1", "rm"));
    assert_eq!(
        b.input(),
        "the next prompt",
        "the line is still the operator's"
    );
    assert!(!b.card_focus, "a card over a draft has no keys");
    assert_eq!(b.key(Key::Tab), None, "tab hands the card the keyboard");
    assert_eq!(b.key(Key::Down), None, "the arrow marks a row");
    assert_eq!(
        b.key(Key::Enter),
        answer("r1", "deny"),
        "no note from a line typed before"
    );
    ask(&mut b, 2, testing::answered("r1", "deny"));
    assert_eq!(b.input(), "the next prompt", "the line never moved");

    let mut c = app();
    c.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    ask(&mut c, 1, testing::requested("r2", "rm"));
    c.key(Key::Down);
    typed(&mut c, "not in prod");
    assert_eq!(
        c.input(),
        "not in prod",
        "words typed at a row are the prompt's, and take the keys there"
    );
    assert!(!c.card_focus);
    assert_eq!(
        c.key(Key::Enter),
        Some(Action::Prompt("not in prod".into())),
        "never the card's note"
    );
    assert_eq!(c.open.len(), 1, "and the card is still waiting");

    let mut d = app();
    ask(&mut d, 1, testing::requested("r2", "rm"));
    d.key(Key::Down);
    d.key(Key::Down);
    typed(&mut d, "not in prod");
    assert_eq!(d.input(), "", "the box took them, not the composer");
    assert_eq!(
        d.key(Key::Enter),
        Some(Action::Answer {
            req_id: "r2".into(),
            option_id: "deny".into(),
            pattern: None,
            note: Some("not in prod".into()),
        }),
        "words typed in the box are its note"
    );
}

/// A question with no choices has no ladder to walk; its reply box is the answer, and an empty
/// choice is not a blank row.
#[test]
fn a_question_without_choices_offers_no_arrows_and_an_empty_choice_is_named() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    ask(
        &mut a,
        1,
        testing::asked("q1", "what is it called?", &[], ""),
    );
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(!card.contains("↑↓"), "{card}");
    assert!(card.contains("reply to this card…"), "{card}");
    assert!(!a.hint_bar(200).contains("↑↓"), "{}", a.hint_bar(200));
    assert!(
        !a.card_focus,
        "no rows to mark: the composer keeps the keys"
    );
    typed(&mut a, "an old prompt");
    a.key(Key::CtrlC);
    assert_eq!(a.key(Key::Up), None, "↑ goes into the card, not to history");
    assert!(a.card_focus && a.card_in_field, "straight into its box");
    assert_eq!(a.input(), "", "↑ did not recall history into the box");
    assert_eq!(a.key(Key::Enter), None, "an empty box sends nothing");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("type your reply")
    );

    let mut b = app();
    ask(&mut b, 1, testing::asked("q1", "suffix?", &["", "-v2"], ""));
    let card = b.decision_lines(&b.open[0].clone(), 80).join("\n");
    assert!(card.contains("▸ (an empty answer)"), "{card}");
    assert!(!card.contains("1  (an empty answer)"), "no number: {card}");
}

// ───────────────────── the prompt card has a way back ─────────────────────

/// Esc puts the prompt card away; a resident line says the command waits, and alt-a brings the
/// card back.
#[test]
fn the_prompt_card_put_away_has_a_resident_line_and_alt_a_brings_it_back() {
    let mut a = app();
    ask(
        &mut a,
        1,
        SessionEvent::PromptRequested {
            req_id: "p1".into(),
            job: "j1".into(),
            command: "sudo apt install mc".into(),
            question: Some("Continue? [Y/n]".into()),
            reading: letibot_sessionlog::PromptReading::Blocked,
        },
    );
    a.key(Key::Esc);
    assert!(a.prompt_away);
    let line = a.waiting_line(200).join("");
    assert!(
        line.contains("YOUR COMMAND IS WAITING") && line.contains("alt-a"),
        "{line}"
    );
    a.key(Key::AltA);
    assert!(!a.prompt_away, "alt-a brought the card back");
    assert!(a.waiting_line(200).is_empty());
    typed(&mut a, "y");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::PromptAnswer {
            req_id: "p1".into(),
            line: "y".into()
        })
    );
}

// ─────────────── the quit card and what it can be answered by ───────────────

/// Ctrl-c twice over a permission card opens the head's own leave card — the one that
/// offers `leave this head` or `leave and stop the daemon` — and the permission keeps waiting at
/// the daemon. Esc on the card goes back to it; a decision arriving over an open card closes it.
#[test]
fn the_quit_card_stands_over_a_decision_and_a_new_one_closes_it() {
    let mut a = app();
    a.clock(1_000);
    ask(&mut a, 1, testing::requested("r1", "rm"));
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card, "the head's own card opens over the decision");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("a decision is up")
    );
    assert_eq!(a.open[0].req_id, "r1", "the decision keeps waiting");
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("leave this head"), "{screen}");
    assert!(screen.contains("leave and stop the daemon"), "{screen}");
    assert!(
        !screen.contains("Allow once"),
        "the decision is not the card drawn: {screen}"
    );
    let bar = a.hint_bar(200);
    assert!(
        bar.contains("esc stays") && !bar.contains("ctrl+c again to exit"),
        "the bar is the card's: {bar}"
    );
    // Esc on the card is "staying": the decision card is back in front, still waiting.
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.quit_card && !a.quit);
    let screen = a.screen(100, 24).join("\n");
    assert!(
        screen.contains("Allow once"),
        "the decision is drawn again: {screen}"
    );
    assert_eq!(a.open[0].req_id, "r1");

    let mut b = app();
    b.clock(1_000);
    b.key(Key::CtrlC);
    b.key(Key::CtrlC);
    assert!(b.quit_card);
    ask(&mut b, 1, testing::requested("r1", "rm"));
    assert!(!b.quit_card, "the decision closed it");
    assert_eq!(b.key(Key::Char('1')), None, "1 marks the decision's row");
    assert!(!b.quit);
}

/// Ctrl-c twice over a board row's question card opens the head's own card; Enter on its
/// marked row leaves the head, and the decision stays open at the daemon.
#[test]
fn ctrl_c_twice_opens_the_quit_card_over_a_waiting_rows_question_card() {
    let mut a = app();
    a.clock(1_000);
    waiting_board(&mut a);
    a.key(Key::AltA);
    assert_eq!(a.open[0].summary, "postgres or sqlite?");
    assert_eq!(a.key(Key::CtrlC), None, "the first press arms");
    let bar = a.hint_bar(200);
    assert!(bar.contains("ctrl+c again to exit"), "{bar}");
    assert_eq!(
        a.key(Key::CtrlC),
        None,
        "the second press opens the head's card"
    );
    assert!(a.quit_card, "the head's own card is up");
    assert_eq!(
        a.open[0].summary, "postgres or sqlite?",
        "the decision keeps waiting under the card"
    );
    assert!(!a.should_quit(), "nothing has left yet");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Quit),
        "enter takes the marked leave row"
    );
    assert!(a.should_quit());
}

/// The question card with its reply box answers the same way: Ctrl-C twice opens the head's card,
/// whose second row stops the daemon while the question keeps waiting.
#[test]
fn ctrl_c_twice_opens_the_quit_card_over_a_question_card_with_its_reply_box() {
    let mut a = app();
    a.clock(1_000);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(card.contains("reply to this card…"), "{card}");
    assert_eq!(a.key(Key::CtrlC), None, "the first press arms");
    let bar = a.hint_bar(200);
    assert!(bar.contains("ctrl+c again to exit"), "{bar}");
    assert_eq!(
        a.key(Key::CtrlC),
        None,
        "the second press opens the head's card"
    );
    assert!(a.quit_card);
    assert_eq!(a.open[0].req_id, "q1", "the question keeps waiting");
    assert!(!a.should_quit());
    assert_eq!(
        a.key(Key::Char('2')),
        None,
        "the digit marks the card's second row"
    );
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::StopDaemon),
        "stop/restart is the head's own choice"
    );
}

/// A permission card is the same: the pair opens the head's card, and its second row stops the
/// daemon while the permission keeps waiting.
#[test]
fn ctrl_c_twice_opens_the_quit_card_over_a_permission_card() {
    let mut a = app();
    a.clock(1_000);
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert_eq!(a.key(Key::CtrlC), None, "the first press arms");
    let bar = a.hint_bar(200);
    assert!(bar.contains("ctrl+c again to exit"), "{bar}");
    assert_eq!(
        a.key(Key::CtrlC),
        None,
        "the second press opens the head's card"
    );
    assert!(a.quit_card, "the head's own card is up");
    assert_eq!(a.open[0].req_id, "r1", "the permission keeps waiting");
    assert_eq!(a.key(Key::Char('2')), None, "2 marks the stop row");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::StopDaemon),
        "the stop/restart choice works"
    );
}

/// A card that claims Ctrl-C itself cancels on that key, so the bar does not keep the
/// composer's "ctrl+c again to exit" promise over it.
#[test]
fn a_ctrl_c_hint_is_not_drawn_over_a_card_that_claims_ctrl_c() {
    let mut a = app();
    a.clock(1_000);
    assert_eq!(a.key(Key::CtrlC), None);
    assert!(a.hint_bar(200).contains("ctrl+c again to exit"));
    a.session_id = "s".into();
    a.open_todo_card();
    let bar = a.hint_bar(200);
    assert!(!bar.contains("again to exit"), "{bar}");
    assert_eq!(a.key(Key::CtrlC), None);
    assert!(a.todo_draft.is_none(), "ctrl-c cancelled the draft card");
    assert!(!a.should_quit());

    let mut b = app();
    b.clock(1_000);
    b.key(Key::CtrlC);
    b.pick = Some(Pick::Mode);
    let bar = b.hint_bar(200);
    assert!(!bar.contains("again to exit"), "{bar}");
    b.key(Key::CtrlC);
    assert!(b.pick.is_none(), "ctrl-c closed the setting card");
    assert!(!b.should_quit());

    let mut c = app();
    c.clock(1_000);
    c.key(Key::CtrlC);
    notice_popup(&mut c);
    let bar = c.hint_bar(200);
    assert!(!bar.contains("again to exit"), "{bar}");
    c.key(Key::CtrlC);
    assert!(c.diff_popup.is_none(), "ctrl-c closed the popup");
    assert!(!c.should_quit());
}

/// Words typed after the quit card opened are not lost on an Enter that quits.
#[test]
fn the_quit_cards_enter_keeps_the_empty_composer_guard() {
    let mut a = app();
    a.clock(1_000);
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card);
    typed(&mut a, "wait");
    assert_eq!(a.key(Key::Enter), None);
    assert!(a.quit_card && !a.quit, "still up, nothing quit");
    assert_eq!(a.input(), "wait");
}

/// A digit on a numbered card marks the row; the answer is the deliberate Enter. One rule for every
/// numbered card: a digit typed as the first character of a line must not leave the head, and the bar
/// under the card promises `1/2 or arrows then enter`.
#[test]
fn a_digit_on_the_quit_card_marks_the_row_and_stops_nothing() {
    let mut a = app();
    a.clock(1_000);
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card);
    assert_eq!(a.key(Key::Char('2')), None, "a move, not an answer");
    assert_eq!(a.quit_sel, 1, "the stop row is marked");
    assert!(!a.quit && a.quit_card, "nothing left, the card is still up");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::StopDaemon),
        "and Enter answers it"
    );

    // The line being typed when the card opened is not an answer either: the first digit marks,
    // the rest is the operator's, and Enter refuses while the composer holds words.
    let mut b = app();
    b.clock(1_000);
    b.key(Key::CtrlC);
    b.key(Key::CtrlC);
    assert_eq!(b.key(Key::Char('2')), None, "the first digit is the mark");
    typed(&mut b, " minutes");
    assert_eq!(b.key(Key::Enter), None, "words in the composer");
    assert!(!b.quit && b.quit_card, "still up, nothing quit");
}

// ──────────── one order for the slot, the keys and the bar ────────────

/// The todo card is open and a permission arrives: the todo card stays drawn and keeps its keys,
/// the permission's ladder does not move under it, and the bar is the todo card's.
#[test]
fn a_draft_card_in_front_of_a_decision_is_drawn_keyed_and_barred_as_one() {
    let mut a = app();
    a.session_id = "s".into();
    a.open_todo_card();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let screen = a.screen(120, 30).join("\n");
    assert!(
        !screen.contains("Allow once"),
        "the decision waits behind: {screen}"
    );
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("waiting behind this card"),
        "{:?}",
        a.notice
    );
    let bar = a.hint_bar(200);
    assert!(bar.contains("enter adds it"), "{bar}");
    assert_eq!(a.key(Key::Down), None);
    assert_eq!(a.sel, 0, "↓ did not move a ladder nobody sees");
    a.key(Key::Esc);
    assert!(a.todo_draft.is_none(), "Esc was the todo card's");
    assert_eq!(a.open.len(), 1, "and not the decision's");
    assert!(a.screen(120, 30).join("\n").contains("Allow once"));
}

/// The setting picker opened while a decision is up: the decision is drawn and keyed, so the bar
/// is the decision's, not the picker's.
#[test]
fn the_bar_names_the_decision_over_a_picker() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    a.pick = Some(Pick::Mode);
    let bar = a.hint_bar(200);
    assert!(bar.contains("a row number marks"), "{bar}");
}

/// Cards that own every key have a bar of their own, without the conversation's chords.
#[test]
fn a_card_that_owns_the_keyboard_has_its_own_bar() {
    let mut a = app();
    a.mode_confirm = Some("allow-all".into());
    let bar = a.hint_bar(200);
    assert!(bar.contains("esc puts it away"), "{bar}");
    assert!(bar.contains("n refuses"), "{bar}");
    assert!(!bar.contains("ctrl-t"), "{bar}");
    let mut b = app();
    ask(
        &mut b,
        1,
        SessionEvent::SecretRequested {
            req_id: "s1".into(),
            prompt: "password".into(),
            command: "sudo ls".into(),
            deadline: 0,
            for_what: String::new(),
            key: None,
            keep_ms: None,
            host: String::new(),
            waiting: 1,
        },
    );
    let bar = b.hint_bar(200);
    assert!(bar.contains("type the password"), "{bar}");
    assert!(bar.contains("esc refuses"), "{bar}");
    assert!(!bar.contains("ctrl-s"), "{bar}");
}

/// Esc puts a card away and sends nothing, on the cards whose program keeps waiting: the refusal
/// is an explicit key's (n on the allow-all card), and the card says which. A card put away is
/// not gone - the daemon's request keeps waiting, and alt-a brings it back. The password field is
/// the exception: there is nothing to come back to once the ask is refused, so esc answers it.
#[test]
fn esc_puts_a_card_away_and_the_explicit_key_refuses() {
    let mut a = app();
    a.apply(mode_settings(
        "writes allowed",
        &["writes allowed", "allow-all"],
    ));
    a.session_id = "s-1".into();
    a.apply(ServerFrame::ModeConfirm {
        session_id: "s-1".into(),
        req_id: "h2:req-1".into(),
        name: "allow-all".into(),
        asked_by: "mcp".into(),
    });
    assert_eq!(a.key(Key::Esc), None, "esc sent something");
    assert!(a.mode_confirm.is_none(), "the card is still up");
    assert_eq!(
        a.mode_away.as_ref().map(|m| m.req_id.as_str()),
        Some("h2:req-1"),
        "the request was not kept for alt-a"
    );
    // And the card comes back armed, and settles when answered.
    a.key(Key::AltA);
    assert!(
        a.mode_confirm.is_some(),
        "alt-a did not bring the card back"
    );
    a.now_ms += crate::app::keys::MODE_ARM_MS + 1;
    assert_eq!(
        a.key(Key::Char('n')),
        Some(Action::ModeConsent {
            req_id: "h2:req-1".into(),
            yes: false
        })
    );

    // The password card: esc refuses it, on ctrl-c's frame, and the card is gone with the refusal -
    // never put away with nothing sent, which leaves the ask open and the composer masked.
    let mut b = app();
    ask(
        &mut b,
        1,
        SessionEvent::SecretRequested {
            req_id: "secret-s".into(),
            prompt: "[sudo] password for dead: ".into(),
            command: "sudo ls".into(),
            deadline: 1_000_000,
            for_what: String::new(),
            key: None,
            keep_ms: None,
            host: String::new(),
            waiting: 1,
        },
    );
    assert_eq!(
        b.key(Key::Esc),
        Some(Action::Secret {
            req_id: "secret-s".into(),
            secret: None,
            keep_ms: None,
        }),
        "esc refuses the ask"
    );
    let gone = b.screen(100, 20).join("\n");
    assert!(!gone.contains("sudo wants a password"), "{gone}");
    assert!(b.secret.is_none(), "the card came down with the refusal");
    assert!(b.secret_buf.is_empty(), "half a password was kept");
    // ctrl-c is the same refusal, unchanged, on a fresh ask.
    ask(
        &mut b,
        2,
        SessionEvent::SecretRequested {
            req_id: "secret-s2".into(),
            prompt: "[sudo] password for dead: ".into(),
            command: "sudo ls".into(),
            deadline: 1_000_000,
            for_what: String::new(),
            key: None,
            keep_ms: None,
            host: String::new(),
            waiting: 1,
        },
    );
    assert_eq!(
        b.key(Key::CtrlC),
        Some(Action::Secret {
            req_id: "secret-s2".into(),
            secret: None,
            keep_ms: None,
        })
    );
}

// ──────────────────── a setup card's cancel says so ────────────────────

/// Every card that SETS something says what it did not do when it is cancelled. A setup card that
/// vanishes in silence reads as an act: the operator cannot tell a cancelled setting from one that
/// was applied, which is the whole reason the sentence exists.
#[test]
fn each_setup_card_names_what_its_cancel_did_not_do() {
    // The values card: `/verbosity` then esc.
    let mut a = app();
    typed(&mut a, "/verbosity");
    a.key(Key::Enter);
    assert!(a.pick.is_some(), "the values card opened");
    a.key(Key::Esc);
    assert!(a.pick.is_none());
    assert_eq!(
        a.notice.as_deref(),
        Some("cancelled — the verbosity did not change"),
        "a values card closed in silence"
    );

    // The model card: esc at the top level closes it (the query and the open provider are one step
    // each and say nothing, since the card stays up).
    let mut b = app();
    b.session_id = "s1".into();
    b.command("models");
    assert_eq!(
        b.pick,
        Some(crate::app::Pick::Model),
        "the model card opened"
    );
    b.key(Key::Esc);
    assert!(b.pick.is_none(), "the card is closed");
    assert_eq!(
        b.notice.as_deref(),
        Some("cancelled — the model did not change"),
        "a model card closed in silence"
    );

    // The draft card: `/todo` bare opens it, esc drops the draft.
    let mut c = app();
    c.session_id = "s".into();
    typed(&mut c, "/todo");
    c.key(Key::Enter);
    assert!(c.todo_draft.is_some(), "the draft card opened");
    c.key(Key::Esc);
    assert!(c.todo_draft.is_none());
    assert_eq!(
        c.notice.as_deref(),
        Some("cancelled — no todo row was added"),
        "a draft card closed in silence"
    );
}

// ──────────────────── the panes' bars ────────────────────

fn waiting_board(a: &mut App) {
    use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoNeed, TodoStatus};
    a.session_id = "s".into();
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s".into(),
        todos: vec![TodoEntry {
            content: "pick the db".into(),
            status: TodoStatus::Pending,
            by: TodoBy::Model,
            when: None,
            needs: vec![TodoNeed::Operator {
                question: "postgres or sqlite?".into(),
                options: vec!["postgres".into(), "sqlite".into()],
            }],
            priority: None,
            raised_by: None,
        }],
    });
}

/// Enter on a row waiting on you opens its question; the bar says so instead of "reads it whole".
#[test]
fn the_todos_bar_says_enter_answers_a_waiting_rows_question() {
    let mut a = app();
    waiting_board(&mut a);
    a.key(Key::CtrlT);
    // Walk to the waiting row, wherever the pane puts it.
    for _ in 0..8 {
        if a.hint_bar(300).contains("answers its question") {
            break;
        }
        a.key(Key::Down);
    }
    let bar = a.hint_bar(300);
    assert!(bar.contains("enter answers its question"), "{bar}");
    a.key(Key::Enter);
    assert_eq!(a.open[0].summary, "postgres or sqlite?");
    let pane = a.screen(160, 40).join("\n");
    assert!(!pane.contains("or alt-a, answers it"), "{pane}");
}

/// ↑↓ scroll /help instead of recalling history into the composer.
#[test]
fn the_arrows_scroll_a_reading_surface() {
    let a = app();
    for s in [Surface::Help, Surface::Stats] {
        let b = a.binding_for(s, &Key::Up).expect("↑ is bound");
        assert_eq!(b.act, crate::app::keys::bindings::Act::Scroll, "{s:?}");
    }
    let mut a = app();
    a.push_surface(Surface::Help);
    assert_eq!(a.key(Key::Up), None);
    assert_eq!(a.input(), "");
    assert!(a.hint_bar(300).contains("↑↓"), "{}", a.hint_bar(300));
}

/// Enter over a reading pane with a line typed is swallowed - and now said.
#[test]
fn a_swallowed_enter_over_a_reading_pane_is_said() {
    let mut a = app();
    a.push_surface(Surface::Help);
    typed(&mut a, "hello");
    assert_eq!(a.key(Key::Enter), None);
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("this pane takes enter"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.input(), "hello");
}

/// `/peek ID` with no pane open: Esc goes to the conversation and the bar says so.
#[test]
fn a_peek_over_no_pane_names_the_conversation_as_where_esc_goes() {
    let mut a = app();
    a.push_surface(Surface::SubOut);
    let bar = a.hint_bar(400);
    assert!(bar.contains("esc back to the conversation"), "{bar}");
    let mut b = app();
    b.push_surface(Surface::Jobs);
    b.push_surface(Surface::SubOut);
    assert!(b.hint_bar(400).contains("esc back to the jobs"));
}

// ──────────── todo cards follow the board ────────────

/// Another head answered the row: the board no longer has it waiting, so this head's card closes
/// and what was typed in its box does not become a prompt.
#[test]
fn a_todo_card_closes_when_its_row_stops_waiting() {
    use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoStatus};
    let mut a = app();
    waiting_board(&mut a);
    a.key(Key::AltA);
    assert!(a.open[0].req_id.starts_with("todo-ask:"));
    a.key(Key::Down);
    a.key(Key::Down);
    typed(&mut a, "sqli");
    assert_eq!(a.card_field.text(), "sqli", "typed in the card's box");
    let done = TodoEntry {
        content: "pick the db".into(),
        status: TodoStatus::Completed,
        by: TodoBy::Model,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    };
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s".into(),
        todos: vec![done.clone()],
    });
    assert!(a.open.is_empty(), "the stale card closed");
    assert!(a.card_field.text().is_empty(), "its words went with it");
    assert_eq!(a.input(), "", "nothing is left to become a prompt");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("no longer waits")
    );

    // A put-away card for a row that stopped waiting is forgotten too, and the tab stops waiting.
    let mut b = app();
    waiting_board(&mut b);
    b.key(Key::AltA);
    b.key(Key::Esc);
    b.key(Key::Esc);
    assert_eq!(b.away.len(), 1);
    b.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TodosUpdated { todos: vec![done] },
    )));
    assert!(b.away.is_empty());
    assert_eq!(b.progress(), rano::term::Progress::Idle);
}

/// A question put away in session A does not keep session B's tab on Waiting.
#[test]
fn the_tab_waits_only_on_what_waits_in_this_session() {
    let mut a = app();
    a.session_id = "a".into();
    ask(&mut a, 1, testing::asked("q1", "which?", &["x", "y"], ""));
    a.key(Key::Esc);
    a.key(Key::Esc);
    assert!(a.open.is_empty(), "put away");
    assert_eq!(a.progress(), rano::term::Progress::Waiting);
    a.session_id = "b".into();
    assert_ne!(a.progress(), rano::term::Progress::Waiting);
}

/// A resync while answering a todo row: the card is put away with the words in its box, not dropped
/// with them left to be sent as a prompt.
#[test]
fn a_resync_puts_the_todo_card_away_with_its_draft() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    waiting_board(&mut a);
    a.key(Key::AltA);
    into_the_box(&mut a);
    typed(&mut a, "sqli");
    a.apply(ServerFrame::Resync {
        reason: "test".into(),
        dropped: 0,
        snapshot: Box::new(hub.snapshot()),
        scrubbed: Default::default(),
    });
    assert!(a.open.is_empty());
    assert!(
        a.card_field.text().is_empty(),
        "the box belongs to the front card, and there is none"
    );
    assert_eq!(a.input(), "", "the draft did not stay behind as a prompt");
    a.key(Key::AltA);
    assert!(a.open[0].req_id.starts_with("todo-ask:"));
    assert_eq!(
        a.card_field.text(),
        "sqli",
        "alt-a brings it back with the draft"
    );
}

/// A model's question dropped by a resync while its reply is being typed in the box: the words were
/// an answer, not a prompt, so they go with the card. A line typed in the composer under a
/// permission is the operator's own and stays.
#[test]
fn a_question_a_resync_drops_takes_its_draft_with_it() {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main"], ""),
    );
    into_the_box(&mut a);
    typed(&mut a, "the release one");
    assert_eq!(a.card_field.text(), "the release one");
    a.apply(ServerFrame::Resync {
        reason: "test".into(),
        dropped: 0,
        snapshot: Box::new(hub.snapshot()),
        scrubbed: Default::default(),
    });
    assert!(
        a.open.is_empty(),
        "the snapshot no longer holds the question"
    );
    assert!(
        a.card_field.text().is_empty(),
        "the words were an answer, not a prompt"
    );
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("reply box was cleared"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.key(Key::Enter), None, "nothing is sent");

    // A line typed in the composer under a permission is the operator's own line.
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    let mut b = app();
    b.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    ask(&mut b, 1, testing::requested("r1", "rm"));
    typed(&mut b, "half a line");
    b.apply(ServerFrame::Resync {
        reason: "test".into(),
        dropped: 0,
        snapshot: Box::new(hub.snapshot()),
        scrubbed: Default::default(),
    });
    assert_eq!(b.input(), "half a line", "not the card's to take");
}

/// A switch carries the line being typed. `load` is the switch path as well as the resync
/// path, and the question it read as gone was the OUTGOING session's card: nothing about that
/// card's answer is in this line, so leaving takes nothing with it.
#[test]
fn a_switch_away_from_a_question_keeps_the_typed_line() {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main"], ""),
    );
    typed(&mut a, "the release one");
    let two = Hub::new("two");
    a.apply(hello(
        "two",
        vec![brief("s", "one", false), brief("two", "two", false)],
        two.snapshot(),
    ));
    assert_eq!(a.session_id, "two", "the switch happened");
    assert!(
        a.open.is_empty(),
        "the other session's card did not come along"
    );
    assert_eq!(
        a.input(),
        "the release one",
        "leaving a session is not the card's answer going away"
    );
    assert!(
        !a.notice.as_deref().unwrap_or("").contains("was cleared"),
        "and nothing says the line was cleared: {:?}",
        a.notice
    );
}

/// The control for the switch rule: a switch with no question up carries the line, which is what
/// the head did before the draft rule and must keep doing.
#[test]
fn a_switch_with_no_question_up_keeps_the_typed_line() {
    let hub = Hub::new("s");
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    typed(&mut a, "half a line");
    let two = Hub::new("two");
    a.apply(hello(
        "two",
        vec![brief("s", "one", false), brief("two", "two", false)],
        two.snapshot(),
    ));
    assert_eq!(a.input(), "half a line", "the line is the operator's");
}

/// A command is never a card's answer: `/`, `!`, `!term` and `!send` are taken by
/// [`App::submit`] before the open card is consulted, so a verb typed under a question that goes
/// is the operator's line and stays.
#[test]
fn a_command_under_a_dropped_question_stays_in_the_composer() {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main"], ""),
    );
    typed(&mut a, "/queue");
    a.apply(ServerFrame::Resync {
        reason: "test".into(),
        dropped: 0,
        snapshot: Box::new(hub.snapshot()),
        scrubbed: Default::default(),
    });
    assert!(
        a.open.is_empty(),
        "the snapshot no longer holds the question"
    );
    assert_eq!(
        a.input(),
        "/queue",
        "a verb is the operator's line, not the card's answer"
    );
}

/// A model's question notifies as a question, a todo card as a todo row asking.
#[test]
fn a_notification_names_the_kind_of_card() {
    let mut a = app();
    a.set_features(rano::term::Features::ALL);
    a.take_notification();
    a.key(Key::FocusOut);
    ask(&mut a, 1, testing::asked("q1", "which branch?", &["x"], ""));
    let n = a.take_notification().expect("notified");
    assert!(n.contains("question for you"), "{n}");
}

// ─────────────────────── the popup and narrow widths ───────────────────────

fn notice_popup(a: &mut App) {
    a.diff_popup = Some(crate::app::diff_popup::DiffPopup {
        body: crate::app::diff_popup::PopupBody::Notice {
            text: "a long notice line that has to wrap somewhere inside the box".into(),
            jobs: Vec::new(),
            answer: None,
            title: None,
        },
        scroll: 0,
        placed: false,
        laid: None,
        room: 0,
        record: None,
        follow: false,
        native: false,
    });
}

/// With a decision open, the popup's edge offers only the keys that still scroll it.
#[test]
fn the_popup_edge_drops_the_keys_a_decision_takes() {
    let mut a = app();
    notice_popup(&mut a);
    let edge = a.diff_popup_rows(0, 0, 80, 12).join("\n");
    assert!(edge.contains("↑↓ pgup/pgdn home/end"), "{edge}");
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let edge = a.diff_popup_rows(0, 0, 80, 12).join("\n");
    assert!(!edge.contains("↑↓") && edge.contains("pgup/pgdn"), "{edge}");
    assert!(a.hint_bar(200).contains("the popup: pgup/pgdn"));
}

/// Below ~24 columns the popup's rows overflowed the box; none is wider than the screen now.
#[test]
fn the_popup_fits_a_narrow_screen() {
    let mut a = app();
    notice_popup(&mut a);
    for w in [12usize, 18, 22] {
        for r in a.diff_popup_rows(0, 0, w, 10) {
            let plain = without_control_lines(&r);
            assert!(rano::width::text::width(&plain) <= w, "{w}: {plain:?}");
        }
    }
}

// ──────────── what waits, said and clickable ────────────

/// The card says how many more wait behind it, and whether one has a deadline.
#[test]
fn the_front_card_counts_what_waits_behind_it() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let mut q = testing::asked("q2", "which?", &["x"], "");
    if let SessionEvent::DecisionRequested { deadline, .. } = &mut q {
        *deadline = Some(u64::MAX / 2);
    }
    ask(&mut a, 2, q);
    let card = a.decision_lines(&a.open[0].clone(), 120).join("\n");
    assert!(
        card.contains("+1 more waiting behind this card — one has a deadline"),
        "{card}"
    );
}

/// The waiting line does not offer alt-a for the card already open, counts every card put away,
/// and its key hint is a button.
#[test]
fn the_waiting_line_is_about_what_is_not_on_the_screen() {
    let mut a = app();
    waiting_board(&mut a);
    assert!(a.waiting_line(200).join("").contains("alt-a to answer"));
    a.key(Key::AltA);
    assert!(a.waiting_line(200).is_empty(), "{:?}", a.waiting_line(200));

    let mut b = app();
    b.session_id = "s".into();
    ask(&mut b, 1, testing::asked("q1", "one?", &["x"], ""));
    b.key(Key::Esc);
    b.key(Key::Esc);
    ask(&mut b, 2, testing::asked("q2", "two?", &["x"], ""));
    b.key(Key::Esc);
    b.key(Key::Esc);
    let l = b.waiting_line(200).join("");
    assert!(l.contains("+1 more put away"), "{l}");
    let cs: Vec<char> = without_control_lines(&l).chars().collect();
    let keys = crate::app::keyhints::scan_row(0, &cs);
    assert!(
        keys.iter().any(|k| k.bytes == b"\x1ba".to_vec()),
        "alt-a is a button on the line: {l}"
    );
}

/// /help names the card keys, alt-r/alt-p, and that ctrl-c twice asks rather than quits.
#[test]
fn the_help_names_the_card_keys() {
    let a = app();
    let help = help_lines(&a.cfg, 200, &a.key_overrides).join("\n");
    for words in [
        "alt-a brings",
        "alt-r reseats",
        "row number does too",
        "asks whether to",
    ] {
        assert!(help.contains(words), "{words}: {help}");
    }
}

/// The sweep's US-55: `/help`'s entries for `a card` and `alt-h` ran five and six lines each, a
/// paragraph in a list a person scans. Each entry is at most three rows at 120 columns now, and
/// the keys the sweep looked for are still named.
#[test]
fn the_helps_entries_are_scannable() {
    let cfg = plain_cfg(120);
    let help = crate::ui::panes::help::help_lines(&cfg, 120, &Default::default());
    let row_of = |key: &str| {
        help.iter()
            .position(|l| l.trim_start().starts_with(key))
            .unwrap_or_else(|| panic!("no `{key}` row:\n{}", help.join("\n")))
    };
    // An entry's rows are the ones from its key to the next key's: a wrapped continuation is
    // indented under the entry and does not open with a key.
    for (key, next) in [
        ("a card", "alt-h"),
        ("alt-h", "alt-r alt-p"),
        ("click", "alt-n"),
    ] {
        let from = row_of(key);
        let to = row_of(next);
        assert!(
            to - from <= 3,
            "`{key}` takes {} rows:\n{}",
            to - from,
            help[from..to].join("\n")
        );
    }
}

/// A late `Peeked` after the pane that asked was closed does not open over what came next.
#[test]
fn a_late_peek_reply_after_its_pane_closed_is_not_opened() {
    let mut a = app();
    a.push_surface(Surface::Todos);
    a.ask_peek("s-sub-1");
    a.key(Key::Esc);
    assert_eq!(a.top_surface(), None);
    a.apply(ServerFrame::Peeked {
        session_id: "s-sub-1".into(),
        dropped: 0,
        events: vec![],
        snapshot: None,
    });
    assert_eq!(
        a.top_surface(),
        None,
        "nothing opened over the conversation"
    );
    assert!(a.sub_out.is_none());
}

// ──────────── an answered card closes at once, and comes back if refused ────────────

/// Enter closes the permission card the moment the answer leaves, so a second Enter sends
/// nothing; a refusal of that answer puts the card back with its marked row; the daemon's
/// settlement of it settles the card this head closed.
#[test]
fn an_answered_card_closes_at_once_and_a_refusal_reopens_it() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), answer("r1", "deny"));
    assert!(a.open.is_empty(), "the card closed when the answer left");
    assert_eq!(a.key(Key::Enter), None, "a second Enter cannot resend");
    a.answer_sent("r1", "c7".into());
    a.apply(ServerFrame::Rejected {
        client_request_id: "c7".into(),
        reason: "the answer was malformed".into(),
        expected_seq: 1,
        actual_seq: 1,
    });
    assert_eq!(
        a.open.first().map(|d| d.req_id.as_str()),
        Some("r1"),
        "refused: back"
    );
    assert_eq!(
        a.key(Key::Enter),
        answer("r1", "deny"),
        "with the row it had"
    );
    a.answer_sent("r1", "c8".into());
    ask(&mut a, 2, testing::answered("r1", "deny"));
    assert!(a.open.is_empty() && a.answering.is_empty(), "settled");
    // A refusal that says the decision is gone puts nothing back.
    ask(&mut a, 3, testing::requested("r2", "rm"));
    a.key(Key::Enter);
    a.answer_sent("r2", "c9".into());
    a.apply(ServerFrame::Rejected {
        client_request_id: "c9".into(),
        reason: letibot_sessionlog::protocol::REJECT_UNKNOWN_DECISION.into(),
        expected_seq: 3,
        actual_seq: 3,
    });
    assert!(a.open.is_empty(), "settled elsewhere: not reopened");
}

/// A refusal that says the card EXPIRED is the daemon's *gone* in more words - when it
/// expired and what the model was told follow the constant. The card does not come back, and the
/// in-flight answer is spent.
#[test]
fn an_expired_refusal_puts_nothing_back() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), answer("r1", "deny"));
    a.answer_sent("r1", "c7".into());
    a.apply(ServerFrame::Rejected {
        client_request_id: "c7".into(),
        reason: format!(
            "{}: expired at 12:00:00 UTC, nobody answered",
            letibot_sessionlog::protocol::REJECT_UNKNOWN_DECISION
        ),
        expected_seq: 1,
        actual_seq: 1,
    });
    assert!(
        a.open.is_empty() && a.answering.is_empty(),
        "an expired card is gone: it does not come back, and the answer is not in flight"
    );
}

// ──────── A question's digits are text, and an answer in flight is not a card ────────

/// Typing `16` as the free answer to "how many workers?" once marked row 1 and left `6` in the
/// field, so the answer sent was not the one typed. A question's rows carry no number, and a digit
/// typed anywhere is text: in the composer it is a prompt's, in the card's box the reply's.
#[test]
fn a_question_cards_digit_is_typed_not_marked() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    ask(
        &mut a,
        1,
        testing::asked("q1", "how many workers?", &["2", "4", "8"], ""),
    );
    typed(&mut a, "16");
    assert_eq!(a.input(), "16", "both characters are the prompt's");
    assert_eq!(a.sel, 0, "no digit moved the mark");
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(!card.contains("a row number"), "{card}");
    assert!(card.contains("reply to this card"), "{card}");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Prompt("16".into())),
        "a line typed in the composer is a prompt"
    );
    assert_eq!(a.open.len(), 1, "the question is still waiting");

    // The same digits in the card's own box are its reply, both characters.
    let mut b = app();
    ask(
        &mut b,
        1,
        testing::asked("q1", "how many workers?", &["2", "4", "8"], ""),
    );
    into_the_box(&mut b);
    typed(&mut b, "16");
    assert_eq!(b.sel, 0, "no digit moved the mark");
    assert_eq!(b.input(), "", "and nothing reached the composer");
    assert_eq!(
        b.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::free("16"),
        })
    );
}

/// The ctrl-v window's own seam prints `esc closes` and it owns the arrows while it is open, so a
/// decision arriving over it must not take the arrows off the row being read.
#[test]
fn the_payload_window_keeps_the_arrows_from_a_decision_card() {
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", true)],
        Hub::new("s").snapshot(),
    ));
    let payload: String = (0..40).map(|i| format!("LINE-{i}\n")).collect();
    shell_row(
        &mut a,
        1,
        "s.t1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload,
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a.key(Key::CtrlV);
    assert!(a.payload_window_open(), "the window opened");
    ask(&mut a, 3, testing::requested("r1", "rm"));
    a.key(Key::Down);
    assert_eq!(a.sel, 0, "the arrow did not move a ladder nobody aimed at");
    assert_eq!(a.payload_page, 10, "it paged the window under the card");
}

/// An answer has left and its settlement has not: the same ask said again - a replay, a second
/// head's resync - must not put the card back, or the next Enter sends the answer twice.
#[test]
fn a_replayed_decision_does_not_reopen_the_card_it_answered() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert_eq!(a.key(Key::Enter), answer("r1", "allow"));
    assert!(a.open.is_empty(), "the card closed when the answer left");
    ask(&mut a, 2, testing::requested("r1", "rm"));
    assert!(a.open.is_empty(), "the answered card did not come back");
    assert_eq!(a.key(Key::Enter), None, "and a second Enter sends nothing");
}

// ────────── a notification names what needs the person, a stale prompt too ──────────

/// The kinds are named for what they are - a permission, a model's question, a todo row's question -
/// and the reseat card notifies too: it is this head's own, and nothing else says it is waiting.
#[test]
fn a_notification_names_what_needs_the_person_including_a_stale_prompt() {
    let mut a = app();
    a.set_features(rano::term::Features::ALL);
    a.take_notification();
    a.key(Key::FocusOut);
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let n = a.take_notification().expect("notified");
    assert!(n.contains("permission needed"), "{n}");

    let mut b = app();
    b.set_features(rano::term::Features::ALL);
    b.take_notification();
    b.key(Key::FocusOut);
    waiting_board(&mut b);
    b.key(Key::AltA);
    let n = b.take_notification().expect("notified");
    assert!(n.contains("a todo row asks you"), "{n}");

    let mut c = app();
    c.set_features(rano::term::Features::ALL);
    c.take_notification();
    c.key(Key::FocusOut);
    c.prefix_stale("the prompt of this session was built by another build".into());
    let n = c.take_notification().expect("the stale prompt notified");
    assert!(n.contains("the prompt is stale"), "{n}");
    assert!(n.contains("alt-r reseats"), "{n}");
    c.prefix_stale("the prompt of this session was built by another build".into());
    assert_eq!(c.take_notification(), None, "a fact said twice is one ask");
}

/// A question the daemon settles while the operator types a reply in its box - a deadline lapsed,
/// or another head answered it - takes the words in the box, which were an answer to a question
/// that is gone. The same defect the snapshot door had, at the live door. A line typed in the
/// composer under a permission is the operator's own and stays.
#[test]
fn a_question_settled_live_takes_the_reply_in_its_box_with_it() {
    let mut a = app();
    ask(
        &mut a,
        1,
        testing::asked("q1", "how many workers?", &["4"], ""),
    );
    into_the_box(&mut a);
    typed(&mut a, "16");
    assert_eq!(a.card_field.text(), "16");
    ask(&mut a, 2, testing::answered("q1", "4"));
    assert!(a.open.is_empty(), "the question closed under the fingers");
    assert!(
        a.card_field.text().is_empty(),
        "the words were an answer to a question that is gone, not a prompt"
    );
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("reply box was cleared"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.key(Key::Enter), None, "and nothing is sent");

    // A line typed in the composer under a permission is the operator's own line.
    let mut b = app();
    ask(&mut b, 1, testing::requested("r1", "rm"));
    typed(&mut b, "half a line");
    ask(&mut b, 2, testing::answered("r1", "deny"));
    assert_eq!(b.input(), "half a line", "not the card's to take");
}

/// Looking at another session is not the question closing. A switch's snapshot replaces the open
/// list with the other session's, which says nothing about this one's cards; the line typed in the
/// composer was cleared and a sentence said its card had closed while the question was still open.
#[test]
fn a_session_switch_keeps_the_answer_being_typed() {
    let hub = Hub::new("s");
    hub.publish(testing::turn_started("t1"));
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", true)], hub.snapshot()));
    // The question in the daemon's own view too, so a snapshot of this session still holds it.
    let question = testing::asked("q1", "which branch?", &["main"], "");
    a.apply(ServerFrame::Event(env(1, question.clone())));
    hub.publish(question);
    typed(&mut a, "release-1.4");
    let other = Hub::new("s-other");
    a.apply(hello(
        "s-other",
        vec![brief("s-other", "other", true)],
        other.snapshot(),
    ));
    a.apply(hello("s", vec![brief("s", "one", true)], hub.snapshot()));
    assert_eq!(a.open[0].req_id, "q1", "the question is still open on s");
    assert_eq!(
        a.input(),
        "release-1.4",
        "the line typed at the card is still the card's field, and a switch does not take it"
    );
    assert!(
        !a.notice.as_deref().unwrap_or("").contains("no longer open"),
        "the switch said the question had closed: {:?}",
        a.notice
    );
}

// ────────────────────── a card in the chrome is what holds the keyboard ──────────────────────

/// No surface under a card is focused. A card is drawn in the chrome slot with the pane still on
/// the screen above it, and every key the reader presses is the card's - so a pane that answered
/// `Some(s)` put the wheel, a hover and a click on rows nothing could act on.
#[test]
fn a_card_in_the_chrome_leaves_no_surface_focused() {
    let mut a = app();
    a.push_surface(Surface::Help);
    assert_eq!(
        a.focused_surface(),
        Some(Surface::Help),
        "the premise: a pane nothing covers has the keys"
    );
    assert_eq!(a.card_up(), None);

    // A running program asks a question: the card is in the slot, and the pane under it is not.
    ask(
        &mut a,
        1,
        SessionEvent::PromptRequested {
            req_id: "r1".into(),
            job: "j1".into(),
            command: "! sudo apt install mc".into(),
            question: Some("Continue? [Y/n]".into()),
            reading: letibot_sessionlog::PromptReading::Blocked,
        },
    );
    assert_eq!(a.card_up(), Some(Card::Prompt));
    assert_eq!(
        a.focused_surface(),
        None,
        "the card holds every key, so the pane under it is not focused"
    );
    // The bar says the card, and not the pane's own chords.
    assert!(
        a.hint_bar(300).contains("type the line"),
        "{}",
        a.hint_bar(300)
    );

    // Put the card aside with Esc, which is what the bar promises: the pane has the keys again.
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.prompt_away);
    assert_eq!(a.focused_surface(), Some(Surface::Help));
}

// ───────────────── key hints belong to the head, and yield to cards ─────────────────

fn hint_cell(a: &mut App, w: usize, needle: &str) -> (u16, u16) {
    let screen = a.screen(w, 40);
    let (y, row) = screen
        .iter()
        .enumerate()
        .rev()
        .find(|(_, l)| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is not on the screen: {screen:#?}"));
    let col = crate::app::keyhints::cells(row)
        .windows(needle.chars().count())
        .position(|c| c.iter().collect::<String>() == needle)
        .expect("the hint's column");
    (col as u16, y as u16)
}

/// A hint clicked, then a card arriving before the read that applies it: the key would answer
/// the card, so it is dropped.
#[test]
fn a_hint_click_is_dropped_when_a_card_came_up_before_it_was_applied() {
    let mut a = app();
    let (x, y) = hint_cell(&mut a, 160, "ctrl-g subagents");
    a.key(Key::Click { x, y });
    assert_eq!(a.injected, vec![0x07], "the click queued nothing");
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert!(a.take_injected().is_empty(), "the key reached the new card");
}

/// With a decision in front a click is the card's, and a hint drawn on the bar is not a key.
#[test]
fn a_hint_click_under_a_card_types_nothing() {
    let mut a = app();
    ask(&mut a, 1, testing::requested("r1", "rm"));
    let _ = a.screen(160, 40);
    // The card's own hint row says its keys, so no bar is drawn under it; any hint that is
    // drawn still types nothing when clicked.
    let hints: Vec<_> = a.hint_rows.iter().flat_map(|r| r.hints.clone()).collect();
    for h in hints {
        a.key(Key::Click {
            x: h.x as u16,
            y: h.y as u16,
        });
        assert!(
            a.take_injected().is_empty(),
            "a click under a card typed {:?}",
            h.bytes
        );
    }
}

/// Text in a decision's command is the other party's: it carries no button, wherever it is drawn.
#[test]
fn text_inside_a_decision_is_never_a_hint() {
    let mut a = app();
    ask(
        &mut a,
        1,
        testing::requested("r1", "echo · esc closes · /quit"),
    );
    let screen = a.screen(160, 40);
    let drawn = screen
        .iter()
        .position(|l| l.contains("echo"))
        .expect("the command is drawn");
    assert!(
        a.hint_rows.get(drawn).is_none_or(|r| r.hints.is_empty()),
        "the decision's own words became a button: {:?}",
        a.hint_rows.get(drawn).map(|r| &r.hints)
    );
}

/// A pane's body is foreign text (a plugin, a room, a tool's output); only the head's own static
/// screens keep buttons in the body.
#[test]
fn a_panes_body_has_no_hints_and_the_help_screen_keeps_its_own() {
    let mut a = app();
    let _ = a.command("help");
    let _ = a.screen(120, 40);
    let body = a.body_rows;
    assert!(
        a.hint_rows.iter().take(body).any(|r| !r.hints.is_empty()),
        "/help lost its own buttons"
    );
    a.key(Key::Esc);
    a.key(Key::CtrlT);
    let _ = a.screen(120, 40);
    let body = a.body_rows;
    assert!(
        a.hint_rows.iter().take(body).all(|r| r.hints.is_empty()),
        "a pane body became buttons"
    );
}

/// Words typed before a permission card do not take the arrows off it: `↑` is the way into the
/// card, `↓` then walks its ladder, and the words are the operator's - not held aside, not spent,
/// and still there when the card is answered.
#[test]
fn the_arrows_move_a_permission_ladder_with_words_in_the_composer() {
    let mut a = app();
    typed(&mut a, "half a thought");
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert_eq!(a.key(Key::Up), None, "↑ goes into the card");
    assert!(a.card_focus, "over the words, unheld");
    assert_eq!(a.sel, 0);
    a.key(Key::Down);
    assert_eq!(a.sel, 1, "the arrow moved the ladder");
    a.key(Key::Up);
    assert_eq!(a.sel, 0);
    assert_eq!(
        a.editor.text(),
        "half a thought",
        "the words stay in the composer while the card waits"
    );
    assert_eq!(a.key(Key::Enter), answer("r1", "allow"));
    ask(&mut a, 2, testing::answered("r1", "allow"));
    assert_eq!(
        a.input(),
        "half a thought",
        "and they were never the card's to move"
    );
}

/// A ctrl-v on the live tail that outlived its work leaves no window on screen, so it holds no
/// arrows: a permission card that comes up after it moves its ladder.
#[test]
fn a_stale_live_tail_selection_does_not_take_the_arrows_from_a_permission_card() {
    let mut a = app();
    a.payload_sel = Some(crate::app::runclick::LIVE_RUN.to_string());
    ask(&mut a, 1, testing::requested("r1", "rm"));
    a.key(Key::Down);
    assert_eq!(
        a.sel, 1,
        "the arrow moved the ladder, not a window nobody sees"
    );
}

// ──────────────── every question card carries its own reply box ────────────────

/// The model's options are never the whole card: under them the head draws its own reply box, where
/// the person answers in their own words instead of choosing an option. It is the head's and not the
/// model's, so it is there even when the model offered two fixed options - and `↓` off the last row
/// lands in it.
#[test]
fn a_question_card_with_two_options_ends_with_its_reply_box() {
    let mut a = app();
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    let at = |s: &str| {
        card.find(s)
            .unwrap_or_else(|| panic!("{s} missing:\n{card}"))
    };
    assert!(
        at("main") < at("release") && at("release") < at("╭─ reply "),
        "the reply box is under the options:\n{card}"
    );
    assert_eq!(a.sel, 0, "the card still opens on the first choice");
    a.key(Key::Down);
    assert_eq!(a.sel, 1, "the arrows walk the choices");
    a.key(Key::Down);
    assert!(a.card_in_field, "and off the last one into the box");

    // Enter in it with nothing typed asks for the reply rather than answering a choice.
    assert_eq!(a.key(Key::Enter), None);
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("type your reply"),
        "{:?}",
        a.notice
    );

    // And the words typed in it are the person's own: `free`, no option index.
    typed(&mut a, "neither — base it on main");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::free("neither — base it on main"),
        })
    );
}

/// A reply that spells an offered choice is that choice, read by the same grammar the typed answer
/// always had - the model gets back which of its options the person's words name, and a note rides
/// it. Anything else is the person's own reply.
#[test]
fn the_reply_box_reads_a_choice_a_note_and_a_free_reply() {
    let mut a = app();
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    a.key(Key::Down);
    a.key(Key::Down);
    typed(&mut a, "release -- the one we cut 1.4 from");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::choosing(1).with_note("the one we cut 1.4 from"),
        }),
        "a choice and a note is that choice with the note"
    );
    let mut b = app();
    ask(
        &mut b,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    b.key(Key::Down);
    b.key(Key::Down);
    typed(&mut b, "release is fine");
    assert_eq!(
        b.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::free("release is fine"),
        }),
        "a sentence that begins with a choice is the person's reply"
    );
}

/// A board row's question card is the same card, so it gets the same reply box and answers the row
/// with the person's own words.
#[test]
fn a_todo_rows_question_card_carries_the_same_reply_box() {
    let mut a = app();
    waiting_board(&mut a);
    a.key(Key::AltA);
    assert_eq!(a.open[0].summary, "postgres or sqlite?");
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(card.contains("reply to this card…"), "{card}");
    a.key(Key::Down);
    a.key(Key::Down);
    typed(&mut a, "duckdb");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerTodo {
            content: "pick the db".into(),
            question: "postgres or sqlite?".into(),
            answer: QuestionAnswer::free("duckdb"),
        })
    );
}

/// With no decision card up, Ctrl-C twice opens the head's OWN card — the one that offers
/// leaving this head or leaving and stopping the daemon — in every state the operator can be in:
/// idle, a turn running, after a compaction started, and detached from the daemon. The card's
/// stop/restart choice answers `Action::StopDaemon`.
#[test]
fn ctrl_c_twice_opens_the_heads_card_when_no_card_is_up() {
    let mut a = app();
    a.clock(1_000);
    assert_eq!(a.key(Key::CtrlC), None, "the first press arms");
    assert!(
        a.hint_bar(200).contains("ctrl+c again to exit"),
        "the bar says what the second press does: {}",
        a.hint_bar(200)
    );
    assert_eq!(
        a.key(Key::CtrlC),
        None,
        "the second press opens the card, it does not leave"
    );
    assert!(a.quit_card, "the head's own card is up");
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("leave this head"), "{screen}");
    assert!(screen.contains("leave and stop the daemon"), "{screen}");
    assert_eq!(
        a.key(Key::Char('2')),
        None,
        "the digit marks the second row"
    );
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::StopDaemon),
        "the stop/restart choice works"
    );

    // A turn running is no card: the same pair opens the same card.
    let mut b = app();
    b.clock(1_000);
    b.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    b.key(Key::CtrlC);
    b.key(Key::CtrlC);
    assert!(b.quit_card, "a running turn kept its card");
    let screen = b.screen(100, 24).join("\n");
    assert!(screen.contains("leave and stop the daemon"), "{screen}");
    assert_eq!(
        b.key(Key::Enter),
        Some(Action::Quit),
        "enter leaves the head"
    );

    // After a compaction started: the status row is busy, the pair still opens the card.
    let mut c = app();
    c.clock(1_000);
    c.session_id = "s".into();
    c.apply(ServerFrame::Event(env(
        1,
        SessionEvent::CompactionProgress {
            half: 1,
            halves: 2,
            prompt_tokens: 100,
            processed: 0,
            written: 0,
            unit: "tokens".into(),
            tail: String::new(),
            progress: None,
            model_prompt: None,
        },
    )));
    c.key(Key::CtrlC);
    c.key(Key::CtrlC);
    assert!(c.quit_card, "a compaction kept the card");
    assert!(c.screen(100, 24).join("\n").contains("leave this head"));

    // Detached (the daemon is gone): the way out still shows its choices.
    let mut d = app();
    d.clock(1_000);
    d.link_down("gone");
    d.key(Key::CtrlC);
    d.key(Key::CtrlC);
    assert!(d.quit_card, "a lost link kept the card");
    assert!(d.screen(100, 24).join("\n").contains("leave this head"));
}
