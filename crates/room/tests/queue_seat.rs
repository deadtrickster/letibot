//! A merge-queue seat (gatekeeper) hears no broadcast and no mention. It hears the operator, and
//! sessions of its own project, by DM or ask.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{
    Event, HOST_ROOM, PromptBasis, Refused, Request, Response, Room, SayKind, Schedules, Seat,
    Speaker, room_name,
};

const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";
const GK: &str = "s-gatekeeper-aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-room-qseat-{}-{}",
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

    fn say(&self, room: &str, text: &str, to: Option<&str>) -> Response {
        self.call(Request::Say {
            id: format!("say-{text}"),
            room: room.into(),
            text: text.into(),
            to: to.map(str::to_string),
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        })
    }

    fn dm(&self, to: &str, text: &str) -> Response {
        self.call(Request::Dm {
            id: format!("dm-{text}"),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        })
    }

    fn ask(&self, to: &str, q: &str) -> Response {
        self.call(Request::Ask {
            id: format!("ask-{q}"),
            room: String::new(),
            to: to.into(),
            path: String::new(),
            topic: String::new(),
            question: q.into(),
        })
    }

    fn next(&self) -> letibot_room::Message {
        self.heard
            .recv_timeout(Duration::from_secs(5))
            .expect("a pushed message")
    }
}

fn refused(r: Response) -> Refused {
    match r {
        Response::Refused { why, .. } => why,
        other => panic!("expected a refusal: {other:?}"),
    }
}

#[test]
fn a_host_broadcast_and_a_mention_do_not_reach_a_gatekeeper_but_a_project_dm_does() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let gk = seat(&server, GK, A, Seat::Session);
    let mine = seat(&server, "s-mine", A, Seat::Session);
    let other = seat(&server, "s-other", B, Seat::Session);
    let operator = seat(&server, "operator", "", Seat::Operator);

    other.say(HOST_ROOM, "ping everyone", None);
    other.say(HOST_ROOM, &format!("hello @{GK}"), None);
    mine.say(
        &letibot_room::project_room(A),
        &format!("@{GK} are you there"),
        None,
    );
    operator.say(HOST_ROOM, "an unaddressed broadcast", None);
    mine.dm(GK, "how does a branch get in?");

    let got = gk.next();
    assert_eq!(got.text, "how does a branch get in?", "{got:?}");
    assert_eq!(got.room, letibot_room::DM_ROOM);
}

#[test]
fn another_projects_session_is_refused_a_dm_or_ask_and_the_operator_and_kin_may_ask() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let gk = seat(&server, GK, A, Seat::Session);
    let mine = seat(&server, "s-mine", A, Seat::Session);
    let other = seat(&server, "s-other", B, Seat::Session);

    assert!(matches!(
        refused(other.dm(GK, "hi")),
        Refused::QueueSeatOwnProject { .. }
    ));
    assert!(matches!(
        mine.ask(GK, "which verb enqueues?"),
        Response::Asked { .. }
    ));
    let got = gk.next();
    assert_eq!(got.text, "which verb enqueues?");
    // An ask is a one-to-one door any project may use.
    let r = other.ask(GK, "hi?");
    assert!(matches!(r, Response::Asked { .. }), "{r:?}");
    assert_eq!(gk.next().text, "hi?");
}

impl Seated {
    fn say_kind(&self, to: &str, text: &str, kind: SayKind, thread: Option<u64>) -> Response {
        self.call(Request::Say {
            id: format!("say-{text}"),
            room: String::new(),
            text: text.into(),
            to: Some(to.into()),
            thread,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind,
        })
    }
}

fn seq_of(r: Response) -> u64 {
    match r {
        Response::Said { message, .. } => message.seq,
        other => panic!("expected it said: {other:?}"),
    }
}

