//! A job a restart kept is taken back by the daemon that opens its session next: on proof, with
//! its rows moved back and one line of the restart notice. The earlier daemon is a host this test
//! drops, and the job is a real process in a real cgroup.

use super::*;
use letibot_tokencore::store::{JobContext, JobRecord, ProcState, SessionRecord, Store};
use letibot_tools::exec::detach::Detached;
use letibot_tools::exec::{HostProcesses, ProcessHost, ScopeKind, SpawnRequest};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        std::fs::create_dir_all(&p).unwrap();
        // The REAL path, because these tests hand absolute paths to a JOB - and a job under a wide
        // seat runs in a view whose project is bound at its canonical path. `confine::prepared`
        // makes every path the view names real precisely because bwrap cannot create a destination
        // under a link whose target is not in the view; and `scratch_root()` answers the ALIAS
        // `/tmp/lbt-<pid>` whenever `$TMPDIR` is longer than `SHORT_ROOT`. So a fixture spelled
        // through the alias names a file the job never sees, and the job spins for ever on a
        // `let-go` that is right there (R540: `the job's own process never ended`, deterministic
        // under gate-env, whose `TMPDIR=/var/tmp/letibot-gate/checkwt` is 28 bytes).
        let real = std::fs::canonicalize(&p).unwrap_or(p);
        Scratch(real)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Kills a kept job's tree when the test ends, a failed assertion included: a kept job outlives
/// its daemon by design, so nothing else ends it.
/// Ends through the host's tree, since `cgroup.kill` does not exist on macOS.
struct EndsTree(letibot_tools::exec::ScopeId);

impl EndsTree {
    fn of(cgroup: &str) -> Self {
        EndsTree(letibot_tools::exec::ScopeId {
            kind: ScopeKind::Session,
            name: "kept-job".into(),
            path: cgroup.into(),
        })
    }
}

impl Drop for EndsTree {
    fn drop(&mut self) {
        if let Ok(tree) = letibot_tools::host_tree() {
            let _ = tree.end(&self.0);
        }
    }
}

const EARLIER: &str = "d-the-earlier-one";

