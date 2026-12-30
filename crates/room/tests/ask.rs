//! Asks on a real coordinator socket: A asks B and B's answer settles it; a session that is gone
//! only ever escalates, never settles; and every refusal the design names happens before anything is
//! written, so the asking session learns it in the same call.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::ASK_UNROUTABLE_MS;
use letibot_room::server::Server;
use letibot_room::{
    AskState, AskView, DM_ROOM, Event, Group, HOST_ROOM, Member, OPERATOR, Refused, Request,
    Response, Room, SayKind, Seat, Speaker, room_name,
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
            "letibot-room-ask-{}-{}",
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

fn seat(server: &Server, name: &str, project: &str, kind: Seat) -> Seated {
    let (tx, heard) = mpsc::channel();
    let wake = Arc::new(|_: &Event| {});
    let room = room_name(&server.name(), project);
    let client = Client::connect_as(server.path(), Speaker::top_level(name), room, kind, wake)
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, _| {
        let _ = tx.lock().unwrap().send(m.clone());
    }));
    Seated { client, heard }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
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

    fn decline(&self, id: &str, ask: u64, text: &str) -> Response {
        self.call(Request::Decline {
            id: id.into(),
            ask,
            text: text.into(),
        })
    }

    fn withdraw(&self, id: &str, ask: u64) -> Response {
        self.call(Request::Withdraw { id: id.into(), ask })
    }

    /// A `say` of one kind that names a room: the frame a bridge's `room_dm` sends for a dm that
    /// carries a kind.
    fn kinded(&self, id: &str, room: &str, kind: SayKind, to: &str, text: &str) -> Response {
        self.call(Request::Say {
            id: id.into(),
            room: room.into(),
            text: text.into(),
            to: Some(to.into()),
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind,
        })
    }

    /// Every line of `room` this seat may read.
    fn read(&self, room: &str) -> Vec<letibot_room::Message> {
        match self.call(Request::Read {
            room: room.into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        }) {
            Response::History(h) => h.rows,
            other => panic!("expected the history of `{room}`: {other:?}"),
        }
    }

    /// The newest seq in `room`. A line written there moves it; a settle that says nothing does not.
    fn frontier(&self, room: &str) -> u64 {
        match self.call(Request::Read {
            room: room.into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        }) {
            Response::History(h) => h.last_seq,
            other => panic!("expected the history of `{room}`: {other:?}"),
        }
    }

    /// A line hanging from `thread` in `room`. The room answers a thread out of its ring, so a
    /// thread whose root is gone is refused however full the log behind that ring still is.
    fn reply_in(&self, id: &str, room: &str, thread: u64, text: &str) -> Response {
        self.call(Request::Say {
            id: id.into(),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: Some(thread),
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: SayKind::Post,
        })
    }

    fn asks(&self) -> (Vec<AskView>, Vec<AskView>) {
        match self.call(Request::Asks) {
            Response::Asks { by_me, of_me } => (by_me, of_me),
            other => panic!("expected the asks: {other:?}"),
        }
    }

    fn next(&self) -> letibot_room::Message {
        self.heard
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed message")
    }

    fn next_seq(&self, seq: u64) -> letibot_room::Message {
        loop {
            let got = self.next();
            if got.seq == seq {
                return got;
            }
        }
    }
}

fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    // The box's half of every id, pinned: a refusal names the id a name meant.
    server.with_seat_host("lab2x1");
    server
}

fn stored(s: &Scratch) -> Server {
    let server = coordinator(s);
    server.with_chat_store(&s.0.join("chat.json"));
    server
}

fn asked(r: Response) -> AskView {
    match r {
        Response::Asked { ask, .. } => ask,
        other => panic!("expected an ask: {other:?}"),
    }
}

