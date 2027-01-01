use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::cron::Zone;
use super::engine::WATCH_ASK_MS;
use super::parts::{Board, Exit, Handle, Notify, ProcessRunner, Row, Runner, SessionEnd, Watch};
use super::state::{Request, Verb, put_request};
use super::*;
// The door's own verb, so a test can ask it the way the room does.
use letibot_room::Schedules as _;

// 2026-12-25 00:00:00 UTC.
const XMAS_MS: u64 = 1_798_156_800_000;
const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-sched-{tag}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[derive(Default)]
struct Fake {
    spawned: Vec<PathBuf>,
    /// Exit codes the next polls of a fake run answer; `None` keeps it running.
    ended: Option<i32>,
    /// The watcher is GONE: the poll answers an exit with no code, which is what an adopted handle
    /// says about a pid that is no longer the process recorded there.
    gone: bool,
    signals: Vec<bool>,
}

#[derive(Clone, Default)]
struct FakeRunner(Arc<Mutex<Fake>>);

struct FakeHandle(Arc<Mutex<Fake>>, u32);

impl Handle for FakeHandle {
    fn pid(&self) -> u32 {
        self.1
    }
    fn start(&self) -> u64 {
        1
    }
    fn poll(&mut self) -> Option<Exit> {
        let g = self.0.lock().unwrap();
        if g.gone {
            return Some(Exit { code: None });
        }
        g.ended.map(|c| Exit { code: Some(c) })
    }
    fn signal(&mut self, kill: bool) {
        self.0.lock().unwrap().signals.push(kill);
    }
}

impl Runner for FakeRunner {
    fn spawn(&self, dir: &Path) -> Result<Box<dyn Handle>, String> {
        let mut g = self.0.lock().unwrap();
        g.spawned.push(dir.to_path_buf());
        g.ended = None;
        Ok(Box::new(FakeHandle(self.0.clone(), 4242)))
    }
    fn adopt(&self, pid: u32, _start: u64) -> Box<dyn Handle> {
        Box::new(FakeHandle(self.0.clone(), pid))
    }
}

#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<(String, String)>>>);

