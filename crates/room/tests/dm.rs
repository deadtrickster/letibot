//! A dm's addressee: what the log stores, who is pushed, and what a name nobody answers to is
//! refused with.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Event, Group, Member, OPERATOR, Refused, Request, Response, Room, Seat, Speaker, room_name,
};

mod support;

use support::wait_until;

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-dm-{}-{}",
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
    heard: Receiver<(letibot_room::Message, bool)>,
}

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

    fn say(&self, id: &str, to: Option<&str>, text: &str, thread: Option<u64>) -> Response {
        self.call(Request::Say {
            id: id.into(),
            room: String::new(),
            text: text.into(),
            to: to.map(str::to_string),
            thread,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        })
    }

    fn silent(&self) {
        assert!(
            self.heard.recv_timeout(Duration::from_millis(300)).is_err(),
            "nothing was pushed"
        );
    }

    fn drain(&self) {
        while self.heard.recv_timeout(Duration::from_millis(100)).is_ok() {}
    }

    fn next(&self) -> (letibot_room::Message, bool) {
        self.heard
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed message")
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

fn tell(s: &Seated, rows: Vec<Member>) {
    s.call(Request::Members {
        rows,
        root: String::new(),
        subtree: false,
    });
}

/// `to` allows `from` across projects: the ask the room raised is answered `allow for the
/// session`, which is the consent the next dm reads.
fn consent_to(from: &Seated, to: &Seated, id: &str) {
    let r = refused(from.dm("0", id, "may I write to you?"));
    let Refused::DmNeedsConsent { ask, .. } = r else {
        panic!("a dm across projects must ask: {r:?}");
    };
    let answered = to.call(Request::Reply {
        id: "consent".into(),
        ask,
        text: "allow for the session".into(),
    });
    assert!(
        matches!(answered, Response::Asked { .. }),
        "the consent settles: {answered:?}"
    );
}

/// The ask a dm across projects earned, for a caller that wants the seq.
fn asked(r: Response) -> u64 {
    match refused(r) {
        Refused::DmNeedsConsent { ask, .. } => ask,
        other => panic!("a dm across projects must ask: {other:?}"),
    }
}

/// The addressee answers an ask `allow once`: one message, not the session.
fn allow_once(to: &Seated, ask: u64, id: &str) {
    let answered = to.call(Request::Reply {
        id: id.into(),
        ask,
        text: "allow once".into(),
    });
    assert!(
        matches!(answered, Response::Asked { .. }),
        "the consent settles: {answered:?}"
    );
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

/// A coordinator with a chat store, so what the LOG holds can be asserted - not what a reader is
/// shown, which is the handle and hides exactly the re-addressing this file is about.
fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    // The box's half of every id, pinned: a refusal names the id a name meant.
    server.with_seat_host("lab2x1");
    server.with_chat_store(&s.0.join("chat.json"));
    server
}

/// `(seq, author, to, thread)` of every message in the log.
fn logged(s: &Scratch) -> Vec<(u64, String, Option<String>, Option<u64>)> {
    let text = std::fs::read_to_string(s.0.join("chat.json")).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|v| v.get("msg").and_then(|m| m.get("message")).cloned())
        .map(|m| {
            (
                m["seq"].as_u64().unwrap_or(0),
                m["author"].as_str().unwrap_or("").to_string(),
                m["to"].as_str().map(str::to_string),
                m["thread"].as_u64(),
            )
        })
        .collect()
}

/// A dm to `cc@<name>` is that bridge's: the log keeps the handle, the bridge is pushed the
/// message, and the other project's session whose handle is the bare name hears nothing.
#[test]
fn a_dm_to_a_bridge_handle_is_stored_as_the_handle_and_reaches_the_bridge() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-dbfuzz", A, Seat::Session);
    let arango = seat(&server, "s-arango", B, Seat::Session);
    tell(&me, vec![top("s-dbfuzz", "db-fuzz")]);
    tell(&arango, vec![top("s-arango", "serenedb")]);
    let bridge = seat(&server, "cc@serenedb", "", Seat::External);

    let dm = said(me.dm("1", "cc@serenedb", "cc@serenedb: two questions"));
    assert_eq!(dm.room, letibot_room::chat::DM_ROOM);
    assert_eq!(
        dm.to.as_deref(),
        Some("serenedb-2@lab2x1"),
        "the sender is told the one printed handle of the seat it went to"
    );
    assert_eq!(
        logged(&dir),
        vec![(1, "s-dbfuzz".into(), Some("cc@serenedb".into()), None)],
        "the log holds the handle, not a session"
    );
    let (heard, named) = bridge.next();
    assert_eq!(heard.seq, 1);
    assert!(named, "a dm names the one it is for");
    arango.silent();
}