#[test]
fn another_project_finds_the_seat_in_the_directory_and_its_decision_dm_is_delivered() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let gk = seat(&server, GK, A, Seat::Session);
    let other = seat(&server, "s-other", B, Seat::Session);

    let rows = match other.call(Request::Roster {
        room: letibot_room::SEATS.into(),
    }) {
        Response::Roster { room, rows } => {
            assert_eq!(room, letibot_room::SEATS);
            rows
        }
        r => panic!("a roster: {r:?}"),
    };
    let row = rows
        .iter()
        .find(|r| r.id == GK)
        .unwrap_or_else(|| panic!("the queue seat is listed: {rows:?}"));
    assert!(row.name.starts_with("gatekeeper-"), "{row:?}");
    assert!(
        row.name.ends_with(&format!("@{}", server.seat_host())),
        "{row:?}"
    );
    assert_eq!(row.project, A);
    assert!(row.connected && row.seat.is_some(), "{row:?}");
    assert!(rows.iter().all(|r| r.id != "s-other"), "{rows:?}");

    // Plain chatter is refused, and the refusal names what would be taken.
    let why = refused(other.say_kind(GK, "just saying hi", SayKind::Post, None));
    assert!(
        matches!(why, Refused::QueueSeatOwnProject { .. }),
        "{why:?}"
    );
    let said = why.to_string();
    assert!(
        said.contains("kind: decision") && said.contains("ask") && said.contains("operator"),
        "{said}"
    );
    assert!(matches!(
        refused(other.dm(GK, "hello there")),
        Refused::QueueSeatOwnProject { .. }
    ));

    other.say_kind(GK, "reviewers are deepseek now", SayKind::Decision, None);
    let got = gk.next();
    assert_eq!(got.text, "reviewers are deepseek now");
    assert_eq!(got.room, letibot_room::DM_ROOM);
}

#[test]
fn a_dm_relaying_the_operators_message_reaches_another_projects_seat() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let gk = seat(&server, GK, A, Seat::Session);
    let other = seat(&server, "s-other", B, Seat::Session);
    let operator = seat(&server, "operator", "", Seat::Operator);

    let op = seq_of(operator.say(
        HOST_ROOM,
        "tell rano's gatekeeper to use two reviewers",
        None,
    ));
    let mine = seq_of(other.say(
        HOST_ROOM,
        "@operator which reviewer model does rano use now",
        None,
    ));
    assert!(matches!(
        refused(other.say_kind(GK, "from a peer", SayKind::Post, Some(mine))),
        Refused::QueueSeatOwnProject { .. }
    ));
    other.say_kind(GK, "operator says two reviewers", SayKind::Post, Some(op));
    let got = gk.next();
    assert!(got.text.contains("operator says two reviewers"), "{got:?}");
    assert!(
        got.refs
            .iter()
            .any(|r| r.kind == letibot_room::RELAYS && r.id == op.to_string()),
        "{got:?}"
    );
}

#[test]
fn a_prompt_across_projects_needs_the_operators_word() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let other = seat(&server, "s-other", B, Seat::Session);
    let operator = seat(&server, "operator", "", Seat::Operator);
    let ask = |who: &Seated, to: &str, project: &str, because: Option<PromptBasis>| {
        who.call(Request::MayPrompt {
            id: format!("p-{to}-{because:?}"),
            to: to.into(),
            project: project.into(),
            because,
        })
    };
    // `HOST_ROOM` is where the operator's line is said, and the only room both seats read.
    let say = |who: &Seated, text: &str| seq_of(who.say(HOST_ROOM, text, None));

    assert!(matches!(
        ask(&other, "s-kin", B, None),
        Response::MayPrompt { session, .. } if session == "s-kin"
    ));
    let why = refused(ask(&other, "s-far", A, None));
    assert!(
        matches!(why, Refused::PromptNeedsOperator { .. }),
        "{why:?}"
    );
    assert!(why.to_string().contains("because"), "{why}");
    assert!(matches!(
        refused(ask(&other, GK, "", None)),
        Refused::PromptNeedsOperator { .. }
    ));

    let mine = seq_of(other.say(HOST_ROOM, "@operator may I?", None));
    assert!(matches!(
        refused(ask(&other, "s-far", A, Some(PromptBasis::Operator(mine)))),
        Refused::PromptCitesNotOperator { .. }
    ));
    let op = say(&operator, "yes, tell s-far");
    assert!(matches!(
        ask(&other, "s-far", A, Some(PromptBasis::Operator(op))),
        Response::MayPrompt { session, .. } if session == "s-far"
    ));
    assert!(matches!(
        ask(&operator, "s-far", A, None),
        Response::MayPrompt { .. }
    ));
}

