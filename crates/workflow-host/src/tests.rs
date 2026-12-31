//! The driver against real step processes' files and a guest that runs natively: the SDK is the one
//! a wasm guest links, and only the engine between them is left out.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use letibot_plugins::Module;
use letibot_testenv::TempDir;
use letibot_tokencore::store::{Store, TodoNeed, TodoStatus};
use letibot_workflow::guest::{Command, Ctx, Error, answer};
use letibot_workflow::{
    CommandResult, ErrorKind, Outcome, Scheduled, SessionResult, Step, StepError,
};
use serde_json::json;

use crate::board::{Board, FINISHED_KEPT, StoreBoard, merge, rows};
use crate::driver::{End, Runner, drive};
use crate::grant::Manifest;
use crate::journal::{Entry, Journal, Record};
use crate::progress::picture;
use crate::run::{New, Run, State, View, list};
use crate::schema::check;
use crate::step::{self, Seen};
use crate::{Proc, write_json};

const MANIFEST: &str = "name = \"t\"\n[grant]\nexec = [\"sh\", \"seq\", \"sleep\"]\n";

/// A guest linked into the test.
struct Native<F>(F);

impl<F: Fn(&[u8]) -> String + Send + Sync> Module for Native<F> {
    fn hooks(&self) -> Vec<String> {
        vec![letibot_workflow::HOOK.into()]
    }
    fn call(&self, _: &str, input: &str) -> Result<Option<String>, String> {
        Ok(Some((self.0)(input.as_bytes())))
    }
    fn fuel(&self) -> u64 {
        0
    }
}

fn guest<F, Fut>(workflow: F) -> Native<impl Fn(&[u8]) -> String + Send + Sync>
where
    F: Fn(Ctx, Vec<String>) -> Fut + Copy + Send + Sync,
    Fut: Future<Output = Result<String, Error>>,
{
    Native(move |input: &[u8]| answer(input, workflow))
}

/// The step runner on a thread instead of in a process.
#[derive(Default)]
struct Threads {
    started: Vec<PathBuf>,
    up: HashMap<PathBuf, JoinHandle<Result<(), String>>>,
}

impl Runner for Threads {
    fn start(&mut self, dir: &Path) -> Result<(), String> {
        self.started.push(dir.to_path_buf());
        let at = dir.to_path_buf();
        let handle = std::thread::spawn(move || step::exec(&at));
        self.up.insert(dir.to_path_buf(), handle);
        Ok(())
    }
    fn up(&mut self, dir: &Path) -> bool {
        self.up.get(dir).is_some_and(|h| !h.is_finished())
    }
}

struct NoBoard;

impl Board for NoBoard {
    fn draw(&self, _: &State, _: &HashMap<String, Proc>) -> Result<(), String> {
        Ok(())
    }
}

fn create(root: &Path) -> Run {
    let new = New {
        module: b"module",
        manifest: MANIFEST,
        args: vec![],
        folder: root,
    };
    Run::create(root, new).expect("a run")
}

fn go(run: &mut Run, module: &dyn Module, runner: &mut Threads) -> End {
    drive(
        run,
        module,
        runner,
        &NoBoard,
        &crate::progress::NoProgress,
        &mut |_| {},
    )
    .expect("the journal is writable")
}

fn sh(script: &str) -> Command {
    Command::new(["sh", "-c", script]).deadline_s(30)
}

fn asked(key: &str, command: &str, idempotent: bool) -> Scheduled {
    let spec = letibot_workflow::CommandSpec {
        argv: vec!["sh".into(), "-c".into(), command.into()],
        cwd: None,
        deadline_s: 30,
        idempotent,
    };
    Scheduled {
        key: key.into(),
        label: key.into(),
        after: vec![],
        step: Step::Command(spec),
    }
}

/// A process that is gone: this box has no pid that high with that start time.
const GONE: Proc = Proc {
    pid: 4_000_000,
    start: 1,
};

