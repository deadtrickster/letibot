//! A head that asks a running daemon for a stored session must end up holding its rows: the `Hello`
//! snapshot is cut from a hub whose restore has likely not started, so what it can draw depends on
//! the restored rows arriving as events. The restore is stood up here as the events it publishes.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use letibot_sessionlog::Hub;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::registry::{Registry, SessionSource, SessionWiring, StoredBrief};
use letibot_sessionlog::server::serve_registry;
use letibot_transcript::{TranscriptItem, UserPart};

use letibot_tui::app::{App, Key};
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

/// The daemon's own first session - what a bare attach lands on.
const SEATED: &str = "s-seated";
/// The session that is only in the store: the one the operator asked for.
const STORED: &str = "s-stored";

fn socket_path(tag: &str) -> PathBuf {
    let mut p = letibot_sessionlog::testing::scratch_root();
    p.push(format!("letibot-warm-{tag}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

fn app() -> App {
    App::new(RenderConfig {
        width: 100,
        color: false,
        ..RenderConfig::default()
    })
}

fn step(link: &mut Link, a: &mut App) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &[], &[], &mut sink);
}

fn screen(a: &mut App) -> String {
    a.screen(100, 30).join("\n")
}

/// Tick until `poll` answers, or fail. Frames sit in the pump's channel until a `tick`
/// drains them, so a wait that did not tick would be asserting a fact arrives by itself.
fn until<T>(
    link: &mut Link,
    a: &mut App,
    what: &str,
    mut poll: impl FnMut(&mut App) -> Option<T>,
) -> T {
    letibot_sessionlog::testing::wait_for(what, || {
        step(link, a);
        poll(a)
    })
}

/// What the store would answer, without a store. The row a `ResumeSession` reads to
/// decide the session is resumable at all, and the title and wiring that come in with it.
struct Disk(Mutex<Vec<StoredBrief>>);

impl SessionSource for Disk {
    fn list(&self) -> Vec<StoredBrief> {
        self.0.lock().unwrap().clone()
    }
    fn set_title(&self, session_id: &str, title: &str) -> Result<(), String> {
        let mut g = self.0.lock().unwrap();
        match g.iter_mut().find(|s| s.session_id == session_id) {
            Some(s) => {
                s.title = title.to_string();
                Ok(())
            }
            None => Err(format!("no such session {session_id}")),
        }
    }
}

/// The same disk, with another daemon holding `STORED` open: what the store's writer row says.
struct Held(Disk);

impl SessionSource for Held {
    fn list(&self) -> Vec<StoredBrief> {
        self.0.list()
    }
    fn set_title(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.0.set_title(session_id, title)
    }
    fn holder_of(&self, session_id: &str) -> Option<letibot_sessionlog::registry::SessionHolder> {
        (session_id == STORED).then(|| letibot_sessionlog::registry::SessionHolder {
            pid: 4242,
            host: "lab2x1".into(),
            workspace: Some("/home/dead/Projects/rano".into()),
        })
    }
}

fn brief(session_id: &str, title: &str, items: u32) -> StoredBrief {
    StoredBrief {
        session_id: session_id.into(),
        title: title.into(),
        items,
        last_activity_ms: 1_788_990_321_957,
        wiring: SessionWiring::default(),
        parent_session_id: None,
        context_tokens: Some(44_700),
        context_cached: Some(40_000),
        stored_end: None,
        nags_paused: None,
        waits_on_operator: 0,
        pending: Vec::new(),
        slug: String::new(),
        role: String::new(),
        // The operator's own, which is what every fixture in this file is: a grouping
        // fixture that is not about the groups says nothing about them.
        origin: letibot_sessionlog::SessionOrigin::Operator,
        forked_from: None,
    }
}

/// Two sessions in one registry, served on a real socket: the daemon's seated one, and the
/// stored one a head may ask for.
fn start(
    tag: &str,
) -> (
    Arc<Registry>,
    Arc<Hub>,
    letibot_sessionlog::server::ServerHandle,
) {
    start_with(
        tag,
        Arc::new(Disk(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 3),
            brief(STORED, "the pptx conversation", 166),
        ]))),
    )
}