/// A bridge that is not connected answers nothing: the dm is refused, and the refusal lists the
/// names that would have reached somebody. Nothing is written.
#[test]
fn a_dm_to_a_bridge_that_is_away_is_refused_naming_the_ones_that_answer() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-dbfuzz", A, Seat::Session);
    tell(&me, vec![top("s-dbfuzz", "db-fuzz"), top("s-peer", "peer")]);
    let _other = seat(&server, "cc@letibot", "", Seat::External);

    match refused(me.dm("1", "cc@serenedb", "anyone?")) {
        Refused::UnknownAddressee { name, known } => {
            assert_eq!(name, "cc@serenedb");
            assert!(known.contains(&"cc@letibot".to_string()), "{known:?}");
            assert!(known.contains(&"peer@lab2x1".to_string()), "{known:?}");
            let sentence = Refused::UnknownAddressee { name, known }.to_string();
            assert!(sentence.contains("cc@letibot"), "{sentence}");
        }
        other => panic!("{other:?}"),
    }
    assert!(logged(&dir).is_empty(), "a refused dm writes nothing");
}

/// The project-scoped refusal is operator-overridden: a name that fits a seat in another
/// project is that seat, and a dm by the nick reaches it - cross-project consent is a separate
/// rule, asked of the addressee, not a refusal of the name.
#[test]
fn the_1038_shape_a_handle_from_another_project_reaches_the_seat() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-dbfuzz", A, Seat::Session);
    let arango = seat(&server, "s-arango", B, Seat::Session);
    tell(&me, vec![top("s-dbfuzz", "db-fuzz")]);
    tell(&arango, vec![top("s-arango", "serenedb")]);

    // The bare name resolves to the other project's seat and asks consent; it is never a
    // `name_is_label` refusal. A `cc@` name that is no bridge is still nobody.
    match refused(me.dm("1", "serenedb", "two questions")) {
        Refused::DmNeedsConsent { to, .. } => {
            assert_eq!(
                to, "s-arango",
                "the name resolved to the seat, then asked consent"
            )
        }
        other => panic!("`serenedb` was answered {other:?}"),
    }
    match refused(me.dm("2", "cc@serenedb", "two questions")) {
        Refused::UnknownAddressee { name, .. } => assert_eq!(name, "cc@serenedb"),
        other => panic!("`cc@serenedb` was answered {other:?}"),
    }
    // The consent ask reached the addressee; the dm itself did not.
    arango.drain();

    // With consent, the same nick and the printed handle both reach it, and the id does too.
    consent_to(&me, &arango, "s-arango");
    for (id, to, text) in [
        ("3", "serenedb", "by nick"),
        ("4", "serenedb@lab2x1", "by handle"),
        ("5", "lab2x1/s-arango", "by id"),
    ] {
        let dm = said(me.dm(id, to, text));
        assert_eq!(
            dm.to.as_deref(),
            Some("serenedb@lab2x1"),
            "`{to}` reaches the seat and is printed by its one handle"
        );
        assert!(
            logged(&dir)
                .iter()
                .any(|(_, _, t, _)| t.as_deref() == Some("s-arango"))
        );
    }
}

/// Every accepted form of a local seat resolves to that one seat through `to`, a dm and an
/// `@mention`, and every message prints the one handle `name@box`.
#[test]
fn every_form_of_a_local_seat_reaches_it_and_prints_one_handle() {
    let forms = [
        "db-fuzz",
        "rano",
        "Rano",
        "db-fuzz@lab2x1",
        "rano@lab2x1",
        "lab2x1/rano",
        "lab2x1/s-rano",
        "s-rano",
    ];
    // One fresh sender a form, because the room's budget is per sender and this checks three
    // doors for each of eight spellings.
    for form in forms {
        let dir = Scratch::new();
        let server = coordinator(&dir);
        let me = seat(&server, "s-dbfuzz", A, Seat::Session);
        let target = seat(&server, "s-rano", A, Seat::Session);
        tell(&me, vec![top("s-dbfuzz", "db-fuzz")]);
        tell(&target, vec![top("s-rano", "rano")]);
        let nicked = target.call(Request::Nick {
            id: String::new(),
            nick: "db-fuzz".into(),
        });
        assert!(matches!(nicked, Response::Nicked { .. }), "{nicked:?}");
        // The nick announcement goes to every room the seat is in; the forms below are what this
        // test checks, so drop those two rows first.
        me.drain();
        target.drain();

        let dm = said(me.dm("d1", form, "dm"));
        assert_eq!(
            dm.to.as_deref(),
            Some("db-fuzz@lab2x1"),
            "dm to `{form}` resolves to the seat and prints its handle"
        );
        let (heard, names_you) = target.next();
        assert!(names_you, "dm to `{form}` woke the seat: {heard:?}");

        let sent = said(me.say("s1", Some(form), "to", None));
        assert_eq!(
            sent.to.as_deref(),
            Some("db-fuzz@lab2x1"),
            "say to `{form}`"
        );
        let (_, names_you) = target.next();
        assert!(names_you, "say to `{form}` woke the seat");

        said(me.say("m1", None, &format!("@{form} ping"), None));
        let (heard, names_you) = target.next();
        assert!(names_you, "@mention `{form}` woke the seat: {heard:?}");
    }
}

