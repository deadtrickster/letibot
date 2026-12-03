//! A room post long enough for the room to file it as a record reaches the session as its first
//! line and a pointer:
//!
//!   #221 [dm] from cc@etcd-a36 (external) to dm
//!   > Tranche, in order of value: … [record #221, 1645 bytes: room read #221]
//!
//! The row is what the model was sent, and the model reads the rest with `room_read`. The details
//! popup resolves that pointer instead: it asks the daemon for the message in this session's own
//! name and shows it whole. See `app::diff_popup`.

use super::redcard::rows_with;
use super::*;

/// The row the room sent, as `room::chat::record_line` spells a filed post.
const STUB: &str = "#221 [dm] from cc@etcd-a36 (external) to dm\n> Tranche, in order of value: … \
                    [record #221, 1645 bytes: room read #221]";

/// `#1109` as the operator was sent it: 353 bytes and two numbered gaps, under the room's own bound
/// (`chat::RECORD_LINES` 20 lines, `RECORD_INLINE` 600 bytes), so the room carries the message
/// rather than a pointer. `Message::delivered` writes the header, then every body line under `> `.
const DM: &str = "#1109 [dm] from cc@letibot-835 (external) to dm\n\
                  > review d0010aef0..c78aafa8b, 2 gaps:\n\
                  > \n\
                  > 1. the notice card cuts its body after the first clause and prints a placeholder in place of the rest, so the message a person was sent cannot be read on the screen they read it.\n\
                  > \n\
                  > 2. a 353-byte message is a message: reading it must not mean running a tool, and the record form is for a post that is too big to draw.";

/// The same shape said into a project room, where the wake's own cap (600 bytes) is the binding one:
/// what the room carries whole, a reader must be woken with whole.
const ROOM: &str = "#42 [project] from s-a (session) to all\n\
                    > the gate is red at step three of the build, and the cause is the parser: it reads the caller's shape as its own, so \
                    > every row that names a field is refused before it is compared. Fix the parser before the next landing.";

/// The message the room holds under #221 - what only a read can answer.
const WHOLE: &str = "Tranche, in order of value:\n\n1. the parser takes the caller's shape\n2. \
                     the caller keeps its own copy until the parser is green";

/// A head whose one row is `row`, spoken by the harness in place of whoever sent it.
fn with_row(row: &str) -> App {
    let hub = Hub::new("s");
    hub.publish(testing::appended("s.1", "user"));
    hub.record_item(
        "s.1",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: row.into() }],
        },
    );
    let mut a = app();
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    a
}

/// The room-chat op this head queued, if any: the one door to a record's text.
fn asked(a: &App) -> Option<serde_json::Value> {
    a.queued.iter().find_map(|act| match act {
        Action::RoomChat { op, .. } if op["type"] == "record" => Some(op.clone()),
        _ => None,
    })
}

/// The popup's text, opened by the click the row's line stands for.
fn popup(a: &mut App) -> String {
    let screen = a.screen(140, 40).join("\n");
    assert!(
        screen.contains("fetched from the room") || screen.contains("the room could not"),
        "no popup is on the screen:\n{screen}"
    );
    screen
}

/// A record row's popup asks for the message by its seq, and the room's answer is shown whole:
/// the row on the conversation still carries the pointer, because it is what the model was sent.
#[test]
fn a_record_rows_details_are_the_whole_message_from_the_room() {
    let mut a = with_row(STUB);
    a.open_notice_popup(0);
    let op = asked(&a).expect("the popup asks the room for the record");
    assert_eq!(op["seq"], 221, "{op}");
    assert_eq!(op["room"], "dm", "{op}");
    assert_eq!(op["session"], "s", "{op}");

    a.on_room_chat(
        "record:dm:221",
        serde_json::json!({"type": "record", "room": "dm", "seq": 221, "text": WHOLE}),
    );
    let screen = popup(&mut a);
    assert!(
        screen.contains("the caller keeps its own copy"),
        "the whole message is in the popup:\n{screen}"
    );
    assert!(
        screen.contains("the model was sent this row's first line and a pointer"),
        "the popup says what it is:\n{screen}"
    );
    // The row itself is untouched: the conversation still holds the pointer the model was sent,
    // and only the popup's copy carries the whole text.
    assert_eq!(
        crate::ui::transcript::user::agent_row_text(&a.items[0]).as_deref(),
        Some(STUB),
        "the row the model was sent is unchanged"
    );
}

/// A read that cannot be answered keeps the row's stub and says why, in one sentence: the popup
/// is never a blank box and never a claim that the message was read.
#[test]
fn a_record_the_room_cannot_answer_shows_the_stub_and_why() {
    let mut a = with_row(STUB);
    a.open_notice_popup(0);
    a.on_room_chat(
        "record:dm:221",
        serde_json::json!({
            "type": "record",
            "seq": 221,
            "error": "the room no longer holds #221",
        }),
    );
    let screen = popup(&mut a);
    assert!(
        screen.contains("the room could not give #221 back: the room no longer holds #221"),
        "the reason is on the popup:\n{screen}"
    );
    assert!(
        screen.contains("Tranche, in order of value"),
        "the row's own stub is still there:\n{screen}"
    );
    assert!(
        !screen.contains("fetched from the room"),
        "a failed read claims nothing was fetched:\n{screen}"
    );
}