/// The same two sessions behind any source: one whose store says another daemon holds `STORED`,
/// for the resume the door must refuse.
fn start_with(
    tag: &str,
    source: Arc<dyn SessionSource>,
) -> (
    Arc<Registry>,
    Arc<Hub>,
    letibot_sessionlog::server::ServerHandle,
) {
    let registry = Registry::new();
    registry
        .create(
            SEATED,
            "the session the daemon is in",
            SessionWiring::default(),
        )
        .expect("the seated session");
    // The store has BOTH: a live session has a store row too. Only `STORED` lacks a hub,
    // which is exactly the state `ResumeSession` is for.
    registry.set_source(source);
    let path = socket_path(tag);
    let server = serve_registry(registry.clone(), &path).expect("the socket binds");
    (
        registry.clone(),
        registry.get(SEATED).expect("the seated hub"),
        server,
    )
}

/// The operator's pick on lab2x1: a session of ANOTHER folder, which that folder's own daemon holds
/// live. The daemon asked cannot open it, and refuses at the door naming the holder - so the head is
/// seated nowhere new, promises no restore, and within the answer says what was picked, who holds it
/// and the way in. Before this the daemon made a hub, announced a restore, and the head sat on the
/// empty pane for minutes: the worker's refusal was published before the head arrived and filed as
/// history.
#[test]
fn a_session_another_daemon_holds_is_refused_at_the_door_and_the_head_does_not_restore() {
    // The seated session's store count says nothing the head lacks: its hub has never published a
    // row, so the store holds none for it either. A count above zero there is a store claiming rows
    // of its own hub, and the head spends the status row on that restore count first - the notice
    // is the transient given up first - so the refusal is cut to its title at 100 columns.
    let (registry, _seated, server) = start_with(
        "held",
        Arc::new(Held(Disk(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 0),
            brief(STORED, "the pptx conversation", 166),
        ])))),
    );
    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    a.key(Key::CtrlS);
    a.request_session(STORED);
    until(&mut link, &mut a, "the refusal", |a| {
        a.screen(200, 30)
            .join("\n")
            .contains("held by another daemon")
            .then_some(())
    });

    // Seated nowhere new: the pick was refused, not answered with a hub that cannot be served.
    assert_eq!(
        a.session_id(),
        SEATED,
        "the head stays in the session it was in"
    );
    assert!(
        registry.get(STORED).is_none(),
        "and the daemon made no hub for it: nothing to sit on"
    );
    // Wide enough for the whole sentence: on an ordinary terminal the status row cuts it at the edge and
    // offers the click, as every long notice does.
    let wide = a.screen(400, 30).join("\n");
    assert!(
        !wide.contains("are in the store and have not"),
        "no restore is promised for a session this daemon will never open:\n{wide}"
    );
    assert!(
        !wide.contains("switched to"),
        "and nothing says the pick was answered with a seating:\n{wide}"
    );
    // What was picked, who holds it, and the way in - on the status row, in the answer's own frame.
    let row = wide
        .lines()
        .find(|l| l.contains("held by another daemon"))
        .expect("the refusal is on screen, with the picker still open");
    assert!(
        row.contains(
            "the pptx conversation: held by another daemon — /home/dead/Projects/rano \
             (pid 4242, on lab2x1) holds session"
        ),
        "the pick by its name, then the code, the holder's daemon by its folder, and the process:\n{row}"
    );
    assert!(
        row.contains("cd /home/dead/Projects/rano && letibot --session"),
        "and the way in, spelled as the fleet spells it:\n{row}"
    );
    // And on an ordinary 100-column terminal the facts that matter are still ahead of the cut.
    let narrow = screen(&mut a);
    let row = narrow
        .lines()
        .find(|l| l.contains("held by another daemon"))
        .unwrap_or_else(|| panic!("said at 100 columns too:\n{narrow}"));
    assert!(
        row.contains("held by another daemon — /home/dead/Projects/rano"),
        "what was picked, and whose it is, before the cut:\n{row}"
    );

    link.detach();
}