/// The scheduler's door, as the room sees it: it knows one pid, and it says what it was asked so a
/// test can tell that the room brought the kernel's answer and not the frame's word.
struct Door {
    /// The pid this door will say is a run of `p/ui-audit`.
    run: u32,
    asked: Mutex<Vec<(Option<u32>, String, String)>>,
}

impl Schedules for Door {
    fn consents(&self, pid: Option<u32>, schedule: &str, session: &str) -> Result<(), String> {
        self.asked.lock().expect("the asked list").push((
            pid,
            schedule.to_string(),
            session.to_string(),
        ));
        if schedule != "p/ui-audit" {
            return Err(format!("no schedule `{schedule}` is written here"));
        }
        match pid {
            Some(p) if p == self.run => Ok(()),
            Some(p) => Err(format!("{p} is not a run of `{schedule}`")),
            None => Err("the room named no process".to_string()),
        }
    }
}

/// A schedule row that names a session of another project is the operator's own instruction, and
/// the room takes it for one only from the process that row started - which the kernel names, not
/// the frame.
#[test]
fn a_schedule_run_prompts_across_projects_and_another_process_does_not() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let door = Arc::new(Door {
        run: std::process::id(),
        asked: Mutex::new(Vec::new()),
    });
    server.with_schedules(Arc::clone(&door) as Arc<dyn Schedules>);
    let other = seat(&server, "s-other", B, Seat::Session);
    let ask = |basis: PromptBasis| {
        other.call(Request::MayPrompt {
            id: format!("p-{basis:?}"),
            to: "s-far".into(),
            project: A.into(),
            because: Some(basis),
        })
    };

    assert!(matches!(
        ask(PromptBasis::from_schedule("p", "ui-audit")),
        Response::MayPrompt { session, .. } if session == "s-far"
    ));
    // The door was asked about the process the kernel named for THIS connection, and about the
    // schedule id alone - the `schedule:` prefix is the room's, not the door's to parse.
    let asked = door.asked.lock().expect("the asked list").clone();
    assert_eq!(
        asked,
        vec![(
            Some(std::process::id()),
            "p/ui-audit".to_string(),
            "s-far".to_string()
        )],
        "{asked:?}"
    );

    // A row nobody wrote consents to nothing.
    let why = refused(ask(PromptBasis::from_schedule("p", "midnight")));
    assert!(
        matches!(why, Refused::PromptCitesNotSchedule { .. }),
        "{why:?}"
    );
    assert!(why.to_string().contains("midnight"), "{why}");

    // And a string that is not a schedule's name is not a basis at all - it never reaches the door.
    let before = door.asked.lock().expect("the asked list").len();
    let why = refused(ask(PromptBasis::Schedule("someone said so".into())));
    assert!(matches!(why, Refused::PromptCitesUnknown { .. }), "{why:?}");
    assert_eq!(door.asked.lock().expect("the asked list").len(), before);
}

/// A box with no scheduler cannot tell a schedule's run from a process that only says it is one, so
/// the basis is refused rather than trusted.
#[test]
fn a_schedule_basis_without_a_scheduler_is_refused() {
    let dir = Scratch::new();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    let other = seat(&server, "s-other", B, Seat::Session);
    let why = refused(other.call(Request::MayPrompt {
        id: "p1".into(),
        to: "s-far".into(),
        project: A.into(),
        because: Some(PromptBasis::from_schedule("p", "ui-audit")),
    }));
    assert!(
        matches!(&why, Refused::PromptCitesNotSchedule { basis, .. }
            if basis == "schedule:p/ui-audit"),
        "{why:?}"
    );
    assert!(why.to_string().contains("no scheduler"), "{why}");
}