/// A run whose driver died after it handed the one step to a runner; `leave` writes what the runner
/// left in the step's directory. Answers the run's id.
fn died_after_dispatch(root: &Path, step: &Scheduled, leave: impl FnOnce(&Path)) -> String {
    let mut run = create(root);
    run.record(Entry::Scheduled(step.clone())).unwrap();
    let spec = step::Spec {
        key: step.key.clone(),
        step: step.step.clone(),
        folder: root.display().to_string(),
    };
    let dir = run.step_dir(0, 1);
    step::prepare(&dir, &spec).unwrap();
    run.record(Entry::Dispatched {
        key: step.key.clone(),
        attempt: 1,
    })
    .unwrap();
    leave(&dir);
    run.id().to_string()
}

const MARK: &str = "echo x >> ran; echo out";

fn marks(root: &Path) -> usize {
    std::fs::read_to_string(root.join("ran")).map_or(0, |t| t.lines().count())
}

async fn mark(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
    ctx.run("mark", sh(MARK)).await?.text()
}

async fn mark_again(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
    ctx.run("mark", sh(MARK).idempotent()).await?.text()
}

async fn fan(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
    let top = ctx.run("top", sh("echo a")).await?.text()?;
    let both = ctx
        .all(["left", "right"].map(|side| ctx.run(side, sh(&format!("echo {top}-{side}")))))
        .await;
    let both: Vec<String> = both
        .into_iter()
        .map(|r| r?.text())
        .collect::<Result<_, Error>>()?;
    ctx.run("bottom", sh(&format!("echo {}", both.join("+"))))
        .await?
        .text()
}

#[test]
fn a_workflow_runs_to_its_result_and_every_step_is_announced_before_it_runs() {
    let root = TempDir::new("wf-fan");
    let mut run = create(root.path());
    let end = go(&mut run, &guest(fan), &mut Threads::default());
    assert_eq!(end, End::Done("a-left+a-right".into()));
    let records = Journal::read(&run.dir.join("journal.ndjson")).unwrap();
    for key in ["top", "left", "right", "bottom"] {
        let at = |want: fn(&Entry, &str) -> bool| {
            records
                .iter()
                .position(|r| want(&r.entry, key))
                .unwrap_or_else(|| panic!("no record for {key}"))
        };
        let scheduled = at(|e, k| matches!(e, Entry::Scheduled(s) if s.key == k));
        let dispatched = at(|e, k| matches!(e, Entry::Dispatched { key, .. } if key == k));
        let outcome = at(|e, k| matches!(e, Entry::Outcome { key, .. } if key == k));
        assert!(scheduled < dispatched && dispatched < outcome, "{key}");
    }
    assert!(matches!(
        records.last().map(|r| &r.entry),
        Some(Entry::Ended(_))
    ));
}

#[test]
fn more_steps_than_run_at_once_all_run() {
    async fn wide(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
        let all = ctx.all((0..20).map(|_| ctx.run("mark", sh(MARK)))).await;
        for ran in all {
            ran?.ok()?;
        }
        Ok("all".into())
    }
    let root = TempDir::new("wf-wide");
    let mut run = create(root.path());
    let end = go(&mut run, &guest(wide), &mut Threads::default());
    assert_eq!(end, End::Done("all".into()));
    assert_eq!(marks(root.path()), 20);
}

#[test]
fn a_step_outside_the_grant_is_refused_and_not_run() {
    async fn outside(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
        ctx.run("touch", Command::new(["touch", "ran"]))
            .await?
            .text()
    }
    let root = TempDir::new("wf-grant");
    let mut run = create(root.path());
    let mut runner = Threads::default();
    let End::Failed(why) = go(&mut run, &guest(outside), &mut runner) else {
        panic!("a refused step the workflow does not handle fails it");
    };
    assert!(why.contains("`touch`") && why.contains("grant"), "{why}");
    assert!(runner.started.is_empty(), "nothing was started");
    assert!(!root.path().join("ran").exists());
}

#[test]
fn a_manifest_with_a_key_this_host_does_not_know_is_refused() {
    let later = "name = \"t\"\n[grant]\nexec = [\"git\"]\nhosts = [\"lab1x2\"]\n";
    let why = Manifest::parse(later).unwrap_err();
    assert!(why.contains("hosts"), "{why}");
    assert!(Manifest::parse("name = \"No Good\"\n").is_err());
}

