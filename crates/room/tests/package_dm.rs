//! A PACKAGE's one door that must never be shut: the seat that started it. A package sits in its
//! project's room and nowhere else - its own daemon refuses it the host room the room answers
//! `cannot see` with - so the seat that started it has to be reachable by every form that seat is
//! printed by, with no consent ask in the way, and an ask of it has to be held where it can be
//! read.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    AskView, DM_ROOM, Event, Group, Member, Message, Refused, Request, Response, Room, Seat,
    Speaker, room_name,
};

mod support;

const PKG: &str = "cccccccccccc";
const OTHER: &str = "dddddddddddd";

/// The seat that started the package: a bridge the coordinator answers on, with the id its box
/// minted and the name the roster draws it by.
const SEAT_ID: &str = "lab2x1/cc-1a2b3c";
/// The same seat as a bridge writes it in a session's `parent`: the local half, no box on it.
const SEAT_LOCAL: &str = "cc-1a2b3c";
/// The handle the bridge greets as and the roster prints it by.
const SEAT_NAME: &str = "cc@alpha";
/// The one handle the room answers with, whichever form was typed.
const SHOWN: &str = "alpha@lab2x1";
/// A package's session id, long enough that the room draws it by its tail (`…<8>@lab2x1`) - the
/// handle a dm header prints for a seat that has no nick.
const PKG_SESSION: &str = "s-1798526585982166730";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-pkgdm-{}-{}",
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

/// One connection, in `project`'s room.
fn seat(server: &Server, name: &str, project: &str, kind: Seat) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let client = Client::connect_as(
        server.path(),
        Speaker::top_level(name),
        room_name(&server.name(), project),
        kind,
        wake,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, names| {
        let _ = tx.lock().unwrap().send((m.clone(), names));
    }));
    Seated { client, heard }
}

/// The seat that started the package, connected in another project's room under the id its box
/// minted - which is what makes `lab2x1/cc-1a2b3c` a form the room can answer.
fn starter(server: &Server) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let client = Client::connect_seated(
        server.path(),
        Speaker::top_level(SEAT_NAME),
        room_name(&server.name(), OTHER),
        Seat::External,
        SEAT_ID,
        "alpha",
        wake,
    )
    .unwrap_or_else(|e| panic!("the starter's bridge must connect: {e}"));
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

    fn dm(&self, id: &str, to: &str, text: &str) -> Response {
        self.call(Request::Dm {
            id: id.into(),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        })
    }

    fn ask(&self, id: &str, to: &str, question: &str) -> Response {
        self.call(Request::Ask {
            id: id.into(),
            room: String::new(),
            to: to.into(),
            path: String::new(),
            topic: String::new(),
            question: question.into(),
        })
    }

    fn reply(&self, id: &str, ask: u64, text: &str) -> Response {
        self.call(Request::Reply {
            id: id.into(),
            ask,
            text: text.into(),
        })
    }

    fn next(&self) -> (Message, bool) {
        self.heard
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed message")
    }
}

fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    // The box's half of every id and of every printed handle, pinned.
    server.with_seat_host("lab2x1");
    server.with_chat_store(&s.0.join("chat.json"));
    server
}

/// A top-level row of the tree a daemon pushes, drawn by `handle`.
fn top(session: &str, handle: &str) -> Member {
    Member {
        session: session.into(),
        label: session.into(),
        handle: handle.into(),
        group: Group::Top,
        parent: None,
        depth: 0,
        live: true,
        starter: None,
    }
}

/// The package's own row: the seat that started it is named ON it, and it is not the row's
/// `parent`, which names a session of the tree or nothing at all.
fn packaged(session: &str, starter: &str) -> Member {
    Member {
        starter: Some(starter.into()),
        ..top(session, "pkg")
    }
}

/// The tree the daemon of the room `s` speaks in pushes.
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

fn said(r: Response) -> Message {
    match r {
        Response::Said { message, .. } => message,
        other => panic!("expected the message to be said: {other:?}"),
    }
}

fn asked(r: Response) -> AskView {
    match r {
        Response::Asked { ask, .. } => ask,
        other => panic!("expected a held question: {other:?}"),
    }
}

/// The package, in its project's room, with its row naming the seat that started it.
fn package(server: &Server) -> Seated {
    let pkg = seat(server, "s-pkg", PKG, Seat::Session);
    tell(&pkg, vec![packaged("s-pkg", SEAT_ID)]);
    pkg
}