impl Notify for Said {
    fn fyi(&self, to: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push((to.into(), text.into()));
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Rows(Arc<Mutex<Vec<Row>>>);

impl Board for Rows {
    fn load(&self) -> Vec<Row> {
        self.0.lock().unwrap().clone()
    }
    fn write(&self, rows: &[Row]) {
        *self.0.lock().unwrap() = rows.to_vec();
    }
}

/// The session's daemon, as far as the clock is concerned: what it was asked, and what it answers.
#[derive(Clone)]
struct Witness(Arc<Mutex<Witnessed>>);

struct Witnessed {
    /// `(session, socket)` of every ask, in order.
    asked: Vec<(String, String)>,
    answer: SessionEnd,
}

impl Witness {
    fn new(answer: SessionEnd) -> Witness {
        Witness(Arc::new(Mutex::new(Witnessed {
            asked: Vec::new(),
            answer,
        })))
    }

    fn asked(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().asked.clone()
    }
}

impl Watch for Witness {
    fn session_end(&self, asked: &RunSession) -> SessionEnd {
        let mut g = self.0.lock().unwrap();
        g.asked.push((asked.session.clone(), asked.socket.clone()));
        g.answer.clone()
    }
}

/// The `session.json` the runner leaves as soon as it has a session, written into the run dir it
/// was started with. Without it the clock has nobody to ask and says so.
fn name_session(runner: &FakeRunner, session: &str, socket: &str) {
    let dir = runner
        .0
        .lock()
        .unwrap()
        .spawned
        .last()
        .expect("a run was spawned")
        .clone();
    state::write_atomic(
        &dir.join("session.json"),
        serde_json::json!({
            "session": session,
            "socket": socket,
            "sent_ms": XMAS_MS,
        })
        .to_string()
        .as_bytes(),
    )
    .expect("the session is recorded");
}

/// The last outcome of a schedule, newest first.
fn recent(e: &Engine, id: &str) -> Vec<super::state::Outcome> {
    e.state()
        .schedules
        .get(id)
        .map(|x| x.recent.clone())
        .unwrap_or_default()
}

struct Rig {
    dir: PathBuf,
    registry: PathBuf,
    off: PathBuf,
    clock: Arc<AtomicU64>,
    said: Said,
    rows: Rows,
}

impl Rig {
    fn new(tag: &str, schedules: &str, at: u64) -> Rig {
        let root = scratch(tag);
        let registry = root.join("projects.toml");
        std::fs::write(
            &registry,
            format!(
                "[project.p]\nfolders = {{ hub = \"{}\" }}\n{schedules}",
                root.display()
            ),
        )
        .unwrap();
        Rig {
            dir: root.join("scheduler"),
            off: root.join("scheduler.off"),
            registry,
            clock: Arc::new(AtomicU64::new(at)),
            said: Said::default(),
            rows: Rows::default(),
        }
    }

    fn engine(&self, runner: Box<dyn Runner>) -> Engine {
        let clock = self.clock.clone();
        Engine::new(
            self.dir.clone(),
            self.registry.clone(),
            self.off.clone(),
            "hub".into(),
            Box::new(move || clock.load(Ordering::SeqCst)),
            runner,
            Box::new(self.said.clone()),
            Box::new(self.rows.clone()),
        )
        .with_zone(Zone::Utc)
    }

    /// An engine with the fourth door: a witness to the session a run started.
    fn watching(&self, runner: Box<dyn Runner>, watch: Box<dyn Watch>) -> Engine {
        self.engine(runner).with_watch(watch)
    }

    fn at(&self, ms: u64) {
        self.clock.store(ms, Ordering::SeqCst);
    }

    fn ask(&self, verb: Verb, target: &str) {
        put_request(
            &self.dir,
            &Request {
                verb,
                target: target.into(),
                at_ms: now_ms(),
            },
        )
        .unwrap();
    }

    fn fyis(&self) -> Vec<(String, String)> {
        self.said.0.lock().unwrap().clone()
    }

    fn rows(&self) -> Vec<Row> {
        self.rows.0.lock().unwrap().clone()
    }
}

#[test]
fn a_missed_slot_fires_once_after_a_restart() {
    let rig = Rig::new(
        "missed",
        "[project.p.schedule.nightly]\nwhen = \"cron 0 2 * * *\"\nrun = { command = [\"true\"] }\n",
        XMAS_MS + 3 * HOUR,
    );
    let runner = FakeRunner::default();
    rig.engine(Box::new(runner.clone())).tick();
    assert!(runner.0.lock().unwrap().spawned.is_empty());

    // Down for three nights; a fresh engine reads the state the first one left.
    rig.at(XMAS_MS + 3 * DAY + 3 * HOUR);
    let mut e = rig.engine(Box::new(runner.clone()));
    let said = e.tick();
    assert_eq!(runner.0.lock().unwrap().spawned.len(), 1, "{said:?}");
    let row = &rig.rows()[0];
    assert!(
        row.running && row.content.contains("catch-up for 3"),
        "{row:?}"
    );

    runner.0.lock().unwrap().ended = Some(0);
    rig.at(XMAS_MS + 3 * DAY + 3 * HOUR + 5_000);
    e.tick();
    rig.at(XMAS_MS + 3 * DAY + 4 * HOUR);
    e.tick();
    assert_eq!(runner.0.lock().unwrap().spawned.len(), 1);
    let entry = &e.state().schedules["p/nightly"];
    assert_eq!(entry.recent[0].result, "ok");
    assert!(rig.fyis().is_empty(), "success is silent");
}

#[test]
fn an_overlapping_run_is_recorded_skipped() {
    let rig = Rig::new(
        "overlap",
        "[project.p.schedule.hourly]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\ndeadline = \"5h\"\n",
        XMAS_MS,
    );
    let runner = FakeRunner::default();
    let mut e = rig.engine(Box::new(runner.clone()));
    e.tick();
    rig.at(XMAS_MS + HOUR);
    e.tick();
    assert_eq!(runner.0.lock().unwrap().spawned.len(), 1);
    rig.at(XMAS_MS + 2 * HOUR);
    e.tick();
    assert_eq!(runner.0.lock().unwrap().spawned.len(), 1, "no second run");
    let entry = &e.state().schedules["p/hourly"];
    assert!(entry.running.is_some());
    assert_eq!(entry.recent[0].result, "skipped");
    assert!(entry.recent[0].said.contains("still running"));
    let rows = rig.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].content.contains("skipped") && !rows[0].running);
    assert!(rig.fyis().is_empty(), "a skip is not a failure");
}

