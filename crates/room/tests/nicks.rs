//! Nicks on a real coordinator: a seat's label is display, the id is the identity, and the rules
//! that keep two live seats from answering to one name. A nick is taken, refused with its holder and
//! the next counter, freed when the holder goes, and said once in each room the seat is in.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Attention, Event, HOST_ROOM, Message, NICK, OPERATOR, Refused, Request, Response, Room, Seat,
    Speaker, project_room,
};

mod support;

use support::wait_until;

const A: &str = "aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-nicks-{}-{}",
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
    /// What the room pushed, kept so a test can wait for a line rather than poll a read.
    #[allow(dead_code)]
    heard: Receiver<Message>,
}

/// A seat on the coordinator with its own id and label, and what was pushed to it.
fn seated(server: &Server, name: &str, id: &str, nick: &str, seat: Seat, project: &str) -> Seated {
    let (tx, heard) = std::sync::mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let room = letibot_room::room_name(&server.name(), project);
    let tx = std::sync::Mutex::new(tx);
    let client = Client::connect_seated(
        server.path(),
        Speaker::top_level(name),
        room,
        seat,
        id,
        nick,
        wake,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    client.on_chat(Arc::new(move |m, _| {
        let _ = tx.lock().unwrap().send(m.clone());
    }));
    Seated { client, heard }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    fn nick(&self, nick: &str) -> Response {
        self.call(Request::Nick {
            id: String::new(),
            nick: nick.to_string(),
        })
    }
}

fn coordinator(dir: &Scratch) -> Server {
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a socket");
    // The box's half of an id, pinned: a test must not depend on the machine it runs on, and the
    // rule under test is that the *pinned* name is what an id keeps.
    server.with_seat_host("lab2x1");
    server
}

fn top(session: &str, handle: &str) -> letibot_room::Member {
    letibot_room::Member {
        session: session.into(),
        label: handle.into(),
        handle: handle.into(),
        group: letibot_room::Group::Top,
        parent: None,
        starter: None,
        depth: 0,
        live: true,
    }
}

/// A top-level member with a title of its own and the handle the tree gave it, which are not the
/// same word when two seats carry one title.
fn titled(session: &str, title: &str, handle: &str) -> letibot_room::Member {
    letibot_room::Member {
        session: session.into(),
        label: title.into(),
        handle: handle.into(),
        group: letibot_room::Group::Top,
        parent: None,
        starter: None,
        depth: 0,
        live: true,
    }
}

/// Every seat in a room, drawn as a reader sees it: `nick [seat id]`. The room's own answer, so a
/// test asserts what a head would print rather than a second rendering of the same rows.
fn roster(server: &Server, room: &str) -> Vec<String> {
    server
        .roster_rows(room)
        .into_iter()
        .map(|r| format!("{} [{}]", r.name, r.seat_id))
        .collect()
}

/// The whole point of an id: a seat is the id, and the label it is drawn by is not the identity.
#[test]
fn a_seat_keeps_its_id_and_takes_its_label() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let bridge = seated(
        &server,
        "cc@app",
        "lab2x1/cc-2e4a9c1b",
        "",
        Seat::External,
        "",
    );
    // Drawn by the name it speaks as, until it takes a label.
    assert!(
        roster(&server, HOST_ROOM).contains(&"app@lab2x1 [lab2x1/cc-2e4a9c1b]".to_string()),
        "{:?}",
        roster(&server, HOST_ROOM)
    );
    match bridge.nick("db-fuzz-fable") {
        Response::Nicked {
            id,
            nick,
            previous,
            asked,
            ..
        } => {
            assert_eq!(id, "lab2x1/cc-2e4a9c1b", "the seat is the id, unchanged");
            assert_eq!(nick, "db-fuzz-fable");
            assert_eq!(previous, "", "a first nick has nothing before it");
            assert_eq!(asked, None, "a label written as a label is taken as one");
        }
        other => panic!("a free nick is granted: {other:?}"),
    }
    assert!(
        roster(&server, HOST_ROOM)
            .contains(&"db-fuzz-fable@lab2x1 [lab2x1/cc-2e4a9c1b]".to_string()),
        "{:?}",
        roster(&server, HOST_ROOM)
    );
    // Said once in the room it is in - a reader that saw the old label has no other way to learn.
    let rows = bridge.call(Request::Read {
        room: HOST_ROOM.to_string(),
        since: 0,
        before: None,
        last: Some(10),
        thread: None,
    });
    let Response::History(history) = rows else {
        panic!("a read answers rows: {rows:?}")
    };
    let rows = history.rows;
    let said: Vec<String> = rows
        .iter()
        .filter(|m| m.text.contains("is now db-fuzz-fable"))
        .map(|m| m.text.clone())
        .collect();
    assert_eq!(said.len(), 1, "one line, not one per reader: {said:?}");
    assert!(said[0].contains("cc@app"), "it names the seat: {said:?}");
    server.stop();
}

