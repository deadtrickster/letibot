//! The bound a workflow asks for is the bound it gets: sessions asked in batches of two never
//! overlap with the next batch, and the host does not fan a batch out wider than the guest named.
//!
//! The engine is a script that writes down when it was running, so the bound is read from what
//! actually ran rather than from what the driver intended. No model is asked anything.
//!
//! One test in this file: the launcher is named in the environment, which the whole process shares,
//! so a second test running beside it would read the first one's launcher.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use letibot_plugins::Module;
use letibot_testenv::TempDir;
use letibot_workflow::guest::{Ctx, Error, Session, answer};
use serde_json::json;

use letibot_workflow_host::Proc;
use letibot_workflow_host::board::Board;
use letibot_workflow_host::driver::{End, Runner, drive};
use letibot_workflow_host::progress::NoProgress;
use letibot_workflow_host::run::{New, Run, State};
use letibot_workflow_host::step;

const MANIFEST: &str = "name = \"bound\"\n[grant]\nsession = [\"glm\"]\n";

/// What every session answers, and the shape it is checked in.
fn verdict() -> serde_json::Value {
    json!({
        "type": "object",
        "required": ["verdict"],
        "properties": { "verdict": { "type": "string" } },
    })
}

/// The guest: `rows` sessions, `at_once` of them at a time — a batch is awaited before the next is
/// asked for, which is what makes `at_once` a bound rather than a wish.
async fn bounded(ctx: Ctx, args: Vec<String>) -> Result<String, Error> {
    let wrong = |e: std::num::ParseIntError| Error::Own(e.to_string());
    let rows: usize = args
        .first()
        .ok_or_else(|| Error::Own("no number of rows".into()))?
        .parse()
        .map_err(wrong)?;
    let at_once: usize = args
        .get(1)
        .ok_or_else(|| Error::Own("no bound".into()))?
        .parse()
        .map_err(wrong)?;
    let all: Vec<usize> = (0..rows).collect();
    let mut done = 0;
    for batch in all.chunks(at_once) {
        let got = ctx
            .all(batch.iter().map(|n| {
                ctx.session(
                    format!("row {n}"),
                    Session::new(format!("read row {n}"))
                        .model("glm")
                        .answer(verdict())
                        .deadline_s(120),
                )
            }))
            .await;
        done += got.iter().filter(|a| a.is_ok()).count();
    }
    Ok(done.to_string())
}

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

struct NoBoard;

impl Board for NoBoard {
    fn draw(&self, _: &State, _: &HashMap<String, Proc>) -> Result<(), String> {
        Ok(())
    }
}

/// The step runner on a thread instead of in a process.
#[derive(Default)]
struct Threads {
    up: HashMap<PathBuf, JoinHandle<Result<(), String>>>,
}

impl Runner for Threads {
    fn start(&mut self, dir: &Path) -> Result<(), String> {
        let at = dir.to_path_buf();
        self.up.insert(
            dir.to_path_buf(),
            std::thread::spawn(move || step::exec(&at)),
        );
        Ok(())
    }
    fn up(&mut self, dir: &Path) -> bool {
        self.up.get(dir).is_some_and(|h| !h.is_finished())
    }
}

/// The launcher the steps run instead of `letibot`: it writes down that it began, holds for a
/// second so two of them are provably running together, then answers.
fn launcher(dir: &Path, log: &Path) -> PathBuf {
    let stub = dir.join("launcher");
    let script = format!(
        "#!/bin/sh\necho \"start $$\" >> '{}'\nsleep 1\necho \"end $$\" >> '{}'\nprintf \
         '{{\"verdict\":\"keep\"}}\\n'\n",
        log.display(),
        log.display()
    );
    std::fs::write(&stub, script).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    stub
}

#[test]
fn a_workflow_that_asks_its_sessions_two_at_a_time_never_has_three_running() {
    let root = TempDir::new("wf-bound");
    let log = root.path().join("log");
    // SAFETY: this test binary has one test, so nothing else reads or writes LETIBOT_LAUNCHER while
    // it is set, and the steps that read it run on this test's own threads.
    unsafe {
        std::env::set_var("LETIBOT_LAUNCHER", launcher(root.path(), &log));
    }
    let module = Native(|input: &[u8]| answer(input, bounded));
    let mut run = Run::create(
        root.path(),
        New {
            module: b"module",
            manifest: MANIFEST,
            args: vec!["5".into(), "2".into()],
            folder: root.path(),
        },
    )
    .unwrap();
    let end = drive(
        &mut run,
        &module,
        &mut Threads::default(),
        &NoBoard,
        &NoProgress,
        &mut |_| {},
    )
    .expect("the journal is writable");
    assert_eq!(end, End::Done(json!("5")), "{end:?}");

    // What actually ran: five sessions, two of them at a time at the most, and none left over.
    let text = std::fs::read_to_string(&log).unwrap();
    let (mut live, mut peak) = (0usize, 0usize);
    for line in text.lines() {
        live += usize::from(line.starts_with("start"));
        live -= usize::from(line.starts_with("end"));
        peak = peak.max(live);
    }
    assert_eq!(live, 0, "every session ended: {text}");
    assert_eq!(text.matches("start").count(), 5, "{text}");
    assert_eq!(peak, 2, "two at a time, never three: {text}");
    // The bound is the journal's too: five session steps, none of them asked twice.
    assert_eq!(run.state.steps.len(), 5);
    assert!(
        run.state.steps.iter().all(|s| s.attempts == 1),
        "{:?}",
        run.state
            .steps
            .iter()
            .map(|s| s.attempts)
            .collect::<Vec<_>>()
    );
}
