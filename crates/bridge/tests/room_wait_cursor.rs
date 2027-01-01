//! The waiter's print moves the SEAT's cursor. The plugin's waiter is a `while :` loop that
//! restarts this binary for every message, so a seat's place in the log has to live where the loop
//! cannot lose it: on the coordinator. The mark in the folder is a backstop for one attention read
//! beside another - it is keyed by the handle, and a fresh process of a renamed or moved seat has
//! none. The cursor is the seat's and outlives every one of them.
//!
//! ONE test: it sets the seat's environment, which the binary shares, and holds the env lock while
//! it does.

use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::rooms::{self, Attention, NAME_ENV, RoomLink, handle, wait_marked};
use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Event, Request, Response, Room, Seat, Speaker, room_name};
use serde_json::{Value, json};

/// One row in the box-wide room, by a session that nothing drives. A line there that names nobody
/// is refused to a session, so the rows the seat is for carry `@who` and the ones it is NOT for name
/// another seat: those pass no attention of this seat's, and no ack of the seat's may read them.
fn say(speaker: &Client, n: usize, to: Option<&str>) -> u64 {
    let text = match to {
        Some(who) => format!("@{who} row {n} for you"),
        None => format!("@s-b chatter {n}"),
    };
    match speaker
        .request(&Request::Say {
            id: format!("s{n}"),
            room: "host".into(),
            text,
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        })
        .expect("said")
    {
        Response::Said { message, .. } => message.seq,
        other => panic!("{other:?}"),
    }
}

/// Where the coordinator says the seat stands, read over the bridge's own connection.
fn cursor(link: &RoomLink) -> u64 {
    let reply = link.inbox(Attention::ToMe, 200).expect("inbox");
    reply["cursor"].as_u64().unwrap_or(0)
}

/// The seqs an `inbox` answer carries.
fn rows(reply: &Value) -> Vec<u64> {
    reply
        .get("rows")
        .and_then(|r| r.as_array())
        .map(|rows| rows.iter().filter_map(|m| m["seq"].as_u64()).collect())
        .unwrap_or_default()
}

/// What the seat's `to_me` inbox still holds, as seqs.
fn inbox_rows(link: &RoomLink) -> Vec<u64> {
    rows(&link.inbox(Attention::ToMe, 200).expect("inbox"))
}

/// One pass of the waiter: a process of its own, a mark of its own, the same seat.
fn pass(socket: &std::path::Path, mark: &std::path::Path, secs: u64) -> (i32, String) {
    let link = RoomLink::at(socket);
    wait_marked(
        &link,
        Attention::ToMe,
        Instant::now() + Duration::from_secs(secs),
        Some(mark),
    )
}