/// A line keeps the label its author was drawn by, so a reader can be told what a seat was called
/// then: the room writes it, a caller's own claim about its label is dropped, and a line with no
/// label reads exactly as it did before the room had one.
#[test]
fn a_post_keeps_the_label_its_author_was_drawn_by() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let bridge = seated(
        &server,
        "cc@app",
        "lab2x1/cc-2e4a9c1b",
        "",
        Seat::External,
        "",
    );
    let say = |id: &str, text: &str, refs: Vec<letibot_room::Ref>| {
        let answer = bridge.call(Request::Say {
            id: id.into(),
            room: HOST_ROOM.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs,
            attachments: Vec::new(),
            kind: Default::default(),
        });
        match answer {
            Response::Said { message, .. } => message,
            other => panic!("`{text}` must land: {other:?}"),
        }
    };
    let read = || {
        let answer = bridge.call(Request::Read {
            room: HOST_ROOM.into(),
            since: 0,
            before: None,
            last: Some(20),
            thread: None,
        });
        match answer {
            Response::History(history) => history.rows,
            other => panic!("a read answers rows: {other:?}"),
        }
    };
    let row = |rows: &[Message], said: &str| -> Message {
        rows.iter()
            .find(|m| m.text == said)
            .unwrap_or_else(|| panic!("`{said}` is in the log: {rows:?}"))
            .clone()
    };
    // Drawn by the name it speaks as: there is nothing to record, and the line is what it was.
    // (`@operator` because the host room takes an addressed line and not talk.)
    let before = say("q1", "before the label @operator", Vec::new());
    assert_eq!(before.nick(), None);
    assert!(before.refs.is_empty(), "{:?}", before.refs);
    assert_eq!(
        before.line(),
        format!(
            "#{} [host] app@lab2x1: before the label @operator",
            before.seq
        )
    );
    match bridge.nick("db-fuzz-fable") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "db-fuzz-fable"),
        other => panic!("the label is free: {other:?}"),
    }
    // A ref the caller wrote about its own label is not the room's to keep.
    let claimed = letibot_room::Ref {
        kind: NICK.into(),
        id: "a-label-i-claim".into(),
    };
    let after = say("q2", "after the label @operator", vec![claimed]);
    assert_eq!(after.nick(), Some("db-fuzz-fable"));
    assert!(
        after.refs.iter().all(|r| r.id != "a-label-i-claim"),
        "the room's label replaces the caller's: {:?}",
        after.refs
    );
    // The label is the header's, not a row the message points at: a tool's line is unchanged.
    assert_eq!(after.rows_refs().count(), 0, "{:?}", after.refs);
    assert_eq!(
        after.line(),
        format!(
            "#{} [host] db-fuzz-fable@lab2x1: after the label @operator",
            after.seq
        )
    );
    // Renamed again: the older line keeps the label it was posted under, and the new one says the
    // label in force now - which is the whole of "draw the nick, with the then-name beside it".
    assert!(matches!(bridge.nick("db-fuzz-2"), Response::Nicked { .. }));
    let again = say("q3", "after the second label @operator", Vec::new());
    assert_eq!(again.nick(), Some("db-fuzz-2"));
    let rows = read();
    assert_eq!(row(&rows, "before the label @operator").nick(), None);
    assert_eq!(
        row(&rows, "after the label @operator").nick(),
        Some("db-fuzz-fable")
    );
    assert_eq!(
        row(&rows, "after the second label @operator").nick(),
        Some("db-fuzz-2")
    );
    server.stop();
}

