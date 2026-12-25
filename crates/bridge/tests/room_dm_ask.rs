//! `room_dm` with `kind: ask` on a real coordinator: the question is held in the dm between the
//! two seats, whatever project each is in. The bridge's folder is a project of its own and the
//! addressee is in none - the shape that went to the asker's project room and was refused there.
//! One test, one process: the seat and the handle are process-wide.

use std::sync::Arc;

use letibot_bridge::rooms::{self, RoomLink};
use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Event, Request, Response, Room, Seat, Speaker, room_name};
use serde_json::{Value, json};

fn seqs(history: &Value) -> Vec<u64> {
    history["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["seq"].as_u64())
        .collect()
}

#[test]
fn a_dm_that_asks_is_held_in_the_dm_not_in_the_askers_project_room() {
    letibot_testenv::isolate_data();
    let dir = std::env::temp_dir().join(format!("letibot-room-dm-ask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let work = dir.join("letibot");
    std::fs::create_dir_all(&work).unwrap();
    // SAFETY: first thing in the only test of this file, before the handle is read.
    unsafe {
        std::env::remove_var(rooms::NAME_ENV);
        // A Claude Code session id in the environment would be another seat; this test is the one
        // a bridge started without it is.
        std::env::remove_var(rooms::SESSION_ENV);
    }
    std::env::set_current_dir(&work).unwrap();
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_seat_host("lab2x1");
    // The person's own bridge, in no project: outside the asker's however its folder is keyed.
    let them = Client::connect_as(
        server.path(),
        Speaker::top_level("cc@dead"),
        room_name(&server.name(), ""),
        Seat::External,
        Arc::new(|_: &Event| {}),
    )
    .expect("the addressee");

    let link = RoomLink::at(server.path());
    link.ensure().expect("the bridge connects");
    assert_eq!(rooms::handle(), "cc@letibot");
    let project = rooms::project_of(&work);
    assert!(!project.is_empty(), "the bridge's folder is a project");
    let mine = letibot_room::project_room(&project);

    let asked = rooms::call(
        &link,
        "room_dm",
        &json!({ "to": "dead@lab2x1", "text": "which port?", "kind": "ask" }),
    )
    .expect("a dm that asks is held in the dm");
    assert_eq!(asked["type"], "asked", "{asked}");
    let ask = &asked["ask"];
    let seq = ask["seq"].as_u64().expect("the ask's seq");
    assert_eq!(ask["room"], "dm", "{asked}");
    assert_eq!(ask["asker"], "cc@letibot", "{asked}");
    assert_eq!(ask["target"], "cc@dead", "{asked}");

    // It lands in the dm, and nowhere in the asker's project room.
    let dm = rooms::call(&link, "room_read", &json!({ "room": "dm" })).unwrap();
    assert_eq!(seqs(&dm), vec![seq], "{dm}");
    let own = rooms::call(&link, "room_read", &json!({ "room": mine })).unwrap();
    assert!(
        seqs(&own).is_empty(),
        "the asker's room stayed clean: {own}"
    );

    // And the addressee owes the answer.
    match them.request(&Request::Asks).expect("the asks") {
        Response::Asks { of_me, .. } => {
            let owed: Vec<(u64, &str)> = of_me.iter().map(|a| (a.seq, a.room.as_str())).collect();
            assert_eq!(owed, vec![(seq, "dm")], "{of_me:?}");
        }
        other => panic!("{other:?}"),
    }
}