/// A session of ANOTHER folder that nobody holds is opened by the daemon asked - that is the
/// tree's rule, and the row's own tools run in that folder. The head says so on arrival, naming the
/// folder and that nobody held it, in the same breath as the switch: the restore row below it is
/// real (the rows are on their way) and says nothing about who is restoring or where.
#[test]
fn a_session_of_another_folder_that_nobody_holds_is_said_to_be_opened_by_this_daemon() {
    let mut other = brief(STORED, "the rano conversation", 166);
    other.wiring.workspace = "/home/dead/Projects/rano".into();
    let (registry, _seated, server) = start_with(
        "other",
        Arc::new(Disk(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 3),
            other,
        ]))),
    );
    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    a.set_daemon_pid(Some(4242));
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    a.request_session(STORED);
    until(
        &mut link,
        &mut a,
        "the switch to the other folder's session",
        |a| (a.session_id() == STORED).then_some(()),
    );
    let flat = a.screen(200, 30).join("\n");
    // The whole sentence, on a row with room for it: the restore count leads the status row and the
    // notice is the transient given up first, so no ordinary terminal holds both - and this sentence
    // is said exactly when a restore is in flight, the resume of a session of another folder.
    let wide = a.screen(260, 30).join("\n");
    assert!(
        wide.contains(
            "switched to the rano conversation — a session of /home/dead/Projects/rano, held by \
             nobody when picked: this daemon (pid 4242) opens it, and its tools run in that tree"
        ),
        "who opens it and where it runs, named in the same breath as the switch:\n{wide}"
    );
    assert!(
        flat.contains("switched to the rano conversation — a session of /home/dead/Projects/rano"),
        "and on 200 columns whose session it is is ahead of the cut:\n{flat}"
    );
    assert!(
        flat.contains("click for details"),
        "with the click holding the rest of the sentence:\n{flat}"
    );
    assert!(
        flat.contains("are in the store and have not"),
        "and the restore is real - nobody held it, so this daemon is walking the rows:\n{flat}"
    );

    // And it ends: the daemon's restore, as the events `Harness::open` publishes them.
    publish_rows(
        &registry
            .get(STORED)
            .expect("ResumeSession registered a hub"),
        "stroppy_final_final",
    );
    until(&mut link, &mut a, "the restored rows on the screen", |a| {
        a.screen(200, 30)
            .join("\n")
            .contains("stroppy_final_final")
            .then_some(())
    });
    assert!(
        !screen(&mut a).contains("are in the store and have not"),
        "the restore row goes when the conversation arrives"
    );

    link.detach();
}

/// The restore was published after the head switched: the worker was running another session's
/// turn and the resume waited behind it. The two assertions before the rows arrive are the point -
/// the screen says the conversation is IN the store and not loaded, and not that it said nothing.
#[test]
fn a_session_whose_rows_are_still_being_restored_says_so_rather_than_looking_empty() {
    let (registry, _seated, server) = start("late");
    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });

    // 1–3: the ask, the creation, the switch.
    a.request_session(STORED);
    until(&mut link, &mut a, "the switch to the stored session", |a| {
        (a.session_id() == STORED).then_some(())
    });
    let hub = registry
        .get(STORED)
        .expect("ResumeSession registered a hub");
    assert!(
        hub.snapshot().items.is_empty(),
        "so far nothing has been published into it, which is the state the operator met"
    );

    let empty = screen(&mut a);
    assert!(
        !empty.contains("has said nothing yet"),
        "the list this head was handed says the session holds 166 rows, so the empty-session \
         banner is a false claim about it:\n{empty}"
    );
    assert!(
        empty.contains("restore") && empty.contains("166"),
        "and the screen says what IS true: the rows exist and have not been loaded:\n{empty}"
    );

    // 5: the restore, as the events `Harness::open` publishes them.
    publish_rows(&hub, "stroppy_final_final");
    until(&mut link, &mut a, "the restored rows on the screen", |a| {
        screen(a).contains("stroppy_final_final").then_some(())
    });
    let drawn = screen(&mut a);
    assert!(
        !drawn.contains("have not been \n") && !drawn.contains("are in the store and have not"),
        "and the line goes when the conversation arrives:\n{drawn}"
    );

    link.detach();
}

