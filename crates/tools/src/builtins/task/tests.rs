use super::*;

/// A runner that answers immediately: `start` records what it was asked and
/// `collect` hands the same sentence back, so the tests are about the tool's
/// own shape and not about threads.
#[derive(Default)]
struct Echo {
    answers: std::sync::Mutex<Vec<(String, String)>>,
}

impl TaskRunner for Echo {
    fn start(&self, prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        let mut a = self.answers.lock().unwrap();
        let handle = format!("sub-{}", a.len() + 1);
        a.push((
            handle.clone(),
            format!(
                "{} [{}] @{}: {prompt}",
                spec.role,
                spec.downgrade.describe(),
                spec.placement.as_str()
            ),
        ));
        Ok(handle)
    }

    fn collect(&self, handle: &str, _timeout: std::time::Duration) -> TaskStatus {
        match self
            .answers
            .lock()
            .unwrap()
            .iter()
            .find(|(h, _)| h == handle)
        {
            Some((_, answer)) => TaskStatus::Done {
                answer: answer.clone(),
                child: None,
            },
            None => TaskStatus::Unknown,
        }
    }

    fn started(&self) -> Vec<String> {
        self.answers
            .lock()
            .unwrap()
            .iter()
            .map(|(h, _)| h.clone())
            .collect()
    }
}

fn spec(role: &str) -> TaskSpec {
    TaskSpec {
        role: role.into(),
        ..Default::default()
    }
}

/// A correction reaches the runner, and a refusal is not an `Ok`: the whole value of
/// `task_message` is that a parent cannot be told its child was corrected when it was not.
#[test]
fn a_message_reaches_the_runner_and_a_refusal_is_not_an_ok() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// Records what it was asked to say; refuses one handle by name.
    struct Steerable(std::sync::Mutex<Vec<(String, String)>>);

    impl TaskRunner for Steerable {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn send(&self, handle: &str, text: &str) -> Result<String, String> {
            if handle == "sub-finished" {
                return Err("`sub-finished` is not running a turn".into());
            }
            self.0
                .lock()
                .unwrap()
                .push((handle.to_string(), text.to_string()));
            Ok(format!("`{handle}` was told"))
        }
    }

    let runner = Arc::new(Steerable(std::sync::Mutex::new(Vec::new())));
    let mut reg = Registry::new();
    reg.register(Box::new(TaskMessageTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let call = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_message".into(),
                arguments: args.into(),
            },
            sink,
        )
    };

    let said = call(
        &mut rt,
        &mut sink,
        r#"{"task": "sub-1", "text": "stop and report what you have"}"#,
    );
    assert!(
        matches!(said.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?}",
        said.outcome
    );
    assert_eq!(
        runner.0.lock().unwrap().as_slice(),
        [(
            "sub-1".to_string(),
            "stop and report what you have".to_string()
        )]
    );

    // A child that has already answered is a failure, not a quiet success: a tool must
    // not report a state change that nothing made.
    let missed = call(
        &mut rt,
        &mut sink,
        r#"{"task": "sub-finished", "text": "hello"}"#,
    );
    assert!(
        matches!(
            missed.outcome,
            letibot_transcript::ToolOutcome::Failed { .. }
        ),
        "{:?}",
        missed.outcome
    );
    assert!(
        missed.payload.contains("not running a turn"),
        "{}",
        missed.payload
    );

    // Both arguments are required, and the miss says which one.
    let missing = call(&mut rt, &mut sink, r#"{"task": "sub-1"}"#);
    assert!(missing.payload.contains("`text`"), "{}", missing.payload);

    // And the default a session with no runner gets refuses by name.
    let why = NoTaskRunner.send("sub-1", "x").unwrap_err();
    assert!(why.contains("cannot message"), "{why}");
}

/// The call returns while the child is still working: a round's calls run in order on one thread,
/// so a `task` that waited held every call behind it for as long as the child lived.
/// A watched child is looked at, not waited on, since the daemon delivers its answer as a turn.
#[test]
fn a_watched_subagent_is_not_waited_on() {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// A child that finishes when told, and that writes down the longest wait anybody asked
    /// of it - the fact "held the floor" is about, read without a clock.
    struct Gate {
        done: Arc<AtomicBool>,
        longest_wait: Arc<std::sync::Mutex<std::time::Duration>>,
    }
    impl TaskRunner for Gate {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-w".into())
        }
        fn collect(&self, _h: &str, timeout: std::time::Duration) -> TaskStatus {
            {
                let mut l = self.longest_wait.lock().unwrap();
                *l = (*l).max(timeout);
            }
            let deadline = std::time::Instant::now() + timeout;
            loop {
                if self.done.load(Ordering::SeqCst) {
                    return TaskStatus::Done {
                        answer: "the child's answer".into(),
                        child: None,
                    };
                }
                if std::time::Instant::now() >= deadline {
                    return TaskStatus::Running {
                        note: None,
                        child: None,
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-w".into()]
        }
    }
    let run = |watched: bool, done: bool| {
        let longest_wait = Arc::new(std::sync::Mutex::new(std::time::Duration::ZERO));
        let runner: Arc<dyn TaskRunner> = Arc::new(Gate {
            done: Arc::new(AtomicBool::new(done)),
            longest_wait: longest_wait.clone(),
        });
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
        let mut rt = crate::runtime::ToolRuntime::new(reg, Box::new(backend));
        let wanted = Arc::new(std::sync::Mutex::new(Vec::new()));
        if watched {
            rt = rt.with_completion_delivered(Arc::new(|j: &str| j == "sub-w"));
            let w = wanted.clone();
            rt = rt.with_completion_wanted(Arc::new(
                move |j: &str, why: crate::runtime::WantedNow| {
                    w.lock().unwrap().push((j.to_string(), why));
                },
            ));
        }
        let started = std::time::Instant::now();
        let r = rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: r#"{"task": "sub-w", "timeout_ms": 400}"#.into(),
            },
            &mut crate::NullToolSink,
        );
        let asked = *longest_wait.lock().unwrap();
        let wanted = wanted.lock().unwrap().clone();
        (r, started.elapsed(), asked, wanted)
    };

    // The watched child was asked for no wait at all - the cause, rather than
    // `elapsed() < 200ms`, which a loaded box trips with the code right.
    let (r, _, asked, wanted) = run(true, false);
    assert_eq!(
        asked,
        std::time::Duration::ZERO,
        "a watched child was waited on for {asked:?}"
    );
    // And the wait told the daemon it wants this one now, so the answer is not held
    // for the next break - which is what "reaches you on its own" promises a waiter.
    assert_eq!(
        wanted,
        [("sub-w".to_string(), crate::runtime::WantedNow::Awaited)]
    );
    assert!(r.payload.contains("nothing to wait for"), "{}", r.payload);
    assert!(r.payload.contains("on its own"), "{}", r.payload);

    let (r, _, _, _) = run(true, true);
    assert!(r.payload.contains("the child's answer"), "{}", r.payload);

    // Unwatched: the wait it asked for, to the deadline.
    // (A LOWER bound is safe on any box: a slow machine only makes it truer.)
    let (r, took, asked, _) = run(false, false);
    assert_eq!(asked, std::time::Duration::from_millis(400));
    assert!(
        took >= std::time::Duration::from_millis(400),
        "an unwatched wait returned early: {took:?}"
    );
    assert!(r.payload.contains("has not answered yet"), "{}", r.payload);
}

/// The three states, through the door the parent has: a working child, an idle one and a wedged
/// one must be tellable apart by what `task_result` answers, and the idle one is the case this is
/// for. Constructed, not waited for: the reading is a value the runner hands back, and no clock.
#[test]
fn task_result_tells_a_working_child_from_an_idle_one_and_a_wedged_one() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// A runner that answers with one reading for as long as it is asked. `None` is the
    /// runner that keeps no record at all, which is every fake and `NoTaskRunner`.
    struct OneReading(Option<RunningChild>);
    impl TaskRunner for OneReading {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-r".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Running {
                note: None,
                child: self.0,
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-r".into()]
        }
    }

    let ask = |child: Option<RunningChild>| {
        let runner: Arc<dyn TaskRunner> = Arc::new(OneReading(child));
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let mut reg = Registry::new();
        reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(backend));
        rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: r#"{"task": "sub-r"}"#.into(),
            },
            &mut crate::NullToolSink,
        )
    };
    // Forty-five minutes old in every case, so the AGE decides nothing and the difference
    // between the answers is only what the child last showed - the whole point.
    let at = |quiet: u64, working: bool| RunningChild {
        age: Duration::from_secs(45 * 60),
        quiet_for: Some(Duration::from_secs(quiet)),
        working,
        unknown: None,
        older_daemon: None,
    };
    let summary = |r: &crate::ToolResult| match &r.outcome {
        letibot_transcript::ToolOutcome::Abstained { reason } => reason.clone(),
        other => panic!("a child whose turn has not ended abstains: {other:?}"),
    };

    // 1. WORKING - a turn in flight and the child's own log moved eight seconds ago.
    let working = ask(Some(at(8, true)));
    assert_eq!(summary(&working), "subagent `sub-r` is working");
    assert!(
        working.payload.contains("a turn is in flight"),
        "{}",
        working.payload
    );
    assert!(
        !working.payload.contains("check whether it is stuck"),
        "a child that is moving is not sent to be looked at: {}",
        working.payload
    );

    // 2. IDLE, which is the case that had no sentence. No turn is in flight and the child
    // is still there: the one door that reaches it is its parent's message, and the answer must
    // say so instead of the sentence that was printed about every child.
    let idle = ask(Some(at(12 * 60, false)));
    assert_eq!(
        summary(&idle),
        "subagent `sub-r` is between turns",
        "the state is named, and it is not *still working*: the whole defect is here"
    );
    assert!(
        idle.payload.contains("between turns") && idle.payload.contains("`task_message`"),
        "and the move a parked child needs is named: {}",
        idle.payload
    );
    assert!(
        !idle.payload.contains("still working"),
        "the sentence this replaces, and the one the operator got three times: {}",
        idle.payload
    );
    assert!(
        !idle.payload.contains("`job_kill`"),
        "a child waiting to be asked is not stuck, and stopping it is not the move: {}",
        idle.payload
    );

    // 3. WEDGED - a turn in flight and nothing out of it for twelve minutes. The same
    // silence as the idle child, and the opposite move: this is the one `job_kill` answers.
    let wedged = ask(Some(at(12 * 60, true)));
    assert_eq!(summary(&wedged), "subagent `sub-r` is quiet");
    assert!(
        wedged.payload.contains("check whether it is stuck")
            && wedged.payload.contains("`job_kill`"),
        "a turn in flight with nothing coming out of it is what a reader is sent to look at: {}",
        wedged.payload
    );
    assert_ne!(
        idle.payload, wedged.payload,
        "idle and wedged must not read the same — they are the two states this whole change is \
             about"
    );

    // And a runner that keeps no reading reads exactly as it did before. This is the tree's
    // rule for a defaulted field: every existing fake, and `NoTaskRunner`, is this case.
    let none = ask(None);
    assert_eq!(summary(&none), "subagent `sub-r` is still working");
    assert!(
        !none.payload.contains("between turns") && !none.payload.contains("`task_message`"),
        "a runner with no reading must not be made to claim one: {}",
        none.payload
    );
}

/// After `job_kill`, both of `task_result`'s doors say STOPPING. A child that has been told
/// to stop and has not ended yet is not running anything that is the work it was started for, and
/// the report's caller could do nothing with the word `running` it was given.
#[test]
fn a_child_that_was_told_to_stop_reads_as_stopping_on_both_doors() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// A child with a turn that was interrupted: still `Running` in the slot, and the runner says
    /// the stop reached it. That is the whole of what `job_kill` leaves behind.
    struct Stopping;
    impl TaskRunner for Stopping {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-stop".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Running {
                note: Some("opening subagent …sub-stop in a firecode VM: copying the tree".into()),
                child: None,
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-stop".into()]
        }
        fn stopping(&self, _h: &str) -> bool {
            true
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Stopping);
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let ask = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, args: &str| {
        rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: args.into(),
            },
            sink,
        )
    };
    // By handle: the headline says stopping, and the body says what the stop means.
    let one = ask(&mut rt, &mut sink, r#"{"task": "sub-stop"}"#);
    let headline = match &one.outcome {
        letibot_transcript::ToolOutcome::Abstained { reason } => reason.clone(),
        other => panic!("a child that has not ended abstains: {other:?}"),
    };
    assert_eq!(headline, "subagent `sub-stop` is stopping");
    assert!(!headline.contains("running"), "{headline}");
    assert!(one.payload.contains("winding down"), "{}", one.payload);
    // And the listing, with no handle: the same word, so a model that lists them reads one answer.
    let all = ask(&mut rt, &mut sink, "{}");
    assert!(all.payload.contains("stopping"), "{}", all.payload);
    assert!(!all.payload.contains(" — running"), "{}", all.payload);
}

#[test]
fn a_child_waiting_on_a_job_says_so_in_the_answer_its_parent_reads() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// A child whose turn ended over a job it started: the daemon's own note is the wait.
    struct Waiting;
    impl TaskRunner for Waiting {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-wait".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Running {
                note: Some("waiting on 1 job(s) it started: `j41`".into()),
                child: None,
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-wait".into()]
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Waiting);
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let r = rt.invoke(
        "t1",
        &letibot_transcript::ToolCall {
            id: "c0".into(),
            name: "task_result".into(),
            arguments: r#"{"task": "sub-wait"}"#.into(),
        },
        &mut crate::NullToolSink,
    );
    // The parent reads the wait: which job, by handle - and it is not an answer, so the envelope
    // is an abstention rather than a finish.
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Abstained { .. }),
        "a child waiting on a job is not a finish: {:?}",
        r.outcome
    );
    assert!(
        r.payload.contains("waiting on 1 job(s) it started: `j41`"),
        "the wait has to reach the parent, or it reads the note as the child's own word: {}",
        r.payload
    );
}

