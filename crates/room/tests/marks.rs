//! Pins and reactions pushed live: a connection that follows marks hears every change it may see,
//! made by anybody but itself, and a connection that never asked hears nothing new.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Event, HOST_ROOM, Marks, OPERATOR, RING, Request, Response, Room, Seat, Speaker, project_room,
    room_name,
};

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-marks-{}-{}",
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
    marks: Receiver<(String, u64, Marks)>,
}

fn seat(server: &Server, name: &str, project: &str, seat: Seat, follows: bool) -> Seated {
    let (tx, marks) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let room = room_name(&server.name(), project);
    let tx = Mutex::new(tx);
    let hook: letibot_room::client::MarkHook = Arc::new(move |room, seq, marks| {
        let _ = tx
            .lock()
            .unwrap()
            .send((room.to_string(), seq, marks.clone()));
    });
    let speaker = Speaker::top_level(name);
    let client = match follows {
        true => Client::connect_marked(server.path(), speaker, room, seat, wake, hook),
        false => Client::connect_as(server.path(), speaker, room, seat, wake),
    }
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    Seated { client, marks }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    fn say(&self, id: &str, room: &str, text: &str) -> u64 {
        match self.call(Request::Say {
            id: id.into(),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        }) {
            Response::Said { message, .. } => message.seq,
            other => panic!("not said: {other:?}"),
        }
    }

    fn mark(&self) -> (String, u64, Marks) {
        self.marks
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed mark")
    }

    fn no_mark(&self) {
        assert!(
            self.marks.recv_timeout(Duration::from_millis(300)).is_err(),
            "no mark was pushed"
        );
    }
}

fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_seat_host("lab2x1");
    server.with_chat_store(&s.0.join("chat.log"));
    server
}

/// A seat's pin reaches the operator's follower and nobody who may not read the room; the maker has
/// its answer and no push; a client that never asked for marks keeps working and hears none.
#[test]
fn a_mark_is_pushed_to_followers_who_may_see_the_line() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let op = seat(&server, OPERATOR, "", Seat::Operator, true);
    let maker = seat(&server, "s-a1", A, Seat::Session, true);
    let other_project = seat(&server, "s-b1", B, Seat::Session, true);
    let old = seat(&server, "s-a2", A, Seat::Session, false);
    let room = project_room(A);
    let seq = op.say("ship", &room, "ship it on friday");

    match maker.call(Request::Pin {
        room: room.clone(),
        seq,
        on: true,
    }) {
        Response::Marked { marks, .. } => assert!(marks.pinned.is_some()),
        other => panic!("not pinned: {other:?}"),
    }
    let (r, s, marks) = op.mark();
    assert_eq!((r.as_str(), s), (room.as_str(), seq));
    assert_eq!(marks.pinned.expect("pinned").by, "s-a1@lab2x1");
    maker.no_mark();
    other_project.no_mark();

    maker.call(Request::React {
        room: room.clone(),
        seq,
        word: "+1".into(),
        on: true,
    });
    let (_, _, marks) = op.mark();
    assert_eq!(marks.reactions["+1"].len(), 1);
    assert!(marks.pinned.is_some(), "the whole marks, not the change");

    // The client that predates marks is untouched: its next request is answered as ever.
    match old.call(Request::Marks { room: room.clone() }) {
        Response::Marks { rows, .. } => assert_eq!(rows.len(), 1),
        other => panic!("{other:?}"),
    }
}

/// A line past the room's window is marked from the log, and the push says so.
#[test]
fn a_line_older_than_the_window_takes_a_pin_and_a_reaction() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let op = seat(&server, OPERATOR, "", Seat::Operator, true);
    let reader = seat(&server, "s-a1", A, Seat::Session, true);
    let first = op.say("first", HOST_ROOM, "the decision from last month");
    for n in 0..RING + 5 {
        op.say(&format!("fill-{n}"), HOST_ROOM, &format!("line {n}"));
    }
    match reader.call(Request::React {
        room: HOST_ROOM.into(),
        seq: first,
        word: "ok".into(),
        on: true,
    }) {
        Response::Marked { seq, marks, .. } => {
            assert_eq!(seq, first);
            assert_eq!(marks.reactions["ok"].len(), 1);
        }
        other => panic!("an old line was refused: {other:?}"),
    }
    assert_eq!(op.mark().1, first);
    match op.call(Request::Pin {
        room: HOST_ROOM.into(),
        seq: first,
        on: true,
    }) {
        Response::Marked { marks, .. } => assert_eq!(
            marks.pinned.expect("pinned").text,
            "the decision from last month"
        ),
        other => panic!("an old line was refused: {other:?}"),
    }
    assert_eq!(reader.mark().1, first);
    match op.call(Request::Pin {
        room: HOST_ROOM.into(),
        seq: first + 100_000,
        on: true,
    }) {
        Response::Refused { .. } => {}
        other => panic!("a line nobody said was pinned: {other:?}"),
    }
}
