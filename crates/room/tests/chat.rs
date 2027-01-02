//! Chat on a real coordinator socket: two projects and the host room on one server, sessions of each,
//! the operator and an external. Who sees what, who is told, and who is refused.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Attention, Event, HOST_ROOM, Message, OPERATOR, RING, Refused, Request, Response, Room, Seat,
    Speaker, project_room, room_name,
};

mod support;

use support::{PATIENCE, wait_socket_gone, wait_until, wait_until_by};

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-chat-{}-{}",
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

    fn next(&self) -> (Message, bool) {
        self.heard
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed message")
    }

    /// The push of message `seq`; a repeated push of an older one is skipped.
    fn next_seq(&self, seq: u64) -> (Message, bool) {
        loop {
            let got = self.next();
            if got.0.seq == seq {
                return got;
            }
        }
    }

    fn silent(&self) {
        assert!(
            self.heard.recv_timeout(Duration::from_millis(300)).is_err(),
            "nothing was pushed"
        );
    }

    fn rooms(&self) -> Vec<String> {
        match self.call(Request::Rooms) {
            Response::Rooms { rows } => rows.into_iter().map(|r| r.id).collect(),
            other => panic!("{other:?}"),
        }
    }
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

fn coordinator(s: &Scratch) -> Server {
    let server = Server::serve(&s.0.join("room.sock"), Room::new()).expect("a coordinator");
    // The box's half of every id, pinned: a refusal names the id a name meant, and a test must not
    // depend on the name of the machine it runs on.
    server.with_seat_host("lab2x1");
    server
}

#[test]
fn two_projects_and_the_host_room_on_one_coordinator() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);

    // Each session lists the host room and its own project's, and never the other's.
    assert_eq!(a1.rooms(), vec![HOST_ROOM.to_string(), project_room(A)]);
    assert_eq!(b1.rooms(), vec![HOST_ROOM.to_string(), project_room(B)]);
    // The operator lists all three.
    let mut all = op.rooms();
    all.sort();
    assert_eq!(
        all,
        vec![HOST_ROOM.to_string(), project_room(A), project_room(B)]
    );

    // Unnamed room means the project's own: B never hears A's, the operator does.
    let m = said(a1.say("1", "", "project a only"));
    assert_eq!(m.room, project_room(A));
    assert_eq!(op.next().0.text, "project a only");
    b1.silent();
    // Another project's room is refused naming both, and says nothing about what is in it.
    match refused(b1.call(Request::Read {
        room: project_room(A),
        since: 0,
        last: None,
        thread: None,
        before: None,
    })) {
        Refused::NotYourRoom { room, own } => {
            assert_eq!(
                (room.as_str(), own.as_str()),
                (project_room(A).as_str(), project_room(B).as_str())
            )
        }
        other => panic!("a room of another project is not an unknown one: {other:?}"),
    }
    assert!(matches!(
        refused(a1.say("2", &project_room(B), "reach")),
        Refused::NotYourRoom { .. }
    ));

    // A host message reaches both projects and the operator, but not its author. The host room
    // carries a mention, so this one names the session it is for.
    said(a1.say("3", HOST_ROOM, "@s-b1 to the host"));
    assert_eq!(b1.next().0.text, "@s-b1@lab2x1 to the host");
    assert_eq!(op.next().0.text, "@s-b1@lab2x1 to the host");
    a1.silent();

    // The operator posts in all three rooms.
    for room in [HOST_ROOM.to_string(), project_room(A), project_room(B)] {
        let m = said(op.say("op", &room, &format!("op in {room}")));
        assert_eq!(m.author, OPERATOR);
        assert_eq!(m.kind, Seat::Operator);
    }
    assert_eq!(a1.next().0.room, HOST_ROOM);
    assert_eq!(a1.next().0.room, project_room(A));
    a1.silent();
    assert_eq!(b1.next().0.room, HOST_ROOM);
    assert_eq!(b1.next().0.room, project_room(B));
    b1.silent();
}

#[test]
fn nobody_connects_as_the_operator_without_the_seat_and_the_seat_needs_the_name() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let wake = Arc::new(|_: &Event| {});
    let named = |who: &str, project: &str, seat| {
        Client::connect_as(
            server.path(),
            Speaker::top_level(who),
            room_name(&server.name(), project),
            seat,
            wake.clone(),
        )
    };
    assert!(named(OPERATOR, A, Seat::Session).is_err());
    assert!(named("s-sneaky", "", Seat::Operator).is_err());
    assert!(named("s-sneaky", "", Seat::External).is_err());
    assert!(named("claude-code", "", Seat::External).is_ok());
    assert!(named("operator", "", Seat::External).is_err());
}

