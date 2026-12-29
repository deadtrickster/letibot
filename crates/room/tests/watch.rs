//! A watch is a seat's standing rule, and these are the five facts the row names: a regex watch
//! wakes on an unaddressed message and not on a non-matching one, a channel seat gets it through
//! the channel, an expired watch is gone, a burst of ten matches is one wake, and a meaning watch
//! wakes above its threshold and not below. Driven through a real coordinator socket, so what is
//! proven is the DELIVERY and not the matcher alone.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::watch::{Ask, Meaning};
use letibot_room::{
    Event, HOST_ROOM, Message, Request, Response, Room, Seat, Speaker, chat, room_name,
};

const A: &str = "aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-watch-{}-{}",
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

/// One seat on a real socket, with the pushes it was handed kept in order.
struct Seated {
    client: Client,
    room: String,
    heard: Arc<Mutex<Vec<(Message, bool)>>>,
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    fn say(&self, id: &str, text: &str) -> Message {
        match self.call(Request::Say {
            id: id.into(),
            room: self.room.clone(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Post,
        }) {
            Response::Said { message, .. } => message,
            other => panic!("expected the line to be said: {other:?}"),
        }
    }

    /// File a watch and take the answer's note, which says what happened.
    fn watch(&self, verb: &str, name: &str, watch: Option<Ask>) -> Response {
        self.call(Request::Watch {
            verb: verb.into(),
            name: name.into(),
            watch,
        })
    }

    fn add(&self, name: &str, of: serde_json::Value) -> Response {
        self.watch(
            "add",
            "",
            Some(Ask {
                name: name.into(),
                of,
                ..Ask::default()
            }),
        )
    }

    /// Everything pushed to this seat so far, in the order it arrived.
    fn heard(&self) -> Vec<(Message, bool)> {
        std::thread::sleep(Duration::from_millis(200));
        let mut seen = self.heard.lock().expect("the heard lock");
        std::mem::take(&mut *seen)
    }

    /// The pushes that woke this seat: the ones the room flagged as addressed to it.
    fn wakes(&self) -> Vec<Message> {
        self.heard()
            .into_iter()
            .filter(|(_, names_you)| *names_you)
            .map(|(m, _)| m)
            .collect()
    }

    fn inbox(&self, attention: chat::Attention) -> Vec<Message> {
        match self.call(Request::Inbox {
            attention,
            limit: Some(50),
            after: None,
        }) {
            Response::Inbox { rows, .. } => rows,
            other => panic!("expected an inbox: {other:?}"),
        }
    }
}

fn seat(server: &Server, name: &str, kind: Seat) -> Seated {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let client = Client::connect_as(
        server.path(),
        Speaker::top_level(name),
        room_name(&server.name(), A),
        kind,
        Arc::new(|_: &Event| {}),
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let slot = Arc::clone(&heard);
    client.on_chat(Arc::new(move |m: &Message, names: bool| {
        slot.lock()
            .expect("the heard lock")
            .push((m.clone(), names));
    }));
    Seated {
        client,
        room: chat::project_room(A),
        heard,
    }
}

fn a_watch(name: &str, of: serde_json::Value) -> Ask {
    Ask {
        name: name.into(),
        of,
        ..Ask::default()
    }
}

/// The error of a refusal, for a test that expects one.
fn said(r: Response) -> String {
    match r {
        Response::Refused { why, .. } => why.to_string(),
        other => panic!("expected a refusal: {other:?}"),
    }
}

#[test]
fn a_regex_watch_wakes_on_an_unaddressed_message_and_not_on_a_non_matching_one() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let watcher = seat(&server, "s-watch", Seat::Session);
    let talker = seat(&server, "s-talk", Seat::Session);
    // A regex, filed by the seat that wants it. Nothing addresses the watcher.
    assert!(matches!(
        watcher.add("serenedb", serde_json::json!({"regex": "serene[dn]b"})),
        Response::Watches { .. }
    ));
    let _ = watcher.heard();

    talker.say("1", "stroppy conforms on lab2x1");
    let deaf = watcher.heard();
    assert!(
        deaf.iter().all(|(_m, you)| !*you),
        "a non-matching line woke the seat: {deaf:?}"
    );

    talker.say("2", "serenedb retriage: #3010 #3013 #3014");
    let woke = watcher.wakes();
    assert_eq!(woke.len(), 1, "the watch did not wake it: {woke:?}");
    assert_eq!(woke[0].text, "serenedb retriage: #3010 #3013 #3014");
    // The header says why: the watch's name, not a claim that it was addressed.
    assert_eq!(woke[0].via, vec!["serenedb".to_string()]);
    let line = woke[0].delivered(true, 600);
    assert!(line.contains("watch: serenedb"), "{line}");
    assert!(
        !line.contains("passing by"),
        "a watched line is not passing: {line}"
    );
    // And the same message arrives through the seat's one cursor, under `to_me`.
    let rows = watcher.inbox(chat::Attention::ToMe);
    assert!(
        rows.iter().any(|m| m.text.contains("#3010")),
        "the inbox left the watched row out: {rows:?}"
    );
}

#[test]
fn a_channel_seat_gets_a_watched_message_through_the_channel() {
    // An external seat is a bridge: its reader is the channel, so the PUSH is the delivery. The
    // watch is filed over the same connection and the message arrives as a channel row.
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let channel = seat(&server, "cc@serenedb-review", Seat::External);
    let talker = seat(&server, "s-talk", Seat::Session);
    channel.add("serenedb", serde_json::json!("serenedb"));
    let _ = channel.heard();

    talker.say("1", "serenedb retriage is posted");
    let got = channel.heard();
    assert_eq!(got.len(), 1, "the channel was not handed the row: {got:?}");
    let (m, names_you) = &got[0];
    assert_eq!(m.text, "serenedb retriage is posted");
    assert!(names_you, "the wake is the one that rings");
    assert_eq!(m.via, vec!["serenedb".to_string()]);
    // A bridge renders its own header, and it reads `via` off the frame it was pushed.
    let frame = serde_json::to_value(m).expect("a message as a frame");
    assert_eq!(frame["via"][0], "serenedb");
}

#[test]
fn an_expired_watch_is_gone() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let watcher = seat(&server, "s-watch", Seat::Session);
    let talker = seat(&server, "s-talk", Seat::Session);
    // A watch that ends one second after it is filed.
    let now = letibot_room::server::now_ms();
    let filed = watcher.watch(
        "add",
        "",
        Some(Ask {
            until: Some("1s".into()),
            ..a_watch("brief", serde_json::json!("serenedb"))
        }),
    );
    assert!(matches!(filed, Response::Watches { .. }), "{filed:?}");
    match watcher.watch("list", "", None) {
        Response::Watches { rows, .. } => assert_eq!(rows.len(), 1, "it is standing now: {rows:?}"),
        other => panic!("{other:?}"),
    }
    let _ = watcher.heard();