#[test]
fn starting_a_subagent_does_not_wait_for_it() {
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A child that never finishes unless this test lets it, and that counts every time
    /// anybody waits on it.
    struct Slow {
        release: StdArc<AtomicBool>,
        collects: StdArc<AtomicUsize>,
    }
    impl TaskRunner for Slow {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-slow".into())
        }
        fn collect(&self, handle: &str, timeout: std::time::Duration) -> TaskStatus {
            if handle != "sub-slow" {
                return TaskStatus::Unknown;
            }
            self.collects.fetch_add(1, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + timeout;
            loop {
                if self.release.load(Ordering::SeqCst) {
                    return TaskStatus::Done {
                        answer: "the child answered".into(),
                        child: None,
                    };
                }
                if std::time::Instant::now() >= deadline {
                    return TaskStatus::Running {
                        note: Some("still going".into()),
                        child: None,
                    };
                }
                std::thread::yield_now();
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-slow".into()]
        }
    }

    let release = StdArc::new(AtomicBool::new(false));
    let collects = StdArc::new(AtomicUsize::new(0));
    let runner: Arc<dyn TaskRunner> = Arc::new(Slow {
        release: release.clone(),
        collects: collects.clone(),
    });
    let tool = TaskTool::new(runner.clone());
    let result = TaskResultTool::new(runner);

    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = crate::runtime::Registry::new();
    reg.register(Box::new(tool)).unwrap();
    reg.register(Box::new(result)).unwrap();
    let mut rt = crate::runtime::ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let call = |rt: &mut crate::runtime::ToolRuntime,
                sink: &mut crate::NullToolSink,
                name: &str,
                args: &str| {
        rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: name.into(),
                arguments: args.into(),
            },
            sink,
        )
    };

    // The child is nowhere near done, and `task` comes back anyway: `Backgrounded`, not `Ok`, so it
    // is running and has not answered yet. "Did not wait" is asserted as a cause, not a duration:
    // `collect` is the only way to wait on it and it ran zero times.
    let r = call(&mut rt, &mut sink, "task", r#"{"prompt": "a long job"}"#);
    assert_eq!(
        collects.load(Ordering::SeqCst),
        0,
        "`task` waited on the child it started"
    );
    assert!(
        matches!(
            r.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?}",
        r.outcome
    );
    // The read call is `next`'s, so it is in the rendered result rather than the payload.
    assert!(r.render().contains("task_result"), "{}", r.render());

    // Collecting before it is done is the WAIT ending, not the child ending:
    // an abstention, which `is_grounded` will not treat as an answer.
    let waited = call(
        &mut rt,
        &mut sink,
        "task_result",
        r#"{"task": "sub-slow", "timeout_ms": 5}"#,
    );
    assert!(
        matches!(
            waited.outcome,
            letibot_transcript::ToolOutcome::Abstained { .. }
        ),
        "{:?}",
        waited.outcome
    );
    assert!(waited.payload.contains("still going"), "{}", waited.payload);

    release.store(true, Ordering::SeqCst);
    let done = call(&mut rt, &mut sink, "task_result", r#"{"task": "sub-slow"}"#);
    assert_eq!(done.payload, "the child answered");
    assert!(
        matches!(done.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?}",
        done.outcome
    );

    // A handle nobody started is a failure that says how to find the ones
    // that were.
    let miss = call(&mut rt, &mut sink, "task_result", r#"{"task": "sub-nope"}"#);
    assert!(matches!(
        miss.outcome,
        letibot_transcript::ToolOutcome::Failed { .. }
    ));
    let listed = call(&mut rt, &mut sink, "task_result", "{}");
    assert!(listed.payload.contains("sub-slow"), "{}", listed.payload);
}

/// A child finishing enqueues its branch, the seam the merge queue's enqueue hangs on, driven
/// through the tool with a fake runner: when a `task_start` child is seen to finish, the tool asks
/// its runner to enqueue and reports the answer. A plain `task` child must not trigger it.
#[test]
fn a_child_finishing_enqueues_its_branch() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner that answers `Done` and records the enqueue it was asked for.
    struct FinishedRunner {
        finished: Arc<std::sync::Mutex<Vec<String>>>,
        /// What `finished` answers with, so both arms can be driven.
        answer: Option<Result<Finished, String>>,
    }
    impl TaskRunner for FinishedRunner {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Done {
                answer: "the child answered".into(),
                child: None,
            }
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: worktree_path("/repo", &w.slug),
                    branch: worktree_branch(&w.slug),
                    base_sha: "deadbeef".into(),
                    main_tree: false,
                },
            })
        }
        fn finished(&self, handle: &str) -> Result<Finished, String> {
            self.finished.lock().unwrap().push(handle.to_string());
            match &self.answer {
                Some(Ok(f)) => Ok(f.clone()),
                Some(Err(e)) => Err(e.clone()),
                None => Ok(Finished::NoBranch {
                    why: "not a task_start child".into(),
                }),
            }
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let call = |runner: Arc<dyn TaskRunner>, args: &str| {
        let mut reg = Registry::new();
        reg.register(Box::new(TaskStartTool::new(runner.clone())))
            .unwrap();
        reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(backend.clone()));
        let mut sink = crate::NullToolSink;
        let _ = rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task_start".into(),
                arguments: r#"{"prompt": "do the work", "slug": "do-the-work"}"#.into(),
            },
            &mut sink,
        );
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_result".into(),
                arguments: args.into(),
            },
            &mut sink,
        )
    };

    // A `task_start` child's finish is reported. The child answered, the runner was
    // asked to enqueue its branch, and the answer says where the branch is going.
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = call(
        Arc::new(FinishedRunner {
            finished: seen.clone(),
            answer: Some(Ok(Finished::Queued {
                id: "sub-1".into(),
                branch: "agent/do-the-work".into(),
            })),
        }),
        r#"{"task": "sub-1"}"#,
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["sub-1"],
        "the tool must ask its runner to enqueue the finished child's branch"
    );
    assert!(r.payload.starts_with("the child answered"), "{}", r.payload);
    assert!(r.payload.contains("agent/do-the-work"), "{}", r.payload);
    assert!(r.payload.contains("merge queue"), "{}", r.payload);

    // A runner with no branch to land says nothing extra. The ordinary case for a plain
    // `task` child, and the reason every existing `task_result` answer reads as it did.
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = call(
        Arc::new(FinishedRunner {
            finished: seen.clone(),
            answer: None,
        }),
        r#"{"task": "sub-1"}"#,
    );
    assert_eq!(*seen.lock().unwrap(), vec!["sub-1"]);
    assert_eq!(r.payload, "the child answered");

    // A refusal is SAID, not swallowed. The branch is not pushed and nobody else carries
    // it, so a parent told nothing would believe the work was on its way to main.
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = call(
        Arc::new(FinishedRunner {
            finished: seen.clone(),
            answer: Some(Err("the store could not be opened".into())),
        }),
        r#"{"task": "sub-1"}"#,
    );
    assert!(r.payload.contains("was NOT enqueued"), "{}", r.payload);
    assert!(r.payload.contains("could not be opened"), "{}", r.payload);
}

/// A runner that arranges nothing answers `NoBranch`, and that is not a failure: `NoTaskRunner` is
/// the default seat, and a `task_result` against it must not grow a line about a merge queue the
/// session has no door to.
#[test]
fn a_runner_with_no_worktree_leaves_no_branch() {
    match NoTaskRunner.finished("anything").unwrap() {
        Finished::NoBranch { why } => assert!(why.contains("no worktree"), "{why}"),
        other => panic!("a runner that arranges nothing must answer NoBranch: {other:?}"),
    }
}

#[test]
fn a_runner_is_delegated_to_and_no_runner_refuses() {
    let e = Echo::default();
    let h = e.start("find the bug", &spec("coder")).unwrap();
    assert_eq!(
        e.collect(&h, std::time::Duration::ZERO),
        TaskStatus::Done {
            answer: "coder [none] @host: find the bug".into(),
            child: None,
        }
    );
    assert!(
        NoTaskRunner
            .start("x", &spec("coder"))
            .unwrap_err()
            .contains("no subagent runner")
    );
    assert_eq!(
        NoTaskRunner.collect("anything", std::time::Duration::ZERO),
        TaskStatus::Unknown
    );
}

#[test]
fn a_downgrade_only_removes_and_the_union_keeps_every_denial() {
    let survey = Downgrade::parse("read-only").unwrap();
    assert!(
        survey.denies(Access::Write)
            && survey.denies(Access::Exec)
            && survey.denies(Access::Network)
    );
    assert!(!survey.denies(Access::Read) && !survey.denies(Access::Session));
    assert_eq!(survey.describe(), "no write, no exec, no network");
    let nw = Downgrade::parse("no-write, no-network").unwrap();
    assert_eq!(nw.describe(), "no write, no network");
    // A parent that cannot write cannot hand a child writes back by asking for
    // less: the union is what the child gets.
    assert_eq!(nw.and(&Downgrade::parse("no-exec").unwrap()), survey);
    assert!(
        Downgrade::parse("no-read")
            .unwrap_err()
            .contains("not a subagent")
    );
    assert!(
        Downgrade::parse("sudo")
            .unwrap_err()
            .contains("not a downgrade")
    );
    assert!(Downgrade::parse("").unwrap().is_none());
}

/// A placement round-trips through the string a recorded spec carries: `RecordedSpec` writes it and
/// reads it back with `Placement::parse` when a child is resumed, so a name that changed on the way
/// through would resume a child somewhere its record does not say.
#[test]
fn a_placement_round_trips_and_a_host_keeps_its_case() {
    for p in [
        Placement::Host,
        Placement::Firecode,
        Placement::Remote("lab2x1".into()),
    ] {
        assert_eq!(
            Placement::parse(&p.as_str()),
            Ok(p.clone()),
            "{}",
            p.as_str()
        );
    }
    // The keyword is matched case-insensitively (`where: Firecode` is what a model writes);
    // the NAME is not - a hostname keeps the case it was declared with.
    assert_eq!(
        Placement::parse("Host:Lab2X1"),
        Ok(Placement::Remote("Lab2X1".into()))
    );
    assert!(
        Placement::parse("host:")
            .unwrap_err()
            .contains("needs a name")
    );
    assert_eq!(
        Placement::Remote("lab2x1".into()).host(),
        Some("lab2x1"),
        "the name is readable without matching the variant"
    );
    assert_eq!(Placement::Host.host(), None);
}
/// An acceptance check is the one thing that decides whether a placed child's work is done,
/// so a word that only fills the field is refused and named. `verify: "x"` was accepted, the child
/// was placed in a VM, and firecode recorded `x` exiting 127 as a failed check nobody had written.
#[test]
fn a_placeholder_acceptance_check_is_refused_and_named() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;
    let stub = std::env::temp_dir().join(format!("letibot-firecode-verify-{}", std::process::id()));
    crate::testing::write_stub(&stub, "#!/bin/sh\n");
    let runner: Arc<dyn TaskRunner> = Arc::new(Echo::default());
    let d = crate::backend::tempdir::TempDir::new();
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskTool::new(runner.clone()).with_firecode_bin(&stub),
    ))
    .unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let run = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task".into(),
                arguments: args.into(),
            },
            sink,
        )
        .render()
    };
    // One character: it names no command at all.
    let refused = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "build it", "where": "firecode", "verify": "x"}"#,
    );
    assert!(refused.contains("is not an acceptance check"), "{refused}");
    assert!(
        refused.contains("`verify: \"x\"`"),
        "it names what it refused: {refused}"
    );
    assert!(refused.contains("Nothing was spawned"), "{refused}");
    // A word longer than that but still not a program anywhere here.
    let refused = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "build it", "where": "firecode", "verify": "lete2ebogus"}"#,
    );
    assert!(refused.contains("not a program"), "{refused}");
    // A check that cannot fail is not a check.
    let refused = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "build it", "where": "firecode", "verify": "true"}"#,
    );
    assert!(refused.contains("not a verdict"), "{refused}");
    // A real command still gets through, with its arguments.
    let gated = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "build it", "where": "firecode", "verify": "make e2e"}"#,
    );
    assert!(gated.contains("started subagent"), "{gated}");
    let _ = std::fs::remove_file(&stub);
}

/// The rule itself, over an injected answer to *is this word a program here*, so a test says which
/// words exist instead of inheriting the box it runs on.
#[test]
fn a_verify_is_judged_by_its_shape_and_not_by_the_box() {
    let nothing = |_: &str| false;
    assert!(verify_placeholder("x", &nothing).is_some());
    assert!(verify_placeholder("", &nothing).is_some());
    assert!(verify_placeholder("  ", &nothing).is_some());
    assert!(
        verify_placeholder("true", &nothing).is_some_and(|w| w.contains("not a verdict")),
        "a check that cannot fail is not a check"
    );
    assert!(
        verify_placeholder("cargo", &nothing).is_some_and(|w| w.contains("not a program")),
        "one word that nothing can run"
    );
    assert_eq!(verify_placeholder("cargo", &|w| w == "cargo"), None);
    // Anything with shell syntax in it is a command, not a word: the caller's own shell decides
    // what it runs, and this rule must not second-guess it.
    for cmd in [
        "make e2e",
        "cargo test -p letibot-tools",
        "./check.sh",
        "sh -c 'true'",
        "git diff --exit-code",
    ] {
        assert_eq!(verify_placeholder(cmd, &nothing), None, "`{cmd}`");
    }
}

#[test]
fn the_tool_parses_access_and_where_and_refuses_the_unknown() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;
    // A host that has firecode: the tool is told the CLI is a program that is there. Named to the
    // tool, not put in `$FIRECODE_BIN`, because a variable set here is read by every other test in
    // this binary that looks at firecode while this one runs.
    let stub = std::env::temp_dir().join(format!("letibot-firecode-stub-{}", std::process::id()));
    crate::testing::write_stub(&stub, "#!/bin/sh\n");
    let runner: Arc<dyn TaskRunner> = Arc::new(Echo::default());
    let d = crate::backend::tempdir::TempDir::new();
    let runtime = |firecode: &std::path::Path| {
        let mut reg = Registry::new();
        reg.register(Box::new(
            TaskTool::new(runner.clone()).with_firecode_bin(firecode),
        ))
        .unwrap();
        reg.register(Box::new(TaskResultTool::new(runner.clone())))
            .unwrap();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        ToolRuntime::new(reg, Box::new(backend))
    };
    let mut rt = runtime(&stub);
    let mut sink = crate::NullToolSink;
    let run = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task".into(),
                arguments: args.into(),
            },
            sink,
        )
        .render()
    };
    // `task` hands back a handle; the spec it parsed is what the subagent was
    // started with, and `task_result` is where the answer comes from.
    let started = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "survey the crates", "role": "researcher", "access": "read-only", "where": "firecode"}"#,
    );
    assert!(started.contains("started subagent `sub-1`"), "{started}");
    assert!(started.contains("survey the crates"), "{started}");
    assert!(started.contains("task_result"), "{started}");
    let collected = rt
        .invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_result".into(),
                arguments: r#"{"task": "sub-1"}"#.into(),
            },
            &mut sink,
        )
        .payload;
    assert_eq!(
        collected, "researcher [no write, no exec, no network] @firecode: survey the crates",
        "the spec `task` parsed is the spec the subagent ran under"
    );
    // An acceptance check is the harness's to run, after the child, in the child's VM - so
    // it is taken with `where: firecode` and refused without one, never silently dropped.
    let refused = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "run the suite", "verify": "make e2e"}"#,
    );
    assert!(refused.contains("Add `where: firecode`"), "{refused}");
    assert!(refused.contains("Nothing was spawned"), "{refused}");
    let gated = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "run the suite", "where": "firecode", "verify": "make e2e"}"#,
    );
    assert!(gated.contains("started subagent"), "{gated}");
    // `repo` names a VM's copy, and is refused for a child on the host - the operator: *"VMs
    // are per repo"*. With `where: firecode` the spec carries it, resolved by the spawn.
    let refused = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "run the suite", "repo": "stroppy"}"#,
    );
    assert!(refused.contains("drop `repo`"), "{refused}");
    let placed = run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "run the suite", "where": "firecode", "repo": "stroppy"}"#,
    );
    assert!(placed.contains("started subagent"), "{placed}");
    let p = run(&mut rt, &mut sink, r#"{"prompt": "x", "access": "root"}"#);
    assert!(p.contains("not a downgrade"), "{p}");
    let p = run(&mut rt, &mut sink, r#"{"prompt": "x", "where": "moon"}"#);
    assert!(p.contains("not a placement"), "{p}");
    // A host with no firecode refuses the VM at the call, with nothing spawned and
    // `host` named - not a child that dies at its start.
    let mut rt = runtime(std::path::Path::new("/nonexistent/firecode"));
    let p = run(&mut rt, &mut sink, r#"{"prompt": "x", "where": "vm"}"#);
    let _ = std::fs::remove_file(&stub);
    assert!(p.contains("cannot be honoured"), "{p}");
    assert!(p.contains("Nothing was spawned"), "{p}");
    assert!(p.contains("`host`"), "{p}");
    assert!(!p.contains("started subagent `sub-2`"), "{p}");
}

/// A spawn whose door could not pay and which the runner moved onto a sibling door says so in
/// ITS OWN answer. The caller read `model: glm` and the child runs on `glm-coding/glm-5.4`; a spawn
/// answer that named only what was asked for is a caller who goes on believing the wrong thing.
#[test]
fn a_spawn_moved_off_a_door_that_cannot_pay_says_so_in_its_answer() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner that starts children and, for the first one only, reports that it was moved.
    struct Moved(std::sync::atomic::AtomicUsize);

    impl TaskRunner for Moved {
        fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
            Ok(format!(
                "sub-{}",
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
            ))
        }

        fn collect(&self, _handle: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Running {
                note: None,
                child: None,
            }
        }

        fn moved_at_spawn(&self, handle: &str) -> Option<String> {
            (handle == "sub-1").then(|| {
                "It runs on `glm-coding/glm-5.4`, not `glm/glm-5.4`: the door `glm` said balance \
                 exhausted / no resource package - top up (1113), and this daemon sends it no turn \
                 or spawn again while it runs."
                    .to_string()
            })
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Moved(Default::default()));
    let d = crate::backend::tempdir::TempDir::new();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner.clone())))
        .unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let spawn = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task".into(),
                arguments: r#"{"prompt": "review the branch", "model": "glm/glm-5.4"}"#.into(),
            },
            sink,
        )
        .render()
    };
    let moved = spawn(&mut rt, &mut sink);
    assert!(moved.contains("started subagent `sub-1`"), "{moved}");
    assert!(
        moved.contains("glm/glm-5.4"),
        "the answer still says what the CALLER asked for: {moved}"
    );
    assert!(
        moved.contains("It runs on `glm-coding/glm-5.4`"),
        "and where the child really went: {moved}"
    );
    assert!(
        moved.contains("balance exhausted / no resource package - top up"),
        "with the vendor's own words, in English: {moved}"
    );
    // A child that went where it was asked for adds no such line: the answer already names it.
    let plain = spawn(&mut rt, &mut sink);
    assert!(plain.contains("started subagent `sub-2`"), "{plain}");
    assert!(
        !plain.contains("It runs on"),
        "an ordinary spawn owes nobody a second sentence: {plain}"
    );
}