/// `who` lists every live seat a dm reaches, a Claude Code bridge included, one handle each, grouped
/// by box and with the caller's row; `all` adds the stopped and the gatekeepers.
#[test]
fn who_lists_live_seats_only_and_all_adds_the_hidden_ones() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-dbfuzz", A, Seat::Session);
    let rano = seat(&server, "s-rano", A, Seat::Session);
    let b = seat(&server, "s-b1", B, Seat::Session);
    let bridge = seat(&server, "cc@mac", "", Seat::External);
    tell(
        &me,
        vec![
            top("s-dbfuzz", "db-fuzz"),
            top("s-rano", "rano"),
            top("s-away", "away"),
        ],
    );
    tell(
        &b,
        vec![top("s-b1", "bee"), top("s-gatekeeper-bbbbbbbbbbbb", "")],
    );
    let _ = &rano;
    let _ = bridge;
    let live = match me.call(Request::Who { all: false }) {
        Response::Who { rows, you, .. } => {
            assert_eq!(you, "s-dbfuzz");
            rows
        }
        other => panic!("who: {other:?}"),
    };
    let names: Vec<&str> = live.iter().map(|r| r.name.as_str()).collect();
    assert!(names.iter().all(|n| n.contains('@')), "{names:?}");
    assert!(names.contains(&"db-fuzz@lab2x1"), "{names:?}");
    assert!(names.contains(&"rano@lab2x1"), "{names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with("away")),
        "stopped: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("gatekeeper")),
        "gatekeeper: {names:?}"
    );
    assert!(
        names.contains(&"mac@lab2x1"),
        "a connected bridge is a live seat: {names:?}"
    );
    assert!(
        live.iter()
            .any(|r| r.id == "s-dbfuzz" && !r.doing.is_empty()),
        "the live row says what it is doing: {live:?}"
    );
    let all = match me.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who all: {other:?}"),
    };
    let all_names: Vec<&str> = all.iter().map(|r| r.name.as_str()).collect();
    assert!(all_names.contains(&"away@lab2x1"), "{all_names:?}");
    assert!(
        all_names.iter().any(|n| n.starts_with("gatekeeper-")),
        "the gatekeeper row: {all_names:?}"
    );
    assert!(all_names.iter().any(|n| n.contains("mac")), "{all_names:?}");
    // This box's own bridge has no daemon facts, and its state line is what its reader has: an
    // empty doing, which only another box's seat gets, would drop it from the row.
    let bridge_row = all
        .iter()
        .find(|r| r.name.contains("mac"))
        .expect("the bridge row");
    assert!(
        !bridge_row.doing.is_empty(),
        "a local bridge keeps its state line: {bridge_row:?}"
    );
}