/// A taken name says whose it is and what is free - never a random suffix, and never a silence.
#[test]
fn a_taken_nick_names_its_holder_and_the_next_counter() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let first = seated(&server, "cc@app", "lab2x1/cc-1111", "", Seat::External, "");
    assert!(matches!(
        first.nick("db-fuzz-fable"),
        Response::Nicked { .. }
    ));
    let second = seated(
        &server,
        "cc@other",
        "lab2x1/cc-2222",
        "",
        Seat::External,
        "",
    );
    match second.nick("db-fuzz-fable") {
        Response::Refused { id: None, why } => match why {
            Refused::NickTaken {
                nick,
                held_by,
                next,
            } => {
                assert_eq!(nick, "db-fuzz-fable");
                assert_eq!(held_by, "cc@app", "the holder, drawn as it names itself");
                assert_eq!(next.as_deref(), Some("db-fuzz-fable-2"));
            }
            other => panic!("a taken nick is refused as taken: {other:?}"),
        },
        other => panic!("a taken nick is refused: {other:?}"),
    }
    // The number it was offered is free, and taking it leaves the first holder alone.
    match second.nick("db-fuzz-fable-2") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "db-fuzz-fable-2"),
        other => panic!("the offered counter is free: {other:?}"),
    }
    // A name that is already numbered asks for the next number, never `-2-2`.
    match second.nick("db-fuzz-fable-2") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "db-fuzz-fable-2", "its own, unchanged"),
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// A Claude seat's own folder, taken: the label it is offered is `<folder>-claude` before any
/// counter, and it is a label the room takes. A session asking for the same name is offered the
/// counter, because a session has no folder of its own.
#[test]
fn a_taken_folder_offers_its_claude_seat_the_folder_claude_label() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let holder = seated(&server, "s-a", "", "", Seat::Session, "");
    assert!(matches!(holder.nick("arangodb"), Response::Nicked { .. }));
    let claude = seated(
        &server,
        "cc@arangodb",
        "lab2x1/cc-1111",
        "",
        Seat::External,
        "",
    );
    match claude.nick("arangodb") {
        Response::Refused {
            why:
                Refused::NickTaken {
                    nick,
                    held_by,
                    next,
                },
            ..
        } => {
            assert_eq!(nick, "arangodb");
            assert_eq!(held_by, "s-a");
            assert_eq!(
                next.as_deref(),
                Some("arangodb-claude"),
                "the folder's own Claude label comes before a counter"
            );
        }
        other => panic!("a taken folder is refused as taken: {other:?}"),
    }
    // The label it was offered is one nobody holds: taking it is what the refusal asked for.
    match claude.nick("arangodb-claude") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "arangodb-claude"),
        other => panic!("the offered label is free: {other:?}"),
    }
    // A session is offered the counter for the same taken name: it has no Claude label to prefer.
    let other = seated(&server, "s-b", "", "", Seat::Session, "");
    match other.nick("arangodb") {
        Response::Refused {
            why: Refused::NickTaken { next, .. },
            ..
        } => assert_eq!(next.as_deref(), Some("arangodb-2")),
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// The way a Claude seat is shown in the room - `cc@arangodb`, `cc-arangodb` - is not a label but
/// the folder it is that folder's seat of. Written as a nick it is taken as that folder, answered
/// with a label, and the answer says which word it read.
#[test]
fn a_claude_seats_own_spelling_names_its_folder_not_a_label() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let claude = seated(
        &server,
        "cc@arangodb",
        "lab2x1/cc-1111",
        "",
        Seat::External,
        "",
    );
    match claude.nick("cc@arangodb") {
        Response::Nicked {
            id,
            nick,
            previous,
            asked,
            ..
        } => {
            assert_eq!(id, "lab2x1/cc-1111", "the seat is the id, unchanged");
            assert_eq!(nick, "arangodb-claude");
            assert_eq!(previous, "", "a first label has nothing before it");
            assert_eq!(
                asked.as_deref(),
                Some("cc@arangodb"),
                "the answer says which word it read"
            );
        }
        other => panic!("a seat's own spelling names its folder: {other:?}"),
    }
    // `cc-<folder>` is the same spelling with a seat's local half in front of it, and the label it
    // names is the one that is free - `arangodb-claude` is a live seat's now.
    let other = seated(
        &server,
        "cc@other",
        "lab2x1/cc-2222",
        "",
        Seat::External,
        "",
    );
    match other.nick("cc-arangodb") {
        Response::Nicked { nick, asked, .. } => {
            assert_eq!(nick, "arangodb-2");
            assert_eq!(asked.as_deref(), Some("cc-arangodb"));
        }
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// A word that is not a label at all is refused with one that is - free and valid - so a seat is
/// never left guessing at the rule, and a reserved word is answered the same way.
#[test]
fn a_word_that_is_not_a_label_is_refused_with_one_that_is_free() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let claude = seated(
        &server,
        "cc@arangodb",
        "lab2x1/cc-1111",
        "",
        Seat::External,
        "",
    );
    match claude.nick("Arangodb_Bad") {
        Response::Refused { why, .. } => {
            let said = why.to_string();
            match why {
                Refused::BadNick { nick, next } => {
                    assert_eq!(nick, "arangodb_bad", "the word it was given, lowercased");
                    assert_eq!(
                        next.as_deref(),
                        Some("arangodb-bad"),
                        "the clean form of the word, which nobody holds"
                    );
                }
                other => panic!("a word that is no label is refused as one: {other:?}"),
            }
            assert!(said.contains("not a nick"), "{said}");
            assert!(
                said.contains("arangodb-bad") && said.contains("is free"),
                "the refusal offers the clean form: {said}"
            );
        }
        other => panic!("a word that is no label is refused as one: {other:?}"),
    }
    // A reserved word is no different: a seat that says `cc` is told what it can be called.
    match claude.nick("cc") {
        Response::Refused { why, .. } => {
            let said = why.to_string();
            assert!(
                matches!(&why, Refused::BadNick { next: Some(next), .. } if next == "arangodb-2"),
                "a reserved word is answered with the seat's own folder: {why:?}"
            );
            assert!(said.contains("arangodb-2"), "what it can be called: {said}");
        }
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// A name is freed when its holder is gone: a reconnect under a new label is not a second seat
/// holding the old one for ever.
#[test]
fn the_bare_name_is_free_once_its_holder_is_gone() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let first = seated(&server, "cc@app", "lab2x1/cc-1111", "", Seat::External, "");
    assert!(matches!(
        first.nick("db-fuzz-fable"),
        Response::Nicked { .. }
    ));
    drop(first);
    wait_until("the first seat to leave", || {
        server.roster_rows(HOST_ROOM).iter().all(|r| !r.connected)
    });
    let next = seated(
        &server,
        "cc@other",
        "lab2x1/cc-2222",
        "",
        Seat::External,
        "",
    );
    match next.nick("db-fuzz-fable") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "db-fuzz-fable"),
        other => panic!("a gone holder frees its name: {other:?}"),
    }
    server.stop();
}

