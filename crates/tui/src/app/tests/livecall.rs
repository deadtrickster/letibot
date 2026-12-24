//! A call the turn is still drawing is a door, in both shapes it is drawn in: the counter at the
//! rungs that hide the working, and the card at the rungs that show it. Both are one rule - what
//! the frame draws for a call is a door to that call, at the columns the frame drew it in.

use super::*;

/// A turn one round deep: the operator asked, the model narrated, one call is out and has not
/// returned. Nothing of the call is a transcript row - that is the state the counter has no run
/// under it.
fn a_call_in_flight(name: &str) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a.apply(ServerFrame::Event(env(2, testing::appended("s.0", "user"))));
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "run the tests".into(),
                }],
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        4,
        testing::appended("s.1", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        5,
        SessionEvent::TranscriptContent {
            item_id: "s.1".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "running them now:".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c0".into(),
                    name: name.into(),
                    arguments: "{\"command\": \"cargo test\"}".into(),
                }],
                truncated: false,
            }),
        },
    )));
    a.apply(ServerFrame::Event(env_at(
        6,
        1_100,
        testing::proposed("t1", "c0", name),
    )));
    a.apply(ServerFrame::Event(env_at(
        7,
        1_200,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c0".into(),
            name: name.into(),
            access: Default::default(),
            holds: None,
        },
    )));
    a.invalidate_history();
    a
}

/// The change a finished `edit` hands back - one line rewritten.
fn a_change() -> letibot_sessionlog::event::ToolEdit {
    letibot_sessionlog::event::ToolEdit {
        path: "a.rs".into(),
        before: "one\ntwo\nthree\n".into(),
        after: "one\nTWO\nthree\n".into(),
        before_start: 1,
        after_start: 1,
        before_lines: 3,
        created: false,
        truncated: false,
        after_lines: 3,
        note: String::new(),
    }
}

/// The call, finished, with a change on it - and its row NOT yet in the transcript, which is the
/// state a round of several calls is in for the whole of the round: the result rows are appended
/// only after every call in it has run.
fn a_finished_change() -> App {
    let mut a = a_call_in_flight("edit");
    a.apply(ServerFrame::Event(env_at(
        8,
        2_000,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c0".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 25,
            full_bytes: 25,
            spill: None,
            repairs: 0,
            edits: vec![a_change()],
        },
    )));
    a.invalidate_history();
    a
}

/// Where `needle` starts on the screen, as (x, y) in terminal cells.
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

/// The marker clause drawn on screen row `y` - a `MarkerHit`'s `y` is a row of the window and
/// the conversation starts below the header, so the two are not the same number (the shift every
/// `*_rows` record gets in `main_area`).
fn clause_on(a: &App, y: u16) -> Option<&crate::app::runclick::MarkerHit> {
    let top = a
        .hits
        .iter()
        .find(|h| h.target == Target::Conversation)?
        .rect
        .y;
    a.marker_rows.iter().find(|m| m.y == usize::from(y) - top)
}

/// The counter with nothing under it is a door: a clause's run was resolved by finding the first
/// hidden row at or after it, and the work in flight has no row, so the record was empty and a
/// click fell through the conversation and answered nothing.
#[test]
fn the_counter_of_a_call_with_no_row_under_it_opens_the_calls() {
    let mut a = a_call_in_flight("bash");
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "tool call");
    // The record the click is answered from: the clause, on the row it was drawn on.
    let clause = clause_on(&a, y).unwrap_or_else(|| {
        panic!(
            "the counter is drawn and not in the click map: {:?}",
            a.marker_rows
        )
    });
    assert_eq!(clause.show, Some(Show::Tools), "the clause names the calls");
    assert_eq!(
        clause.run,
        crate::app::runclick::LIVE_RUN,
        "nothing hidden under it, so the run it stands for is the work in flight"
    );
    // And the click opens that work: the card the rung was hiding, and the way out of it.
    a.key(Key::Click { x: x + 1, y });
    let open = a.screen(120, 30).join("\n");
    assert!(
        open.contains("Running"),
        "the panel is empty while the call runs:\n{open}"
    );
    assert!(
        open.contains("esc folds the run back"),
        "the panel names no way out:\n{open}"
    );
}

