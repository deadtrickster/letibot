//! Presence on a real coordinator socket: a seat's daemon reports facts, the roster derives the
//! state from them and from what only the room sees (the connection, open asks, queue waits).

use std::path::PathBuf;
use std::sync::Arc;

use letibot_room::client::Client;
use letibot_room::seat::{Call, SeatFacts, SeatState, WorkingOn};
use letibot_room::server::Server;
use letibot_room::{
    Event, Group, Member, OPERATOR, Presence, Request, Response, Room, Seat, Speaker, room_name,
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
            "letibot-room-seat-{}-{}",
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

fn seat(server: &Server, name: &str, seat: Seat) -> Client {
    let wake = Arc::new(|_: &Event| {});
    let room = room_name(&server.name(), if seat == Seat::Session { A } else { "" });
    Client::connect_as(server.path(), Speaker::top_level(name), room, seat, wake)
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"))
}

fn top(session: &str) -> Member {
    Member {
        session: session.into(),
        label: session.into(),
        handle: String::new(),
        group: Group::Top,
        parent: None,
        starter: None,
        depth: 0,
        live: true,
    }
}

fn roster(c: &Client) -> Vec<Presence> {
    match c
        .request(&Request::Roster {
            room: letibot_room::project_room(A),
        })
        .expect("an answer")
    {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    }
}

fn row(c: &Client, id: &str) -> Presence {
    roster(c)
        .into_iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| panic!("`{id}` is in the roster"))
}

#[test]
fn the_roster_derives_each_seats_state_from_its_facts_and_the_room() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let b = seat(&server, "s-b", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    a.request(&Request::Members {
        rows: vec![top("s-a"), top("s-b"), top("s-c")],
        root: String::new(),
        subtree: false,
    })
    .unwrap();

    // Connected and silent is unknown, never idle; never connected is stopped.
    let s = row(&op, "s-a").seat.expect("a session has a seat view");
    assert!(matches!(s.state, SeatState::Unknown { .. }), "{s:?}");
    assert!(s.connected);
    let c = row(&op, "s-c").seat.unwrap();
    assert!(matches!(c.state, SeatState::Stopped { .. }), "{c:?}");
    assert!(
        row(&op, OPERATOR).seat.is_none(),
        "the operator has no seat view"
    );

    let now = letibot_metrics::now_ms();
    let facts = SeatFacts {
        turn_since_ms: Some(now - 5_000),
        last_call: Some(Call {
            ok: true,
            at_ms: now,
            error: String::new(),
        }),
        working: WorkingOn {
            row: "wire the port".into(),
            repo: "letibot".into(),
            branch: "z-r163".into(),
            files: vec!["crates/room/src/seat.rs".into()],
            ..WorkingOn::default()
        },
        ..SeatFacts::default()
    };
    assert!(matches!(
        a.request(&Request::Seat {
            facts: facts.clone(),
            root: String::new(),
        })
        .unwrap(),
        Response::Seated { .. }
    ));
    let s = row(&op, "s-a").seat.unwrap();
    assert!(s.says.starts_with("in turn 5s"), "{}", s.says);
    assert_eq!(
        s.doing,
        "on \"wire the port\" · letibot@z-r163 · crates/room/src/seat.rs"
    );

    // An open ask it made is a wait the room sees, without the daemon saying so.
    b.request(&Request::Seat {
        facts: SeatFacts::default(),
        root: String::new(),
    })
    .unwrap();
    let asked = a
        .request(&Request::Ask {
            id: "q1".into(),
            room: String::new(),
            to: "s-b".into(),
            path: String::new(),
            topic: String::new(),
            question: "which port?".into(),
        })
        .unwrap();
    let Response::Asked { ask, .. } = asked else {
        panic!("{asked:?}")
    };
    let s = row(&op, "s-a").seat.unwrap();
    assert_eq!(
        s.says,
        format!("in turn, waiting on ask #{} of s-b", ask.seq)
    );

    // The connection closing is the stop, whatever the last facts said.
    drop(b);
    wait_until("s-b is stopped", || {
        matches!(
            row(&op, "s-b").seat.unwrap().state,
            SeatState::Stopped { since_ms: Some(_) }
        )
    });
}