    // While it stands, the line it is for DOES wake the seat - otherwise this test would pass on
    // a room where no watch ever fires.
    talker.say("live", "serenedb retriage is posted");
    assert_eq!(
        watcher.wakes().len(),
        1,
        "a watch that never fires proves nothing about expiry"
    );

    // The clock's own pass, a minute on: the watch has ended, so it goes and it is not listed.
    server.tick(now + 60_000);
    match watcher.watch("list", "", None) {
        Response::Watches { rows, .. } => {
            assert!(rows.is_empty(), "an ended watch is gone: {rows:?}")
        }
        other => panic!("{other:?}"),
    }
    // And a line it would have caught wakes nothing.
    talker.say("1", "serenedb retriage is posted once more");
    assert!(
        watcher.wakes().is_empty(),
        "an expired watch still woke the seat"
    );
}

#[test]
fn a_burst_of_ten_matches_is_one_wake() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let watcher = seat(&server, "s-watch", Seat::Session);
    let talker = seat(&server, "s-talk", Seat::Session);
    watcher.add("serenedb", serde_json::json!("serenedb"));
    let _ = watcher.heard();

    // Ten matches inside one fold window. The words differ every time: the room refuses a repeat
    // of a post, and ten identical lines are one line.
    for i in 1..=10 {
        talker.say(&format!("m{i}"), &format!("serenedb retriage #{i}"));
    }
    let heard = watcher.heard();
    let wakes: Vec<&Message> = heard
        .iter()
        .filter(|(_, names_you)| *names_you)
        .map(|(m, _)| m)
        .collect();
    assert_eq!(wakes.len(), 1, "ten matches rang {} wakes", wakes.len());
    // Every one of the ten reached the seat as a line - the fold is a rate limit on the WAKE, not a
    // filter on the channel - and the folded ones carry the count of the burst they are part of.
    assert_eq!(
        heard.len(),
        10,
        "the channel did not get all ten: {heard:?}"
    );
    let counted: Vec<&Message> = heard
        .iter()
        .map(|(m, _)| m)
        .filter(|m| m.via.iter().any(|v| v.contains("in this burst")))
        .collect();
    assert_eq!(counted.len(), 9, "nine folded, one rang: {counted:?}");
    assert!(
        counted
            .last()
            .is_some_and(|m| m.via[0].contains("10 in this burst")),
        "the last folded line does not say how many: {:?}",
        counted.last().map(|m| &m.via)
    );
    // Through the cursor, all ten are the seat's to read.
    let rows = watcher.inbox(chat::Attention::ToMe);
    assert_eq!(rows.len(), 10, "the inbox lost part of the burst: {rows:?}");
}

