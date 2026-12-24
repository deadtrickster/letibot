//! R688: text typed into the composer never answers a card. A card is answered from its own rows
//! and from its own reply box, never from the line under it, and the composer's Enter is a prompt
//! whatever is up. Each case is one the operator met: a prompt typed under another seat's board
//! question went out as that question's free answer, and the session never got it.

use super::*;
use letibot_sessionlog::event::SubagentAsk;
use letibot_sessionlog::question::QuestionAnswer;

fn ask(a: &mut App, seq: u64, e: SessionEvent) {
    a.apply(ServerFrame::Event(env(seq, e)));
}

/// A question another seat's board asks, as the daemon posts it to the operator's head: a
/// `seat-ask:` id and the seat in `subagent`, with no role (the role is a review queue's).
fn seat_question(a: &mut App, seq: u64) {
    let mut e = testing::asked(
        "seat-ask:cc@artifacts:0123456789abcdef",
        "letibot release hint is up - build it now?",
        &["go", "hold"],
        "",
    );
    if let SessionEvent::DecisionRequested { subagent, .. } = &mut e {
        *subagent = Some(SubagentAsk {
            handle: "cc@artifacts".into(),
            task: "release the hint".into(),
            root: "s".into(),
            role: String::new(),
        });
    }
    ask(a, seq, e);
    // A board question waits on its line; the operator opens it.
    a.key(Key::AltH);
}

/// A head attached to an idle session, or to one with a turn running.
fn attached(running: bool) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", running)],
        Hub::new("s").snapshot(),
    ));
    a
}

const STL: &str = "we need stl viewer, talk to cc@letibot and reuse";