/// The description lists the doors this box answers on, with the model a bare word for each
/// sends, and what a child runs on when nobody names one. A model told "use darwin subagents" spent
/// three spawns guessing at exactly this, so it goes in the prompt rather than in a refusal.
#[test]
fn the_description_names_the_doors_and_the_default_a_child_runs_on() {
    /// A runner that knows the box's doors, and nothing else.
    struct Doors;

    impl TaskRunner for Doors {
        fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }

        fn collect(&self, _handle: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }

        fn doors(&self) -> Vec<DoorOffer> {
            vec![
                DoorOffer {
                    name: "darwin-lab2x1".into(),
                    model: "darwin-180b".into(),
                },
                DoorOffer {
                    name: "glm".into(),
                    model: "glm-5.4".into(),
                },
            ]
        }

        fn children_default(&self) -> Option<String> {
            Some("darwin-lab2x1/darwin-180b".into())
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Doors);
    let description = TaskTool::new(runner).schema().description;
    assert!(
        description.contains("darwin-lab2x1/darwin-180b, glm/glm-5.4"),
        "the doors, each with the model a bare word for it sends: {description}"
    );
    assert!(
        description.contains("Children default to `darwin-lab2x1/darwin-180b`"),
        "{description}"
    );
    assert!(
        description.contains("refused before a child starts"),
        "and that a name no door answers costs nothing: {description}"
    );

    // A runner with no configuration writes no line at all: a fixture's `task` must not promise
    // doors its box cannot answer on.
    let plain = TaskTool::new(Arc::new(Echo::default()))
        .schema()
        .description;
    assert!(!plain.contains("doors this box can answer on"), "{plain}");
}

/// The seam line for a VM placement says where the work comes back: the work comes back as a
/// sibling directory, not as a branch, and a confidently wrong line in a tool's own output is worse
/// than no line.
#[test]
fn a_vm_placement_does_not_promise_a_branch() {
    let line = placement_seam(&Placement::Firecode);
    // And the remote seam is the other way round: a branch, and it says which one.
    let remote = placement_seam(&Placement::Remote("lab2x1".into()));
    assert!(remote.contains("remote/lab2x1/"), "{remote}");
    assert!(remote.contains("checkout"), "{remote}");
    assert!(!remote.contains("directory beside"), "{remote}");
    assert!(!line.contains("comes back as the branch"), "{line}");
    assert!(line.contains("directory beside"), "{line}");
}

/// The slug is short, kebab, and deterministic in the prompt: two subtasks get two slugs, and the
/// same subtask asked twice gets the same one, which is what makes refusing an existing path
/// meaningful. Pure, so it is tested without a repo.
#[test]
fn the_slug_is_short_kebab_and_deterministic() {
    assert_eq!(
        slug_from_prompt("add a new tool task_start"),
        "add-a-new-tool"
    );
    assert_eq!(
        slug_from_prompt("Fix the bug in the parser"),
        "fix-the-bug-in"
    );
    // Non-alphanumerics collapse to a single hyphen.
    assert_eq!(
        slug_from_prompt("hello, world! foo_bar"),
        "hello-world-foo-bar"
    );
    // The same prompt gives the same slug.
    assert_eq!(
        slug_from_prompt("a long prompt that goes on and on"),
        slug_from_prompt("a long prompt that goes on and on")
    );
    // A different prompt gives a different slug.
    assert_ne!(
        slug_from_prompt("a long prompt that goes on and on"),
        slug_from_prompt("a different prompt that goes elsewhere")
    );
    // Capped at a length that keeps the path legible.
    let long =
        slug_from_prompt("one two three four five six seven eight nine ten eleven twelve thirteen");
    assert!(long.chars().count() <= 40, "{long}");
    assert!(!long.ends_with('-'), "{long}");
    // An empty prompt gets a default rather than an empty slug.
    assert_eq!(slug_from_prompt(""), "task");
    assert_eq!(slug_from_prompt("   "), "task");
}

/// The worktree path and branch are pure functions of the workspace and slug.
#[test]
fn the_worktree_path_and_branch_are_pure() {
    assert_eq!(
        worktree_path("/repo", "task-start"),
        "/repo/.claude/worktrees/agent-task-start"
    );
    assert_eq!(worktree_branch("task-start"), "agent/task-start");
}

/// The brief names the tree, the branch, and the rule: the pattern is routine enough that
/// it belongs in the brief rather than in the salvage.
#[test]
fn the_worktree_brief_says_the_branch_is_the_deliverable() {
    let b = worktree_brief("/repo/.claude/worktrees/agent-x", "agent/x");
    assert!(b.contains("`/repo/.claude/worktrees/agent-x`"), "{b}");
    assert!(b.contains("`agent/x`"), "{b}");
    assert!(b.contains("the branch is the deliverable"), "{b}");
    assert!(
        b.contains("commit your work to it as you go and before you finish"),
        "{b}"
    );
    assert!(b.contains("`git status --porcelain` prints nothing"), "{b}");
    assert!(b.contains("names the commit(s)"), "{b}");
}

/// A cargo config above the tree makes the gate's build a different build: the queue's landing
/// tree lies outside the repository and inherits no `[patch]`. The brief says so.
#[test]
fn the_brief_names_a_cargo_patch_the_tree_inherits() {
    let d = crate::backend::tempdir::TempDir::new();
    let root = d.path();
    std::fs::create_dir_all(root.join(".cargo")).unwrap();
    std::fs::write(
        root.join(".cargo/config.toml"),
        "# local, not committed\n[patch.crates-io]\nrano = { path = \"/home/someone/Projects/rano/rano\" }\n",
    )
    .unwrap();
    let wt = root.join(".claude/worktrees/agent-x");
    std::fs::create_dir_all(&wt).unwrap();
    let note = cargo_patch_note(&wt).expect("the patch above the tree");
    assert!(note.contains(".cargo/config.toml"), "{note}");
    assert!(note.contains("rano"), "{note}");
    assert!(note.contains("landing tree"), "{note}");
    let brief = worktree_brief(&wt.display().to_string(), "agent/x");
    assert!(
        brief.contains("not the build the merge queue"),
        "the warning rides in the brief: {brief}"
    );

    // A tree with no such file above it says nothing about one, and a config with no `[patch]`
    // in it is not a patch.
    let other = crate::backend::tempdir::TempDir::new();
    std::fs::create_dir_all(other.path().join("tree")).unwrap();
    assert_eq!(cargo_patch_note(&other.path().join("tree")), None);
    std::fs::create_dir_all(other.path().join(".cargo")).unwrap();
    std::fs::write(
        other.path().join(".cargo/config.toml"),
        "[build]\nrustflags = [\"-Dwarnings\"]\n",
    )
    .unwrap();
    assert_eq!(
        cargo_patch_note(&other.path().join("tree")),
        None,
        "a config with no `[patch]` is not a patch"
    );
}

/// A `task_start` whose path already exists is refused by name, and nothing is spawned: the refusal
/// names the path and says so, rather than leaving it to a child that was never started.
#[test]
fn an_existing_path_is_refused_by_name_and_nothing_is_spawned() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner that records whether it was asked to arrange a worktree.
    struct PlacedRunner {
        asked: Arc<std::sync::atomic::AtomicBool>,
    }
    impl TaskRunner for PlacedRunner {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            _w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            self.asked.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: "/nowhere".into(),
                    branch: "agent/x".into(),
                    base_sha: "abc".into(),
                    main_tree: false,
                },
            })
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    // The workspace in a folder of its own: where worktrees go depends on the
    // workspace's siblings (`worktree_home`), and the temp dir's siblings are the
    // other tests' repositories, made and removed while this one runs.
    let ws = d.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    // The backend canonicalises its root, so the workspace the tool sees is the
    // canonicalised path - use the same one to compute the path the tool checks.
    let workspace = ws.canonicalize().unwrap().to_string_lossy().to_string();
    // Create the path the tool would try to use, so the refusal fires.
    let slug = "existing";
    let path = worktree_path(&workspace, slug);
    std::fs::create_dir_all(&path).unwrap();

    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner: Arc<dyn TaskRunner> = Arc::new(PlacedRunner {
        asked: asked.clone(),
    });
    let mut reg = Registry::new();
    reg.register(Box::new(TaskStartTool::new(runner))).unwrap();
    let backend = crate::backend::HostBackend::new(&ws).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_start".into(),
            arguments: format!(r#"{{"prompt": "do the work", "slug": "{slug}"}}"#),
        },
        &mut sink,
    );
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    assert!(r.payload.contains(&path), "{}", r.payload);
    assert!(
        r.payload.contains("already a directory or a worktree"),
        "{}",
        r.payload
    );
    // The runner was never asked to arrange a worktree: the refusal happened
    // before the spawn.
    assert!(
        !asked.load(std::sync::atomic::Ordering::SeqCst),
        "the runner was asked to arrange a worktree for a path that already exists"
    );
}

/// The placement is in the answer: the handle names the path, the branch and
/// the base SHA, so the caller and the operator see where the child is working
/// without re-reading the brief.
#[test]
fn the_placement_is_in_the_answer() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner that returns a known placement, so the test is about the tool's
    /// answer and not about git.
    struct KnownPlaced;
    impl TaskRunner for KnownPlaced {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            let path = worktree_path("/repo", &w.slug);
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: path.clone(),
                    branch: worktree_branch(&w.slug),
                    base_sha: "deadbeef".into(),
                    main_tree: w.main_tree,
                },
            })
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    let runner: Arc<dyn TaskRunner> = Arc::new(KnownPlaced);
    let mut reg = Registry::new();
    reg.register(Box::new(TaskStartTool::new(runner))).unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_start".into(),
            arguments: r#"{"prompt": "do the work", "slug": "task-start"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(
            r.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?}",
        r.outcome
    );
    // The path, branch and base SHA are all in the answer.
    assert!(
        r.payload
            .contains("/repo/.claude/worktrees/agent-task-start"),
        "{}",
        r.payload
    );
    assert!(r.payload.contains("agent/task-start"), "{}", r.payload);
    assert!(r.payload.contains("deadbeef"), "{}", r.payload);
    // The branch is the deliverable and is not pushed.
    assert!(r.payload.contains("NOT pushed"), "{}", r.payload);
    // A child in the wrong place is corrected, not killed.
    assert!(r.payload.contains("task_message"), "{}", r.payload);
}

/// The answer says the tree's build is not the gate's, when a cargo config above it patches a
/// crate: the parent reads this answer, and the disagreement is otherwise found by a red gate.
#[test]
fn the_answer_names_a_cargo_patch_the_childs_tree_inherits() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let d = crate::backend::tempdir::TempDir::new();
    let root = d.path();
    std::fs::create_dir_all(root.join(".cargo")).unwrap();
    std::fs::write(
        root.join(".cargo/config.toml"),
        "[patch.crates-io]\nrano = { path = \"/home/someone/Projects/rano/rano\" }\n",
    )
    .unwrap();
    let placed = root.join(".claude/worktrees/agent-task-start");

    struct PlacedAt(WorktreePlacement);
    impl TaskRunner for PlacedAt {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            _w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            // The runner makes the tree, as the real one does - the tool reads the path after.
            std::fs::create_dir_all(&self.0.path).map_err(|e| e.to_string())?;
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: self.0.clone(),
            })
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(PlacedAt(WorktreePlacement {
        path: placed.display().to_string(),
        branch: "agent/task-start".into(),
        base_sha: "deadbeef".into(),
        main_tree: false,
    }));
    let mut reg = Registry::new();
    reg.register(Box::new(TaskStartTool::new(runner))).unwrap();
    let backend = crate::backend::HostBackend::new(root).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_start".into(),
            arguments: r#"{"prompt": "do the work", "slug": "task-start"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        r.payload.contains("not the build the merge queue"),
        "{}",
        r.payload
    );
    assert!(r.payload.contains("rano"), "{}", r.payload);
}

/// The main tree is the exception, and it is named as such in the answer.
#[test]
fn the_main_tree_is_named_as_the_exception() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    struct MainTreePlaced;
    impl TaskRunner for MainTreePlaced {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: "/repo".into(),
                    branch: "main".into(),
                    base_sha: "cafe0000".into(),
                    main_tree: w.main_tree,
                },
            })
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    let runner: Arc<dyn TaskRunner> = Arc::new(MainTreePlaced);
    let mut reg = Registry::new();
    reg.register(Box::new(TaskStartTool::new(runner))).unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_start".into(),
            arguments: r#"{"prompt": "do the work", "main_tree": true}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(
            r.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?}",
        r.outcome
    );
    // The main tree is named as the exception.
    assert!(
        r.payload.contains("the main checkout (the exception"),
        "{}",
        r.payload
    );
}