/// A label arrives on the `Hello` too, and the hello is not the place to argue about a name: one a
/// live seat already answers to is dropped, so two seats are never drawn alike and the seat's own
/// `nick` frame is where the refusal is said.
#[test]
fn a_hello_does_not_take_a_label_another_live_seat_answers_to() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let first = seated(&server, "s-a", "", "", Seat::Session, "");
    assert!(matches!(
        first.nick("db-fuzz-fable"),
        Response::Nicked { .. }
    ));
    let second = seated(
        &server,
        "cc@other",
        "lab2x1/cc-7777",
        "db-fuzz-fable",
        Seat::External,
        "",
    );
    let rows = roster(&server, HOST_ROOM);
    assert!(
        rows.contains(&"other@lab2x1 [lab2x1/cc-7777]".to_string()),
        "drawn by the name it speaks as: {rows:?}"
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.starts_with("db-fuzz-fable@"))
            .count(),
        1,
        "one seat answers to the label: {rows:?}"
    );
    // And the seat is told why when it asks for the name itself, with the holder and the counter.
    match second.nick("db-fuzz-fable") {
        Response::Refused {
            why: Refused::NickTaken { held_by, next, .. },
            ..
        } => {
            assert_eq!(held_by, "s-a");
            assert_eq!(next.as_deref(), Some("db-fuzz-fable-2"));
        }
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// A label a session's title already gives it is held too: the rule is every live seat on the box,
/// not the bridges alone.
#[test]
fn a_sessions_own_name_is_held_as_well() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let session = seated(&server, "s-a", "", "", Seat::Session, A);
    session.call(Request::Members {
        rows: vec![top("s-a", "db-fuzz-fable")],
        root: String::new(),
        subtree: false,
    });
    let bridge = seated(&server, "cc@app", "lab2x1/cc-1111", "", Seat::External, "");
    match bridge.nick("db-fuzz-fable") {
        Response::Refused {
            why: Refused::NickTaken { held_by, next, .. },
            ..
        } => {
            assert_eq!(held_by, "s-a");
            assert_eq!(next.as_deref(), Some("db-fuzz-fable-2"));
        }
        other => panic!("a session's title holds its name: {other:?}"),
    }
    // The session itself may take the same label: it is already its own.
    match session.nick("db-fuzz-fable") {
        Response::Nicked { id, .. } => assert_eq!(id, "lab2x1/s-a", "a session's id is derived"),
        other => panic!("{other:?}"),
    }
    // And the roster names the session's seat by the pinned host, not by `uname`.
    let rows = roster(&server, &project_room(A));
    assert!(
        rows.iter()
            .any(|r| r == "db-fuzz-fable@lab2x1 [lab2x1/s-a]"),
        "{rows:?}"
    );
    server.stop();
}