/// The repro: another seat's board question is the front card, the composer is empty, and the
/// operator types a prompt for the session. Every character goes to the composer, Enter sends the
/// line as a prompt, and the card waits exactly as it was - nothing was answered on that seat's
/// behalf. Queued behind a running turn, the same.
#[test]
fn a_prompt_typed_under_another_seats_question_is_a_prompt_and_the_card_stays() {
    let mut a = attached(false);
    seat_question(&mut a, 1);
    assert!(
        a.card_focus && !a.card_in_field,
        "a card over an empty composer has the keys, on its first row"
    );
    typed(&mut a, STL);
    assert_eq!(
        a.input(),
        STL,
        "typed words are the composer's, whatever card is up"
    );
    assert!(
        !a.card_focus,
        "and the keys went to the composer with the first character"
    );
    assert!(
        a.card_field.text().is_empty(),
        "nothing landed in the card's reply box"
    );
    assert_eq!(a.open[0].req_id, "seat-ask:cc@artifacts:0123456789abcdef");
    assert_eq!(a.key(Key::Enter), Some(Action::Prompt(STL.into())));
    assert_eq!(a.open.len(), 1, "the card is still waiting");
    assert!(
        a.answering.is_empty() && a.away.is_empty(),
        "nothing was answered or put away"
    );

    let mut b = attached(true);
    ask(
        &mut b,
        2,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    typed(&mut b, STL);
    let Some(Action::Prompt(p)) = b.key(Key::Enter) else {
        panic!("Enter in the composer queues the line behind the turn");
    };
    assert_eq!(p.text, STL);
    assert_eq!(
        b.open.len(),
        1,
        "the question was not answered by the prompt"
    );
}

/// US-119: the card's reply box sits right over the composer, and two framed inputs stacked read as
/// two places to type. While a card is up the frame names both boxes - the card's `reply`, the
/// composer's `prompt` - and names the composer's only then.
#[test]
fn a_card_over_the_composer_names_both_boxes() {
    let mut a = attached(false);
    let bare = a.screen(100, 24).join("\n");
    assert!(
        !bare.contains("╭─ prompt "),
        "with no card up the composer's edge is as it was: {bare}"
    );
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    let frame = a.screen(100, 24).join("\n");
    assert_eq!(frame.matches("╭─ reply ").count(), 1, "{frame}");
    assert_eq!(frame.matches("╭─ prompt ").count(), 1, "{frame}");
    // The card's box is the upper one: the reply the card takes, then the line the prompt goes to.
    let reply = frame.find("╭─ reply ").expect("the card's box");
    let prompt = frame.find("╭─ prompt ").expect("the composer's box");
    assert!(reply < prompt, "{frame}");
}

/// A question card has no `Reply…` row any more: the reply in the person's own words is a bordered
/// box drawn inside the card, under the rows, always - on a permission too, where it carries the
/// marked rung's words and says which.
#[test]
fn every_decision_card_draws_its_own_reply_box_under_its_rows() {
    let mut a = attached(false);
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
    assert!(card.contains("╭─ reply "), "{card}");
    assert!(card.contains("│ › reply to this card…"), "{card}");
    assert!(
        !card.contains("Reply…"),
        "the head's old last row is gone: {card}"
    );
    assert!(
        at("main") < at("release") && at("release") < at("╭─ reply "),
        "the box is under the rows:\n{card}"
    );
    assert_eq!(
        decision_rows(&a.open[0]),
        2,
        "and the arrows walk the choices alone"
    );

    let mut b = attached(false);
    ask(&mut b, 1, testing::requested("r1", "rm"));
    let card = b.decision_lines(&b.open[0].clone(), 80).join("\n");
    assert!(card.contains("╭─ words "), "allow once takes none: {card}");
    assert!(card.contains("this row takes no words"), "{card}");
    assert_eq!(b.key(Key::Down), None, "the deny is marked");
    let card = b.decision_lines(&b.open[0].clone(), 80).join("\n");
    assert!(card.contains("╭─ reason "), "{card}");
    assert!(card.contains("the reason the model is told…"), "{card}");
    let mut c = attached(false);
    c.open.push(decision_with(&[
        letibot_sessionlog::event::OptionKind::AllowOnce,
        letibot_sessionlog::event::OptionKind::AllowAlways,
        letibot_sessionlog::event::OptionKind::RejectOnce,
    ]));
    c.sync_front();
    c.key(Key::Down);
    let card = c.decision_lines(&c.open[0].clone(), 80).join("\n");
    assert!(
        card.contains("╭─ rule "),
        "an always-allow takes a rule: {card}"
    );
    assert!(
        card.contains("the rule this always-allow is written with…"),
        "{card}"
    );
}

/// The way in and round: `↑` or `tab` from the composer lands on the marked row without touching
/// the line, `tab` (or `↓`) walks the rows and then the box, `tab` (or `↓`) off the box is round to
/// the composer, and Esc on the card is the way back down with the card still up. Esc under the
/// composer's keys still puts it away.
#[test]
fn up_or_tab_goes_into_the_card_and_walks_its_rows_then_its_box_then_round() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    typed(&mut a, "half a prompt");
    assert!(!a.card_focus, "a card over a line waits");
    assert_eq!(a.key(Key::Tab), None);
    assert!(
        a.card_focus && !a.card_in_field,
        "tab lands on the marked row"
    );
    assert_eq!(
        a.input(),
        "half a prompt",
        "the line is not held: it is the operator's"
    );
    assert!(a.held_line.is_none(), "nothing was held aside");
    assert_eq!(a.sel, 0);
    assert_eq!(a.key(Key::Down), None);
    assert_eq!(a.sel, 1, "↓ walks the rows");
    assert_eq!(a.key(Key::Down), None);
    assert!(a.card_in_field, "↓ off the last row is the box");
    assert_eq!(a.key(Key::Tab), None);
    assert!(!a.card_focus, "tab off the box is round to the composer");
    assert_eq!(a.input(), "half a prompt", "and the line is still there");
    assert_eq!(a.key(Key::Tab), None);
    assert!(
        a.card_focus && !a.card_in_field,
        "back in at the marked row"
    );
    assert_eq!(a.sel, 1);
    assert_eq!(a.key(Key::Up), None);
    assert_eq!(a.sel, 0);
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.card_focus, "esc on the card is back to the prompt");
    assert_eq!(a.open.len(), 1, "and the card stays up");
    assert!(a.away.is_empty(), "nothing was put away");
    assert_eq!(a.key(Key::Up), None);
    assert!(a.card_focus, "↑ is the other way in");
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.card_focus);
    assert_eq!(
        a.key(Key::Esc),
        None,
        "esc under the composer's keys puts it away"
    );
    assert!(a.open.is_empty() && a.away.len() == 1);
    assert_eq!(a.input(), "half a prompt");
}

/// A question with nothing to choose from has only its box: `↑` or `tab` goes straight into it,
/// and nothing is focused by arrival - a bare Enter on the empty composer sends nothing.
#[test]
fn a_question_with_no_choices_is_entered_through_its_box() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "what is it called?", &[], ""),
    );
    assert!(
        !a.card_focus,
        "no rows to mark: the composer keeps the keys"
    );
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(card.contains("reply to this card…"), "{card}");
    assert!(card.contains("↑ or tab goes to the card"), "{card}");
    assert_eq!(a.key(Key::Enter), None, "a bare Enter sends nothing");
    assert_eq!(a.key(Key::Tab), None);
    assert!(a.card_focus && a.card_in_field, "straight into the box");
    assert_eq!(a.key(Key::Enter), None, "an empty box sends nothing");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("type your reply"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.open.len(), 1);
    let card = a.decision_lines(&a.open[0].clone(), 80).join("\n");
    assert!(
        card.contains("type your reply · enter sends it"),
        "the box's own hint once it has the keys: {card}"
    );
}