/// A room message the room carried whole has no pointer, so the popup is the row's text and the
/// room is not asked anything.
#[test]
fn a_short_room_message_opens_as_it_was_sent() {
    let short = "#41 [project] from dead (say) to all\n> the gate is green, landing it now";
    let mut a = with_row(short);
    a.open_notice_popup(0);
    assert!(
        asked(&a).is_none(),
        "a row with no pointer asks the room nothing"
    );
    let text = match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Notice { text, .. }) => text.clone(),
        _ => panic!("the short row opens no popup"),
    };
    assert_eq!(text, short);
}

/// The operator's own dm: 353 bytes and two numbered gaps is under the room's bound, so what the
/// reader gets is the message - folded into its own rows at a width that cannot hold the card's one
/// line, both gaps and all, never a first clause and never a pointer. A click still opens it whole.
#[test]
fn a_dm_of_353_bytes_is_drawn_as_its_message_and_never_as_a_record() {
    let mut a = with_row(DM);
    let screen = a.screen(120, 40);
    let joined = screen.join("\n");
    assert!(!joined.contains("[record #"), "{joined}");
    assert!(!joined.contains("room read"), "{joined}");
    let y = screen
        .iter()
        .position(|l| l.contains("chat cc@letibot-835 · #1109 in dm"))
        .unwrap_or_else(|| panic!("the dm's chat head is drawn:\n{joined}")) as u16;
    assert_eq!(
        crate::ui::transcript::user::agent_row_text(&a.items[0]).as_deref(),
        Some(DM),
        "what was sent is the message, whole"
    );
    // The body is on the DRAWN rows, not one click away: the fold is the tree's own, each of the
    // message's lines under the head that names who said it.
    for said in [
        "the notice card cuts its body",
        "a 353-byte message is a message",
        // And the LAST words of the body: a fold that dropped the tail would pass the two above.
        "too big to draw.",
    ] {
        assert!(
            !rows_with(&screen, said).is_empty(),
            "`{said}` is not on a drawn row:\n{joined}"
        );
    }
    assert_eq!(
        rows_with(&screen, "chat cc@letibot-835").len(),
        1,
        "{joined}"
    );
    // And the click on the row opens it, with the room asked nothing: there is no pointer to resolve.
    assert_eq!(a.key(Key::Click { x: 6, y }), None);
    assert!(a.diff_popup.is_some(), "a click on the dm opens it");
    assert!(
        asked(&a).is_none(),
        "a message the room carried asks the room nothing"
    );
    let opened = a.screen(140, 40).join("\n");
    assert!(
        opened.contains("the notice card cuts its body")
            && opened.contains("a 353-byte message is a message"),
        "both gaps are in the view:\n{opened}"
    );
}

/// The room-wide path the bound moves, which at the base was a record pointer: a project-room post
/// the room carries arrives whole - no `[record`, and no `[+N bytes]` cut from the wake either - and
/// it is drawn here, on its own rows.
#[test]
fn a_room_wide_message_the_room_carries_is_drawn_and_not_cut_on_the_way_out() {
    let mut a = with_row(ROOM);
    let screen = a.screen(120, 40);
    let joined = screen.join("\n");
    assert!(!joined.contains("[record #"), "{joined}");
    assert!(
        !joined.contains("[+"),
        "a carried message is not cut: {joined}"
    );
    assert_eq!(
        rows_with(&screen, "chat s-a · #42 in project").len(),
        1,
        "{joined}"
    );
    for said in ["the cause is the parser", "before the next landing."] {
        assert!(
            !rows_with(&screen, said).is_empty(),
            "`{said}` is not on a drawn row:\n{joined}"
        );
    }
}

/// A post past the bound still reaches the reader as its pointer, and the pointer says how to read
/// the rest: `room read #221`, on the card as well as in the popup. The clause cut used to leave
/// `Tranche, in order of value…` and no pointer at all.
#[test]
fn a_recorded_post_still_shows_its_pointer_and_names_how_to_read_it() {
    let mut a = with_row(STUB);
    let screen = a.screen(200, 40).join("\n");
    assert!(
        screen.contains("[record #221, 1645 bytes: room read #221]"),
        "the pointer is on the card:\n{screen}"
    );
    a.open_notice_popup(0);
    assert_eq!(
        asked(&a).expect("the popup asks the room for the record")["seq"].as_u64(),
        Some(221)
    );
}

/// A notice that is not a room message draws the line it always did: the change is the room's own
/// shape, and no other card moved.
#[test]
fn a_notice_that_is_not_a_room_message_is_unchanged() {
    let mut a = with_row("[monitor] `ci` fired: the run exited 0.");
    let screen = a.screen(120, 40).join("\n");
    assert!(
        screen.contains("monitor · ci the run exited 0 · click for details"),
        "{screen}"
    );
    a.open_notice_popup(0);
    assert!(
        asked(&a).is_none(),
        "a notice that is not a room message asks the room nothing"
    );
}