/// A nick is a seat's own label: one seat cannot rename another, and a name that is not a label is
/// refused with the rule.
#[test]
fn a_seat_renames_only_itself_and_only_to_a_label() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seated(&server, "s-a", "", "", Seat::Session, A);
    let b = seated(&server, "s-b", "", "", Seat::Session, A);
    match a.call(Request::Nick {
        id: "lab2x1/s-b".to_string(),
        nick: "stolen".to_string(),
    }) {
        Response::Refused {
            why: Refused::NotYourSeat { id, yours },
            ..
        } => {
            assert_eq!(id, "lab2x1/s-b");
            assert_eq!(yours, "lab2x1/s-a");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(b.nick("stolen"), Response::Nicked { .. }));
    // Not labels: the operator's word, a bridge alias, an id's prefix, an edge dash, a capital.
    for bad in [
        "operator",
        "cc",
        "claude-code",
        "s-1792",
        "cc-1111",
        "-lead",
        "lead-",
    ] {
        match b.nick(bad) {
            Response::Refused {
                why: Refused::BadNick { .. },
                ..
            } => {}
            other => panic!("`{bad}` is no label: {other:?}"),
        }
    }
    // A name in another case is the label, lowercased: a person's spelling is not a rule.
    match b.nick("Db-Fuzz-Fable") {
        Response::Nicked { nick, .. } => assert_eq!(nick, "db-fuzz-fable"),
        other => panic!("{other:?}"),
    }
    server.stop();
}