/// A click on the counter lands where the counter is drawn: a clause's columns are the row's own,
/// a click's `x` is a terminal cell, and the gutter is padded onto every row after composing, so a
/// record built without it sits two columns left of what was drawn.
#[test]
fn the_counters_columns_are_the_cells_it_was_drawn_in() {
    let mut a = a_call_in_flight("bash");
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (_, y) = find(&screen, "tool call");
    let clause = clause_on(&a, y)
        .cloned()
        .expect("the clause is in the click map");
    let gutter = App::gutter(120);
    // The words the record covers are the words on the glass: `tool call`, less the count's own
    // `1 ` in front of it.
    let cells: String = crate::app::keyhints::cells(&screen[y as usize])
        .into_iter()
        .collect();
    let drawn = &cells[clause.from + gutter..clause.to + gutter];
    assert_eq!(drawn, "1 tool call", "the record is not on its own words");
    // The LAST column of the clause is inside it - the click that could fall off the end.
    let mut b = a_call_in_flight("bash");
    b.visibility = Visibility::of(Profile::CONVERSATION);
    b.invalidate_history();
    b.screen(120, 30);
    b.key(Key::Click {
        x: (clause.to + gutter - 1) as u16,
        y,
    });
    assert!(
        b.payload_sel.is_some(),
        "a click on the clause's last column opens nothing"
    );
    // And the two cells the gutter put in front of it are not the clause.
    let mut c = a_call_in_flight("bash");
    c.visibility = Visibility::of(Profile::CONVERSATION);
    c.invalidate_history();
    c.screen(120, 30);
    c.key(Key::Click {
        x: (clause.from + gutter - 1) as u16,
        y,
    });
    assert!(
        c.payload_sel.is_none(),
        "the cell before the clause is the clause"
    );
}

/// The card is a target, and it says what it cannot open: the head had no rectangle for a card,
/// and a call that has not returned has no body to open (`ToolFinished` carries digests and byte
/// counts, never a payload), so the head says that instead of doing nothing.
#[test]
fn a_running_calls_card_is_a_target_and_says_there_is_nothing_yet() {
    let mut a = a_call_in_flight("bash");
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "Running");
    assert!(
        a.call_rows
            .iter()
            .any(|(r, id)| *r == y as usize && id == "c0"),
        "the card is drawn and not in the click map: {:?}",
        a.call_rows
    );
    assert!(
        a.hits.iter().any(|h| h.target == Target::LiveCall),
        "and it is a target on the frame: {:?}",
        a.hits
    );
    a.key(Key::Click { x: x + 1, y });
    assert!(a.diff_popup.is_none(), "there is nothing to open yet");
    assert_eq!(
        a.notice.as_deref(),
        Some(
            "nothing to open yet — `bash` is still running, and a call's body arrives when it \
             returns"
        ),
        "the row does not say why the click opened nothing"
    );
}

/// A running digest's card is a door, not a wall (R450): the hand already shows over every row
/// of the card, so the click has to act - the part reader reading now opens, the same act a
/// click on the child's own row gives. Before the fix the click said "nothing to open yet".
#[test]
fn a_click_on_a_running_digests_card_opens_its_part_reader() {
    let mut a = a_call_in_flight("digest");
    // A part reader is up and reading, as the daemon publishes it: the child `digest` starts per
    // part, under the slug its task spec gives every helper.
    a.apply(ServerFrame::Event(env(
        8,
        SessionEvent::Subagent {
            subagent_id: "s-part".into(),
            state: "running".into(),
            prompt: "read part 2 of 3 of the digest".into(),
            role: "researcher".into(),
            task: "read part 2 of 3 of the digest".into(),
            model: String::new(),
            answer: None,
            slug: "read-part-2-of-3".into(),
        },
    )));
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "digest");
    assert!(
        a.call_rows
            .iter()
            .any(|(r, id)| *r == y as usize && id == "c0"),
        "the row found is the digest's card, not something else: {:?}",
        a.call_rows
    );
    assert_eq!(
        a.key(Key::Click { x: x + 1, y }),
        Some(Action::Switch("s-part".into())),
        "the click on a running digest opens the reader reading now, not a sentence"
    );
}