/// A VM child works on a COPY, so a worktree `task_start` arranged for it would be a branch
/// nothing ever commits to. Refused at the call, before a tree or a child exists; `main_tree`
/// stays allowed because it promises no branch.
#[test]
fn a_task_start_in_a_vm_is_refused_before_anything_is_arranged() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner that counts the worktrees it was asked to arrange.
    struct CountingRunner {
        arranged: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TaskRunner for CountingRunner {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            self.arranged
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: "/repo".into(),
                    branch: if w.main_tree {
                        "main".into()
                    } else {
                        worktree_branch(&w.slug)
                    },
                    base_sha: "cafe0000".into(),
                    main_tree: w.main_tree,
                },
            })
        }
    }

    // The firecode CLI is named to the tool, not put in `$FIRECODE_BIN`, which every other
    // reader of it in this binary would see.
    let stub = std::env::temp_dir().join(format!(
        "letibot-firecode-stub-task-start-{}",
        std::process::id()
    ));
    crate::testing::write_stub(&stub, "#!/bin/sh\n");
    let hosts = crate::remote::Hosts::parse(
        "[host.lab2x1]\nhostname = \"lab2x1\"\nuser = \"dead\"\nroot = \"~/letibot-remote\"\n",
    )
    .expect("it parses");
    let arranged = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let runner: Arc<dyn TaskRunner> = Arc::new(CountingRunner {
        arranged: arranged.clone(),
    });
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskStartTool::new(runner)
            .with_firecode_bin(&stub)
            .with_hosts(hosts),
    ))
    .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let mut call = |args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_start".into(),
                arguments: args.into(),
            },
            &mut sink,
        )
    };
    // Both spellings of a VM: this box's `firecode`, and a guest on a declared host.
    for args in [
        r#"{"prompt": "do the work", "where": "firecode"}"#,
        r#"{"prompt": "do the work", "where": "host:lab2x1:vm"}"#,
    ] {
        let r = call(args);
        assert!(
            matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "{args}: {:?}",
            r.outcome
        );
        // `task` is the way on: it says where the copy's work comes back.
        assert!(r.payload.contains("Use `task`"), "{}", r.payload);
        assert!(
            r.payload
                .contains("Nothing was arranged and nothing was spawned"),
            "{}",
            r.payload
        );
        // The reason is the placement's own. A guest on a declared host brings its commits home
        // as a remote branch, so a refusal that says there is nothing to enqueue is false there.
        if args.contains("host:lab2x1:vm") {
            assert!(
                r.payload.contains("remote/lab2x1/"),
                "a guest on a host brings its commits back as `remote/<host>/<id>`: {}",
                r.payload
            );
            assert!(
                !r.payload.contains("nothing to enqueue"),
                "that branch can be enqueued, so the refusal must not say it cannot: {}",
                r.payload
            );
        } else {
            assert!(
                r.payload.contains("nothing to enqueue"),
                "this box's VM leaves a copy and no branch to enqueue: {}",
                r.payload
            );
            assert!(
                !r.payload.contains("remote/"),
                "and no branch comes home from it: {}",
                r.payload
            );
        }
        assert_eq!(
            arranged.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{args}: the runner was asked to arrange a worktree for a child in a VM"
        );
    }
    // The exception survives: the main tree promises no branch, so a VM child may have it.
    let main = call(r#"{"prompt": "do the work", "where": "firecode", "main_tree": true}"#);
    let _ = std::fs::remove_file(&stub);
    assert!(
        matches!(
            main.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?}",
        main.outcome
    );
    assert_eq!(arranged.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// The schemas take what the tools read. `task` read `model` with no property
/// for it, and `task_start` promised a delivery `wake` decides with no `wake` to pass.
#[test]
fn task_and_task_start_schemas_name_model_and_wake() {
    let runner: Arc<dyn TaskRunner> = Arc::new(NoTaskRunner);
    for s in [
        TaskTool::new(runner.clone()).schema(),
        TaskStartTool::new(runner.clone()).schema(),
    ] {
        let names = s.param_names();
        assert!(names.contains(&"model"), "{}: {names:?}", s.name);
        assert!(names.contains(&"wake"), "{}: {names:?}", s.name);
        // A parent briefing work in ANOTHER repository has to be able to say where the child
        // works: a child born in the parent's project sees none of its own files.
        assert!(names.contains(&"worktree"), "{}: {names:?}", s.name);
        assert!(
            s.description.contains(crate::builtins::DELIVERED),
            "{} says how the answer arrives the one way: {}",
            s.name,
            s.description
        );
    }
}

/// A `task` that names a `worktree` starts the child THERE: the runner is asked to arrange a tree
/// at that path, not to start the child in the parent's workspace. And the answer names the path,
/// the branch and the base, so a parent who asked for another repository's tree can check it.
#[test]
fn a_task_with_a_worktree_starts_the_child_there() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    struct Recorded(Arc<std::sync::Mutex<Vec<WorktreeSpec>>>);
    impl TaskRunner for Recorded {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Err("the child was started in the parent's workspace".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            self.0.lock().unwrap().push(w.clone());
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path: w.path.clone().unwrap_or_default(),
                    branch: w.branch.clone().unwrap_or_else(|| "main".into()),
                    base_sha: "cafe0000".into(),
                    main_tree: false,
                },
            })
        }
    }

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let runner: Arc<dyn TaskRunner> = Arc::new(Recorded(Arc::clone(&seen)));
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner))).unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task".into(),
            arguments: r#"{"prompt": "fix the fuzzer", "worktree": "/build/tmp/pg-fuzz-wt",
                           "repository": "/home/dead/Projects/dbtest/pg-fuzz",
                           "branch": "fuzz-fix"}"#
                .into(),
        },
        &mut sink,
    );
    assert!(
        matches!(
            r.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?}: {}",
        r.outcome,
        r.payload
    );
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "the runner arranges exactly one tree");
    assert_eq!(
        asked[0].path.as_deref(),
        Some("/build/tmp/pg-fuzz-wt"),
        "the child is placed where the caller said, not in the parent's project"
    );
    assert_eq!(
        asked[0].repo.as_deref(),
        Some("/home/dead/Projects/dbtest/pg-fuzz")
    );
    assert_eq!(asked[0].branch.as_deref(), Some("fuzz-fix"));
    assert!(
        r.payload.contains("/build/tmp/pg-fuzz-wt") && r.payload.contains("fuzz-fix"),
        "the answer names where the child works: {}",
        r.payload
    );
}

/// `repository` and `branch` name the tree a `worktree` is cut from: without one there is nothing
/// to cut, and a spawn that ignored them would leave the child in the parent's project while the
/// caller believed otherwise.
#[test]
fn a_repository_without_a_worktree_is_refused_before_anything_is_spawned() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let runner: Arc<dyn TaskRunner> = Arc::new(NoTaskRunner);
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner))).unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task".into(),
            arguments: r#"{"prompt": "fix the fuzzer", "repository": "/repo"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    assert!(r.payload.contains("worktree"), "{}", r.payload);
}

/// A named slug that cannot name a directory and a branch is refused: `/`,
/// `..` and whitespace were only trimmed.
#[test]
fn a_slug_with_a_slash_dots_or_spaces_is_refused() {
    for bad in [
        "a/b",
        "../escape",
        "has space",
        "-x",
        "x.lock",
        "a~b",
        "tab\there",
    ] {
        assert!(slug_refusal(bad).is_some(), "{bad:?} should be refused");
    }
    for good in ["fix-the-gate", "r92", "agent-refresh-2"] {
        assert_eq!(slug_refusal(good), None, "{good:?}");
    }
    let why = slug_refusal("../x").unwrap();
    assert!(why.contains("`..`"), "{why}");
}

/// A derived slug that is taken becomes the next free one - `-2`, `-3`.
#[test]
fn a_taken_derived_slug_gets_the_next_free_suffix() {
    let taken = ["fix-the-gate", "fix-the-gate-2"];
    assert_eq!(
        unique_slug("fix-the-gate", |s| taken.contains(&s)),
        "fix-the-gate-3"
    );
    assert_eq!(unique_slug("free", |_| false), "free");
}

/// A runner that keeps names: three children of this session, two of them sharing a name, one
/// grandchild elsewhere in the tree, and a log of every handle the tools asked it about. `start`
/// names its child the way the daemon does, unique among the names it holds.
#[derive(Default)]
struct Named {
    kids: std::sync::Mutex<Vec<ChildName>>,
    asked: std::sync::Mutex<Vec<String>>,
    /// Every `set_model` that REACHED the runner, with the moment's word it carried. A call the tool
    /// refuses never lands here, which is what makes this the proof that nothing was queued.
    moved: std::sync::Mutex<Vec<(String, String, String)>>,
}

impl Named {
    fn family() -> Named {
        let kid = |handle: &str, slug: Option<&str>, own: bool| ChildName {
            handle: handle.into(),
            slug: slug.map(str::to_string),
            own,
            lost: None,
        };
        Named {
            kids: std::sync::Mutex::new(vec![
                kid("s-1-sub-1", Some("fix-login"), true),
                kid("s-1-sub-2", Some("bench"), true),
                kid("s-1-sub-3", Some("bench"), true),
                kid("s-1-sub-1-sub-1", Some("fix-login"), false),
                kid("s-1-sub-1-sub-2", Some("survey"), false),
                kid("s-1-sub-4", None, true),
            ]),
            asked: Default::default(),
            moved: Default::default(),
        }
    }
}

impl TaskRunner for Named {
    fn start(&self, prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        let mut kids = self.kids.lock().unwrap();
        let handle = format!("s-1-sub-{}", kids.len() + 1);
        let taken: Vec<String> = kids.iter().filter_map(|c| c.slug.clone()).collect();
        let slug = child_slug(spec.slug.as_deref(), prompt, |s| {
            taken.iter().any(|t| t == s)
        });
        kids.push(ChildName {
            handle: handle.clone(),
            slug: Some(slug),
            own: true,
            lost: None,
        });
        Ok(handle)
    }
    fn collect(&self, handle: &str, _t: std::time::Duration) -> TaskStatus {
        self.asked.lock().unwrap().push(handle.to_string());
        if self.kids.lock().unwrap().iter().any(|c| c.handle == handle) {
            TaskStatus::Done {
                answer: format!("answer of {handle}"),
                child: None,
            }
        } else {
            TaskStatus::Unknown
        }
    }
    fn started(&self) -> Vec<String> {
        self.kids
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.handle.clone())
            .collect()
    }
    fn children(&self) -> Vec<ChildName> {
        self.kids.lock().unwrap().clone()
    }
    fn send(&self, handle: &str, _text: &str) -> Result<String, String> {
        self.asked.lock().unwrap().push(handle.to_string());
        Ok(format!("`{handle}` was told"))
    }
    fn resume(&self, handle: &str) -> Result<String, String> {
        self.asked.lock().unwrap().push(handle.to_string());
        Ok(format!("`{handle}` is resumed"))
    }
    fn kill(&self, handle: &str) -> Result<String, String> {
        self.asked.lock().unwrap().push(handle.to_string());
        Ok(format!("stopped `{handle}`"))
    }
    fn set_model(&self, handle: &str, model: &str, when: ModelWhen) -> Result<String, String> {
        self.asked.lock().unwrap().push(handle.to_string());
        self.moved
            .lock()
            .unwrap()
            .push((handle.into(), model.into(), when.word().into()));
        Ok(format!(
            "`{handle}` is set to answer on `{model}` at `{}`",
            when.word()
        ))
    }
}

/// A child is named by its handle or its slug, the job rule case by case: the handle wins, a name
/// one child carries is that child, a name two of this session's children carry is refused naming
/// both, and anything else is handed on unchanged so the runner's own refusal reaches it.
#[test]
fn a_child_resolves_by_id_or_slug_and_an_ambiguous_name_is_refused() {
    let kids = Named::family().children();
    // The id.
    assert_eq!(
        pick_child(&kids, "s-1-sub-2"),
        PickedChild::One("s-1-sub-2".into())
    );
    // The slug, among this session's own children first: the grandchild's `fix-login` does not
    // make the child's ambiguous.
    assert_eq!(
        pick_child(&kids, "fix-login"),
        PickedChild::One("s-1-sub-1".into())
    );
    // A name only somewhere else in the tree still names that one.
    assert_eq!(
        pick_child(&kids, " survey "),
        PickedChild::One("s-1-sub-1-sub-2".into())
    );
    // Two of this session's children answer to `bench`: neither is guessed.
    let PickedChild::Ambiguous(two) = pick_child(&kids, "bench") else {
        panic!("a shared name must not resolve");
    };
    let handles: Vec<&str> = two.iter().map(|c| c.handle.as_str()).collect();
    assert_eq!(handles, ["s-1-sub-2", "s-1-sub-3"]);
    // Unknown, and empty.
    assert_eq!(pick_child(&kids, "no-such"), PickedChild::Unknown);
    assert_eq!(pick_child(&kids, "  "), PickedChild::Unknown);

    // The resolver over it: the refusal names the name as it was asked and lists both by label.
    let refused = resolve_child_in(&kids, "bench").expect_err("two children carry it");
    let letibot_transcript::ToolOutcome::Failed { reason } = &refused.outcome else {
        panic!("a refusal is a failure: {:?}", refused.outcome);
    };
    assert!(
        reason.contains("`bench` is the name of 2 subagents"),
        "{reason}"
    );
    assert!(
        refused.payload.contains("bench · s-1-sub-2"),
        "{}",
        refused.payload
    );
    assert!(
        refused.payload.contains("bench · s-1-sub-3"),
        "{}",
        refused.payload
    );
    // An unknown string goes on unchanged - the runner answers for it.
    assert_eq!(resolve_child_in(&kids, "s-peer").unwrap(), "s-peer");
}

/// A child's label is the job's spelling, and it reads back. `slug · handle`, the bare handle
/// for a child nobody named, and the split recovers both - and refuses to read a `·` that has no
/// child's handle after it.
#[test]
fn a_childs_label_is_its_slug_and_handle_and_splits_back() {
    assert_eq!(
        subagent_label(Some("fix-login"), "s-1-sub-3"),
        "fix-login · s-1-sub-3"
    );
    assert_eq!(subagent_label(None, "s-1-sub-3"), "s-1-sub-3");
    assert_eq!(subagent_label(Some("  "), "s-1-sub-3"), "s-1-sub-3");
    assert_eq!(
        split_subagent_label("fix-login · s-1-sub-3"),
        (Some("fix-login"), "s-1-sub-3")
    );
    assert_eq!(split_subagent_label("s-1-sub-3"), (None, "s-1-sub-3"));
    assert_eq!(
        split_subagent_label("release-build · j65"),
        (None, "release-build · j65")
    );
    // A default runner keeps no names and labels by the handle.
    assert_eq!(Echo::default().label_of("sub-1"), "sub-1");
}

/// A plain `task` child's name: the one given, else the prompt's, unique among its siblings.
#[test]
fn a_task_childs_slug_is_given_or_derived_and_made_unique() {
    let taken = ["fix-the-login".to_string(), "bench".to_string()];
    let is_taken = |s: &str| taken.iter().any(|t| t == s);
    assert_eq!(
        child_slug(None, "Fix the login page.\nMore.", is_taken),
        "fix-the-login-page"
    );
    assert_eq!(child_slug(Some("bench"), "whatever", is_taken), "bench-2");
    assert_eq!(child_slug(Some(" "), "Bench it", is_taken), "bench-it");
}