fn refused(r: Response) -> Refused {
    match r {
        Response::Refused { why, .. } => why,
        other => panic!("expected a refusal: {other:?}"),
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

fn sub(session: &str, handle: &str, parent: &str) -> Member {
    Member {
        session: session.into(),
        label: handle.into(),
        handle: handle.into(),
        group: Group::Sub,
        parent: Some(parent.into()),
        starter: None,
        depth: 1,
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

/// A question is chat message addressed to the target, and its `seq` is the ask's id. The answer
/// is a thread reply in the same room, and it is the settle.
#[test]
fn a_question_is_a_message_and_its_answer_settles_the_ask() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);

    let ask = asked(a.ask("q1", "s-b", "which port?"));
    assert_eq!(ask.asker, "s-a");
    assert_eq!(ask.target, "s-b");
    assert_eq!(ask.question, "which port?");
    assert_eq!(ask.room, letibot_room::project_room(A));
    assert!(ask.open(), "{ask:?}");

    // B is woken by the question, and the message names it.
    let question = b.next();
    assert_eq!(question.seq, ask.seq);
    assert_eq!(question.text, "which port?");
    assert_eq!(question.to.as_deref(), Some("s-b@lab2x1"));
    assert_eq!(question.refs[0].kind, "ask");

    // B's side of the room is told the ask is owed, with nothing gone.
    let (_, of_me) = b.asks();
    assert_eq!(of_me.len(), 1);
    assert!(of_me[0].open());
    assert_eq!(of_me[0].gone_since_ms, None);

    let settled = asked(b.reply("r1", ask.seq, "5433"));
    assert!(
        matches!(&settled.state, AskState::Answered { text, ms } if text == "5433" && *ms > 0),
        "{settled:?}"
    );

    // A reads the answer back from its own half, and the answer is in the thread.
    let (by_me, _) = a.asks();
    assert_eq!(by_me.len(), 1);
    assert!(matches!(
        &by_me[0].state,
        AskState::Answered { text, .. } if text == "5433"
    ));
    let answer = a.next_seq(ask.seq + 1);
    assert_eq!(answer.thread, Some(ask.seq));
    assert_eq!(answer.to.as_deref(), Some("s-a@lab2x1"));
    assert_eq!(answer.text, "`s-b@lab2x1` answered your ask #1: 5433");
    assert_eq!(answer.room, ask.room, "an answer stays in the ask's room");
}

/// A `cc@` seat asks like a session does: the room holds the question, the target answers, and the
/// answer reaches the bridge as a dm its session reads with its inbox. No board is needed, because
/// the ask is the room's own record and the answer is a message.
#[test]
fn a_bridge_seat_asks_a_session_and_reads_the_answer_as_a_dm() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let bridge = seat(&server, "cc@etcd", A, Seat::External);
    let b = seat(&server, "s-b", A, Seat::Session);

    let ask = asked(bridge.ask("q1", "s-b", "which port does the proxy use?"));
    assert_eq!(ask.asker, "cc@etcd");
    assert!(ask.open(), "{ask:?}");
    assert_eq!(b.next().seq, ask.seq, "the target is woken by the question");

    let (_, of_me) = b.asks();
    assert_eq!(of_me.len(), 1);

    asked(b.reply("r1", ask.seq, "5433"));
    let (by_me, _) = bridge.asks();
    assert!(
        matches!(&by_me[0].state, AskState::Answered { text, .. } if text == "5433"),
        "{by_me:?}"
    );
    // The answer is a dm to the seat, so the seat's own inbox carries it.
    let Response::Inbox { rows, .. } = bridge.call(Request::Inbox {
        attention: letibot_room::Attention::ToMe,
        limit: None,
        after: None,
    }) else {
        panic!("the seat's inbox answers")
    };
    let answer = rows
        .into_iter()
        .find(|m| m.thread == Some(ask.seq))
        .unwrap_or_else(|| panic!("the answer is in the seat's inbox"));
    assert_eq!(answer.to.as_deref(), Some("etcd@lab2x1"));
    assert_eq!(answer.text, "`s-b@lab2x1` answered your ask #1: 5433");
}

/// Only the session that was asked answers, and only while the ask is open. A stranger's answer is
/// refused with the ask's target named, and the ask is untouched.
#[test]
fn only_the_session_that_was_asked_may_answer() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let c = seat(&server, "s-c", A, Seat::Session);
    let ask = asked(a.ask("q1", "s-b", "which port?"));

    assert!(matches!(
        refused(c.reply("r1", ask.seq, "3306")),
        Refused::AskNotTheTarget { ask: id, target, .. }
            if id == ask.seq && target == "s-b@lab2x1"
    ));
    let (by_me, _) = a.asks();
    assert!(by_me[0].open(), "a stranger's words settle nothing");

    asked(b.reply("r2", ask.seq, "5433"));
    // A second answer to one question is not a second settle.
    assert!(matches!(
        refused(b.reply("r3", ask.seq, "5434")),
        Refused::AskSettled { ask: id, .. } if id == ask.seq
    ));
    assert!(matches!(
        refused(b.reply("r4", 9_999, "nobody asked me")),
        Refused::UnknownAsk { ask: 9_999 }
    ));
}

/// B's connection closing is not B being shut down: the ask stays open, and a return inside the
/// grace is invisible - nothing escalated, nothing settled.
#[test]
fn a_target_back_inside_the_grace_is_still_open_and_never_escalated() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(&b, vec![top("s-b", "bbe")]);
    let ask = asked(a.ask("q1", "s-b", "which port?"));

    drop(b);
    wait_until("`s-b` to be gone", || server.connections() == 1);
    server.tick(server.started_ms());
    let (by_me, _) = a.asks();
    assert!(by_me[0].open(), "a closed connection settles nothing");
    assert!(!by_me[0].escalated, "and it is not escalated yet");
    assert!(by_me[0].gone_since_ms.is_some(), "but the room knows");

    let b = seat(&server, "s-b", A, Seat::Session);
    let (by_me, _) = a.asks();
    assert_eq!(by_me[0].gone_since_ms, None, "a reconnect clears it");
    assert!(!by_me[0].escalated);
    assert_eq!(server.gone_since("s-b"), None);

    // And B can still answer: the ask was never touched.
    asked(b.reply("r1", ask.seq, "5433"));
}