/// Enter in the box answers THAT card by its id, with the box's words and the three spellings a
/// reply always had - a choice's own text is that choice, a choice and `--` a note is the choice
/// with the note, `abstain` is no answer - and the composer's line, if any, is not read.
#[test]
fn enter_in_the_reply_box_answers_that_card_by_id() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked(
            "q1",
            "which database?",
            &["postgres", "sqlite", "a new one"],
            "",
        ),
    );
    typed(&mut a, "a prompt of my own");
    into_the_box(&mut a);
    typed(&mut a, "neither - split it in two");
    assert_eq!(a.card_field.text(), "neither - split it in two");
    assert_eq!(
        a.input(),
        "a prompt of my own",
        "the composer is not the card's field"
    );
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::free("neither - split it in two"),
        })
    );
    assert!(a.open.is_empty(), "answered");
    assert!(
        a.card_field.text().is_empty(),
        "the words went with the answer"
    );
    assert!(a.pending_prompts.is_empty(), "nothing went to the session");
    assert_eq!(a.input(), "a prompt of my own", "the line is where it was");

    // The other spellings, each on a fresh card (an answered id stays closed while its answer is in
    // flight): a choice's own text, a choice and its note, an abstention, and a sentence that merely
    // begins with a choice.
    for (i, (words, expect)) in [
        ("  SQLITE  ", QuestionAnswer::choosing(1)),
        (
            "sqlite -- only for the CUDA box",
            QuestionAnswer::choosing(1).with_note("only for the CUDA box"),
        ),
        ("abstain", QuestionAnswer::abstaining()),
        ("release is fine", QuestionAnswer::free("release is fine")),
    ]
    .into_iter()
    .enumerate()
    {
        let req_id = format!("q{}", i + 2);
        let mut b = attached(false);
        ask(
            &mut b,
            1,
            testing::asked(
                &req_id,
                "which database?",
                &["postgres", "sqlite", "a new one"],
                "",
            ),
        );
        into_the_box(&mut b);
        typed(&mut b, words);
        assert_eq!(
            b.key(Key::Enter),
            Some(Action::AnswerQuestion {
                req_id: req_id.clone(),
                answer: expect,
            }),
            "{words:?}"
        );
        assert!(b.open.is_empty() && b.card_field.text().is_empty());
    }
}

/// A permission's words come from the box too: the reason a deny is sent with is typed there, with
/// the deny marked, and never in the composer. A line typed under the same card is a prompt.
#[test]
fn a_denys_reason_is_typed_in_the_card_and_never_in_the_composer() {
    let mut a = attached(false);
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert_eq!(a.key(Key::Down), None, "the deny is marked");
    assert_eq!(a.key(Key::Down), None, "into the box");
    typed(&mut a, "not in prod");
    assert_eq!(a.input(), "", "the composer is not the card's field");
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(card.contains("tells the model: not in prod"), "{card}");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Answer {
            req_id: "r1".into(),
            option_id: "deny".into(),
            pattern: None,
            note: Some("not in prod".into()),
        })
    );
    assert!(a.open.is_empty());

    let mut b = attached(false);
    ask(&mut b, 1, testing::requested("r1", "rm"));
    typed(&mut b, "not in prod");
    assert_eq!(
        b.key(Key::Enter),
        Some(Action::Prompt("not in prod".into())),
        "the composer's line is a prompt"
    );
    assert_eq!(b.open.len(), 1, "and answers nothing");
}

/// A digit with the card's keys marks the permission's row and Enter answers it; a digit typed
/// with the composer's keys - a line is being typed - is text, and Enter sends the line.
#[test]
fn a_digit_with_the_card_focused_marks_its_row_and_a_typed_digit_is_text() {
    let mut a = attached(false);
    ask(&mut a, 1, testing::requested("r1", "rm"));
    assert!(a.card_focus, "over an empty composer the card has the keys");
    assert_eq!(a.key(Key::Char('2')), None);
    assert_eq!(a.sel, 1, "the digit marks the deny");
    assert_eq!(a.input(), "", "and typed nothing");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Answer {
            req_id: "r1".into(),
            option_id: "deny".into(),
            pattern: None,
            note: None,
        }),
        "enter answers the marked row"
    );

    let mut b = attached(false);
    ask(&mut b, 1, testing::requested("r1", "rm"));
    typed(&mut b, "build 2");
    assert_eq!(b.input(), "build 2");
    assert_eq!(b.sel, 0, "no digit moved the mark");
    assert_eq!(b.key(Key::Enter), Some(Action::Prompt("build 2".into())));
    assert_eq!(b.open.len(), 1);
}