/// The tools take the slug where they took the handle, and say the name back: `task` labels the
/// child it started, `task_result`, `task_message`, `task_resume` and `task_model` reach the runner
/// with the handle the slug stands for, and a shared name reaches nothing.
#[test]
fn the_task_tools_take_a_slug_and_name_the_child_by_it() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::{ToolCall, ToolOutcome};

    let runner = Arc::new(Named::family());
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner.clone())))
        .unwrap();
    reg.register(Box::new(TaskResultTool::new(runner.clone())))
        .unwrap();
    reg.register(Box::new(TaskMessageTool::new(runner.clone())))
        .unwrap();
    reg.register(Box::new(TaskResumeTool::new(runner.clone())))
        .unwrap();
    reg.register(Box::new(TaskModelTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let mut call = |name: &str, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: name.into(),
                arguments: args.into(),
            },
            &mut sink,
        )
    };

    // `task` with a name already taken: the next free one, and the result says it.
    let started = call(
        "task",
        r#"{"prompt": "run the benchmarks", "slug": "bench"}"#,
    );
    assert!(
        started
            .payload
            .contains("started subagent `bench-2 · s-1-sub-7`"),
        "{}",
        started.payload
    );
    // `task` with no name: the prompt's.
    let started = call("task", r#"{"prompt": "Audit the store schema"}"#);
    assert!(
        started
            .payload
            .contains("started subagent `audit-the-store-schema · s-1-sub-8`"),
        "{}",
        started.payload
    );
    // The read call and delivery once each: `next` carries the one, the payload the other.
    let card = started.render();
    assert_eq!(card.matches("task_result").count(), 1, "{card}");
    assert_eq!(
        card.matches(crate::builtins::DELIVERED).count(),
        1,
        "{card}"
    );
    // A name that cannot be one is refused before anything spawns.
    let bad = call("task", r#"{"prompt": "x", "slug": "a/b"}"#);
    assert!(
        matches!(bad.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        bad.outcome
    );
    assert_eq!(runner.kids.lock().unwrap().len(), 8, "nothing was spawned");

    runner.asked.lock().unwrap().clear();
    let got = call("task_result", r#"{"task": "fix-login"}"#);
    assert!(
        got.payload.contains("answer of s-1-sub-1"),
        "{}",
        got.payload
    );
    let told = call("task_message", r#"{"task": "bench-2", "text": "hurry"}"#);
    assert!(
        told.payload.contains("`s-1-sub-7` was told"),
        "{}",
        told.payload
    );
    let back = call("task_resume", r#"{"task": "survey"}"#);
    assert!(
        matches!(back.outcome, ToolOutcome::Backgrounded { .. }),
        "{:?}",
        back.outcome
    );
    let moved = call(
        "task_model",
        r#"{"task": "bench-2", "model": "deepseek/deepseek-flash"}"#,
    );
    assert!(
        moved.payload.contains("`s-1-sub-7` is set to answer on"),
        "{}",
        moved.payload
    );
    assert_eq!(
        runner.asked.lock().unwrap().as_slice(),
        ["s-1-sub-1", "s-1-sub-7", "s-1-sub-1-sub-2", "s-1-sub-7"],
        "each tool reached the runner with the handle the name stands for"
    );

    // A shared name reaches nothing, and says which children carry it.
    runner.asked.lock().unwrap().clear();
    for (tool, args) in [
        ("task_result", r#"{"task": "bench"}"#),
        ("task_message", r#"{"task": "bench", "text": "x"}"#),
        ("task_resume", r#"{"task": "bench"}"#),
        ("task_model", r#"{"task": "bench", "model": "x"}"#),
    ] {
        let refused = call(tool, args);
        assert!(
            matches!(refused.outcome, ToolOutcome::Failed { .. }),
            "{tool}: {:?}",
            refused.outcome
        );
        assert!(
            refused.payload.contains("bench · s-1-sub-2")
                && refused.payload.contains("bench · s-1-sub-3"),
            "{tool}: {}",
            refused.payload
        );
    }
    assert!(
        runner.asked.lock().unwrap().is_empty(),
        "no child was touched"
    );

    // The listing names each child by its label; one nobody named by its handle alone.
    let list = call("task_result", "{}");
    assert!(
        list.payload.contains("  fix-login · s-1-sub-1 — answered"),
        "{}",
        list.payload
    );
    assert!(
        list.payload.contains("  s-1-sub-4 — answered"),
        "{}",
        list.payload
    );
}

/// A registry holding only `task_model`, over the named family: the answer and the runner's log of
/// what it was handed are both read off the same call.
fn model_tool() -> (Arc<Named>, impl FnMut(&str) -> crate::ToolResult) {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let runner = Arc::new(Named::family());
    let mut reg = Registry::new();
    reg.register(Box::new(TaskModelTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    // The TempDir is moved into the backend and lives as long of `rt` as the call needs.
    (runner, move |args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_model".into(),
                arguments: args.into(),
            },
            &mut sink,
        )
    })
}

/// `task_model` carries the card's moment to the runner, in the card's own word, and the answer
/// names it: a parent that asked for `now` must not be told "at its own boundary". Leaving `when`
/// off is `turn-end`, the card's default - not a fifth moment and not silence about which one.
#[test]
fn task_model_takes_the_moment_the_card_offers() {
    use letibot_transcript::ToolOutcome;

    let (runner, mut call) = model_tool();
    for (given, word) in [
        (None, "turn-end"),
        (Some("turn-end"), "turn-end"),
        (Some("next-round"), "next-round"),
        (Some("now"), "now"),
        (Some("on-compaction"), "on-compaction"),
    ] {
        let args = match given {
            Some(w) => {
                format!(r#"{{"task": "fix-login", "model": "glm-coding/glm-5.4", "when": "{w}"}}"#)
            }
            None => r#"{"task": "fix-login", "model": "glm-coding/glm-5.4"}"#.to_string(),
        };
        let said = call(&args);
        assert!(
            !matches!(said.outcome, ToolOutcome::Failed { .. }),
            "{given:?}: {:?}",
            said.outcome
        );
        assert_eq!(
            runner.moved.lock().unwrap().as_slice(),
            [(
                "s-1-sub-1".to_string(),
                "glm-coding/glm-5.4".to_string(),
                word.to_string()
            )],
            "the runner was handed the moment the call named (or the default)"
        );
        assert!(
            said.payload.contains(word),
            "the answer names the moment it took: {}",
            said.payload
        );
        runner.moved.lock().unwrap().clear();
    }
}

/// A `when` that is not one of the four is refused in the tool, naming the four, and the child's
/// queue never sees the attempt: a line the child would have to guess at is worse than a refusal.
#[test]
fn an_unknown_moment_is_refused_and_nothing_is_queued() {
    use letibot_transcript::ToolOutcome;

    let (runner, mut call) = model_tool();
    for word in ["mid-round", "ask", "later"] {
        let refused = call(&format!(
            r#"{{"task": "fix-login", "model": "glm-coding/glm-5.4", "when": "{word}"}}"#
        ));
        assert!(
            matches!(refused.outcome, ToolOutcome::Failed { .. }),
            "{word}: {:?}",
            refused.outcome
        );
        for w in ModelWhen::WORDS {
            assert!(
                refused.payload.contains(w),
                "{word}: the fix must name the moments there are: {}",
                refused.payload
            );
        }
        assert!(
            runner.moved.lock().unwrap().is_empty(),
            "{word}: nothing reached the runner"
        );
    }
}

/// The running child's row says which model it answers on, when that changed and what is still
/// waiting. A child that never switched has no `since`: inventing one would claim a switch nobody
/// made, and a runner with nothing to read gets the row exactly as it was.
#[test]
fn a_running_childs_row_says_its_model_and_the_moment_it_landed() {
    use std::time::Duration;
    let status = TaskStatus::Running {
        note: None,
        child: Some(RunningChild {
            age: Duration::from_secs(45 * 60),
            quiet_for: Some(Duration::from_secs(8)),
            working: true,
            unknown: None,
            older_daemon: None,
        }),
    };
    let said = status
        .child_now_saying(Some(&ChildModel {
            model: "glm-coding/glm-5.4".into(),
            taken: Some(LandedModel {
                model: "glm-coding/glm-5.4".into(),
                when: "next-round".into(),
                at: "22:41".into(),
            }),
            waiting: Some(WaitingModel {
                model: "deepseek/deepseek-flash".into(),
                when: "now".into(),
            }),
        }))
        .expect("a working child has a row");
    assert!(
        said.contains("· on glm-coding/glm-5.4 since 22:41 (next-round)"),
        "{said}"
    );
    assert!(
        said.contains("· switching to deepseek/deepseek-flash at now"),
        "{said}"
    );

    // A moment that belongs to another switch is NOT said against this model: a per-turn override
    // or a fleet move changes what the child answers on without writing `model_taken`, and the row
    // would then name a time and a moment for a switch about a model it is not on.
    let stale = status
        .child_now_saying(Some(&ChildModel {
            model: "deepseek/deepseek-flash".into(),
            taken: Some(LandedModel {
                model: "glm-coding/glm-5.4".into(),
                when: "turn-end".into(),
                at: "22:41".into(),
            }),
            waiting: None,
        }))
        .expect("a working child has a row");
    assert!(stale.contains("· on deepseek/deepseek-flash"), "{stale}");
    assert!(
        !stale.contains("since") && !stale.contains("turn-end"),
        "the other switch's moment is not this model's: {stale}"
    );

    let plain = status
        .child_now_saying(Some(&ChildModel {
            model: "glm-coding/glm-5.4".into(),
            taken: None,
            waiting: None,
        }))
        .expect("the same child");
    assert!(plain.contains("· on glm-coding/glm-5.4"), "{plain}");
    assert!(!plain.contains("since"), "{plain}");

    assert_eq!(
        status.child_now(),
        status.child_now_saying(None),
        "a runner with no model to say draws the row it always drew"
    );
}

/// THE WIRING, not the clause: `task_result` ASKS its runner what the child answers on, so a daemon
/// that knows puts it in the answer and one that does not (every fake, `NoTaskRunner`) is said
/// exactly what it was said before. The clause itself is pinned by the test above; a runner that
/// answers and a row that never asks look the same from there.
#[test]
fn a_task_result_look_asks_its_runner_for_the_childs_model() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// A working child, and a runner that either knows what it answers on or does not.
    struct OnModel(Option<ChildModel>);
    impl TaskRunner for OnModel {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-m".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Running {
                note: None,
                child: Some(RunningChild {
                    age: Duration::from_secs(60),
                    quiet_for: Some(Duration::from_secs(2)),
                    working: true,
                    unknown: None,
                    older_daemon: None,
                }),
            }
        }
        fn child_model(&self, _h: &str) -> Option<ChildModel> {
            self.0.clone()
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-m".into()]
        }
    }

    let look = |on: Option<ChildModel>| {
        let runner: Arc<dyn TaskRunner> = Arc::new(OnModel(on));
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let mut reg = Registry::new();
        reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(backend));
        rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: r#"{"task": "sub-m"}"#.into(),
            },
            &mut crate::NullToolSink,
        )
    };

    let known = look(Some(ChildModel {
        model: "glm-coding/glm-5.4".into(),
        taken: Some(LandedModel {
            model: "glm-coding/glm-5.4".into(),
            when: "next-round".into(),
            at: "22:41".into(),
        }),
        waiting: Some(WaitingModel {
            model: "deepseek/deepseek-flash".into(),
            when: "on-compaction".into(),
        }),
    }));
    assert!(
        known
            .payload
            .contains("· on glm-coding/glm-5.4 since 22:41 (next-round)"),
        "the look names the model the child answers on: {}",
        known.payload
    );
    assert!(
        known
            .payload
            .contains("· switching to deepseek/deepseek-flash at on-compaction"),
        "and what it has been told and has not taken: {}",
        known.payload
    );

    let unknown = look(None);
    assert!(
        !unknown.payload.contains(" · on "),
        "a runner with nothing to read is said the row it always was: {}",
        unknown.payload
    );
}

/// THE ORDER, not the wiring: the model is read AFTER the wait this call asked for, so a switch that
/// lands while the parent is waiting is in the row the parent gets. Read before the look, this same
/// runner says the model the wait replaced.
#[test]
fn a_task_result_reads_the_childs_model_after_its_wait() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// A child that is moved onto another model exactly under the look, and knows it by then.
    struct MovedUnderTheWait {
        moved: AtomicBool,
    }

    impl TaskRunner for MovedUnderTheWait {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-m".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            // The wait is over, and the parent's switch landed inside it.
            self.moved.store(true, Ordering::SeqCst);
            TaskStatus::Running {
                note: None,
                child: Some(RunningChild {
                    age: Duration::from_secs(60),
                    quiet_for: Some(Duration::from_secs(2)),
                    working: true,
                    unknown: None,
                    older_daemon: None,
                }),
            }
        }
        fn child_model(&self, _h: &str) -> Option<ChildModel> {
            let model = if self.moved.load(Ordering::SeqCst) {
                "glm-coding/glm-5.4"
            } else {
                "deepseek/deepseek-chat"
            };
            Some(ChildModel {
                model: model.into(),
                taken: None,
                waiting: None,
            })
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-m".into()]
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(MovedUnderTheWait {
        moved: AtomicBool::new(false),
    });
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let said = rt.invoke(
        "t1",
        &letibot_transcript::ToolCall {
            id: "c0".into(),
            name: "task_result".into(),
            arguments: r#"{"task": "sub-m"}"#.into(),
        },
        &mut crate::NullToolSink,
    );
    assert!(
        said.payload.contains("· on glm-coding/glm-5.4"),
        "the row says the model the child answers on once its wait is over: {}",
        said.payload
    );
}

/// A worktree lives beside its repository when the layout says where - the operator's rule:
/// `~/Projects/<name>/<name>` keeps them in `~/Projects/<name>/worktrees`, an org folder of several
/// repositories in its own `worktrees/<repo>`, anything else in `.claude/worktrees` as before.
#[test]
fn a_worktree_goes_where_the_layout_says() {
    let root = std::env::temp_dir().join(format!("letibot-wthome-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let named = root.join("letibot/letibot");
    std::fs::create_dir_all(named.join(".git")).unwrap();
    assert_eq!(
        worktree_path(named.to_str().unwrap(), "fix"),
        format!("{}/letibot/worktrees/agent-fix", root.display())
    );
    let org = root.join("stroppy-io");
    for r in ["stroppy", "stroppy-io.github.io"] {
        std::fs::create_dir_all(org.join(r).join(".git")).unwrap();
    }
    assert_eq!(
        worktree_path(org.join("stroppy").to_str().unwrap(), "fix"),
        format!("{}/stroppy-io/worktrees/stroppy/agent-fix", root.display())
    );
    let lone = root.join("solo/tool");
    std::fs::create_dir_all(lone.join(".git")).unwrap();
    assert_eq!(
        worktree_path(lone.to_str().unwrap(), "fix"),
        format!("{}/.claude/worktrees/agent-fix", lone.display()),
        "any other layout keeps them inside the repository"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `where: "host:NAME"` names a machine the operator declared, or it names nothing. The refusal is
/// the interesting half: a name that is not in the file must spawn nothing and must say which names
/// the file does have, since a refusal the caller cannot act on is no answer.
#[test]
fn a_remote_placement_needs_a_host_the_operator_declared() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let hosts = crate::remote::Hosts::parse(
        "[host.lab2x1]\nhostname = \"lab2x1\"\nuser = \"dead\"\nroot = \"~/letibot-remote\"\n",
    )
    .expect("it parses");
    let runner: Arc<dyn TaskRunner> = Arc::new(Echo::default());
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner.clone()).with_hosts(hosts)))
        .unwrap();
    reg.register(Box::new(TaskResultTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let run = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, tool: &str, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: tool.into(),
                arguments: args.into(),
            },
            sink,
        )
        .payload
    };

    // A host that is there: the child is started, and the spec carries which one.
    let placed = run(
        &mut rt,
        &mut sink,
        "task",
        r#"{"prompt": "run the suite", "where": "host:lab2x1"}"#,
    );
    assert!(placed.contains("started subagent"), "{placed}");
    // What the child was actually started with, read back from the runner: the name is
    // in the spec, so a remote child is a child on that machine and not a host one.
    let collected = run(&mut rt, &mut sink, "task_result", r#"{"task": "sub-1"}"#);
    assert!(collected.contains("@host:lab2x1"), "{collected}");

    // A host that is not: nothing spawns, and the ones that are there are listed.
    let refused = run(
        &mut rt,
        &mut sink,
        "task",
        r#"{"prompt": "x", "where": "host:lab2"}"#,
    );
    assert!(refused.contains("lab2x1"), "{refused}");
    assert!(refused.contains("Nothing was spawned"), "{refused}");
    assert!(!refused.contains("started subagent `sub-2`"), "{refused}");

    // An empty name is its own sentence rather than a lookup of "".
    let empty = run(
        &mut rt,
        &mut sink,
        "task",
        r#"{"prompt": "x", "where": "host:"}"#,
    );
    assert!(empty.contains("needs a name"), "{empty}");
}

/// From the Mac's arangodb session: `where: host:NAME` and `model: PROVIDER/MODEL` are the
/// same shape — a word, a slash at most — so a provider's name typed into `where` was refused as an
/// unknown host and said nothing about the file that did know it. The refusal has to name the other
/// argument, and only for a word that really is a door.
#[test]
fn a_where_that_names_a_provider_says_where_that_word_lives() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let hosts = crate::remote::Hosts::parse(
        "[host.lab2x1]\nhostname = \"lab2x1\"\nuser = \"dead\"\nroot = \"~/letibot-remote\"\n",
    )
    .expect("it parses");
    let runner: Arc<dyn TaskRunner> = Arc::new(Echo::default());
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskTool::new(runner.clone())
            .with_hosts(hosts)
            .with_providers(vec!["glm-coding".to_string(), "deepseek".to_string()]),
    ))
    .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let run = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, where_: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task".into(),
                arguments: format!(r#"{{"prompt": "x", "where": "{where_}"}}"#),
            },
            sink,
        )
        .payload
    };

    // A door's name where a machine belongs, in every spelling the mistake comes in: the refusal
    // says what the word is, which file knows it, and where it goes instead.
    for where_ in ["glm-coding", "host:glm-coding", "GLM-coding/glm-4.6"] {
        let refused = run(&mut rt, &mut sink, where_);
        assert!(
            refused.contains("`glm-coding` is a provider")
                && refused.contains("model: glm-coding/<model>"),
            "`where: {where_}`: {refused}"
        );
        assert!(refused.contains("Nothing was spawned"), "{refused}");
    }

    // A word that is in neither file keeps the old refusal, with the hosts it does know and no
    // provider invented for it.
    let refused = run(&mut rt, &mut sink, "lab2");
    assert!(!refused.contains("is a provider"), "{refused}");
    assert!(refused.contains("not a placement"), "{refused}");
    // And a near-miss on a real host is still answered with the hosts, not with a door.
    let refused = run(&mut rt, &mut sink, "host:lab2");
    assert!(!refused.contains("is a provider"), "{refused}");
    assert!(refused.contains("lab2x1"), "{refused}");
}

