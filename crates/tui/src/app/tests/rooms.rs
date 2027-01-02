//! The `/rooms` view: what it asks the daemon, what it does with the answers, and what a typed
//! line becomes. The source is a fake: replies are built by hand, as the daemon would send them.

use super::*;
use serde_json::{Value, json};

pub(super) const PROJECT: &str = "project/ab12cd34ef56";

pub(super) fn reply(a: &mut App, reply: Value) {
    a.apply(ServerFrame::RoomChat {
        client_request_id: "c1".into(),
        reply,
    });
}

/// The daemon's answer to one named request, as a head tells its own send's answer from a
/// poll's.
pub(super) fn reply_as(a: &mut App, id: &str, reply: Value) {
    a.apply(ServerFrame::RoomChat {
        client_request_id: id.into(),
        reply,
    });
}

pub(super) fn msg(seq: u64, room: &str, author: &str, kind: &str, text: &str) -> Value {
    json!({"seq": seq, "ts": 1_793_735_794_000u64 + seq * 60_000, "room": room, "author": author,
           "kind": kind, "text": text})
}

pub(super) fn history(room: &str, rows: Vec<Value>) -> Value {
    let last = rows.last().and_then(|m| m["seq"].as_u64()).unwrap_or(0);
    json!({"type": "history", "room": room, "rows": rows, "last_seq": last, "trimmed": false})
}

pub(super) fn rooms_reply(rows: &[(&str, u64, u64, u64)]) -> Value {
    let rows: Vec<Value> = rows
        .iter()
        .map(|(id, members, last_seq, unread)| {
            json!({"id": id, "kind": if *id == "host" { "host" } else { "project" },
                   "project": "", "members": members, "last_seq": last_seq, "unread": unread})
        })
        .collect();
    json!({"type": "rooms", "rows": rows})
}

/// The chat requests among the queued actions, as the JSON the daemon would receive.
pub(super) fn ops(a: &mut App) -> Vec<Value> {
    a.take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::RoomChat { op, .. }
                if !matches!(op["type"].as_str(), Some("marks" | "mark")) =>
            {
                Some(op)
            }
            _ => None,
        })
        .collect()
}

/// Every chat request, the mark traffic included.
pub(super) fn raw_ops(a: &mut App) -> Vec<Value> {
    a.take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::RoomChat { op, .. } => Some(op),
            _ => None,
        })
        .collect()
}

fn types(ops: &[Value]) -> Vec<&str> {
    ops.iter()
        .map(|o| o["type"].as_str().unwrap_or(""))
        .collect()
}

/// An app with the view open at `t` ms and the opening requests drained.
pub(super) fn opened(t: u64) -> App {
    let mut a = app();
    a.clock(t);
    let first = a.command("rooms");
    assert!(matches!(first, Some(Action::RoomChat { .. })), "{first:?}");
    a.take_actions();
    a
}

#[test]
fn opening_asks_for_the_rooms_and_the_host_room() {
    let mut a = app();
    a.clock(1_000);
    let first = a.command("rooms");
    assert_eq!(
        first,
        Some(Action::RoomChat {
            op: json!({"type": "rooms"}),
            id: None,
        })
    );
    let rest = ops(&mut a);
    assert_eq!(
        rest,
        vec![
            json!({"type": "read", "room": "host", "since": 0}),
            json!({"type": "read", "room": "dm", "since": 0}),
            json!({"type": "roster", "room": "host"}),
        ]
    );
    assert!(a.is_open(Surface::Rooms));
}

#[test]
fn a_second_rooms_closes_the_view() {
    let mut a = opened(1_000);
    assert_eq!(a.command("rooms"), None);
    assert!(!a.is_open(Surface::Rooms));
}

#[test]
fn a_closed_view_polls_only_the_room_list_and_an_open_one_polls_everything() {
    let mut a = app();
    a.rooms.next_poll_ms = 0;
    a.clock(1_000);
    assert_eq!(types(&ops(&mut a)), ["rooms"]);
    a.clock(5_000);
    assert!(
        ops(&mut a).is_empty(),
        "closed view polled before its interval"
    );
    a.clock(11_100);
    assert_eq!(types(&ops(&mut a)), ["rooms"], "closed: counts only");

    a.command("rooms");
    a.take_actions();
    a.clock(11_500);
    assert!(ops(&mut a).is_empty(), "polled before the interval");
    a.clock(13_200);
    assert_eq!(types(&ops(&mut a)), ["rooms", "read", "read", "roster"]);
    a.clock(13_300);
    assert!(ops(&mut a).is_empty(), "polled twice in one interval");

    a.pop_surface();
    a.clock(60_000);
    assert_eq!(types(&ops(&mut a)), ["rooms"], "closed view reads history");
}

/// The room list a closed view polled becomes an unread count `/status` can show.
#[test]
fn a_closed_view_keeps_the_unread_count() {
    let mut a = app();
    a.clock(1_000);
    a.take_actions();
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 5, 3), (PROJECT, 2, 9, 4)]),
    );
    assert_eq!(a.rooms.unread_total(), 7);
    assert!(!a.is_open(Surface::Rooms));
}

#[test]
fn a_poll_reads_from_where_the_last_one_ended() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(4, "host", "s-a", "session", "one"),
                msg(7, "host", "s-b", "session", "two"),
            ],
        ),
    );
    a.take_actions();
    a.clock(4_000);
    let polled = ops(&mut a);
    assert!(
        polled.contains(&json!({"type": "read", "room": "host", "since": 7})),
        "{polled:?}"
    );
}

#[test]
fn a_line_posts_to_the_selected_channel_as_a_say() {
    let mut a = opened(1_000);
    a.set_composer("build is green");
    let sent = a.key(Key::Enter);
    let Some(Action::RoomChat { op, .. }) = sent else {
        panic!("not a chat request: {sent:?}");
    };
    assert_eq!(op["type"], "say");
    assert_eq!(op["room"], "host");
    assert_eq!(op["text"], "build is green");
    assert_eq!(op["thread"], Value::Null);
    assert!(op["id"].as_str().is_some_and(|i| !i.is_empty()));
}

/// US-54: `/rooms` lands a repo session in the live host room, and the composer looked exactly as
/// it does for a prompt - the next Enter was a post to the fleet. The composer's own edge says where
/// a line goes while the rooms view has the keyboard, and says it loudly once the line has words,
/// since that is the Enter that posts. A dm names its peer; the two read-only channels say nothing,
/// because a line there is held and not sent.
#[test]
fn the_composer_edge_says_where_a_line_in_the_rooms_view_goes() {
    let mut a = opened(1_000);
    // The list answered, so a channel is selected: with none, a typed line is held, not posted.
    reply(&mut a, rooms_reply(&[("host", 2, 1, 0)]));
    let legend = |a: &App| a.composer_edge_legend();
    let said = "enter posts to host room as operator".to_string();
    assert_eq!(
        legend(&a),
        Some((said.clone(), rano::style::Role::Pending)),
        "an empty line is not posting yet"
    );
    let frame = super::reflow::plain_of(&a.screen(100, 30)).join("\n");
    assert!(
        frame.contains("╭─ enter posts to host room as operator "),
        "{frame}"
    );
    a.set_composer("build is green");
    assert_eq!(
        legend(&a),
        Some((said, rano::style::Role::Attention)),
        "a line with words is one Enter from the fleet"
    );
    // A project room is named by its own label, a dm by its peer. The line is cleared first: with
    // words in it the composer keeps the arrows.
    a.set_composer("");
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    a.key(Key::Down);
    assert!(
        legend(&a).is_some_and(|(s, _)| s.starts_with("enter posts to #")),
        "{:?}",
        legend(&a)
    );
    // Closing the rooms view, the composer is a prompt again and says nothing.
    assert_eq!(a.command("rooms"), None, "a second /rooms closes the view");
    assert!(
        !a.is_open(Surface::Rooms),
        "the view is closed: {:?}",
        a.focused_surface()
    );
    assert_eq!(
        legend(&a),
        None,
        "the edge names a room only while the rooms view has the keys"
    );
}

/// Two posts at one clock reading still get different ids: the send's own count is in the id, so a
/// head that says two things inside one millisecond does not reuse a name.
#[test]
fn two_heads_do_not_share_request_ids() {
    let mut a = opened(1_000);
    let mut ids = Vec::new();
    for _ in 0..2 {
        a.set_composer("same");
        let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
            panic!("not a chat request");
        };
        ids.push(op["id"].as_str().unwrap().to_string());
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn a_line_in_a_project_room_goes_to_that_room() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    a.key(Key::Down);
    a.take_actions();
    a.set_composer("who has the disk?");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("no chat request");
    };
    assert_eq!(op["room"], PROJECT);
}

/// The selection is the channel, not its index: a poll that lists a new room ahead of the
/// current one must not move what Enter posts to.
#[test]
fn a_room_arriving_ahead_of_the_selection_does_not_move_it() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    a.key(Key::Down);
    a.take_actions();
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room(PROJECT.into()))
    );
    // A new project lands first in the coordinator's list, which shifts every index.
    let other = "project/000000000001";
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (other, 1, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    a.set_composer("still here?");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("no chat request");
    };
    assert_eq!(op["room"], PROJECT, "the selection moved with the index");
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room(PROJECT.into()))
    );
}

/// A poll that drops the selected room selects nothing, says which channel went, and a line
/// goes nowhere rather than to whichever channel took its index.
#[test]
fn a_channel_that_disappears_selects_nothing_and_says_so() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    reply(
        &mut a,
        history(PROJECT, vec![msg(3, PROJECT, "s-a", "session", "hi")]),
    );
    a.key(Key::Down);
    a.take_actions();

    // The room is gone on the next poll: the project's last session left.
    reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
    assert_eq!(
        a.rooms.selected(),
        None,
        "another channel was selected instead"
    );
    assert_eq!(a.rooms.gone.as_deref(), Some("#ab12cd34ef56"));
    let rows = screen(&mut a, 80);
    let all = rows.join("\n");
    assert!(all.contains("#ab12cd34ef56 is gone"), "{all}");

    // The line goes nowhere, and the poll asks only for the list.
    a.set_composer("anyone?");
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(a.input(), "anyone?", "the words are held, not swallowed");
    assert!(
        ops(&mut a).is_empty(),
        "a poll read a channel that is not selected"
    );
    // An explicit move lands somewhere real and clears the sentence.
    a.key(Key::Down);
    assert_eq!(a.rooms.gone, None);
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room("host".into()))
    );
}

