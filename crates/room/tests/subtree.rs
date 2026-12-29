//! A Claude/MCP seat's subtree room: one room per seat, its sessions in it, the seat a guest of it,
//! and a room that ends with its last member instead of outliving it.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Event, Group, HOST_ROOM, Member, Message, OPERATOR, Presence, Refused, Request, Response, Room,
    Seat, Speaker, project_room, room_name, subtree_key,
};

mod support;

use support::wait_until;

const OTHER: &str = "aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-subtree-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&p).expect("a scratch directory");
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Seated {
    client: Client,
    heard: Receiver<(Message, bool)>,
}

/// One connection, in `project`'s room (the host room for `""`).
fn seat(server: &Server, name: &str, project: &str, seat: Seat) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let room = room_name(&server.name(), project);
    let client = Client::connect_as(server.path(), Speaker::top_level(name), room, seat, wake)
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, names| {
        let _ = tx.lock().unwrap().send((m.clone(), names));
    }));
    Seated { client, heard }
}

/// The seat id a bridge mints: `<the box's short name>/cc-<something>`. NOT `server.name()`,
/// which is the ROOM's host key - the name made filename-safe with a hash after it - and is longer
/// than a seat id's host may be on a box with a dotted name, so an id built from it is refused as
/// no id at all. A bridge pins the box's short name in its runtime directory; this does the same.
fn seat_id(server: &Server) -> String {
    let dir = server
        .path()
        .parent()
        .expect("the socket is in a directory")
        .to_path_buf();
    format!("{}/cc-subtree", letibot_room::id::seat_host(&dir))
}

/// A bridge's seat: a seat id of its own, in another project's room, drawn by a handle.
fn bridge(server: &Server, handle: &str, project: &str) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let id = seat_id(server);
    let client = Client::connect_seated(
        server.path(),
        Speaker::top_level(handle),
        room_name(&server.name(), project),
        Seat::External,
        id,
        handle,
        wake,
    )
    .unwrap_or_else(|e| panic!("`{handle}` must connect: {e}"));
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, names| {
        let _ = tx.lock().unwrap().send((m.clone(), names));
    }));
    Seated { client, heard }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    /// The room's roster rows, whatever they say.
    fn roster_of(&self, room: &str) -> Vec<Presence> {
        self.roster(room).expect("the room answers")
    }

    /// The sessions in a room, by id: the operator's own row is in every roster it reads.
    fn sessions(&self, room: &str) -> Vec<String> {
        self.roster_of(room)
            .into_iter()
            .filter(|p| p.id.starts_with("s-"))
            .map(|p| p.id)
            .collect()
    }

    /// The tree a daemon pushes: `(session, title)`. A member is addressed by its session id here,
    /// so no handle is needed.
    fn members(&self, rows: &[(&str, &str)]) -> Response {
        let rows: Vec<Member> = rows
            .iter()
            .map(|(session, title)| Member {
                session: (*session).to_string(),
                label: (*title).to_string(),
                handle: String::new(),
                group: Group::Top,
                parent: None,
                starter: None,
                depth: 0,
                live: true,
            })
            .collect();
        self.call(Request::Members {
            rows,
            root: String::new(),
            // A seat's subtree room: what lets the room end with its last member.
            subtree: true,
        })
    }

    fn rooms(&self) -> Vec<String> {
        match self.call(Request::Rooms) {
            Response::Rooms { rows } => rows.into_iter().map(|r| r.id).collect(),
            other => panic!("{other:?}"),
        }
    }

    fn roster(&self, room: &str) -> Result<Vec<Presence>, Refused> {
        match self.call(Request::Roster {
            room: room.to_string(),
        }) {
            Response::Roster { rows, .. } => Ok(rows),
            Response::Refused { why, .. } => Err(why),
            other => panic!("{other:?}"),
        }
    }

    fn say(&self, id: &str, room: &str, text: &str) -> Response {
        self.call(Request::Say {
            id: id.into(),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        })
    }

    fn invite(&self, room: &str, session: &str) -> Response {
        self.call(Request::Invite {
            room: room.into(),
            session: session.into(),
        })
    }

    fn next(&self) -> (Message, bool) {
        self.heard
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a pushed message")
    }
}