#[test]
fn the_off_file_stops_every_fire() {
    let rig = Rig::new(
        "off",
        "[project.p.schedule.hourly]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\n",
        XMAS_MS,
    );
    let runner = FakeRunner::default();
    let mut e = rig.engine(Box::new(runner.clone()));
    e.tick();
    std::fs::write(&rig.off, "").unwrap();
    rig.at(XMAS_MS + 3 * HOUR);
    rig.ask(Verb::Run, "p/hourly");
    let said = e.tick();
    assert!(runner.0.lock().unwrap().spawned.is_empty(), "{said:?}");
    assert!(said.iter().any(|l| l.contains("refused")), "{said:?}");

    // The file gone and `pause --all` asked instead: still nothing.
    std::fs::remove_file(&rig.off).unwrap();
    rig.ask(Verb::Pause, "all");
    rig.at(XMAS_MS + 5 * HOUR);
    e.tick();
    rig.ask(Verb::Run, "p/hourly");
    e.tick();
    assert!(runner.0.lock().unwrap().spawned.is_empty());

    // Resumed: slots passed while off are not caught up, the next one fires.
    rig.ask(Verb::Resume, "all");
    e.tick();
    assert!(runner.0.lock().unwrap().spawned.is_empty());
    rig.at(XMAS_MS + 6 * HOUR);
    e.tick();
    assert_eq!(runner.0.lock().unwrap().spawned.len(), 1);
}

fn settle(rig: &Rig, e: &mut Engine, id: &str) {
    for _ in 0..200 {
        e.tick();
        if e.state().schedules[id].running.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
        rig.at(rig.clock.load(Ordering::SeqCst) + 50);
    }
    panic!("{id} never settled");
}

#[test]
fn a_failed_verify_fyis_the_owner_only() {
    let rig = Rig::new(
        "verify",
        "[project.p.schedule.deslop]\nwhen = \"cron 0 2 * * *\"\nrun = { command = [\"true\"] }\nverify = [\"false\"]\nowner = \"cc@letibot\"\n",
        XMAS_MS,
    );
    // Stands in for `letibot-multi schedule exec`: the action passed, the verify did not.
    let script = r#"printf '{"ok":false,"stage":"verify","said":"`false` exited 1"}' > "$1/result.json"; exit 1"#;
    let runner = ProcessRunner::new(vec!["sh".into(), "-c".into(), script.into(), "sh".into()]);
    let mut e = rig.engine(Box::new(runner));
    e.tick();
    rig.ask(Verb::Run, "p/deslop");
    settle(&rig, &mut e, "p/deslop");
    let fyis = rig.fyis();
    assert_eq!(fyis.len(), 1, "{fyis:?}");
    assert_eq!(fyis[0].0, "cc@letibot");
    assert!(fyis[0].1.contains("verify failed"), "{}", fyis[0].1);
    assert_eq!(e.state().schedules["p/deslop"].recent[0].result, "failed");
    let rows = rig.rows();
    assert!(rows[0].content.contains("failed") && !rows[0].running);
}