/// A waiter prints what the seat had not read and MOVES THE CURSOR PAST IT; an ack lands on the
/// highest row it returned; and neither is lost when the coordinator restarts over its store.
#[test]
fn a_seat_read_by_a_waiter_stands_where_it_was_left() {
    let held = letibot_testenv::EnvGuard::lock();
    let dir = std::env::temp_dir().join(format!("letibot-wait-cursor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: under the binary's one env lock, held for the whole test.
    unsafe {
        std::env::set_var(NAME_ENV, "cc@wait-cursor");
        std::env::set_var("XDG_DATA_HOME", &dir);
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&dir),
        );
    }
    let store = dir.join("room.chat");
    let socket = dir.join("room.sock");
    // The handle `serve` answered with owns the coordinator: a clone of it does not keep it up.
    let server = Server::serve(&socket, Room::new()).expect("a coordinator");
    server
        .with_chat_store(&store)
        // Eleven rows in one 30 s window is the point of the test, not a flood.
        .with_budget(60);
    let speaker = Client::connect_as(
        server.path(),
        Speaker::top_level("s-a"),
        room_name(&server.name(), ""),
        Seat::Session,
        Arc::new(|_: &Event| {}),
    )
    .expect("a session");

    let bridge = RoomLink::at(&socket);
    bridge.ensure().expect("the seat is known with a cursor");

    // === A waiter prints four rows and the seat stands above them. ===
    let mut last = 0;
    for n in 1..=4 {
        last = say(&speaker, n, Some(&handle()));
    }
    let (code, printed) = pass(&socket, &dir.join("mark-a"), 20);
    assert_eq!(code, 0, "the waiter printed nothing: {printed}");
    for n in 1..=4 {
        assert!(printed.contains(&format!("row {n} for you")), "{printed}");
    }
    assert_eq!(
        cursor(&bridge),
        last,
        "a waiter printed row {last} and left the cursor behind it"
    );

    // The next pass of the loop is a new process with no mark of its own: what it printed is not
    // its to print again. This is the report - the plugin's waiter replayed rows handled long ago.
    let (code, printed) = pass(&socket, &dir.join("mark-b"), 1);
    assert_eq!(code, 30, "a printed row came back: {printed}");
    assert!(
        inbox_rows(&bridge).is_empty(),
        "the inbox still holds what the waiter printed: {:?}",
        inbox_rows(&bridge)
    );

    // === A row said after the print is still owed, and moves the cursor again. ===
    let next = say(&speaker, 5, Some(&handle()));
    let (code, printed) = pass(&socket, &dir.join("mark-c"), 20);
    assert_eq!(
        code, 0,
        "the row said after the print was not printed: {printed}"
    );
    assert!(printed.contains("row 5 for you"), "{printed}");
    assert!(!printed.contains("row 4 for you"), "{printed}");
    assert_eq!(
        cursor(&bridge),
        next,
        "and that print left the cursor behind"
    );

    // === An ack lands on the highest row it RETURNED, not on the head. ===
    let shown: Vec<u64> = (6..=8).map(|n| say(&speaker, n, Some(&handle()))).collect();
    // Two lines for another seat, ABOVE the last row this seat is shown. No door has shown them to
    // it, so no ack of its may read them for it.
    let unaddressed: Vec<u64> = (9..=10).map(|n| say(&speaker, n, None)).collect();
    let acked = rooms::call(&bridge, "room_inbox", &json!({"ack": true})).expect("inbox + ack");
    assert_eq!(
        rows(&acked),
        shown,
        "the read returned something other than the rows addressed to the seat"
    );
    assert_eq!(
        acked["acked"].as_u64(),
        shown.last().copied(),
        "an ack moved the cursor somewhere other than the highest row it returned: {acked}"
    );
    let wide = rooms::call(&bridge, "room_inbox", &json!({"attention": "all"}))
        .expect("the wide inbox reads");
    assert_eq!(
        rows(&wide),
        unaddressed,
        "an ack swept the rows above the last one it shown: {:?}",
        rows(&wide)
    );

    // === The cursor the waiter moved is in the store: a restart replays nothing. ===
    let printed = say(&speaker, 11, Some(&handle()));
    let (code, said) = pass(&socket, &dir.join("mark-d"), 20);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("row 11 for you"), "{said}");
    assert_eq!(cursor(&bridge), printed);

    server.stop();
    // Dropped before the next one serves: its drop takes the socket path with it.
    drop(server);
    let server = Server::serve(&socket, Room::new()).expect("a coordinator");
    server.with_chat_store(&store);
    let after = RoomLink::at(server.path());
    after.ensure().expect("the seat is known again");
    // A mark written before the restart is no place for a process that names another start; the
    // cursor in the store is the only thing left, and it says the seat has read all of this.
    let (code, printed) = pass(server.path(), &dir.join("mark-e"), 1);
    assert_eq!(
        code, 30,
        "a coordinator restart replayed printed rows: {printed}"
    );
    assert!(
        inbox_rows(&after).is_empty(),
        "a restart put printed rows back in the inbox: {:?}",
        inbox_rows(&after)
    );

    server.stop();
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}