/// The default `who` is the seats a person chats with: the room's own coordinator session and a
/// seat nobody has heard from for a day are not among them, whatever state they last reported.
/// `all` answers every one, and a row carries `infra`, `gone` and `package` so a listing folds the
/// same rows without re-deriving them. A seat idle five days with a file list on it read as a live
/// worker.
#[test]
fn the_default_who_is_the_seats_a_person_chats_with() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-asker", A, Seat::Session);
    let infra = seat(
        &server,
        "s-room-lab2x1-h-khaprov-com-0a52d0ea",
        A,
        Seat::Session,
    );
    let idle = seat(&server, "s-arangodb", A, Seat::Session);
    let broken = seat(&server, "s-exit", A, Seat::Session);
    let rano = seat(&server, "s-rano", A, Seat::Session);
    let pkg = seat(&server, "s-pkg", A, Seat::Session);
    let worker = seat(&server, "s-worker", A, Seat::Session);
    // A package is a top-level row that hangs from the seat that started it; `rano` is a top-level
    // session a person started, which is the pair the distinction is drawn on.
    let started = |session: &str, handle: &str| Member {
        starter: Some("letibot@lab2x1".into()),
        ..top(session, handle)
    };
    tell(
        &me,
        vec![
            top("s-asker", "asker"),
            top("s-rano", "rano"),
            started("s-pkg", "pkg"),
            started("s-worker", "worker"),
        ],
    );

    // Every one of these seats is CONNECTED and its daemon is reporting this second: what is old
    // is the last thing that happened on it, which is the only age the room has.
    let now = letibot_room::server::now_ms();
    let hour = 3_600_000_u64;
    let report = |s: &Seated, facts: letibot_room::seat::SeatFacts| {
        assert!(
            matches!(
                s.call(Request::Seat {
                    facts,
                    root: String::new(),
                }),
                Response::Seated { .. }
            ),
            "the seat reports its facts"
        );
    };
    let quiet_since = |ago: u64| letibot_room::seat::SeatFacts {
        idle_since_ms: Some(now - ago),
        last_call: Some(letibot_room::seat::Call {
            ok: true,
            at_ms: now - ago,
            error: String::new(),
        }),
        ..letibot_room::seat::SeatFacts::default()
    };
    report(
        &infra,
        letibot_room::seat::SeatFacts {
            idle_since_ms: Some(now),
            ..letibot_room::seat::SeatFacts::default()
        },
    );
    report(&idle, quiet_since(130 * hour));
    // The other shape of the same week: the last model call failed and nothing retried it, so the
    // seat still says `provider error` and reads as a worker stuck on a red thing.
    report(
        &broken,
        letibot_room::seat::SeatFacts {
            idle_since_ms: Some(now - 139 * hour),
            last_call: Some(letibot_room::seat::Call {
                ok: false,
                at_ms: now - 139 * hour,
                error: "503 upstream unavailable".into(),
            }),
            ..letibot_room::seat::SeatFacts::default()
        },
    );
    report(
        &rano,
        letibot_room::seat::SeatFacts {
            turn_since_ms: Some(now - 5_000),
            ..letibot_room::seat::SeatFacts::default()
        },
    );
    report(
        &worker,
        letibot_room::seat::SeatFacts {
            idle_since_ms: Some(now),
            ..letibot_room::seat::SeatFacts::default()
        },
    );

    // The package finished, which is its connection closing. `all` says so out loud instead of
    // the row leaving the room's memory.
    drop(pkg);
    wait_until("the package's seat reads as stopped", || {
        match me.call(Request::Who { all: true }) {
            Response::Who { rows, .. } => rows.iter().any(|r| r.id == "s-pkg" && !r.connected),
            other => panic!("who all: {other:?}"),
        }
    });

    let live = match me.call(Request::Who { all: false }) {
        Response::Who { rows, you, .. } => {
            assert_eq!(you, "s-asker");
            rows
        }
        other => panic!("who: {other:?}"),
    };
    let ids: Vec<&str> = live.iter().map(|r| r.id.as_str()).collect();
    assert!(
        ids.contains(&"s-rano"),
        "a seat in a turn is listed: {ids:?}"
    );
    assert!(
        ids.contains(&"s-worker"),
        "a package answers a DM, so it is listed: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("s-room-")),
        "the room's own coordinator session is nobody to chat with: {ids:?}"
    );
    assert!(!ids.contains(&"s-arangodb"), "idle 130h: {ids:?}");
    assert!(!ids.contains(&"s-exit"), "provider error 139h ago: {ids:?}");
    assert!(!ids.contains(&"s-pkg"), "the finished package: {ids:?}");

    let all = match me.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who all: {other:?}"),
    };
    let all_ids: Vec<&str> = all.iter().map(|r| r.id.as_str()).collect();
    for want in [
        "s-room-lab2x1-h-khaprov-com-0a52d0ea",
        "s-arangodb",
        "s-exit",
        "s-pkg",
        "s-rano",
        "s-worker",
    ] {
        assert!(
            all_ids.contains(&want),
            "`{want}` is still on the box: {all_ids:?}"
        );
    }

    // The verdicts ride the row, so every listing - the head's roster column, a chat's agents pane,
    // the web's seat list, a room of only the seats a person started - reads one answer rather than
    // deriving an age, a prefix or a parent three different ways.
    let drawn = |id: &str| {
        let row = all
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("`{id}` is listed with all: {all_ids:?}"));
        serde_json::to_value(row).expect("a row draws")
    };
    assert_eq!(
        drawn("s-room-lab2x1-h-khaprov-com-0a52d0ea")["infra"],
        serde_json::json!(true)
    );
    assert_eq!(drawn("s-rano")["infra"], serde_json::json!(false));
    assert_eq!(drawn("s-arangodb")["gone"], serde_json::json!(true));
    assert_eq!(drawn("s-exit")["gone"], serde_json::json!(true));
    assert_eq!(drawn("s-rano")["gone"], serde_json::json!(false));
    // A seat whose daemon has never reported a thing has no age, and an unknown is not an age:
    // the caller's own row, silent since it connected, is not gone.
    assert_eq!(drawn("s-asker")["gone"], serde_json::json!(false));
    // `package` is the third key and folds nothing: it is the one thing a room that lists only the
    // seats a person started cannot read off an id. A finished package still says what it was.
    assert_eq!(drawn("s-worker")["package"], serde_json::json!(true));
    assert_eq!(drawn("s-pkg")["package"], serde_json::json!(true));
    assert_eq!(drawn("s-rano")["package"], serde_json::json!(false));
}

/// A dm thread is between the two people in it. A `say` that names a third stays refused rather
/// than being handed to the thread's other party - which is the second way a dm to a bridge was
/// stored against an unrelated session.
#[test]
fn a_say_that_names_somebody_else_does_not_ride_another_pairs_dm_thread() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-bridge-1", A, Seat::Session);
    let arango = seat(&server, "s-arango", B, Seat::Session);
    tell(&me, vec![top("s-bridge-1", "db-fuzz")]);
    tell(&arango, vec![top("s-arango", "arango")]);
    let _bridge = seat(&server, "cc@serenedb", "", Seat::External);

    // A dm across projects asks first, and this file is about the thread: the consent is given up
    // front, by the addressee, as it would be at a head.
    consent_to(&me, &arango, "s-arango");
    let root = said(me.dm("1", "s-arango", "about the pin")).seq;
    match refused(me.say("2", Some("cc@serenedb"), "cc@serenedb: look", Some(root))) {
        Refused::ThreadIsAnotherDm { thread, with } => {
            assert_eq!((thread, with.as_str()), (root, "s-arango"))
        }
        other => panic!("{other:?}"),
    }
    // Answering the thread's own party is the same conversation, so it is allowed - and the
    // sender reads back the handle of who it went to.
    let before = logged(&dir).len();
    let back = said(me.say("3", Some("s-arango"), "the pin is fine", Some(root)));
    assert_eq!(
        back.to.as_deref(),
        Some("arango@lab2x1"),
        "the sender is told"
    );
    assert_eq!(
        logged(&dir).len(),
        before + 1,
        "the answer is one new row: {:?}",
        logged(&dir)
    );
    assert_eq!(
        logged(&dir).last().map(|m| m.3),
        Some(Some(root)),
        "and it rides the thread"
    );
}