/// Past the grace the ask is escalated - the operator is owed a restart - and it is still open. The
/// grace is the knob, so this needs no sleeping.
#[test]
fn a_target_gone_past_the_grace_escalates_and_a_reconnect_clears_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    server.with_ask_grace(0);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(&b, vec![top("s-b", "bbe")]);
    let ask = asked(a.ask("q1", "s-b", "which port?"));
    assert!(!ask.escalated, "B is connected, so nothing is owed");

    drop(b);
    wait_until("`s-b` to be gone", || server.connections() == 1);
    server.tick(server.started_ms());
    let (by_me, _) = a.asks();
    assert!(by_me[0].open(), "timeouts only escalate, they never settle");
    assert!(
        by_me[0].escalated,
        "the operator is owed a restart: {by_me:?}"
    );

    // B comes back: the escalation is cleared, and the ask still waits for the answer.
    let b = seat(&server, "s-b", A, Seat::Session);
    let (by_me, _) = a.asks();
    assert!(!by_me[0].escalated, "{by_me:?}");
    assert!(by_me[0].open());
    assert_eq!(by_me[0].gone_since_ms, None);
    let (_, of_me) = b.asks();
    assert!(!of_me[0].escalated);
}

/// A refused answer says where the ask stands, and a settle reaches the asker as one line that
/// says it is settled, by whom and with what - not a bare reply it could take for more chat.
#[test]
fn a_settle_says_so_to_the_asker_and_a_wrong_answerer_learns_the_asks_state() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(&a, vec![top("s-a", "mac"), top("s-b", "rano")]);

    let one = asked(a.ask("q1", "s-b", "which port?"));
    let two = asked(a.ask("q2", "s-b", "which user?"));
    let state_of = |r: Response| refused(r).to_string();
    // The asker answering its own ask is told it is still open, and whose it is.
    let open = state_of(a.reply("r0", one.seq, "never mind"));
    assert_eq!(
        open,
        format!(
            "ask #{} was put to `rano@lab2x1`; it is open, and only `rano@lab2x1` may answer or decline it",
            one.seq
        )
    );

    asked(b.reply("r1", one.seq, "5433"));
    let answer = a.next_seq(one.seq + 2);
    assert_eq!(
        answer.text,
        format!("`rano@lab2x1` answered your ask #{}: 5433", one.seq)
    );
    assert_eq!(
        answer.to.as_deref(),
        Some("mac@lab2x1"),
        "addressed to the asker"
    );
    asked(b.decline("d1", two.seq, "not my area"));
    let declined = a.next_seq(answer.seq + 1);
    assert_eq!(
        declined.text,
        format!("`rano@lab2x1` declined your ask #{}: not my area", two.seq)
    );

    assert_eq!(
        state_of(a.reply("r2", one.seq, "again")),
        format!(
            "ask #{} was put to `rano@lab2x1`; it was answered: 5433",
            one.seq
        )
    );
    assert_eq!(
        state_of(a.decline("r3", two.seq, "again")),
        format!(
            "ask #{} was put to `rano@lab2x1`; it was declined: not my area",
            two.seq
        )
    );
    // And the asker's own list says each one's state.
    let (by_me, _) = a.asks();
    let lines: Vec<String> = by_me.iter().map(|x| x.line()).collect();
    assert!(lines[0].ends_with("- answered: 5433"), "{lines:?}");
    assert!(lines[1].ends_with("- declined: not my area"), "{lines:?}");
}

/// A decline is an answer: the ask ends, and the asker's row learns which of the two it was.
#[test]
fn a_decline_settles_the_ask_and_says_so() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let ask = asked(a.ask("q1", "s-b", "which port?"));
    let settled = asked(b.decline("d1", ask.seq, "not my area"));
    assert!(matches!(
        &settled.state,
        AskState::Declined { text, .. } if text == "not my area"
    ));
    let (by_me, _) = a.asks();
    assert_eq!(by_me[0].state.line(), "declined: not my area");
}