/// A session the store says has nothing keeps the ordinary banner: the new line is a fact
/// about a disagreement between two sources, not a second way to greet an empty session.
#[test]
fn a_session_with_no_stored_rows_still_draws_the_ordinary_banner() {
    let (registry, _seated, server) = start("empty");
    registry.set_source(Arc::new(Disk(Mutex::new(vec![
        brief(SEATED, "the session the daemon is in", 3),
        brief(STORED, "a session the store has no rows for", 0),
    ]))));
    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    a.request_session(STORED);
    until(&mut link, &mut a, "the switch", |a| {
        (a.session_id() == STORED).then_some(())
    });
    let shown = screen(&mut a);
    assert!(
        shown.contains("has said nothing yet"),
        "nothing is missing here, so the banner is true and stays:\n{shown}"
    );
    link.detach();
}

/// The restore was published before the head switched - the row set is in the hub's
/// view, so the switch's `Hello` carries it as a snapshot.
#[test]
fn rows_restored_before_the_switch_arrive_in_the_snapshot() {
    let (registry, _seated, server) = start("early");
    // The session exists and its rows are in the hub before any head asks for it.
    registry
        .create(STORED, "a stored conversation", SessionWiring::default())
        .expect("the stored session");
    let hub = registry.get(STORED).expect("its hub");
    publish_rows(&hub, "stroppy_final_final");

    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    a.request_session(STORED);
    until(&mut link, &mut a, "the switch to the stored session", |a| {
        (a.session_id() == STORED).then_some(())
    });
    let shown = screen(&mut a);
    assert!(
        shown.contains("stroppy_final_final"),
        "the switch's snapshot carries the rows:\n{shown}"
    );

    link.detach();
}

/// One key, through the door the head's own loop uses: the pane it opens is opened by the key, and
/// whatever the key queues goes out on the same pass or the next.
fn press(link: &mut Link, a: &mut App, key: Key) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &[key], &[], &mut sink);
}

/// The child's park, as the daemon publishes it on the PARENT's hub: the row a head draws in the
/// subagents pane and the only thing it has to go on when the daemon says nothing else.
fn publish_a_parked_child(hub: &Arc<Hub>, child: &str) {
    hub.publish(SessionEvent::Subagent {
        subagent_id: child.into(),
        state: "held".into(),
        prompt: "waiting on 1 job(s) it started: `j71070`".into(),
        role: "coder".into(),
        task: "port the widgets".into(),
        model: String::new(),
        answer: None,
        slug: "port-widgets".into(),
    });
}

/// The store as the RESUME door reads it: `lookup` answers the child, which is the read the door
/// makes (`Registry::resumable`, `crates/sessionlog/src/registry.rs:1935`), and `list` names only the
/// top-level rows, which is what a head's `sessions` is built from. That split is what makes the
/// base's answer fixed rather than a race: with the child in the list, a `Sessions` answer whose
/// round trip crossed the close would hand the base the store arm by accident, and the test would
/// pass while proving nothing. The row the key is pressed against is the parent's `Subagent` event,
/// and the head's copy of the list is a pull - which is the fact the key is about.
struct DoorStore(Mutex<Vec<StoredBrief>>);

impl SessionSource for DoorStore {
    fn list(&self) -> Vec<StoredBrief> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|b| b.parent_session_id.is_none())
            .cloned()
            .collect()
    }
    fn lookup(&self, session_id: &str) -> Option<StoredBrief> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|b| b.session_id == session_id)
            .cloned()
    }
    fn set_title(&self, session_id: &str, title: &str) -> Result<(), String> {
        let mut g = self.0.lock().unwrap();
        match g.iter_mut().find(|s| s.session_id == session_id) {
            Some(s) => {
                s.title = title.to_string();
                Ok(())
            }
            None => Err(format!("no such session {session_id}")),
        }
    }
}

