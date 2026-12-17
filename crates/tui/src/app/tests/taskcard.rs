//! A finished subagent's line is a door to that child. The line stays what it was - one line per
//! settlement, the glance - and the click becomes the dive: `Act::Switch`, so the child's
//! conversation is on the screen and `esc` comes back up to the parent. The popup is still `alt-n`.

use super::redcard::{holds, popup_text};
use super::*;

/// A settlement of one child, as `harnessd`'s `subagent_notice` writes it for a session's own
/// children (`TASK_CLOSING` and all): the label the child was started under, its state, its
/// answer, and the promise to the model.
const ONE: &str = "[task] a subagent you started has finished:\n  - `fix-login · s-sub-1` done: all \
                   green\nFull answer: `task_result` task=\"s-sub-1\".";

/// Two children in one wake - two lines, and each is its own child's.
const TWO: &str = "[task] 2 subagents you started have finished:\n  - `fix-login · s-sub-1` done: all \
                   green\n  - `audit · s-sub-2` failed: the cap is spent\nFull answer: \
                   `task_result` task=\"s-sub-1\", task=\"s-sub-2\".";

/// The same settlement for a child that failed - reading *why* it failed is exactly what its
/// own session holds, so a failure is the case the switch matters most in.
const FAILED: &str = "[task] a subagent you started has finished:\n  - `fix-login · s-sub-1` failed: \
                      the cap is spent before the first read\nFull answer: `task_result` \
                      task=\"s-sub-1\".";

/// A head in `s`, holding the daemon's list of its own two children, with `text` as the one row
/// the session spoke in the operator's place.
fn with_settlement(text: &str) -> App {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    shell_row(
        &mut a,
        1,
        "s.0",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        },
    );
    a
}

/// The screen row the settlement's line was drawn on, and the child the frame recorded for it.
fn drawn(a: &mut App) -> (usize, String) {
    let screen = a.screen(160, 30);
    let (y, k) = *a
        .task_rows
        .first()
        .unwrap_or_else(|| panic!("no settlement row was recorded:\n{}", screen.join("\n")));
    (y, a.task_switches[k].clone())
}

/// The line records the child it is about, as data - the id is carried out of the fold that
/// drew the line, so a click never has to read the row back to find out which child it is for.
#[test]
fn a_settlements_line_records_the_child_it_names() {
    let mut a = with_settlement(ONE);
    let screen = a.screen(160, 30);
    let joined = screen.join("\n");
    assert!(
        joined.contains("Agent fix-login"),
        "the premise: the line names the child by its label: {joined}"
    );
    assert_eq!(a.task_rows.len(), 1, "{:?}", a.task_rows);
    assert_eq!(
        a.task_switches,
        vec!["s-sub-1".to_string()],
        "the id the notice's bullet names, carried as data"
    );
    // And the row is still a notice - its text is the daemon's, and `alt-n` opens it whole.
    assert_eq!(a.notice_rows.len(), 1, "{:?}", a.notice_rows);
    assert_eq!(newest_notice(&mut a), ONE);
}

/// A click goes to the child's session, not to a popup of the notice the model already read.
#[test]
fn a_click_on_the_line_switches_to_the_child() {
    let mut a = with_settlement(ONE);
    let (y, child) = drawn(&mut a);
    assert_eq!(child, "s-sub-1");
    assert_eq!(
        a.key(Key::Click { x: 10, y: y as u16 }),
        Some(Action::Switch("s-sub-1".into())),
        "the click asks the child's own view door, as Enter on its row does"
    );
    assert!(
        a.diff_popup.is_none(),
        "the click opened the popup instead of the child's conversation"
    );
}

/// Esc comes back up - a switch from a card is not a one-way door, because it is the same
/// door `ctrl-s` uses: the child's `parent_session_id` is what the head reads.
#[test]
fn esc_comes_back_to_the_session_the_card_was_in() {
    let mut a = with_settlement(ONE);
    let (y, _) = drawn(&mut a);
    assert_eq!(
        a.key(Key::Click { x: 10, y: y as u16 }),
        Some(Action::Switch("s-sub-1".into()))
    );
    // The switch answered: this head is now seated in the child, with the same list in hand.
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    assert_eq!(
        a.key(Key::Esc),
        Some(Action::Switch("s".into())),
        "esc goes up to the parent, as it does from the session list"
    );
}