/// The bar and the card say which field an Enter answers: `answering: <title>` with the card's keys,
/// `prompt` with the composer's - one spelling on the card and on the bar.
#[test]
fn the_bar_and_the_card_say_which_field_has_the_keys() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    let bar = a.hint_bar(240);
    assert!(bar.contains("answering: which branch?"), "{bar}");
    assert!(bar.contains("enter answers"), "{bar}");
    assert!(bar.contains("esc: prompt"), "{bar}");
    assert!(
        !bar.contains("puts it away"),
        "esc does not put it away here: {bar}"
    );
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(card.contains("answering: which branch?"), "{card}");
    assert!(!card.contains("puts it away"), "{card}");

    typed(&mut a, "x");
    let bar = a.hint_bar(240);
    assert!(bar.contains("prompt · ↑ or tab goes to the card"), "{bar}");
    assert!(bar.contains("puts it away"), "{bar}");
    assert!(!bar.contains("answering:"), "{bar}");
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(
        card.contains("prompt · ↑ or tab goes to the card"),
        "{card}"
    );
    assert!(card.contains("puts it away"), "{card}");

    a.key(Key::Backspace);
    assert!(
        a.card_focus,
        "backspaced to nothing: the card has the keys again"
    );
    a.key(Key::Down);
    a.key(Key::Down);
    let bar = a.hint_bar(240);
    assert!(
        bar.contains("answering: which branch?")
            && bar.contains("type your reply")
            && bar.contains("enter sends it"),
        "the box's keys: {bar}"
    );
}

/// A click on a row marks it and gives the card the keys; a click on the box gives the box the
/// keys; a click anywhere else is the composer's again, and the words stay in the box.
#[test]
fn a_click_on_a_row_or_the_box_focuses_it_and_a_click_elsewhere_is_the_prompts() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    typed(&mut a, "a line");
    let frame = a.screen(100, 30);
    let row_of = |needle: &str| {
        frame
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} is drawn:\n{}", frame.join("\n"))) as u16
    };
    let release = row_of("release");
    let box_row = row_of("reply to this card");
    let composer = row_of("a line");
    assert_eq!(a.key(Key::Click { x: 6, y: release }), None);
    assert!(a.card_focus && !a.card_in_field, "the row has the keys");
    assert_eq!(a.sel, 1, "the click marked the row it hit");
    assert_eq!(a.input(), "a line");
    assert_eq!(a.key(Key::Click { x: 6, y: box_row }), None);
    assert!(a.card_focus && a.card_in_field, "the box has the keys");
    typed(&mut a, "release-1.4");
    assert_eq!(a.card_field.text(), "release-1.4");
    assert_eq!(a.input(), "a line", "the composer's line is untouched");
    assert_eq!(a.key(Key::Click { x: 6, y: composer }), None);
    assert!(
        !a.card_focus,
        "a click away from the card is the composer's"
    );
    assert_eq!(
        a.card_field.text(),
        "release-1.4",
        "the words stay in the box for the next visit"
    );
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Prompt("a line".into())),
        "Enter is the prompt's again, and the box's words are not sent"
    );
    assert_eq!(a.open.len(), 1, "the card is still waiting");
}

/// The caret is the affordance: while the box has the keys it sits on the box's text row, past the
/// wall, and not in the composer under it.
#[test]
fn the_caret_sits_in_the_reply_box_while_it_has_the_keys() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main"], ""),
    );
    let frame = a.screen(100, 30);
    let (composer_row, _) = a.cursor().expect("a caret");
    let box_row = frame
        .iter()
        .position(|l| l.contains("reply to this card"))
        .expect("the box is drawn");
    assert_ne!(
        composer_row, box_row,
        "the composer and the box are two rows"
    );
    into_the_box(&mut a);
    let frame = a.screen(100, 30);
    let (row, col) = a.cursor().expect("a caret");
    assert_eq!(row, box_row, "the caret moved up into the box");
    assert!(col >= 4, "past the wall and the lead: {col}");
    assert!(
        frame[row].contains("│ › reply to this card"),
        "{:?}",
        frame[row]
    );
}