#[test]
fn a_step_that_ended_while_no_driver_looked_is_not_run_again() {
    let root = TempDir::new("wf-ended");
    let id = died_after_dispatch(root.path(), &asked("mark", MARK, false), |dir| {
        step::exec(dir).unwrap();
    });
    assert_eq!(marks(root.path()), 1);
    let mut run = Run::open(root.path(), &id).unwrap();
    let mut runner = Threads::default();
    assert_eq!(
        go(&mut run, &guest(mark), &mut runner),
        End::Done("out".into())
    );
    assert!(runner.started.is_empty());
    assert_eq!(marks(root.path()), 1);
}

#[test]
fn a_step_announced_and_never_taken_is_started() {
    let root = TempDir::new("wf-untaken");
    let id = died_after_dispatch(root.path(), &asked("mark", MARK, false), |_| {});
    let mut run = Run::open(root.path(), &id).unwrap();
    let end = go(&mut run, &guest(mark), &mut Threads::default());
    assert_eq!(end, End::Done("out".into()));
    assert_eq!(marks(root.path()), 1);
}

#[test]
fn a_lost_step_is_not_run_twice_unless_it_said_it_may_be() {
    let lose = |dir: &Path| write_json(&dir.join("claim.json"), &GONE).unwrap();

    let root = TempDir::new("wf-lost");
    let id = died_after_dispatch(root.path(), &asked("mark", MARK, false), lose);
    let mut run = Run::open(root.path(), &id).unwrap();
    let mut runner = Threads::default();
    let End::Failed(why) = go(&mut run, &guest(mark), &mut runner) else {
        panic!("an unknown outcome the workflow does not handle fails it");
    };
    assert!(why.contains("`mark` outcome unknown"), "{why}");
    assert!(runner.started.is_empty());

    let root = TempDir::new("wf-lost-again");
    let id = died_after_dispatch(root.path(), &asked("mark", MARK, true), lose);
    let mut run = Run::open(root.path(), &id).unwrap();
    let end = go(&mut run, &guest(mark_again), &mut Threads::default());
    assert_eq!(end, End::Done("out".into()));
    assert_eq!(run.state.steps[0].attempts, 2);
}

#[test]
fn of_two_runners_one_does_the_work() {
    let root = TempDir::new("wf-claim");
    let mut run_dir = PathBuf::new();
    died_after_dispatch(root.path(), &asked("mark", MARK, false), |dir| {
        run_dir = dir.to_path_buf();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let dir = dir.to_path_buf();
                std::thread::spawn(move || step::exec(&dir))
            })
            .collect();
        for t in threads {
            let _ = t.join().unwrap();
        }
    });
    assert_eq!(marks(root.path()), 1);
    assert!(matches!(step::look(&run_dir), Seen::Ended(_)));
}

#[test]
fn a_step_past_its_deadline_is_stopped_with_all_it_started() {
    async fn slow(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
        let script = "echo $$ > pid; sleep 300 & sleep 300";
        ctx.run("slow", sh(script).deadline_s(1)).await?.text()
    }
    let root = TempDir::new("wf-deadline");
    let mut run = create(root.path());
    let began = Instant::now();
    let End::Failed(why) = go(&mut run, &guest(slow), &mut Threads::default()) else {
        panic!("a deadline the workflow does not handle fails it");
    };
    assert!(why.contains("deadline"), "{why}");
    assert!(began.elapsed() < Duration::from_secs(60));
    let Some(Outcome::Error(StepError { error, .. })) = &run.state.steps[0].outcome else {
        panic!("{:?}", run.state.steps[0]);
    };
    assert_eq!(*error, ErrorKind::Deadline);
    let pid: u32 = std::fs::read_to_string(root.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!Proc { pid, start: 0 }.alive(), "the shell is gone");
}

#[test]
fn a_run_that_ended_is_answered_from_its_journal() {
    let root = TempDir::new("wf-again");
    let mut run = create(root.path());
    let id = run.id().to_string();
    go(&mut run, &guest(mark), &mut Threads::default());
    drop(run);
    let mut run = Run::open(root.path(), &id).unwrap();
    let end = go(&mut run, &guest(mark), &mut Threads::default());
    assert_eq!(end, End::Done("out".into()));
    assert_eq!(marks(root.path()), 1);
}

