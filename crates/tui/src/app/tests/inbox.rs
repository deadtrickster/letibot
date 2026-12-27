//! The inbox (`alt-w`): what waits on the operator across the box, read from head-api's one
//! list - a row per item, Enter opens the place its `target` names, and with no head-api the
//! screen says so rather than listing nothing (`docs/design/attention-inbox.md`).

use super::*;
use crate::app::inbox::{InboxItem, InboxList};
use crate::app::todos::AwayCard;
use letibot_wire::attention::Target;
use std::sync::Arc;

fn item(kind: &str, _id: &str, title: &str, body: &str, target: Target) -> InboxItem {
    InboxItem {
        kind: kind.into(),
        age_ms: None,
        title: title.into(),
        body: body.into(),
        from: String::new(),
        target,
    }
}

fn list(items: Vec<InboxItem>) -> InboxList {
    InboxList {
        items,
        errors: Vec::new(),
        as_of_ms: 0,
    }
}

/// A head whose inbox is answered by `list`: no network, the way the reach probe is answered.
fn inbox_of(items: Vec<InboxItem>) -> App {
    let mut a = app();
    a.session_id = "s".into();
    let list = std::sync::Arc::new(list(items));
    a.inbox.source = Arc::new(move || Ok((*list).clone()));
    a
}

/// Open the inbox the way the loop does: the key, then the read `Driver::tick` collects.
fn opened(a: &mut App) {
    a.key(Key::AltW);
    settle(a);
}

fn settle(a: &mut App) {
    letibot_sessionlog::testing::wait_until("the inbox read", || {
        a.poll_inbox();
        a.inbox.job.is_none()
    });
}

/// `alt-w` opens the list and `alt-w` closes it; a row per item says its kind, its age, its
/// title and who it is from, oldest first.
#[test]
fn alt_w_opens_the_inbox_with_one_row_per_item_and_their_ages() {
    let mut card = item(
        "card",
        "card:r1",
        "bash: cargo test",
        "cargo test -p letibot-tui",
        Target::card("s", "r1", "lab2x1"),
    );
    card.age_ms = Some(2 * 60_000 + 5_000);
    card.from = "fix the gate".into();
    let mut blocker = item(
        "blocker",
        "blocker:host:9",
        "cc@box is blocked",
        "the gate needs a key",
        Target::blocker("host", 9, "lab2x1"),
    );
    blocker.age_ms = Some(30_000);
    blocker.from = "cc@box".into();
    let mut a = inbox_of(vec![card, blocker]);
    assert_eq!(a.top_surface(), None);
    opened(&mut a);
    assert_eq!(a.top_surface(), Some(Surface::Inbox));
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("waiting on you"), "{screen}");
    assert!(screen.contains("2 items"), "{screen}");
    for needle in ["card", "2m05s", "bash: cargo test", "fix the gate"] {
        assert!(
            screen.contains(needle),
            "the card's row says {needle:?}: {screen}"
        );
    }
    for needle in [
        "blocker",
        "30s",
        "cc@box is blocked",
        "the gate needs a key",
    ] {
        assert!(
            screen.contains(needle),
            "the blocker's row says {needle:?}: {screen}"
        );
    }
    let card_at = screen.find("bash: cargo test").unwrap();
    let blocker_at = screen.find("cc@box is blocked").unwrap();
    assert!(card_at < blocker_at, "oldest first: {screen}");

    a.key(Key::AltW);
    assert_eq!(a.top_surface(), None, "the same key closes it");
}

/// Enter on a card of THIS session puts that card in front: a question put away with Esc comes
/// back, and the screen closes.
#[test]
fn enter_on_a_card_of_this_session_puts_it_in_front() {
    use letibot_sessionlog::event::OptionKind;
    let mut a = inbox_of(vec![item(
        "card",
        "card:r1",
        "edit a file",
        "write src/lib.rs",
        Target::card("s", "r1", "lab2x1"),
    )]);
    let mut d = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    d.req_id = "r1".into();
    a.away.push(AwayCard {
        session_id: "s".into(),
        decision: d,
        draft: String::new(),
        sel: 0,
        in_field: false,
    });
    opened(&mut a);
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(a.top_surface(), None, "the screen closed");
    assert_eq!(a.open[0].req_id, "r1", "the card is in front");
    assert!(a.away.is_empty());
}