/// Every form the room prints for the seat that started a package is that one seat, and the dm
/// arrives with no consent ask - although the seat is a member of another project's room, which is
/// exactly what asks every other seat's leave.
#[test]
fn a_package_dms_the_seat_that_started_it_by_every_form_it_is_printed_by() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    // The starter's own room holds it as a member: this is what makes a dm to it cross projects.
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead"), top(SEAT_NAME, "alpha")],
    );
    let pkg = package(&server);

    for form in [
        SEAT_NAME, // the roster's bridge handle, which the package's own brief prints
        SEAT_ID,   // the seat id, which is what the tree names on the row
        "alpha",   // the family label the bridge answers to
        SHOWN,     // the handle the room answers with
        "lab2x1/alpha",
    ] {
        let dm = said(pkg.dm(
            "1",
            form,
            &format!("the {form} check is red: may I land it?"),
        ));
        assert_eq!(
            dm.to.as_deref(),
            Some(SHOWN),
            "`{form}` is not the one seat"
        );
        let (heard, named) = start.next();
        assert_eq!(heard.seq, dm.seq, "`{form}` reached nobody");
        assert!(named, "`{form}` arrived unaddressed");
    }
}

/// A package's question to the seat that started it cannot be said in the package's room, which
/// that seat does not read, nor in the host room, which its own daemon refuses it. `dm` is the one
/// room both read, so the question is held there rather than refused with `cannot see`.
#[test]
fn a_package_asks_its_starter_and_the_question_is_held_where_it_can_be_read() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead"), top(SEAT_NAME, "alpha")],
    );
    let pkg = package(&server);

    let ask = asked(pkg.ask("1", SEAT_NAME, "is the gate green before I push?"));
    assert_eq!(ask.room, DM_ROOM, "the ask is not held where the pair meet");
    let (heard, named) = start.next();
    assert_eq!(heard.seq, ask.seq, "the starter was pushed nothing");
    assert!(named, "the question did not name the seat it asks");

    // And the answer reaches the package, which is the whole point of holding it there.
    let answer = start.reply("a", ask.seq, "no - wait for the fmt check");
    assert!(
        matches!(answer, Response::Asked { .. }),
        "the answer did not settle the ask: {answer:?}"
    );
    let (back, _) = pkg.next();
    assert!(
        back.text.contains("wait for the fmt check"),
        "the answer did not come back to the asker: {}",
        back.text
    );
}

/// The exemption is the starter's and nobody else's: another seat of that same project still has
/// to say yes first, and the ask that asks reaches it.
#[test]
fn a_package_dms_a_stranger_in_another_project_and_still_asks_first() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let theirs = seat(&server, "s-theirs", OTHER, Seat::Session);
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead"), top("s-theirs", "theirs")],
    );
    let pkg = package(&server);

    let why = refused(pkg.dm("1", "s-theirs", "what does your box say about the flake?"));
    let Refused::DmNeedsConsent { ask, .. } = why else {
        panic!("a dm across projects to a seat that started nothing must ask its leave: {why:?}");
    };
    let (heard, named) = theirs.next();
    assert_eq!(heard.seq, ask, "the consent question reached nobody");
    assert!(
        heard.text.contains("asks to send you direct messages"),
        "the addressee gets the ask, not the dm: {}",
        heard.text
    );
    assert!(named);

    // The yes is the consent: the next dm of the same pair goes through.
    let yes = theirs.reply("c", ask, "allow for the session");
    assert!(matches!(yes, Response::Asked { .. }), "{yes:?}");
    let dm = said(pkg.dm("2", "s-theirs", "thanks - the flake is the video test"));
    assert_eq!(dm.to.as_deref(), Some("theirs@lab2x1"));
    let (heard, _) = theirs.next();
    assert_eq!(heard.text, "thanks - the flake is the video test");
}

/// The row may carry the seat as the bare `cc-<conversation>` a bridge writes as a parent, with no
/// box on it. The room puts this box's name on it and reaches the same one seat: the exemption is
/// the seat's, not the spelling's.
#[test]
fn a_starter_named_by_its_bare_conversation_is_the_same_seat() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead"), top(SEAT_NAME, "alpha")],
    );
    let pkg = seat(&server, "s-pkg", PKG, Seat::Session);
    tell(&pkg, vec![packaged("s-pkg", SEAT_LOCAL)]);

    let dm = said(pkg.dm("1", SEAT_NAME, "the fmt check is red: may I land it?"));
    assert_eq!(dm.to.as_deref(), Some(SHOWN));
    let (heard, named) = start.next();
    assert_eq!(heard.seq, dm.seq, "the bare conversation is the same seat");
    assert!(named, "the dm arrived unaddressed");
}