#[test]
fn greater_than_and_a_number_answers_that_message() {
    let mut a = opened(1_000);
    a.set_composer(">14 agreed");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("no chat request");
    };
    assert_eq!(op["thread"], 14);
    assert_eq!(op["text"], "agreed");

    a.set_composer(">14");
    assert_eq!(
        a.key(Key::Enter)
            .map(|x| matches!(x, Action::RoomChat { .. })),
        Some(true)
    );
    a.set_composer(">x not a reply");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("no chat request");
    };
    assert_eq!(op["thread"], Value::Null);
    assert_eq!(op["text"], ">x not a reply");
}

#[test]
fn a_line_in_a_dm_channel_is_a_dm_to_that_peer() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 1, 0, 0)]));
    reply(
        &mut a,
        history(
            "dm",
            vec![{
                let mut m = msg(3, "dm", "s-a", "session", "psst");
                m["to"] = json!("operator");
                m
            }],
        ),
    );
    // host, then the DM with s-a.
    a.key(Key::Down);
    a.take_actions();
    a.set_composer("heard");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("no chat request");
    };
    assert_eq!(op["type"], "dm");
    assert_eq!(op["to"], "s-a");
    assert_eq!(op["text"], "heard");
}

#[test]
fn slash_dm_sends_and_selects_the_peer() {
    let mut a = app();
    a.clock(1_000);
    let sent = a.command("dm @s-z please look");
    let Some(Action::RoomChat { op, .. }) = sent else {
        panic!("no chat request: {sent:?}");
    };
    assert_eq!(op["type"], "dm");
    assert_eq!(op["to"], "s-z");
    assert_eq!(op["text"], "please look");
    assert!(a.is_open(Surface::Rooms));
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Dm("s-z".into()))
    );
}

#[test]
fn switching_channel_reads_the_new_one_at_once() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), (PROJECT, 2, 0, 0)]),
    );
    a.key(Key::Down);
    a.clock(1_100);
    let next = ops(&mut a);
    assert!(
        next.contains(&json!({"type": "read", "room": PROJECT, "since": 0})),
        "{next:?}"
    );
    // Wraps at the end.
    a.key(Key::Up);
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room("host".into()))
    );
    a.key(Key::Up);
    // The every-dm view is the list's last channel, so the wrap lands on it.
    assert_eq!(a.rooms.selected(), Some(crate::app::rooms::Chan::AllDms));
    a.key(Key::Up);
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room(PROJECT.into()))
    );
}

#[test]
fn the_roster_is_asked_for_on_every_poll_without_a_key() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 1, 0, 0)]));
    a.clock(3_100);
    let next = ops(&mut a);
    assert!(
        next.contains(&json!({"type": "roster", "room": "host"})),
        "{next:?}"
    );
}

#[test]
fn the_roster_key_toggles_the_offline_members() {
    let mut a = opened(1_000);
    assert!(!a.rooms.roster_all);
    a.key(Key::Char('z'));
    assert!(a.rooms.roster_all);
    a.key(Key::Char('z'));
    assert!(!a.rooms.roster_all);
}

/// The bar says what `z` would DO now. It offered `roster: lists the offline members` over a
/// roster that already listed them, so the press undid what the words promised. The word is
/// `hidden`, because the fold is whoever is offline, the room's own seats and a day-silent one.
#[test]
fn the_bar_says_what_the_roster_key_would_do() {
    let mut a = opened(1_000);
    let bar = a.hint_bar(200);
    assert!(bar.contains("z roster: lists the hidden members"), "{bar}");
    a.key(Key::Char('z'));
    let bar = a.hint_bar(200);
    assert!(bar.contains("z roster: hides the hidden members"), "{bar}");
    assert!(!bar.contains("lists the offline"), "{bar}");
    // The help lists both, because it is read without a pane in front of it.
    let (_, help) = a
        .surface_help(Surface::Rooms)
        .expect("rooms is in the help");
    assert!(
        help.contains("z roster: lists the hidden members, or hides them again"),
        "{help}"
    );
}

#[test]
fn a_typed_z_is_a_letter_not_the_roster_key() {
    let mut a = opened(1_000);
    a.set_composer("a");
    a.key(Key::Char('z'));
    assert!(!a.rooms.roster_all);
    assert_eq!(a.editor.text(), "az");
}

#[test]
fn what_was_shown_is_acked() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 7, 2)]));
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(4, "host", "s-a", "session", "one"),
                msg(7, "host", "s-b", "session", "two"),
            ],
        ),
    );
    assert_eq!(ops(&mut a), vec![json!({"type": "ack", "seq": 7})]);
    // Nothing new, nothing acked again.
    reply(&mut a, history("host", vec![]));
    assert!(ops(&mut a).is_empty());
}

#[test]
fn the_cursor_does_not_pass_a_channel_nobody_looked_at() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 7, 1), (PROJECT, 2, 12, 3)]),
    );
    reply(
        &mut a,
        history("host", vec![msg(7, "host", "s-b", "session", "two")]),
    );
    assert!(
        ops(&mut a).is_empty(),
        "acked past unread messages elsewhere"
    );

    // Looking at the project room clears its count, and then the cursor can pass both.
    a.key(Key::Down);
    reply(
        &mut a,
        history(PROJECT, vec![msg(12, PROJECT, "s-c", "session", "three")]),
    );
    assert_eq!(ops(&mut a), vec![json!({"type": "ack", "seq": 12})]);
}

/// The unread messages another channel is holding may be OLDER than this channel's tail: `seq`
/// counts the whole log, so acking this channel's top would mark those read too. The cursor
/// waits until every channel this head knows has been drawn to its end.
#[test]
fn the_cursor_does_not_pass_older_unread_in_another_room() {
    let mut a = opened(1_000);
    // The project room is the busier one: host unread sits at 5, well under the project's 12.
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 5, 2), (PROJECT, 2, 12, 1)]),
    );
    a.key(Key::Down);
    reply(
        &mut a,
        history(PROJECT, vec![msg(12, PROJECT, "s-c", "session", "three")]),
    );
    assert!(
        ops(&mut a).is_empty(),
        "acked past the host room's older unread messages"
    );

    // The host room is drawn to its end; now nothing anywhere is undrawn, and the cursor moves
    // to the farthest this head has drawn in any channel - the project room's 12.
    a.key(Key::Up);
    reply(
        &mut a,
        history("host", vec![msg(5, "host", "s-b", "session", "two")]),
    );
    assert_eq!(ops(&mut a), vec![json!({"type": "ack", "seq": 12})]);
}

#[test]
fn a_refusal_and_a_daemon_error_are_kept_for_the_view() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        json!({"type": "refused", "id": "x", "why": "unknown_addressee"}),
    );
    assert_eq!(a.rooms.error.as_deref(), Some("refused: unknown_addressee"));
    reply(
        &mut a,
        json!({"error": "the room coordinator is not reachable"}),
    );
    assert_eq!(
        a.rooms.error.as_deref(),
        Some("the room coordinator is not reachable — the next poll asks again")
    );
    reply(&mut a, rooms_reply(&[("host", 1, 0, 0)]));
    assert_eq!(a.rooms.error, None);
}

/// The send helper: one line posted to the host room, its request id handed back so a test can
/// answer it as the daemon would.
fn say(a: &mut App, text: &str) -> String {
    a.set_composer(text);
    match a.key(Key::Enter) {
        Some(Action::RoomChat { id: Some(id), .. }) => id,
        other => panic!("`{text}` did not send: {other:?}"),
    }
}

/// A failed send keeps its line and its reason in the channel it was aimed at, across polls.
#[test]
fn a_failed_send_keeps_its_line_and_reason_through_a_poll() {
    let mut a = opened(1_000);
    let id = say(&mut a, "who has the disk?");
    reply_as(
        &mut a,
        &id,
        json!({"type": "refused", "id": id, "why": "unknown_addressee"}),
    );
    // The poll that follows must not clear the error or empty the composer.
    reply(&mut a, rooms_reply(&[("host", 1, 0, 0)]));
    reply(&mut a, history("host", vec![]));
    let all = screen(&mut a, 80).join("\n");
    assert!(all.contains("✗ who has the disk?"), "{all}");
    assert!(all.contains("refused: unknown_addressee"), "{all}");
    assert!(all.contains("enter resends"), "{all}");
    assert_eq!(a.rooms.sends.len(), 1, "the record was dropped by a poll");
}

/// A send that never reached the coordinator is told from a poll's trouble by the request id,
/// and lands on its own line.
#[test]
fn a_transport_error_lands_on_the_send_it_names() {
    let mut a = opened(1_000);
    let id = say(&mut a, "status?");
    reply_as(
        &mut a,
        &id,
        json!({"error": "the host coordinator is not reachable"}),
    );
    let all = screen(&mut a, 80).join("\n");
    assert!(all.contains("✗ status?"), "{all}");
    assert!(all.contains("not sent:"), "{all}");
    // A poll's own trouble is nobody's send: it stays on the footer.
    reply(
        &mut a,
        json!({"error": "the host coordinator is not reachable"}),
    );
    assert!(a.rooms.error.is_some(), "a poll's error went to a send");
    assert_eq!(a.rooms.sends.len(), 1);
}

/// Only the send that landed goes. Another send's failure survives its neighbour's success,
/// and Enter resends the failed line while `del` dismisses it.
#[test]
fn a_landed_send_clears_only_itself_and_the_keys_deal_with_the_rest() {
    let mut a = opened(1_000);
    let first = say(&mut a, "first words");
    let second = say(&mut a, "second words");
    reply_as(
        &mut a,
        &second,
        json!({"type": "said", "id": second, "message": msg(9, "host", "operator", "operator", "second words")}),
    );
    let ids: Vec<&str> = a.rooms.sends.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec![first.as_str()], "a send that landed stayed");
    reply_as(
        &mut a,
        &first,
        json!({"type": "refused", "id": first, "why": "unknown_thread"}),
    );

    // Enter on the empty composer resends the failed line under a new id.
    a.set_composer("");
    let Some(Action::RoomChat { op, .. }) = a.key(Key::Enter) else {
        panic!("Enter did not resend the failed line");
    };
    assert_eq!(op["text"], "first words");
    assert!(
        a.rooms.sends.iter().all(|s| s.error.is_none()),
        "the superseded record stayed"
    );

    // It fails again, and `del` dismisses it: read, understood, not sent again.
    let again = a.rooms.sends[0].id.clone();
    reply_as(
        &mut a,
        &again,
        json!({"type": "refused", "id": again, "why": "unknown_thread"}),
    );
    a.set_composer("");
    a.key(Key::Delete);
    assert!(
        a.rooms.sends.is_empty(),
        "the failed line stayed after `del`"
    );
    let all = screen(&mut a, 80).join("\n");
    assert!(!all.contains("✗ first words"), "{all}");
}