/// `parent` is a HANDLE, not a name: the reserved word a child answers its parent with. It resolves
/// to the parent's id, so the model never carries a thirty-character string, and a session at the
/// top of its tree is refused by name. A child called `parent` does not shadow it.
#[test]
fn parent_is_a_reserved_handle_and_a_root_is_refused_by_name() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner with one child whose SLUG is `parent`, and a parent of its own.
    struct Named(Option<String>, std::sync::Mutex<Vec<(String, String)>>);

    impl TaskRunner for Named {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn children(&self) -> Vec<ChildName> {
            vec![ChildName {
                handle: "sub-a-child-called-parent".into(),
                slug: Some(PARENT_HANDLE.into()),
                own: true,
                lost: None,
            }]
        }
        fn parent(&self) -> Option<String> {
            self.0.clone()
        }
        fn send(&self, handle: &str, text: &str) -> Result<String, String> {
            self.1
                .lock()
                .unwrap()
                .push((handle.to_string(), text.to_string()));
            Ok(format!("`{handle}` was told"))
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    let call = |runner: Arc<Named>, args: &str| {
        let mut reg = Registry::new();
        reg.register(Box::new(TaskMessageTool::new(runner.clone())))
            .unwrap();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(backend));
        let mut sink = crate::NullToolSink;
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: "task_message".into(),
                arguments: args.into(),
            },
            &mut sink,
        )
    };

    // A child of a session: the word resolves to the parent's id, not to the child named `parent`.
    let child = Arc::new(Named(
        Some("s-the-father".into()),
        std::sync::Mutex::new(Vec::new()),
    ));
    let said = call(child.clone(), r#"{"task": "parent", "text": "it is done"}"#);
    assert!(
        matches!(said.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?} — {}",
        said.outcome,
        said.payload
    );
    assert_eq!(
        child.1.lock().unwrap().as_slice(),
        [("s-the-father".to_string(), "it is done".to_string())],
        "`parent` addressed the parent's id, and the child called `parent` was not touched"
    );

    // A session at the top of its tree: refused, and the sentence is about the tree.
    let root = Arc::new(Named(None, std::sync::Mutex::new(Vec::new())));
    let refused = call(root.clone(), r#"{"task": "parent", "text": "hello"}"#);
    match &refused.outcome {
        // `Invocation::failed(reason, payload)` - the reason is the tool's one-line refusal and
        // the payload is the sentence the model reads, so both are checked where they live.
        letibot_transcript::ToolOutcome::Failed { reason } => assert!(
            reason.contains("no parent to speak to"),
            "the refusal names the tree: {reason}"
        ),
        other => panic!("a root was not refused: {other:?} — {}", refused.payload),
    }
    assert!(
        refused.payload.contains("nothing started this one"),
        "{}",
        refused.payload
    );
    assert!(
        root.1.lock().unwrap().is_empty(),
        "nothing was sent from a session with no parent"
    );

    // And any other handle still goes through the ordinary resolution: the slug `parent` is
    // reachable by its HANDLE, which is what a name that is reserved must not take away.
    let by_handle = call(
        child.clone(),
        r#"{"task": "sub-a-child-called-parent", "text": "and you"}"#,
    );
    assert!(
        matches!(by_handle.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?} — {}",
        by_handle.outcome,
        by_handle.payload
    );
    assert_eq!(
        child.1.lock().unwrap().last().cloned(),
        Some((
            "sub-a-child-called-parent".to_string(),
            "and you".to_string()
        ))
    );
}

/// A child with no record's row says how far it got, the class and not one fixed sentence: a parent
/// reading the list must be able to tell a child that died mid-`bash` from one that never opened.
/// And no row may name a cause the list does not know: why the row is missing is the store's class.
#[test]
fn a_lost_childs_row_says_how_far_it_got() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// Three children with no record - two that stopped somewhere different, and one that got as
    /// far as an answer - and the status each of them is read as.
    struct Lost;
    impl TaskRunner for Lost {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            unreachable!("this test only reads")
        }
        fn collect(&self, handle: &str, _t: Duration) -> TaskStatus {
            match handle {
                "s-1-sub-answered" => TaskStatus::Done {
                    answer: "the sweep is in".into(),
                    child: None,
                },
                _ => TaskStatus::Failed {
                    why: "nothing is running it, and no record of it was ever written".into(),
                },
            }
        }
        fn started(&self) -> Vec<String> {
            vec![
                "s-1-sub-midcall".into(),
                "s-1-sub-never".into(),
                "s-1-sub-answered".into(),
            ]
        }
        fn children(&self) -> Vec<ChildName> {
            let lost = |handle: &str, how: LostChild| ChildName {
                handle: handle.into(),
                slug: None,
                own: true,
                lost: Some(how),
            };
            vec![
                lost(
                    "s-1-sub-midcall",
                    LostChild::Stopped("after `bash`'s result".into()),
                ),
                lost(
                    "s-1-sub-never",
                    LostChild::Stopped("before it wrote a single row".into()),
                ),
                lost("s-1-sub-answered", LostChild::Answered),
            ]
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Lost);
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let listed = rt
        .invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: "{}".into(),
            },
            &mut crate::NullToolSink,
        )
        .payload;
    eprintln!("--- the list ---\n{listed}");
    let row = |handle: &str| {
        listed
            .lines()
            .find(|l| l.contains(handle))
            .unwrap_or_else(|| panic!("`{handle}` is not listed: {listed}"))
            .to_string()
    };

    // Two children of the same class read differently, which is the whole defect: the one that
    // died after `bash`'s result says so, and the one that never opened says that instead.
    let mid = row("s-1-sub-midcall");
    let never = row("s-1-sub-never");
    assert_ne!(mid, never, "two classes, one sentence: {mid} / {never}");
    assert!(mid.contains("after `bash`'s result"), "{mid}");
    assert!(
        never.contains("before it wrote a single row"),
        "the child that never opened says so: {never}"
    );
    assert!(
        mid.contains("gone with no answer") && never.contains("gone with no answer"),
        "neither answered: {mid} / {never}"
    );

    // The one that answered is not drawn as one that did not - and its text is named for what
    // it is, because nothing recorded a settlement.
    let answered = row("s-1-sub-answered");
    assert!(answered.contains("answered"), "{answered}");
    assert!(answered.contains(NOT_A_FINISHED_ANSWER), "{answered}");
    assert!(!answered.contains("gone with no answer"), "{answered}");

    // No row claims a cause it was not given. The list knows the row is missing; why is the
    // store's to say, and it said nothing to this door.
    for r in [&mid, &never, &answered] {
        assert!(!r.contains("refused"), "a cause nobody measured: {r}");
        assert!(!r.contains("store"), "a cause nobody measured: {r}");
    }
    // And each is ONE line, so a list of thirty children is thirty lines.
    assert_eq!(listed.lines().count(), 4, "{listed}");
}

/// `task_result task=<handle>` on a child with no record does not hand its text over as an answer:
/// the caveat comes first, and it survives the shape a payload is cut to. An interrupted turn comes
/// back as an answer whatever the child had written, so a bare text would read as its last word.
#[test]
fn a_lost_childs_answer_says_it_is_not_a_finished_answer() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    /// One child with no record that ends on an answer, and one recorded child that does too - the
    /// second is the control: a recorded answer is an answer, and nothing may be prefixed to it.
    struct Two;
    impl TaskRunner for Two {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            unreachable!("this test only reads")
        }
        fn collect(&self, handle: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Done {
                answer: format!("the text of {handle}"),
                child: None,
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["s-1-sub-lost".into(), "s-1-sub-kept".into()]
        }
        // The lost child is deliberately NOT in the list: the list is the children a record was due
        // for, and a child from before the store recorded any is one a model may still name, so
        // reading the class out of the list would leave exactly those answers bare.
        fn children(&self) -> Vec<ChildName> {
            vec![ChildName {
                handle: "s-1-sub-kept".into(),
                slug: Some("kept".into()),
                own: true,
                lost: None,
            }]
        }
        fn lost(&self, handle: &str) -> Option<LostChild> {
            (handle == "s-1-sub-lost").then_some(LostChild::Answered)
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Two);
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let ask = |handle: &str| {
        rt.invoke(
            "t1",
            &letibot_transcript::ToolCall {
                id: "c0".into(),
                name: "task_result".into(),
                arguments: format!(r#"{{"task": "{handle}"}}"#),
            },
            &mut crate::NullToolSink,
        )
    };

    let lost = ask("s-1-sub-lost");
    eprintln!("--- the answer ---\n{}", lost.payload);
    assert!(
        lost.payload.starts_with(NOT_A_FINISHED_ANSWER),
        "the caveat is the FIRST thing read, so no truncation drops it: {}",
        lost.payload
    );
    assert!(
        lost.payload.contains("the text of s-1-sub-lost"),
        "and the text is still there, under it: {}",
        lost.payload
    );
    // Where the rest of it is - a parent that wants the whole turn is told the door, in the
    // same sentence that says the answer is not one.
    assert!(
        lost.payload
            .contains("`transcript` with session=\"s-1-sub-lost\""),
        "{}",
        lost.payload
    );
    // Nothing claims the child finished, and nothing claims a cause nobody measured.
    assert!(!lost.payload.contains("refused"), "{}", lost.payload);

    // A recorded child's answer is untouched - this is a caveat about a missing record, and a
    // child whose settlement was written down has none of it.
    let kept = ask("s-1-sub-kept");
    assert_eq!(
        kept.payload, "the text of s-1-sub-kept",
        "a recorded child's answer is its answer, byte for byte"
    );
}

/// A `task` that names skills carries them to the spawn, and a name nothing answers to is a
/// refusal before anything starts - the brief's own rule: an unknown skill is refused by name,
/// never silently a child without the instructions its parent asked for.
#[test]
fn a_task_that_names_skills_carries_them_and_refuses_an_unknown_one() {
    use crate::builtins::skill::{Skill, SkillRegistry, SkillSource};
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// Records what each spawn was asked, so the spec itself can be read back.
    struct Specs(std::sync::Mutex<Vec<TaskSpec>>);
    impl TaskRunner for Specs {
        fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
            let mut g = self.0.lock().unwrap();
            g.push(spec.clone());
            Ok(format!("sub-{}", g.len()))
        }
        fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn started(&self) -> Vec<String> {
            Vec::new()
        }
    }

    let specs = Arc::new(Specs(std::sync::Mutex::new(Vec::new())));
    let skills = Arc::new(SkillRegistry::new(vec![Skill::new(
        "release",
        "cut a release",
        "tag, push, write the notes",
        SkillSource::Operator,
    )]));
    let d = crate::backend::tempdir::TempDir::new();
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskTool::new(specs.clone()).with_skills(skills.clone()),
    ))
    .unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let run = |rt: &mut ToolRuntime, sink: &mut crate::NullToolSink, args: &str| {
        rt.invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task".into(),
                arguments: args.into(),
            },
            sink,
        )
        .payload
    };

    run(
        &mut rt,
        &mut sink,
        r#"{"prompt": "cut 0.5.2", "skills": ["release"]}"#,
    );
    let spawned = specs.0.lock().unwrap().clone();
    assert_eq!(spawned.len(), 1, "the child started");
    assert_eq!(spawned[0].skills, vec!["release".to_string()]);

    // An unknown name is refused BY NAME, and nothing is spawned for it.
    let refused = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task".into(),
            arguments: r#"{"prompt": "cut it", "skills": ["relese"]}"#.into(),
        },
        &mut sink,
    );
    let said = match &refused.outcome {
        letibot_transcript::ToolOutcome::Failed { reason } => reason.clone(),
        other => panic!("a refusal, not {other:?}: {}", refused.payload),
    };
    assert!(said.contains("relese"), "{said}");
    assert!(said.contains("release"), "the names there are: {said}");
    assert_eq!(
        specs.0.lock().unwrap().len(),
        1,
        "nothing was spawned: {said}"
    );
}