/// A nick is the name the operator reads, so a `to` written as one reaches the seat it names; the
/// id keeps reaching it too, and the view still draws the nick.
#[test]
fn a_nick_in_a_to_reaches_the_seat_it_names() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seated(&server, "s-a", "", "", Seat::Session, A);
    a.call(Request::Members {
        rows: vec![top("s-a", "mac")],
        root: String::new(),
        subtree: false,
    });
    let b = seated(
        &server,
        "cc@app",
        "lab2x1/cc-897b5a90",
        "",
        Seat::External,
        "",
    );
    match b.nick("db-fuzz-fable") {
        Response::Nicked { .. } => {}
        other => panic!("a free nick is granted: {other:?}"),
    }

    let dm = |id: &str, to: &str, text: &str| {
        a.call(Request::Dm {
            id: id.into(),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        })
    };
    // The name a reader sees is the name a person types, and it reaches the connection drawn by it.
    match dm("1", "db-fuzz-fable", "the cache key is warm") {
        Response::Said { message, .. } => assert_eq!(
            message.to.as_deref(),
            Some("db-fuzz-fable@lab2x1"),
            "the seat behind the nick, printed by its one handle"
        ),
        other => panic!("a nick names the seat it is drawn on: {other:?}"),
    }
    // A session's handle is a name too. This one is the sender's own, so it reaches a dm to
    // itself, which the room refuses like any other dm to yourself.
    match dm("2", "mac", "and the key is cold") {
        Response::Refused {
            why: Refused::UnknownAddressee { name, .. },
            ..
        } => assert_eq!(name, "s-a"),
        other => panic!("a handle names a seat like any other: {other:?}"),
    }
    // The id itself reaches the seat, and what the operator reads is still the nick.
    match dm("3", "lab2x1/cc-897b5a90", "the key is rotated") {
        Response::Said { .. } => {}
        other => panic!("an id addresses it: {other:?}"),
    }
    assert!(
        roster(&server, HOST_ROOM)
            .iter()
            .any(|r| r == "db-fuzz-fable@lab2x1 [lab2x1/cc-897b5a90]"),
        "the view still draws the nick: {:?}",
        roster(&server, HOST_ROOM)
    );
    server.stop();
}

/// A `Hello` whose id is not one is refused at the door: an id is minted once, and a typo must not
/// become a second seat answering to the same name.
#[test]
fn an_id_that_is_not_one_is_refused_at_the_door() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let wake = Arc::new(|_: &Event| {});
    for bad in ["not-an-id", "lab2x1", "Lab2x1/s-a", "lab2x1/s-a/extra"] {
        let err = Client::connect_seated(
            server.path(),
            Speaker::top_level("cc@app"),
            letibot_room::room_name(&server.name(), ""),
            Seat::External,
            bad,
            "",
            Arc::clone(&wake) as Arc<dyn Fn(&Event) + Send + Sync>,
        )
        .err()
        .unwrap_or_else(|| panic!("`{bad}` is no seat id"));
        assert!(err.0.contains("not a seat id"), "{bad}: {err}");
    }
    // And an id that is one is let in, for the same connection name.
    let ok = Client::connect_seated(
        server.path(),
        Speaker::top_level("cc@app"),
        letibot_room::room_name(&server.name(), ""),
        Seat::External,
        "lab2x1/cc-2e4a9c1b",
        "",
        Arc::clone(&wake) as Arc<dyn Fn(&Event) + Send + Sync>,
    );
    assert!(ok.is_ok(), "{:?}", ok.err().map(|e| e.0));
    // One id is one seat: another name claiming the same id is refused, unless it says it is one
    // more connection of that seat (a bridge and its waiter do).
    let err = Client::connect_seated(
        server.path(),
        Speaker::top_level("cc@other"),
        letibot_room::room_name(&server.name(), ""),
        Seat::External,
        "lab2x1/cc-2e4a9c1b",
        "",
        Arc::clone(&wake) as Arc<dyn Fn(&Event) + Send + Sync>,
    )
    .err()
    .unwrap_or_else(|| panic!("one id is one seat"));
    assert!(err.0.contains("lab2x1/cc-2e4a9c1b"), "{err}");
    let shared = Client::connect_shared(
        server.path(),
        Speaker::top_level("cc@other"),
        letibot_room::room_name(&server.name(), ""),
        Seat::External,
        "lab2x1/cc-2e4a9c1b",
        Arc::clone(&wake) as Arc<dyn Fn(&Event) + Send + Sync>,
    );
    assert!(
        shared.is_ok(),
        "a connection that says it shares the seat is let in: {:?}",
        shared.err().map(|e| e.0)
    );
    // The operator's seat has no id of its own to mint, and says so rather than guessing one.
    let op = seated(&server, OPERATOR, "", "", Seat::Operator, "");
    assert!(matches!(op.call(Request::Rooms), Response::Rooms { .. }));
    let _ = Attention::ToMe;
    server.stop();
}