#[test]
fn a_replay_that_asks_for_something_else_parks_the_run() {
    let root = TempDir::new("wf-diverged");
    let id = died_after_dispatch(root.path(), &asked("mark", "echo other", false), |_| {});
    let mut run = Run::open(root.path(), &id).unwrap();
    let End::Parked(why) = go(&mut run, &guest(mark), &mut Threads::default()) else {
        panic!("a different request under a recorded key must stop the run");
    };
    assert!(
        why.contains("`mark`") && why.contains("echo other"),
        "{why}"
    );
    let listed = list(root.path());
    let state = listed[0].state.as_ref().unwrap();
    assert!(state.ended.is_none() && state.parked.is_some());
    let row = &rows(state, &HashMap::new())[0];
    assert_ne!(row.status, TodoStatus::Completed, "a parked run is open");
}

#[test]
fn a_history_past_what_a_module_takes_parks_the_run() {
    async fn loud(ctx: Ctx, _: Vec<String>) -> Result<String, Error> {
        for _ in 0..30 {
            ctx.run("seq", Command::new(["seq", "1", "12000"]))
                .await?
                .ok()?;
        }
        Ok("quiet".into())
    }
    let root = TempDir::new("wf-loud");
    let mut run = create(root.path());
    let End::Parked(why) = go(&mut run, &guest(loud), &mut Threads::default()) else {
        panic!("30 times 58 KiB does not fit in 1 MiB");
    };
    assert!(why.contains("history"), "{why}");
}

#[test]
fn one_process_drives_a_run_and_it_keeps_the_module_it_started_with() {
    let root = TempDir::new("wf-lock");
    let run = create(root.path());
    let id = run.id().to_string();
    let Err(why) = Run::open(root.path(), &id) else {
        panic!("a second driver was let in");
    };
    assert!(why.contains("another process"), "{why}");
    let module = run.dir.join("module.wasm");
    drop(run);
    assert!(Run::open(root.path(), &id).is_ok());
    std::fs::write(module, b"rebuilt").unwrap();
    assert!(Run::open(root.path(), &id).is_err());
    assert!(Run::open(root.path(), "../runs").is_err());
}

/// A driver that dies while it starts a step leaves its lock with the child for a moment.
#[test]
fn a_lock_that_is_about_to_go_is_waited_for() {
    let root = TempDir::new("wf-lock-late");
    let run = create(root.path());
    let id = run.id().to_string();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(run);
    });
    assert!(Run::open(root.path(), &id).is_ok());
    late.join().unwrap();
}

/// A watcher is not a driver. It reads a run whose lock another process holds, folds what the
/// journal has so far, and leaves every byte where it was - including the half line the driver is in
/// the middle of. A listing reads the same way, so `ls` sees a run that is going.
#[test]
fn a_run_is_read_without_the_lock_and_without_writing() {
    let root = TempDir::new("wf-peek");
    let mut run = create(root.path());
    run.record(Entry::Scheduled(asked("mark", MARK, false)))
        .unwrap();
    let id = run.id().to_string();
    let journal = run.dir.join("journal.ndjson");
    // What the driver is in the middle of writing when the reader arrives.
    let torn = format!(
        "{}{{\"seq\":2,\"at_ms\":5,\"en",
        std::fs::read_to_string(&journal).unwrap()
    );
    std::fs::write(&journal, &torn).unwrap();

    let view = View::peek(root.path(), &id).expect("a reader does not ask for the driver's lock");
    assert_eq!(view.id(), id);
    assert_eq!(view.manifest.name, "t");
    assert_eq!(
        view.state.steps.len(),
        1,
        "the torn tail is left out, not fatal"
    );
    assert_eq!(view.state.ended, None);
    // Nothing was written: the half line is still there for the driver to finish, and no `resumed`
    // went behind it.
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), torn);
    // The lock is still the driver's, and only its.
    assert!(Run::open(root.path(), &id).is_err());
    assert!(
        list(root.path())[0].state.is_ok(),
        "a listing reads a run that is going"
    );
    assert!(
        View::peek(root.path(), "wf-t-0").is_err(),
        "no run of that name"
    );
}

