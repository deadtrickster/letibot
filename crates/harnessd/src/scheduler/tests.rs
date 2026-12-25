use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::cron::Zone;
use super::parts::{Board, Exit, Handle, Notify, ProcessRunner, Row, Runner};
use super::state::{Request, Verb, put_request};
use super::*;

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
        self.0.lock().unwrap().ended.map(|c| Exit { code: Some(c) })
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