/// A bridge's or a reader's connection as its `Hello` spells it, held open while the stream lives.
fn hello(
    server: &Server,
    name: &str,
    id: &str,
    nick: &str,
) -> std::io::BufReader<std::os::unix::net::UnixStream> {
    use std::io::{BufRead, Write};
    let mut out = std::os::unix::net::UnixStream::connect(server.path()).expect("a socket");
    let frame = serde_json::json!({
        "type": "hello",
        "protocol": letibot_room::ROOM_PROTOCOL_VERSION,
        "speaker": { "session": name, "parent": null },
        "room": letibot_room::room_name(&server.name(), ""),
        "seat": "external",
        "share": true,
        "id": id,
        "nick": nick,
    });
    writeln!(out, "{frame}").expect("the hello is written");
    let mut reader = std::io::BufReader::new(out);
    let mut first = String::new();
    reader.read_line(&mut first).expect("an answer");
    assert!(first.contains("welcome"), "`{name}` is let in: {first}");
    reader
}

/// The seat is drawn by its label and a dm written to the printed handle reaches the bridge.
fn answers_to_its_label(
    server: &Server,
    bridge: &mut std::io::BufReader<std::os::unix::net::UnixStream>,
) {
    use std::io::BufRead;
    let want = "blue@lab2x1 [lab2x1/cc-2e4a9c1b]".to_string();
    assert!(
        roster(server, HOST_ROOM).contains(&want),
        "{:?}",
        roster(server, HOST_ROOM)
    );
    let from = seated(server, "s-lead", "", "", Seat::Session, "");
    match from.call(Request::Dm {
        id: "d1".into(),
        to: "blue@lab2x1".into(),
        text: "are you there".into(),
        thread: None,
        attachments: Vec::new(),
    }) {
        Response::Said { message, .. } => assert_eq!(message.to.as_deref(), Some("blue@lab2x1")),
        other => panic!("a dm to the printed handle: {other:?}"),
    }
    let patience = Some(std::time::Duration::from_secs(20));
    bridge.get_ref().set_read_timeout(patience).unwrap();
    let mut frame = String::new();
    while !frame.contains("are you there") {
        frame.clear();
        let n = bridge
            .read_line(&mut frame)
            .expect("the dm is pushed to the bridge");
        assert!(n > 0, "the room closed the bridge before the dm");
    }
}

/// The head-api reads the folder's seat over a connection of its own that outlives the bridge. A
/// bridge that reconnects behind it is still drawn by, and answers to, the label its hello names.
#[test]
fn a_reconnected_bridge_keeps_its_label_beside_an_older_reader() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let first = hello(&server, "cc@dead", "lab2x1/cc-2e4a9c1b", "blue");
    let _reader = hello(&server, "cc@dead", "", "");
    drop(first);
    wait_until("the first bridge to be gone", || {
        roster(&server, HOST_ROOM).contains(&"dead@lab2x1 [lab2x1/cc-2e4a9c1b]".to_string())
    });
    let mut bridge = hello(&server, "cc@dead", "lab2x1/cc-2e4a9c1b", "blue");
    answers_to_its_label(&server, &mut bridge);
    server.stop();
}

/// The same reader connected before any bridge, as after a coordinator restart: it names no id, so
/// it stands under the bare name, and a label it carries is not another seat's.
#[test]
fn a_reader_that_connected_first_does_not_hold_the_label_against_its_own_seat() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let _reader = hello(&server, "cc@dead", "", "blue");
    let mut bridge = hello(&server, "cc@dead", "lab2x1/cc-2e4a9c1b", "blue");
    answers_to_its_label(&server, &mut bridge);
    server.stop();
}