#[test]
fn a_subtree_room_is_its_members_and_ends_when_the_last_one_goes() {
    let scratch = Scratch::new();
    let server = Server::serve(&scratch.0.join("room.sock"), Room::new()).expect("a room");
    let key = subtree_key("cc-2f0a");
    let room = project_room(&key);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let a = seat(&server, "s-a", &key, Seat::Session);
    let b = seat(&server, "s-b", &key, Seat::Session);

    // The seat's two sessions say who is in the room - the daemon's `Members`, replaced wholesale.
    a.members(&[("s-a", "alpha"), ("s-b", "beta")]);
    b.members(&[("s-a", "alpha"), ("s-b", "beta")]);

    // The operator sees the room and who is in it: the subtree's sessions, nobody else.
    assert!(op.rooms().contains(&room), "the operator sees the subtree");
    assert_eq!(op.sessions(&room), vec!["s-a", "s-b"]);

    // A session of another project's room does not see it, and is told why.
    let outsider = seat(&server, "s-other", OTHER, Seat::Session);
    assert!(!outsider.rooms().contains(&room));
    assert!(
        matches!(outsider.roster(&room), Err(Refused::NotYourRoom { .. })),
        "another project's room is refused by name"
    );

    // One member's link closes: the room notices it, and stays while the other is connected. What
    // is left of the tree is what the surviving member's daemon says it is.
    drop(a);
    wait_until("the room sees a member's link close", || {
        !op.roster_of(&room)
            .iter()
            .any(|p| p.id == "s-a" && p.connected)
    });
    b.members(&[("s-b", "beta")]);
    assert!(
        server.projects().contains(&key),
        "a room with a member still standing is not ended"
    );

    // The last member's LINK closing is what ends it, after its daemon has said the tree is empty:
    // nobody is connected, and there is no folder under the room, so nothing can come back to it.
    b.members(&[]);
    drop(b);
    wait_until("a subtree room ends with its last member", || {
        !server.projects().contains(&key)
    });
    // And it is not read back: a wide seat reads only a room this server holds, so a room that has
    // ended is refused rather than answered with an empty tree.
    assert!(
        op.roster(&room).is_err(),
        "an ended room is no room to read: {:?}",
        op.roster(&room)
    );
}

#[test]
fn the_seat_is_taken_into_its_subtree_room_as_a_guest() {
    let scratch = Scratch::new();
    let server = Server::serve(&scratch.0.join("room.sock"), Room::new()).expect("a room");
    let key = subtree_key("cc-2f0a");
    let room = project_room(&key);
    let a = seat(&server, "s-a", &key, Seat::Session);
    a.members(&[("s-a", "alpha")]);
    // The Claude side of the seat: a connection of its own, in the folder's project room.
    let claude = bridge(&server, "cc@acme", OTHER);

    // The session asks the seat in. `Invite` takes the seat's ID as readily as its name.
    let invited = a.invite(&room, &seat_id(&server));
    assert!(
        matches!(invited, Response::Roster { .. }),
        "the seat is taken in: {invited:?}"
    );

    // What the session says in its room reaches the seat.
    let said = a.say("r1", &room, "the build is green on my branch");
    assert!(matches!(said, Response::Said { .. }), "{said:?}");
    let (heard, _) = claude.next();
    assert_eq!(heard.author, format!("s-a@{}", server.seat_host()));
    assert_eq!(heard.room, room);

    // And the seat is drawn in the room's roster, as a guest.
    let rows = a.roster(&room).expect("its own room");
    assert!(
        rows.iter()
            .any(|p| p.id == "cc@acme" || p.name == "cc@acme"),
        "the seat is in the roster: {rows:?}"
    );

    // A seat that is not a guest of the room still hears nothing said in it.
    let outsider = seat(&server, "s-other", OTHER, Seat::Session);
    let said = a.say("r2", &room, "and nothing else is red");
    assert!(matches!(said, Response::Said { .. }), "{said:?}");
    assert!(
        outsider
            .heard
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err(),
        "another project's seat does not hear a subtree room"
    );
    // The host room is still every seat's.
    assert!(outsider.rooms().iter().any(|r| r == HOST_ROOM));
}