#[test]
fn dms_mentions_threads_and_the_inbox() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let cc = seat(&server, "claude-code", "", Seat::External);

    // A mention names its reader in the push; a bystander is not named.
    said(a1.say("1", "", "@s-a2 look at this"));
    assert!(a2.next().1, "named");
    let root = said(a1.say("2", "", "plain"));
    assert!(!a2.next().1);

    // A reply hangs from its root, and a read by thread returns both. It names its reader in the
    // text: a reply stays in its root's room, so `to` would be a private message and is refused.
    let reply = said(a2.call(Request::Say {
        id: "3".into(),
        room: String::new(),
        text: "@s-a1 answer".into(),
        to: None,
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(reply.thread, Some(root.seq));
    assert_eq!(reply.room, project_room(A));
    assert!(a1.next_seq(reply.seq).1, "a reply names its root's author");
    match a1.call(Request::Read {
        room: String::new(),
        since: 0,
        last: None,
        thread: Some(root.seq),
        before: None,
    }) {
        Response::History(h) => assert_eq!(
            h.rows.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![root.seq, reply.seq]
        ),
        other => panic!("{other:?}"),
    }

    // A DM goes to its addressee only, and only they and the author can read it.
    let dm = said(a1.call(Request::Dm {
        id: "4".into(),
        to: "claude-code".into(),
        text: "private".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    assert_eq!(dm.room, "dm");
    // A bridge in no project sees the host room and its dms, so the dm is the first thing it hears:
    // a line said in A's room is not pushed to it at all.
    assert_eq!(cc.next().0.text, "private");
    cc.silent();
    for outsider in [&a2, &b1] {
        match outsider.call(Request::Read {
            room: "dm".into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        }) {
            Response::History(h) => assert!(h.rows.is_empty(), "{:?}", h.rows),
            other => panic!("{other:?}"),
        }
    }
    // A name nobody answers to is refused, not delivered to no one.
    assert!(matches!(
        refused(a1.call(Request::Dm {
            id: "5".into(),
            to: "nobody-here".into(),
            text: "x".into(),
            thread: None,
            attachments: Vec::new(),
        })),
        Refused::UnknownAddressee { .. }
    ));

    // The inbox replays what a reader has not acknowledged, counts what the filter left out, and
    // an ack moves the cursor.
    match a2.call(Request::Inbox {
        attention: Attention::Mentions,
        limit: None,
        after: None,
    }) {
        Response::Inbox {
            rows,
            skipped,
            cursor,
            head,
            ..
        } => {
            assert_eq!(rows.len(), 1, "only the mention: {rows:?}");
            assert!(skipped >= 1);
            assert_eq!(cursor, 0, "no ack yet");
            assert!(head >= 4);
            assert!(matches!(
                a2.call(Request::Ack { seq: head }),
                Response::Acked { cursor } if cursor == head
            ));
        }
        other => panic!("{other:?}"),
    }
    match a2.call(Request::Inbox {
        attention: Attention::All,
        limit: None,
        after: None,
    }) {
        Response::Inbox { rows, .. } => assert!(rows.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_operator_reads_every_dm_and_no_session_can() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let cc = seat(&server, "claude-code", "", Seat::External);
    let op = seat(&server, OPERATOR, "", Seat::Operator);

    // Two pairs, neither of them the operator's: what the box's seats say to each other.
    let one = said(a1.call(Request::Dm {
        id: "d1".into(),
        to: "s-a2".into(),
        text: "only the two of us".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let two = said(b1.call(Request::Dm {
        id: "d2".into(),
        to: "claude-code".into(),
        text: "a word between projects".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let _ = (a2.next(), cc.next());

    // The operator reads both, and every other dm on the box.
    match op.call(Request::Dms { last: None }) {
        Response::History(h) => {
            let seqs: Vec<u64> = h.rows.iter().map(|m| m.seq).collect();
            assert!(
                seqs.contains(&one.seq) && seqs.contains(&two.seq),
                "{seqs:?}"
            );
            assert_eq!(h.room, "dm");
        }
        other => panic!("{other:?}"),
    }

    // Reading them moves nothing: the operator's inbox cursor is where it was, and each party
    // still reads its own dm and only that.
    let cursor = |who: &Seated| match who.call(Request::Inbox {
        attention: Attention::All,
        limit: None,
        after: None,
    }) {
        Response::Inbox { cursor, .. } => cursor,
        other => panic!("{other:?}"),
    };
    let before = cursor(&op);
    let _ = op.call(Request::Dms { last: None });
    assert_eq!(cursor(&op), before, "the all-dms read moved a cursor");
    for (who, expect) in [(&a1, one.seq), (&a2, one.seq)] {
        match who.call(Request::Read {
            room: "dm".into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        }) {
            Response::History(h) => assert_eq!(
                h.rows.iter().map(|m| m.seq).collect::<Vec<_>>(),
                vec![expect],
                "a party still reads its own dm, and only that"
            ),
            other => panic!("{other:?}"),
        }
    }

    // A session asking for the box's dms is refused: another pair's talk is not a read.
    assert_eq!(
        refused(a1.call(Request::Dms { last: None })),
        Refused::NotTheOperator
    );
    assert_eq!(
        refused(cc.call(Request::Dms { last: None })),
        Refused::NotTheOperator
    );
    server.stop();
}

#[test]
fn a_daemon_reports_facts_and_nobody_else_may() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let notify = |who: &Seated, source: &str| {
        who.call(Request::Notify {
            id: "n1".into(),
            room: String::new(),
            source: source.into(),
            text: "filed t-7".into(),
            refs: vec![letibot_room::Ref {
                kind: "todo".into(),
                id: "t-7".into(),
            }],
        })
    };
    let m = said(notify(&a1, "todo"));
    assert_eq!((m.kind, m.author.as_str()), (Seat::System, "todo"));
    assert_eq!(m.room, project_room(A));
    let (heard, _) = op.next();
    assert_eq!(heard.refs[0].id, "t-7");
    assert!(matches!(
        refused(notify(&op, "todo")),
        Refused::ReservedName { .. }
    ));
    assert!(matches!(
        refused(notify(&a1, "operator")),
        Refused::ReservedName { .. }
    ));
}

fn stored(s: &Scratch) -> Server {
    let server = coordinator(s);
    server.with_chat_store(&s.0.join("room.chat"));
    server
}

fn instance_of(c: &Client) -> u64 {
    c.welcome().instance
}

#[test]
fn chat_history_seq_cursor_and_dedup_survive_a_coordinator_restart() {
    let dir = Scratch::new();
    let first = stored(&dir);
    let a = seat(&first, "s-a1", A, Seat::Session);
    // In A's room, so the two sessions' lines are the ones its cursor is about.
    let cc = seat(&first, "claude-code", A, Seat::External);
    let before = instance_of(&a.client);
    assert_ne!(before, 0);
    let one = said(a.say("r1", "", "before the restart"));
    let two = said(a.say("r2", "", "second"));
    // cc reads its inbox and acks the first only.
    cc.call(Request::Ack { seq: one.seq });
    first.stop();
    drop((a, cc));
    wait_socket_gone(&dir.0.join("room.sock"));

    let second = stored(&dir);
    let a = seat(&second, "s-a1", A, Seat::Session);
    let cc = seat(&second, "claude-code", A, Seat::External);
    assert_ne!(
        instance_of(&a.client),
        before,
        "a restart changes the instance"
    );
    match a.call(Request::Read {
        room: String::new(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(
            h.rows.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            vec!["before the restart", "second"]
        ),
        other => panic!("{other:?}"),
    }
    // A repeated request id is still one message, and seq continues.
    assert_eq!(said(a.say("r2", "", "second")).seq, two.seq);
    let three = said(a.say("r3", "", "after"));
    assert_eq!(three.seq, two.seq + 1);
    match cc.call(Request::Inbox {
        attention: Attention::All,
        limit: Some(10),
        after: None,
    }) {
        Response::Inbox { rows, .. } => assert_eq!(
            rows.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![two.seq, three.seq],
            "the cursor was kept"
        ),
        other => panic!("{other:?}"),
    }
    second.stop();
}

#[test]
fn a_restart_without_a_store_starts_chat_over_and_changes_the_instance() {
    let dir = Scratch::new();
    let first = coordinator(&dir);
    let a = seat(&first, "s-a1", A, Seat::Session);
    let id = instance_of(&a.client);
    said(a.say("r1", "", "gone"));
    first.stop();
    drop(a);
    wait_socket_gone(&dir.0.join("room.sock"));
    let second = coordinator(&dir);
    let a = seat(&second, "s-a1", A, Seat::Session);
    assert_eq!(second.chat_head(), 0);
    assert_ne!(instance_of(&a.client), id);
    second.stop();
}

#[test]
fn a_linked_client_redials_a_restarted_coordinator_and_hears_what_follows() {
    let dir = Scratch::new();
    let first = stored(&dir);
    let a = seat(&first, "s-a1", A, Seat::Session);
    let before = instance_of(&a.client);
    first.stop();
    wait_socket_gone(&dir.0.join("room.sock"));
    let second = stored(&dir);
    // No request from `a`: the redial alone brings the connection back.
    wait_until_by(
        "the client to redial the restarted coordinator",
        std::time::Instant::now() + support::PATIENCE,
        || a.client.connected() && instance_of(&a.client) != before,
    );
    let b = seat(&second, "s-a2", A, Seat::Session);
    said(b.say("r1", "", "@s-a1 after the restart"));
    let (m, named) = a.next();
    assert_eq!(m.text, "@s-a1@lab2x1 after the restart");
    assert!(named);
    // And a request on the redialled connection works.
    said(a.say("r2", "", "back"));
    second.stop();
}

/// A message to a session that is not connected is neither pushed nor lost: the room keeps it and
/// pushes it when that session connects, and its inbox cursor counts it unread in the meantime.
#[test]
fn a_message_to_a_session_that_is_away_is_delivered_when_it_connects() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    // It connects once, so the room has a cursor for it, and then goes.
    let away = seat(&server, "s-away", A, Seat::Session);
    drop(away);
    wait_until("the away session's connection to close", || {
        server.connections() == 0
    });
    let here = seat(&server, "s-here", A, Seat::Session);
    let m = said(here.say("1", "", "@s-away: the disk is free now"));
    // It comes back, and the message it was not connected for arrives without it asking.
    let back = seat(&server, "s-away", A, Seat::Session);
    let (got, names) = back.next();
    assert_eq!(got.seq, m.seq, "the message it missed");
    assert!(names, "and it names the reader");
    // Counted while it was away: the cursor did not move, so the room's own read says one unread.
    match back.call(Request::Rooms) {
        Response::Rooms { rows } => {
            let project = rows
                .iter()
                .find(|r| r.id == project_room(A))
                .unwrap_or_else(|| panic!("its own room: {rows:?}"));
            assert_eq!(project.unread, 1, "counted as unread until it acks");
        }
        other => panic!("{other:?}"),
    }
    // And an inbox read has it too: the push is a convenience, the record is the log.
    match back.call(Request::Inbox {
        attention: Attention::All,
        limit: None,
        after: None,
    }) {
        Response::Inbox { rows, .. } => {
            assert!(rows.iter().any(|r| r.seq == m.seq), "{rows:?}");
        }
        other => panic!("{other:?}"),
    }
}

/// The inbox one absent member can grow is bounded, and what does not fit is a push that was not
/// made - the ring still has every message, so the oldest is dropped from the PUSH, never lost.
#[test]
fn an_absent_members_inbox_is_bounded_and_the_ring_still_has_the_rest() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    // The flood is this test's subject, not the room's etiquette: one sender says all of it.
    server.with_budget(letibot_room::server::MAX_PENDING as u32 + 20);
    let away = seat(&server, "s-away", A, Seat::Session);
    drop(away);
    wait_until("the away session's connection to close", || {
        server.connections() == 0
    });
    let here = seat(&server, "s-here", A, Seat::Session);
    let bound = letibot_room::server::MAX_PENDING;
    let sent = bound + 10;
    let mut last = 0;
    for i in 0..sent {
        last = said(here.say(&format!("m{i}"), "", &format!("@s-away line {i}"))).seq;
    }
    let back = seat(&server, "s-away", A, Seat::Session);
    // Read until the newest line arrives: the pushes come in the order they were said, so once the
    // last one is here every push there will be is here, however slow the box is.
    let mut pushed = Vec::new();
    while pushed.last() != Some(&last) {
        match back.heard.recv_timeout(PATIENCE) {
            Ok((m, _)) if m.kind != Seat::System => pushed.push(m.seq),
            Ok(_) => {}
            Err(_) => panic!("the newest line was never pushed: {pushed:?}"),
        }
    }
    assert_eq!(pushed.len(), bound, "the newest {bound} are pushed");
    assert!(
        pushed.windows(2).all(|w| w[0] < w[1]),
        "in the order they were said"
    );
    // Nothing was cut from the record: the oldest of them is still readable.
    match back.call(Request::Inbox {
        attention: Attention::All,
        limit: None,
        after: None,
    }) {
        Response::Inbox { rows, .. } => {
            assert_eq!(rows.len(), sent, "the ring still has all {sent}");
        }
        other => panic!("{other:?}"),
    }
}

/// Drain what a seat is pushed until it goes quiet.
fn drained(s: &Seated) -> Vec<Message> {
    let mut out = Vec::new();
    while let Ok((m, _)) = s.heard.recv_timeout(Duration::from_millis(300)) {
        out.push(m);
    }
    out
}

/// A member joining a busy room is told what was said as one digest, a mention to it stays
/// verbatim, and the history is still there to read.
#[test]
fn a_member_joining_a_busy_room_gets_a_digest_and_its_mention_verbatim() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    // A busy room is the subject here, so the sender's budget is lifted out of the way.
    server.with_budget(40);
    let talker = seat(&server, "s-talker", A, Seat::Session);
    for i in 0..30 {
        said(talker.say(&format!("m{i}"), "", &format!("line {i}")));
    }
    said(talker.say("q", "", "who has the disk?"));
    said(talker.say("ping", "", "@s-new look at this"));

    let fresh = seat(&server, "s-new", A, Seat::Session);
    let got = drained(&fresh);
    let verbatim: Vec<&Message> = got.iter().filter(|m| m.kind != Seat::System).collect();
    let digests: Vec<&Message> = got.iter().filter(|m| m.kind == Seat::System).collect();
    assert_eq!(verbatim.len(), 1, "{got:?}");
    assert_eq!(verbatim[0].text, "@s-new@lab2x1 look at this");
    assert_eq!(digests.len(), 1, "one digest for the room: {got:?}");
    let text = &digests[0].text;
    assert!(text.contains("s-talker@lab2x1 31"), "{text}");
    assert!(text.contains("unanswered: #31"), "{text}");
    assert!(text.contains("more: `room read"), "{text}");
    assert!(text.matches("\n  #").count() <= 3, "{text}");
    match fresh.call(Request::Read {
        room: String::new(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(h.rows.len(), 32, "full history on demand"),
        other => panic!("{other:?}"),
    }
}

/// A line said while a seat is joining reaches it exactly once: pushed live or folded into the
/// join digest, never both. The seam holds the joining thread after its registration and digest
/// snapshot - the window where a line could be said twice.
#[test]
fn a_line_said_as_a_seat_joins_is_delivered_once() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let talker = seat(&server, "s-talker", A, Seat::Session);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    server.with_join_seam(move || {
        let _ = entered_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
    });
    let joining = {
        let server = server.clone();
        std::thread::spawn(move || seat(&server, "s-new", A, Seat::Session))
    };
    entered_rx
        .recv_timeout(PATIENCE)
        .expect("the seat to reach the join seam");
    let said = said(talker.say("while-joining", "", "said across the join"));
    release_tx.send(()).expect("the seam to release");
    let fresh = joining.join().expect("the joining seat");
    let mut got = Vec::new();
    let deadline = std::time::Instant::now() + PATIENCE;
    while let Ok((m, _)) = fresh.heard.recv_timeout(Duration::from_millis(500)) {
        got.push(m);
        assert!(
            std::time::Instant::now() < deadline,
            "still receiving: {got:?}"
        );
    }
    let told = got
        .iter()
        .filter(|m| m.text.contains("said across the join"))
        .count();
    assert_eq!(told, 1, "the joining seat was told {told} times: {got:?}");
    assert!(
        got.iter()
            .any(|m| m.seq == said.seq && m.kind != Seat::System),
        "the line was pushed live: {got:?}"
    );
}

/// After a coordinator restart the reconnecting member is told a digest of what it missed.
#[test]
fn a_member_reconnecting_after_a_restart_gets_a_digest_of_what_it_missed() {
    let dir = Scratch::new();
    let first = stored(&dir);
    // Eleven lines from one sender into one room: the budget would hold the last back.
    first.with_budget(20);
    let away = seat(&first, "s-away", A, Seat::Session);
    let talker = seat(&first, "s-talker", A, Seat::Session);
    let heard = said(talker.say("a", "", "while connected"));
    // The daemon's model took it, so it acks; a push alone is not a seen mark.
    let _ = away.call(Request::Ack { seq: heard.seq });
    drop(away);
    wait_until("the connection to close", || first.connections() == 1);
    for i in 0..10 {
        said(talker.say(&format!("m{i}"), "", &format!("missed {i}")));
    }
    first.stop();
    drop(talker);
    wait_socket_gone(&dir.0.join("room.sock"));

    let second = stored(&dir);
    let back = seat(&second, "s-away", A, Seat::Session);
    let got = drained(&back);
    assert_eq!(got.len(), 1, "one digest, not the messages: {got:?}");
    assert_eq!(got[0].kind, Seat::System);
    assert!(got[0].text.starts_with("10 since "), "{}", got[0].text);
    assert!(got[0].text.contains("s-talker 10"), "{}", got[0].text);
    second.stop();
}

/// A session that was pushed a message and never acked it - its daemon dropped it, or restarted
/// before a turn took it - is told it again in the join digest.
#[test]
fn a_message_pushed_but_never_acked_is_in_the_next_join_digest() {
    let dir = Scratch::new();
    let first = stored(&dir);
    let away = seat(&first, "s-away", A, Seat::Session);
    let talker = seat(&first, "s-talker", A, Seat::Session);
    said(talker.say("a", "", "pushed and dropped"));
    drop(away);
    wait_until("the connection to close", || first.connections() == 1);
    first.stop();
    drop(talker);
    wait_socket_gone(&dir.0.join("room.sock"));

    let second = stored(&dir);
    let back = seat(&second, "s-away", A, Seat::Session);
    let got = drained(&back);
    assert_eq!(got.len(), 1, "one digest: {got:?}");
    assert!(
        got[0].text.contains("pushed and dropped"),
        "{}",
        got[0].text
    );
    second.stop();
}

#[test]
fn a_short_bridge_name_is_the_one_connected_bridge_or_ambiguous() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let one = seat(&server, "cc@app", "", Seat::External);

    // One bridge: `claude-code` in `to` and `@cc` in the text both reach it, by its full name.
    let m = said(a1.call(Request::Say {
        id: "1".into(),
        room: "host".into(),
        text: "@cc look".into(),
        to: Some("claude-code".into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.to.as_deref(), Some("app@lab2x1"));
    assert_eq!(m.text, "@app@lab2x1 look");
    let (heard, named) = one.next();
    assert_eq!(heard.seq, m.seq);
    assert!(named, "the mention names the bridge");

    // Two bridges: the short name is refused and lists both.
    let two = seat(&server, "cc@web", "", Seat::External);
    match refused(a1.say("2", "host", "@claude-code hi")) {
        Refused::Ambiguous { candidates, .. } => {
            assert_eq!(candidates, vec!["cc@app".to_string(), "cc@web".to_string()])
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        refused(a1.call(Request::Dm {
            id: "3".into(),
            to: "cc".into(),
            text: "hi".into(),
            thread: None,
            attachments: Vec::new(),
        })),
        Refused::Ambiguous { .. }
    ));
    // The full name still works, and a name already held is refused.
    said(a1.call(Request::Dm {
        id: "4".into(),
        to: "cc@web".into(),
        text: "hi".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    drop(two);
    let again = Client::connect_as(
        server.path(),
        Speaker::top_level("cc@app"),
        room_name(&server.name(), ""),
        Seat::External,
        Arc::new(|_: &Event| {}),
    );
    assert!(
        again
            .err()
            .is_some_and(|e| e.to_string().contains("already speaks")),
        "a second `cc@app` is refused"
    );
}

fn roster_names(who: &Seated) -> Vec<String> {
    match who.call(Request::Roster {
        room: "host".into(),
    }) {
        Response::Roster { rows, .. } => rows
            .into_iter()
            .filter(|r| r.kind == Seat::External)
            .map(|r| r.name)
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_short_bridge_name_resolves_when_unique_and_both_show_qualified_when_two_share_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let one = seat(
        &server,
        "cc@stroppy-io:stroppy-conformity",
        "",
        Seat::External,
    );

    let m = said(a1.say("1", "host", "@cc@stroppy-conformity hi"));
    assert_eq!(
        m.text, "@stroppy-conformity@lab2x1 hi",
        "every mention prints the one handle"
    );
    let (heard, named) = one.next();
    assert_eq!(heard.text, "@stroppy-conformity@lab2x1 hi");
    assert!(named, "the short form reached the bridge");
    assert_eq!(
        roster_names(&a1),
        vec!["stroppy-conformity@lab2x1".to_string()]
    );

    let two = seat(&server, "cc@other:stroppy-conformity", "", Seat::External);
    match refused(a1.say("2", "host", "@cc@stroppy-conformity hi")) {
        Refused::Ambiguous { candidates, .. } => assert_eq!(
            candidates,
            vec![
                "cc@other:stroppy-conformity".to_string(),
                "cc@stroppy-io:stroppy-conformity".to_string()
            ]
        ),
        other => panic!("{other:?}"),
    }
    let mut shown = roster_names(&a1);
    shown.sort();
    assert_eq!(
        shown,
        vec![
            "other:stroppy-conformity@lab2x1".to_string(),
            "stroppy-io:stroppy-conformity@lab2x1".to_string()
        ]
    );
    let q = said(a1.say("3", "host", "@cc@other:stroppy-conformity hi"));
    assert_eq!(q.text, "@other:stroppy-conformity@lab2x1 hi");
    let (heard, named) = one.next();
    assert_eq!(heard.seq, q.seq);
    assert!(!named, "the other bridge's qualified name is not this one");

    drop(two);
    wait_until("the second bridge to leave", || {
        roster_names(&a1).len() == 1
    });
    assert_eq!(
        roster_names(&a1),
        vec!["stroppy-conformity@lab2x1".to_string()]
    );
    let again = said(a1.say("4", "host", "@cc@stroppy-conformity hi once more"));
    assert_eq!(again.text, "@stroppy-conformity@lab2x1 hi once more");
}

#[test]
fn a_folder_mention_wakes_every_bridge_of_the_folder_and_an_exact_single_stays_single() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let g1 = seat(&server, "cc@stroppy-io:alpha", "", Seat::External);
    let g2 = seat(&server, "cc@stroppy-io:beta", "", Seat::External);
    let g3 = seat(&server, "cc@elsewhere:gamma", "", Seat::External);

    let m = said(a1.say("1", "host", "@cc@stroppy-io go"));
    assert_eq!(m.text, "@cc@stroppy-io:* go");
    assert!(g1.next().1, "alpha is addressed");
    assert!(g2.next().1, "beta is addressed");
    assert!(!g3.next().1, "a bridge of another folder is not");

    let solo = seat(&server, "cc@solo", "", Seat::External);
    let m = said(a1.say("2", "host", "@cc@solo hi"));
    assert_eq!(m.text, "@solo@lab2x1 hi", "the exact handle stays single");
    assert!(solo.next().1);
    assert!(!g1.next().1);
    let _ = (g2.next(), g3.next());

    let sibling = seat(&server, "cc@solo:other", "", Seat::External);
    let m = said(a1.say("3", "host", "@cc@solo hi again"));
    assert_eq!(
        m.text, "@cc@solo:* hi again",
        "a shared folder makes the folder form a group"
    );
    assert!(solo.next().1);
    assert!(sibling.next().1);
    let m = said(a1.say("4", "host", "@cc@solo:solo only"));
    assert_eq!(
        m.text, "@solo@lab2x1 only",
        "the qualified collapsed form prints the one handle"
    );
    assert!(solo.next_seq(m.seq).1);
    let (heard, named) = sibling.next_seq(m.seq);
    assert!(!named, "the sibling is not named by {heard:?}");
}

#[test]
fn a_room_is_labelled_by_its_project_folder() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let root = dir.0.join("rano");
    std::fs::create_dir_all(&root).unwrap();
    let key = letibot_room::project_key(&root.display().to_string());
    let a1 = seat(&server, "s-a1", &key, Seat::Session);
    a1.call(Request::Members {
        rows: Vec::new(),
        root: root.display().to_string(),
        subtree: false,
    });
    // The operator is the seat that reads every project's row; a bridge is in its own project's
    // now, and `rooms` tells it which.
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    match op.call(Request::Rooms) {
        Response::Rooms { rows } => {
            let row = rows.iter().find(|r| r.id.starts_with("project/")).unwrap();
            assert_eq!(row.label, "rano");
        }
        other => panic!("{other:?}"),
    }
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

fn tell(s: &Seated, rows: Vec<letibot_room::Member>) {
    s.call(Request::Members {
        rows,
        root: String::new(),
        subtree: false,
    });
}

fn say_to(s: &Seated, id: &str, to: &str, text: &str) -> Response {
    s.call(Request::Say {
        id: id.into(),
        room: String::new(),
        text: text.into(),
        to: Some(to.into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    })
}

/// The one seat a name fits IS the address: a name, and a `host/name`, reach the seat they mean;
/// two seats answering to one name are refused with both, and a name nobody answers to is refused
/// as before. The full seat id keeps working exactly as it did.
#[test]
fn a_name_in_a_to_reaches_the_one_seat_it_fits() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-me", A, Seat::Session);
    let rano = seat(&server, "s-rano", A, Seat::Session);
    tell(
        &me,
        vec![
            titled("s-me", "me", "Me"),
            titled("s-rano", "rano-session", "Rano Session"),
            titled("s-f1", "fuzz-run", "Fuzz Run"),
            titled("s-f2", "", "fuzz run"),
        ],
    );

    // The title as a person writes it, and the handle: one seat answers, so it is the address.
    let m = said(say_to(&me, "1", "Rano Session", "hi"));
    assert_eq!(m.to.as_deref(), Some("rano-session@lab2x1"));
    let (heard, names_you) = rano.next();
    assert!(names_you, "the seat the name fits hears it: {heard:?}");

    let m = said(say_to(&me, "2", "rano-session", "again"));
    assert_eq!(m.to.as_deref(), Some("rano-session@lab2x1"));
    assert!(rano.next().1, "the handle names the same seat");

    // `host/name`: the box half a person remembers, and the name the seat is drawn by.
    let m = said(say_to(&me, "3", "lab2x1/rano-session", "and again"));
    assert_eq!(m.to.as_deref(), Some("rano-session@lab2x1"));
    assert!(rano.next().1, "`host/name` names it too");
    // Another box's half names nothing here: a seat is minted where it lives.
    match refused(say_to(&me, "4", "lab9x9/rano-session", "elsewhere")) {
        Refused::UnknownAddressee { name, .. } => assert_eq!(name, "lab9x9/rano-session"),
        other => panic!("another box's name is nobody here: {other:?}"),
    }

    // The full seat id is unchanged, and it is still the way to say one of two namesakes.
    let m = said(say_to(&me, "5", "lab2x1/s-rano", "by id"));
    assert_eq!(m.to.as_deref(), Some("rano-session@lab2x1"));
    assert!(rano.next().1, "the id resolves to the session");

    // Two members fold to one name: refused as ambiguous, naming both with their handles and ids.
    let why = refused(say_to(&me, "6", "Fuzz Run", "which?"));
    match &why {
        Refused::Ambiguous {
            candidates, shown, ..
        } => {
            assert_eq!(
                candidates,
                &vec!["lab2x1/s-f1".to_string(), "lab2x1/s-f2".to_string()]
            );
            assert_eq!(shown.len(), 2, "{shown:?}");
        }
        other => panic!("two seats answer that name: {other:?}"),
    }
    let sentence = why.to_string();
    for want in [
        "fuzz-run@lab2x1",
        "s-f2@lab2x1",
        "`who` lists the live seats",
    ] {
        assert!(sentence.contains(want), "`{want}` missing: {sentence}");
    }

    // Nobody answers: the closest names, the roster hint and the per-host sentence, as before.
    let why = refused(say_to(&me, "7", "ranno", "typo"));
    match &why {
        Refused::UnknownAddressee { known, .. } => {
            assert_eq!(
                known.first().map(String::as_str),
                Some("rano-session@lab2x1"),
                "{known:?}"
            );
            assert!(known.len() <= 5, "a few, not all: {known:?}");
        }
        other => panic!("{other:?}"),
    }
    let sentence = why.to_string();
    for want in [
        "nobody on this host answers to `ranno`",
        "`who` lists the live seats as name@box",
        "`roster` lists everyone in one room",
    ] {
        assert!(sentence.contains(want), "`{want}` missing: {sentence}");
    }
}

/// Every form the roster prints in `name` reaches the seat it names, as `to` and as an `@`
/// mention; `<box>/<nick>` and `<nick>@<box>` are the same rule.
#[test]
fn a_roster_row_name_reaches_its_seat_as_to_and_as_a_mention() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let b = seat(&server, "s-b", A, Seat::Session);
    tell(
        &a,
        vec![titled("s-a", "alice", "Alice"), titled("s-b", "bob", "Bob")],
    );
    match b.call(Request::Nick {
        id: String::new(),
        nick: "robert".into(),
    }) {
        Response::Nicked { .. } => {}
        other => panic!("a free nick is granted: {other:?}"),
    }
    let rows = match a.call(Request::Roster {
        room: HOST_ROOM.into(),
    }) {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    };
    let row = rows
        .iter()
        .find(|r| r.seat_id == "lab2x1/s-b")
        .expect("b's roster row");
    assert_eq!(
        row.name, "robert@lab2x1",
        "the roster prints the nick's handle"
    );
    for (i, form) in [
        "robert",
        "bob",
        "robert@lab2x1",
        "lab2x1/robert",
        "lab2x1/bob",
    ]
    .iter()
    .enumerate()
    {
        let m = said(say_to(&a, &format!("to{i}"), form, &format!("hello {i}")));
        assert_eq!(
            m.to.as_deref(),
            Some("robert@lab2x1"),
            "`{form}` reaches the seat"
        );
        let (heard, names) = b.next_seq(m.seq);
        assert!(names, "`{form}` wakes the seat: {heard:?}");
    }
    for (i, mention) in [
        "@robert",
        "@bob",
        "@robert@lab2x1",
        "@lab2x1/robert",
        "@lab2x1/bob",
    ]
    .iter()
    .enumerate()
    {
        let m = said(a.say(&format!("m{i}"), "", &format!("{mention} look {i}")));
        let (heard, names) = b.next_seq(m.seq);
        assert!(names, "mention `{mention}` wakes it: {heard:?}");
    }
}

/// A roster row whose id is shaped like another box's seat id is still a `to` in a room,
/// never "nobody answers".
#[test]
fn a_roster_id_shaped_like_another_boxs_seat_is_a_to() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-a", A, Seat::Session);
    let remote = "arangodb1/cc-9cde12d7-41ec-4898-9e21-d116bdb14d95";
    tell(&a, vec![top("s-a", "alice"), top(remote, "")]);
    let rows = match a.call(Request::Roster {
        room: HOST_ROOM.into(),
    }) {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    };
    let want = letibot_room::chat::handle_of(
        &letibot_room::chat::short_id(
            letibot_room::SeatId::parse(remote)
                .expect("a seat id")
                .local(),
        ),
        "lab2x1",
    );
    assert!(
        rows.iter().any(|r| r.id == remote && r.name == want),
        "the roster prints its one handle: {rows:?}"
    );
    let m = said(a.call(Request::Say {
        id: "g1".into(),
        room: HOST_ROOM.into(),
        text: "hello".into(),
        to: Some(remote.into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.room, "dm");
    assert_eq!(m.to.as_deref(), Some(want.as_str()));
}

/// A near-miss name is refused as a seat nobody is called, never as a typo, with the nearest
/// roster name beside it.
#[test]
fn an_unknown_name_says_no_seat_is_called_that_and_lists_the_closest() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let me = seat(&server, "s-me", A, Seat::Session);
    let _rano = seat(&server, "s-rano", A, Seat::Session);
    tell(&me, vec![top("s-me", "me"), top("s-rano", "rano-session")]);
    let why = refused(say_to(&me, "1", "ranno", "hi"));
    match &why {
        Refused::UnknownAddressee { known, .. } => {
            assert!(
                known.iter().any(|k| k == "rano-session@lab2x1"),
                "{known:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    let sentence = why.to_string();
    assert!(!sentence.contains("typo"), "{sentence}");
    assert!(sentence.contains("no seat is called that"), "{sentence}");
    assert!(sentence.contains("rano-session"), "{sentence}");
}

/// A session is ADDRESSED by its id and DRAWN by its handle: the log keeps the id, so a rename
/// changes how old lines read, and a `to` written as the handle reaches the one seat it names.
#[test]
fn a_named_session_is_addressed_by_its_id_and_drawn_by_its_handle() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let named = seat(&server, "s-1", A, Seat::Session);
    let plain = seat(&server, "s-2", A, Seat::Session);
    tell(
        &named,
        vec![top("s-1", "stroppy-conformity"), top("s-2", "")],
    );

    // The handle is a name, and the one seat it fits is where the line goes.
    let m = said(say_to(&plain, "1", "@stroppy-conformity", "hi"));
    assert_eq!(m.to.as_deref(), Some("stroppy-conformity@lab2x1"));
    assert!(named.next().1, "the handle reached the one seat it fits");

    // The id addresses it, and the line reads with the handle.
    let m = said(say_to(&plain, "2", "s-1", "hi @stroppy-conformity"));
    assert_eq!(m.author, "s-2@lab2x1");
    assert_eq!(m.to.as_deref(), Some("stroppy-conformity@lab2x1"));
    let (heard, names_you) = named.next();
    assert!(names_you, "the id resolved to the session: {heard:?}");
    assert_eq!(heard.text, "hi @stroppy-conformity@lab2x1");

    // The named session speaks under its handle.
    said(named.say("3", "", "reply"));
    let (heard, _) = plain.next();
    assert_eq!(heard.author, "stroppy-conformity@lab2x1");

    // The roster names it by handle and keeps the id.
    match plain.call(Request::Roster {
        room: String::new(),
    }) {
        Response::Roster { rows, .. } => {
            let p = rows.iter().find(|p| p.id == "s-1").expect("the member");
            assert_eq!(p.name, "stroppy-conformity@lab2x1");
            let q = rows.iter().find(|p| p.id == "s-2").expect("the other");
            assert_eq!(q.name, "s-2@lab2x1", "unnamed keeps its short id and box");
        }
        other => panic!("{other:?}"),
    }

    // A rename changes how the same lines read, and the old handle stops resolving.
    tell(&named, vec![top("s-1", "renamed"), top("s-2", "")]);
    match plain.call(Request::Read {
        room: String::new(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => {
            assert!(
                h.rows.iter().any(|r| r.author == "renamed@lab2x1"),
                "old lines read with the new name: {:?}",
                h.rows
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        refused(say_to(&plain, "4", "stroppy-conformity", "gone")),
        Refused::UnknownAddressee { .. }
    ));
    // A rename does not change what addresses it: the id.
    said(say_to(&plain, "5", "s-1", "new name"));
}

/// A member as a daemon reports it: a handle (empty when its slug was taken) and the title.
fn titled(session: &str, handle: &str, label: &str) -> letibot_room::Member {
    letibot_room::Member {
        label: label.into(),
        ..top(session, handle)
    }
}

/// `roster` is every member of the room with what `to` takes: two sessions (one titled, one not)
/// and an external, each with its name, kind and connection, and the title where there is one.
#[test]
fn roster_lists_sessions_and_externals_with_handles_kinds_and_titles() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let rano = seat(&server, "s-rano", A, Seat::Session);
    let _plain = seat(&server, "s-plain", A, Seat::Session);
    let _cc = seat(&server, "cc@mac", A, Seat::External);
    tell(
        &rano,
        vec![
            titled("s-rano", "rano", "Rano"),
            titled("s-plain", "", "ws 1a2b"),
            titled("s-away", "away", "Away"),
        ],
    );
    let rows = match rano.call(Request::Roster {
        room: String::new(),
    }) {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    };
    let row = |id: &str| {
        rows.iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("`{id}` is not on the roster: {rows:?}"))
    };
    assert_eq!(
        (
            row("s-rano").name.as_str(),
            row("s-rano").kind,
            row("s-rano").label.as_str()
        ),
        ("rano@lab2x1", Seat::Session, "Rano")
    );
    assert!(row("s-rano").connected);
    assert_eq!(
        row("s-plain").name,
        "s-plain@lab2x1",
        "untitled is named by its short id and box"
    );
    assert_eq!(row("cc@mac").kind, Seat::External);
    assert!(row("cc@mac").connected);
    assert!(
        !row("s-away").connected,
        "an offline member is listed and marked"
    );
}

/// The same handle in two projects is one name for two seats, so it addresses neither: the room
/// refuses it with both ids, whichever project the sender is in.
#[test]
fn a_handle_in_two_projects_is_ambiguous_and_addressed_by_id() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let op = seat(&server, "cc@app", "", Seat::External);
    tell(&a1, vec![top("s-a1", "same")]);
    tell(&b1, vec![top("s-b1", "same")]);

    let wanted = vec!["lab2x1/s-a1".to_string(), "lab2x1/s-b1".to_string()];
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    match refused(say_to(&a2, "1", "same", "own project?")) {
        Refused::Ambiguous { candidates, .. } => assert_eq!(candidates, wanted),
        other => panic!("{other:?}"),
    }
    match refused(say_to(&op, "2", "same", "which")) {
        Refused::Ambiguous { candidates, .. } => assert_eq!(candidates, wanted),
        other => panic!("{other:?}"),
    }
    b1.silent();
    // By id, each of them is reached, and only the one named hears it.
    said(say_to(&a2, "3", "s-a1", "own project, by id"));
    let (_, names_you) = a1.next();
    assert!(names_you, "the id names it");
    b1.silent();
}

/// A session invited into another project's room hears it, speaks in it and reads it, keeps the
/// invitation across a restart, and hears nothing after it leaves. Its own room stays its own.
#[test]
fn a_session_invited_into_another_projects_room_hears_it_until_it_leaves() {
    let dir = Scratch::new();
    let room_a = letibot_room::chat::project_room(A);
    let first = stored(&dir);
    let a1 = seat(&first, "s-a1", A, Seat::Session);
    let b1 = seat(&first, "s-b1", B, Seat::Session);

    // Not a member: refused, and not told.
    assert!(matches!(
        b1.say("x", &room_a, "let me in"),
        Response::Refused { .. }
    ));
    said(a1.say("m0", "", "before the invite"));
    b1.silent();

    // A member invites; the guest is in the roster and its room list.
    match a1.call(Request::Invite {
        room: room_a.clone(),
        session: "s-b1".into(),
    }) {
        Response::Roster { rows, .. } => {
            assert!(
                rows.iter().any(|r| r.id == "s-b1" && r.label == "guest"),
                "{rows:?}"
            )
        }
        other => panic!("{other:?}"),
    }
    assert!(b1.rooms().contains(&room_a), "{:?}", b1.rooms());
    let m = said(a1.say("m1", "", "welcome"));
    assert_eq!(b1.next_seq(m.seq).0.text, "welcome");
    let back = said(b1.say("m2", &room_a, "glad to be here"));
    assert_eq!(a1.next_seq(back.seq).0.text, "glad to be here");

    // A guest invites nobody into a room it is only a guest of.
    let c1 = seat(&first, "s-c1", B, Seat::Session);
    assert!(matches!(
        b1.call(Request::Invite {
            room: room_a.clone(),
            session: "s-c1".into(),
        }),
        Response::Refused { .. }
    ));
    drop(c1);

    // The invitation is kept across a restart.
    drop(a1);
    drop(b1);
    first.stop();
    wait_socket_gone(&dir.0.join("room.sock"));
    let second = stored(&dir);
    let a1 = seat(&second, "s-a1", A, Seat::Session);
    let b1 = seat(&second, "s-b1", B, Seat::Session);
    let _ = drained(&b1);
    let m = said(a1.say("m3", "", "still here?"));
    assert_eq!(b1.next_seq(m.seq).0.text, "still here?");

    // It leaves, and is told nothing more.
    assert!(matches!(
        b1.call(Request::Leave {
            room: room_a.clone(),
            session: None,
        }),
        Response::Roster { .. }
    ));
    said(a1.say("m4", "", "gone"));
    b1.silent();
    second.stop();
}

/// A project's review queue reads `gatekeeper@<project>`, the way a bridge reads `cc@<folder>`, and
/// that name and a bare `gatekeeper` both reach it.
#[test]
fn a_review_queue_reads_and_answers_as_gatekeeper_at_its_project() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let root = dir.0.join("arangodb");
    std::fs::create_dir_all(&root).unwrap();
    let key = letibot_room::project_key(&root.display().to_string());
    let gk_id = format!("s-gatekeeper-{key}");
    let gk = seat(&server, &gk_id, &key, Seat::Session);
    gk.call(Request::Members {
        rows: Vec::new(),
        root: root.display().to_string(),
        subtree: false,
    });
    let a1 = seat(&server, "s-a1", &key, Seat::Session);

    let m = said(gk.say("g1", "", "queue is green"));
    let (heard, _) = a1.next_seq(m.seq);
    assert_eq!(heard.author, "gatekeeper-arangodb@lab2x1", "{heard:?}");

    for (i, to) in ["gatekeeper@arangodb", "gatekeeper"].iter().enumerate() {
        let m = said(say_to(
            &a1,
            &format!("t{i}"),
            to,
            &format!("review row {i}"),
        ));
        let (heard, names_you) = gk.next_seq(m.seq);
        assert!(names_you, "`{to}` did not reach the queue: {heard:?}");
    }
    match a1.call(Request::Roster {
        room: String::new(),
    }) {
        Response::Roster { rows, .. } => assert!(
            rows.iter()
                .any(|r| r.id == gk_id && r.name == "gatekeeper-arangodb@lab2x1"),
            "{rows:?}"
        ),
        other => panic!("{other:?}"),
    }
}

/// A `to` is a private message: it goes to the dm between the two, no room holds a copy, and a
/// bystander of either project never sees it.
#[test]
fn a_to_is_a_private_message_and_no_room_holds_a_copy() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);

    // Named `to` in the host room: the room is not written to and the bystanders hear nothing.
    let m = said(a1.call(Request::Say {
        id: "1".into(),
        room: HOST_ROOM.into(),
        text: "just us".into(),
        to: Some("s-a2".into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.room, "dm", "a `to` say is a dm, not a host line");
    assert_eq!(m.to.as_deref(), Some("s-a2@lab2x1"));
    let (heard, names) = a2.next_seq(m.seq);
    assert!(names, "the addressee is named: {heard:?}");
    assert_eq!(heard.text, "just us");
    b1.silent();
    op.silent();
    assert!(
        match op.call(Request::Read {
            room: HOST_ROOM.into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        }) {
            Response::History(h) => h.rows.iter().all(|r| r.text != "just us"),
            other => panic!("{other:?}"),
        },
        "nothing of a dm is written in host"
    );

    // A room the sender cannot see is no obstacle to a private message: nothing is written there.
    let m = said(a1.call(Request::Say {
        id: "2".into(),
        room: project_room(B),
        text: "over to your project".into(),
        to: Some("s-b1".into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.room, "dm");
    assert_eq!(b1.next_seq(m.seq).0.text, "over to your project");

    // The operator is one of the two of a dm to them.
    let m = said(a1.call(Request::Say {
        id: "3".into(),
        room: String::new(),
        text: "a question for you".into(),
        to: Some(OPERATOR.into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.room, "dm");
    assert_eq!(op.next_seq(m.seq).0.text, "a question for you");
    // And a connection that is neither author nor addressee reads neither dm.
    let a3 = seat(&server, "s-a3", A, Seat::Session);
    match a3.call(Request::Read {
        room: "dm".into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert!(h.rows.is_empty(), "{:?}", h.rows),
        other => panic!("{other:?}"),
    }
    // And b1 reads the one dm it is the addressee of, and no other.
    match b1.call(Request::Read {
        room: "dm".into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(
            h.rows.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            vec!["over to your project"]
        ),
        other => panic!("{other:?}"),
    }

    // A `to` that names the sender is refused, as a dm to yourself is.
    assert!(matches!(
        refused(say_to(&a1, "4", "s-a1", "note to self")),
        Refused::UnknownAddressee { .. }
    ));
}

/// An `@` of somebody who cannot see the room invites them: the message stays where it was said,
/// the mention arrives there with its thread, and the roster says how they got in.
#[test]
fn an_at_of_an_outsider_invites_them_into_the_room() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let room_a = project_room(A);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);

    let root = said(a1.say("1", "", "the parser question"));
    assert_eq!(root.room, room_a);
    b1.silent();
    assert!(!b1.rooms().contains(&room_a), "not in it yet");

    // A reply naming an outsider: it stays where the root was said, and the outsider is brought in.
    let m = said(a1.call(Request::Say {
        id: "2".into(),
        room: String::new(),
        text: "@s-b1 have a look".into(),
        to: None,
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(m.room, room_a, "a mention does not move the message");
    assert_eq!(m.to, None, "nothing about a mention is private");
    let (heard, names) = b1.next_seq(m.seq);
    assert!(names, "the mention names the outsider: {heard:?}");
    assert_eq!(heard.thread, Some(root.seq), "it arrives with its thread");
    assert!(b1.rooms().contains(&room_a), "invited: {:?}", b1.rooms());
    match a1.call(Request::Roster {
        room: room_a.clone(),
    }) {
        Response::Roster { rows, .. } => assert!(
            rows.iter().any(|r| r.id == "s-b1" && r.label == "guest"),
            "the invitation is in the roster: {rows:?}"
        ),
        other => panic!("{other:?}"),
    }
    // And the thread reads whole for the one who was brought in.
    match b1.call(Request::Read {
        room: room_a.clone(),
        since: 0,
        last: None,
        thread: Some(root.seq),
        before: None,
    }) {
        Response::History(h) => assert_eq!(
            h.rows.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![root.seq, m.seq]
        ),
        other => panic!("{other:?}"),
    }
}

/// A reply stays in its root's room whatever room the frame names, and a `to` beside it is refused
/// rather than turned into a private message that leaves the thread.
#[test]
fn a_reply_stays_in_its_roots_room() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let room_a = project_room(A);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);

    let root = said(a1.say("1", "", "the parser question"));
    let reply = said(a2.call(Request::Say {
        id: "2".into(),
        room: HOST_ROOM.into(),
        text: "answered there".into(),
        to: None,
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(reply.room, room_a, "the root's room, not the one named");
    assert!(a1.next_seq(reply.seq).1, "a reply names its root's author");

    // `to` beside a public thread is a private answer: a dm that names the thread it answers.
    let private = said(a2.call(Request::Say {
        id: "3".into(),
        room: String::new(),
        text: "privately".into(),
        to: Some("s-a1".into()),
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(private.room, "dm");
    assert_eq!(private.to.as_deref(), Some("s-a1@lab2x1"));
    assert_eq!(
        private.thread, None,
        "a dm does not hang from a public root"
    );
    assert_eq!(
        private.text,
        format!("re #{} in {room_a}: privately", root.seq)
    );
    // A thread nobody can read is refused, not silently said somewhere else.
    assert!(matches!(
        refused(a2.call(Request::Say {
            id: "4".into(),
            room: String::new(),
            text: "to nobody".into(),
            to: None,
            thread: Some(9_999),
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        })),
        Refused::UnknownThread { thread: 9_999 }
    ));

    // A dm thread stays a dm: the reply is private and only the other party reads it.
    let dm = said(a1.call(Request::Dm {
        id: "5".into(),
        to: "s-a2".into(),
        text: "one thing".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let back = said(a2.call(Request::Say {
        id: "6".into(),
        room: String::new(),
        text: "and another".into(),
        to: None,
        thread: Some(dm.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    assert_eq!(back.room, "dm");
    assert_eq!(back.to.as_deref(), Some("s-a1@lab2x1"));
    assert_eq!(a1.next_seq(back.seq).0.text, "and another");
    // The same from `dm`: a private answer to a public root names it and stays private.
    let via_dm = said(a2.call(Request::Dm {
        id: "7".into(),
        to: "s-a1".into(),
        text: "privately, from the dm".into(),
        thread: Some(root.seq),
        attachments: Vec::new(),
    }));
    assert_eq!(via_dm.room, "dm");
    assert_eq!(via_dm.thread, None);
    assert!(
        via_dm.text.starts_with(&format!("re #{} in ", root.seq)),
        "{}",
        via_dm.text
    );
}

/// A gatekeeper sits in its project's room and not in the host room: the queue is one of
/// serenedb's members, a `to` to it is a private message, and nothing of it is written in host.
#[test]
fn a_gatekeeper_sits_in_its_project_room_and_not_in_host() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let root = dir.0.join("serenedb");
    std::fs::create_dir_all(&root).unwrap();
    let key = letibot_room::project_key(&root.display().to_string());
    let gk_id = format!("s-gatekeeper-{key}");
    let gk = seat(&server, &gk_id, &key, Seat::Session);
    gk.call(Request::Members {
        rows: Vec::new(),
        root: root.display().to_string(),
        subtree: false,
    });
    let a1 = seat(&server, "s-a1", &key, Seat::Session);

    let roster = |room: &str| match a1.call(Request::Roster {
        room: room.to_string(),
    }) {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    };
    let host = roster(HOST_ROOM);
    assert!(
        !host.iter().any(|r| r.id == gk_id),
        "the host room holds the queue: {host:?}"
    );
    let project = roster("");
    assert!(
        project
            .iter()
            .any(|r| r.id == gk_id && r.name == "gatekeeper-serenedb@lab2x1"),
        "its own room does not: {project:?}"
    );

    // A `to` to the queue is a private message, and no host line carries it.
    let m = said(say_to(&a1, "1", "gatekeeper@serenedb", "review mine"));
    assert_eq!(m.room, "dm");
    assert_eq!(m.to.as_deref(), Some("gatekeeper-serenedb@lab2x1"));
    assert!(gk.next_seq(m.seq).1, "the queue is named");
    match a1.call(Request::Read {
        room: HOST_ROOM.into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert!(h.rows.is_empty(), "{:?}", h.rows),
        other => panic!("{other:?}"),
    }
}

/// A store written by the old build - a `to` inside a room, before `to` was a dm - replays: the
/// lines read back as they were written, the count carries on, and an old invitation still holds.
#[test]
fn an_old_chat_store_replays() {
    let dir = Scratch::new();
    let room_a = project_room(A);
    let path = dir.0.join("room.chat");
    let old = [
        serde_json::json!({"msg": {"request": "1", "message": {
            "seq": 1, "ts": 1, "room": HOST_ROOM, "author": "s-old", "kind": "session",
            "to": "s-a1", "thread": null, "refs": [], "text": "for you, in the room"}}}),
        serde_json::json!({"msg": {"request": "2", "message": {
            "seq": 2, "ts": 2, "room": room_a, "author": "s-a1", "kind": "session",
            "to": null, "thread": null, "refs": [], "text": "said in the project"}}}),
        serde_json::json!({"guest": {"room": room_a, "name": "s-b1", "on": true}}),
        serde_json::json!({"seen": {"name": "s-a1", "seq": 2}}),
    ]
    .iter()
    .map(|r| r.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    std::fs::write(&path, format!("{old}\n")).expect("a store to replay");

    let server = coordinator(&dir);
    server.with_chat_store(&path);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let _ = drained(&a1);
    let _ = drained(&b1);

    match a1.call(Request::Read {
        room: HOST_ROOM.into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => {
            assert_eq!(h.rows.len(), 1, "{:?}", h.rows);
            assert_eq!(h.rows[0].seq, 1);
            assert_eq!(h.rows[0].text, "for you, in the room");
            assert_eq!(
                h.rows[0].to.as_deref(),
                Some("s-a1@lab2x1"),
                "an old in-room `to` reads as its seat's one handle"
            );
        }
        other => panic!("{other:?}"),
    }
    let m = said(a1.say("n1", "", "after the restart"));
    assert_eq!(m.seq, 3, "the count carries on from the store");
    assert!(
        b1.rooms().contains(&room_a),
        "the store's invitation still holds: {:?}",
        b1.rooms()
    );
}

/// Old `queue` transition lines in a room's history are not counted or shown in a join digest,
/// and stay readable in the log.
#[test]
fn a_join_digest_skips_queue_transition_lines() {
    let dir = Scratch::new();
    let first = stored(&dir);
    let away = seat(&first, "s-away", A, Seat::Session);
    let talker = seat(&first, "s-talker", A, Seat::Session);
    let heard = said(talker.say("a", "", "while connected"));
    let _ = away.call(Request::Ack { seq: heard.seq });
    drop(away);
    wait_until("the connection to close", || first.connections() == 1);
    for i in 0..3 {
        said(talker.call(Request::Notify {
            id: format!("q{i}"),
            room: HOST_ROOM.into(),
            source: "queue".into(),
            text: format!("lease queue: /repo{i} -> h/1/2 (took the free lease)"),
            refs: Vec::new(),
        }));
    }
    first.stop();
    drop(talker);
    wait_socket_gone(&dir.0.join("room.sock"));

    let second = stored(&dir);
    let back = seat(&second, "s-away", A, Seat::Session);
    let got = drained(&back);
    assert!(got.is_empty(), "only queue lines since the mark: {got:?}");
    let op = seat(&second, OPERATOR, "", Seat::Operator);
    match op.call(Request::Read {
        room: HOST_ROOM.into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => {
            assert_eq!(h.rows.iter().filter(|m| m.author == "queue").count(), 3)
        }
        other => panic!("{other:?}"),
    }
    second.stop();
}

/// A post that only says "not for me" or acks is refused with the line that says to end the turn,
/// in a room and in a dm; the operator is exempt, and a longer post that says more goes through.
#[test]
fn a_null_post_is_refused_and_the_operator_is_exempt() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-peer", A, Seat::Session);
    let _other = seat(&server, "s-other", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    for (i, text) in [
        "Not for me.",
        "noted, thanks!",
        "+1",
        "@s-other no action needed",
        "will do",
        "On it",
        "@s-other will look",
    ]
    .iter()
    .enumerate()
    {
        let why = refused(peer.say(&format!("n{i}"), "", text));
        assert_eq!(why, Refused::NullPost, "{text}");
        assert!(why.to_string().contains("end the turn"), "{why}");
    }
    let dm = refused(peer.call(Request::Dm {
        id: "dm".into(),
        to: "s-other".into(),
        text: "not mine".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    assert_eq!(dm, Refused::NullPost);
    server.flush_signals();
    assert_eq!(
        server.scorecard().counts.get("ack_refused"),
        Some(&8),
        "seven says and one dm, all acks"
    );
    said(peer.say("long", "", "not for me, but the port is 5433 on lab2x1"));
    said(op.say("op", HOST_ROOM, "noted"));
}

/// A `say` may carry what backs its claim about the world: the room keeps it on the message and
/// hands it back with every read. A ref kind the room does not know is refused as a whole.
#[test]
fn a_say_may_carry_the_evidence_for_what_it_claims() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let said_now = said(a1.call(Request::Say {
        id: "e1".into(),
        room: HOST_ROOM.into(),
        text: "landed: the gate is green".into(),
        to: None,
        thread: None,
        refs: vec![letibot_room::Ref {
            kind: letibot_room::EVIDENCE.into(),
            id: "m-7".into(),
        }],
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Announce,
    }));
    assert_eq!(said_now.evidence(), Some("m-7"));
    assert_eq!(said_now.unbacked(), None);
    match a1.call(Request::Read {
        room: HOST_ROOM.into(),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(h.rows[0].evidence(), Some("m-7")),
        other => panic!("{other:?}"),
    }
    let bad = refused(a1.call(Request::Say {
        id: "e2".into(),
        room: HOST_ROOM.into(),
        text: "landed".into(),
        to: None,
        thread: None,
        refs: vec![letibot_room::Ref {
            kind: "vibes".into(),
            id: "m-7".into(),
        }],
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Announce,
    }));
    assert_eq!(bad, Refused::BadRef);
    assert!(bad.to_string().contains("evidence"), "{bad}");
}

/// The same words with a `#seq`, a sha, a todo id, a path or a URL in them are a message: the ref
/// is what the reader follows, so the ack rule does not apply.
#[test]
fn an_ack_carrying_a_ref_is_not_refused() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-peer", A, Seat::Session);
    for (i, text) in [
        "on it #14",
        "will do 3fa2d1e",
        "will look at docs/room.md",
        "on it s-peer/write the doc",
        "will do — https://example.test/plan",
    ]
    .iter()
    .enumerate()
    {
        let m = said(peer.say(&format!("r{i}"), "", text));
        assert_eq!(m.text, *text);
    }
}

/// The host room carries announcements and mentions: a session's line that names nobody is refused
/// there and said instead in its project room; the operator and an announcement are exempt.
#[test]
fn the_host_room_refuses_a_line_that_names_nobody() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-peer", A, Seat::Session);
    let other = seat(&server, "s-other", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let why = refused(peer.say("1", HOST_ROOM, "the build is green"));
    assert_eq!(why, Refused::HostRoomUnaddressed { owner: None });
    assert!(why.to_string().contains("@name"), "{why}");
    server.flush_signals();
    assert_eq!(server.scorecard().counts.get("host_room_refused"), Some(&1));
    // A mention is how a line names somebody, an announcement is how it names everybody, and the
    // operator's own broadcast is the room's original traffic.
    said(peer.say("2", HOST_ROOM, "@s-other the build is green"));
    let announced = peer.call(Request::Say {
        id: "3".into(),
        room: HOST_ROOM.into(),
        text: "the box restarts at six".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Announce,
    });
    said(announced);
    said(op.say("4", HOST_ROOM, "the box restarts at six"));
    // An announcement is one line, and a longer one is refused rather than filed.
    let multi = peer.call(Request::Say {
        id: "5".into(),
        room: HOST_ROOM.into(),
        text: "one line\nand another".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Announce,
    });
    assert_eq!(refused(multi), Refused::AnnounceNotOneLine);
    // A project room takes the same line, and counts that it points at nothing.
    said(other.say("6", "", "the build is green"));
    server.flush_signals();
    let card = server.scorecard();
    assert_eq!(
        card.counts.get("project_post_without_ref"),
        Some(&1),
        "{card:?}"
    );
    // A line that points at something is what the project room is for.
    said(other.say("7", "", "the build is green, see #2"));
    server.flush_signals();
    assert_eq!(
        server.scorecard().counts.get("project_post_without_ref"),
        Some(&1),
        "a ref is not counted"
    );
}

/// A post over the room's record bound is filed as a record: the room carries its first line and
/// a ref, one read answers the whole, and the read is what the room counts.
#[test]
fn a_long_post_becomes_a_record_one_read_answers_whole() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-peer", A, Seat::Session);
    let reader = seat(&server, "s-reader", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let whole = format!("the build is red at step three\n{}", "detail. ".repeat(400))
        .trim_end()
        .to_string();
    assert!(whole.len() > letibot_room::chat::RECORD_INLINE);
    let m = said(peer.say("1", "", &whole));
    assert_eq!(
        m.text,
        format!(
            "the build is red at step three … [record #{}, {} bytes: room read #{}]",
            m.seq,
            whole.len(),
            m.seq
        )
    );
    // A model's push carries the first line and the ref, never the whole: that is the point.
    let (heard, _) = reader.next();
    assert_eq!(heard.text, m.text);
    // The read of that seq is the door the ref names, and it answers the whole text.
    match op.call(Request::Read {
        room: project_room(A),
        since: m.seq - 1,
        last: Some(1),
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(h.rows[0].text, whole),
        other => panic!("{other:?}"),
    }
    // A person's long line is not filed for them: the operator's post is carried whole.
    let theirs = said(op.say("2", "", &whole));
    assert_eq!(theirs.text, whole);
    server.flush_signals();
    let card = server.scorecard();
    assert_eq!(
        card.counts.get("record_open"),
        Some(&1),
        "one read opened one record: {card:?}"
    );
    assert_eq!(card.counts.get("record_made"), Some(&1), "{card:?}");
}

/// #8125: a person's seat is PUSHED a record whole. The pointer is for a model's wake, where a long
/// body costs tokens; the operator's - a chat's live stream, the TUI's room pane - drew it until the
/// view reloaded from history. The operator is an end of this dm, so it reads back the same text.
#[test]
fn a_record_is_pushed_whole_to_the_operator() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-peer", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let first = "It is. The stills come from the run's own frames.";
    let whole = format!("{first} {}", "x".repeat(618 - first.len() - 1));
    assert_eq!(whole.len(), 618, "the operator's own byte count");
    let filed = said(peer.call(Request::Dm {
        id: "d1".into(),
        to: OPERATOR.into(),
        text: whole.clone(),
        thread: None,
        attachments: Vec::new(),
    }));
    assert_eq!(
        filed.text,
        letibot_room::chat::record_line(filed.seq, &whole),
        "what the room keeps in its ring is still the pointer"
    );
    let (pushed, named) = op.next_seq(filed.seq);
    assert_eq!(pushed.seq, filed.seq);
    assert!(named, "a dm names its reader");
    assert_eq!(pushed.text, whole, "the person's push is the message");
    // And it is what a reload reads: the same text, with no pointer anywhere.
    match op.call(Request::Read {
        room: "dm".into(),
        since: filed.seq - 1,
        last: Some(1),
        thread: None,
        before: None,
    }) {
        Response::History(h) => assert_eq!(h.rows[0].text, pushed.text),
        other => panic!("{other:?}"),
    }
}

/// A post that repeats one of the last twenty messages of its room or thread is refused, naming the
/// message it repeats. The operator is exempt and a post that says something new goes through.
#[test]
fn a_repeat_of_a_recent_post_is_refused_and_names_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let line = "the gate is red on lab2x1 at step three";
    let first = said(a1.say("1", "", line));
    let why = refused(a2.say("2", "", "The gate is red on lab2x1, at step three!"));
    assert_eq!(why, Refused::EchoPost { seq: first.seq });
    assert!(
        why.to_string().contains(&format!("#{}", first.seq)),
        "{why}"
    );
    // The thread's own window: the same words again as a reply to the message it repeats.
    let thread = Request::Say {
        id: "3".into(),
        room: String::new(),
        text: line.into(),
        to: None,
        thread: Some(first.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    };
    assert_eq!(
        refused(a2.call(thread)),
        Refused::EchoPost { seq: first.seq }
    );
    server.flush_signals();
    assert_eq!(
        server.scorecard().counts.get("echo_refused"),
        Some(&2),
        "the room's window and the thread's"
    );
    // New words are a message, and the operator may say a thing twice.
    said(a2.say(
        "4",
        "",
        "the gate is red on lab2x1 at step three, and I have the log",
    ));
    said(op.say("5", "", "noted"));
    said(op.say("6", "", "noted"));
}

/// A dm's window is the two people's: another pair saying the same words in their own dm is not
/// this pair repeating itself.
#[test]
fn a_dms_window_is_the_two_peoples_and_not_the_channels() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let (a1, _a2, b1, _b2) = (
        seat(&server, "s-a1", A, Seat::Session),
        seat(&server, "s-a2", A, Seat::Session),
        seat(&server, "s-b1", B, Seat::Session),
        seat(&server, "s-b2", B, Seat::Session),
    );
    let dm = |from: &Seated, id: &str, to: &str, text: &str| {
        from.call(Request::Dm {
            id: id.into(),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        })
    };
    said(dm(&a1, "1", "s-a2", "the port is 5433 on lab2x1"));
    // The same words to the same person are a repeat.
    assert!(matches!(
        dm(&a1, "2", "s-a2", "the port is 5433 on lab2x1"),
        Response::Refused {
            why: Refused::EchoPost { .. },
            ..
        }
    ));
    // Another pair's dm with the same words is not.
    said(dm(&b1, "3", "s-b2", "the port is 5433 on lab2x1"));
}

/// A search is a READ of the log, not of the window: a hit the ring dropped long ago comes back,
/// and another project's room is refused exactly as `read` refuses it.
#[test]
fn a_search_reads_the_log_past_the_ring_and_only_the_rooms_the_seat_may_see() {
    let dir = Scratch::new();
    let server = stored(&dir);
    server.with_budget(RING as u32 + 20);
    let a = seat(&server, "s-a1", A, Seat::Session);
    let first = said(a.say("r0", "", "the first line, and the needle is in it"));
    // Past the ring, so the only place the first line still is, is the log.
    for i in 1..=(RING + 10) {
        said(a.say(&format!("r{i}"), "", &format!("message {i}")));
    }
    match a.call(Request::Search {
        room: String::new(),
        text: "needle".into(),
        last: None,
    }) {
        Response::History(h) => {
            assert_eq!(h.rows.len(), 1, "{:?}", h.rows);
            assert_eq!(h.rows[0].seq, first.seq);
            assert_eq!(h.room, project_room(A));
        }
        other => panic!("{other:?}"),
    }
    let b = seat(&server, "s-b1", B, Seat::Session);
    assert!(matches!(
        b.call(Request::Search {
            room: project_room(A),
            text: "needle".into(),
            last: None,
        }),
        Response::Refused {
            why: Refused::NotYourRoom { .. },
            ..
        }
    ));
    server.stop();
}

/// What this box keeps for a box that is away is room state, not a field of a coordinator: a
/// restart still owes the same lines, and what crossed the link is not owed again.
#[test]
fn the_lines_kept_for_an_away_box_outlive_a_restart() {
    use letibot_room::chat::{Chat, MAX_HELD};
    let dir = Scratch::new();
    let path = dir.0.join("room.chat");
    let mut chat = Chat::open(&path);
    let mut seqs = Vec::new();
    for n in 0..2 {
        let line = chat
            .append(
                1,
                &format!("r-{n}"),
                HOST_ROOM,
                "s-a1",
                Seat::Session,
                Some("lab2/s-b1".to_string()),
                None,
                Vec::new(),
                Vec::new(),
                &format!("line {n}"),
            )
            .expect("a line");
        seqs.push(line.seq);
        chat.hold_for("lab2", line, MAX_HELD);
    }
    assert_eq!(chat.held(), vec![("lab2".to_string(), 2)]);
    drop(chat);

    let mut again = Chat::open(&path);
    assert_eq!(
        again.held(),
        vec![("lab2".to_string(), 2)],
        "the queue is the store's, not a field a new process starts empty"
    );
    let kept: Vec<u64> = again.held_for("lab2").iter().map(|m| m.seq).collect();
    assert_eq!(kept, seqs, "in the order they were said");

    // What crossed is not owed again: the mark is the seq the sending reached.
    again.shipped_to("lab2", seqs[0]);
    drop(again);
    let last = Chat::open(&path);
    assert_eq!(
        last.held(),
        vec![("lab2".to_string(), 1)],
        "the rest is still owed"
    );
    assert_eq!(last.held_for("lab2")[0].seq, seqs[1]);
}

/// One seat of `lab2`, on branch `s-<branch>`: what a box announces and a dm is addressed to.
fn a_peer_seat(branch: &str) -> letibot_room::peer::SeatProfile {
    let identity = letibot_room::peer::RepoIdentity::of(
        "/w/letibot",
        "git@github.com:deadtrickster/letibot.git",
    );
    let mut seat = letibot_room::peer::SeatProfile::new(
        format!("lab2/s-{branch}"),
        &identity,
        "main",
        "provider fixes",
    );
    seat.label = "letibot".to_string();
    seat
}

/// What a box announced is room state, not a field of a coordinator: a restart still knows the
/// seats, a later announcement REPLACES the list, and a box away longer than the bound is nobody.
#[test]
fn the_seats_a_peer_announced_outlive_a_restart_and_are_bounded() {
    use letibot_room::chat::{Chat, PEER_SEAT_KEEP_MS};
    let dir = Scratch::new();
    let path = dir.0.join("room.chat");
    let mut chat = Chat::open(&path);
    let (one, two) = (a_peer_seat("b1"), a_peer_seat("b2"));
    chat.peer_announced("lab2", &[one.clone(), two.clone()], 1_000);
    assert!(chat.remembers_seat("lab2/s-b1", 1_000));
    assert!(!chat.remembers_seat("lab3/s-b1", 1_000), "never announced");
    drop(chat);

    // A restart reads them back, with the time the box said them.
    let mut again = Chat::open(&path);
    assert_eq!(
        again.peer_seats("lab2").map(|k| (k.seats.len(), k.at)),
        Some((2, 1_000)),
        "the announcement is the store's, not a field a new process starts empty"
    );
    assert!(again.remembers_seat("lab2/s-b2", 1_000));

    // The next announcement is the whole truth: a seat the box no longer names is nobody.
    again.peer_announced("lab2", std::slice::from_ref(&one), 2_000);
    assert!(again.remembers_seat("lab2/s-b1", 2_000));
    assert!(
        !again.remembers_seat("lab2/s-b2", 2_000),
        "dropped by the box"
    );
    drop(again);
    let after_drop = Chat::open(&path);
    assert!(
        !after_drop.remembers_seat("lab2/s-b2", 2_000),
        "and stays gone"
    );

    // The bound: a box not heard from within the keep time is forgotten, not held for ever.
    assert!(after_drop.remembers_seat("lab2/s-b1", 2_000 + PEER_SEAT_KEEP_MS));
    assert!(!after_drop.remembers_seat("lab2/s-b1", 2_001 + PEER_SEAT_KEEP_MS));
    let mut stale = after_drop;
    assert_eq!(
        stale.forget_stale_peers(2_001 + PEER_SEAT_KEEP_MS),
        vec!["lab2".to_string()]
    );
    assert!(
        stale.peer_seats("lab2").is_none(),
        "forgotten, not just aged"
    );
}

/// The note a `Said` carries and who it woke: what the room tells the sender about a line it did
/// not refuse.
fn said_note(r: Response) -> (String, Vec<String>) {
    match r {
        Response::Said { note, woke, .. } => (note, woke),
        other => panic!("expected the line to be said: {other:?}"),
    }
}

fn owner(host: &str, owner: &str, owns: &str) -> letibot_room::wire::BoxOwner {
    letibot_room::wire::BoxOwner {
        host: host.into(),
        owner: owner.into(),
        owns: owns.into(),
    }
}

/// The `who` answer carries who owns each box its rows are on: a seat asking whose GPUs these are
/// reads it beside the box, instead of concluding from a roster of strangers that nobody owns them.
#[test]
fn who_names_the_owner_of_each_box_it_shows() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let here = seat(&server, "s-here", A, Seat::Session);
    server.with_box_owners([
        owner("lab2x1", "letibot@lab2x1", "GPUs + serving units"),
        // A box no row is on: not answered, because the clause would be about nobody.
        owner("xmg9", "s-there@xmg9", ""),
    ]);
    let boxes = match here.call(Request::Who { all: false }) {
        Response::Who { boxes, .. } => boxes,
        other => panic!("who: {other:?}"),
    };
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].host, "lab2x1");
    assert_eq!(
        boxes[0].clause(),
        "GPUs + serving units owned by `letibot@lab2x1`"
    );
    // A box declared twice keeps the first row: the coordinator hands in this box's `[local]` line
    // before the `[host.X]` tables, and the box's own word about itself wins.
    server.with_box_owners([
        owner("lab2x1", "letibot@lab2x1", "GPUs"),
        owner("lab2x1", "somebody@elsewhere", "everything"),
    ]);
    assert_eq!(
        server.box_owner("lab2x1").expect("an owner").owns,
        "GPUs",
        "the first row for a box is the one kept"
    );
}

/// The host-room refusal is where a seat most often asks about the machine, and the seat that owns
/// the machine is usually on another box: the refusal that names it turns a dead end into a dm.
#[test]
fn the_host_room_refusal_names_the_seat_that_owns_the_box() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let peer = seat(&server, "s-asker", A, Seat::Session);
    server.with_box_owners([owner("lab2x1", "letibot@lab2x1", "GPUs + serving units")]);
    let why = refused(peer.say("1", HOST_ROOM, "who owns the GPUs on this box?"));
    assert_eq!(
        why,
        Refused::HostRoomUnaddressed {
            owner: Some(owner("lab2x1", "letibot@lab2x1", "GPUs + serving units")),
        }
    );
    let said = why.to_string();
    assert!(said.contains("@name"), "the rule is still said: {said}");
    assert!(
        said.contains("GPUs + serving units owned by `letibot@lab2x1`"),
        "{said}"
    );
    assert!(said.contains("dm `letibot@lab2x1`"), "{said}");
}

/// A line that woke nobody is not a plain success. The note says the two things the poster cannot
/// tell from `woke: nobody` - whether anybody will read the line at all, and whom to reach now.
#[test]
fn a_line_that_woke_nobody_names_whom_to_reach() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let solo = seat(&server, "s-solo", A, Seat::Session);
    server.with_box_owners([owner("lab2x1", "letibot@lab2x1", "GPUs + serving units")]);
    let (note, woke) = said_note(solo.say("1", "", "the run is finished and the tree is clean"));
    assert!(woke.is_empty(), "{woke:?}");
    assert!(note.contains("no live seat reads"), "{note}");
    assert!(
        note.contains("dm them — lab2x1: GPUs + serving units owned by `letibot@lab2x1`"),
        "{note}"
    );
    assert!(!note.contains("fleet"), "{note}");
}

/// With no owner declared the note does not invent one: it says to ask the operator.
#[test]
fn a_line_that_woke_nobody_without_an_owner_asks_the_operator() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let solo = seat(&server, "s-lone", A, Seat::Session);
    let (note, woke) = said_note(solo.say("1", "", "the tree is rebased on the tip"));
    assert!(woke.is_empty(), "{woke:?}");
    assert!(note.contains("no live seat reads"), "{note}");
    assert!(note.contains("ask the operator"), "{note}");
    assert!(!note.contains("owned by"), "{note}");
    assert!(!note.contains("fleet"), "{note}");
}

/// A note said in a room of live seats is a different truth: the line will be read, at the next
/// turn, and nobody was woken to answer it.
#[test]
fn a_note_said_where_seats_are_live_says_it_is_a_note() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a = seat(&server, "s-note-a", A, Seat::Session);
    let b = seat(&server, "s-note-b", A, Seat::Session);
    let (note, woke) = said_note(a.call(Request::Say {
        id: "1".into(),
        room: String::new(),
        text: "the migration is done".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Fyi,
    }));
    assert!(woke.is_empty(), "{woke:?}");
    assert!(note.contains("the 1 live seat(s)"), "{note}");
    assert!(note.contains("hold it as a note"), "{note}");
    // The other seat takes it as a note, and the line is in the room either way.
    assert_eq!(b.next().0.text, "the migration is done");
}

// ---------------------------------------------------------------------------
// `#<seq>`: one number names one line of this box's log, and the room answers what it is
// and who may read it.
// ---------------------------------------------------------------------------

/// The shape of a resolved ref, as a client that only ever had the number sees it.
fn resolved(r: Response) -> (String, Message, u64, Vec<Message>) {
    match r {
        Response::ResolvedRef {
            host,
            message,
            root,
            thread,
        } => (host, message, root, thread),
        other => panic!("expected a resolved ref: {other:?}"),
    }
}

/// `#<seq>` on this box, which is what a bare ref says: the box part is said only to name another.
fn resolve(who: &Seated, seq: u64) -> Response {
    who.call(Request::ResolveRef { seq, host: None })
}

#[test]
fn a_ref_names_the_line_and_the_room_the_writer_did_not_name() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let line = said(a1.say("1", "", "the migration is done"));

    // The reader of `#<seq>` had only the number: the answer carries the room with it.
    let (host, message, root, thread) = resolved(resolve(&op, line.seq));
    assert_eq!(host, "lab2x1", "the answer says which box answered");
    assert_eq!(message.seq, line.seq);
    assert_eq!(
        message.room,
        project_room(A),
        "the room is part of the answer"
    );
    assert_eq!(message.text, "the migration is done");
    // The row is the one a read of that room hands back. How an author is spelled is the room's
    // business and not the ref's; what matters is that a line is not drawn two ways.
    let read = match op.call(Request::Read {
        room: project_room(A),
        since: 0,
        last: None,
        thread: None,
        before: None,
    }) {
        Response::History(h) => h.rows,
        other => panic!("the operator reads the project: {other:?}"),
    };
    assert_eq!(
        message.author,
        read.iter()
            .find(|m| m.seq == line.seq)
            .expect("the line is in its room")
            .author,
        "the ref's row is the room's own row"
    );
    assert_eq!(root, line.seq, "a line nobody answered is its own root");
    assert_eq!(
        thread.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![line.seq]
    );
    server.stop();
}

#[test]
fn a_ref_the_box_never_held_is_unknown_ref() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let line = said(a1.say("1", "", "one line, and no other"));

    // The box counts every room with one counter, so a seq it never issued is nowhere - not in a
    // room the reader was not shown.
    assert_eq!(
        refused(resolve(&op, line.seq + 100)),
        Refused::UnknownRef {
            seq: line.seq + 100
        }
    );
    server.stop();
}

#[test]
fn a_ref_answers_the_thread_the_line_hangs_in() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let root = said(a1.say("1", "", "which disk do we link on"));
    let one = said(a2.call(Request::Say {
        id: "2".into(),
        room: String::new(),
        text: "/build, it is the one with room".into(),
        to: None,
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));
    let two = said(a1.call(Request::Say {
        id: "3".into(),
        room: String::new(),
        text: "agreed, /build it is".into(),
        to: None,
        thread: Some(root.seq),
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }));

    // A ref to a reply answers the root and the whole thread, oldest first: the line where it was
    // said, rather than alone.
    let (_host, message, root_seq, thread) = resolved(resolve(&op, one.seq));
    assert_eq!(message.seq, one.seq, "the ref is answered by its own line");
    assert_eq!(root_seq, root.seq, "a reply names the root it hangs from");
    assert_eq!(
        thread.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![root.seq, one.seq, two.seq],
        "the thread, oldest first"
    );
    server.stop();
}

#[test]
fn a_dm_ref_resolves_for_its_two_ends() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let line = said(a1.call(Request::Dm {
        id: "d1".into(),
        to: "s-a2".into(),
        text: "the gate is red and here is why".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let _ = a2.next();

    for who in [&a1, &a2] {
        let (_host, message, root, _thread) = resolved(resolve(who, line.seq));
        assert_eq!(
            message.room, "dm",
            "the answer names the dm the reader had not"
        );
        assert_eq!(message.text, "the gate is red and here is why");
        assert_eq!(root, line.seq);
    }
    server.stop();
}

#[test]
fn the_operator_resolves_a_dm_it_is_not_one_end_of() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let cc = seat(&server, "claude-code", "", Seat::External);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let line = said(b1.call(Request::Dm {
        id: "d1".into(),
        to: "claude-code".into(),
        text: "a word between projects".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let _ = cc.next();

    // The person reads every pair on this box - the reach `dms` gives - so a `#<seq>` that stands
    // for one of them resolves on their screen too.
    let (_host, message, _root, _thread) = resolved(resolve(&op, line.seq));
    assert_eq!(message.room, "dm");
    assert_eq!(message.text, "a word between projects");
    server.stop();
}

#[test]
fn a_seat_that_is_neither_end_of_a_dm_gets_nothing_about_it() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let a2 = seat(&server, "s-a2", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let cc = seat(&server, "claude-code", "", Seat::External);
    let line = said(a1.call(Request::Dm {
        id: "d1".into(),
        to: "s-a2".into(),
        text: "the gate is red and here is why".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let _ = a2.next();

    for who in [&b1, &cc] {
        let why = refused(resolve(who, line.seq));
        assert_eq!(why, Refused::NotVisibleToYou { seq: line.seq });
        // The refusal names the number it could not answer and nothing that was said.
        let said_ = why.to_string();
        assert!(said_.contains("you may not read"), "{said_}");
        assert!(!said_.contains("gate"), "{said_}");
        assert!(!said_.contains("s-a2"), "{said_}");
    }
    server.stop();
}

#[test]
fn a_ref_into_a_room_the_seat_is_not_in_is_not_visible() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let a1 = seat(&server, "s-a1", A, Seat::Session);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let line = said(a1.say("1", "", "a word only project a reads"));

    // A `#<seq>` is box-unique, so a seat that cannot see the room still finds the number exists;
    // what it does not get is any of what the number stands for.
    assert_eq!(
        refused(resolve(&b1, line.seq)),
        Refused::NotVisibleToYou { seq: line.seq }
    );
    server.stop();
}

#[test]
fn resolving_a_ref_marks_nothing_seen() {
    let dir = Scratch::new();
    let server = coordinator(&dir);
    let b1 = seat(&server, "s-b1", B, Seat::Session);
    let cc = seat(&server, "claude-code", "", Seat::External);
    let op = seat(&server, OPERATOR, "", Seat::Operator);
    let line = said(b1.call(Request::Dm {
        id: "d1".into(),
        to: "claude-code".into(),
        text: "a word between projects".into(),
        thread: None,
        attachments: Vec::new(),
    }));
    let _ = cc.next();

    let cursor = || match op.call(Request::Inbox {
        attention: Attention::All,
        limit: None,
        after: None,
    }) {
        Response::Inbox { cursor, .. } => cursor,
        other => panic!("{other:?}"),
    };
    let before = cursor();
    let _ = resolved(resolve(&op, line.seq));
    assert_eq!(cursor(), before, "a ref is a read, not an acknowledgement");
    server.stop();
}