/// A CHILD session the daemon closed for its own reasons. Nothing reaches a head when a session is
/// closed (`Registry::close_session` removes the hub, rings the bell and sends no `Sessions`
/// frame), so the head goes on holding a row for a session that is gone. At base Enter read the
/// daemon's list, found the child "live", and sent a `Switch`, which the daemon refuses by name
/// for an id it cannot resolve (`REJECT_UNKNOWN_SESSION`, `crates/sessionlog/src/server.rs:1841`):
/// the operator was left in the parent with `no such session`. 6c83ed77f put the STORE door behind
/// the row, which answered by REOPENING the session - a state change caused by a person merely
/// looking at a row. R558 takes the reopen off Enter: the key asks the view door, the refusal lands
/// on the child's PAGE, and the session stays closed until the pane's own `O` asks for it - which
/// still works, because the capability was moved behind a key that says so, not deleted.
#[test]
fn enter_on_a_child_the_daemon_closed_lands_on_its_page_and_the_pane_reopens_it() {
    const CHILD: &str = "s-child";
    let mut child = brief(CHILD, "port the widgets", 40);
    child.parent_session_id = Some(SEATED.into());
    let (registry, seated, server) = start_with(
        "child-closed",
        Arc::new(DoorStore(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 0),
            child,
        ]))),
    );
    registry
        .create_under(
            CHILD,
            "port the widgets",
            SessionWiring::default(),
            Some(SEATED.into()),
        )
        .expect("the child's hub");
    publish_a_parked_child(&seated, CHILD);

    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });

    // The close. The head is told nothing, and nothing it does next asks for a list: the seating's
    // asks are behind it and the head asks for another a minute after an answer.
    assert!(
        registry.close_session(CHILD, letibot_sessionlog::stop::StopCause::DaemonClose),
        "the premise: the child's session was open here"
    );
    assert!(
        registry.get(CHILD).is_none(),
        "the premise: this daemon no longer holds it"
    );
    for _ in 0..5 {
        step(&mut link, &mut a);
    }
    assert_eq!(a.session_id(), SEATED, "the close moved nobody anywhere");

    press(&mut link, &mut a, Key::CtrlG);
    press(&mut link, &mut a, Key::Enter);
    // The view door over a real socket: the daemon refuses a hub it does not hold, and the refusal
    // lands on the page rather than as a dead end. The head stays seated where it was and the
    // session stays shut - Enter opened nothing, which is the whole rule.
    until(
        &mut link,
        &mut a,
        "the refused view lands on the child's page, and opened nothing",
        |a| {
            (a.session_id() == SEATED
                && registry.get(CHILD).is_none()
                && a.screen(260, 30).join("\n").contains("is closed"))
            .then_some(())
        },
    );
    let wide = a.screen(260, 30).join("\n");
    assert!(
        wide.contains("port the widgets"),
        "the page shows neither the child nor its brief:\n{wide}"
    );
    assert!(
        !wide.contains("no such session"),
        "the key dead-ended on the daemon's refusal:\n{wide}"
    );

    // `esc` gives the parent back with the cursor on the row, and `O` - the explicit reopen - asks
    // the store door: the session comes back from its rows and the head is seated in it. The
    // capability is the same frame the old Enter sent; only the key that sends it is a new one.
    press(&mut link, &mut a, Key::Esc);
    press(&mut link, &mut a, Key::Char('O'));
    until(
        &mut link,
        &mut a,
        "`O` reopens the closed child from the store and seats the head",
        |a| (a.session_id() == CHILD && registry.get(CHILD).is_some()).then_some(()),
    );
    let wide = a.screen(260, 30).join("\n");
    assert!(
        wide.contains("port the widgets"),
        "the reopened child is not the conversation on screen:\n{wide}"
    );

    link.detach();
}