/// An `m` typed as part of a message is a letter, exactly as `z` is: the key is the composer's
/// while anything is in it.
#[test]
fn a_typed_m_is_a_letter_not_the_dm_key() {
    let mut a = opened(1_000);
    a.set_composer("a");
    a.key(Key::Char('m'));
    assert_eq!(a.editor.text(), "am");
    assert!(a.rooms.sends.is_empty());
}

#[test]
fn a_said_reply_polls_at_once() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        json!({"type": "said", "id": "x", "message": msg(9, "host", "operator", "operator", "hi")}),
    );
    a.clock(1_050);
    assert!(types(&ops(&mut a)).contains(&"read"));
}

#[test]
fn an_unread_count_survives_until_the_channel_is_shown() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 5, 0), (PROJECT, 2, 9, 4)]),
    );
    let project = crate::app::rooms::Chan::Room(PROJECT.into());
    assert_eq!(a.rooms.unread(&project), 4);
    a.key(Key::Down);
    reply(
        &mut a,
        history(PROJECT, vec![msg(9, PROJECT, "s-c", "session", "x")]),
    );
    assert_eq!(a.rooms.unread(&project), 0);
}

#[test]
fn a_mention_is_a_name_not_a_prefix() {
    use crate::app::rooms::{Msg, mentions_operator};
    let m = |author: &str, to: Option<&str>, text: &str| Msg {
        seq: 1,
        ts: 0,
        author: author.into(),
        kind: "session".into(),
        to: to.map(String::from),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        text: text.into(),
    };
    assert!(mentions_operator(&m("s-a", None, "ping @operator, please")));
    assert!(mentions_operator(&m("s-a", Some("operator"), "hi")));
    assert!(mentions_operator(&m("s-a", None, "@Operator")));
    assert!(!mentions_operator(&m(
        "s-a",
        None,
        "@operators of the farm"
    )));
    assert!(!mentions_operator(&m("s-a", None, "mail me@operator")));
    assert!(!mentions_operator(&m("operator", None, "@operator")));
}

// -- drawing ----------------------------------------------------------------------------------

const WIDTHS: [usize; 2] = [80, 120];

pub(super) fn screen(a: &mut App, cols: usize) -> Vec<String> {
    a.screen(cols, 24)
}

fn row_with<'a>(rows: &'a [String], needle: &str) -> &'a str {
    rows.iter()
        .find(|r| r.contains(needle))
        .unwrap_or_else(|| panic!("no row has {needle:?}:\n{}", rows.join("\n")))
}

fn fits(rows: &[String], cols: usize) {
    for r in rows {
        assert!(
            crate::ui::render::visible_width(r) <= cols,
            "{cols} columns, row of {}: {r:?}",
            crate::ui::render::visible_width(r)
        );
    }
}

/// The left column of a row, as wide as the frame drew it: the width is content-sized now, so
/// the test reads what the draw recorded rather than re-deriving it.
fn left_of(row: &str, lw: usize) -> String {
    // Two columns of gutter, then the list.
    row.chars().skip(2).take(lw).collect()
}

#[test]
fn before_any_answer_the_view_says_it_is_asking() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let all = rows.join("\n");
        assert!(all.contains("Rooms"), "{all}");
        assert!(!all.contains("channel"), "{all}");
        assert!(all.contains("▸ host"), "{all}");
        assert!(all.contains("asking the coordinator"), "{all}");
    }
}

#[test]
fn an_empty_channel_says_so() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 1, 0, 0)]));
        reply(&mut a, history("host", vec![]));
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let all = rows.join("\n");
        assert!(all.contains("nothing here yet"), "{all}");
        assert!(all.contains("host room"), "{all}");
        assert!(all.contains("1 here"), "{all}");
    }
}

#[test]
fn one_channel_draws_its_messages_with_authors_and_a_divider() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        reply(
            &mut a,
            history(
                "host",
                vec![
                    msg(1, "host", "s-a", "session", "who has the disk?"),
                    msg(2, "host", "operator", "operator", "s-b does"),
                ],
            ),
        );
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let first = row_with(&rows, "s-a");
        assert!(first.contains("#1"), "the seq at the right edge: {first}");
        assert!(first.contains(" │ "), "the divider: {first}");
        let second = row_with(&rows, "operator");
        assert!(second.contains("#2"), "{second}");
        let all = rows.join("\n");
        assert!(all.contains("who has the disk?"), "{all}");
        assert!(all.contains("s-b does"), "{all}");
        assert!(
            rows.iter().position(|r| r.contains("s-a"))
                < rows.iter().position(|r| r.contains("operator")),
            "oldest first"
        );
    }
}

#[test]
fn many_channels_show_their_unread_counts_and_the_selected_one_shows_none() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(
            &mut a,
            rooms_reply(&[
                ("host", 3, 20, 5),
                ("project/ab12cd34ef56", 2, 21, 3),
                ("project/ffeeddccbbaa", 1, 22, 12),
            ]),
        );
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let lw = a.rooms_left_w;
        let host = left_of(row_with(&rows, "▸ host"), lw);
        assert_eq!(
            host.trim_end(),
            "▸ host",
            "the selected channel has no count"
        );
        let one = left_of(row_with(&rows, "#ab12cd34"), lw);
        assert!(one.trim_end().ends_with(" 3"), "{one:?}");
        let two = left_of(row_with(&rows, "#ffeeddcc"), lw);
        assert!(two.trim_end().ends_with("12"), "{two:?}");
    }
}

/// Two projects whose keys share a prefix are two channels: the column is sized from the
/// labels, so both whole keys fit at any ordinary width instead of both reading as the first
/// eight characters.
#[test]
fn two_projects_sharing_a_prefix_are_distinguishable() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(
            &mut a,
            rooms_reply(&[
                ("host", 1, 0, 0),
                ("project/ab12cd34ef56", 2, 21, 3),
                ("project/ab12cd34ef99", 2, 22, 4),
            ]),
        );
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let one = left_of(row_with(&rows, "#ab12cd34ef56"), a.rooms_left_w);
        let two = left_of(row_with(&rows, "#ab12cd34ef99"), a.rooms_left_w);
        assert!(
            one.trim_end().contains("#ab12cd34ef56"),
            "{one:?} at {cols}"
        );
        assert!(
            two.trim_end().contains("#ab12cd34ef99"),
            "{two:?} at {cols}"
        );
        assert_ne!(one.trim_end(), two.trim_end(), "the channels read as one");
    }
}

/// When the column must cut, it cuts the middle: both names keep their tail, so the two
/// channels stay distinguishable even at a width no whole key fits in.
#[test]
fn a_narrow_pane_cuts_names_keeping_their_ends() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[
            ("host", 1, 0, 0),
            ("project/ab12cd34ef56", 2, 21, 3),
            ("project/ab12cd34ef99", 2, 22, 4),
        ]),
    );
    let cols = 34;
    let rows = screen(&mut a, cols);
    fits(&rows, cols);
    let lw = a.rooms_left_w;
    assert!(lw < 13 + 3, "the pane is wide enough to cut nothing: {lw}");
    let one = left_of(row_with(&rows, "…4ef56"), lw);
    let two = left_of(row_with(&rows, "…4ef99"), lw);
    assert!(one.contains('…'), "the name was cut whole: {one:?}");
    assert_ne!(one.trim_end(), two.trim_end(), "both channels read as one");
    // The tail is what an end cut would have thrown away, and it is the distinguishing half.
    assert!(one.contains("ef56"), "{one:?}");
    assert!(two.contains("ef99"), "{two:?}");
}

/// The channel header carries the full name whatever the column did to it.
#[test]
fn the_channel_header_shows_the_whole_name() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 1, 0, 0), ("project/ab12cd34ef99", 2, 21, 3)]),
    );
    a.key(Key::Down);
    // The chat column is wide enough here to hold the whole key, where the cut column never
    // was: the header is where the full name lives.
    let rows = screen(&mut a, 80);
    let all = rows.join("\n");
    assert!(all.contains("project ab12cd34ef99"), "{all}");
}

#[test]
fn many_more_channels_than_rows_keep_the_selected_one_on_screen() {
    let mut a = opened(1_000);
    let ids: Vec<String> = (0..40).map(|i| format!("project/{i:08x}0000")).collect();
    let mut rows: Vec<(&str, u64, u64, u64)> = vec![("host", 1, 0, 0)];
    rows.extend(ids.iter().map(|i| (i.as_str(), 1, 0, 0)));
    reply(&mut a, rooms_reply(&rows));
    for _ in 0..30 {
        a.key(Key::Down);
    }
    let shown = screen(&mut a, 80);
    fits(&shown, 80);
    let all = shown.join("\n");
    assert!(all.contains("▸ #0000001d"), "{all}");
    assert!(!all.contains("#00000000"), "{all}");
}

#[test]
fn a_mention_is_marked_and_a_plain_message_is_not() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        reply(
            &mut a,
            history(
                "host",
                vec![
                    msg(1, "host", "s-a", "session", "build is green"),
                    msg(2, "host", "s-b", "session", "@operator the disk is full"),
                ],
            ),
        );
        let rows = screen(&mut a, cols);
        // The mark is on the header now: a message names the reader in one row, not on every line
        // of its body.
        let named = row_with(&rows, "s-b");
        assert!(named.contains("!"), "{named}");
        let plain = row_with(&rows, "s-a");
        assert!(!plain.contains("!"), "{plain}");
    }
}

