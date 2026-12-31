//! A session step against a launcher that is a script: what it prints is the step's answer, the
//! summary it writes names the session that answered, and an answer that is not the shape the step
//! asked for is a journaled error rather than a value the workflow has to re-check.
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
use letibot_workflow::{ErrorKind, Outcome};
use serde_json::Value;

use letibot_workflow_host::Proc;
use letibot_workflow_host::board::Board;
use letibot_workflow_host::driver::{End, Runner, drive};
use letibot_workflow_host::progress::{FileProgress, NoProgress, Progress};
use letibot_workflow_host::run::{New, Run, State};
use letibot_workflow_host::step;

const MANIFEST: &str =
    "name = \"triage\"\n[grant]\nsession = [\"glm\"]\nprogress = \"progress.json\"\n";

/// The shape the step asks the session to answer in. The same words on every replay: a step that
/// changed between calls is a parked run, not a new step.
fn verdict() -> Value {
    serde_json::json!({
        "type": "object",
        "required": ["verdict"],
        "properties": { "verdict": { "type": "string", "enum": ["keep", "drop"] } },
    })
}

/// The guest: one session step, and its answer as the run's result, with the session's own id in
/// front of it so a person reading the result can open the session that gave it.
async fn triage(ctx: Ctx, args: Vec<String>) -> Result<String, Error> {
    let asked = Session::new(args.join(" "))
        .model("glm")
        .answer(verdict())
        .deadline_s(60);
    let answered = ctx.session("triage", asked).await?;
    Ok(format!("{} {}", answered.session(), answered.text()))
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

/// The step runner on a thread instead of in a process, as the driver's own tests do.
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

/// The launcher the step runs instead of `letibot`: it records the words it was given, writes the
/// summary a one-shot writes, and prints whatever is in `answer` when it is asked.
fn launcher(dir: &Path) -> PathBuf {
    let stub = dir.join("launcher");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > {dir}/argv\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --summary-json ]; then\n    printf '{{\"schema\":1,\"session\":\"s-stub-1\",\"status\":0}}\\n' > \"$2\"\n    shift 2\n  else\n    shift\n  fi\ndone\ncat {dir}/answer\n",
        dir = dir.display()
    );
    std::fs::write(&stub, script).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    stub
}

fn create(root: &Path) -> Run {
    Run::create(
        root,
        New {
            module: b"module",
            manifest: MANIFEST,
            args: vec!["read the branch".into()],
            folder: root,
        },
    )
    .unwrap()
}

/// What the stub launcher prints when the step asks it for a session.
fn say(root: &Path, text: &str) {
    std::fs::write(root.join("answer"), text).unwrap();
}

#[test]
fn a_session_step_answers_with_what_the_session_printed() {
    let root = TempDir::new("wf-session");
    // SAFETY: this test binary has one test, so nothing else reads or writes LETIBOT_LAUNCHER while
    // it is set, and the steps that read it run on this test's own threads.
    unsafe {
        std::env::set_var("LETIBOT_LAUNCHER", launcher(root.path()));
    }
    let module = Native(|input: &[u8]| answer(input, triage));
    let ask = |run: &mut Run, progress: &dyn Progress| {
        drive(
            run,
            &module,
            &mut Threads::default(),
            &NoBoard,
            progress,
            &mut |_| {},
        )
        .expect("the journal is writable")
    };

    // The answer is the shape the step asked for.
    say(root.path(), "{\"verdict\":\"keep\"}\n");
    let mut run = create(root.path());
    // The writer is `Option<FileProgress>`: a run with no picture is a `None`.
    let picture = Some(FileProgress::new(&run.dir, "progress.json", "box1"));
    let End::Done(result) = ask(&mut run, &picture) else {
        panic!("{:?}", run.state.steps[0]);
    };
    assert_eq!(result, serde_json::json!("s-stub-1 {\"verdict\":\"keep\"}"));
    let outcome = run.state.steps[0].outcome.clone().unwrap();
    let Outcome::Session(answered) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(answered.session, "s-stub-1", "from the summary it wrote");
    assert_eq!(answered.model, "glm", "what the step asked for");
    assert_eq!(answered.answer, serde_json::json!({"verdict": "keep"}));

    // What the launcher was given: the model, where its summary goes, and the brief after `--`.
    let argv = std::fs::read_to_string(root.path().join("argv")).unwrap();
    assert!(argv.contains("--model\nglm\n"), "{argv}");
    assert!(argv.contains("--summary-json\n"), "{argv}");
    assert!(argv.contains("--\nread the branch\n"), "{argv}");

    // And the run's own picture says which session answered, and with what.
    let drawn: Value =
        serde_json::from_str(&std::fs::read_to_string(run.dir.join("progress.json")).unwrap())
            .unwrap();
    assert_eq!(drawn["state"], serde_json::json!("done"));
    let node = &drawn["nodes"][0];
    assert_eq!(node["kind"], serde_json::json!("session"));
    assert_eq!(node["state"], serde_json::json!("done"));
    assert_eq!(node["session"], serde_json::json!("s-stub-1"));
    assert_eq!(node["model"], serde_json::json!("glm"));

    // Words, not JSON: the step says so, the workflow fails on it, and the session's words are kept
    // where the step ran for a person to read.
    say(root.path(), "I looked at the branch and it looks fine.\n");
    let mut run = create(root.path());
    let End::Failed(why) = ask(&mut run, &NoProgress) else {
        panic!("{:?}", run.state.steps[0]);
    };
    assert!(
        why.contains("answered the wrong shape") && why.contains("not JSON"),
        "{why}"
    );
    let kept = std::fs::read_to_string(run.step_dir(0, 1).join("answer")).unwrap();
    assert!(kept.contains("looks fine"), "{kept}");
    // The session ran, so it is not asked again: a second one would do the work and pay for it.
    assert_eq!(run.state.steps[0].attempts, 1);

    // JSON, but not the shape the step asked for.
    say(root.path(), "{\"verdict\":\"maybe\"}\n");
    let mut run = create(root.path());
    let End::Failed(why) = ask(&mut run, &NoProgress) else {
        panic!("{:?}", run.state.steps[0]);
    };
    assert!(why.contains("the answer.verdict"), "{why}");
    let Some(Outcome::Error(step)) = &run.state.steps[0].outcome else {
        panic!("{:?}", run.state.steps[0]);
    };
    assert_eq!(step.error, ErrorKind::BadAnswer);
    // The journal holds the shape's own words; what the workflow failed on is those with the key
    // and the kind in front of them.
    assert!(why.ends_with(&step.why), "{why} / {}", step.why);
}