/// The same key on a child the daemon never closed. The view door attaches to the hub the daemon
/// holds - the same hub, unchanged (`Arc::ptr_eq` below) - and opens nothing, so the arrival may not
/// say THIS daemon opened the session: the folder clause is a promise about a resume, and a child
/// that was never gone is one this daemon is holding. Its wiring is another folder's, so the clause
/// would print if the arrival were believed to have opened it.
#[test]
fn enter_on_a_child_still_open_lands_without_saying_this_daemon_opened_it() {
    const CHILD: &str = "s-child";
    let mut child = brief(CHILD, "port the widgets", 40);
    child.parent_session_id = Some(SEATED.into());
    child.wiring.workspace = "/home/dead/Projects/rano".into();
    let (registry, seated, server) = start_with(
        "child-live",
        Arc::new(Disk(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 0),
            child,
        ]))),
    );
    registry
        .create_under(
            CHILD,
            "port the widgets",
            SessionWiring {
                workspace: "/home/dead/Projects/rano".into(),
                ..SessionWiring::default()
            },
            Some(SEATED.into()),
        )
        .expect("the child's hub");
    publish_a_parked_child(&seated, CHILD);

    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    a.set_daemon_pid(Some(4242));
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    // The child is open the whole time, so any list this head takes says so: no settle is needed.
    let before = registry
        .get(CHILD)
        .expect("the premise: the child is open here");

    press(&mut link, &mut a, Key::CtrlG);
    press(&mut link, &mut a, Key::Enter);
    until(&mut link, &mut a, "the live child's session", |a| {
        (a.session_id() == CHILD).then_some(())
    });
    assert!(
        registry
            .get(CHILD)
            .is_some_and(|after| Arc::ptr_eq(&before, &after)),
        "the ask disturbed a child that was never gone: the door's first arm answers a hub it holds \
         and opens nothing"
    );
    let wide = a.screen(260, 30).join("\n");
    assert!(
        wide.contains("switched to port the widgets"),
        "the trip did not land with the ordinary sentence:\n{wide}"
    );
    assert!(
        !wide.contains("held by nobody"),
        "the arrival promised this daemon opened a session it is holding:\n{wide}"
    );

    link.detach();
}