#[test]
fn a_seat_reports_only_its_own_facts() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    // The operator's seat sends facts and nobody's presence moves.
    op.request(&Request::Seat {
        facts: SeatFacts {
            turn_since_ms: Some(1),
            ..SeatFacts::default()
        },
        root: String::new(),
    })
    .unwrap();
    let s = row(&op, "s-a").seat.unwrap();
    assert!(matches!(s.state, SeatState::Unknown { .. }), "{s:?}");
    drop(a);
}

#[test]
fn an_ask_to_a_rate_limited_seat_escalates_at_once_and_clears_when_it_lifts() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let b = seat(&server, "s-b", Seat::Session);
    let now = letibot_metrics::now_ms();
    let limited = |until: Option<u64>| SeatFacts {
        limited_until_ms: until,
        ..SeatFacts::default()
    };
    b.request(&Request::Seat {
        facts: limited(Some(now + 600_000)),
        root: String::new(),
    })
    .unwrap();
    let Response::Asked { ask, .. } = a
        .request(&Request::Ask {
            id: "q1".into(),
            room: String::new(),
            to: "s-b".into(),
            path: String::new(),
            topic: String::new(),
            question: "which port?".into(),
        })
        .unwrap()
    else {
        panic!("asked")
    };
    assert!(
        ask.escalated,
        "no grace for a seat that cannot act: {ask:?}"
    );
    assert_eq!(ask.cannot, "is rate-limited");
    b.request(&Request::Seat {
        facts: limited(None),
        root: String::new(),
    })
    .unwrap();
    let Response::Asks { by_me, .. } = a.request(&Request::Asks).unwrap() else {
        panic!("asks")
    };
    assert!(
        !by_me[0].escalated && by_me[0].cannot.is_empty(),
        "{by_me:?}"
    );
}

#[test]
fn an_open_ask_whose_target_is_gone_past_the_grace_stops_holding_presence() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_ask_grace(0);
    let a = seat(&server, "s-a", Seat::Session);
    let b = seat(&server, "s-b", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    a.request(&Request::Members {
        rows: vec![top("s-a"), top("s-b")],
        root: String::new(),
        subtree: false,
    })
    .unwrap();
    a.request(&Request::Seat {
        facts: SeatFacts::default(),
        root: String::new(),
    })
    .unwrap();
    let Response::Asked { ask, .. } = a
        .request(&Request::Ask {
            id: "q1".into(),
            room: String::new(),
            to: "s-b".into(),
            path: String::new(),
            topic: String::new(),
            question: "which port?".into(),
        })
        .unwrap()
    else {
        panic!("asked")
    };
    // While the target is here, the asker waits on the ask: this is the wait, and it is right.
    let s = row(&op, "s-a").seat.unwrap();
    assert!(
        s.says.contains(&format!("ask #{} of s-b", ask.seq)),
        "{}",
        s.says
    );
    // The target's connection closes and the clock notes it. The room escalates the ask to a
    // person owed a restart; the asker is no longer blocked on a line nobody holds. Until this
    // rule one seat on lab2x1 read "waiting on ask #7878" days after its target was gone.
    drop(b);
    wait_until("the gone target's ask stops holding the asker", || {
        server.tick(letibot_metrics::now_ms());
        !row(&op, "s-a").seat.unwrap().says.contains("ask #")
    });
    let s = row(&op, "s-a").seat.unwrap();
    assert!(matches!(s.state, SeatState::Idle { .. }), "{s:?}");
}

/// A review queue's seat and its reviewers are room machinery in the same sense as the
/// coordinator's own session, and the answer rides the row - which is what every listing folds by,
/// none of them re-deriving a prefix of its own.
#[test]
fn a_queue_seat_is_the_rooms_own_machinery_like_the_coordinators_session() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    a.request(&Request::Members {
        rows: vec![
            top("s-a"),
            top("s-gatekeeper-ab12cd34ef56"),
            top("s-gatekeeper-ab12cd34ef56-sub-1"),
        ],
        root: String::new(),
        subtree: false,
    })
    .unwrap();

    for id in [
        "s-gatekeeper-ab12cd34ef56",
        "s-gatekeeper-ab12cd34ef56-sub-1",
    ] {
        let g = row(&op, id);
        assert!(g.infra, "`{id}` is the queue's own seat: {g:?}");
        assert!(!g.chatable(), "nobody chats with the queue: {g:?}");
    }
    let mine = row(&op, "s-a");
    assert!(
        !mine.infra && mine.chatable(),
        "a session a person started is not machinery: {mine:?}"
    );
    // The one question, and the two names it is made of. A prefix with nothing behind it is nobody.
    assert!(letibot_room::lease::is_room_infrastructure(
        &letibot_room::lease::coordinator_session("lab2x1")
    ));
    assert!(letibot_room::lease::is_room_infrastructure(
        "s-gatekeeper-ab12cd34ef56"
    ));
    assert!(!letibot_room::lease::is_room_infrastructure(
        "s-gatekeeper-"
    ));
    assert!(!letibot_room::lease::is_room_infrastructure("s-a"));
    drop(a);
}