#[test]
fn a_reply_carries_a_marker_with_the_number_it_answers() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        let mut answer = msg(5, "host", "s-b", "session", "no, the other one");
        answer["thread"] = json!(3);
        reply(
            &mut a,
            history(
                "host",
                vec![msg(3, "host", "s-a", "session", "which disk?"), answer],
            ),
        );
        let rows = screen(&mut a, cols);
        let line = row_with(&rows, "no, the other one");
        assert!(!line.contains('↳'), "the answer is not the quote: {line}");
        let quote = row_with(&rows, "↳ 3");
        assert!(
            quote.contains("which disk?"),
            "the quote says what it answers: {quote}"
        );
        assert!(!row_with(&rows, "which disk?").contains('↳'));
    }
}

#[test]
fn a_todo_line_is_one_quiet_row_with_its_ref_and_an_old_queue_line_is_hidden() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        let mut line = msg(2, "host", "todo", "system", "done: write the doc");
        line["refs"] = json!([{"kind": "todo", "id": "s-a/write the doc"}]);
        let mut queue = msg(3, "host", "queue", "system", "merged to main");
        queue["refs"] = json!([{"kind": "queue", "id": "m-41"}]);
        reply(&mut a, history("host", vec![line, queue]));
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let todo = row_with(&rows, "write the doc");
        assert!(todo.contains("· todo: done: write the doc"), "{todo}");
        assert!(
            todo.contains("[todo s-a/write the doc]") || cols == 80,
            "{todo}"
        );
        assert!(
            !todo.contains("<todo>"),
            "a system line has no speaker brackets: {todo}"
        );
        assert!(
            !rows.iter().any(|r| r.contains("merged to main")),
            "an old queue transition line is hidden:\n{}",
            rows.join("\n")
        );
    }
}

#[test]
fn a_long_message_wraps_inside_the_chat_column_and_loses_no_words() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        let words: Vec<String> = (0..60).map(|i| format!("word{i}")).collect();
        let long = words.join(" ");
        reply(
            &mut a,
            history("host", vec![msg(1, "host", "s-a", "session", &long)]),
        );
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        let all = rows.join("\n");
        for w in &words {
            assert!(all.contains(w.as_str()), "{w} was lost at {cols}:\n{all}");
        }
        let used = rows.iter().filter(|r| r.contains("word")).count();
        assert!(used >= 3, "{used} rows at {cols}:\n{all}");
        // Continuation rows keep the chat column: the divider is still where it was.
        let at = |r: &str| r.chars().position(|c| c == '│');
        let first = at(row_with(&rows, "s-a"));
        for r in rows
            .iter()
            .filter(|r| r.contains("word") && !r.contains("s-a"))
        {
            assert_eq!(at(r), first, "{r:?}");
        }
    }
}

#[test]
fn a_dm_channel_is_listed_under_direct_messages_with_its_unread_count() {
    for cols in WIDTHS {
        let mut a = opened(1_000);
        reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
        let mut first = msg(4, "dm", "s-a", "session", "psst");
        first["to"] = json!("operator");
        reply(&mut a, history("dm", vec![first]));
        let rows = screen(&mut a, cols);
        fits(&rows, cols);
        assert!(rows.join("\n").contains("direct messages"));
        let entry = left_of(row_with(&rows, "s-a"), a.rooms_left_w);
        assert!(entry.trim_end().ends_with('1'), "{entry:?}");

        a.key(Key::Down);
        let rows = screen(&mut a, cols);
        let all = rows.join("\n");
        assert!(all.contains("dm with s-a"), "{all}");
        let header = row_with(&rows, "#4");
        assert!(
            header.contains("s-a"),
            "the speaker is on the header, and the body under it says what: {header}"
        );
        assert!(all.contains("psst"), "{all}");
        assert_eq!(
            left_of(row_with(&rows, "▸ s-a"), a.rooms_left_w).trim_end(),
            "▸ s-a"
        );
    }
}

/// A DM is keyed by the peer's identity and drawn by the label the roster holds now: a channel
/// named after a handle the seat no longer answers to is a person talking to a name nobody has.
#[test]
fn a_dm_channel_is_drawn_by_the_label_the_roster_holds_now() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
    let mut said = msg(13, "dm", "cc@app", "external", "psst");
    said["to"] = json!("operator");
    said["refs"] = json!([{"kind": "nick", "id": "db-fuzz-fable"}]);
    // Ten minutes earlier, so each opens its own header instead of continuing the one above it.
    let mut older = msg(3, "dm", "cc@app", "external", "before the rename");
    older["to"] = json!("operator");
    reply(&mut a, history("dm", vec![older, said]));
    // The roster's row is keyed by the identity a message is authored by; its `name` is the label.
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "db-fuzz-2", "id": "cc@app", "kind": "external", "connected": true,
             "project": "", "label": ""}]}),
    );
    a.key(Key::Down);
    let rows = screen(&mut a, 120);
    let all = rows.join("\n");
    assert!(all.contains("dm with db-fuzz-2"), "{all}");
    assert!(!all.contains("dm with cc@app"), "{all}");
    assert!(
        row_with(&rows, "#13").contains("db-fuzz-2 (was db-fuzz-fable)"),
        "the speaker is the label now, with the one it posted under beside it: {all}"
    );
    // A line older than the ref is drawn by the label it holds and given no name it never had.
    assert!(
        row_with(&rows, "#3").contains("db-fuzz-2") && !row_with(&rows, "#3").contains("(was"),
        "{all}"
    );
}

pub(super) fn host_roster(a: &mut App) {
    reply(a, rooms_reply(&[("host", 3, 1, 0)]));
    reply(
        a,
        history(
            "host",
            vec![msg(1, "host", "s-a", "session", "hello there")],
        ),
    );
    reply(
        a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "s-a", "kind": "session", "connected": false, "project": "", "label": "the doc writer"},
            {"name": "operator", "kind": "operator", "connected": true, "project": "", "label": ""},
            {"name": "cc@letibot", "kind": "external", "connected": true, "project": "other", "label": ""},
            {"name": "gk", "kind": "queue", "connected": true, "project": "", "label": ""},
        ]}),
    );
}

/// US-116: the header's `N here` was the room list's member count - every participant the room
/// knows, offline ones too - and the column under it counted the roster's connected rows, so the
/// pane said `34 here` over `33 here`. One number now: the connected count, which is what `here`
/// means, and the list's own count only until the roster arrives.
#[test]
fn the_header_and_the_column_say_one_number_for_here() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 5, 1, 0)]));
    let before = screen(&mut a, 120).join("\n");
    assert!(
        before.contains("host room  5 here"),
        "no roster yet, the list's count: {before}"
    );
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "s-a", "kind": "session", "connected": false, "project": "", "label": "the doc writer"},
            {"name": "operator", "kind": "operator", "connected": true, "project": "", "label": ""},
            {"name": "cc@letibot", "kind": "external", "connected": true, "project": "other", "label": ""},
            {"name": "gk", "kind": "queue", "connected": true, "project": "", "label": ""}]}),
    );
    let all = screen(&mut a, 120).join("\n");
    assert!(all.contains("host room  3 here"), "{all}");
    assert!(!all.contains("5 here"), "one number: {all}");
}

#[test]
fn the_roster_column_shows_connected_members_with_markers_by_default() {
    let mut a = opened(1_000);
    host_roster(&mut a);
    let rows = screen(&mut a, 120);
    fits(&rows, 120);
    let all = rows.join("\n");
    assert!(all.contains("hello there"), "chat stays: {all}");
    assert!(
        row_with(&rows, "operator").contains("● op operator"),
        "{all}"
    );
    assert!(
        row_with(&rows, "cc@letibot").contains("● cc cc@letibot (other)"),
        "{all}"
    );
    assert!(row_with(&rows, "gk").contains("● q gk"), "{all}");
    assert!(row_with(&rows, "+1 hidden").contains("z lists"), "{all}");
    assert!(!all.contains('○'), "offline is a count: {all}");
    // Connected members come first, by name.
    let at = |n: &str| rows.iter().position(|r| r.contains(n)).unwrap();
    assert!(
        at("cc@letibot") < at("gk") && at("gk") < at("operator"),
        "{all}"
    );
}

#[test]
fn z_lists_the_offline_members_and_again_hides_them() {
    let mut a = opened(1_000);
    host_roster(&mut a);
    a.key(Key::Char('z'));
    let rows = screen(&mut a, 120);
    assert!(
        row_with(&rows, "○ s").contains("the doc writer"),
        "{rows:?}"
    );
    a.key(Key::Char('z'));
    assert!(!screen(&mut a, 120).join("\n").contains('○'));
}

#[test]
fn a_narrow_pane_shows_a_strip_under_the_header() {
    let mut a = opened(1_000);
    host_roster(&mut a);
    let rows = screen(&mut a, 70);
    fits(&rows, 70);
    let all = rows.join("\n");
    assert!(
        row_with(&rows, "3 here:").contains("cc@letibot, gk, operator"),
        "{all}"
    );
    assert!(!all.contains("● op"), "no column: {all}");
    let rows = screen(&mut a, 52);
    fits(&rows, 52);
    let strip = row_with(&rows, "3 here:");
    assert!(
        strip.contains(" +"),
        "the names that do not fit are counted: {strip}"
    );
}

#[test]
fn a_member_joining_shows_on_the_next_roster() {
    let mut a = opened(1_000);
    host_roster(&mut a);
    assert!(!screen(&mut a, 120).join("\n").contains("newcomer"));
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "newcomer", "kind": "session", "connected": true, "project": "", "label": ""}]}),
    );
    assert!(screen(&mut a, 120).join("\n").contains("● s newcomer"));
}

#[test]
fn a_click_on_a_member_inserts_the_mention() {
    let mut a = opened(1_000);
    host_roster(&mut a);
    let rows = screen(&mut a, 120);
    let y = rows
        .iter()
        .position(|r| r.contains("● cc cc@letibot"))
        .unwrap();
    let x = rows[y].chars().position(|c| c == '●').unwrap();
    a.key(Key::Click {
        x: x as u16,
        y: y as u16,
    });
    assert_eq!(a.editor.text(), "@cc@letibot ");
    a.key(Key::Click {
        x: x as u16,
        y: y as u16,
    });
    assert_eq!(a.editor.text(), "@cc@letibot @cc@letibot ");
}

#[test]
fn an_error_is_drawn_under_the_chat() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        json!({"error": "the room coordinator is not reachable"}),
    );
    let all = screen(&mut a, 80).join("\n");
    assert!(
        all.contains("the room coordinator is not reachable"),
        "{all}"
    );
}