/// A `say` that names the `dm` room - what a chat's pane posts - with the caller's `to` and
/// `thread` and no room of its own to fall back on.
fn in_dm(id: &str, text: &str, to: Option<&str>, thread: Option<u64>) -> Request {
    Request::Say {
        id: id.into(),
        room: "dm".into(),
        text: text.into(),
        to: to.map(str::to_string),
        thread,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }
}

fn read_thread(thread: u64) -> Request {
    Request::Read {
        room: "dm".into(),
        since: 0,
        last: None,
        thread: Some(thread),
        before: None,
    }
}

/// A dm thread is answered by the two people in it and nobody else. The reply names the `dm`
/// room with no `to`, and the party is read off the root, for the operator as for a seat. A third
/// seat cannot post into the thread with a forged `to`, by `say` or by `dm`, nor read it: the root
/// is looked up under the reader's own visibility. And a dm to one seat cannot hang from a thread
/// whose other party is somebody else.
#[test]
fn a_dm_thread_is_answered_by_its_two_and_closed_to_everyone_else() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let a3 = seat(&server, "s-a3", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);

    let root = said(op.dm("1", "s-a1", "one thing")).seq;
    // The seat's reply names the dm room and no `to`: the party is the root's addressee, so it
    // is the operator's, and the reply rides the thread.
    let back = said(a1.call(in_dm("2", "and another", None, Some(root))));
    assert_eq!(
        (back.room.as_str(), back.to.as_deref(), back.thread),
        ("dm", Some(OPERATOR), Some(root))
    );
    // The seat opens a second line, and the operator answers it: the party is the root's author
    // this time. The log keeps the local half of the name; the response prints the handle.
    let second = said(a1.dm("3", OPERATOR, "second thing")).seq;
    let again = said(op.call(in_dm("5", "and a third", None, Some(second))));
    assert_eq!(
        (again.to.as_deref(), again.thread),
        (Some("s-a1@lab2x1"), Some(second))
    );
    assert!(
        logged(&dir).contains(&(
            again.seq,
            OPERATOR.into(),
            Some("s-a1".into()),
            Some(second)
        )),
        "stored as the seat's dm on the thread: {:?}",
        logged(&dir)
    );
    // A `dm` frame rides the thread too, when `to` is the root's party.
    let framed = said(op.call(Request::Dm {
        id: "4".into(),
        to: "s-a1".into(),
        text: "by frame".into(),
        thread: Some(root),
        attachments: Vec::new(),
    }));
    assert_eq!(framed.thread, Some(root));
    // What the two legit lines pushed to their addressee is read off; from here nothing may reach
    // a1 or a2.
    a1.drain();

    // A line in `dm` with no party anywhere is refused and stored nowhere: there is no dm it
    // belongs to. `dm` is not a room every seat may post in.
    let before = logged(&dir).len();
    assert!(matches!(
        refused(op.call(in_dm("6", "to whom?", None, None))),
        Refused::UnknownChatRoom { room } if room == "dm"
    ));
    assert_eq!(logged(&dir).len(), before);

    // A third seat, same project, forging `to`: by `say` and by `dm` the thread is not there.
    for to in ["s-a1", "s-a2", OPERATOR] {
        assert!(
            matches!(
                refused(a3.call(in_dm("7", "let me in", Some(to), Some(root)))),
                Refused::UnknownThread { thread } if thread == root
            ),
            "say to {to}"
        );
        assert!(
            matches!(
                refused(a3.call(Request::Dm {
                    id: "8".into(),
                    to: to.into(),
                    text: "let me in".into(),
                    thread: Some(root),
                    attachments: Vec::new(),
                })),
                Refused::UnknownThread { thread } if thread == root
            ),
            "dm to {to}"
        );
    }
    assert_eq!(
        logged(&dir).len(),
        before,
        "nothing of the third seat was stored"
    );
    a1.silent();
    a2.silent();
    // Nor does the thread read: under the third seat's eyes the dm holds only its own dms.
    for thread in [root, second] {
        match a3.call(read_thread(thread)) {
            Response::History(h) => assert!(h.rows.is_empty(), "{:?}", h.rows),
            other => panic!("a read: {other:?}"),
        }
    }
    // The operator, a party to both, reads each thread whole - the replies that named no `to`
    // included.
    for (thread, texts) in [
        (root, &["one thing", "and another", "by frame"][..]),
        (second, &["second thing", "and a third"][..]),
    ] {
        match op.call(read_thread(thread)) {
            Response::History(h) => {
                let got: Vec<&str> = h.rows.iter().map(|m| m.text.as_str()).collect();
                assert_eq!(got, texts, "thread {thread}: {got:?}");
            }
            other => panic!("a read: {other:?}"),
        }
    }

    // A party's dm to somebody else cannot hang from the thread: the party is the root's, never
    // the frame's `to`. Nothing reaches the seat it named.
    match refused(a1.call(Request::Dm {
        id: "9".into(),
        to: "s-a2".into(),
        text: "look at this".into(),
        thread: Some(root),
        attachments: Vec::new(),
    })) {
        Refused::ThreadIsAnotherDm { thread, with } => {
            assert_eq!((thread, with.as_str()), (root, OPERATOR))
        }
        other => panic!("{other:?}"),
    }
    a2.silent();
}

