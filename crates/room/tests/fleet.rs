//! The fleet room: which seats are in it, which of them it is the default for, and what a line
//! said there carries. The one thing a seat on one box cannot guess is that the seats on the
//! linked boxes read the same room, so the file asserts the room, not the link.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::chat::{FLEET_ROOM, HOST_ROOM, parse_fleet_id, project_room};
use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Group, Member, Refused, Request, Response, Room, Seat, Speaker, room_name};

const A: &str = "aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-fleet-{}-{}",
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
    heard: Receiver<letibot_room::Message>,
}

fn seat(server: &Server, name: &str, project: &str, seat: Seat) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &letibot_room::Event| {});
    let room = room_name(&server.name(), project);
    let client = Client::connect_as(server.path(), Speaker::top_level(name), room, seat, wake)
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, _names| {
        let _ = tx.lock().unwrap().send(m.clone());
    }));
    Seated { client, heard }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    /// Say in `room` (empty is the caller's default) with a kind.
    fn say(&self, id: &str, room: &str, text: &str, kind: letibot_room::SayKind) -> Response {
        self.call(Request::Say {
            id: id.into(),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind,
        })
    }

    /// A one-line announcement: the fleet room's gate lets it through unnamed.
    fn announce(&self, id: &str, room: &str, text: &str) -> Response {
        self.say(id, room, text, letibot_room::SayKind::Announce)
    }
}

fn top(session: &str, handle: &str) -> Member {
    Member {
        session: session.into(),
        label: handle.into(),
        handle: handle.into(),
        group: Group::Top,
        parent: None,
        starter: None,
        depth: 0,
        live: true,
    }
}

/// A package: a top-level row the tree says a SEAT started. `rano` beside it is a top-level
/// session a person started, which is the pair the distinction is drawn on.
fn started(session: &str, handle: &str) -> Member {
    Member {
        starter: Some("letibot@lab2x1".into()),
        ..top(session, handle)
    }
}

fn tell(s: &Seated, rows: Vec<Member>) {
    s.call(Request::Members {
        rows,
        root: String::new(),
        subtree: false,
    });
}

fn refused(r: Response) -> Refused {
    match r {
        Response::Refused { why, .. } => why,
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn said(r: Response) -> letibot_room::Message {
    match r {
        Response::Said { message, .. } => message,
        other => panic!("expected the message to be said: {other:?}"),
    }
}

/// A coordinator that names itself `lab2x1`, so a fleet line has a box to carry, and a budget no
/// test in this file spends.
fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_seat_host("lab2x1");
    server.with_chat_store(&s.0.join("chat.json"));
    server.with_budget(10_000);
    server
}

/// The default for a seat a person drives with no project of its own is the fleet room: a seat told
/// to "talk to others" that lands in a room of one box has found nobody, which is the incident this
/// room exists for. A seat that HAS a project keeps it - its work is read there and its peers are
/// woken there - and so does a package.
#[test]
fn the_default_room_is_fleet_for_a_seat_with_no_project_and_project_for_the_rest() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let bridge = seat(&server, "cc@mac", "", Seat::External);
    let mine = seat(&server, "s-asker", A, Seat::Session);
    let pkg = seat(&server, "s-pkg", A, Seat::Session);
    tell(
        &mine,
        vec![top("s-asker", "asker"), started("s-pkg", "pkg")],
    );

    let out = said(bridge.announce("1", "", "the 4080 is back on the bus"));
    assert_eq!(out.room, FLEET_ROOM, "an empty room is `fleet`: {out:?}");
    let work = said(mine.announce("2", "", "the crate builds again"));
    assert_eq!(
        work.room,
        project_room(A),
        "a seat with a project keeps it: {work:?}"
    );
    let theirs = said(pkg.announce("3", "", "build is green"));
    assert_eq!(
        theirs.room,
        project_room(A),
        "a package's default is still its project's room: {theirs:?}"
    );
}

/// A package kept out of the people's room is told where it IS and who started it, so the refusal
/// routes instead of ending a turn.
#[test]
fn a_package_is_refused_in_fleet_by_name_and_told_where_it_lives() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);
    let pkg = seat(&server, "s-pkg", A, Seat::Session);
    tell(&me, vec![top("s-asker", "asker"), started("s-pkg", "pkg")]);

    let why = refused(pkg.say(
        "1",
        FLEET_ROOM,
        "@s-asker the build is red again",
        Default::default(),
    ));
    let Refused::FleetNotInteractive { own, parent } = why.clone() else {
        panic!("a package is refused as a package: {why:?}");
    };
    assert_eq!(own, project_room(A), "its own room is named: {why}");
    assert_eq!(
        parent, "letibot@lab2x1",
        "and so is the seat that started it: {why}"
    );
    assert!(
        why.to_string().contains("dm the seat that started you"),
        "the sentence says the call that works: {why}"
    );
}