#[test]
fn the_chat_stays_on_the_newest_message_and_page_up_goes_back() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 60, 0)]));
    let rows: Vec<Value> = (1..=60)
        .map(|i| msg(i, "host", "s-a", "session", &format!("line number {i}")))
        .collect();
    reply(&mut a, history("host", rows));
    let all = screen(&mut a, 120).join("\n");
    assert!(all.contains("line number 60"), "{all}");
    assert!(!all.contains("line number 1 "), "{all}");
    a.key(Key::PageUp);
    let all = screen(&mut a, 120).join("\n");
    assert!(!all.contains("line number 60"), "{all}");
    // New news arrives while scrolled back: the view stays where it was.
    reply(
        &mut a,
        history(
            "host",
            vec![msg(61, "host", "s-a", "session", "line number 61")],
        ),
    );
    let all = screen(&mut a, 120).join("\n");
    assert!(!all.contains("line number 61"), "{all}");
    a.key(Key::PageDown);
    a.key(Key::PageDown);
    a.key(Key::PageDown);
    let all = screen(&mut a, 120).join("\n");
    assert!(all.contains("line number 61"), "{all}");
}

#[test]
fn the_view_survives_a_tiny_window() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 1, 0)]));
    for (cols, h) in [(20, 8), (30, 4), (80, 3)] {
        let rows = a.screen(cols, h);
        fits(&rows, cols);
    }
}

#[test]
fn a_project_channel_and_its_members_are_named_not_keyed() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        json!({"type": "rooms", "rows": [
            {"id": "host", "kind": "host", "project": "", "members": 1, "last_seq": 0, "unread": 0},
            {"id": PROJECT, "kind": "project", "project": "ab12cd34ef56", "label": "rano",
             "members": 1, "last_seq": 2, "unread": 0}]}),
    );
    a.key(Key::Down);
    reply(
        &mut a,
        history(PROJECT, vec![msg(2, PROJECT, "s-1791", "session", "built")]),
    );
    reply(
        &mut a,
        json!({"type": "roster", "room": PROJECT, "rows": [
            {"name": "s-1791", "kind": "session", "connected": true, "project": "", "label": "rano 1791"}]}),
    );
    let all = screen(&mut a, 100).join("\n");
    assert!(all.contains("#rano"), "{all}");
    assert!(!all.contains("ab12cd34ef56"), "{all}");
    assert!(all.contains("rano 1791"), "{all}");
}

#[test]
fn scrolling_to_the_first_line_asks_for_the_page_before_it_once() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 1, 400, 0)]));
    let rows: Vec<Value> = (201..=400)
        .map(|n| msg(n, "host", "s-a", "session", "line"))
        .collect();
    reply(&mut a, history("host", rows));
    a.take_actions();
    // The first draw follows the tail; scrolling all the way back reaches the first line.
    let _ = screen(&mut a, 100);
    for _ in 0..400 {
        a.key(Key::PageUp);
        let _ = screen(&mut a, 100);
    }
    let asked: Vec<Value> = a
        .take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::RoomChat { op, id } if id.as_deref() == Some("older:host") => Some(op),
            _ => None,
        })
        .collect();
    assert_eq!(
        asked,
        vec![json!({"type": "read", "room": "host", "before": 201, "last": 200})],
        "asked once while the page is in flight"
    );
    // The page lands: it joins the list above, and the room is not exhausted.
    let older: Vec<Value> = (1..=200)
        .map(|n| msg(n, "host", "s-a", "session", "older"))
        .collect();
    reply_as(&mut a, "older:host", history("host", older));
    assert_eq!(
        a.rooms
            .messages(&crate::app::rooms::Chan::Room("host".into()))
            .len(),
        400
    );
    assert!(!a.rooms.oldest_known.contains("host"));
    // An empty page says the stored history starts here.
    reply_as(&mut a, "older:host", history("host", Vec::new()));
    assert!(a.rooms.oldest_known.contains("host"));
}

/// `/invite` asks the room to let a session into a named project room, and its answer is said in
/// the conversation whether the pane is open or not; a refusal says why. Both verbs are checked
/// against the wire `Request` they must be: the operator's seat is what answers them, and its side
/// of the door is pinned in `crates/harnessd/tests/room_chat.rs`.
#[test]
fn invite_asks_for_a_guest_and_says_the_answer() {
    let mut a = app();
    let sent = a.command("invite fuzzing project/aaaaaaaaaaaa");
    assert_eq!(
        sent,
        Some(Action::RoomChat {
            op: json!({"type": "invite", "room": "project/aaaaaaaaaaaa", "session": "fuzzing"}),
            id: Some("invite:fuzzing:project/aaaaaaaaaaaa".into()),
        })
    );
    let Some(Action::RoomChat { op, .. }) = sent.as_ref() else {
        panic!("`/invite` composed no room request")
    };
    assert!(
        matches!(
            serde_json::from_value::<letibot_room::Request>(op.clone()),
            Ok(letibot_room::Request::Invite { .. })
        ),
        "the composed op is not the room's `invite`: {op}"
    );
    let left = a.command("leave fuzzing project/aaaaaaaaaaaa");
    let Some(Action::RoomChat { op, .. }) = left.as_ref() else {
        panic!("`/leave` composed no room request")
    };
    assert!(
        matches!(
            serde_json::from_value::<letibot_room::Request>(op.clone()),
            Ok(letibot_room::Request::Leave { .. })
        ),
        "the composed op is not the room's `leave`: {op}"
    );
    a.apply(ServerFrame::RoomChat {
        client_request_id: "invite:fuzzing:project/aaaaaaaaaaaa".into(),
        reply: json!({"type": "roster", "room": "project/aaaaaaaaaaaa", "rows": []}),
    });
    assert!(
        text_of(&a).contains("fuzzing is a guest of project/aaaaaaaaaaaa"),
        "{}",
        text_of(&a)
    );
    a.apply(ServerFrame::RoomChat {
        client_request_id: "leave:fuzzing:serenedb".into(),
        reply: json!({"type": "refused", "why": "`serenedb` is not a room you can see"}),
    });
    assert!(
        text_of(&a).contains("/leave fuzzing serenedb was refused"),
        "{}",
        text_of(&a)
    );
    // With no room named and none selected, nothing is sent and the line says what is missing.
    assert_eq!(a.command("invite fuzzing"), None);
    assert!(text_of(&a).contains("needs a room"), "{}", text_of(&a));
}

fn text_of(a: &App) -> String {
    a.notice.clone().unwrap_or_default()
}

/// A room read to its end is 0 unread, and stays 0 after a poll and after a new head attaches and
/// is told the daemon's marks. The other channel holds the cursor, so the ack alone cannot do it.
#[test]
fn a_read_room_stays_read_after_a_poll_and_a_reattach() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 7, 2), (PROJECT, 2, 12, 3)]),
    );
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(4, "host", "s-a", "session", "one"),
                msg(7, "host", "s-b", "session", "two"),
            ],
        ),
    );
    let sent = raw_ops(&mut a);
    assert!(
        sent.contains(&json!({"type": "mark", "key": "host", "seq": 7})),
        "{sent:?}"
    );
    assert_eq!(
        a.rooms
            .unread(&crate::app::rooms::Chan::Room("host".into())),
        0
    );
    assert_eq!(
        a.rooms
            .unread(&crate::app::rooms::Chan::Room(PROJECT.into())),
        3
    );
    // A poll brings the coordinator's count back, which still holds the room's two.
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 7, 2), (PROJECT, 2, 12, 3)]),
    );
    assert_eq!(
        a.rooms
            .unread(&crate::app::rooms::Chan::Room("host".into())),
        0
    );

    // A head attaching later has no marks of its own until the daemon answers.
    let mut b = app();
    b.clock(1_000);
    b.rooms_poll();
    reply(&mut b, rooms_reply(&[("host", 2, 7, 2)]));
    assert_eq!(
        b.rooms
            .unread(&crate::app::rooms::Chan::Room("host".into())),
        2
    );
    reply(&mut b, json!({"type": "marks", "marks": {"host": 7}}));
    assert_eq!(
        b.rooms
            .unread(&crate::app::rooms::Chan::Room("host".into())),
        0
    );
    assert_eq!(b.rooms.unread_total(), 0);
}

/// Only what follows the mark counts when the coordinator's cursor is behind it.
#[test]
fn a_new_message_after_the_mark_counts_alone() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 7, 2)]));
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(4, "host", "s-a", "session", "one"),
                msg(7, "host", "s-b", "session", "two"),
            ],
        ),
    );
    reply(&mut a, rooms_reply(&[("host", 2, 8, 3)]));
    assert_eq!(
        a.rooms
            .unread(&crate::app::rooms::Chan::Room("host".into())),
        1
    );
}

/// A DM read before a reattach is not unread after it.
#[test]
fn a_read_dm_stays_read_after_a_reattach() {
    let mut b = app();
    b.clock(1_000);
    reply(
        &mut b,
        history(
            "dm",
            vec![json!({"seq": 5, "ts": 1, "room": "dm", "author": "s-a",
            "kind": "session", "text": "hi", "to": "operator"})],
        ),
    );
    let dm = crate::app::rooms::Chan::Dm("s-a".into());
    assert_eq!(b.rooms.unread(&dm), 1);
    reply(&mut b, json!({"type": "marks", "marks": {"dm:s-a": 5}}));
    assert_eq!(b.rooms.unread(&dm), 0);
}

/// A click on a channel's name enters it as Enter in the switcher does, the pointer is a hand over
/// the name, and a click one cell past it does nothing.
#[test]
fn a_click_on_a_channel_name_enters_it() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 7, 0), (PROJECT, 2, 12, 3)]),
    );
    let rows = screen(&mut a, 120);
    let label = a.rooms_name(&crate::app::rooms::Chan::Room(PROJECT.into()));
    let y = rows
        .iter()
        .position(|r| r.contains(&label))
        .expect("the project row");
    let x = rows[y].chars().position(|c| c == '#').unwrap() as u16;
    // The cell right after the list column is the separator's, one past the row's rectangle.
    let w = rows[y].chars().position(|c| c == '│').unwrap() as u16;
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room("host".into()))
    );
    a.hover_at(x, y as u16);
    assert_eq!(a.take_pointer(), Some(true), "no hand over the name");
    // One cell outside the list column is the separator, not the row.
    a.key(Key::Click { x: w, y: y as u16 });
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room("host".into())),
        "a click past the name entered the room"
    );
    a.key(Key::Click { x, y: y as u16 });
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Room(PROJECT.into()))
    );
}