/// A second bridge in one folder, spoken by hand: it lost the race for `family`, took a suffixed
/// name, and says so in its `hello` - the bridge's own wire, JSON lines.
struct Raw {
    w: std::os::unix::net::UnixStream,
    chat: Receiver<serde_json::Value>,
    replies: Receiver<serde_json::Value>,
}

fn raw_bridge(server: &Server, name: &str, family: &str) -> Raw {
    use std::io::{BufRead, BufReader, Write};
    let mut w = std::os::unix::net::UnixStream::connect(server.path()).expect("connect");
    let hello = serde_json::json!({
        "type": "hello", "protocol": letibot_room::ROOM_PROTOCOL_VERSION,
        "speaker": { "session": name, "parent": null },
        "room": room_name(&server.name(), ""), "seat": "external", "family": family,
    });
    writeln!(w, "{hello}").unwrap();
    let mut r = BufReader::new(w.try_clone().unwrap());
    let mut first = String::new();
    r.read_line(&mut first).unwrap();
    assert!(first.contains("\"welcome\""), "{first}");
    let (ctx, chat) = mpsc::channel();
    let (rtx, replies) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                match v["type"].as_str() {
                    Some("chat") => drop(ctx.send(v)),
                    Some("event") => {}
                    _ => drop(rtx.send(v)),
                }
            }
            line.clear();
        }
    });
    Raw { w, chat, replies }
}

impl Raw {
    fn call(&mut self, frame: serde_json::Value) -> serde_json::Value {
        use std::io::Write;
        writeln!(self.w, "{frame}").unwrap();
        self.replies
            .recv_timeout(Duration::from_secs(5))
            .expect("a reply")
    }

    fn inbox(&mut self) -> Vec<u64> {
        let r = self.call(serde_json::json!({"type": "inbox", "attention": "to_me", "limit": 50}));
        r["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["seq"].as_u64())
            .collect()
    }
}

fn inbox_of(s: &Seated) -> Vec<u64> {
    match s.call(Request::Inbox {
        attention: letibot_room::chat::Attention::ToMe,
        limit: Some(50),
        after: None,
    }) {
        Response::Inbox { rows, .. } => rows.iter().map(|m| m.seq).collect(),
        other => panic!("expected an inbox: {other:?}"),
    }
}

/// Two bridges of one name: `cc@letibot`, and `cc@letibot-8e0` that lost the race for it. A dm to
/// the name is pushed to both, each holds it under its own cursor, and one's ack hides nothing
/// from the other.
#[test]
fn a_dm_to_a_name_reaches_every_bridge_of_it_and_one_ack_hides_nothing() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-rano", A, Seat::Session);
    tell(&me, vec![top("s-rano", "rano")]);
    let first = seat(&server, "cc@letibot", "", Seat::External);
    let mut second = raw_bridge(&server, "cc@letibot-8e0", "cc@letibot");

    let dm = said(me.dm("1", "cc@letibot", "is H6 gated?"));
    assert_eq!(dm.to.as_deref(), Some("letibot@lab2x1"));
    let (heard, named) = first.next();
    assert!(heard.seq == dm.seq && named);
    let pushed = second
        .chat
        .recv_timeout(Duration::from_secs(5))
        .expect("the second bridge is pushed the dm too");
    assert_eq!(pushed["message"]["seq"], dm.seq);
    assert_eq!(pushed["names_you"], true, "it is addressed to this bridge");

    assert_eq!(inbox_of(&first), vec![dm.seq]);
    assert_eq!(second.inbox(), vec![dm.seq]);
    first.call(Request::Ack { seq: dm.seq });
    assert!(inbox_of(&first).is_empty());
    assert_eq!(
        second.inbox(),
        vec![dm.seq],
        "the first one's ack is its own"
    );
    second.call(serde_json::json!({"type": "ack", "seq": dm.seq}));
    assert!(second.inbox().is_empty());

    // And a name the first holds no more still reaches the one left. The room has to have read the
    // close first: three connections in, two after it.
    drop(first);
    wait_until("the room to forget the closed bridge", || {
        server.connections() == 2
    });
    let again = said(me.dm("2", "cc@letibot", "still there?"));
    let pushed = second
        .chat
        .recv_timeout(Duration::from_secs(5))
        .expect("the suffixed bridge reads the family's mail alone");
    assert_eq!(pushed["message"]["seq"], again.seq);
}