/// Two children in one wake are two doors - each line names its own child, and a click on
/// one does not go to the other.
#[test]
fn each_childs_line_switches_to_that_child() {
    let mut a = with_settlement(TWO);
    let screen = a.screen(160, 30);
    let joined = screen.join("\n");
    assert!(joined.contains("Agent fix-login"), "{joined}");
    assert!(joined.contains("Agent audit"), "{joined}");
    assert_eq!(
        a.task_switches,
        vec!["s-sub-1".to_string(), "s-sub-2".to_string()]
    );
    let rows = a.task_rows.clone();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let (first, _) = rows[0];
    assert_eq!(
        a.key(Key::Click {
            x: 10,
            y: first as u16
        }),
        Some(Action::Switch("s-sub-1".into()))
    );
    let (second, _) = rows[1];
    assert_eq!(
        a.key(Key::Click {
            x: 10,
            y: second as u16
        }),
        Some(Action::Switch("s-sub-2".into())),
        "the second line is the second child's"
    );
}

/// A child that failed switches too - its session is where the reason it failed is.
#[test]
fn a_failed_childs_line_switches_to_it() {
    let mut a = with_settlement(FAILED);
    let screen = a.screen(160, 30);
    assert!(
        screen.join("\n").contains("failed: the cap is spent"),
        "the premise: the line says it failed"
    );
    let (y, child) = drawn(&mut a);
    assert_eq!(child, "s-sub-1");
    assert_eq!(
        a.key(Key::Click { x: 10, y: y as u16 }),
        Some(Action::Switch("s-sub-1".into()))
    );
    assert!(a.diff_popup.is_none());
}

/// A child the store holds and this daemon does NOT (the list says `live: false`): the click, like
/// Enter on the row (R558), opens the child's PAGE and asks the daemon nothing - a look may not
/// reopen a session. The reopen is the pane's `O`, pinned by
/// `the_closed_childs_page_holds_the_answer_and_reopen_opens_the_store`; the LIST's own door
/// (`switch_to`, the picker) still takes the store door, which the control below keeps.
#[test]
fn a_finished_child_click_lands_on_its_page_and_the_lists_door_still_resumes() {
    let mut a = app();
    let mut child = brief("s-sub-1", "find the bug in the reader", false);
    child.parent_session_id = Some("s".into());
    child.live = false;
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false), child],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: ONE.into() }],
        },
    );
    let (y, child) = drawn(&mut a);
    assert_eq!(child, "s-sub-1");
    assert_eq!(
        a.key(Key::Click { x: 10, y: y as u16 }),
        None,
        "a click asked the store door for a child the daemon's own list says it does not hold"
    );
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "the click left the person nowhere: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert!(a.diff_popup.is_none());
    // A settlement line is a CHILD's row, so its door is quiet - see
    // `enter_on_a_child_the_list_says_is_not_live_says_nothing_on_the_way`. The control belongs to a
    // door that reads the list and finds nothing holding the row: that one may say so, and does.
    let mut b = app();
    let mut fresh = brief("s-sub-1", "find the bug in the reader", false);
    fresh.parent_session_id = Some("s".into());
    fresh.live = false;
    fresh.stored_items = 40;
    b.apply(hello(
        "s",
        vec![brief("s", "parent", false), fresh],
        Hub::new("s").snapshot(),
    ));
    assert_eq!(
        b.switch_to("s-sub-1".into()),
        Some(Action::ResumeSession("s-sub-1".into())),
        "the list's door is the store door for a row it does not hold"
    );
    assert!(
        b.notice
            .clone()
            .unwrap_or_default()
            .contains("resuming find the bug in the reader from the store"),
        "the list's door went quiet about its own act: {:?}",
        b.notice
    );
}