/// Only a whole token the room parses is a ref; a numeric suffix of a bad token is not one.
#[test]
fn a_room_ref_token_is_exactly_what_the_room_parser_accepts() {
    let text = "read #12171, then lab1x1#12; and 42";
    let (local, end) = crate::app::rooms::message_ref_at(text, 5).expect("a local ref");
    assert_eq!(local.to_string(), "#12171");
    assert_eq!(&text[..end], "read #12171");
    let remote_at = text.find("lab1x1").unwrap();
    let (remote, _) = crate::app::rooms::message_ref_at(text, remote_at).expect("a remote ref");
    assert_eq!(remote.host.as_deref(), Some("lab1x1"));
    assert_eq!(remote.seq, 12);
    let bare_at = text.find("42").unwrap();
    assert_eq!(
        crate::app::rooms::message_ref_at(text, bare_at).map(|(r, _)| r.seq),
        Some(42),
        "the room's parser accepts a bare seq"
    );
    for bad in ["#", "#abc", "#0", "#12x"] {
        assert!(crate::app::rooms::message_ref_at(bad, 0).is_none(), "{bad}");
    }
    let malformed = "bad #abc123";
    assert!(
        malformed
            .char_indices()
            .all(|(at, _)| crate::app::rooms::message_ref_at(malformed, at).is_none()),
        "the 123 suffix did not become a ref"
    );
}

fn with_sessions(a: &mut App) {
    let mut asking = brief("s-y", "beta", false);
    asking.waits_on_operator = 1;
    a.sessions = vec![brief("s-x", "alpha", true), asking];
    a.rooms_sync_sessions();
}

fn row_of(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|r| r.contains(needle))
        .unwrap_or_else(|| panic!("no `{needle}` in {rows:?}"))
}

/// The operator's sessions are their own section below the rooms, with project and live state.
#[test]
fn sessions_are_a_section_below_the_rooms() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 7, 0), (PROJECT, 2, 12, 0)]),
    );
    with_sessions(&mut a);
    let rows = screen(&mut a, 120);
    let (rooms, project, sessions, alpha, beta) = (
        row_of(&rows, "Rooms"),
        row_of(&rows, "▸ host"),
        row_of(&rows, "Sessions"),
        row_of(&rows, "alpha"),
        row_of(&rows, "beta"),
    );
    assert!(
        rooms < project && project < sessions && sessions < alpha && alpha < beta,
        "{rows:#?}"
    );
    assert!(rows[alpha + 1].contains("letibot · running"), "{rows:?}");
    assert!(rows[beta + 1].contains("letibot · asking"), "{rows:?}");
    assert!(!rows.join("\n").contains("direct messages"));
}

/// Unread DMs from a session show on its row.
#[test]
fn a_sessions_unread_dm_counts_on_its_row() {
    let mut a = opened(1_000);
    with_sessions(&mut a);
    reply(
        &mut a,
        history(
            "dm",
            vec![json!({"seq": 5, "ts": 1, "room": "dm", "author": "s-x",
                "kind": "session", "text": "hi", "to": "operator"})],
        ),
    );
    let c = crate::app::rooms::Chan::Session("s-x".into());
    assert_eq!(a.rooms.unread(&c), 1);
}

/// Enter on a selected session switches to it. `m` opens the DM with it. A click is Enter.
#[test]
fn enter_and_click_switch_to_a_session_and_m_opens_the_dm() {
    let mut a = opened(1_000);
    with_sessions(&mut a);
    let c = crate::app::rooms::Chan::Session("s-x".into());
    a.rooms_go(c.clone());
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-x".into())));
    // Switching leaves the rooms view; it is opened again for the DM key.
    assert!(!a.is_open(Surface::Rooms));
    let _ = a.command("rooms");

    a.rooms_go(c.clone());
    a.key(Key::Char('m'));
    assert_eq!(
        a.rooms.selected(),
        Some(crate::app::rooms::Chan::Dm("s-x".into()))
    );

    a.rooms_go(crate::app::rooms::Chan::Room("host".into()));
    let rows = screen(&mut a, 120);
    let y = row_of(&rows, "alpha");
    let x = rows[y].chars().position(|c| c == 'a').unwrap() as u16;
    assert_eq!(
        a.key(Key::Click { x, y: y as u16 }),
        Some(Action::Switch("s-x".into()))
    );
}

/// The hint bar names the second key while a session row is selected.
#[test]
fn the_hint_names_d_for_a_session() {
    let mut a = opened(1_000);
    with_sessions(&mut a);
    a.rooms_go(crate::app::rooms::Chan::Session("s-x".into()));
    let all = screen(&mut a, 160).join("\n");
    assert!(all.contains("opens its DM"), "{all}");
}

pub(super) fn signals_reply() -> Value {
    json!({"type": "signals", "card": {
        "window_ms": 1_800_000,
        "senders": [
            {"key": "s-alpha", "msgs": 5, "acted": 3, "pending": 0, "replies": 4,
             "wakes": 4, "silent": 2, "silent_tokens": 410, "refused": 1},
            {"key": "operator", "msgs": 2, "acted": 2, "pending": 1, "replies": 3},
        ],
        "kinds": [{"key": "session", "msgs": 5, "acted": 3}],
        "forgotten": 7,
    }})
}

/// An open view asks for the scorecard on its own, slower cadence, and not in the first burst.
#[test]
fn an_open_view_asks_for_the_scorecard_every_so_often() {
    let mut a = opened(1_000);
    a.clock(3_200);
    assert!(!types(&ops(&mut a)).contains(&"signals"));
    a.clock(5_400);
    ops(&mut a);
    a.clock(19_000);
    assert!(types(&ops(&mut a)).contains(&"signals"));
}

/// The scorecard is one compact line per sender in the room list, with nothing cut silently, and
/// `/signals` says it in full.
#[test]
fn the_scorecard_renders_a_line_per_sender() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 1, 0)]));
    reply(&mut a, signals_reply());
    let screen = a.screen(100, 30).join("\n");
    assert!(screen.contains("Signal 30m"), "{screen}");
    // And the letters are named under the heading (US-116): the column never said what `r`, `z`,
    // `t` and `n` were, nor that `/signals` spells the rows in full.
    assert!(screen.contains("acted/closed · r reply/msg"), "{screen}");
    assert!(screen.contains("n refused · /signals"), "{screen}");
    assert!(screen.contains("s-alpha 3/5 60% r0.8"), "{screen}");
    assert!(screen.contains("z2/4 410t n1"), "{screen}");
    assert!(screen.contains("operator 2/2 100%"), "{screen}");
    assert!(screen.contains("7 older not counted"), "{screen}");
    let report = a.rooms.signals_report();
    assert!(report.contains("kinds\n  session 3/5"), "{report}");
}

/// An archived room is out of the channel list and out of `Ctrl+K`: it was put away, and a list
/// that still offered it would be a person walking back into a room they closed. A head sitting in
/// it when it goes is told it was archived, not that the coordinator dropped it.
#[test]
fn an_archived_room_leaves_the_list_and_the_switcher() {
    let mut a = opened(1_000);
    let rows = json!({"type": "rooms", "rows": [
        {"id": "host", "kind": "host", "members": 2, "last_seq": 1, "unread": 0},
        {"id": PROJECT, "kind": "project", "members": 3, "last_seq": 9, "unread": 0},
        {"id": "project/shipyard", "kind": "project", "members": 1, "last_seq": 4,
         "unread": 0, "archived_ms": 1_763_000_000_000i64},
    ]});
    reply(&mut a, rows);
    let chans: Vec<String> = a
        .rooms
        .channels()
        .into_iter()
        .map(|c| crate::app::rooms::RoomsView::key(&c))
        .collect();
    assert!(chans.contains(&PROJECT.to_string()), "{chans:?}");
    assert!(
        !chans.contains(&"project/shipyard".to_string()),
        "an archived room is not a channel: {chans:?}"
    );

    // The switcher is the same list, so it cannot offer it either.
    let _ = a.rooms_switcher();
    let labels: Vec<String> = crate::app::chat_nav::shown(&a)
        .into_iter()
        .map(|r| r.label)
        .collect();
    assert!(labels.iter().any(|l| l == "#ab12cd34ef56"), "{labels:?}");
    assert!(!labels.iter().any(|l| l == "#shipyard"), "{labels:?}");
    a.key(Key::Esc);

    // Sitting in the room when it is put away: the room is still in the list it came from, with
    // `archived_ms` on the row, and the sentence says which way it left.
    a.rooms.sel = Some(crate::app::rooms::Chan::Room("project/shipyard".into()));
    reply(
        &mut a,
        json!({"type": "rooms", "rows": [
            {"id": "host", "kind": "host", "members": 2, "last_seq": 1, "unread": 0},
            {"id": PROJECT, "kind": "project", "members": 3, "last_seq": 9, "unread": 0},
            {"id": "project/shipyard", "kind": "project", "members": 1, "last_seq": 4,
             "unread": 0, "archived_ms": 1_763_000_000_000i64},
        ]}),
    );
    assert_eq!(a.rooms.selected(), None);
    assert!(a.rooms.gone_archived, "the reason is the archive");
    let all = a.screen(100, 30).join("\n");
    assert!(all.contains("#shipyard is archived"), "{all}");
}

/// A room opens on its whole history with the unread divider INSIDE it, and a later poll adds to
/// what is drawn: opening is not a place the rows above the divider can fall out of.
#[test]
fn opening_a_room_keeps_the_history_above_the_unread_divider() {
    let mut a = opened(1_000);
    // The marks the daemon keeps for the operator: this head read up to 3 before it attached.
    reply(&mut a, json!({"type": "marks", "marks": {"host": 3}}));
    reply(&mut a, rooms_reply(&[("host", 2, 6, 3)]));
    let rows = (1..=6)
        .map(|i| msg(i, "host", "s-a", "session", &format!("line {i}")))
        .collect();
    reply(&mut a, history("host", rows));
    let all = screen(&mut a, 120).join("\n");
    for i in 1..=6 {
        assert!(
            all.contains(&format!("line {i}")),
            "line {i} was dropped:\n{all}"
        );
    }
    assert!(all.contains("── unread "), "no divider:\n{all}");

    // The next poll answers with the news only, as the daemon does for a `since` cursor.
    reply(
        &mut a,
        history("host", vec![msg(7, "host", "s-b", "session", "line 7")]),
    );
    let all = screen(&mut a, 120).join("\n");
    for i in 1..=7 {
        assert!(
            all.contains(&format!("line {i}")),
            "line {i} was dropped after the news landed:\n{all}"
        );
    }
    assert!(all.contains("── unread "), "no divider:\n{all}");
}