/// A door that scores by a planted table: what a box with an embedder hands the room.
#[derive(Debug)]
struct Planted {
    /// How alike the word `slow` and the word `seconds` are, and 0 for anything else.
    alike: f32,
}

impl Meaning for Planted {
    fn score(&self, wanted: &str, said: &str) -> Option<f32> {
        let (w, s) = (wanted.to_lowercase(), said.to_lowercase());
        if w.contains("slow") && s.contains("seconds") {
            return Some(self.alike);
        }
        if w.contains("slow") && s.contains("the store") {
            return Some(0.99);
        }
        Some(0.0)
    }
}

#[test]
fn a_meaning_watch_wakes_above_the_threshold_and_not_below() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_meaning(Arc::new(Planted { alike: 0.91 }));
    let watcher = seat(&server, "s-watch", Seat::Session);
    let talker = seat(&server, "s-talk", Seat::Session);
    watcher.add(
        "slow-store",
        serde_json::json!({"like": "the store is slow", "threshold": 0.8}),
    );
    let _ = watcher.heard();

    // Above the threshold: it wakes.
    talker.say("1", "queries are taking seconds against serenedb");
    assert_eq!(
        watcher.wakes().len(),
        1,
        "a score over the threshold did not wake"
    );
    let _ = watcher.heard();

    // Below it: the same door, scoring under the threshold the watch named.
    server.with_meaning(Arc::new(Planted { alike: 0.42 }));
    talker.say("2", "queries are taking seconds against serenedb again");
    assert!(
        watcher.wakes().is_empty(),
        "a score under the threshold woke the seat"
    );
}