/// The fleet room's etiquette is the host room's: a line names somebody or is an announcement.
/// Two seats talking belongs in their project room or a dm.
#[test]
fn a_fleet_line_names_somebody_or_is_an_announcement() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);
    let other = seat(&server, "s-rano", A, Seat::Session);

    let why = refused(me.say(
        "1",
        FLEET_ROOM,
        "anyone seen the disk go?",
        Default::default(),
    ));
    assert_eq!(why, Refused::FleetRoomUnaddressed);

    let named = said(me.say(
        "2",
        FLEET_ROOM,
        "@s-rano anyone seen the disk go?",
        Default::default(),
    ));
    assert_eq!(named.room, FLEET_ROOM);
    let line = other
        .heard
        .recv_timeout(Duration::from_secs(5))
        .expect("the named seat is pushed the line");
    assert_eq!(line.seq, named.seq, "the same line, as pushed");

    let ann = said(me.announce("3", FLEET_ROOM, "the 4080 is back on the bus"));
    assert_eq!(
        ann.room, FLEET_ROOM,
        "an announcement names nobody and lands"
    );
}

/// One room is one thread: every fleet line carries the box that numbered it, and the id is what
/// a reply, a reaction or an ask on another box names. A copy must carry the SAME id, which is
/// why a crossing is reconstructed from the line's own origin and not re-minted here.
#[test]
fn every_fleet_line_carries_the_box_that_numbered_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);

    let root = said(me.announce("1", FLEET_ROOM, "re-enumerating the gpus"));
    let id = root.fleet_id.clone().expect("a fleet line carries an id");
    assert!(id.starts_with("lab2x1#"), "its box is the front: {id}");
    assert!(id.ends_with(&format!("#{}", root.seq)), "and its seq: {id}");
    let (origin, author, seq) = parse_fleet_id(&id).expect("the id parses back");
    assert_eq!(origin, "lab2x1");
    assert_eq!(seq, root.seq);
    assert!(!author.is_empty(), "the author's half is in the id: {id}");

    // A line in any other room carries no fleet id: the id is fleet-only.
    let project = said(me.announce("2", "", "the project's own news"));
    assert_eq!(project.room, project_room(A));
    assert_eq!(project.fleet_id, None, "only a fleet line is numbered so");
}

/// `who` is the seat's answer to "who are the others": a member is told how many it can reach and
/// how to reach one. A package's `who` stays a box listing.
#[test]
fn who_answers_a_member_with_the_reach_line_and_a_package_with_nothing() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);
    let pkg = seat(&server, "s-pkg", A, Seat::Session);
    let _bridge = seat(&server, "cc@mac", "", Seat::External);
    tell(&me, vec![top("s-asker", "asker"), started("s-pkg", "pkg")]);

    let note = match me.call(Request::Who { all: false }) {
        Response::Who { note, .. } => note,
        other => panic!("who: {other:?}"),
    };
    assert!(note.starts_with("fleet:"), "the fleet's line: {note}");
    assert!(
        note.contains("`say @<name> <text>`"),
        "and the call that reaches one: {note}"
    );

    let pkg_note = match pkg.call(Request::Who { all: false }) {
        Response::Who { note, .. } => note,
        other => panic!("who: {other:?}"),
    };
    assert!(
        pkg_note.is_empty(),
        "a package is not in the fleet: {pkg_note}"
    );
}

/// The roster of the fleet room is the seats a person drives: the room's own machinery is not one
/// of them, whatever room it is drawn in.
#[test]
fn the_fleet_roster_holds_the_seats_a_person_drives_and_not_the_machinery() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);
    let _bridge = seat(&server, "cc@mac", "", Seat::External);
    let _infra = seat(
        &server,
        "s-room-lab2x1-h-khaprov-com-0a52d0ea",
        A,
        Seat::Session,
    );

    let rows = match me.call(Request::Roster {
        room: FLEET_ROOM.into(),
    }) {
        Response::Roster { rows, .. } => rows,
        other => panic!("roster: {other:?}"),
    };
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"s-asker"), "a member: {ids:?}");
    assert!(
        rows.iter().any(|r| r.name.contains("mac")),
        "a bridge is a member: {ids:?}"
    );
    assert!(
        !ids.iter().any(|i| i.starts_with("s-room-")),
        "the room's own session is not: {ids:?}"
    );
}