#[test]
fn a_run_past_its_deadline_is_killed_and_said() {
    let rig = Rig::new(
        "deadline",
        "[project.p.schedule.slow]\nwhen = \"cron 0 2 * * *\"\nrun = { command = [\"sleep\", \"600\"] }\ndeadline = \"1m\"\nowner = \"cc@letibot\"\n",
        XMAS_MS,
    );
    let runner = ProcessRunner::new(vec![
        "sh".into(),
        "-c".into(),
        "sleep 600".into(),
        "sh".into(),
    ]);
    let mut e = rig.engine(Box::new(runner));
    e.tick();
    rig.ask(Verb::Run, "p/slow");
    e.tick();
    let r = e.state().schedules["p/slow"]
        .running
        .clone()
        .expect("running");
    assert!(letibot_tools::exec::procs::alive(r.pid, r.start));
    rig.at(XMAS_MS + 61_000);
    settle(&rig, &mut e, "p/slow");
    assert!(!letibot_tools::exec::procs::alive(r.pid, r.start));
    let o = &e.state().schedules["p/slow"].recent[0];
    assert_eq!(o.result, "deadline");
    let fyis = rig.fyis();
    assert_eq!(fyis.len(), 1);
    assert_eq!(fyis[0].0, "cc@letibot");
    assert!(fyis[0].1.contains("deadline"), "{}", fyis[0].1);
    assert!(rig.rows()[0].content.contains("deadline"));
}

#[test]
fn a_restarted_engine_watches_the_run_it_left() {
    let rig = Rig::new(
        "adopt",
        "[project.p.schedule.hourly]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\n",
        XMAS_MS,
    );
    let runner = FakeRunner::default();
    let mut e = rig.engine(Box::new(runner.clone()));
    e.tick();
    rig.ask(Verb::Run, "p/hourly");
    e.tick();
    drop(e);
    let mut e = rig.engine(Box::new(runner.clone()));
    rig.ask(Verb::Run, "p/hourly");
    e.tick();
    assert_eq!(
        runner.0.lock().unwrap().spawned.len(),
        1,
        "the old run still counts"
    );
    runner.0.lock().unwrap().ended = Some(0);
    e.tick();
    assert!(e.state().schedules["p/hourly"].running.is_none());
}

/// Through a real room: the owner hears one line, an `fyi` addressed to it, from the scheduler.
#[test]
fn the_room_hears_an_fyi_to_the_owner_from_the_scheduler_seat() {
    use letibot_room::{Event, Message, Room, Seat, Speaker, client::Client, server::Server};
    let dir = scratch("room");
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    let room = letibot_room::room_name(&server.name(), "");
    let (tx, rx) = std::sync::mpsc::channel::<Message>();
    let tx = Mutex::new(tx);
    let wake = Arc::new(|_: &Event| {});
    let owner = Client::connect_as(
        server.path(),
        Speaker::top_level("cc"),
        room.clone(),
        Seat::External,
        wake,
    )
    .expect("the owner connects");
    owner.on_chat(Arc::new(move |m, _| {
        let _ = tx.lock().unwrap().send(m.clone());
    }));
    let n = parts::RoomNotify::new(server.path().to_path_buf(), room, "hub");
    n.fyi("cc", "schedule p/s: run x failed")
        .expect("the fyi is taken");
    let m = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the owner hears it");
    assert!(m.author.starts_with("scheduler@"), "{}", m.author);
    assert!(
        m.to.as_deref().is_some_and(|t| t.starts_with("cc")),
        "{:?}",
        m.to
    );
    assert_eq!(m.say_kind(), letibot_room::SayKind::Fyi);
    server.stop();
}

#[test]
fn the_fyi_frame_is_an_fyi_to_the_owner() {
    match parts::fyi_request(1, "cc@letibot", "x") {
        letibot_room::Request::Say { to, kind, .. } => {
            assert_eq!(to.as_deref(), Some("cc@letibot"));
            assert_eq!(kind, letibot_room::SayKind::Fyi);
        }
        other => panic!("{other:?}"),
    }
}