/// A channel that is opened starts where the reader stopped reading: the divider is the top row of
/// the chat column, the news is under it, and the history is one scroll up rather than gone.
#[test]
fn opening_a_room_puts_the_viewport_on_the_unread_divider() {
    let mut a = opened(1_000);
    reply(&mut a, json!({"type": "marks", "marks": {"host": 20}}));
    reply(&mut a, rooms_reply(&[("host", 2, 30, 10)]));
    let rows = (1..=30)
        .map(|i| {
            // Two speakers, so every message is a header and a body: the room is taller than the
            // pane, which is the only way the viewport's place can be read off the frame.
            let who = if i % 2 == 0 { "s-a" } else { "s-b" };
            msg(i, "host", who, "session", &format!("line {i}"))
        })
        .collect();
    reply(&mut a, history("host", rows));
    let drawn = screen(&mut a, 120);
    let all = drawn.join("\n");
    assert!(all.contains("── unread "), "no divider:\n{all}");
    let at = drawn
        .iter()
        .position(|r| r.contains("── unread "))
        .expect("the divider is drawn");
    assert_eq!(
        at, 1,
        "the divider is the first row under the header:\n{all}"
    );
    // The rows under it are the first message the reader had not seen.
    let under: String = drawn[at + 1..(at + 3).min(drawn.len())].join(" ");
    assert!(under.contains("line 21"), "{all}");
    // And the history is not dropped: the body is the whole room.
    assert!(
        a.pane_len > drawn.len(),
        "the body is the room: {}",
        a.pane_len
    );
    a.key(Key::PageUp);
    let all = screen(&mut a, 120).join("\n");
    assert!(
        !all.contains("── unread ") || all.contains("line 20"),
        "scrolling up reaches the read history:\n{all}"
    );
}

/// One dm, as the coordinator sends it: a pair, and who said it to whom.
fn dm(seq: u64, from: &str, to: &str, text: &str) -> Value {
    json!({"seq": seq, "ts": 1_793_735_794_000u64 + seq * 60_000, "room": "dm",
           "author": from, "kind": if from == "operator" { "operator" } else { "session" },
           "to": to, "text": text})
}

/// Every dm on the box, as the operator's own seat reads it.
fn every_dm(rows: Vec<Value>) -> Value {
    let last = rows.last().and_then(|m| m["seq"].as_u64()).unwrap_or(0);
    json!({"type": "history", "room": "dm", "rows": rows, "last_seq": last, "trimmed": false})
}

/// The every-dm channel is every pair's thread, grouped and newest pair first, and the pane draws a
/// rule with both names on it over each group.
#[test]
fn every_dm_is_grouped_by_pair_and_newest_pair_first() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
    reply_as(
        &mut a,
        "dms:",
        every_dm(vec![
            dm(10, "s-a", "s-b", "first between a and b"),
            dm(11, "s-b", "s-a", "answered by b"),
            dm(12, "cc@rano", "s-a", "another pair"),
        ]),
    );
    a.rooms_go(crate::app::rooms::Chan::AllDms);
    assert_eq!(a.rooms.messages(&crate::app::rooms::Chan::AllDms).len(), 3);
    let all = screen(&mut a, 120).join("\n");
    // The newest word is cc@rano's, so that pair is the first group.
    for words in ["cc@rano ↔ s-a", "s-a ↔ s-b"] {
        assert!(
            all.contains(&format!("── {words} ")),
            "no group rule for {words}:\n{all}"
        );
    }
    let at_rano = all.find("── cc@rano ↔ s-a").expect("the first rule");
    let at_ab = all.find("── s-a ↔ s-b").expect("the second rule");
    assert!(at_rano < at_ab, "newest pair first:\n{all}");
    assert!(all.contains("first between a and b"), "{all}");
    assert!(all.contains("another pair"), "{all}");
}

/// The every-dm channel is read-only: a line typed there is held in the composer and nothing is
/// sent, because the operator is a party to almost none of those rows.
#[test]
fn every_dm_refuses_a_line_and_keeps_the_words() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
    a.rooms_go(crate::app::rooms::Chan::AllDms);
    a.take_actions();
    a.set_composer("butting in");
    assert_eq!(a.key(Key::Enter), None, "nothing was sent");
    assert_eq!(
        a.editor.text(),
        "butting in",
        "the words are still the operator's"
    );
    assert!(
        a.rooms.sends.is_empty(),
        "no send record for a line that never left"
    );
    assert!(
        !raw_ops(&mut a).iter().any(|o| o["type"] == "say"),
        "no say reached the daemon"
    );
    let all = screen(&mut a, 120).join("\n");
    assert!(
        all.contains("read-only"),
        "the line says it is a read:\n{all}"
    );
}

/// Reading every dm is nobody's ack: it marks no channel seen, moves no cursor, and asks the
/// daemon for the box's dms with a request id of its own.
#[test]
fn reading_every_dm_moves_no_cursor() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 9, 0)]));
    reply(&mut a, json!({"type": "marks", "marks": {"host": 9}}));
    a.rooms_go(crate::app::rooms::Chan::AllDms);
    a.take_actions();
    a.rooms.next_poll_ms = 0;
    a.clock(4_000);
    let asked = raw_ops(&mut a);
    let dms = asked
        .iter()
        .find(|o| o["type"] == "dms")
        .unwrap_or_else(|| panic!("the poll asks for the box's dms: {asked:?}"));
    assert!(dms["last"].as_u64().is_some(), "{dms}");
    reply_as(
        &mut a,
        "dms:",
        every_dm(vec![dm(3, "s-a", "s-b", "private words")]),
    );
    let mut after = raw_ops(&mut a);
    a.screen(120, 30);
    after.extend(raw_ops(&mut a));
    assert!(
        !after
            .iter()
            .any(|o| o["type"] == "ack" || o["type"] == "mark"),
        "reading every dm moved a cursor: {after:?}"
    );
    assert_eq!(
        a.rooms.seen.get(crate::app::rooms::ALL_DMS).copied(),
        None,
        "the every-dm view is never marked seen"
    );
    assert_eq!(a.rooms.acked, 0, "the inbox cursor did not move");
}

/// `/pin N` and `/react N WORD` are the room's own frames on the open channel, and the answer is
/// said under the composer: the marks as they stand, or the room's refusal in its words.
#[test]
fn pin_and_react_mark_a_line_of_the_open_room() {
    let mut a = app();
    assert_eq!(a.command("pin 4"), None, "no room open");
    assert!(text_of(&a).contains("open one first"), "{}", text_of(&a));
    let mut a = opened(1_000);
    assert_eq!(
        a.command("pin #4"),
        Some(Action::RoomChat {
            op: json!({"type": "pin", "room": "host", "seq": 4, "on": true}),
            id: Some("mark:pin:4".into()),
        })
    );
    assert_eq!(
        a.command("unreact 4 +1"),
        Some(Action::RoomChat {
            op: json!({"type": "react", "room": "host", "seq": 4, "on": false, "word": "+1"}),
            id: Some("mark:unreact:4".into()),
        })
    );
    assert_eq!(a.command("react 4"), None, "a reaction needs its word");
    assert!(text_of(&a).contains("/react N WORD"), "{}", text_of(&a));
    assert_eq!(a.command("unpin x"), None);

    reply_as(
        &mut a,
        "mark:react:4",
        json!({"type": "marked", "room": "host", "seq": 4,
               "marks": {"pinned": {"by": "operator", "ms": 1, "author": "s-a", "ts": 0,
                                    "text": "ship it"},
                         "reactions": {"+1": ["operator", "s-a"]}}}),
    );
    assert_eq!(text_of(&a), "#4: pinned, +1 2");
    reply_as(
        &mut a,
        "mark:pin:9",
        json!({"type": "refused", "id": null,
               "why": {"refused": "unknown_message", "seq": 9}}),
    );
    assert!(
        text_of(&a).starts_with("/pin 9 was refused: #9 is not a message"),
        "{}",
        text_of(&a)
    );
}

/// The rooms' answers a marks read: a room's pins and reactions, by the line's `seq`.
fn marks_reply(room: &str, rows: Value) -> Value {
    json!({"type": "marks", "room": room, "rows": rows})
}

/// A pinned line as the room answers it, with what the pin kept of it.
fn pinned(seq: u64, ms: u64, author: &str, text: &str) -> Value {
    json!({"seq": seq, "pinned": {"by": "operator", "ms": ms, "author": author,
                                     "ts": 1_793_735_794_000u64, "text": text}})
}

/// The poll asks for the open room's own marks - its pins and reactions - as a request of its
/// own beside the read: a `marks` op naming a room is the room's, the one naming none is the
/// seat's reading cursors.
#[test]
fn the_open_room_asks_for_its_marks() {
    let mut a = opened(1_000);
    a.take_actions();
    a.rooms.next_poll_ms = 0;
    a.clock(5_000);
    let asked = raw_ops(&mut a);
    assert!(
        asked
            .iter()
            .any(|o| o["type"] == "marks" && o["room"] == "host"),
        "the poll asks the host room for its marks: {asked:?}"
    );
    // A dm channel asks for the one `dm` room, and the every-dm view asks for nothing: it draws
    // other seats' talk and marks none of it.
    a.rooms_open_dm("s-a".into());
    a.take_actions();
    a.rooms.next_poll_ms = 0;
    a.clock(7_000);
    let asked = raw_ops(&mut a);
    assert!(
        asked
            .iter()
            .any(|o| o["type"] == "marks" && o["room"] == "dm"),
        "a dm channel asks for the dm room's marks: {asked:?}"
    );
    a.rooms_go(crate::app::rooms::Chan::AllDms);
    a.take_actions();
    a.rooms.next_poll_ms = 0;
    a.clock(9_000);
    let asked = raw_ops(&mut a);
    assert!(
        !asked.iter().any(|o| o["type"] == "marks"),
        "every dm draws no marks: {asked:?}"
    );
}