/// A family is only the name's own prefix: a bridge cannot declare somebody else's mail its own.
#[test]
fn a_family_that_is_not_the_names_prefix_reads_nothing() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-rano", A, Seat::Session);
    tell(&me, vec![top("s-rano", "rano")]);
    let _owner = seat(&server, "cc@serenedb", "", Seat::External);
    let mut thief = raw_bridge(&server, "cc@letibot-1", "cc@serenedb");
    said(me.dm("1", "cc@serenedb", "private"));
    assert!(
        thief.chat.recv_timeout(Duration::from_millis(300)).is_err(),
        "nothing was pushed"
    );
    assert!(thief.inbox().is_empty());
}

/// A dm across PROJECTS needs the addressee's consent, and by SESSION ID too - which is the door
/// the operator found open. Same project is free, and the answer is the consent: `allow for the
/// session` lets the next one through, and a refusal leaves the pair where it was.
#[test]
fn a_dm_across_projects_asks_the_addressee_and_needs_its_yes() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    let them = seat(&server, "s-theirs", B, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    tell(&them, vec![top("s-theirs", "theirs")]);

    // The id form needs consent too.
    let refusal = refused(me.dm("1", "s-theirs", "a word in private"));
    assert!(
        matches!(refusal, Refused::DmNeedsConsent { .. }),
        "{refusal:?}"
    );
    let Refused::DmNeedsConsent { ask, .. } = refusal else {
        unreachable!()
    };
    // What the addressee is pushed is the CONSENT REQUEST, not the message: the dm is not
    // delivered, and the log's one row is the ask's own question.
    let (heard, _) = them.next();
    assert!(
        heard.text.contains("asks to send you direct messages"),
        "the addressee gets the ask, not the dm: {}",
        heard.text
    );
    assert!(!heard.text.contains("a word in private"), "{}", heard.text);

    // The ask is on the addressee's board, and its answer is the consent.
    let asks = them.call(Request::Asks);
    let Response::Asks { of_me, .. } = asks else {
        panic!("the asks are a listing: {asks:?}");
    };
    assert!(
        of_me.iter().any(|a| a.seq == ask),
        "the consent request is a row of the addressee's: {of_me:?}"
    );
    let answered = them.call(Request::Reply {
        id: "r1".into(),
        ask,
        text: "allow for the session".into(),
    });
    assert!(
        matches!(answered, Response::Asked { .. }),
        "the ask settles: {answered:?}"
    );

    // Now it goes through, and says who it went to.
    let dm = said(me.dm("2", "s-theirs", "a word in private"));
    assert_eq!(
        dm.to.as_deref(),
        Some("theirs@lab2x1"),
        "the sender is told the addressee by its one handle"
    );
    let (heard, _) = them.next();
    assert_eq!(heard.text, "a word in private");

    // A different pair is still asked: one consent is one pair.
    let other = seat(&server, "s-third", "cccccccccccc", Seat::Session);
    tell(&other, vec![top("s-third", "third")]);
    let again = me.dm("3", "s-third", "hello");
    assert!(
        matches!(refused(again), Refused::DmNeedsConsent { .. }),
        "a new project is a new ask"
    );
}

/// The repeat test asks whether the SAME reader is being told the same thing twice. A dm's echo key
/// carries its addressee, so the same words to two seats are two messages, not a repeat.
#[test]
fn the_same_words_to_two_seats_are_two_direct_messages() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    let one = seat(&server, "s-one", A, Seat::Session);
    let two = seat(&server, "s-two", A, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    tell(&one, vec![top("s-one", "one")]);
    tell(&two, vec![top("s-two", "two")]);

    // One project, so no consent stands between them and the echo key is the only judge. The two
    // `to`s are compared to each other rather than to a literal: the room draws an addressee by its
    // handle once that seat's member row has landed, and the rows ride a different connection.
    let first = said(me.dm("1", "s-one", "the disk is full on lab2x1"));
    let second = said(me.dm("2", "s-two", "the disk is full on lab2x1"));
    assert_ne!(
        second.to, first.to,
        "the second dm is addressed to another seat, so it is not the first said again"
    );
    assert_ne!(second.seq, first.seq, "the second is its own message");
    let (heard, _) = two.next();
    assert_eq!(heard.text, "the disk is full on lab2x1");

    // And the same words to the SAME seat are still the repeat they are.
    let again = refused(me.dm("3", "s-one", "the disk is full on lab2x1"));
    assert!(
        matches!(again, Refused::EchoPost { seq } if seq == first.seq),
        "{again:?}"
    );
}