/// R450's rule, said generally (R457): the hand over a live card is a promise that the click acts.
/// A call that is merely running answers a click with one sentence - its body arrives when it
/// returns - so its card keeps no hand, while a running `digest` with a part reader reading now
/// opens that reader and keeps the hand. The wall's sentence is unchanged either way: the card is
/// still a target, and still says why it opened nothing (`a_running_calls_card_is_a_target_and_says_there_is_nothing_yet`).
#[test]
fn the_hand_over_a_live_card_is_where_the_click_acts() {
    let mut a = a_call_in_flight("bash");
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "Running");
    a.key(Key::Hover { x: x + 1, y });
    a.screen(120, 30);
    assert_ne!(
        a.take_pointer(),
        Some(true),
        "a card whose click only says a sentence keeps no hand"
    );
    // The digest is the other case: the part reader reading now is a door, and R450 built it.
    let mut d = a_call_in_flight("digest");
    d.apply(ServerFrame::Event(env(
        8,
        SessionEvent::Subagent {
            subagent_id: "s-part".into(),
            state: "running".into(),
            prompt: "read part 2 of 3 of the digest".into(),
            role: "researcher".into(),
            task: "read part 2 of 3 of the digest".into(),
            model: String::new(),
            answer: None,
            slug: "read-part-2-of-3".into(),
        },
    )));
    d.visibility = Visibility::of(Profile::NORMAL);
    d.invalidate_history();
    let screen = d.screen(120, 30);
    let (x, y) = find(&screen, "digest");
    d.key(Key::Hover { x: x + 1, y });
    d.screen(120, 30);
    assert_eq!(
        d.take_pointer(),
        Some(true),
        "a running digest with a reader up keeps the hand: the click switches to it"
    );
}

/// A card carrying a change opens exactly what the same call's row opens: the popup a click on
/// the card leaves is the popup a click on the landed row leaves.
#[test]
fn a_cards_change_opens_the_popup_its_landed_row_opens() {
    let mut a = a_finished_change();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "Edited");
    a.key(Key::Click { x: x + 1, y });
    let card_body = a
        .diff_popup
        .as_ref()
        .and_then(|p| match &p.body {
            crate::app::diff_popup::PopupBody::Change(f) => Some(f.clone()),
            _ => None,
        })
        .expect("the card's click opens its change");
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none());
    // The round returns and the row lands, with the same change on it.
    a.apply(ServerFrame::Event(env(
        9,
        testing::appended("s.2", "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        10,
        SessionEvent::TranscriptContent {
            item_id: "s.2".into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c0".into(),
                name: "edit".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: String::new(),
                edits: vec![a_change()],
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
    a.invalidate_history();
    a.screen(120, 30);
    let (y, _) = a
        .file_rows
        .first()
        .cloned()
        .expect("the landed row is a place a click opens");
    a.key(Key::Click { x: 10, y: y as u16 });
    let row_body = a
        .diff_popup
        .as_ref()
        .and_then(|p| match &p.body {
            crate::app::diff_popup::PopupBody::Change(f) => Some(f.clone()),
            _ => None,
        })
        .expect("the row's click opens its change");
    assert_eq!(
        card_body, row_body,
        "the card and its row open different things"
    );
}

/// One rule for the rows that change shape while they are live - the record is keyed by the
/// CALL and not by the card's words, so the target survives the card going from `Running` to
/// `Ran`, and a click after the change still answers about the same call.
#[test]
fn the_target_follows_the_call_and_not_its_words() {
    let mut a = a_call_in_flight("bash");
    a.visibility = Visibility::of(Profile::NORMAL);
    a.invalidate_history();
    let screen = a.screen(120, 30);
    let (x, y) = find(&screen, "Running");
    assert!(a.call_rows.iter().any(|(r, _)| *r == y as usize));
    // The call finishes and the card now says `Ran` - a different string on the same row.
    a.apply(ServerFrame::Event(env_at(
        8,
        2_000,
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c0".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 25,
            full_bytes: 25,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        },
    )));
    a.invalidate_history();
    let after = a.screen(120, 30);
    let (x2, y2) = find(&after, "Ran");
    assert!(
        a.call_rows
            .iter()
            .any(|(r, id)| *r == y2 as usize && id == "c0"),
        "the record follows the call to its new words: {:?}",
        a.call_rows
    );
    // And the click answers about the call, not about a row that no longer says `Running`.
    a.key(Key::Click { x: x2 + 1, y: y2 });
    assert_eq!(
        a.notice.as_deref(),
        Some("nothing to open — `bash` changed no file"),
        "a click on the finished card says nothing"
    );
    let _ = (x, y);
}