/// With no seat named on its row the ordinary rule stands: the room holds no starter to exempt,
/// and a dm across projects still asks.
#[test]
fn a_session_with_no_starter_named_is_a_stranger_like_any_other() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let theirs = seat(&server, "s-theirs", OTHER, Seat::Session);
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead"), top("s-theirs", "theirs")],
    );
    let plain = seat(&server, "s-plain", PKG, Seat::Session);
    tell(&plain, vec![top("s-plain", "plain")]);

    let why = refused(plain.dm("1", "s-theirs", "a word about the room"));
    assert!(
        matches!(why, Refused::DmNeedsConsent { .. }),
        "no seat started this one: {why:?}"
    );
    // And the ask that asks reaches the seat whose leave is being asked.
    let (heard, _) = theirs.next();
    assert!(
        heard.text.contains("asks to send you direct messages"),
        "the addressee gets the ask, not the dm: {}",
        heard.text
    );
}

/// The other half of the relation, which the coordinator of a package hits first: answering it.
/// The handle a dm header prints is the seat's drawn one (`…<tail>@box`), and the id form crosses a
/// project line - so both have to reach the package, with no `unknown addressee` and no consent ask
/// for work the sender itself opened.
#[test]
fn the_seat_that_started_a_package_answers_it_by_the_handle_its_header_prints() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    tell(
        &seat(&server, "s-lead", OTHER, Seat::Session),
        vec![top("s-lead", "lead")],
    );
    // The package, drawn by its tail: a row with no handle and a connection under its own id.
    let pkg = seat(&server, PKG_SESSION, PKG, Seat::Session);
    tell(
        &pkg,
        vec![Member {
            starter: Some(SEAT_ID.into()),
            ..top(PKG_SESSION, "")
        }],
    );

    let drawn = format!("{}@lab2x1", letibot_room::chat::short_id(PKG_SESSION));
    let full = format!("{PKG_SESSION}@lab2x1");
    for (n, form) in [
        drawn.as_str(),
        full.as_str(),
        &format!("lab2x1/{PKG_SESSION}"),
    ]
    .into_iter()
    .enumerate()
    {
        let dm = said(start.dm(&n.to_string(), form, &format!("{form}: the gate is green")));
        assert_eq!(
            dm.to.as_deref(),
            Some(drawn.as_str()),
            "`{form}` is not the one package"
        );
        let (heard, named) = pkg.next();
        assert_eq!(heard.seq, dm.seq, "`{form}` reached nobody");
        assert!(named, "`{form}` arrived unaddressed");
    }
}

/// The relation has no direction in the ASK either: a seat that started a package may hold a
/// question for it, and the pair have no room but the dm to hold it in - the package reads none of
/// the starter's, and the starter is told nothing about the package's worktree room.
#[test]
fn the_seat_that_started_a_package_asks_it_and_the_question_is_held_in_dm() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    let pkg = seat(&server, PKG_SESSION, PKG, Seat::Session);
    tell(
        &pkg,
        vec![Member {
            starter: Some(SEAT_ID.into()),
            ..top(PKG_SESSION, "")
        }],
    );

    let drawn = format!("{}@lab2x1", letibot_room::chat::short_id(PKG_SESSION));
    let ask = asked(start.ask("1", &drawn, "is the worktree still the one you want?"));
    assert_eq!(
        ask.room, DM_ROOM,
        "the question of a starter is held where its package reads"
    );
    let (heard, named) = pkg.next();
    assert_eq!(heard.seq, ask.seq, "the package was pushed nothing");
    assert!(named, "the question did not name the package it asks");

    let answer = pkg.reply("a", ask.seq, "yes - the same worktree");
    assert!(
        matches!(answer, Response::Asked { .. }),
        "the answer did not settle the ask: {answer:?}"
    );
    let (back, _) = start.next();
    assert!(
        back.text.contains("the same worktree"),
        "the answer did not come back to the asker: {}",
        back.text
    );
}

/// Being the starter of one package does not open the project it sits in: another seat of that
/// room is a stranger, and the seat that started a package asks its leave like anyone else.
#[test]
fn the_seat_that_started_a_package_still_asks_a_stranger_of_its_room() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let start = starter(&server);
    let theirs = seat(&server, "s-theirs", PKG, Seat::Session);
    let pkg = seat(&server, PKG_SESSION, PKG, Seat::Session);
    tell(
        &pkg,
        vec![
            Member {
                starter: Some(SEAT_ID.into()),
                ..top(PKG_SESSION, "")
            },
            top("s-theirs", "theirs"),
        ],
    );

    let why = refused(start.dm("1", "s-theirs", "what does your box say about the flake?"));
    assert!(
        matches!(why, Refused::DmNeedsConsent { .. }),
        "a roommate of a package is nobody's to dm: {why:?}"
    );
    let (heard, _) = theirs.next();
    assert!(
        heard.text.contains("asks to send you direct messages"),
        "the addressee gets the ask: {}",
        heard.text
    );
}