/// A one-message consent is spent by the message that ARRIVES, not by the attempt. A send the room
/// refuses after the consent gate - here as a repeat - delivered nothing, so the grant is still
/// there for the next one.
#[test]
fn a_send_refused_after_the_consent_gate_does_not_spend_the_grant() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    let them = seat(&server, "s-theirs", B, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    tell(&them, vec![top("s-theirs", "theirs")]);

    // The first ask's answer is one message, and the message it was sent with was dropped. The
    // grant it leaves is spent by the next send, which is a message that arrives.
    let first_ask = asked(me.dm("1", "s-theirs", "the gate is red"));
    allow_once(&them, first_ask, "a1");
    let first = said(me.dm("2", "s-theirs", "the gate is red"));
    assert_eq!(
        first.to.as_deref(),
        Some("theirs@lab2x1"),
        "the grant carried that one"
    );

    // The grant is gone, so the next send asks again and is answered `allow once` again.
    let second_ask = asked(me.dm("3", "s-theirs", "the gate is red"));
    allow_once(&them, second_ask, "a2");
    // This send the room REFUSES - after the gate has already passed - as a repeat of the first.
    let again = refused(me.dm("4", "s-theirs", "the gate is red"));
    assert!(
        matches!(again, Refused::EchoPost { seq } if seq == first.seq),
        "{again:?}"
    );

    // Nothing arrived, so nothing was spent: a different message goes through unasked.
    let next = said(me.dm("5", "s-theirs", "the port moved to 5433"));
    assert_eq!(
        next.to.as_deref(),
        Some("theirs@lab2x1"),
        "a send the room refused spent the one-message grant it never delivered"
    );
}

/// The consent is the ROOM's state, not the process's memory: a coordinator that restarts keeps the
/// pair it was told, and the seats do not have to ask again.
#[test]
fn a_consent_survives_a_coordinator_restart() {
    let dir = Scratch::new();
    let sock = dir.0.join("room.sock");
    {
        let server = coordinator(&dir);
        let me = seat(&server, "s-mine", A, Seat::Session);
        let them = seat(&server, "s-theirs", B, Seat::Session);
        tell(&me, vec![top("s-mine", "mine")]);
        tell(&them, vec![top("s-theirs", "theirs")]);
        consent_to(&me, &them, "s-theirs");
        // And it holds while this coordinator is up.
        let dm = said(me.dm("2", "s-theirs", "one"));
        assert_eq!(dm.to.as_deref(), Some("theirs@lab2x1"));
        server.stop();
        support::wait_socket_gone(&sock);
    }

    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    let them = seat(&server, "s-theirs", B, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    tell(&them, vec![top("s-theirs", "theirs")]);
    // Delivered, with no ask: the room wrote the consent down and read it back.
    let dm = said(me.dm("3", "s-theirs", "two"));
    assert_eq!(
        dm.to.as_deref(),
        Some("theirs@lab2x1"),
        "the pair survived the restart"
    );
}

/// "Allow for the session" is a sentence about a session, so it ends when one of the two seats
/// does: the pair is asked again.
#[test]
fn a_session_consent_ends_with_the_session() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    let them = seat(&server, "s-theirs", B, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    tell(&them, vec![top("s-theirs", "theirs")]);
    consent_to(&me, &them, "s-theirs");
    assert_eq!(
        said(me.dm("2", "s-theirs", "one")).to.as_deref(),
        Some("theirs@lab2x1")
    );

    // The addressee's session is DELETED, which the daemon tells the room.
    let retired = them.call(Request::Retire {
        id: "retire".into(),
        session: "s-theirs".into(),
    });
    assert!(
        matches!(retired, Response::Asks { .. }),
        "a retire answers with the asks it ended: {retired:?}"
    );
    let again = me.dm("3", "s-theirs", "two");
    assert!(
        matches!(refused(again), Refused::DmNeedsConsent { .. }),
        "a consent for the session goes with the session"
    );
}

/// `cc@<folder>` is a bridge's folder form, and the guide promises it reaches the seat. A folder
/// with exactly one bridge in it IS that seat: it was refused as ambiguous with one candidate,
/// which is a refusal that offers no way to say the name that works.
#[test]
fn a_bridge_folder_holding_one_bridge_is_that_seat() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    let _bridge = seat(&server, "cc@dead:beta", "", Seat::External);

    // The folder's own form, the folder with the bridge's own half, and both with this box on front.
    for (n, form) in [
        "cc@dead",
        "cc@dead:beta",
        "lab2x1/cc@dead",
        "lab2x1/cc@dead:beta",
    ]
    .into_iter()
    .enumerate()
    {
        let said = said(me.dm(&format!("d{n}"), form, &format!("a line for {form}")));
        assert!(
            said.to.as_deref().is_some_and(|t| t.contains("beta")),
            "`{form}` must reach the one bridge behind that folder, not be refused: {said:?}"
        );
    }
}

/// A box written on the front that is not this box is not a local seat spelled oddly. The refusal
/// says what WOULD reach it - that seat's id over the link - rather than leaving a name that looks
/// well-formed to be tried again.
#[test]
fn a_foreign_box_half_names_the_form_that_would_work() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-mine", A, Seat::Session);
    tell(&me, vec![top("s-mine", "mine")]);
    let _bridge = seat(&server, "cc@dead:beta", "", Seat::External);

    for (n, name) in ["lab1x3/cc@dead", "lab1x3/beta"].into_iter().enumerate() {
        let text = refused(me.dm(&format!("d{n}"), name, "a line for nobody yet")).to_string();
        assert!(
            text.contains("box/s-"),
            "`{name}` is refused by the id form that would work: {text}"
        );
        assert!(text.contains("linked"), "and says it needs a link: {text}");
    }
}