/// Enter on a card of another session of this daemon switches to it: its snapshot carries the
/// open decision.
#[test]
fn enter_on_another_sessions_card_switches_to_it() {
    let mut a = inbox_of(vec![item(
        "card",
        "card:r2",
        "bash: cargo test",
        "",
        Target::card("s-other", "r2", "lab2x1"),
    )]);
    a.sessions.push(brief("s-other", "other", false));
    opened(&mut a);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-other".into())));
    assert_eq!(a.top_surface(), None);
}

/// A session of another daemon is not this head's to switch to: the row's Enter says the attach
/// command a fleet row's Enter says, and the screen stays.
#[test]
fn enter_on_a_card_of_another_daemon_says_the_attach_command() {
    let mut a = inbox_of(vec![item(
        "card",
        "card:r3",
        "bash: cargo test",
        "",
        Target::card("s-far", "r3", "lab2x1"),
    )]);
    a.fleet.push(letibot_sessionlog::FleetRow {
        id: "s-far".into(),
        title: "fix-the-gate".into(),
        workspace: "/w".into(),
        model: String::new(),
        placement: None,
        state: letibot_sessionlog::FleetState::Asking,
    });
    opened(&mut a);
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(a.top_surface(), Some(Surface::Inbox), "the list stays");
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("cd /w && letibot --session fix-the-gate")),
        "{:?}",
        a.notice
    );
}

/// Enter on a blocker opens the rooms pane on its room.
#[test]
fn enter_on_a_blocker_opens_the_rooms_pane_on_its_room() {
    let mut a = inbox_of(vec![item(
        "blocker",
        "blocker:project/k:9",
        "cc@box is blocked",
        "the gate needs a key",
        Target::blocker("project/k", 9, "lab2x1"),
    )]);
    opened(&mut a);
    let _ = a.key(Key::Enter);
    assert_eq!(a.top_surface(), Some(Surface::Rooms));
    assert_eq!(
        a.rooms.sel,
        Some(crate::app::rooms::Chan::Room("project/k".into()))
    );
}

/// With no head-api on the box the screen says the sentence `/login chat` says and lists
/// nothing: never an empty list a person could take for a quiet box.
#[test]
fn with_no_head_api_the_inbox_says_so_and_lists_nothing() {
    let mut a = app();
    a.session_id = "s".into();
    a.inbox.source = Arc::new(|| {
        Err("no head-api is running on this box: cannot read /x/head-api.json (NotFound)".into())
    });
    opened(&mut a);
    let screen = a.screen(100, 24).join("\n");
    assert!(
        screen.contains("no head-api is running on this box"),
        "{screen}"
    );
    assert!(
        !screen.contains("0 items"),
        "an empty list is not what it says: {screen}"
    );
}

/// While the screen is up the list is read again every few seconds - a card answered at a chat,
/// a blocker answered in the room pane - and not once it is closed.
#[test]
fn the_inbox_is_read_again_while_it_stays_open() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let mut a = app();
    a.session_id = "s".into();
    a.inbox.source = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(list(Vec::new()))
    });
    opened(&mut a);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    a.poll_inbox();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "not before the period");
    a.now_ms += 6_000;
    a.poll_inbox();
    settle(&mut a);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "read again after the period"
    );
    a.key(Key::AltW);
    a.now_ms += 60_000;
    a.poll_inbox();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "closed: no more reads");
}