/// A run answers for its row only while the process the engine recorded is the one at that pid: a
/// number the kernel has since handed to something else is not the schedule's run.
#[test]
fn a_live_run_answers_for_its_row_and_a_recycled_pid_for_nothing() {
    let live = Live::default();
    // The test process is the only live pid a test can name. A start of 0 says "match the pid
    // alone", which is how a run whose start time was never read is held.
    let me = std::process::id();
    live.started(me, 0, "p/ui-audit");
    assert_eq!(live.schedule_of(me).as_deref(), Some("p/ui-audit"));
    assert_eq!(live.running(), 1);

    live.ended(me);
    assert_eq!(
        live.schedule_of(me),
        None,
        "a reaped run consents to nothing"
    );
    assert_eq!(live.running(), 0);
    assert_eq!(live.schedule_of(999_999), None, "a pid never run");

    // The same number with a start time this process does not have: recycled.
    live.started(me, 1_600_000_000, "p/ui-audit");
    assert_eq!(
        live.schedule_of(me),
        None,
        "{me} is not the run recorded there"
    );
}

/// What the room asks when a prompt into another project stands on a schedule's name.
#[test]
fn a_row_consents_for_its_own_run_and_for_the_session_it_names() {
    let rig = Rig::new(
        "consent",
        "[project.p.schedule.ui-audit]\nwhen = \"every 1h\"\nrun = { prompt = \"check it\", session = \"s-far\" }\n\
         [project.p.schedule.own]\nwhen = \"every 1h\"\nrun.prompt = \"start something\"\n\
         [project.p.schedule.cmd]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\n",
        XMAS_MS,
    );
    let me = std::process::id();
    let live = Live::default();
    live.started(me, 0, "p/ui-audit");
    let door = consent::ScheduleConsent::new(live.clone(), rig.registry.clone());

    assert!(
        door.consents(Some(me), "p/ui-audit", "s-far").is_ok(),
        "the row's own run prompts the session the row named"
    );

    // A session the row does not name is not this row's business.
    let why = door.consents(Some(me), "p/ui-audit", "s-near").unwrap_err();
    assert!(why.contains("s-far") && why.contains("s-near"), "{why}");

    // A pid that is some other row's run cannot borrow this one's name.
    let why = door.consents(Some(me), "p/own", "s-far").unwrap_err();
    assert!(why.contains("p/ui-audit"), "{why}: it says what the pid IS");
    // A pid that is nobody's run, and no pid at all.
    assert!(
        door.consents(Some(999_999), "p/ui-audit", "s-far")
            .unwrap_err()
            .contains("no run"),
        "a prompt with no live run behind it"
    );
    assert!(
        door.consents(None, "p/ui-audit", "s-far")
            .unwrap_err()
            .contains("no process")
    );

    // A row that starts a session of its own consents to no prompt into someone else's.
    live.ended(me);
    live.started(me, 0, "p/own");
    assert!(
        door.consents(Some(me), "p/own", "s-far")
            .unwrap_err()
            .contains("starts a session of its own")
    );
    // As does a row that runs a command.
    live.ended(me);
    live.started(me, 0, "p/cmd");
    assert!(
        door.consents(Some(me), "p/cmd", "s-far")
            .unwrap_err()
            .contains("runs a command")
    );
    // And a row the operator took away has withdrawn its word, run or no run.
    live.ended(me);
    live.started(me, 0, "p/gone");
    let why = door.consents(Some(me), "p/gone", "s-far").unwrap_err();
    assert!(why.contains("no schedule `p/gone`"), "{why}");
}

/// The live set is the engine's, and it holds a pid only between the spawn and the reap: that is
/// the window in which the run may prompt, and no wider.
#[test]
fn a_run_is_live_only_between_its_spawn_and_its_reap() {
    let rig = Rig::new(
        "live-window",
        "[project.p.schedule.hourly]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\n",
        XMAS_MS,
    );
    let runner = FakeRunner::default();
    let mut e = rig.engine(Box::new(runner.clone()));
    e.tick();
    assert_eq!(
        e.live().running(),
        0,
        "a schedule seen for the first time waits"
    );

    rig.at(XMAS_MS + HOUR);
    e.tick();
    assert_eq!(e.live().running(), 1, "the run is the clock's, and named");

    runner.0.lock().unwrap().ended = Some(0);
    rig.at(XMAS_MS + HOUR + 5_000);
    e.tick();
    assert_eq!(e.live().running(), 0, "a reaped pid answers for nothing");
}