/// A deleted session is the one `DOWN`, and only its own connection may say so. Its own asks are
/// withdrawn with it: nothing is left to wait on.
#[test]
fn retire_settles_every_ask_of_that_session_down_and_only_its_own_connection_may_send_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(&b, vec![top("s-b", "bbe")]);
    // Two asks of B, and one of B's own.
    let one = asked(a.ask("q1", "s-b", "which port?"));
    let two = asked(a.ask("q2", "s-b", "and the user?"));
    let theirs = asked(b.ask("q3", "s-a", "ready?"));

    assert!(matches!(
        refused(a.call(Request::Retire {
            id: "x".into(),
            session: "s-b".into(),
        })),
        Refused::NotTheOwners { session } if session == "s-b"
    ));
    // And it is not settled by the attempt.
    let (by_me, _) = a.asks();
    assert!(by_me.iter().all(|x| x.open()));

    match b.call(Request::Retire {
        id: "retire".into(),
        session: "s-b".into(),
    }) {
        Response::Asks { of_me, by_me } => {
            assert!(
                of_me
                    .iter()
                    .all(|x| matches!(x.state, AskState::Down { .. })),
                "{of_me:?}"
            );
            assert!(
                by_me
                    .iter()
                    .all(|x| matches!(&x.state, AskState::Withdrawn { by, .. } if by == "s-b")),
                "{by_me:?}"
            );
        }
        other => panic!("{other:?}"),
    }

    // A's rows learn both: the two it asked are down, the one it was asked was taken back.
    let (by_me, of_me) = a.asks();
    assert_eq!(by_me.len(), 2);
    for ask in &by_me {
        assert!(matches!(ask.state, AskState::Down { .. }), "{ask:?}");
    }
    assert_eq!(of_me.len(), 1);
    assert!(
        matches!(&of_me[0].state, AskState::Withdrawn { by, .. } if by == "s-b"),
        "{:?}",
        of_me[0]
    );
    assert_eq!(of_me[0].seq, theirs.seq);
    assert!(one.seq != two.seq);
}

/// The room outlives the daemons: an ask is in the chat store, so a coordinator restart brings it
/// back - open if it was open, settled if it was settled.
#[test]
fn an_ask_survives_a_coordinator_restart_over_its_store() {
    let dir = Scratch::new();
    let first = stored(&dir);
    let a = seat(&first, "s-a", A, Seat::Session);
    let b = seat(&first, "s-b", A, Seat::Session);
    let open = asked(a.ask("q1", "s-b", "which port?"));
    let settled = asked(a.ask("q2", "s-b", "and the user?"));
    asked(b.reply("r1", settled.seq, "admin"));
    drop(a);
    drop(b);
    first.stop();
    wait_until("the first coordinator to end", || first.connections() == 0);

    let second = stored(&dir);
    let a = seat(&second, "s-a", A, Seat::Session);
    let (by_me, _) = a.asks();
    assert_eq!(by_me.len(), 2, "{by_me:?}");
    let reopened = by_me
        .iter()
        .find(|x| x.seq == open.seq)
        .expect("the open one");
    assert!(reopened.open(), "an open ask is never dropped");
    let reanswered = by_me
        .iter()
        .find(|x| x.seq == settled.seq)
        .expect("the settled one");
    assert!(matches!(
        &reanswered.state,
        AskState::Answered { text, .. } if text == "admin"
    ));
    // And the question is still in the ring, so a thread reply has a root to hang from.
    match a.call(Request::Read {
        room: open.room.clone(),
        since: 0,
        last: None,
        thread: Some(open.seq),
        before: None,
    }) {
        Response::History(h) => assert!(!h.rows.is_empty(), "the question is still there"),
        other => panic!("{other:?}"),
    }
}

/// The same question twice is one ask: several rows carry one id, and one settle releases them all.
#[test]
fn the_same_question_asked_twice_is_one_ask() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let one = asked(a.ask("q1", "s-b", "which port?"));
    let two = asked(a.ask("q2", "s-b", "which port?"));
    assert_eq!(one.seq, two.seq, "one ask, one id");
    let (by_me, _) = a.asks();
    assert_eq!(by_me.len(), 1);
    // A different question is a second ask, and so is a different target.
    let other = asked(a.ask("q3", "s-b", "and the user?"));
    assert_ne!(other.seq, one.seq);
    // A repeat of the request id is answered with the ask it made.
    let again = asked(a.ask("q1", "s-b", "which port?"));
    assert_eq!(again.seq, one.seq);
    let _ = b;
}

/// An ask's `to` is an address like a `say`'s: the one seat a name fits is that seat, so a question
/// asked of the name the room draws reaches the session behind it. A full seat id is unchanged.
#[test]
fn an_ask_to_a_name_reaches_the_one_seat_it_fits() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let titled = Member {
        label: "SereneDB".into(),
        ..top("s-b", "db-fuzz")
    };
    tell(&a, vec![top("s-a", "arango"), titled]);

    let one = asked(a.ask("q1", "db-fuzz", "which port?"));
    assert_eq!(
        one.target, "s-b",
        "the handle names the seat it is drawn on"
    );
    assert_eq!(
        b.next().text,
        "which port?",
        "the seat behind the name hears it"
    );

    let two = asked(a.ask("q2", "SereneDB", "and the host?"));
    assert_eq!(two.target, "s-b", "the title is the same name, folded");
    assert_eq!(b.next().text, "and the host?");

    let three = asked(a.ask("q3", "s-b", "and the user?"));
    assert_eq!(three.target, "s-b", "a full seat id is unchanged");
    assert_eq!(b.next().text, "and the user?");
}