/// Clicking a shadow offer while its shadow session is not held shows the offer's details and
/// reads the shadow's stored transcript, without a resume, a switch or any signal (R584).
#[test]
fn a_click_on_a_shadow_offer_shows_its_details_and_reads_the_stored_transcript() {
    let mut a = app();
    let mut shadow = brief("s-w-shadow", "shadow · turn_end on", false);
    shadow.live = false;
    shadow.parent_session_id = Some("s".into());
    shadow.origin = letibot_sessionlog::SessionOrigin::Shadow;
    shadow.role = letibot_sessionlog::SHADOW_SEAT.into();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false), shadow],
        Hub::new("s").snapshot(),
    ));
    let body = "shadow suggests saving a note:\n\nTeardown exposed a helper bug: custom unit \
                names were not reused during stop.\n\nquoted from the operator at 18:46 UTC (row 4)\
                \n\nshadow session: s-w-shadow";
    shell_row(
        &mut a,
        1,
        "s.0",
        "offer",
        TranscriptItem::Offer {
            kind: letibot_transcript::OfferKind::Shadow,
            title: "shadow suggests saving a note: Teardown exposed a helper bug".into(),
            body: body.into(),
        },
    );
    let _ = a.take_actions();
    let screen = a.screen(160, 30);
    let y = screen
        .iter()
        .position(|l| l.contains("Teardown exposed"))
        .unwrap_or_else(|| panic!("the offer row is drawn:\n{}", screen.join("\n")));
    assert_eq!(
        a.key(Key::Click { x: 10, y: y as u16 }),
        None,
        "the click must not switch, resume or signal the shadow session"
    );
    let actions = a.take_actions();
    assert!(
        actions.iter().all(|x| !matches!(
            x,
            Action::ResumeSession(_)
                | Action::Switch(_)
                | Action::Interrupt(_)
                | Action::StopDaemon
        )),
        "a look sent a signal or reopened the session: {actions:?}"
    );
    assert!(
        actions
            .iter()
            .any(|x| matches!(x, Action::Peek(id) if id == "s-w-shadow")),
        "the popup should read the shadow's transcript read-only: {actions:?}"
    );
    let shown = popup_text(&mut a);
    assert!(
        holds(&shown, "Teardown exposed a helper bug"),
        "the offer row's details did not show:\n{shown}"
    );
    assert!(
        holds(&shown, "shadow session: s-w-shadow"),
        "the offer row's own text did not show whole:\n{shown}"
    );
    // The daemon answers the read-only peek from the store, even though no hub is held.
    let mut snap = Hub::new("s-w-shadow").snapshot();
    snap.items = vec![letibot_sessionlog::view::SnapshotItem {
        citations: Vec::new(),
        item_id: "s-w-shadow.0".into(),
        kind: "offer".into(),
        ledger_head: "beef".into(),
        ts: 0,
        item: Some(TranscriptItem::Offer {
            kind: letibot_transcript::OfferKind::Shadow,
            title: "turn_end · none · nothing owed".into(),
            body: "turn_end checked the promise".into(),
        }),
    }];
    a.apply(ServerFrame::Peeked {
        session_id: "s-w-shadow".into(),
        dropped: 0,
        events: vec![],
        snapshot: Some(Box::new(snap)),
    });
    let shown = popup_text(&mut a);
    assert!(
        holds(&shown, "turn_end · none · nothing owed"),
        "the shadow's stored transcript did not join the details:\n{shown}"
    );
    assert!(a.child_page.is_none(), "a look opened a child page");
    assert!(a.sub_out.is_none(), "a look opened another session's pane");
    assert!(!shown.contains("no such session"), "{shown}");
    // A daemon that cannot read the shadow at all says so plainly, never `no such session`.
    assert_eq!(a.key(Key::Esc), None);
    let screen = a.screen(160, 30);
    let y = screen
        .iter()
        .position(|l| l.contains("Teardown exposed"))
        .expect("the offer row is still drawn");
    a.key(Key::Click { x: 10, y: y as u16 });
    let _ = a.take_actions();
    a.apply(ServerFrame::Rejected {
        client_request_id: "peek:s-w-shadow".into(),
        reason: "no such session \"s-w-shadow\"".into(),
        expected_seq: 0,
        actual_seq: 4,
    });
    let shown = popup_text(&mut a);
    assert!(
        holds(&shown, "not live and has no stored transcript"),
        "the refusal did not say plainly what was unavailable:\n{shown}"
    );
    assert!(!shown.contains("no such session"), "{shown}");
}

/// A child this head can no longer name keeps the popup - a card whose subagent is gone is
/// not a switch to nothing. The same notice drawn by a head that does not hold the child.
#[test]
fn a_card_whose_child_is_gone_keeps_the_popup() {
    let mut a = app();
    // The daemon's list holds this session and no child of it at all.
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: ONE.into() }],
        },
    );
    let screen = a.screen(160, 30);
    assert_eq!(
        a.task_rows.len(),
        0,
        "a row whose child is gone is not a switch: {}\n{:?}",
        screen.join("\n"),
        a.task_rows
    );
    let (y, _) = a.notice_rows[0];
    a.key(Key::Click { x: 10, y: y as u16 });
    assert!(
        a.diff_popup.is_some(),
        "the click is the popup it always was"
    );
    assert!(
        holds(&popup_text(&mut a), "Full answer: `task_result`"),
        "the popup is the whole notice, the sentence the line does not draw included"
    );
}