/// A seat seated [`TaskReach::OwnChildren`] reads and corrects only the children it was handed.
/// The daemon's runner reaches any live id, so a tool that trusted the handle alone would let
/// this seat address a peer.
#[test]
fn a_seat_that_may_reach_only_its_children_refuses_every_other_session() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::{ToolCall, ToolOutcome};

    /// One child, and a record of every handle reached for - so "it was never read" is a fact
    /// about the runner and not about the sentence a refusal printed.
    struct OneChild {
        read: std::sync::Mutex<Vec<String>>,
        sent: std::sync::Mutex<Vec<String>>,
    }
    impl TaskRunner for OneChild {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-reviewer".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn look(&self, handle: &str, timeout: std::time::Duration) -> TaskStatus {
            self.read.lock().unwrap().push(handle.to_string());
            self.collect(handle, timeout)
        }
        fn children(&self) -> Vec<ChildName> {
            vec![ChildName {
                handle: "sub-reviewer".into(),
                slug: Some("review-9f2".into()),
                own: true,
                lost: None,
            }]
        }
        fn send(&self, handle: &str, _text: &str) -> Result<String, String> {
            self.sent.lock().unwrap().push(handle.to_string());
            Ok(format!("`{handle}` was told"))
        }
    }

    let runner = Arc::new(OneChild {
        read: std::sync::Mutex::new(Vec::new()),
        sent: std::sync::Mutex::new(Vec::new()),
    });
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskResultTool::new(runner.clone()).with_reach(TaskReach::own_children()),
    ))
    .unwrap();
    reg.register(Box::new(
        TaskMessageTool::new(runner.clone()).with_reach(TaskReach::own_children()),
    ))
    .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;

    // A peer's id, on both verbs: neither is this seat's child, so neither reaches the runner.
    for (verb, args) in [
        ("task_message", r#"{"task": "s-a-peer", "text": "hi"}"#),
        ("task_result", r#"{"task": "s-a-peer"}"#),
    ] {
        let refused = rt.invoke(
            "t1",
            &ToolCall {
                id: "c1".into(),
                name: verb.into(),
                arguments: args.into(),
            },
            &mut sink,
        );
        let why = match &refused.outcome {
            ToolOutcome::Failed { reason } => reason.clone(),
            other => panic!("{verb} on a peer should have been refused, not {other:?}"),
        };
        assert!(
            why.contains("not one of this session's children"),
            "{verb}: {why}"
        );
        assert!(
            refused.payload.contains("Nothing was"),
            "{verb}: {}",
            refused.payload
        );
    }
    assert!(
        runner.read.lock().unwrap().is_empty() && runner.sent.lock().unwrap().is_empty(),
        "the runner was never asked about a session this seat does not hold: read {:?}, sent {:?}",
        runner.read.lock().unwrap(),
        runner.sent.lock().unwrap()
    );

    // Its own reviewer is reached by name and by handle, and read.
    let sent = rt.invoke(
        "t1",
        &ToolCall {
            id: "c2".into(),
            name: "task_message".into(),
            arguments: r#"{"task": "review-9f2", "text": "re-read the diff"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(sent.outcome, ToolOutcome::Ok),
        "{:?} — {}",
        sent.outcome,
        sent.payload
    );
    assert_eq!(
        runner.sent.lock().unwrap().as_slice(),
        ["sub-reviewer".to_string()],
        "the name resolved to the handle"
    );
    let read = rt.invoke(
        "t1",
        &ToolCall {
            id: "c3".into(),
            name: "task_result".into(),
            arguments: r#"{"task": "sub-reviewer"}"#.into(),
        },
        &mut sink,
    );
    assert_eq!(
        runner.read.lock().unwrap().as_slice(),
        ["sub-reviewer".to_string()],
        "its own child was read: {:?} — {}",
        read.outcome,
        read.payload
    );

    // And each description says what its seat will do about a stranger, so no model is promised a
    // door that refuses it.
    let narrow = TaskMessageTool::new(runner.clone())
        .with_reach(TaskReach::own_children())
        .schema();
    assert!(
        narrow
            .description
            .contains("Only the children this session started may be addressed"),
        "{}",
        narrow.description
    );
    let wide = TaskMessageTool::new(runner.clone()).schema();
    assert!(
        wide.description.contains("the id of any live session")
            && !wide
                .description
                .contains("Only the children this session started"),
        "{}",
        wide.description
    );
    let narrow = TaskResultTool::new(runner)
        .with_reach(TaskReach::own_children())
        .schema();
    assert!(
        narrow
            .description
            .contains("Only the children this session started may be read"),
        "{}",
        narrow.description
    );
}

/// A child still starting is kept for, not refused: the runner's own answer - the kept sentence -
/// is passed through as the success it is, and the description says so, so no model holds a
/// correction and retries it by hand.
#[test]
fn a_message_to_a_child_still_starting_is_kept_and_the_tool_says_so() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::{ToolCall, ToolOutcome};

    struct Keeps;
    impl TaskRunner for Keeps {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-queued".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn send(&self, handle: &str, _text: &str) -> Result<String, String> {
            Ok(format!(
                "`{handle}` is queued for a `[subagents]` place and has not opened. The message \
                 is KEPT instead: written to the store now."
            ))
        }
    }
    let runner = Arc::new(Keeps);
    let mut reg = Registry::new();
    reg.register(Box::new(TaskMessageTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));

    let kept = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_message".into(),
            arguments: r#"{"task": "sub-queued", "text": "the parser half first"}"#.into(),
        },
        &mut crate::NullToolSink,
    );
    assert!(
        matches!(kept.outcome, ToolOutcome::Ok),
        "a kept message is a success, not `was not messaged`: {}",
        kept.payload
    );
    assert!(kept.payload.contains("KEPT"), "{}", kept.payload);
    let said = TaskMessageTool::new(runner).schema().description;
    assert!(
        said.contains("kept in the") && said.contains("after its brief"),
        "{said}"
    );
}

/// A runner that keeps the spec it was handed, so a spawn's perimeter can be asserted rather
/// than inferred: nothing here is a session.
struct KeepsSpec(std::sync::Mutex<Vec<TaskSpec>>);

impl TaskRunner for KeepsSpec {
    fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        self.0.lock().unwrap().push(spec.clone());
        Ok("s-kept".into())
    }

    fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
        TaskStatus::Running {
            note: None,
            child: None,
        }
    }
}

/// The operator's answer to a widening, recorded: what was asked, and what they said.
struct Answers {
    said: PerimeterGrant,
    asked: std::sync::Mutex<Vec<crate::exec::perimeter::PerimeterAsk>>,
}

impl Answers {
    fn answer(&self, ask: &crate::exec::perimeter::PerimeterAsk) -> PerimeterGrant {
        self.asked.lock().unwrap().push(ask.clone());
        self.said.clone()
    }
}

/// [`Answers`] behind the runtime's own `Box<dyn Gate>`, which the runtime owns.
struct Asked(Arc<Answers>);

impl crate::runtime::Gate for Asked {
    fn admit(&mut self, _call: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
        crate::runtime::GateDecision::Admit
    }

    fn grant_perimeter(&mut self, ask: &crate::exec::perimeter::PerimeterAsk) -> PerimeterGrant {
        self.0.answer(ask)
    }
}

/// A child asking for more than its parent holds is a CARD, even at allow-all: refused, nothing
/// is spawned and the refusal carries the operator's words; granted, that child alone carries the
/// widening.
#[test]
fn a_child_wider_than_its_parent_is_a_card_and_a_denial_spawns_nothing() {
    use crate::exec::perimeter::{Perimeter, Secret, WidenItem};
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let host = home.join("perimeter-fixture-data");
    std::fs::create_dir_all(&host).expect("a fixture directory");
    let parent = Perimeter::default_for(crate::exec::seat::Level::Tight);
    let want = format!(
        "{{\"grants_ro\": [\"{}\"], \"because\": \"the child removes the placements\"}}",
        host.display()
    );

    let spawn = |said: PerimeterGrant| {
        let runner = Arc::new(KeepsSpec(std::sync::Mutex::new(Vec::new())));
        let mut reg = Registry::new();
        reg.register(Box::new(TaskTool::new(runner.clone())))
            .unwrap();
        let d = crate::backend::tempdir::TempDir::new();
        let backend = crate::backend::HostBackend::new(d.path()).unwrap();
        let answers = Arc::new(Answers {
            said,
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let rt = ToolRuntime::new(reg, Box::new(backend))
            .with_gate(Box::new(Asked(answers.clone())))
            .with_perimeter(std::sync::Arc::new(parent.clone()));
        (rt, answers, runner)
    };
    let mut sink = crate::NullToolSink;

    // Denied: the card was raised with the reason, and nothing was spawned.
    let (rt, answers, runner) = spawn(PerimeterGrant::Refused("not on a shared box".into()));
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task".into(),
            arguments: format!("{{\"prompt\": \"clean up\", \"widen\": {want}}}"),
        },
        &mut sink,
    );
    assert!(
        !matches!(r.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?}",
        r.outcome
    );
    assert!(r.payload.contains("not on a shared box"), "{}", r.payload);
    assert!(
        runner.0.lock().unwrap().is_empty(),
        "a denied widening spawned"
    );
    {
        let asked = answers.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "one card, not none");
        assert_eq!(
            asked[0].items,
            vec![WidenItem::ReadOnly(host.clone())],
            "{:?}",
            asked[0]
        );
        assert_eq!(
            asked[0].because.as_deref(),
            Some("the child removes the placements")
        );
    }

    // Granted: the child carries exactly what the operator allowed, and nothing else.
    let (rt, answers, runner) = spawn(PerimeterGrant::Granted);
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c2".into(),
            name: "task".into(),
            arguments: format!("{{\"prompt\": \"clean up\", \"widen\": {want}}}"),
        },
        &mut sink,
    );
    assert!(
        matches!(
            r.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?} — {}",
        r.outcome,
        r.payload
    );
    {
        let kept = runner.0.lock().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].widen, vec![WidenItem::ReadOnly(host.clone())]);
        assert_eq!(
            kept[0].widen_because.as_deref(),
            Some("the child removes the placements")
        );
    }
    assert_eq!(answers.asked.lock().unwrap().len(), 1);
    assert!(!Secret::ALL.is_empty());
    std::fs::remove_dir_all(&host).ok();
}

/// The ordinary seat is unchanged by that: a session a person is in still addresses a peer by its
/// id, which is the door the narrowing must not have closed for everybody.
#[test]
fn an_ordinary_seat_still_reaches_a_peer_by_its_id() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// A runner with no children that records who it was asked to say something to.
    struct Peer(std::sync::Mutex<Vec<String>>);
    impl TaskRunner for Peer {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Err("no spawns here".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn send(&self, handle: &str, _text: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(handle.to_string());
            Ok(format!("`{handle}` was told"))
        }
    }

    let runner = Arc::new(Peer(std::sync::Mutex::new(Vec::new())));
    let mut reg = Registry::new();
    reg.register(Box::new(TaskMessageTool::new(runner.clone())))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let asked = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_message".into(),
            arguments: r#"{"task": "s-a-peer", "text": "hello"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(asked.outcome, letibot_transcript::ToolOutcome::Ok),
        "{:?} — {}",
        asked.outcome,
        asked.payload
    );
    assert_eq!(
        runner.0.lock().unwrap().as_slice(),
        ["s-a-peer".to_string()],
        "the default reach addresses the id it was given"
    );
}

/// A child whose turn ended with a job killed under it is not a finish: `task_result` answers with
/// an abstention carrying the child's own words and what died, so nothing a parent reads can take
/// it for the work being done.
#[test]
fn a_child_finished_over_a_killed_job_is_not_answered_as_a_finish() {
    /// A runner whose child settled as `Killed`.
    struct KilledJob;
    impl TaskRunner for KilledJob {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-k".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Killed {
                answer: "the sleep was still going when I stopped".into(),
                why: "[subagent jobs] 1 background job(s) were still running in the subagent's \
                      VM when it was closed after its turn, and died with it: `sleep · j9`."
                    .into(),
            }
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-k".into()]
        }
    }

    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(Arc::new(KilledJob))))
        .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let said = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_result".into(),
            arguments: r#"{"task": "sub-k"}"#.into(),
        },
        &mut sink,
    );
    // The headline is the outcome's, not the body's: that is how an abstention is recognised.
    assert!(
        matches!(
            &said.outcome,
            letibot_transcript::ToolOutcome::Abstained { reason }
                if reason.contains("a job killed under it")
        ),
        "a finish over a killed job read as {:?}: {}",
        said.outcome,
        said.payload
    );
    assert!(
        said.payload.contains("`sleep · j9`"),
        "the kill names the job: {}",
        said.payload
    );
    assert!(
        said.payload
            .contains("the sleep was still going when I stopped"),
        "the child's own words go with it: {}",
        said.payload
    );
}

/// The roles a seat may start are LISTED, with the one line each, so a model chooses one instead of
/// finding out from a refusal - and a name that is not on the list is refused WITH the list, because
/// a refusal that says only "no" leaves the model guessing at a word it cannot have.
#[test]
fn the_roles_this_seat_may_start_are_listed_and_anything_else_is_refused_with_them() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let runner = Arc::new(Echo::default());
    let mut reg = Registry::new();
    reg.register(Box::new(TaskTool::new(runner.clone()).with_roles(vec![
        RoleOffer {
            name: "coder".into(),
            purpose: "writes, edits and runs code".into(),
        },
        RoleOffer {
            name: "explore".into(),
            purpose: "surveys the tree read-only".into(),
        },
    ])))
    .unwrap();
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let mut sink = crate::NullToolSink;
    let schema = rt
        .registry
        .schemas()
        .into_iter()
        .find(|s| s.name == "task")
        .unwrap();
    // The description names both profiles and what each is for...
    for want in [
        "coder — writes, edits and runs code",
        "explore — surveys the tree read-only",
        "defaults to `coder`",
    ] {
        assert!(
            schema.description.contains(want),
            "`{want}`: {}",
            schema.description
        );
    }
    // ...and so does the argument's own description, which is what a model reads when it fills it.
    let role_arg = schema.parameters["properties"]["role"]["description"]
        .as_str()
        .expect("a description")
        .to_string();
    assert!(role_arg.contains("explore"), "{role_arg}");

    // A name that is not on the list never reaches the runner, and the sentence carries the list.
    let refused = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task".into(),
            arguments: r#"{"prompt": "have a look", "role": "gatekeeper"}"#.into(),
        },
        &mut sink,
    );
    let said = match &refused.outcome {
        letibot_transcript::ToolOutcome::Failed { reason } => reason.clone(),
        other => panic!("a role this seat may not start must be refused, not {other:?}"),
    };
    assert!(said.contains("gatekeeper"), "{said}");
    assert!(
        refused.payload.contains("coder, explore"),
        "the refusal names the roles it could have had: {}",
        refused.payload
    );
    assert!(
        runner.answers.lock().unwrap().is_empty(),
        "nothing was spawned"
    );

    // A role ON the list starts, and the spec carries the word the caller used.
    let started = rt.invoke(
        "t1",
        &ToolCall {
            id: "c2".into(),
            name: "task".into(),
            arguments: r#"{"prompt": "have a look", "role": "explore"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(
            started.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "{:?} — {}",
        started.outcome,
        started.payload
    );
    assert!(
        runner.answers.lock().unwrap()[0].1.starts_with("explore"),
        "{:?}",
        runner.answers.lock().unwrap()
    );
}

#[test]
fn task_result_on_a_guessed_name_names_the_children_there_are() {
    use crate::runtime::{Registry, ToolRuntime};
    use std::time::Duration;

    struct Two;
    impl TaskRunner for Two {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-a".into())
        }
        fn collect(&self, _h: &str, _t: Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn started(&self) -> Vec<String> {
            vec!["sub-a".into(), "sub-b".into()]
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Two);
    let d = crate::backend::tempdir::TempDir::new();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let mut reg = Registry::new();
    reg.register(Box::new(TaskResultTool::new(runner))).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let r = rt.invoke(
        "t1",
        &letibot_transcript::ToolCall {
            id: "c0".into(),
            name: "task_result".into(),
            arguments: r#"{"task": "queue-layer-error"}"#.into(),
        },
        &mut crate::NullToolSink,
    );
    let text = format!("{:?} {}", r.outcome, r.payload);
    assert!(
        text.contains("no subagent called `queue-layer-error`"),
        "{text}"
    );
    assert!(text.contains("sub-a") && text.contains("sub-b"), "{text}");
}

/// A brief that points a confined child at a sibling unit's artifacts would be refused reads the
/// parent never hears about. The spawn's answer names the paths the child cannot reach, so the
/// parent copies them in or rephrases; nothing is widened.
#[test]
fn a_brief_that_names_paths_outside_the_childs_tree_is_said_in_the_answer() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let d = crate::backend::tempdir::TempDir::new();
    let root = d.path();
    let unit = root.join("wt").join("agent-review");
    std::fs::create_dir_all(&unit).unwrap();
    let sibling = root.join("artifacts").join("unit-2").join("report.md");

    struct Placed(WorktreePlacement);
    impl TaskRunner for Placed {
        fn start(&self, _p: &str, _s: &TaskSpec) -> Result<String, String> {
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            _s: &TaskSpec,
            _w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            std::fs::create_dir_all(&self.0.path).map_err(|e| e.to_string())?;
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: self.0.clone(),
            })
        }
    }

    let runner: Arc<dyn TaskRunner> = Arc::new(Placed(WorktreePlacement {
        path: unit.display().to_string(),
        branch: "agent/review".into(),
        base_sha: "deadbeef".into(),
        main_tree: false,
    }));
    let mut reg = Registry::new();
    reg.register(Box::new(TaskStartTool::new(runner))).unwrap();
    let backend = crate::backend::HostBackend::new(root).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let prompt = format!(
        "Review the unit's work. The context is in `{}` and the checklist in ../shared/checklist.md.",
        sibling.display()
    );
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "task_start".into(),
            arguments: serde_json::json!({ "prompt": prompt, "slug": "review" }).to_string(),
        },
        &mut crate::NullToolSink,
    );
    assert!(
        r.payload.contains(&sibling.display().to_string()),
        "the path the child cannot reach is named: {}",
        r.payload
    );
    assert!(
        r.payload.contains("../shared/checklist.md"),
        "and so is the relative one that climbs out of its tree: {}",
        r.payload
    );
    assert!(
        r.payload.contains("will not hold"),
        "said as a fact about its view: {}",
        r.payload
    );
    assert!(
        r.payload.contains("not widened"),
        "and never as a widening: {}",
        r.payload
    );
}