#[test]
fn a_torn_last_line_is_cut_off_and_a_bad_line_is_not_skipped() {
    let root = TempDir::new("wf-torn");
    let mut run = create(root.path());
    run.record(Entry::Scheduled(asked("mark", MARK, false)))
        .unwrap();
    let path = run.dir.join("journal.ndjson");
    drop(run);
    let whole = std::fs::read(&path).unwrap();
    let mut torn = whole.clone();
    torn.extend_from_slice(b"{\"seq\":2,\"at_ms\":5,\"en");
    std::fs::write(&path, &torn).unwrap();
    let (mut journal, records) = Journal::open(&path).unwrap();
    assert_eq!(records.len(), 2);
    journal
        .append(Entry::Parked { why: "x".into() })
        .expect("the next record goes on after the last whole one");
    let seqs: Vec<u64> = Journal::read(&path)
        .unwrap()
        .iter()
        .map(|r| r.seq)
        .collect();
    assert_eq!(seqs, vec![0, 1, 2]);

    let mut bad = b"not json\n".to_vec();
    bad.extend_from_slice(&whole);
    std::fs::write(&path, &bad).unwrap();
    assert!(Journal::open(&path).is_err());
    // A record taken out of the middle is a gap in the numbers.
    let gap: Vec<u8> = whole
        .split_inclusive(|b| *b == b'\n')
        .nth(1)
        .unwrap()
        .into();
    std::fs::write(&path, gap).unwrap();
    assert!(Journal::open(&path).is_err());
}

fn state_with(run: &str, entries: Vec<Entry>) -> State {
    let started = crate::journal::Started {
        run: run.into(),
        workflow: "t".into(),
        module_sha256: String::new(),
        manifest_sha256: String::new(),
        args: vec![],
        folder: "/".into(),
        driver: Proc { pid: 7, start: 9 },
    };
    let records: Vec<Record> = std::iter::once(Entry::Started(started))
        .chain(entries)
        .enumerate()
        .map(|(i, entry)| Record {
            seq: i as u64,
            at_ms: i as u64,
            entry,
        })
        .collect();
    State::of(&records).unwrap()
}

#[test]
fn a_run_is_drawn_as_rows_with_its_edges_and_its_processes() {
    let mut second = asked("push", "true", false);
    second.after = vec!["build".into()];
    let state = state_with(
        "wf-t-1",
        vec![
            Entry::Scheduled(asked("build", "true", false)),
            Entry::Dispatched {
                key: "build".into(),
                attempt: 1,
            },
            Entry::Outcome {
                key: "build".into(),
                outcome: Outcome::Error(StepError {
                    error: ErrorKind::Deadline,
                    why: "too\nslow".into(),
                }),
            },
            Entry::Scheduled(second),
            Entry::Dispatched {
                key: "push".into(),
                attempt: 1,
            },
        ],
    );
    let running = HashMap::from([("push".to_string(), Proc { pid: 40, start: 41 })]);
    let drawn = rows(&state, &running);
    let words: Vec<&str> = drawn.iter().map(|r| r.content.as_str()).collect();
    assert_eq!(
        words,
        vec![
            "wf-t-1: t",
            "wf-t-1 / build — stopped at its deadline: too slow",
            "wf-t-1 / push",
        ]
    );
    let statuses: Vec<TodoStatus> = drawn.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        vec![
            TodoStatus::InProgress,
            TodoStatus::Completed,
            TodoStatus::InProgress
        ]
    );
    assert_eq!(drawn[0].needs, vec![TodoNeed::Pid { pid: 7, start: 9 }]);
    assert_eq!(
        drawn[2].needs,
        vec![
            TodoNeed::Row {
                content: words[1].to_string()
            },
            TodoNeed::Pid { pid: 40, start: 41 },
        ],
        "the edge names the other row by the words it has now"
    );
}

#[test]
fn finished_runs_age_off_the_board_and_an_open_one_stays() {
    let done = || {
        vec![Entry::Ended(crate::journal::Ended::Done {
            result: "x".into(),
        })]
    };
    let none = HashMap::new();
    let mut board = rows(&state_with("wf-open-0", vec![]), &none);
    for i in 0..FINISHED_KEPT + 3 {
        let id = format!("wf-t-{i}");
        board = merge(board, &id, rows(&state_with(&id, done()), &none));
    }
    assert_eq!(board.len(), FINISHED_KEPT + 1);
    assert!(board[0].content.starts_with("wf-t-12:"));
    assert!(board.iter().any(|r| r.content == "wf-open-0: t"));
    assert!(!board.iter().any(|r| r.content.starts_with("wf-t-2:")));
}