/// The box's words are the card's: Esc back to the prompt keeps them, putting the card away keeps
/// them with it, alt-a brings both back with the box focused, and a card the daemon settles under a
/// reply being typed takes its words with it and says so.
#[test]
fn the_words_in_the_box_go_with_the_card_and_come_back_with_it() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "what is it called?", &[], ""),
    );
    assert_eq!(a.key(Key::Up), None, "no rows: straight into the box");
    assert!(a.card_in_field);
    typed(&mut a, "duckdb");
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.card_focus, "back to the prompt");
    assert_eq!(a.card_field.text(), "duckdb", "the words stay in the box");
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.open.is_empty(), "put away");
    assert_eq!(a.away[0].draft, "duckdb", "with its words");
    assert!(
        a.card_field.text().is_empty(),
        "the box belongs to the front card"
    );
    assert_eq!(a.key(Key::AltA), None);
    assert_eq!(a.open[0].req_id, "q1");
    assert!(a.card_focus && a.card_in_field, "alt-a opens it in its box");
    assert_eq!(a.card_field.text(), "duckdb");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::free("duckdb"),
        })
    );

    let mut b = attached(false);
    ask(
        &mut b,
        1,
        testing::asked("q1", "how many workers?", &["4"], ""),
    );
    into_the_box(&mut b);
    typed(&mut b, "16");
    ask(&mut b, 2, testing::answered("q1", "4"));
    assert!(b.open.is_empty(), "the question closed under the fingers");
    assert!(b.card_field.text().is_empty(), "its words went with it");
    assert!(
        b.notice
            .as_deref()
            .unwrap_or("")
            .contains("reply box was cleared"),
        "{:?}",
        b.notice
    );
    assert_eq!(b.key(Key::Enter), None, "and nothing is sent");
}

/// A row's Enter does not drop the words in the box: with a reply typed, Enter on a row says so and
/// answers nothing until the reply is sent from the box or cleared there with ctrl-c.
#[test]
fn a_rows_enter_does_not_drop_the_words_in_the_box() {
    let mut a = attached(false);
    ask(
        &mut a,
        1,
        testing::asked("q1", "which branch?", &["main", "release"], ""),
    );
    a.key(Key::Down);
    a.key(Key::Down);
    typed(&mut a, "neither");
    assert_eq!(a.key(Key::Up), None, "back up to the last row");
    assert!(!a.card_in_field);
    assert_eq!(a.key(Key::Enter), None, "the row is held");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or("")
            .contains("reply box has words"),
        "{:?}",
        a.notice
    );
    assert_eq!(a.open.len(), 1);
    assert_eq!(a.key(Key::Down), None);
    assert_eq!(a.key(Key::CtrlC), None, "ctrl-c in the box clears it");
    assert!(a.card_field.text().is_empty());
    assert!(a.card_in_field, "and the keys stay in the box");
    assert_eq!(
        a.key(Key::CtrlC),
        None,
        "ctrl-c on an empty box is the way to the prompt"
    );
    assert!(!a.card_focus);
    assert_eq!(a.open.len(), 1, "never the quit pair's first press");
    assert!(!a.quit_card);
    a.key(Key::Up);
    assert_eq!(a.sel, 1, "back in on the marked row");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::AnswerQuestion {
            req_id: "q1".into(),
            answer: QuestionAnswer::choosing(1),
        }),
        "the row answers once the box is clear"
    );
}

/// A board question another seat asked is headed by whose it is, above the question, and is not
/// drawn as a subagent's call; this session's own question carries no such header.
#[test]
fn a_board_question_is_headed_by_the_seat_that_asked() {
    let mut a = attached(false);
    seat_question(&mut a, 1);
    let card = a.decision_lines(&a.open[0].clone(), 100).join("\n");
    assert!(card.contains("board question from cc@artifacts"), "{card}");
    assert!(
        !card.contains("a subagent's call"),
        "a board question is not a call: {card}"
    );
    let at = |s: &str| {
        card.find(s)
            .unwrap_or_else(|| panic!("{s} missing:\n{card}"))
    };
    assert!(
        at("board question from") < at("letibot release hint is up"),
        "the header is above the question:\n{card}"
    );
    assert!(
        a.hint_bar(240)
            .contains("answering: letibot release hint is up"),
        "{}",
        a.hint_bar(240)
    );

    let mut b = attached(false);
    ask(
        &mut b,
        1,
        testing::asked("q1", "which branch?", &["main"], ""),
    );
    let own = b.decision_lines(&b.open[0].clone(), 100).join("\n");
    assert!(!own.contains("board question"), "{own}");
}