/// A room's marks read draws the pin glyph and the reaction counts on the lines they belong to,
/// and the pinned strip over the chat.
#[test]
fn a_pin_and_a_reaction_draw_on_the_line_and_in_the_pinned_strip() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(1, "host", "s-a", "session", "the gate is green"),
                msg(2, "host", "s-b", "session", "ship it"),
            ],
        ),
    );
    reply(
        &mut a,
        marks_reply(
            "host",
            json!([
                pinned(1, 2_000, "s-a", "the gate is green"),
                {"seq": 2, "reactions": {"+1": ["operator", "s-b"], "lgtm": ["s-a"]}},
            ]),
        ),
    );
    let rows = a.screen(120, 30);
    fits(&rows, 120);
    let all = rows.join("\n");
    assert!(
        rows.iter()
            .any(|r| r.contains("📌 #1 s-a: the gate is green")),
        "the strip names the pin with its words:\n{all}"
    );
    assert!(
        rows.iter().any(|r| r.contains("#1 📌")),
        "the pinned line wears the glyph beside its seq:\n{all}"
    );
    assert!(
        rows.iter().any(|r| r.contains("#2 +1×2 lgtm×1")),
        "the reaction counts sit on the line:\n{all}"
    );
}

/// The pinned strip folds to one line on a short pane, and a pane too short for even that keeps
/// its rows for the chat.
#[test]
fn the_pinned_strip_folds_to_one_line_on_a_short_pane() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(1, "host", "s-a", "session", "the gate is green"),
                msg(2, "host", "s-b", "session", "ship it"),
            ],
        ),
    );
    reply(
        &mut a,
        marks_reply(
            "host",
            json!([
                pinned(1, 2_000, "s-a", "the gate is green"),
                pinned(2, 3_000, "s-b", "ship it"),
            ]),
        ),
    );
    // A tall pane gives each pin a row of its own, newest pin first.
    let tall = a.screen(120, 40);
    let strip = |rows: &[String]| -> Vec<String> {
        rows.iter()
            .filter(|r| r.contains("📌 #") || r.contains("pinned"))
            .cloned()
            .collect()
    };
    let named = strip(&tall);
    assert_eq!(
        named.len(),
        2,
        "one row a pin: {named:?}\n{}",
        tall.join("\n")
    );
    assert!(named[0].contains("#2 s-b: ship it"), "{named:?}");
    assert!(named[1].contains("#1 s-a: the gate is green"), "{named:?}");

    // A short pane folds the strip to one line that counts them and names the newest.
    let short = a.screen(120, 12);
    fits(&short, 120);
    let folded = strip(&short);
    assert_eq!(
        folded.len(),
        1,
        "one line: {folded:?}\n{}",
        short.join("\n")
    );
    assert!(
        folded[0].contains("📌 2 pinned · #2 s-b: ship it"),
        "{folded:?}"
    );
    // Nothing of the per-pin rows survives the fold.
    assert!(
        !short.iter().any(|r| r.contains("📌 #1")),
        "{}",
        short.join("\n")
    );
}

/// More pins than the strip has rows: the newest two keep a row each, a third row counts the rest,
/// and the folded line of a short pane counts them all.
#[test]
fn a_strip_of_more_pins_than_its_rows_counts_the_rest() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 5, 0)]));
    reply(
        &mut a,
        history(
            "host",
            (1..=5)
                .map(|seq| msg(seq, "host", "s-a", "session", &format!("line {seq}")))
                .collect(),
        ),
    );
    reply(
        &mut a,
        marks_reply(
            "host",
            serde_json::Value::Array(
                (1..=5)
                    .map(|seq| pinned(seq, 1_000 + seq * 1_000, "s-a", &format!("line {seq}")))
                    .collect(),
            ),
        ),
    );
    let tall = a.screen(120, 40);
    let strip: Vec<String> = tall
        .iter()
        .filter(|r| r.contains("📌 #") || r.contains("more pinned"))
        .cloned()
        .collect();
    assert_eq!(strip.len(), 3, "three rows: {strip:?}\n{}", tall.join("\n"));
    assert!(strip[0].contains("📌 #5 s-a: line 5"), "{strip:?}");
    assert!(strip[1].contains("📌 #4 s-a: line 4"), "{strip:?}");
    assert!(strip[2].contains("📌 +3 more pinned"), "{strip:?}");

    let short = a.screen(120, 12);
    fits(&short, 120);
    let folded: Vec<String> = short
        .iter()
        .filter(|r| r.contains("5 pinned"))
        .cloned()
        .collect();
    assert_eq!(
        folded.len(),
        1,
        "one line: {folded:?}\n{}",
        short.join("\n")
    );
    assert!(
        folded[0].contains("📌 5 pinned · #5 s-a: line 5"),
        "{folded:?}"
    );
    assert!(
        !short.iter().any(|r| r.contains("more pinned")),
        "{}",
        short.join("\n")
    );
}

/// A mark the daemon pushes changes the line and the strip in place, with no poll and no read:
/// an unpin takes both away again.
#[test]
fn a_pushed_mark_changes_the_line_and_the_strip_in_place() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(1, "host", "s-a", "session", "the gate is green"),
                msg(2, "host", "s-b", "session", "ship it"),
            ],
        ),
    );
    let before = a.screen(120, 30).join("\n");
    assert!(!before.contains("📌"), "nothing is marked yet:\n{before}");

    a.apply(ServerFrame::RoomChatMarkMoved {
        room: "host".into(),
        seq: 2,
        marks: json!({"pinned": {"by": "s-a", "ms": 5, "author": "s-b", "ts": 1,
                                 "text": "ship it"},
                      "reactions": {"+1": ["s-a"]}}),
    });
    let after = a.screen(120, 30).join("\n");
    assert!(after.contains("📌 #2 s-b: ship it"), "{after}");
    assert!(after.contains("#2 📌 +1×1"), "{after}");

    // An unpin with no reaction left: the room answers empty marks and both glyphs go.
    a.apply(ServerFrame::RoomChatMarkMoved {
        room: "host".into(),
        seq: 2,
        marks: json!({}),
    });
    let after = a.screen(120, 30).join("\n");
    assert!(!after.contains("📌"), "the marks are gone: {after}");
}

/// The answer to a `/pin` is the line's marks as they stand now, and they land in the view: the
/// room skips the connection that made the mark, so this answer is the one copy this head gets.
#[test]
fn a_pin_answer_puts_the_mark_on_the_line() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 1, 0)]));
    reply(
        &mut a,
        history("host", vec![msg(1, "host", "s-a", "session", "ship it")]),
    );
    let _ = a.command("pin 1");
    reply_as(
        &mut a,
        "mark:pin:1",
        json!({"type": "marked", "room": "host", "seq": 1,
               "marks": {"pinned": {"by": "operator", "ms": 1, "author": "s-a", "ts": 0,
                                    "text": "ship it"}}}),
    );
    assert!(
        a.rooms.marks["host"][&1].pinned.is_some(),
        "the answer's marks landed: {:?}",
        a.rooms.marks
    );
    let rows = a.screen(120, 30);
    assert!(
        rows.iter().any(|r| r.contains("📌 #1 s-a: ship it")),
        "{}",
        rows.join("\n")
    );

    let _ = a.command("unpin 1");
    reply_as(
        &mut a,
        "mark:unpin:1",
        json!({"type": "marked", "room": "host", "seq": 1, "marks": {}}),
    );
    assert!(
        a.rooms
            .marks
            .get("host")
            .is_none_or(|m| !m.contains_key(&1)),
        "an unpinned line holds no marks: {:?}",
        a.rooms.marks
    );
    let rows = a.screen(120, 30);
    assert!(!rows.join("\n").contains("📌"), "{}", rows.join("\n"));
}

/// A pane's rows with the clock's digits frozen and the padding trimmed, so a golden does not
/// depend on the runner's zone: the time column is the only `HH:MM` in a room row.
fn frozen(rows: &[String]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let r = r.trim_end();
            let b = r.as_bytes();
            let at = (0..b.len().saturating_sub(4)).find(|&i| {
                b[i].is_ascii_digit()
                    && b[i + 1].is_ascii_digit()
                    && b[i + 2] == b':'
                    && b[i + 3].is_ascii_digit()
                    && b[i + 4].is_ascii_digit()
            });
            match at {
                Some(i) => format!("{}HH:MM{}", &r[..i], &r[i + 5..]),
                None => r.to_string(),
            }
        })
        .collect()
}

/// One room line carrying a pin and two reactions, rendered at the three widths a room pane is
/// asked about: the marks stay on the line and inside the pane at each.
#[test]
fn a_marked_line_renders_at_40_80_and_120_columns() {
    for cols in [40, 80, 120] {
        let mut a = opened(1_793_735_794_000 + 120_000);
        reply(&mut a, rooms_reply(&[("host", 2, 2, 0)]));
        reply(
            &mut a,
            history(
                "host",
                vec![
                    msg(1, "host", "s-a", "session", "the gate is green"),
                    msg(2, "host", "s-b", "session", "ship it"),
                ],
            ),
        );
        reply(
            &mut a,
            marks_reply(
                "host",
                json!([
                    {"seq": 1,
                     "pinned": {"by": "operator", "ms": 2_000, "author": "s-a",
                                "ts": 1_793_735_794_000u64, "text": "the gate is green"},
                     "reactions": {"+1": ["operator", "s-b"], "lgtm": ["s-a"]}},
                ]),
            ),
        );
        let rows = frozen(&a.screen(cols, 24));
        fits(&rows, cols);
        let all = rows.join("\n");
        assert_eq!(golden(&format!("rooms-marks-{cols}.txt"), all.clone()), all);
        assert!(all.contains("📌 #1 s-a:"), "{cols} cols: {all}");
        assert!(all.contains("+1×2 lgtm×1"), "{cols} cols: {all}");
        if cols == 40 {
            assert!(all.contains("#1 📌"), "{cols} cols: {all}");
        } else {
            assert!(all.contains("#1 📌 +1×2 lgtm×1"), "{cols} cols: {all}");
        }
    }
}