#[test]
fn a_run_reaches_the_boxs_store_beside_the_other_runs() {
    let data = TempDir::new("wf-store");
    let store = Store::open_set(data.path(), "000000000000").unwrap();
    let root = crate::root_in(data.path());
    let board = StoreBoard::new(data.path().to_path_buf(), "box1");
    for _ in 0..2 {
        let new = New {
            module: b"module",
            manifest: MANIFEST,
            args: vec![],
            folder: data.path(),
        };
        let mut run = Run::create(&root, new).unwrap();
        let end = drive(
            &mut run,
            &guest(mark),
            &mut Threads::default(),
            &board,
            &crate::progress::NoProgress,
            &mut |line| assert!(!line.contains("board"), "{line}"),
        );
        assert_eq!(end, Ok(End::Done("out".into())));
    }
    let drawn = store.seat_todos("box1/workflows").unwrap();
    assert_eq!(drawn.len(), 4, "{drawn:?}");
    assert!(drawn.iter().all(|r| r.status == TodoStatus::Completed));
}

fn session(prompt: &str) -> Step {
    Step::Session(letibot_workflow::SessionSpec {
        prompt: prompt.into(),
        schema: None,
        model: None,
        cwd: None,
        deadline_s: 60,
    })
}

fn named(mut step: Step, model: &str) -> Step {
    if let Step::Session(s) = &mut step {
        s.model = Some(model.into());
    }
    step
}

#[test]
fn a_session_needs_the_grant_and_only_a_model_the_grant_names() {
    // No `[grant] session` at all: no session runs, whatever else the manifest says.
    let none = Manifest::parse(MANIFEST).unwrap();
    let why = none.grant.refusal(&session("read the branch")).unwrap();
    assert!(why.contains("[grant] session"), "{why}");

    // Present and empty: the box's own default may answer, and a named model may not.
    let default = Manifest::parse("name = \"t\"\n[grant]\nsession = []\n").unwrap();
    assert_eq!(default.grant.refusal(&session("read the branch")), None);
    let why = default
        .grant
        .refusal(&named(session("read the branch"), "glm"))
        .unwrap();
    assert!(why.contains("glm") && why.contains("default"), "{why}");

    // A model the grant names answers.
    let allowed = Manifest::parse("name = \"t\"\n[grant]\nsession = [\"glm\"]\n").unwrap();
    assert_eq!(allowed.grant.refusal(&named(session("read"), "glm")), None);
    // A brief is not optional, and neither is the clock.
    let blank = Manifest::parse("name = \"t\"\n[grant]\nsession = [\"glm\"]\n").unwrap();
    assert!(
        blank
            .grant
            .refusal(&session("  "))
            .unwrap()
            .contains("brief")
    );
    let forever = {
        let mut s = session("read");
        if let Step::Session(s) = &mut s {
            s.deadline_s = 0;
        }
        s
    };
    assert!(
        blank
            .grant
            .refusal(&forever)
            .unwrap()
            .contains("deadline_s")
    );
}

#[test]
fn a_progress_file_is_one_file_name_in_the_runs_own_folder() {
    let ok = Manifest::parse("name = \"t\"\n[grant]\nprogress = \"progress.json\"\n").unwrap();
    assert_eq!(ok.grant.progress.as_deref(), Some("progress.json"));
    for name in ["", "../progress.json", "a/b.json", "a b.json"] {
        let why =
            Manifest::parse(&format!("name = \"t\"\n[grant]\nprogress = {name:?}\n")).unwrap_err();
        assert!(why.contains("progress"), "{name:?}: {why}");
    }
}