/// Every target the design refuses, refused by name before anything is written.
#[test]
fn self_operator_subagent_and_ambiguous_targets_are_refused() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    tell(
        &a,
        vec![
            top("s-a", "arango"),
            top("s-b", "serenedb"),
            top("s-b2", "serenedb"),
            sub("s-child", "kid", "s-b"),
        ],
    );
    assert!(matches!(
        refused(a.ask("q1", "s-a", "me?")),
        Refused::AskSelf
    ));
    assert!(matches!(
        refused(a.ask("q2", OPERATOR, "you?")),
        Refused::AskOperator
    ));
    assert!(matches!(
        refused(a.ask("q3", "s-child", "you?")),
        Refused::AskSubagent { session, parent } if session == "s-child" && parent == "s-b"
    ));
    assert!(matches!(
        refused(a.ask("q4", "serenedb", "you?")),
        Refused::Ambiguous { candidates, .. } if candidates.len() == 2
    ));
    // An unknown name is refused with the handles that do answer, so a typo is fixable.
    match refused(a.ask("q5", "nobody", "you?")) {
        Refused::AskUnknown { name, known } => {
            assert_eq!(name, "nobody");
            assert!(known.contains(&"arango@lab2x1".to_string()), "{known:?}");
        }
        other => panic!("{other:?}"),
    }
    // A session id of another box is not this box's room's to carry.
    assert!(matches!(
        refused(a.ask("q6", "s-abc@lab2x1", "you?")),
        Refused::AskOtherHost { .. }
    ));
    // The refusal is said in the same call, so nothing was written.
    let (by_me, _) = a.asks();
    assert!(by_me.is_empty(), "{by_me:?}");
}

/// A question asked where the target cannot read it is not a dead end: it is held in the dm, the
/// one room no project decides, and the answer says it went that way and why. A refusal here
/// derailed whole turns - a package that was sent to `host` by it had no seat in `host`.
#[test]
fn an_ask_into_a_room_the_target_cannot_see_is_delivered_by_dm() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", B, Seat::Session);
    let ask = asked(a.call(Request::Ask {
        id: "q1".into(),
        room: letibot_room::project_room(A),
        to: "s-b".into(),
        path: String::new(),
        topic: String::new(),
        question: "which port?".into(),
    }));
    assert_eq!(ask.room, DM_ROOM, "the question is held in the dm: {ask:?}");
    // The asker is told the question did not go where it aimed, and why.
    assert!(ask.why.contains("delivered by dm to `s-b`"), "{ask:?}");
    assert!(
        ask.why
            .contains(&format!("cannot see `{}`", letibot_room::project_room(A))),
        "and the room it could not see: {ask:?}"
    );
    // And the seat owes the answer: it is in the dm, which it reads whatever project it is in.
    let (_, of_me) = b.asks();
    assert_eq!(of_me.len(), 1, "{of_me:?}");
    assert_eq!((of_me[0].seq, of_me[0].room.as_str()), (ask.seq, DM_ROOM));
    // Nothing was written to the room the frame named.
    assert!(a.read(&letibot_room::project_room(A)).is_empty());
    // In the host room, every session hears it, and nothing is redirected.
    let ask = asked(a.call(Request::Ask {
        id: "q2".into(),
        room: HOST_ROOM.into(),
        to: "s-b".into(),
        path: String::new(),
        topic: String::new(),
        question: "which index?".into(),
    }));
    assert_eq!(ask.room, HOST_ROOM);
    assert!(ask.why.is_empty(), "no redirect to explain: {ask:?}");
}