/// The scan itself: what counts as a path in a brief, and what does not. A URL, a program under a
/// system root and a bare word are not things a parent can copy into the child's tree, and the
/// paths a child's own tree holds are not worth a line of the answer.
#[test]
fn the_brief_scan_reads_paths_and_ignores_everything_else() {
    let d = crate::backend::tempdir::TempDir::new();
    let root = d.path();
    let tree = root.join("wt").join("agent-unit");
    std::fs::create_dir_all(&tree).unwrap();
    let backend = crate::backend::HostBackend::new(root).unwrap();
    let prompt = format!(
        "Read {}, skip `{}`, and see https://example.com/a/b. Build with \
         CARGO_TARGET_DIR={}/build {}, run /usr/bin/env.",
        tree.join("own.md").display(),
        root.join("elsewhere/notes.md").display(),
        root.display(),
        "cargo test"
    );
    let outside = super::outside_the_childs_view(&prompt, &backend, &tree.display().to_string());
    assert_eq!(
        outside,
        vec![
            root.join("elsewhere/notes.md").display().to_string(),
            // An assignment's VALUE is a path the brief hands over.
            root.join("build").display().to_string(),
        ],
        "{outside:?}"
    );
    assert!(
        !super::outside_the_childs_view_line(&[]).contains("will not hold"),
        "a brief whose paths are the child's own adds nothing"
    );
}

/// The cause's word is total and inverse, an ancestor's names the session that acted, and the
/// default is the way wrong that is safe: a row written before the column existed has no cause and
/// reads as a person's stop, because that is what every stop was until the column.
#[test]
fn the_stop_cause_round_trips_and_its_two_defaults_are_the_safe_ones() {
    let all = vec![
        StopBy::Person,
        StopBy::Parent,
        StopBy::Ancestor("s-1793291906601242000".to_string()),
        StopBy::Ancestor(String::new()),
        StopBy::DaemonClose,
        StopBy::DaemonStop,
        StopBy::DaemonVmReap,
        StopBy::JobsKilled,
        // The one an earlier build wrote and could not read back: `unsaid` fell through to the
        // person's default, so every unsaid stop became a person's on the way to the row.
        StopBy::Unsaid,
    ];
    let mut words: Vec<String> = Vec::new();
    for by in &all {
        let word = by.as_word();
        assert_eq!(StopBy::from_word(Some(&word)), *by, "the word {word}");
        words.push(word);
    }
    words.sort();
    words.dedup();
    assert_eq!(words.len(), all.len(), "every cause has a word of its own");
    // An ancestor's word carries the handle after a `:`, a character no session id holds; a door
    // that carried no handle still says a session above the parent acted.
    assert_eq!(
        StopBy::Ancestor("s-parent".to_string()).as_word(),
        "ancestor:s-parent"
    );
    assert_eq!(StopBy::Ancestor(String::new()).as_word(), "ancestor");
    assert_eq!(
        StopBy::from_word(Some("ancestor:s-parent")),
        StopBy::Ancestor("s-parent".to_string())
    );
    assert_eq!(
        StopBy::from_word(Some("ancestor")),
        StopBy::Ancestor(String::new())
    );
    assert_eq!(
        StopBy::from_word(None),
        StopBy::Person,
        "a row from before the column"
    );
    // A word this build does not know is still read as the final stop it looks like - but the one
    // word it WRITES is not one of those, and it is read back as itself.
    assert_eq!(StopBy::from_word(Some("nonsense")), StopBy::Person);
    assert_eq!(StopBy::from_word(Some("unsaid")), StopBy::Unsaid);
    assert!(
        StopBy::from_word(Some("unsaid")).is_final(),
        "an unsaid stop refuses a resume, which is the safe way to be wrong"
    );
    // Only a person, its parent, a session above its parent, the jobs door or a door that did not
    // say who ends the child for good; a daemon's word never does.
    for by in &all {
        assert_eq!(
            by.is_final(),
            matches!(
                by,
                StopBy::Person
                    | StopBy::Parent
                    | StopBy::Ancestor(_)
                    | StopBy::JobsKilled
                    | StopBy::Unsaid
            ),
            "finality is decided by who acted, not by the word: {by:?}"
        );
    }
    // The tag is the interrupt's prefix, and a person's door keeps the old word.
    assert_eq!(StopBy::Person.tag(), "job_kill");
    assert_eq!(StopBy::Parent.tag(), "job_kill");
    assert_eq!(StopBy::DaemonClose.tag(), "daemon_close");
}

/// The interrupt's ID names the act, and an ancestor's carries its handle: a session id is full of
/// the `-` every reader of an id cuts on and holds no `:`, so the actor is the part after the colon
/// and nothing else can be. The id is what a fixture and a parent's watcher match on; it is NOT how
/// the cause comes back - that is a value on the interrupt itself (`crate::stop_cause`), because a
/// head's real id is `h1-7` and names no door.
#[test]
fn the_interrupts_id_names_the_act_and_carries_an_ancestors_handle() {
    assert_eq!(StopBy::Person.interrupt_id("a1b2c3d4"), "job_kill-a1b2c3d4");
    assert_eq!(
        StopBy::DaemonClose.interrupt_id("a1b2c3d4"),
        "daemon_close-a1b2c3d4"
    );
    for actor in [
        "s-parent",
        "s-1793291906601242000",
        "s-1793291906601242000-sub-1797179848929355000",
        "cc-1f2e3d4c-5b6a-7890-abcd-ef1234567890",
    ] {
        let id = StopBy::Ancestor(actor.to_string()).interrupt_id("a1b2c3d4");
        assert_eq!(id, format!("ancestor-a1b2c3d4:{actor}"));
        assert!(
            id.split_once(':').is_some_and(|(_, a)| a == actor),
            "the handle {actor} is the whole part after the colon: {id}"
        );
    }
    // A door that carried no handle still says a session above the parent acted.
    assert_eq!(
        StopBy::Ancestor(String::new()).interrupt_id("a1b2c3d4"),
        "ancestor-a1b2c3d4"
    );
}

// ---------------------------------------------------------------------------
// `where: firecode` asks the box whether a tap is free before the child commits to a boot.
// ---------------------------------------------------------------------------

/// The box's VM taps, as the test states them. `None` is a box that answers nothing about itself,
/// which is what a registry built without `with_capacity` holds and what the real reader answers
/// beside a firecode it cannot resolve.
struct Taps(Option<crate::firecode::taps::Capacity>);

impl crate::firecode::taps::Source for Taps {
    fn capacity(&self) -> Option<crate::firecode::taps::Capacity> {
        self.0.clone()
    }
}

/// A box with `n` taps, `busy` of them held. The holders are left out: who holds a slot is another
/// sentence, and `busy` counts the taps that carry a guest, whichever measure is higher.
fn box_with(n: usize, busy: usize) -> crate::firecode::taps::Capacity {
    let taps: Vec<String> = (1..=n).map(|i| format!("fccode{i}")).collect();
    let held: Vec<String> = taps.iter().take(busy).cloned().collect();
    crate::firecode::taps::Capacity {
        taps,
        held: held.clone(),
        live: busy,
        carrier: held,
        vms: Vec::new(),
    }
}

/// Records each spawn's spec, so a placement is read back rather than inferred from prose.
#[derive(Default)]
struct Spawned(std::sync::Mutex<Vec<TaskSpec>>);

impl TaskRunner for Spawned {
    fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        let mut g = self.0.lock().unwrap();
        g.push(spec.clone());
        Ok(format!("sub-{}", g.len()))
    }
    fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
        TaskStatus::Unknown
    }
    fn started(&self) -> Vec<String> {
        Vec::new()
    }
}

/// One `task` call against a box whose taps are `capacity`, with a firecode CLI present, handing
/// back what was spawned (nothing, when the call was refused) and what the answer said.
fn task_on(
    capacity: Option<crate::firecode::taps::Capacity>,
    args: &str,
) -> (Vec<TaskSpec>, String) {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    let d = crate::backend::tempdir::TempDir::new();
    let stub = d.path().join("firecode");
    crate::testing::write_stub(&stub, "#!/bin/sh\n");
    let spawned = Arc::new(Spawned::default());
    let mut tool = TaskTool::new(spawned.clone()).with_firecode_bin(&stub);
    if let Some(c) = capacity {
        tool = tool.with_capacity(Arc::new(Taps(Some(c))));
    }
    let mut reg = Registry::new();
    reg.register(Box::new(tool)).unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let said = rt.invoke(
        "t1",
        &ToolCall {
            id: "c0".into(),
            name: "task".into(),
            arguments: args.into(),
        },
        &mut crate::NullToolSink,
    );
    (spawned.0.lock().unwrap().clone(), said.render())
}

/// Every tap held: the child runs in the parent's boundary and the answer names the shortage. The
/// boot would wait minutes for a slot and die in `firecode up`; the work here does not. The spec
/// keeps `placement_asked`, because a spawn that reads an unasked placement applies
/// `[seat] default` - `vm` unless the file says otherwise - and would boot the VM just declined.
#[test]
fn a_vm_child_with_no_free_tap_runs_on_the_box_and_says_which_fact_moved_it() {
    let (spawned, said) = task_on(
        Some(box_with(8, 8)),
        r#"{"prompt": "do the work", "where": "firecode"}"#,
    );
    assert_eq!(spawned.len(), 1, "the work still started: {said}");
    assert_eq!(spawned[0].placement, Placement::Host, "{said}");
    assert!(spawned[0].placement_asked, "{said}");
    assert!(
        said.contains("no free firecode tap on this box"),
        "the parent is told why its VM is a host child: {said}"
    );
    assert!(
        said.contains("8 of 8"),
        "with the box's own numbers: {said}"
    );
}

/// A tap free: the caller gets the VM it asked for and the answer says nothing about a move.
#[test]
fn a_free_tap_keeps_the_vm_the_caller_asked_for() {
    let (spawned, said) = task_on(
        Some(box_with(8, 2)),
        r#"{"prompt": "do the work", "where": "firecode"}"#,
    );
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].placement, Placement::Firecode, "{said}");
    assert!(
        !said.contains("placement:"),
        "nothing moved, so nothing is said about a move: {said}"
    );
}

/// A box that answers nothing about its taps moves nothing and refuses nothing: no facts is a
/// reason to boot as before, not a reason to stop work. A box with no tap at all is the same case
/// for this door - firecode itself says "none, gone after a reboot", and nothing frees one by
/// waiting. A registry built without `with_capacity` is the first case.
#[test]
fn a_box_that_answers_nothing_about_its_taps_moves_nothing() {
    for capacity in [None, Some(box_with(0, 0))] {
        let (spawned, said) = task_on(
            capacity.clone(),
            r#"{"prompt": "do the work", "where": "firecode"}"#,
        );
        assert_eq!(spawned.len(), 1, "{said}");
        assert_eq!(spawned[0].placement, Placement::Firecode, "{said}");
        assert!(!said.contains("placement:"), "{said}");
    }
}

/// `verify` is run by firecode and this child has no VM. The advice "add `where: firecode`" is
/// advice the caller already took, so the refusal names the shortage instead - and still refuses,
/// rather than spawning a child whose gate silently does not exist.
#[test]
fn a_verify_on_a_moved_child_names_the_shortage_not_the_advice_already_taken() {
    let (spawned, said) = task_on(
        Some(box_with(8, 8)),
        r#"{"prompt": "do the work", "where": "firecode", "verify": "cargo test --workspace"}"#,
    );
    assert!(
        spawned.is_empty(),
        "nothing spawns for a gate nothing can run: {said}"
    );
    assert!(
        said.contains("no free firecode tap on this box"),
        "the shortage is what is missing here: {said}"
    );
    assert!(
        !said.contains("Add `where: firecode`"),
        "that is advice the caller took: {said}"
    );
    // And the unmoved case keeps the advice it always gave.
    let (_, said) = task_on(
        None,
        r#"{"prompt": "do the work", "verify": "cargo test --workspace"}"#,
    );
    assert!(said.contains("Add `where: firecode`"), "{said}");
}

/// `task_start` asks the same question before it arranges anything, and its answer says the child
/// runs on this box: a worktree cut for a guest that cannot boot is a tree nobody works in.
#[test]
fn task_start_moves_off_a_full_box_and_says_which_fact_moved_it() {
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::ToolCall;

    /// The runner arranges the tree and records the spec it was given.
    #[derive(Default)]
    struct PlacedAt {
        specs: std::sync::Mutex<Vec<TaskSpec>>,
        tree: std::sync::Mutex<Option<std::path::PathBuf>>,
    }

    impl TaskRunner for PlacedAt {
        fn start(&self, _p: &str, spec: &TaskSpec) -> Result<String, String> {
            self.specs.lock().unwrap().push(spec.clone());
            Ok("sub-1".into())
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Unknown
        }
        fn start_worktree(
            &self,
            _p: &str,
            spec: &TaskSpec,
            _w: &WorktreeSpec,
        ) -> Result<WorktreeHandle, String> {
            self.specs.lock().unwrap().push(spec.clone());
            let path = self
                .tree
                .lock()
                .unwrap()
                .clone()
                .expect("the test named the tree")
                .display()
                .to_string();
            Ok(WorktreeHandle {
                handle: "sub-1".into(),
                placement: WorktreePlacement {
                    path,
                    branch: "agent/full-box".into(),
                    base_sha: "deadbeef".into(),
                    main_tree: false,
                },
            })
        }
    }

    let d = crate::backend::tempdir::TempDir::new();
    let stub = d.path().join("firecode");
    crate::testing::write_stub(&stub, "#!/bin/sh\n");
    let tree = d.path().join("wt");
    std::fs::create_dir_all(&tree).unwrap();
    let placed = Arc::new(PlacedAt {
        specs: std::sync::Mutex::new(Vec::new()),
        tree: std::sync::Mutex::new(Some(tree)),
    });
    let mut reg = Registry::new();
    reg.register(Box::new(
        TaskStartTool::new(placed.clone())
            .with_firecode_bin(&stub)
            .with_capacity(Arc::new(Taps(Some(box_with(8, 8))))),
    ))
    .unwrap();
    let backend = crate::backend::HostBackend::new(d.path()).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(backend));
    let said = rt
        .invoke(
            "t1",
            &ToolCall {
                id: "c0".into(),
                name: "task_start".into(),
                arguments: r#"{"prompt": "do the work", "slug": "full-box", "where": "firecode"}"#
                    .into(),
            },
            &mut crate::NullToolSink,
        )
        .render();

    let specs = placed.specs.lock().unwrap().clone();
    assert_eq!(specs.len(), 1, "the child started, on the box: {said}");
    assert_eq!(specs[0].placement, Placement::Host, "{said}");
    assert!(
        said.contains("no free firecode tap on this box"),
        "and the parent reads why: {said}"
    );
    // The VM's seam line is not there: the child's work is the tree, not a copy in a guest.
    assert!(!said.contains("seam:"), "{said}");
}

/// `where` is read BEFORE the call, by a model that cannot see the box's taps, and `firecode` is
/// no longer an unconditional promise of a guest: a box with no free tap keeps the child on its own
/// boundary. The answer says which; the schema has to say so too, or the caller plans for a VM that
/// was never there.
#[test]
fn where_firecode_says_in_the_schema_which_box_it_lands_on() {
    let runner: Arc<dyn TaskRunner> = Arc::new(Echo::default());
    // The failing row names the tool whose prose moved.
    let said = |name: &str, schema: ToolSchema| {
        let d = schema.parameters["properties"]["where"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        format!("{name}: {d}")
    };
    for line in [
        said("task", TaskTool::new(runner.clone()).schema()),
        said("task_start", TaskStartTool::new(runner).schema()),
    ] {
        assert!(
            line.contains("when a tap is free") && line.contains("else this box"),
            "`where` promises a VM this box cannot always keep: {line}"
        );
    }
}