#[test]
fn a_picture_says_where_each_node_of_the_run_stands() {
    let triage = Scheduled {
        key: "triage".into(),
        label: "triage".into(),
        after: vec![],
        step: named(session("read the branch"), "glm"),
    };
    let state = state_with(
        "wf-t-1",
        vec![
            Entry::Scheduled(asked("build", "true", false)),
            Entry::Dispatched {
                key: "build".into(),
                attempt: 1,
            },
            Entry::Scheduled(triage),
            Entry::Outcome {
                key: "build".into(),
                outcome: Outcome::Command(CommandResult {
                    exit: 0,
                    stdout: String::new(),
                    truncated: false,
                    stderr_tail: String::new(),
                    elapsed_ms: 12,
                }),
            },
            Entry::Outcome {
                key: "triage".into(),
                outcome: Outcome::Session(SessionResult {
                    session: "s-17".into(),
                    model: "glm".into(),
                    answer: json!({"verdict": "keep"}),
                    elapsed_ms: 4200,
                }),
            },
        ],
    );
    let doc = picture(&state, "lab1x2");
    assert_eq!(doc["run"], json!("wf-t-1"));
    assert_eq!(doc["box"], json!("lab1x2"));
    assert_eq!(doc["state"], json!("running"));
    assert!(doc.get("why").is_none(), "{doc}");
    let nodes = doc["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{doc}");
    assert_eq!(nodes[0]["kind"], json!("command"));
    assert_eq!(nodes[0]["state"], json!("done"));
    assert_eq!(nodes[0]["last_line"], json!("exit 0 after 12 ms"));
    // The record's own time, not the moment the picture was drawn.
    assert_eq!(nodes[0]["updated_ms"], json!(4));
    assert_eq!(nodes[1]["kind"], json!("session"));
    assert_eq!(nodes[1]["state"], json!("done"));
    assert_eq!(nodes[1]["session"], json!("s-17"));
    assert_eq!(nodes[1]["model"], json!("glm"));
    assert_eq!(nodes[1]["last_line"], json!(r#"{"verdict":"keep"}"#));
    assert_eq!(nodes[1]["updated_ms"], json!(5));
}

#[test]
fn a_picture_of_a_run_that_has_not_ended_says_so_and_a_parked_one_says_why() {
    let doc = picture(&state_with("wf-open", vec![]), "box");
    assert_eq!(doc["state"], json!("running"));
    let doc = picture(
        &state_with(
            "wf-parked",
            vec![Entry::Parked {
                why: "no door".into(),
            }],
        ),
        "box",
    );
    assert_eq!(doc["state"], json!("parked"));
    assert_eq!(doc["why"], json!("no door"));
    let doc = picture(
        &state_with(
            "wf-failed",
            vec![Entry::Ended(crate::journal::Ended::Failed {
                why: "the module said no".into(),
            })],
        ),
        "box",
    );
    assert_eq!(doc["state"], json!("failed"));
    assert_eq!(doc["why"], json!("the module said no"));

    // A step that was asked for and never dispatched is queued, not running.
    let doc = picture(
        &state_with(
            "wf-queued",
            vec![Entry::Scheduled(asked("m", "true", false))],
        ),
        "box",
    );
    assert_eq!(doc["nodes"][0]["state"], json!("queued"));
    let doc = picture(
        &state_with(
            "wf-running",
            vec![
                Entry::Scheduled(asked("m", "true", false)),
                Entry::Dispatched {
                    key: "m".into(),
                    attempt: 1,
                },
            ],
        ),
        "box",
    );
    assert_eq!(doc["nodes"][0]["state"], json!("running"));
    // An error is a failed node, with its words.
    let doc = picture(
        &state_with(
            "wf-error",
            vec![
                Entry::Scheduled(session_asked("triage")),
                Entry::Outcome {
                    key: "triage".into(),
                    outcome: Outcome::Error(StepError {
                        error: ErrorKind::BadAnswer,
                        why: "the answer is not JSON".into(),
                    }),
                },
            ],
        ),
        "box",
    );
    assert_eq!(doc["nodes"][0]["state"], json!("failed"));
    assert_eq!(
        doc["nodes"][0]["last_line"],
        json!("answered the wrong shape: the answer is not JSON")
    );
}

fn session_asked(key: &str) -> Scheduled {
    Scheduled {
        key: key.into(),
        label: key.into(),
        after: vec![],
        step: session(key),
    }
}

#[test]
fn an_answer_is_checked_against_the_shape_the_step_asked_for() {
    let schema = json!({
        "type": "object",
        "required": ["verdict"],
        "properties": {
            "verdict": { "type": "string", "enum": ["keep", "drop"] },
            "note": { "type": ["string", "null"] },
        },
    });
    assert!(check(&json!({"verdict": "keep"}), &schema).is_ok());
    assert!(check(&json!({"verdict": "keep", "note": null}), &schema).is_ok());
    let why = check(&json!({"verdict": "maybe"}), &schema).unwrap_err();
    assert!(
        why.contains("the answer.verdict") && why.contains("allows"),
        "{why}"
    );
    let why = check(&json!({"note": "x"}), &schema).unwrap_err();
    assert!(
        why.contains("the answer.verdict") && why.contains("missing"),
        "{why}"
    );

    // A list of the same shape, with the element's path in the message.
    let list = json!({
        "type": "array",
        "items": { "type": "object", "required": ["id"], "properties": { "id": { "type": "integer" } } },
    });
    assert!(check(&json!([{"id": 1}, {"id": 2}]), &list).is_ok());
    let why = check(&json!([{"id": 1}, {"id": "x"}]), &list).unwrap_err();
    assert!(why.contains("the answer[1].id"), "{why}");

    // A keyword this host does not check refuses the schema instead of being skipped past.
    let why = check(&json!({}), &json!({"anyOf": [{ "type": "object" }]})).unwrap_err();
    assert!(why.contains("anyOf"), "{why}");
    // `description` is documentation, and is allowed anywhere.
    assert!(
        check(
            &json!("x"),
            &json!({"type": "string", "description": "a word"})
        )
        .is_ok()
    );
    // A type name that is not one is a typo, and a typo that always passes is the worst kind.
    assert!(check(&json!(1), &json!({"type": "int"})).is_err());
}

#[test]
fn a_schema_that_points_at_its_own_definitions_is_checked_through_the_point() {
    // The branch ledger writes its review shape this way: a `$ref` to the verdict list in the same
    // document, and `additionalProperties: false` so a field nobody declared is not quietly taken.
    let doc = json!({
        "$defs": {
            "verdict": { "enum": ["landed", "superseded", "keep", "salvage", "drop"] },
            "review": {
                "type": "object",
                "required": ["verdict", "reason", "evidence"],
                "properties": {
                    "verdict": { "$ref": "#/$defs/verdict" },
                    "reason": { "type": "string" },
                    "evidence": { "type": "string" },
                },
                "additionalProperties": false,
            },
        },
    });
    // The shape is the document: a `$ref` names a definition in the same file, so the check starts
    // at the root that holds `$defs` and walks to the definition through the point. A sub-document
    // handed over on its own would carry a pointer to somewhere it cannot see.
    let review = json!({ "$defs": doc["$defs"].clone(), "$ref": "#/$defs/review" });
    assert!(
        check(
            &json!({"verdict": "landed", "reason": "it is on main", "evidence": "git log -1 1a2b3c4"}),
            &review
        )
        .is_ok()
    );
    let why = check(
        &json!({"verdict": "merged", "reason": "x", "evidence": "y"}),
        &review,
    )
    .unwrap_err();
    assert!(
        why.contains("the answer.verdict") && why.contains("not one of"),
        "{why}"
    );
    // A field the schema does not declare is refused, not ignored: `confidence` would otherwise
    // travel into the ledger as a review field nobody defined.
    let why = check(
        &json!({"verdict": "keep", "reason": "x", "evidence": "y", "confidence": 0.9}),
        &review,
    )
    .unwrap_err();
    assert!(why.contains("the answer.confidence"), "{why}");

    // A `$ref` to nothing in the document is the schema's own fault, and is said as that rather
    // than passing a value that was never described.
    let why = check(&json!(1), &json!({"$ref": "#/$defs/nope"})).unwrap_err();
    assert!(why.contains("names nothing"), "{why}");
    // A `$ref` to another file would mean fetching, which this host does not do inside a check.
    let why = check(&json!(1), &json!({"$ref": "other.schema.json#/x"})).unwrap_err();
    assert!(why.contains("names nothing"), "{why}");
    // And a definition the pointer walks to is checked, not skipped: the same verdict list, and
    // the same refusal of a field nobody declared, seen through the point.
    let why = check(
        &json!({"verdict": "landed", "reason": "x", "evidence": "y", "confidence": 0.9}),
        &review,
    )
    .unwrap_err();
    assert!(why.contains("the answer.confidence"), "{why}");
}