/// The title two packages a seat started from one brief carry, word for word: the slug of a
/// package brief's first five words.
const ONE_BRIEF: &str = "cc-letibot-d5d-rules-letibot-build-design-opus-b";

/// Two package seats of one title are drawn apart: the room prints a handle of its own for each,
/// and the line each posts carries that seat's own label, never one the other answers to too.
#[test]
fn two_seats_of_one_title_print_distinct_handles() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let first = seated(&server, "s-1798458941624212046", "", "", Seat::Session, A);
    let second = seated(&server, "s-1798403759014271358", "", "", Seat::Session, A);
    // The roster a daemon pushes when the tree hands one slug to two seats.
    first.call(Request::Members {
        rows: vec![
            titled("s-1798458941624212046", ONE_BRIEF, ONE_BRIEF),
            titled("s-1798403759014271358", ONE_BRIEF, ONE_BRIEF),
        ],
        root: String::new(),
        subtree: false,
    });
    let rows = roster(&server, &project_room(A));
    let printed = |id: &str| -> String {
        rows.iter()
            .find(|r| r.ends_with(&format!("[{id}]")))
            .and_then(|r| r.split(' ').next())
            .map(str::to_string)
            .unwrap_or_else(|| panic!("`{id}` is in the roster: {rows:?}"))
    };
    let one = printed("lab2x1/s-1798458941624212046");
    let two = printed("lab2x1/s-1798403759014271358");
    assert_ne!(one, two, "one printed handle per live seat: {rows:?}");
    // What each seat says is drawn by the same handle, so a reader of the line can tell them
    // apart - and the shared slug is nobody's label.
    let say = |who: &Seated, id: &str, text: &str| -> Message {
        match who.call(Request::Say {
            id: id.into(),
            room: project_room(A),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        }) {
            Response::Said { message, .. } => message,
            other => panic!("`{text}` must land: {other:?}"),
        }
    };
    let said_one = say(&first, "m1", "the cache tier is warm");
    let said_two = say(&second, "m2", "the parser is fixed");
    let drawn = |m: &Message| format!("{}@lab2x1", m.nick().unwrap_or(""));
    assert_eq!(drawn(&said_one), one, "{:?}", said_one.refs);
    assert_eq!(drawn(&said_two), two, "{:?}", said_two.refs);
    assert_ne!(
        said_one.nick(),
        said_two.nick(),
        "a line names the seat that said it"
    );
    server.stop();
}

/// A title two seats carry names both, whichever of them the tree handed the handle to: a dm to
/// it is refused with the two ids and never picked for one of them.
#[test]
fn a_dm_to_a_title_two_seats_share_is_refused_with_both() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let holder = seated(&server, "s-1798458941624212046", "", "", Seat::Session, A);
    let sender = seated(&server, "s-lead", "", "", Seat::Session, A);
    holder.call(Request::Members {
        rows: vec![
            titled("s-1798458941624212046", ONE_BRIEF, ONE_BRIEF),
            titled("s-1798403759014271358", ONE_BRIEF, ""),
        ],
        root: String::new(),
        subtree: false,
    });
    match sender.call(Request::Dm {
        id: "d1".into(),
        to: ONE_BRIEF.into(),
        text: "which of you is the restart meter".into(),
        thread: None,
        attachments: Vec::new(),
    }) {
        Response::Refused {
            why: Refused::Ambiguous { candidates, .. },
            ..
        } => {
            for id in [
                "lab2x1/s-1798458941624212046",
                "lab2x1/s-1798403759014271358",
            ] {
                assert!(
                    candidates.iter().any(|c| c == id),
                    "`{id}` is one of the candidates: {candidates:?}"
                );
            }
        }
        other => panic!("a title two seats carry is refused with both: {other:?}"),
    }
    server.stop();
}