/// A dm that asks is held in the dm, between the asker and the target, whatever project each is
/// in: a `cc@` seat with a project room can ask a seat outside it, and a room the target cannot
/// see sends it there rather than refusing.
#[test]
fn a_dm_that_asks_is_held_in_the_dm_and_not_in_the_askers_room() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let mine = letibot_room::project_room(A);
    let bridge = seat(&server, "cc@letibot", A, Seat::External);
    let them = seat(&server, "cc@dead", "", Seat::External);

    // No room named is the asker's own, and the target is not in it: the dm takes the question.
    let ask = asked(bridge.kinded("q1", "", SayKind::Ask, "dead@lab2x1", "which port?"));
    assert_eq!(ask.room, DM_ROOM, "{ask:?}");
    assert!(ask.why.contains("delivered by dm to `cc@dead`"), "{ask:?}");
    // The room named outright goes the same way, and it is the SAME ask: one question, one row.
    let again = asked(bridge.kinded("q2", &mine, SayKind::Ask, "dead@lab2x1", "which port?"));
    assert_eq!(again.seq, ask.seq, "one ask for one question: {again:?}");
    assert!(again.why.contains("delivered by dm"), "{again:?}");

    // The dm named outright is the same row, and needs no explaining.
    let ask = asked(bridge.kinded("q3", DM_ROOM, SayKind::Ask, "dead@lab2x1", "which port?"));
    assert_eq!(ask.room, DM_ROOM, "{ask:?}");
    assert!(ask.open(), "{ask:?}");
    assert_eq!(ask.target, "cc@dead");
    assert!(ask.why.is_empty(), "asked where it was said: {ask:?}");

    // It lands in the dm: the target is pushed it there and reads it there.
    let question = them.next();
    assert_eq!(question.seq, ask.seq, "{question:?}");
    assert_eq!(question.room, DM_ROOM);
    assert_eq!(question.to.as_deref(), Some("dead@lab2x1"));
    assert!(question.refs.iter().any(|r| r.kind == "ask"));
    let theirs = them.read(DM_ROOM);
    assert_eq!(
        theirs.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![ask.seq],
        "{theirs:?}"
    );

    // And it is one the addressee owes.
    let (_, of_me) = them.asks();
    assert_eq!(of_me.len(), 1, "{of_me:?}");
    assert_eq!((of_me[0].seq, of_me[0].room.as_str()), (ask.seq, DM_ROOM));

    // Nothing was written to the asker's room.
    assert!(
        bridge.read(&mine).is_empty(),
        "the question stayed out of the asker's room"
    );

    // The answer is a reply in the same dm, and the asker is told there.
    asked(them.reply("r1", ask.seq, "5433"));
    let answer = bridge.next_seq(ask.seq + 1);
    assert_eq!(answer.room, DM_ROOM);
    assert_eq!(answer.thread, Some(ask.seq));
    assert_eq!(answer.to.as_deref(), Some("letibot@lab2x1"));
    let (by_me, _) = bridge.asks();
    assert!(
        matches!(&by_me[0].state, AskState::Answered { text, .. } if text == "5433"),
        "{by_me:?}"
    );
}

/// The asker may take its question back, and so may the operator's seat; nobody else may. The
/// withdrawal is said in the thread, so the target is not left nagged by a question that vanished.
#[test]
fn the_asker_withdraws_and_the_operator_may_too() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let c = seat(&server, "s-c", A, Seat::Session);
    let ask = asked(a.ask("q1", "s-b", "which port?"));
    assert!(matches!(
        refused(c.withdraw("w1", ask.seq)),
        Refused::AskNotYours { ask: id, .. } if id == ask.seq
    ));
    let gone = asked(a.withdraw("w2", ask.seq));
    assert!(matches!(
        &gone.state,
        AskState::Withdrawn { by, .. } if by == "s-a"
    ));
    // B is told in the thread.
    let note = b.next_seq(ask.seq + 1);
    assert_eq!(note.thread, Some(ask.seq));
    assert_eq!(note.kind, Seat::System);
    assert!(note.text.contains("withdrawn by s-a"), "{}", note.text);

    // The operator's seat takes another back, and the note says it was them.
    let second = asked(a.ask("q2", "s-b", "and the user?"));
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let gone = asked(op.withdraw("w3", second.seq));
    assert!(matches!(
        &gone.state,
        AskState::Withdrawn { by, .. } if by == OPERATOR
    ));
}

/// An ask of a session that is not connected now is accepted - a service that is briefly down is a
/// fault to repair, not an answer - and, since that seat cannot act, it escalates at once.
#[test]
fn an_ask_of_a_session_that_is_not_connected_escalates_at_once() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    // B is in the tree (a daemon reported it) and has no connection now.
    tell(&a, vec![top("s-a", "arango"), top("s-b", "serenedb")]);
    let ask = asked(a.ask("q1", "s-b", "which port?"));
    assert!(ask.open());
    assert!(
        ask.gone_since_ms.is_some(),
        "the reply says the target is not connected now: {ask:?}"
    );
    assert!(
        ask.escalated,
        "a seat that cannot act is no grace's business"
    );
    assert_eq!(ask.cannot, "was stopped when asked");
    assert!(server.gone_since("s-b").is_some());
    // Back, the escalation is withdrawn.
    let _b = seat(&server, "s-b", A, Seat::Session);
    let (by_me, _) = a.asks();
    assert!(
        !by_me[0].escalated && by_me[0].cannot.is_empty(),
        "{by_me:?}"
    );
}

/// A bridge seat that says its family by hand on the `hello`: it lost the race for `cc@letibot`,
/// took the suffixed name, and reads the family's mail. `Client` has no family knob, so the frame
/// is written here.
struct Raw {
    w: std::os::unix::net::UnixStream,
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
    let (tx, replies) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim())
                && !matches!(v["type"].as_str(), Some("chat") | Some("event"))
            {
                drop(tx.send(v));
            }
            line.clear();
        }
    });
    Raw { w, replies }
}