/// The list as head-api spells it is read into the head's rows, and a body that is not that
/// shape is a refusal, not half a list.
#[test]
fn the_wire_body_is_read_whole_or_refused() {
    let body = r#"{"items":[{"kind":"blocker","id":"blocker:host:9","since_ms":1700000000000,
        "age_ms":4000,"title":"cc@box is blocked","body":"the gate needs a key","answer":"room",
        "seq":9,"room":"host","author":"cc@box","to":null,
        "target":{"kind":"blocker","session":null,"card":null,"room":"host","seq":9,"seat":null,
        "row":null,"box":"lab2x1"}}],
        "errors":[{"source":"cards","session":"fix the gate","why":"the daemon did not answer in time"}],
        "box":"lab2x1","as_of_ms":1700000004000}"#;
    let read = InboxList::parse(body).expect("the body reads");
    assert_eq!(read.items.len(), 1);
    assert_eq!(read.items[0].kind, "blocker");
    assert_eq!(read.items[0].age_ms, Some(4000));
    assert_eq!(read.items[0].target.room.as_deref(), Some("host"));
    assert_eq!(
        read.errors,
        vec!["cards: the daemon did not answer in time (fix the gate)".to_string()]
    );
    assert_eq!(read.as_of_ms, 1700000004000);
    assert!(InboxList::parse("{\"items\":{}}").is_err());
}

/// The session title the two pictures are read for: long enough to be cut at 80 columns and whole
/// at 200.
pub(super) const INBOX_TITLE: &str =
    "the reflow gate draws every surface at seven sizes and tells me what breaks";
/// The room name the same: a project room's key, which no 80-column row can hold whole.
pub(super) const INBOX_ROOM: &str = "project/a156c9c34c8e-idea-attention-inbox-2";

/// The list the pictures and the reflow gate both draw: a card of this session whose title is the
/// long one, a board question from another seat whose room name is the long one, and a blocker
/// whose room is short.
pub(super) fn picture_list() -> InboxList {
    let mut card = item(
        "card",
        "card:r1",
        INBOX_TITLE,
        "cargo test -p letibot-tui the reflow gate",
        Target::card("s", "r1", "lab2x1"),
    );
    card.age_ms = Some(125_000);
    card.from = "s".into();
    let mut board = item(
        "board",
        "board:s-2",
        "a question another seat asked: does the gate hold at sixty columns",
        "the board row's own words",
        Target::board("s-2", "row-7", "lab2x1"),
    );
    board.age_ms = Some(3 * 3_600_000 + 12 * 60_000);
    board.from = INBOX_ROOM.into();
    let mut blocker = item(
        "blocker",
        "blocker:host:9",
        "cc@lab1x2 is blocked: the gate needs a key",
        "the gate needs a key",
        Target::blocker("host", 9, "lab2x1"),
    );
    blocker.age_ms = Some(40_000);
    blocker.from = "host".into();
    let mut l = list(vec![card, board, blocker]);
    l.as_of_ms = 1_793_735_794_000;
    l
}

/// The pictures: the inbox at 80x24 and at 200x60. At 80 the session title and the room name are
/// cut with an ellipsis and no row runs past the edge; at 200 both are whole.
/// `LETIBOT_BLESS=1 cargo test -p letibot-tui the_inbox_pictures` re-blesses them.
#[test]
fn the_inbox_pictures_at_80_and_200() {
    let text80 = picture(80, 24).join("\n");
    assert!(
        text80.contains("waiting on you — 3 items on this box"),
        "{text80}"
    );
    assert!(
        !text80.contains(INBOX_TITLE),
        "the session title is cut at 80: {text80}"
    );
    assert!(
        !text80.contains(INBOX_ROOM),
        "the room name is cut at 80: {text80}"
    );
    assert!(text80.contains('…'), "the cut says so at 80: {text80}");
    assert_eq!(golden("inbox-80.txt", text80.clone()), text80);

    let text200 = picture(200, 60).join("\n");
    assert!(
        text200.contains(INBOX_TITLE),
        "the session title is whole at 200: {text200}"
    );
    assert!(
        text200.contains(INBOX_ROOM),
        "the room name is whole at 200: {text200}"
    );
    assert_eq!(golden("inbox-200.txt", text200.clone()), text200);
}

/// The list read the way the loop reads it, drawn at one size.
fn picture(w: usize, h: usize) -> Vec<String> {
    let mut a = app();
    a.session_id = "s".into();
    let read = Arc::new(picture_list());
    a.inbox.source = Arc::new(move || Ok((*read).clone()));
    opened(&mut a);
    a.screen(w, h)
}