/// The child's Enter, in the shape the change is actually about: a child this daemon never held.
/// The two above are the other two. `enter_on_a_child_the_daemon_closed_reopens_it...` makes a hub
/// and closes it, so the head's list still says `live: true` and the row is the daemon's memory of a
/// session it did hold; `enter_on_a_child_still_open_lands...` has a hub the whole time. Here NO hub
/// for the id is made in this process at all, so the daemon's list (the rows the `Hello` handed this
/// head, `ServerFrame::Hello { sessions: registry.list() }`, `crates/sessionlog/src/server.rs:464`)
/// carries the child as `live: false`. That is `SessionBrief::live` (`crates/sessionlog/src/registry.rs:310`),
/// and `unheld` sets it false for a stored row with no hub (`crates/sessionlog/src/registry.rs:437`);
/// the fixture's own type, `StoredBrief` (`crates/sessionlog/src/registry.rs:556`), has no `live`
/// field to set. Whether a row is live is the registry's answer and never the store's, so "not live"
/// is made here by NOT calling `create_under`, and asserted off `registry.list()`.
///
/// What this pins since R558: the key asks the view door, the refusal lands on the child's page,
/// and NOTHING opens - the store's rows stay in the store until the pane's `O` asks for them. The
/// base SAID `resuming X from the store…` on the way and REOPENED the session without being asked;
/// the view door says nothing on the way (it is the ordinary switch) and opens nothing on arrival.
/// The reopen survives as `O`, and only as `O`: the last stretch of this test is the store's child
/// coming back and its rows being drawn, one deliberate key after the look.
#[test]
fn enter_on_a_child_the_list_says_is_not_live_lands_on_its_page_and_the_reopen_opens_the_store() {
    const CHILD: &str = "s-child";
    let mut child = brief(CHILD, "port the widgets", 2);
    child.parent_session_id = Some(SEATED.into());
    // Another folder on purpose: the arrival's folder clause prints only for a session whose tree is
    // not this head's, so a wiring of this one would leave the absence below true for the wrong
    // reason. The same device `enter_on_a_child_still_open_lands...` reaches for.
    child.wiring.workspace = "/home/dead/Projects/rano".into();
    // `Disk` and not `DoorStore`: its `list()` names the child, which is what puts a `live: false`
    // row in the head's own copy, and `SessionSource::lookup` is the trait's default scan of `list()`
    // (`crates/sessionlog/src/registry.rs:671`), which is the read the resume door makes. `DoorStore`
    // hides the child from `list()` for the closed child's test, where a row in the list would have
    // handed the base the store arm by accident. Here the list is the subject, not a hazard.
    let (registry, seated, server) = start_with(
        "child-unheld",
        Arc::new(Disk(Mutex::new(vec![
            brief(SEATED, "the session the daemon is in", 0),
            child,
        ]))),
    );
    // No `create_under`: the child is the store's and never this daemon's. The row the head draws is
    // the parent's `Subagent` event; the row the door opens from is the store's.
    publish_a_parked_child(&seated, CHILD);

    let mut link = Link::open(server.path(), "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    a.set_daemon_pid(Some(4242));
    until(&mut link, &mut a, "the first Hello", |a| {
        (a.session_id() == SEATED).then_some(())
    });
    // The premise, in its two halves: no hub here, and the list this head was handed says so.
    assert!(
        registry.get(CHILD).is_none(),
        "the premise: this process holds no hub for the child"
    );
    assert!(
        registry
            .list()
            .iter()
            .any(|b| b.session_id == CHILD && !b.live),
        "the premise: the row this head holds for the child is the store's, and says `live: false`"
    );

    press(&mut link, &mut a, Key::CtrlG);
    press(&mut link, &mut a, Key::Enter);
    // The wait, on the frame the key drew. `Link::tick` sends what a key produced AFTER the draw
    // (the actions loop under its step 2, `crates/tui/src/driver.rs`), so nothing can have answered
    // this pass. The row says `held`, so the key asked the view door - and the view door promises
    // no resume: the word never appears on the way or on arrival.
    let waiting = a.screen(260, 30).join("\n");
    assert_eq!(
        a.session_id(),
        SEATED,
        "the ask answered before it was drawn, so the wait is not observable here:\n{waiting}"
    );
    assert!(
        !waiting.contains("resuming"),
        "the key promised a resume it was not asked for:\n{waiting}"
    );

    // The page, at once: the session is the store's and stays the store's - no hub appeared, and
    // the head did not move.
    until(
        &mut link,
        &mut a,
        "the refused view lands on the child's page, and opened nothing",
        |a| {
            (a.session_id() == SEATED
                && registry.get(CHILD).is_none()
                && a.screen(260, 30).join("\n").contains("is closed"))
            .then_some(())
        },
    );
    let page = a.screen(260, 30).join("\n");
    assert!(
        page.contains("port the widgets") && !page.contains("no such session"),
        "the page neither holds the child's brief nor refuses the daemon's sentence:\n{page}"
    );

    // `esc` back to the row, then `O`: the reopen, asked. The store's child comes back, the head is
    // seated in it, and the conversation arrives - the restore, as `Harness::republish_after`
    // publishes it, drawn in the child's own pane rather than the parent's.
    press(&mut link, &mut a, Key::Esc);
    press(&mut link, &mut a, Key::Char('O'));
    until(&mut link, &mut a, "the child's seating", |a| {
        (a.session_id() == CHILD).then_some(())
    });
    publish_rows(
        &registry.get(CHILD).expect("`O` brought the child back"),
        "the widgets, ported",
    );
    until(&mut link, &mut a, "the child's own rows", |a| {
        a.screen(260, 30)
            .join("\n")
            .contains("I read the widgets, ported")
            .then_some(())
    });

    link.detach();
}

/// One operator row and one assistant row, published exactly as `Harness::republish_after`
/// publishes a restored conversation.
fn publish_rows(hub: &Arc<Hub>, text: &str) {
    let rows: Vec<(&str, TranscriptItem)> = vec![
        (
            "t.0",
            TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text {
                    text: format!("look at {text}"),
                }],
            },
        ),
        (
            "t.1",
            TranscriptItem::Assistant {
                text: format!("I read {text}"),
                tool_calls: Vec::new(),
                truncated: false,
            },
        ),
    ];
    for (i, (id, item)) in rows.iter().enumerate() {
        hub.publish(SessionEvent::TranscriptAppended {
            item_id: (*id).to_string(),
            kind: if i == 0 { "user" } else { "assistant" }.to_string(),
            ledger_head: "0".repeat(64),
            item: None,
            body_bytes: 0,
        });
        hub.record_item(id, item.clone());
    }
    // And the completion `republish_after` publishes unconditionally.
    hub.publish(SessionEvent::Filling {
        what: "restoring the stored conversation".into(),
        unit: "rows".into(),
        done: 2,
        total: 2,
    });
}