impl Raw {
    /// One request line, and the frame that answers it.
    fn call(&mut self, req: serde_json::Value) -> Response {
        use std::io::Write;
        writeln!(self.w, "{req}").expect("the request goes out");
        loop {
            let got = self
                .replies
                .recv_timeout(Duration::from_secs(5))
                .expect("an answer");
            if got["id"] == req["id"] {
                return serde_json::from_value(got).expect("a response the client can read");
            }
        }
    }

    fn answer(&mut self, id: &str, ask: u64, text: &str) -> Response {
        self.call(serde_json::json!({
            "type": "reply", "id": id, "ask": ask, "text": text,
        }))
    }
}

/// A family label is the mail a suffixed bridge seat reads; it is not a seat. The ask records the
/// seat it reaches, or the seat that was asked is refused as not the target.
#[test]
fn an_ask_of_a_family_label_records_the_seat_behind_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let mut b = raw_bridge(&server, "cc@letibot-d5d", "cc@letibot");

    let ask = asked(a.call(Request::Ask {
        id: "q1".into(),
        room: DM_ROOM.into(),
        to: "cc@letibot".into(),
        path: String::new(),
        topic: String::new(),
        question: "which rc is prod on?".into(),
    }));
    assert_eq!(
        ask.target, "cc@letibot-d5d",
        "the seat the ask reached, not the label the asker typed"
    );

    let Response::Asked { ask, .. } = b.answer("r1", ask.seq, "v0.8.9-34f") else {
        panic!("the seat behind the label answers its own ask")
    };
    assert!(
        matches!(ask.state, AskState::Answered { .. }),
        "the answer settles it: {ask:?}"
    );
}

/// With two seats reading one family's mail the label is all the room can hold, and either of them
/// is the target: whoever reads that mail answers.
#[test]
fn any_seat_behind_a_stored_family_label_may_answer() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let _first = raw_bridge(&server, "cc@letibot-d5d", "cc@letibot");
    let mut second = raw_bridge(&server, "cc@letibot-e77", "cc@letibot");

    let ask = asked(a.call(Request::Ask {
        id: "q1".into(),
        room: DM_ROOM.into(),
        to: "cc@letibot".into(),
        path: String::new(),
        topic: String::new(),
        question: "which rc is prod on?".into(),
    }));
    assert_eq!(
        ask.target, "cc@letibot",
        "two seats behind it: the label stays"
    );

    let Response::Asked { ask, .. } = second.answer("r1", ask.seq, "v0.8.9-34f") else {
        panic!("a seat reading the family's mail is the target")
    };
    assert!(
        matches!(ask.state, AskState::Answered { .. }),
        "the answer settles it: {ask:?}"
    );
}

// Settling an ask by its row: the question that carried it can leave the room's visible history,
// and the handle it was asked of can stop existing.

/// How many lines push a room's ring past its cap. The ring keeps the newest lines and drops the
/// oldest, and an old ask's question is the oldest thing in it. The lines are short on purpose: a
/// long one is filed as a record and the ring carries only its first line, so bytes never overflow.
fn past_the_ring() -> usize {
    letibot_room::chat::RING + 8
}

/// `n` lines in `room` from `s`, with the per-sender budget out of the way: the point is to push a
/// message out of the ring, not to be polite about it.
fn flood(s: &Seated, room: &str, n: usize, to: Option<&str>) {
    for i in 0..n {
        let said = s.call(Request::Say {
            id: format!("f{i}"),
            room: room.into(),
            text: format!("f{i}"),
            to: to.map(str::to_string),
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: SayKind::Post,
        });
        assert!(matches!(said, Response::Said { .. }), "{said:?}");
    }
}

/// The ring is 500 lines and 256 KiB per room; the ask row is kept past it because it is the whole
/// of *A waits on B*. An answer to a question that has left the room's history still has to land -
/// it was refused `unknown_thread`, which left the ask open for ever.
#[test]
fn an_answer_settles_the_ask_whose_question_left_the_ring() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    server.with_budget(2000);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let room = letibot_room::project_room(A);
    let ask = asked(a.ask("q1", "s-b", "which port?"));

    flood(&b, &room, past_the_ring(), None);
    // A thread is answered out of the ring, not the log: the question is gone from what the room
    // can hang a line on, which is the refusal that used to end an answer's route.
    assert!(
        matches!(
            refused(b.reply_in("probe", &room, ask.seq, "still there?")),
            Refused::UnknownThread { thread } if thread == ask.seq
        ),
        "the question is out of the room's visible history"
    );
    let frontier = a.frontier(&room);

    let settled = asked(b.reply("r1", ask.seq, "5433"));
    assert!(
        matches!(&settled.state, AskState::Answered { text, .. } if text == "5433"),
        "the answer lands on the row: {settled:?}"
    );
    let (by_me, _) = a.asks();
    assert!(
        matches!(&by_me[0].state, AskState::Answered { text, .. } if text == "5433"),
        "and the asker reads it back: {by_me:?}"
    );
    // The answer is recorded, not said: the room whose thread is gone gains no line at all.
    assert_eq!(
        a.frontier(&room),
        frontier,
        "a settle with no thread in the room wrote nothing"
    );
}