/// A package whose session the tree no longer holds is CLOSED. Its row stays in the roster - the
/// work is still there to read - but it is neither a live agent nor a seat anybody is offered, and
/// `all` still answers it.
#[test]
fn a_finished_package_is_closed_and_is_not_offered_as_a_seat() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    a.request(&Request::Members {
        rows: vec![
            top("s-a"),
            Member {
                live: false,
                ..top("s-pkg")
            },
        ],
        root: String::new(),
        subtree: false,
    })
    .unwrap();

    let pkg = row(&op, "s-pkg");
    assert!(pkg.closed, "the tree no longer holds it: {pkg:?}");
    assert!(
        !pkg.chatable(),
        "a finished package is nobody to chat with: {pkg:?}"
    );
    let live = row(&op, "s-a");
    assert!(!live.closed, "the tree holds this one: {live:?}");
    assert!(live.chatable());

    let ids = |all: bool| match op.request(&Request::Who { all }).unwrap() {
        Response::Who { rows, .. } => rows.into_iter().map(|r| r.id).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert!(
        ids(true).iter().any(|id| id == "s-pkg"),
        "`all` answers the finished package: {:?}",
        ids(true)
    );
    assert!(
        !ids(false).iter().any(|id| id == "s-pkg"),
        "the default list folds it: {:?}",
        ids(false)
    );
    drop(a);
}

/// The half of the fold that needs no age: a seat with NO process and nothing ever measured on it.
/// An unknown age is still not an age while its socket is up; with no socket and no measurement
/// there is nothing left claiming it is anybody's, and such a row went on being offered a week after
/// the seat died.
#[test]
fn a_seat_with_no_process_and_no_measurement_is_gone_and_one_with_a_process_is_not() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    a.request(&Request::Members {
        rows: vec![top("s-a"), top("s-c")],
        root: String::new(),
        subtree: false,
    })
    .unwrap();

    let here = row(&op, "s-a");
    assert!(here.connected);
    assert!(!here.gone, "no measurement is not an age: {here:?}");
    assert!(here.chatable());

    let away = row(&op, "s-c");
    assert!(!away.connected);
    assert!(
        away.gone,
        "no process and nothing ever measured is the fold: {away:?}"
    );
    assert!(!away.chatable());
    drop(a);
}

/// The one rule, said once. Every listing reads the three verdicts off the row it was given and asks
/// this one question, so a seat cannot be live on one list and folded on another; what each listing
/// keeps for itself is only its own extra rule on top (a head's member column also wants a socket
/// up, the `@` offer marks an away seat `away`).
#[test]
fn the_fold_predicate_is_the_one_rule_every_listing_uses() {
    use letibot_room::seat::SeatVerdicts;
    let v = |infra: bool, closed: bool, gone: bool| SeatVerdicts {
        infra,
        closed,
        gone,
    };
    assert!(v(false, false, false).chatable(), "an ordinary seat");
    for folded in [
        v(true, false, false),
        v(false, true, false),
        v(false, false, true),
        v(true, true, true),
    ] {
        assert!(!folded.chatable(), "{folded:?} is folded");
    }

    // The same answer from the row a listing actually holds. A row that carries none of the three
    // verdicts - an older coordinator, a bridge, a guest - is an ordinary seat: absence of the word
    // is not a closing, and the fold never fires on a verdict nobody made.
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let a = seat(&server, "s-a", Seat::Session);
    let op = seat(&server, OPERATOR, Seat::Operator);
    let mut row = row(&op, "s-a");
    assert!(row.chatable(), "{row:?}");
    for (infra, closed, gone) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        row.infra = infra;
        row.closed = closed;
        row.gone = gone;
        assert!(!row.chatable(), "{row:?} is folded");
        row.infra = false;
        row.closed = false;
        row.gone = false;
    }
    assert!(row.chatable(), "and back: {row:?}");
    drop(a);
}