/// One schedule with a deadline long enough that the orphan ticks below are well inside it.
const HOURLY: &str = "[project.p.schedule.hourly]\nwhen = \"every 1h\"\nrun = { command = [\"true\"] }\ndeadline = \"5h\"\n";

/// The clock's opening: a schedule seen for the first time waits, so the run starts at the slot
/// after. Returns with the run going.
fn started(rig: &Rig, e: &mut Engine) {
    e.tick();
    rig.at(XMAS_MS + HOUR);
    e.tick();
}

/// The report this is for (2027-01-01, `letibot.deslop-1798765203176`): `letibot rooms restart`
/// took the coordinator with it - it runs in the room daemon's cgroup - while the session it had
/// prompted kept working. The new coordinator adopted the dead pid, found no `result.json`, and
/// wrote `failed: ended with no exit code and no result` over a run that was not over.
#[test]
fn an_orphaned_run_whose_session_is_still_working_stays_open() {
    let rig = Rig::new("orphan-live", HOURLY, XMAS_MS);
    let runner = FakeRunner::default();
    let watch = Witness::new(SessionEnd::Live);
    let mut e = rig.watching(Box::new(runner.clone()), Box::new(watch.clone()));
    started(&rig, &mut e);
    name_session(&runner, "s-orphan", "/run/user/1000/letibot/hub.sock");
    assert!(
        e.state().schedules["p/hourly"].running.is_some(),
        "the run is going"
    );

    // The watcher dies with no result. Nothing about the work changed.
    runner.0.lock().unwrap().gone = true;
    rig.at(XMAS_MS + HOUR + 5_000);
    let said = e.tick();
    let entry = &e.state().schedules["p/hourly"];
    assert!(
        entry.running.is_some(),
        "the session is still working: {said:?}"
    );
    assert!(
        entry.recent.is_empty(),
        "so nothing is recorded yet: {said:?}"
    );
    assert!(rig.fyis().is_empty(), "a run that is not over is not news");
    assert_eq!(
        watch.asked(),
        vec![(
            "s-orphan".to_string(),
            "/run/user/1000/letibot/hub.sock".to_string()
        )],
        "the witness is asked the session and the socket the runner recorded"
    );

    // Asked on its own clock: every ask is a head on that daemon, and 5s is not a need.
    rig.at(XMAS_MS + HOUR + 10_000);
    e.tick();
    assert_eq!(watch.asked().len(), 1, "10s on: the last answer stands");
    rig.at(XMAS_MS + HOUR + 5_000 + WATCH_ASK_MS + 1);
    e.tick();
    assert_eq!(
        watch.asked().len(),
        2,
        "and it asks again on the witness's own clock"
    );
    assert!(e.state().schedules["p/hourly"].running.is_some());
    assert!(e.state().schedules["p/hourly"].recent.is_empty());
}