/// The earlier daemon: start `command` in the background, let it print, and stop for a restart.
/// `None` on a box with no cgroup v2 subtree, said through `apparatus`.
fn kept_by_an_earlier_daemon(dir: &Scratch, command: &str, settle: Duration) -> Option<Detached> {
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    )?;
    let host = HostProcesses::new(&dir.0).expect("a host");
    host.set_scratch_dir(dir.0.join("scratch"));
    let id = host
        .spawn(&SpawnRequest {
            command: command.into(),
            slug: Some("fuzz".into()),
            cwd: ".".into(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: vec![],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    // The job gets `settle` to print before this daemon stops, and the `.out` file the wrapper grows
    // is that fact. A job that prints later (one that ends while detached) simply spends the window.
    let out = letibot_tools::exec::detach::out_path(&letibot_tools::exec::detach::raw_path(
        &dir.0.join("scratch"),
        &id.0,
    ));
    let _ = crate::testing::wait_until(settle, || {
        std::fs::metadata(&out).is_ok_and(|m| m.len() > 0)
    });
    let (kept, _) = host.detach_for_restart("the daemon stopping");
    drop(host);
    let d = kept.into_iter().next().expect("the job was kept");
    assert_eq!(d.handle, id.0);
    Some(d)
}

/// The store that daemon left: its stopped life, the session, and the kept job's rows.
fn left_behind(dir: &Scratch, sid: &str, d: &Detached) {
    let store = Store::open(&dir.0.join("sessions.db")).expect("a store");
    let now = letibot_sessionlog::event::now_ms();
    store.life_started(EARLIER, now - 3_600_000).unwrap();
    store.life_stopped(EARLIER, now - 60_000).unwrap();
    store
        .put_session(&SessionRecord {
            id: sid.into(),
            title: None,
            model_id: "a model".into(),
            dialect_sha: "a dialect".into(),
            workspace_root: dir.0.display().to_string(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    store
        .put_job(
            sid,
            &JobRecord {
                handle: d.handle.clone(),
                command: d.command.clone(),
                how: "you asked".into(),
                state: "running".into(),
                produced: 0,
                elapsed_ms: 0,
                redirect: None,
            },
        )
        .unwrap();
    store
        .put_job_context(
            sid,
            &JobContext {
                handle: d.handle.clone(),
                slug: Some("fuzz".into()),
                cwd: ".".into(),
                instance: EARLIER.into(),
                started_ms: now - 120_000,
            },
        )
        .unwrap();
    let failed = crate::kept_jobs::record_detached(&store, sid, std::slice::from_ref(d));
    assert!(failed.is_empty(), "{failed:?}");
    let rec = store
        .process(sid, &d.handle)
        .unwrap()
        .expect("a process row");
    assert_eq!(rec.state, ProcState::Detached);
    assert_eq!(rec.cgroup.as_deref(), Some(d.cgroup.as_str()));
    assert_eq!(
        (rec.pid, rec.identity.as_str()),
        (d.pid, d.identity.as_str())
    );
    assert_eq!(
        job_state(&store, sid, &d.handle),
        crate::kept_jobs::DETACHED
    );
    assert!(
        store.undelivered_jobs(sid).unwrap().is_empty(),
        "a detached job is not an ending"
    );
    let held: Vec<_> = store
        .holdings_of(sid)
        .unwrap()
        .into_iter()
        .filter(|h| h.kind == letibot_tools::lifecycle::DETACHED_JOB && h.handle == d.handle)
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].state, letibot_tokencore::store::HoldingState::Held);
}

fn job_state(store: &Store, sid: &str, handle: &str) -> String {
    store
        .jobs(sid)
        .unwrap()
        .into_iter()
        .find(|j| j.handle == handle)
        .map(|j| j.state)
        .unwrap_or_default()
}

/// This daemon, opening the session with a process host on the byte vocabulary.
fn opened(dir: &Scratch, sid: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    // The seat that holds a process host, as the operator's own sessions do.
    cfg.seat = crate::config::Seat::Leticode;
    cfg.allow_bash = true;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = sid.into();
    cfg.vocab_gguf = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    Harness::open(&parts, cfg, Hub::new(sid)).expect("the session opens")
}

/// This daemon opening a CHILD session: the same host, under a parent that is not held here. A
/// child's jobs live in a session scope of its own, which is the fact R521 is about.
fn opened_child(dir: &Scratch, sid: &str, parent: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.seat = crate::config::Seat::Leticode;
    cfg.allow_bash = true;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = sid.into();
    cfg.parent_session_id = Some(parent.into());
    cfg.vocab_gguf = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    Harness::open(&parts, cfg, Hub::new(sid)).expect("the child's session opens")
}

fn until(f: impl FnMut() -> bool) -> bool {
    crate::testing::wait_until(crate::testing::PATIENCE, f)
}

/// The stamp the SPAWN recorded for this job, `start:<ticks>`: the value a restart writes into the
/// job's row, and the only fact a test needs to say "the row names the process the spawn started".
///
/// It is read from the job and not re-derived from `/proc`: the spawn takes that read at its join,
/// so a second one is a second chance to lose the race with a process that ends at once - which is
/// exactly the `pid <n> never had a stamp` failure `kept_jobs` gave under load (R539).
fn stamp_of(host: &dyn letibot_tools::ProcessHost, id: &letibot_tools::exec::JobId) -> String {
    let stamp = host
        .identity_of(id)
        .unwrap_or_else(|| panic!("no job `{}` to take a stamp from", id.0));
    assert!(
        !stamp.is_empty(),
        "the spawn recorded no identity for `{}` (pid {}), so nothing can prove it after a \
         restart: {:?}",
        id.0,
        host.job(id).map(|v| v.pid).unwrap_or(0),
        host.job(id)
    );
    stamp
}

/// The next daemon adopts a kept job: its rows read `running` and name this daemon, its output
/// file goes on growing, and the restart notice names it on one line.
#[test]
fn a_new_daemon_adopts_a_kept_job_and_says_so_once() {
    let _one = crate::testing::serial_stamps_still_env();
    let dir = Scratch::new("kept-adopt");
    let sid = "s-kept-adopt";
    let Some(d) = kept_by_an_earlier_daemon(
        &dir,
        "i=0; while :; do echo tick $i; i=$((i+1)); sleep 0.05; done",
        Duration::from_millis(300),
    ) else {
        return;
    };
    let _end = EndsTree::of(&d.cgroup);
    left_behind(&dir, sid, &d);
    let out = letibot_tools::exec::detach::out_path(std::path::Path::new(&d.raw));
    let before = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    let mut h = opened(&dir, sid);
    let store = Store::open(&dir.0.join("sessions.db")).unwrap();
    assert_eq!(job_state(&store, sid, &d.handle), "running");
    let rec = store.process(sid, &d.handle).unwrap().unwrap();
    assert_eq!(rec.state, ProcState::Running);
    let ctx = store.job_context(sid, &d.handle).unwrap().unwrap();
    assert_eq!(ctx.instance, h.session_registry.instance());
    assert!(
        store
            .holdings_of(sid)
            .unwrap()
            .iter()
            .filter(|r| r.handle == d.handle)
            .all(|r| r.state == letibot_tokencore::store::HoldingState::Gone),
        "a reattached job is not a detached holding any more"
    );
    assert!(
        until(|| std::fs::metadata(&out).is_ok_and(|m| m.len() > before + 20)),
        "the output file stopped at {before} bytes"
    );
    let text = h.restore_after_restart().expect("the restart is said");
    let label = format!(
        "job `{}`",
        letibot_tools::exec::job_label(Some("fuzz"), &d.handle)
    );
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(&d.handle) || l.contains("fuzz"))
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(
        lines[0].contains("still running, reattached") && lines[0].contains(&label),
        "{text}"
    );
}

/// The daemon that takes a kept job back WATCHES it: the end it reaches under this daemon is
/// noticed here - the row stops reading `running`, the pane stops drawing it, and the store holds
/// the ending as one owed to the model - so a later restart does not find an ending nobody was
/// told about. Measured on mac1 #4481: a job reattached at one restart and ended a moment later was
/// still `running` at the next one.
#[test]
fn a_reattached_jobs_end_is_noticed_by_the_daemon_that_adopted_it() {
    let _one = crate::testing::serial_stamps_still_env();
    let dir = Scratch::new("kept-end-noticed");
    let sid = "s-kept-end-noticed";
    // Still running when the new daemon takes it back, and its end comes only when this test says
    // so: the ending is the ADOPTING daemon's to notice, not the earlier one's to have written.
    let Some(d) = kept_by_an_earlier_daemon(
        &dir,
        "while [ ! -f let-go ]; do sleep 0.1; done; echo finished; exit 0",
        Duration::from_millis(200),
    ) else {
        return;
    };
    let _end = EndsTree::of(&d.cgroup);
    left_behind(&dir, sid, &d);
    let mut h = opened(&dir, sid);
    let store = Store::open(&dir.0.join("sessions.db")).unwrap();
    assert_eq!(
        job_state(&store, sid, &d.handle),
        "running",
        "the job was not taken back by this daemon"
    );
    // Now it ends, under the daemon that adopted it.
    std::fs::write(dir.0.join("let-go"), b"go").expect("the job is let go");
    // The row stops reading `running` - the settle's own write, from the watcher that adopted it.
    assert!(
        until(|| !matches!(
            job_state(&store, sid, &d.handle).as_str(),
            "running" | crate::kept_jobs::DETACHED
        )),
        "the reattached job's end was never noticed (the row reads `{}`)",
        job_state(&store, sid, &d.handle)
    );
    // The pane reads the host's own table, and it says the job is over.
    let host = h.runtime.backend.processes().expect("a process host");
    assert!(
        until(|| host
            .job(&letibot_tools::exec::JobId(d.handle.clone()))
            .is_none_or(|v| !v.state.is_running())),
        "the jobs pane still draws the reattached job running"
    );
    // And the ending is the model's to hear: the turn the settlement wakes carries it, exactly as
    // for a job this daemon started. That is the half mac1 #4481 saw missing - no `[job] … ended`
    // ever reached the model - so the wake is drained here and the row it stores is read back.
    h.provider = Some(Box::new(Says("noted")));
    let _ = h.wake().expect("the wake runs");
    let told = h
        .items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => Some(
                parts
                    .iter()
                    .filter_map(|p| match p {
                        UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .find(|t| t.contains(&d.handle))
        .unwrap_or_else(|| panic!("no turn carried the reattached job's end: {:?}", h.items()));
    assert!(
        told.contains(&d.handle),
        "the ending reached no turn: {told}"
    );
    // Once the model has it, a later restart does not list it: an ending told is not an ending
    // never delivered. Read as the next daemon reads it - its own harness over the same store.
    assert!(
        until(|| store.undelivered_jobs(sid).unwrap_or_default().is_empty()),
        "the ending the model was told is still owed"
    );
    drop(h);
    let mut next = opened(&dir, sid);
    let notice = next.restore_after_restart().unwrap_or_default();
    assert!(
        !notice.contains(&d.handle),
        "a delivered ending was listed by the next restart: {notice}"
    );
}

/// A model that answers the same words to every request - enough to run one wake's turn on the
/// byte vocabulary, which is all the delivery of a settlement needs.
struct Says(&'static str);

impl letibot_backend::MessagesBackend for Says {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "not-called"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        Ok(letibot_backend::Completion {
            text: self.0.into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A kept job that ended while no daemon watched is settled from its status file with its own
/// exit code, and its ending is owed to the model, not reminded as lost.
#[test]
fn a_kept_job_that_ended_while_detached_is_delivered_with_its_code() {
    let _one = crate::testing::serial_stamps_still_env();
    let dir = Scratch::new("kept-ended");
    let sid = "s-kept-ended";
    let Some(d) = kept_by_an_earlier_daemon(
        &dir,
        "sleep 0.3; echo finished; exit 3",
        Duration::from_millis(50),
    ) else {
        return;
    };
    left_behind(&dir, sid, &d);
    let status = letibot_tools::exec::detach::status_path(std::path::Path::new(&d.raw));
    assert!(
        until(|| {
            letibot_tools::exec::detach::prove(&d) == letibot_tools::exec::detach::Proof::Ended(3)
        }),
        "no status at {}",
        status.display()
    );
    let mut h = opened(&dir, sid);
    let store = Store::open(&dir.0.join("sessions.db")).unwrap();
    assert!(
        until(|| job_state(&store, sid, &d.handle) == "exited 3"),
        "{}",
        job_state(&store, sid, &d.handle)
    );
    let undelivered: Vec<String> = store
        .undelivered_jobs(sid)
        .unwrap()
        .into_iter()
        .map(|j| j.handle)
        .collect();
    assert_eq!(undelivered, vec![d.handle.clone()], "its ending is owed");
    // One line says it ended while detached; the ending itself is the watcher's settlement, so
    // the restart pass neither reminds of it nor says its result a second time.
    let text = h.restore_after_restart().expect("the restart is said");
    let lines: Vec<&str> = text.lines().filter(|l| l.contains(&d.handle)).collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(
        lines[0].contains("ended while no daemon watched it (exited 3)"),
        "{text}"
    );
}

/// A row whose job nothing proves is said lost, and never adopted.
#[test]
fn a_kept_job_with_no_proof_is_said_lost() {
    let _one = crate::testing::serial_stamps_still_env();
    let dir = Scratch::new("kept-lost");
    let sid = "s-kept-lost";
    let Some(mut d) = kept_by_an_earlier_daemon(
        &dir,
        "i=0; while :; do echo tick $i; i=$((i+1)); sleep 0.05; done",
        Duration::from_millis(100),
    ) else {
        return;
    };
    let real = d.clone();
    let _end = EndsTree::of(&real.cgroup);
    d.identity = "start:1".into();
    left_behind(&dir, sid, &d);
    let mut h = opened(&dir, sid);
    let store = Store::open(&dir.0.join("sessions.db")).unwrap();
    assert_eq!(
        job_state(&store, sid, &d.handle),
        crate::kept_jobs::LOST_NO_PROOF
    );
    let text = h.restore_after_restart().expect("the restart is said");
    assert!(
        text.contains("lost: no proof") && text.contains("not the process stamped"),
        "{text}"
    );
}

/// A restart of a VM session keeps nothing: its running jobs end, and one sentence says why.
#[test]
fn a_restart_of_a_vm_session_ends_its_jobs_in_one_sentence() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let dir = Scratch::new("kept-vm");
    let host = HostProcesses::new(&dir.0).expect("a host");
    host.set_scratch_dir(dir.0.join("scratch"));
    let id = host
        .spawn(&SpawnRequest {
            command: "sleep 300".into(),
            slug: None,
            cwd: ".".into(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: vec![],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    let said = crate::kept_jobs::end_in_vm(&host).expect("a job was running");
    assert!(
        said.contains("runs in a VM") && said.contains("1 running job(s) cannot be kept"),
        "{said}"
    );
    assert!(
        !host.job(&id).unwrap().state.is_running(),
        "a VM job outlived the restart"
    );
    assert!(crate::kept_jobs::end_in_vm(&host).is_none(), "said twice");
}

/// The session's run ender, as the daemon's stop rings it: a restart keeps the job running and
/// writes it down `detached`; a plain stop kills it, as before.
#[test]
fn a_restart_keeps_the_job_and_a_plain_stop_kills_it() {
    let _one = crate::testing::serial_stamps_still_env();
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    for restart in [true, false] {
        let dir = Scratch::new(if restart { "kept-ender" } else { "plain-ender" });
        let sid = if restart {
            "s-kept-ender"
        } else {
            "s-plain-ender"
        };
        let h = opened(&dir, sid);
        let host = h.runtime.backend.processes_arc().expect("a process host");
        let id = host
            .spawn(&SpawnRequest {
                command: "sleep 300".into(),
                slug: None,
                cwd: ".".into(),
                scope: ScopeKind::Session,
                scope_name: None,
                background: true,
                env: vec![],
                tty: false,
                memory: None,
                env_trailer: false,
            })
            .expect("the job starts");
        let view = host.job(&id).expect("the job");
        let stamp = stamp_of(&*host, &id);
        if restart {
            h.session_registry.close_for_restart();
        } else {
            h.session_registry.close();
        }
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        let rec = store.process(sid, &id.0).unwrap();
        if restart {
            let rec = rec.expect("the kept job's row");
            let _end = rec.cgroup.as_deref().map(EndsTree::of);
            assert_eq!(rec.state, ProcState::Detached);
            assert!(rec.cgroup.is_some(), "{rec:?}");
            assert_eq!(rec.identity, stamp);
            drop(h);
            drop(host);
            // A negative check: the job is supposed to be STILL there, and nothing is followed by
            // its absence. It can pass falsely under load, never fail falsely.
            std::thread::sleep(Duration::from_millis(200));
            assert!(
                letibot_tools::exec::detach::stamp_matches(view.pid, &stamp),
                "the kept job did not survive the stop"
            );
        } else {
            assert!(
                rec.is_none_or(|r| r.state != ProcState::Detached),
                "a plain stop kept it"
            );
            assert!(
                until(|| !letibot_tools::exec::detach::stamp_matches(view.pid, &stamp)),
                "a plain stop left the job running"
            );
        }
    }
}

/// A restart is not one step: the run enders keep the job, and then the daemon closes every session
/// and ends what it thinks it still owns. A kept job is no later step's to signal, and the daemon
/// that opens the session next takes it back as running.
#[test]
fn a_restart_keeps_the_job_through_every_stop_step_and_the_next_daemon_takes_it_back() {
    let _one = crate::testing::serial_stamps_still_env();
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let dir = Scratch::new("kept-steps");
    let sid = "s-kept-steps";
    let h = opened(&dir, sid);
    let host = h.runtime.backend.processes_arc().expect("a process host");
    let id = host
        .spawn(&SpawnRequest {
            command: "i=0; while :; do echo tick $i; i=$((i+1)); sleep 0.05; done".into(),
            slug: Some("fuzz".into()),
            cwd: ".".into(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: vec![],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    let view = host.job(&id).expect("the job");
    // The marker's own close: every run ender keeps what can outlive this daemon.
    h.session_registry.close_for_restart();
    let db = dir.0.join("sessions.db");
    let store = Store::open(&db).unwrap();
    let kept = store
        .process(sid, &id.0)
        .unwrap()
        .expect("the kept job's row");
    let _end = kept.cgroup.as_deref().map(EndsTree::of);
    assert_eq!(kept.state, ProcState::Detached, "{kept:?}");
    // The stamp is the one the spawn recorded, which is the fact `adopt` proves the job by after a
    // restart - not a second look at `/proc`, which answers nothing for a job that ended since.
    let stamp = kept.identity.clone();
    assert!(
        !stamp.is_empty(),
        "the kept job carries no identity, so nothing proves it later: {kept:?}"
    );
    // Every step after it ends what a session owns through the supervisor: `close_backends` says
    // `the daemon stopping`, and a session's own close says `the session closing`.
    let sup = crate::supervise::Supervisor::new(
        std::sync::Arc::new(std::sync::Mutex::new(Store::open(&db).unwrap())),
        std::sync::Arc::new(crate::supervise::HostProbe::new()),
    );
    for by in ["the daemon stopping", "the session closing"] {
        let torn = sup.teardown_session(sid, by);
        assert!(torn.is_empty(), "`{by}` ended a kept job: {torn:?}");
        assert!(
            letibot_tools::exec::detach::stamp_matches(view.pid, &stamp),
            "`{by}` signalled the kept job"
        );
        let rec = store.process(sid, &id.0).unwrap().expect("the row");
        assert_eq!(rec.state, ProcState::Detached, "`{by}` rewrote its row");
    }
    drop(h);
    drop(host);
    // And the daemon that opens this session next finds it by its own proof, not by the row.
    let mut next = opened(&dir, sid);
    assert_eq!(job_state(&store, sid, &id.0), "running");
    assert_eq!(
        store.process(sid, &id.0).unwrap().expect("the row").state,
        ProcState::Running
    );
    let text = next.restore_after_restart().expect("the restart is said");
    assert!(text.contains("still running, reattached"), "{text}");
}

/// A CHILD's host job is kept by a restart exactly as a root session's is - the scope is left
/// alone, the rows say `detached`, and the daemon that brings the child back takes the job over and
/// hands the child its end. Measured on mac1 #4546: three of a child's jobs were killed with
/// `killed by the session scope ending` at the restart that was supposed to keep them, because a
/// child's own ending settled its estate and ended every scope it held.
#[test]
fn a_childs_host_job_is_kept_by_a_restart_and_its_end_reaches_the_child_that_comes_back() {
    let _one = crate::testing::serial_stamps_still_env();
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let dir = Scratch::new("kept-child");
    let sid = "s-kept-child";
    let parent = "s-kept-childs-parent";
    let child = opened_child(&dir, sid, parent);
    let host = child
        .runtime
        .backend
        .processes_arc()
        .expect("a process host");
    // Still running when the next daemon takes it back, and its end comes only when this test says
    // so: the ending is the adopting daemon's to notice. The file it waits on is named WHOLE, so
    // the job's answer does not depend on which directory the host resolved `cwd` to.
    let go = dir.0.join("let-go");
    let id = host
        .spawn(&SpawnRequest {
            command: format!(
                "while [ ! -f '{}' ]; do sleep 0.1; done; echo finished; exit 0",
                go.display()
            ),
            slug: Some("held".into()),
            cwd: ".".into(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: vec![],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    let pid = host.job(&id).expect("the job").pid;
    let stamp = stamp_of(&*host, &id);
    // The child's own ending at a restart: this is the seam `serve_child` calls on its way out.
    let said = child.end_the_estate(None, true);
    assert_eq!(
        said, None,
        "a restart's kept job is not an estate that ended: {said:?}"
    );
    let store = Store::open(&dir.0.join("sessions.db")).unwrap();
    let rec = store
        .process(sid, &id.0)
        .unwrap()
        .expect("the kept job's row");
    let _end = EndsTree::of(&rec.cgroup.clone().expect("a cgroup"));
    assert_eq!(rec.state, ProcState::Detached, "{rec:?}");
    assert_eq!(rec.identity, stamp, "the row names another process");
    assert_eq!(job_state(&store, sid, &id.0), crate::kept_jobs::DETACHED);
    drop(child);
    drop(host);
    // Nothing killed it on the way out: a kept job outlives its daemon by design.
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        letibot_tools::exec::detach::stamp_matches(pid, &stamp),
        "the restart killed the child's job"
    );
    // And the daemon that brings the child back takes it over, so its end is the child's to hear.
    let mut next = opened_child(&dir, sid, parent);
    assert_eq!(job_state(&store, sid, &id.0), "running");
    assert_eq!(
        store.process(sid, &id.0).unwrap().expect("the row").state,
        ProcState::Running
    );
    std::fs::write(&go, b"go").expect("the job is let go");
    let gone = until(|| !letibot_tools::exec::detach::stamp_matches(pid, &stamp));
    assert!(gone, "the job's own process never ended");
    assert!(
        until(|| !matches!(
            job_state(&store, sid, &id.0).as_str(),
            "running" | crate::kept_jobs::DETACHED
        )),
        "the reattached job's end was never noticed (the row reads `{}`)",
        job_state(&store, sid, &id.0)
    );
    // And it is the restored child's to hear. The settle writes the row FIRST and queues the
    // settlement a moment after it, so a wake taken in that window has nothing to say - the wake is
    // asked again until it carries the ending, and never on a fixed sleep.
    next.provider = Some(Box::new(Says("noted")));
    let carried = crate::testing::wait_until(Duration::from_secs(60), || {
        let _ = next.wake();
        next.items().iter().any(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().any(|p| match p {
                UserPart::Text { text } => text.contains(&id.0),
                _ => false,
            }),
            _ => false,
        })
    });
    assert!(
        carried,
        "no turn carried the kept job's end to the child: {:?}",
        next.items()
    );
}

/// The marker the launcher leaves is the one the daemon takes: two spellings of one path. It is
/// beside the socket the DAEMON named - inside a session the launcher's `$SOCKET` is the peer
/// socket a head talks to, and a marker there is one the daemon never reads.
#[test]
fn the_restart_marker_is_where_the_launcher_leaves_it() {
    let at = crate::daemon::restart_marker(std::path::Path::new("/run/user/1/letibot/h-abc.sock"));
    assert_eq!(
        at,
        std::path::Path::new("/run/user/1/letibot/h-abc.sock.restart")
    );
    let launcher = include_str!("../../../../../scripts/letibot");
    assert!(
        launcher.contains("marker=\"$RESTART_SOCKET.restart\"")
            && launcher.contains("marker=\"$marker.restart\""),
        "the launcher moved it"
    );
    // Both spellings come off the daemon's own argv rather than the launcher's `$SOCKET`: that is
    // the peer socket inside a session, and the marker written beside it is never taken.
    assert!(
        launcher.contains("RESTART_SOCKET=\"$(daemon_socket \"$pid\" || true)\"")
            && launcher.contains("marker=\"$(daemon_socket \"$pid\" || true)\""),
        "the launcher writes the marker beside a socket the daemon did not name"
    );
}