/// The list a seat picks a room from leads with the one room that reaches the others - for the seat
/// whose room it is. A seat with a project of its own keeps its own rooms first and is shown the
/// fleet after them: it reads that room, and a room a seat can read belongs in the list it picks
/// one from.
#[test]
fn rooms_lists_fleet_first_for_a_seat_whose_room_it_is() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let bridge = seat(&server, "cc@mac", "", Seat::External);
    let mine = seat(&server, "s-asker", A, Seat::Session);

    let rows = match bridge.call(Request::Rooms) {
        Response::Rooms { rows } => rows,
        other => panic!("rooms: {other:?}"),
    };
    let first = rows.first().expect("at least one room");
    assert_eq!(first.id, FLEET_ROOM, "the fleet room leads: {rows:?}");
    assert_eq!(first.kind, "fleet", "and says what it is: {first:?}");

    let mine = match mine.call(Request::Rooms) {
        Response::Rooms { rows } => rows,
        other => panic!("rooms: {other:?}"),
    };
    let ids: Vec<&str> = mine.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![HOST_ROOM, project_room(A).as_str(), FLEET_ROOM],
        "its own box and project, then the room it reads across the boxes: {mine:?}"
    );
}

/// The operator's head lists `fleet` as well. The failure this is written against is a seat told to
/// talk to the others with no `fleet` anywhere in its own listing: the person who owns the fleet is
/// the last reader who should have to know its name by heart. Their box still leads - a wide seat is
/// in every room, none of the others - and the row says what it is.
#[test]
fn rooms_lists_fleet_for_the_operator_too() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let op = seat(&server, letibot_room::OPERATOR, "", Seat::Operator);

    let rows = match op.call(Request::Rooms) {
        Response::Rooms { rows } => rows,
        other => panic!("rooms: {other:?}"),
    };
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![HOST_ROOM, FLEET_ROOM],
        "their box first: {rows:?}"
    );
    let fleet = rows
        .iter()
        .find(|r| r.id == FLEET_ROOM)
        .expect("the fleet row");
    assert_eq!(fleet.kind, "fleet", "and it says what it is: {fleet:?}");
}

/// A seat the fleet holds nobody else for is told exactly that, rather than shown a list of one
/// and left to work out that it is alone.
#[test]
fn a_fleet_of_one_says_so() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);

    let note = match me.call(Request::Who { all: false }) {
        Response::Who { note, .. } => note,
        other => panic!("who: {other:?}"),
    };
    assert!(note.starts_with("fleet:"), "still the fleet's line: {note}");
    assert!(
        note.contains("only you"),
        "and it says the fleet is one: {note}"
    );
}

/// The bump to twenty added fields and no frame, so what a build at nineteen needs proved is that
/// this build's JSON still decodes there with the same meaning. These are its shapes: no fleet id,
/// no fleet root, no `note` on `who`. A field a struct does not name is dropped, which is the whole
/// compatibility claim written as an assertion instead of argued.
#[derive(serde::Deserialize)]
struct Nineteen {
    seq: u64,
    room: String,
    author: String,
    text: String,
    #[serde(default)]
    thread: Option<u64>,
    #[serde(default)]
    to: Option<String>,
}

#[derive(serde::Deserialize)]
struct NineteenWho {
    rows: Vec<serde_json::Value>,
    you: String,
}

#[test]
fn a_build_at_nineteen_reads_every_line_twenty_sends() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);

    let line = said(me.announce("1", FLEET_ROOM, "lab2x1 speaks twenty now"));
    assert!(
        line.fleet_id.is_some(),
        "the line carries what the bump added: {line:?}"
    );
    let json = serde_json::to_value(&line).expect("a fleet line serialises");
    let old: Nineteen = serde_json::from_value(json).expect("nineteen reads a fleet line");
    assert_eq!(old.seq, line.seq);
    assert_eq!(old.room, FLEET_ROOM);
    assert_eq!(old.author, line.author);
    assert_eq!(old.text, "lab2x1 speaks twenty now");
    assert_eq!(old.thread, line.thread, "its thread is the same number");
    assert_eq!(
        old.to, line.to,
        "and its addressee, which an announcement has none of"
    );

    let who = me.call(Request::Who { all: false });
    let json = serde_json::to_value(&who).expect("`who` serialises");
    let old: NineteenWho = serde_json::from_value(json).expect("nineteen reads `who`");
    assert!(!old.you.is_empty(), "the caller's own name still arrives");
    assert!(
        !old.rows.is_empty(),
        "the rows still arrive; only the note is new"
    );
}