/// A dm ask whose asker's daemon has been gone for days and whose question is long out of the dm
/// ring. The target still owns the answer, and its decline still ends the ask - the asker being gone
/// is not a reason nobody may settle it.
#[test]
fn a_decline_settles_the_ask_whose_asker_is_gone_and_whose_question_left_the_ring() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    server.with_budget(2000);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    let ask = asked(a.call(Request::Ask {
        id: "q1".into(),
        room: DM_ROOM.into(),
        to: "s-b".into(),
        path: String::new(),
        topic: String::new(),
        question: "rcheck please: branch pk/x at deadbeef".into(),
    }));
    assert_eq!(ask.room, DM_ROOM, "{ask:?}");

    // The dm goes on, and the question goes out of the ring with it; then the asker is gone.
    flood(&a, DM_ROOM, past_the_ring(), Some("s-b"));
    assert!(
        matches!(
            refused(a.call(Request::Dm {
                id: "probe".into(),
                to: "s-b".into(),
                text: "still there?".into(),
                thread: Some(ask.seq),
                attachments: Vec::new(),
            })),
            Refused::UnknownThread { thread } if thread == ask.seq
        ),
        "the question is out of the dm's visible history"
    );
    drop(a);
    wait_until("`s-a` to be gone", || server.connections() == 1);

    let settled = asked(b.decline("r1", ask.seq, "no cargo here, ask lab1x2"));
    assert!(
        matches!(&settled.state, AskState::Declined { text, .. } if text == "no cargo here, ask lab1x2"),
        "the decline lands on the row: {settled:?}"
    );
    let (_, of_me) = b.asks();
    let mine = of_me
        .iter()
        .find(|q| q.seq == ask.seq)
        .unwrap_or_else(|| panic!("the ask is still the target's to read: {of_me:?}"));
    assert!(!mine.open(), "and it is no longer owed: {mine:?}");
}

/// A handle no seat answers to any more is not a session the operator owes a restart, and an open
/// ask is kept for ever: past the unroutable window the room closes it with the reason on the row,
/// so no board waits on a name that does not exist.
#[test]
fn an_ask_of_a_handle_that_answers_to_nobody_is_closed_with_a_reason() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let ghost = seat(&server, "cc@letibot", "", Seat::External);
    let ask = asked(a.call(Request::Ask {
        id: "q1".into(),
        room: DM_ROOM.into(),
        to: "cc@letibot".into(),
        path: String::new(),
        topic: String::new(),
        question: "what does the door do when safesearch is absent?".into(),
    }));
    assert_eq!(ask.target, "cc@letibot", "{ask:?}");

    drop(ghost);
    wait_until("`cc@letibot` to be gone", || server.connections() == 1);
    // One pass of the clock first: the room notices the handle is absent, and noticing is not closing.
    server.tick(server.started_ms());
    let gone = server
        .gone_since("cc@letibot")
        .expect("the room knows the handle has no connection");

    server.tick(gone + ASK_UNROUTABLE_MS - 1);
    let (by_me, _) = a.asks();
    assert!(
        by_me[0].open(),
        "a bridge that is only away keeps its ask: {by_me:?}"
    );

    server.tick(gone + ASK_UNROUTABLE_MS);
    let (by_me, _) = a.asks();
    assert!(
        !by_me[0].open(),
        "a day on, nothing answers to the handle: {by_me:?}"
    );
    assert!(
        matches!(&by_me[0].state, AskState::Declined { text, .. } if text.contains("no seat answers")),
        "the row says why it ended: {:?}",
        by_me[0]
    );
}

/// The other side of that window: a session that stopped is a member of its project's tree, so it
/// answers to its name and its asks wait for the restart however long that takes.
#[test]
fn a_session_that_stopped_keeps_its_ask_open_past_that_window() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(&b, vec![top("s-b", "bbe")]);
    let ask = asked(a.ask("q1", "s-b", "which port?"));

    drop(b);
    wait_until("`s-b` to be gone", || server.connections() == 1);
    let gone = server.gone_since("s-b").expect("`s-b` is gone");
    server.tick(gone + ASK_UNROUTABLE_MS);

    let (by_me, _) = a.asks();
    assert!(
        by_me[0].open() && by_me[0].seq == ask.seq,
        "a stopped session is a restart owed, not a handle that answers to nobody: {by_me:?}"
    );
}