#[test]
fn a_watch_is_checked_at_the_door_and_the_listing_is_a_persons() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let watcher = seat(&server, "s-watch", Seat::Session);
    // Every bound refuses in a sentence, and nothing is filed by a refusal.
    assert!(said(watcher.add("", serde_json::json!("x"))).contains("name"));
    assert!(said(watcher.add("bad name", serde_json::json!("x"))).contains("watch name"));
    assert!(said(watcher.add("half", serde_json::json!({"regex": "("}))).contains("not a regex"));
    assert!(said(watcher.watch("remove", "nothing", None)).contains("no watch"));
    assert!(said(watcher.watch("rename", "x", None)).contains("add"));
    // A filed one lists as the line a person reads, and `remove` takes it off.
    watcher.add("serenedb", serde_json::json!("serenedb"));
    match watcher.watch("list", "", None) {
        Response::Watches { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].name, "serenedb");
            assert!(
                rows[0].line.starts_with("serenedb: serenedb"),
                "{}",
                rows[0].line
            );
        }
        other => panic!("{other:?}"),
    }
    // The roster shows who is listening for what - the seat's own pane reads the same lines.
    match watcher.call(Request::Roster {
        room: HOST_ROOM.to_string(),
    }) {
        Response::Roster { rows, .. } => {
            let mine = rows
                .iter()
                .find(|r| r.id == "s-watch" || r.seat_id.ends_with("s-watch"))
                .expect("the seat is in the roster");
            assert_eq!(mine.watches.len(), 1, "{mine:?}");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        watcher.watch("remove", "serenedb", None),
        Response::Watches { .. }
    ));
    match watcher.watch("list", "", None) {
        Response::Watches { rows, .. } => assert!(rows.is_empty(), "{rows:?}"),
        other => panic!("{other:?}"),
    }
    // And it is gone from the roster too.
    match watcher.call(Request::Roster {
        room: HOST_ROOM.to_string(),
    }) {
        Response::Roster { rows, .. } => {
            let named: BTreeMap<String, usize> = rows
                .iter()
                .map(|r| (r.id.clone(), r.watches.len()))
                .filter(|(_, n)| *n > 0)
                .collect();
            assert!(
                named.is_empty(),
                "a removed watch is still on the roster: {named:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_sessions_unaddressed_post_reaches_the_seat_that_drives_it() {
    // The default watch nobody writes: the seat that started a session hears what it says into
    // the room with nobody named, which is the serenedb case the row was filed from. The room is
    // told who started it by the project's TREE - the daemon describes a session hanging from the
    // seat that started it, and a subagent cannot open a connection of its own to say so.
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let driver = seat(&server, "s-driver", Seat::Session);
    let child = seat(&server, "s-child", Seat::Session);
    // The tree: the child hangs from the driver's own session.
    let described = driver.call(Request::Members {
        rows: vec![letibot_room::Member {
            session: "s-child".into(),
            label: "the retriage session".into(),
            handle: String::new(),
            group: letibot_room::Group::Top,
            parent: Some("s-driver".into()),
            starter: None,
            depth: 1,
            live: true,
        }],
        root: String::new(),
        subtree: false,
    });
    assert!(
        matches!(described, Response::Members { .. }),
        "{described:?}"
    );
    let _ = driver.heard();

    // Nobody is named and nobody is addressed: only the driver's default watch can carry it.
    child.say("1", "retriage: #3010 is closed");
    let got = driver.heard();
    assert_eq!(got.len(), 1, "the driver was not told: {got:?}");
    assert!(got[0].1, "it has to ring, not pass by");
    assert_eq!(got[0].0.via, vec!["driver".to_string()]);
    let rows = driver.inbox(chat::Attention::ToMe);
    assert!(
        rows.iter().any(|m| m.via.iter().any(|v| v == "driver")),
        "the inbox left the driver's own child out: {rows:?}"
    );

    // A line that names somebody is addressed, so the default watch does not add it.
    let _ = driver.heard();
    child.say("2", "@s-third have a look at this");
    assert!(
        driver.wakes().is_empty(),
        "an addressed line came to the driver by the default watch"
    );
}

#[test]
fn a_watch_outlives_the_coordinator_that_was_told_it() {
    // A watch is the seat's standing rule, so a coordinator restarted over its store must still
    // be listening - and its regex must be built when it is replayed, not once per message.
    let dir = Scratch::new();
    let store = dir.0.join("room.chat");
    let watcher;
    {
        let server = Server::serve(&dir.0.join("one.sock"), Room::new()).expect("a coordinator");
        server.with_chat_store(&store);
        watcher = seat(&server, "s-watch", Seat::Session);
        watcher.add("triage", serde_json::json!({"regex": "#3\\d{3}"}));
        match watcher.watch("list", "", None) {
            Response::Watches { rows, .. } => assert_eq!(rows.len(), 1, "{rows:?}"),
            other => panic!("{other:?}"),
        }
        server.stop();
    }
    let server = Server::serve(&dir.0.join("two.sock"), Room::new()).expect("a second coordinator");
    server.with_chat_store(&store);
    let again = seat(&server, "s-watch", Seat::Session);
    match again.watch("list", "", None) {
        Response::Watches { rows, .. } => {
            assert_eq!(rows.len(), 1, "the watch did not come back: {rows:?}");
            assert_eq!(rows[0].name, "triage");
            assert!(rows[0].line.contains("regex"), "{}", rows[0].line);
        }
        other => panic!("{other:?}"),
    }
    let talker = seat(&server, "s-talk", Seat::Session);
    let _ = again.heard();
    talker.say("1", "see #3010 for the retriage");
    let woke = again.wakes();
    assert_eq!(
        woke.len(),
        1,
        "a replayed regex watch did not fire: {woke:?}"
    );
    assert_eq!(woke[0].via, vec!["triage".to_string()]);
}