#[test]
fn an_orphaned_run_takes_the_end_the_session_recorded() {
    let rig = Rig::new("orphan-ended", HOURLY, XMAS_MS);
    let runner = FakeRunner::default();
    let watch = Witness::new(SessionEnd::Ended {
        ok: true,
        said: "the gate is green, landing it".into(),
    });
    let mut e = rig.watching(Box::new(runner.clone()), Box::new(watch));
    started(&rig, &mut e);
    name_session(&runner, "s-orphan", "/tmp/hub.sock");
    runner.0.lock().unwrap().gone = true;
    rig.at(XMAS_MS + HOUR + 5_000);
    e.tick();

    let entry = &e.state().schedules["p/hourly"];
    assert!(
        entry.running.is_none(),
        "the session is over, so the run is"
    );
    assert_eq!(entry.recent[0].result, "ok", "{:?}", entry.recent[0]);
    assert!(
        entry.recent[0]
            .said
            .contains("the gate is green, landing it"),
        "the words are the session's own: {:?}",
        entry.recent[0]
    );
    assert!(
        rig.fyis().is_empty(),
        "an ok is silent, whatever it is keyed on"
    );
    assert!(!rig.rows()[0].running, "and its row is closed");

    // The run dir keeps the end it took, for whoever reads the dir next.
    let dir = runner.0.lock().unwrap().spawned[0].clone();
    let res: RunResult = serde_json::from_slice(
        &std::fs::read(dir.join("result.json")).expect("the end is written"),
    )
    .expect("and it reads back");
    assert!(res.ok, "{res:?}");
    assert_eq!(res.stage, "session", "{res:?}");
    assert_eq!(res.session.as_deref(), Some("s-orphan"), "{res:?}");
}

#[test]
fn an_orphaned_run_with_no_end_recorded_fails_saying_what_is_missing() {
    let rig = Rig::new("orphan-unknown", HOURLY, XMAS_MS);
    let runner = FakeRunner::default();
    let watch = Witness::new(SessionEnd::Unknown {
        why: "no daemon answers on /run/user/1000/letibot/gone.sock".into(),
    });
    let mut e = rig.watching(Box::new(runner.clone()), Box::new(watch));
    started(&rig, &mut e);
    name_session(&runner, "s-orphan", "/run/user/1000/letibot/gone.sock");
    runner.0.lock().unwrap().gone = true;
    rig.at(XMAS_MS + HOUR + 5_000);
    e.tick();

    let entry = &e.state().schedules["p/hourly"];
    assert_eq!(entry.recent[0].result, "failed", "{:?}", entry.recent[0]);
    assert!(
        entry.recent[0]
            .said
            .contains("no daemon answers on /run/user/1000/letibot/gone.sock"),
        "the failure names which half is missing: {:?}",
        entry.recent[0]
    );
    assert_eq!(rig.fyis().len(), 1, "a failure is one fyi to the owner");
}

#[test]
fn a_run_that_never_named_a_session_is_asked_of_nobody() {
    let rig = Rig::new("orphan-none", HOURLY, XMAS_MS);
    let runner = FakeRunner::default();
    // Even a witness that swears the session is live cannot answer for a run that never named one.
    let watch = Witness::new(SessionEnd::Live);
    let mut e = rig.watching(Box::new(runner.clone()), Box::new(watch.clone()));
    started(&rig, &mut e);
    runner.0.lock().unwrap().gone = true;
    rig.at(XMAS_MS + HOUR + 5_000);
    e.tick();

    let entry = &e.state().schedules["p/hourly"];
    assert_eq!(entry.recent[0].result, "failed", "{:?}", entry.recent[0]);
    assert!(
        entry.recent[0]
            .said
            .contains("the run never named a session"),
        "{:?}",
        entry.recent[0]
    );
    assert!(watch.asked().is_empty(), "no session, nobody asked");
}

#[test]
fn an_orphaned_run_at_its_deadline_is_said_and_the_session_left_running() {
    let rig = Rig::new("orphan-deadline", HOURLY, XMAS_MS);
    let runner = FakeRunner::default();
    let watch = Witness::new(SessionEnd::Live);
    let mut e = rig.watching(Box::new(runner.clone()), Box::new(watch));
    started(&rig, &mut e);
    name_session(&runner, "s-orphan", "/tmp/hub.sock");
    runner.0.lock().unwrap().gone = true;
    // Past the run's own deadline, and still working. The engine cannot stop another daemon's
    // session, so it says the run ended at its deadline and that the session went on.
    rig.at(XMAS_MS + HOUR + 5 * HOUR + 5_000);
    e.tick();

    let said = recent(&e, "p/hourly");
    assert!(
        said.iter().any(|o| o.result == "deadline"
            && o.said.contains("was left running")
            && o.said.contains("still working")),
        "{said:?}"
    );
}
