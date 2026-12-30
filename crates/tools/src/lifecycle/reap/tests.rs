use std::path::{Path, PathBuf};

use letibot_tokencore::store::{OwnerKind, OwnerRow, OwnerState, ProcState, ProcessRecord, Store};

use super::*;
use crate::lifecycle::{Places, now_ms};

/// A directory of this test's own, with everything a pass reads inside it.
struct Box_ {
    root: PathBuf,
}

impl Box_ {
    fn new(tag: &str) -> Box_ {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "letibot-reap-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Box_ { root }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn places(&self) -> Places {
        let runs = self.at("firecode/runs");
        let cache = self.at("firecode/cache");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(self.at("run")).unwrap();
        Places {
            gc_root: self.at("gc"),
            box_id: crate::lifecycle::box_id(),
            settings: crate::lifecycle::Settings::default(),
            data_dir: self.at("data"),
            rundir: self.at("run"),
            daemon_logs: self.at("logs"),
            firecode_runs: Some(runs),
            firecode_cache: Some(cache),
            proc_root: PathBuf::from("/proc"),
            cgroup_fs: PathBuf::from("/nonexistent/cgroup"),
            docker_engine: None,
        }
    }

    fn store(&self) -> Store {
        std::fs::create_dir_all(self.at("data")).unwrap();
        Store::open(&self.at("data/sessions.db")).expect("a store")
    }

    /// A runtime record the way the launcher writes one.
    fn daemon_record(&self, key: &str, workspace: &Path, pid: u32) {
        std::fs::create_dir_all(self.at("run")).unwrap();
        std::fs::write(
            self.at(&format!("run/{key}.json")),
            format!(
                r#"{{"workspace":"{}","socket":"{}","pid":{pid},"role":"head","model":"m","answers":"m","dialect":"d","bash":true,"started":"now"}}"#,
                workspace.display(),
                self.at(&format!("run/{key}.sock")).display()
            ),
        )
        .unwrap();
    }
}

impl Drop for Box_ {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Hands that reach nothing: these tests are about compute, and no fixture here has a remote host,
/// a shared target or a firecode verb to ask.
struct NoHands;

impl Hands for NoHands {
    fn firecode(&self, _: &[String]) -> Result<String, String> {
        Err("no firecode in this test".into())
    }
    fn lock_held(&self, _: &Path) -> Result<bool, String> {
        Err("no lock in this test".into())
    }
    fn host_command(&self, host: &str, _: &str) -> Result<String, String> {
        Err(format!("no {host} in this test"))
    }
    fn host_read(&self, host: &str, _: &str) -> Result<Vec<u8>, String> {
        Err(format!("no {host} in this test"))
    }
}

/// Bounds a test can wait for: nothing here is a real ten-second grace.
fn quick(by: &str) -> Ops {
    Ops {
        by: by.into(),
        firecode: None,
        grace: Duration::from_millis(200),
        after_kill: Duration::from_millis(200),
        daemon_grace: Duration::from_millis(200),
        hands: std::sync::Arc::new(NoHands),
        docker: crate::docker::Settings::default(),
        daemon_up_ms: None,
        measured: Default::default(),
    }
}

fn package(id: &str, lease_ms: i64, idle: i64) -> OwnerRow {
    let mut o = OwnerRow::live(id, OwnerKind::Package, Some("/w".into()), lease_ms);
    o.idle_ttl_ms = Some(idle);
    o.hard_ttl_ms = None;
    o
}

fn activity(busy: bool) -> Activity {
    Activity {
        busy,
        parent: None,
        daemon: None,
        kept: false,
        served_by: None,
        starting: false,
        remote_control: false,
        working: false,
        monitors: false,
    }
}

/// A package with a turn in flight is not closed however long it has been quiet: idleness is
/// "no turn, no job, no input", and one of them is there.
#[test]
fn a_turn_in_flight_is_never_idle() {
    let o = package("s-1", 0, 60_000);
    assert!(
        close_due(&o, &activity(true), 600_000).is_none(),
        "a busy owner was closed for idleness"
    );
    assert!(close_due(&o, &activity(false), 600_000).is_some());
}

/// The notice comes five minutes before the close, and not before - so a session that spoke
/// recently is not told anything.
#[test]
fn the_notice_is_five_minutes_ahead_of_the_close() {
    let o = package("s-1", 0, 60 * 60 * 1000);
    let a = activity(false);
    let closes_at = 60 * 60 * 1000;
    assert_eq!(notice_at(&o, &a, 1_000), None, "nothing to say yet");
    assert_eq!(
        notice_at(&o, &a, closes_at - NOTICE_LEAD_MS),
        Some(closes_at),
        "the notice goes out NOTICE_LEAD_MS before the idle close"
    );
    assert_eq!(notice_at(&o, &a, closes_at + 1), None, "and never after it");
    // And a held owner is never told it is about to close.
    let mut held = o.clone();
    held.held_until_ms = Some(0);
    assert_eq!(notice_at(&held, &a, closes_at - NOTICE_LEAD_MS), None);
}

/// The hard bound is the backstop a missing call bound needs, and it is a bound on an owner that is
/// NOT working: a job running, a watch armed or a turn in flight all hold it off. What keeps a job
/// that never ends from holding the bound for ever is not the close - it is the word said an hour
/// before the instant (`Seat::package_closing_soon`, and `closing_soon` for the judgement).
#[test]
fn a_hard_ttl_waits_for_a_job_a_watch_and_a_turn() {
    let mut o = package("s-1", 3_600_000 - 1_000, 60_000);
    // The bound runs from an hour ago; the lease is a minute old, so nothing here closes for
    // idleness and the only arm in question is the hard one.
    o.live_since_ms = Some(0);
    o.hard_ttl_ms = Some(3_600_000);
    assert!(
        close_due(&o, &activity(false), 3_600_000).is_some(),
        "past the bound with nothing running, and it stayed open"
    );
    assert!(
        close_due(&o, &activity(true), 3_600_000).is_none(),
        "a job running was no reason to leave the package open"
    );
    let watching = Activity {
        monitors: true,
        ..activity(false)
    };
    assert_eq!(
        close_due(&o, &watching, 3_600_000),
        None,
        "a package whose whole work is watching was closed by the bound"
    );
    let working = Activity {
        working: true,
        ..activity(true)
    };
    assert_eq!(close_due(&o, &working, 3_600_000), None);
    let starting = Activity {
        starting: true,
        ..activity(false)
    };
    assert_eq!(close_due(&o, &starting, 3_600_000), None);
}

/// A standing package - a monitor, started so and never any other way - is not bound by the hard
/// TTL at all. Nothing else about it changes: the idle TTL and a daemon that is gone keep it.
#[test]
fn a_standing_package_is_never_closed_by_the_hard_ttl() {
    let day = 24 * 60 * 60 * 1000;
    let mut o = package("s-1", 2 * day - 60_000, 60 * 60 * 1000);
    o.live_since_ms = Some(0);
    o.hard_ttl_ms = Some(day);
    o.standing = true;
    assert_eq!(
        close_due(&o, &activity(false), 2 * day),
        None,
        "the bound closed a standing package a day past it"
    );
    // The very same row without the flag is a package, and a package is bound.
    o.standing = false;
    let why = close_due(&o, &activity(false), 2 * day).expect("an ordinary package is bound");
    assert!(why.starts_with("hard TTL"), "{why}");
}

/// What the exemption does NOT buy: an owner with nothing running and nothing said for its idle
/// TTL is closed, standing or not. The bound is about age; idleness is about nobody caring.
#[test]
fn a_standing_package_still_closes_when_it_goes_idle() {
    let day = 24 * 60 * 60 * 1000;
    let mut o = package("s-1", 0, 30 * 60 * 1000);
    o.standing = true;
    o.hard_ttl_ms = Some(day);
    let why = close_due(&o, &activity(false), 31 * 60 * 1000).expect("idleness closed it");
    assert!(why.starts_with("idle"), "{why}");
}

/// Standing is the owner's kind of life, and no open takes it away. The daemon that reopens a
/// package writes its row from scratch through `owner_for_open`, and a flag lost on the way puts
/// the monitor back under the bound that killed it once already.
#[test]
fn a_reopen_keeps_a_standing_package_standing() {
    let b = Box_::new("standing-reopen");
    let store = b.store();
    let day = 24 * 60 * 60 * 1000;
    let mut first = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, 0)
        .expect("the first open");
    first.standing = true;
    store.put_owner(&first).expect("standing");
    assert!(
        store.owner("s-1").unwrap().unwrap().standing,
        "the flag did not survive the row"
    );
    store
        .set_owner_state("s-1", OwnerState::Closed, "let go", day / 2)
        .expect("closed");
    let mut row = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, day)
        .expect("the reopen");
    assert!(row.standing, "the reopen dropped the flag");
    // A fresh lease: the question here is the bound, and an idle close would answer it wrongly.
    row.lease_ms = 3 * day - 60_000;
    store.put_owner(&row).expect("live again");
    let row = store.owner("s-1").unwrap().unwrap();
    assert!(row.standing, "the flag did not survive the second write");
    assert_eq!(
        close_due(&row, &activity(false), 3 * day),
        None,
        "the bound came back with the reopen"
    );
}

/// A live monitor row IS an armed watch, and `activity` reads it: a package whose whole job is the
/// watching has no turn and no job for the reaper to find, which is how one came to be closed
/// mid-watch on 2026-12-29.
#[test]
fn an_armed_monitor_is_activity_and_a_retired_one_is_not() {
    let b = Box_::new("armed-watch");
    let store = b.store();
    let o = package("s-1", 0, 60_000);
    store.put_owner(&o).expect("the owner");
    let places = b.places();
    assert!(
        !super::activity(&store, &o, &places).monitors,
        "a package with no watch was read as armed"
    );
    store
        .put_monitor("s-1", "the-pr", "{}", "d-1", 60_000)
        .expect("the watch");
    assert!(
        super::activity(&store, &o, &places).monitors,
        "a live watch was not seen as work"
    );
    store.end_monitor("s-1", "the-pr").expect("retired");
    assert!(
        !super::activity(&store, &o, &places).monitors,
        "a retired watch still held the bound off"
    );
}

/// The hard TTL runs from the last return to live, not from creation: otherwise every resume of
/// a day-old package is closed at the next sweep, mid-turn.
#[test]
fn a_reopened_package_older_than_hard_ttl_is_not_closed() {
    let b = Box_::new("reopen-ttl");
    let store = b.store();
    let day = 24 * 60 * 60 * 1000;
    let first = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, 0)
        .expect("the first open");
    assert_eq!(first.hard_ttl_ms, Some(day));
    let mut closed = first.clone();
    closed.state = OwnerState::Closed;
    closed.closed_ms = Some(day / 2);
    store.put_owner(&closed).expect("closed");
    let reopen_at = day + 60 * 60 * 1000;
    let row = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, reopen_at)
        .expect("the reopen");
    assert_eq!(row.created_ms, 0, "the creation stays the record");
    store.put_owner(&row).expect("live again");
    let row = store.owner("s-1").unwrap().unwrap();
    assert_eq!(close_due(&row, &activity(true), reopen_at + 60_000), None);
    // The store's own reopen restarts the clock the same way.
    store.put_owner(&closed).expect("closed again");
    store.reopen_owner("s-1", reopen_at).expect("reopened");
    let row = store.owner("s-1").unwrap().unwrap();
    assert_eq!(close_due(&row, &activity(true), reopen_at + 60_000), None);
    // And the bound still holds a day after the reopen, with nothing running on it.
    let why = close_due(&row, &activity(false), reopen_at + day).expect("the bound came back");
    assert!(why.starts_with("hard TTL"), "{why}");
}

/// A close that follows a reopen waits its work grace again: the grace runs from the LAST close,
/// not the first one the row still records.
#[test]
fn a_second_close_restarts_work_grace() {
    let b = Box_::new("second-close");
    let store = b.store();
    let day = 24 * 60 * 60 * 1000;
    let first = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, 1_000)
        .expect("the first open");
    store.put_owner(&first).expect("live");
    store
        .set_owner_state("s-1", OwnerState::Closed, "idle 30m", 2_000)
        .expect("the first close");
    // Reopened a day later, and closed again a minute after that.
    store.reopen_owner("s-1", day).expect("reopened");
    store
        .set_owner_state("s-1", OwnerState::Closed, "idle 30m", day + 60_000)
        .expect("the second close");
    let row = store.owner("s-1").unwrap().unwrap();
    assert_eq!(
        row.closed_ms,
        Some(2_000),
        "the first close stays the record"
    );
    let grace = crate::lifecycle::plan::UNLANDED_GRACE_MS;
    assert_eq!(
        crate::lifecycle::work::due_at(&row),
        Some(day + 60_000 + grace),
        "the grace runs from the second close, so the tree is not archived at once"
    );
    // The plan's judge agrees: the same instant, not `reap now`.
    let holding = crate::lifecycle::plan::HoldingView {
        kind: "worktree".into(),
        class: letibot_tokencore::store::HoldingClass::Work,
        host: None,
        handle: "/w/wt-x".into(),
        state: letibot_tokencore::store::HoldingState::Held,
        stamp: String::new(),
        bytes: None,
        size_age_ms: None,
        size_partial: false,
        archive: None,
        why: None,
        memory: None,
        verdict: crate::lifecycle::plan::Verdict::Keep(String::new()),
    };
    match crate::lifecycle::plan::judge(&row, &holding, &b.places(), day + 120_000, None) {
        crate::lifecycle::plan::Verdict::At(at, _) => assert_eq!(at, day + 60_000 + grace),
        other => panic!("the judge must wait the second grace: {other:?}"),
    }
}

/// `busy` is the one witness both the close and the lease renewer read: an open job row of
/// the owner's makes it true, and nothing else in the store does.
#[test]
fn busy_reads_the_owners_open_job_rows() {
    let b = Box_::new("busy");
    let store = b.store();
    let owner = crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, None, 0)
        .expect("the open");
    store.put_owner(&owner).expect("live");
    assert!(!busy(&store, &owner), "nothing is running");
    let mut job = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .unwrap();
    let start = crate::exec::procs::read(job.id())
        .expect("the job's start time")
        .start;
    let mut rec = ProcessRecord::starting("s-1", "j1", None, job.id());
    rec.identity = format!("start:{start}");
    rec.state = ProcState::Running;
    store.put_process(&rec).expect("the job row");
    assert!(busy(&store, &owner), "an open job row with a live pid");
    let _ = job.kill();
    let _ = job.wait();
    let still_open = store
        .processes_of("s-1")
        .unwrap()
        .iter()
        .any(|p| p.state.is_open());
    assert_eq!(
        busy(&store, &owner),
        still_open,
        "the row the supervisor has not closed yet keeps it true, and nothing else does"
    );
}

/// The daemon-gone trigger reads the owner row's own daemon (pid and start time), not any daemon
/// that happens to serve the same repository: two owners of one repo are not one daemon.
#[test]
fn a_recorded_daemon_decides_the_daemon_gone_trigger() {
    let b = Box_::new("daemon-row");
    let store = b.store();
    let mut owner =
        crate::lifecycle::owner_for_open(&store, "s-1", OwnerKind::Package, Some("/w".into()), 0)
            .expect("the open");
    // A repo record whose pid is already gone: on the row's absence it would read as "dead".
    let mut dead = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .unwrap();
    b.daemon_record("k1", Path::new("/w"), dead.id());
    let _ = dead.kill();
    let _ = dead.wait();
    // The owner's own daemon, alive and recorded on the row.
    let mut mine = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .unwrap();
    owner.daemon_pid = Some(mine.id());
    owner.daemon_start = crate::exec::procs::read(mine.id()).map(|p| p.start);
    assert!(
        owner.daemon_start.is_some(),
        "the test's daemon has a start time"
    );
    store.put_owner(&owner).expect("the row");
    let row = store.owner("s-1").unwrap().unwrap();
    assert_eq!(
        daemon_state(&row, &b.places()),
        Some(true),
        "the row's own daemon is alive, whatever the repo's records say"
    );
    let _ = mine.kill();
    let _ = mine.wait();
    let row = store.owner("s-1").unwrap().unwrap();
    assert_eq!(
        daemon_state(&row, &b.places()),
        Some(false),
        "and gone, the trigger fires even though the repo record names a pid too"
    );
}

/// The daemon serving an owner is the one its row records, not every daemon the repo's runtime
/// records name: two owners of one repo are not one daemon, and answering the other one's pid
/// would have the close wait on, or stop, somebody else's daemon.
#[test]
fn an_owner_is_served_by_the_daemon_its_row_records() {
    let b = Box_::new("served");
    let mut owner = package("s-1", 0, 60_000);
    owner.repo = Some("/w".into());
    let mut other = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .unwrap();
    b.daemon_record("k1", Path::new("/w"), other.id());
    let places = b.places();
    assert_eq!(
        served_elsewhere(&owner, &places),
        Some(other.id()),
        "a row with no pair of its own reads the repo's record, as it always did"
    );

    let mut mine = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .unwrap();
    owner.daemon_pid = Some(mine.id());
    owner.daemon_start = crate::exec::procs::read(mine.id()).map(|p| p.start);
    assert_eq!(
        served_elsewhere(&owner, &places),
        Some(mine.id()),
        "the owner's own daemon, not the repo's other one"
    );
    let _ = mine.kill();
    let _ = mine.wait();
    let _ = other.kill();
    let _ = other.wait();
}

/// A stop aims at the pid the owner's row records, so a daemon with no runtime record at all is
/// still named by its own pid - and the sentence says which pid, not "no record".
#[test]
fn a_stop_aims_at_the_pid_the_row_records() {
    let b = Box_::new("end-daemon");
    let mut owner = package("s-1", 0, 60_000);
    owner.repo = Some("/w".into());
    // A pid above any `kernel.pid_max`: no process can be at it, so this test signals nobody.
    owner.daemon_pid = Some(4_000_000_000);
    owner.daemon_start = Some(1);
    let places = b.places();
    match end_daemon(&places, &quick("reap"), &owner, "pid:4000000000", true) {
        Ended::Gone(why) => assert!(
            why.contains("4000000000"),
            "the stop must aim at the row's own pid: {why}"
        ),
        other => panic!("expected the row's daemon to be found and gone: {other:?}"),
    }
}

/// The operator's hold stops every automatic trigger; an expired one does not.
#[test]
fn a_hold_stops_the_close_and_an_expired_one_does_not() {
    let mut o = package("s-1", 0, 60_000);
    o.held_until_ms = Some(0);
    assert!(close_due(&o, &activity(false), 10_000_000).is_none());
    o.held_until_ms = Some(5_000);
    assert!(close_due(&o, &activity(false), 10_000_000).is_some());
}

/// A child does not outlive a parent whose compute is gone.
#[test]
fn a_closed_parent_takes_its_child_with_it() {
    let mut child = package("s-2", 0, 60 * 60 * 1000);
    child.kind = OwnerKind::Subagent;
    child.parent_id = Some("s-1".into());
    let a = Activity {
        parent: Some(OwnerState::Closed),
        ..activity(false)
    };
    let why = close_due(&child, &a, 1_000).expect("a child of a closed parent is closed");
    assert!(why.contains("s-1"), "{why}");
}

/// The operator's own session is never closed by idleness, a TTL or a dead daemon: it is theirs.
#[test]
fn an_interactive_session_is_never_closed_automatically() {
    let mut o = OwnerRow::live("s-1", OwnerKind::Session, Some("/w".into()), 0);
    o.idle_ttl_ms = Some(1_000);
    o.hard_ttl_ms = Some(2_000);
    let a = Activity {
        daemon: Some(false),
        ..activity(false)
    };
    assert!(close_due(&o, &a, 10_000_000).is_none());
}

/// A daemon record with no process behind it means nothing is running the owner.
#[test]
fn a_record_with_no_process_behind_it_closes_the_owner() {
    let o = package("s-1", 0, 60 * 60 * 1000);
    let a = Activity {
        daemon: Some(false),
        ..activity(false)
    };
    let why = close_due(&o, &a, now_ms()).expect("its daemon is gone");
    assert!(why.contains("daemon"), "{why}");
}

/// A daemon that restarted keeping a job is not a daemon that is gone: the owner stays live for
/// the next one. The kept job is work, so the hard bound waits for it exactly as it waits for a
/// job still running - and the bound closes the owner once the job is gone.
#[test]
fn a_kept_job_holds_its_owner_across_the_restart_and_the_hard_ttl_waits_for_it() {
    let mut o = package("s-1", 0, 60 * 60 * 1000);
    let a = Activity {
        daemon: Some(false),
        kept: true,
        ..activity(true)
    };
    assert!(
        close_due(&o, &a, now_ms()).is_none(),
        "the restart closed it"
    );
    o.hard_ttl_ms = Some(3_600_000);
    assert!(
        close_due(&o, &a, 3_600_000).is_none(),
        "the hard TTL closed an owner over a job the restart kept alive"
    );
    // The job ends. The daemon is still gone, and now the bound has its say.
    let ended = Activity {
        daemon: Some(false),
        kept: true,
        ..activity(false)
    };
    let why = close_due(&o, &ended, 3_600_000).expect("the bound fired once the job was gone");
    assert!(why.starts_with("hard TTL"), "{why}");
}

// ---------------------------------------------------------------- the hands

/// A scope that is already empty is `Gone` and its directory goes with it: a step is done when the
/// thing is absent.
#[test]
fn an_empty_scope_is_gone_and_removed() {
    let b = Box_::new("empty-scope");
    let dir = b.at("cg/session.s-1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
    std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    std::fs::write(dir.join("cgroup.kill"), "").unwrap();
    let ended = end_scope(&dir, &quick("test"));
    assert!(matches!(ended, Ended::Gone(_)), "{ended:?}");
    // The directory is not asserted gone: a real cgroup is pseudo-files that `rmdir` takes whole,
    // and a fixture's plain files are not, which is the one thing a fixture cannot stand in for.
}

/// A scope the kernel still reports populated is `cgroup.kill`ed and, if it is still populated, is
/// `Refused`: never reported as reaped. The fixture stands in for the kernel by flipping its own
/// `cgroup.events` once the kill has been written.
#[test]
fn a_populated_scope_is_killed_and_believed_only_when_it_is_empty() {
    let b = Box_::new("scope");
    let dir = b.at("cg/session.s-1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cgroup.events"), "populated 1\n").unwrap();
    std::fs::write(dir.join("cgroup.procs"), "").unwrap();
    std::fs::write(dir.join("cgroup.kill"), "").unwrap();
    std::fs::write(dir.join("memory.current"), "2048\n").unwrap();

    // No fake kernel: the kill is written and the file still says populated, so the answer is
    // `Refused` and the operator is told what survived.
    let ended = end_scope(&dir, &quick("test"));
    match &ended {
        Ended::Refused(why) => assert!(why.contains("cgroup.kill"), "{why}"),
        other => panic!("a scope that would not empty was reported {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("cgroup.kill")).unwrap(),
        "1",
        "the kill was not written"
    );
}

/// A `process` row is ended by `(pid, start)` and by nothing else: a pid whose start time no longer
/// matches belongs to somebody else and is not signalled.
#[test]
fn a_process_is_ended_by_its_identity() {
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    let pid = child.id();
    let info = procs::read(pid).expect("its /proc entry");
    let ready = ProcessRecord {
        identity: format!("start:{}", info.start),
        ..ProcessRecord::starting("s-1", "j1", None, pid)
    };
    let ended = end_process(&ready, &quick("test"));
    let _ = child.wait();
    assert!(matches!(ended, Ended::Gone(_)), "{ended:?}");
    assert!(
        !procs::alive(pid, info.start),
        "the process answered `gone` and is alive"
    );

    // And a record whose start time is another process's refuses to signal even a live pid.
    let mut again = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    let stale = ProcessRecord {
        identity: format!("start:{}", 1),
        ..ProcessRecord::starting("s-1", "j2", None, again.id())
    };
    let ended = end_process(&stale, &quick("test"));
    assert!(
        matches!(ended, Ended::Gone(_)),
        "a pid that is not that process is not signalled: {ended:?}"
    );
    let _ = again.kill();
    let _ = again.wait();
}

/// A daemon the launcher recorded is stopped by `(pid, start)` and its record removed; a record
/// naming this very process is kept, because a reaper never reaps itself.
#[test]
fn a_daemon_is_stopped_and_its_record_goes_with_it() {
    let b = Box_::new("daemon");
    let places = b.places();
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    b.daemon_record("k1", Path::new("/w"), child.id());
    let mut owner = package("s-1", 0, 60_000);
    owner.state = OwnerState::Closing;
    let ended = end_daemon(
        &places,
        &quick("test"),
        &owner,
        &format!("pid:{}", child.id()),
        true,
    );
    let _ = child.wait();
    assert!(matches!(ended, Ended::Gone(_)), "{ended:?}");
    assert!(
        !b.at("run/k1.json").exists(),
        "a record with no process behind it is the stale handle this package ends"
    );

    b.daemon_record("me", Path::new("/w"), std::process::id());
    let kept = end_daemon(
        &places,
        &quick("test"),
        &owner,
        &format!("pid:{}", std::process::id()),
        true,
    );
    match kept {
        Ended::Kept(why) => assert!(why.contains("never reaps itself"), "{why}"),
        other => panic!("a reaper signalled its own process: {other:?}"),
    }
}

// ---------------------------------------------------------------- the pass

/// One pass over an idle package closes it, writes the notice first, and journals every step - and
/// a second pass over the same owner does nothing at all.
#[test]
fn an_idle_package_is_closed_by_one_pass_and_the_notice_comes_first() {
    let b = Box_::new("idle-pass");
    let places = b.places();
    let s = b.store();
    let now = 1_000_000;
    let owner = package("s-1", now - 60_000, 60_000);
    s.put_owner(&owner).expect("the owner");

    // One pass at the moment the notice is due: it is journaled and nothing is closed.
    let first = pass(&s, &places, &quick("test"), None, now - 1).expect("a pass");
    assert!(
        first.acts.iter().any(|a| a.kind == "notice"),
        "the notice comes first: {first:?}"
    );
    assert_eq!(
        s.owner("s-1").unwrap().unwrap().state,
        OwnerState::Live,
        "the notice closed the owner"
    );

    // And the pass that does close it: the notice is not written twice.
    let second = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    let back = s.owner("s-1").unwrap().unwrap();
    assert_eq!(back.state, OwnerState::Closed, "{second:?}");
    assert!(back.closed_ms.is_some());
    let log = s.reap_events_of("s-1").unwrap();
    assert_eq!(
        log.iter()
            .filter(|e| e.kind.as_deref() == Some("notice"))
            .count(),
        1,
        "the notice was written twice: {log:?}"
    );
    assert_eq!(
        log.last().map(|e| e.act.as_str()),
        Some("close"),
        "the close is the last journal line: {log:?}"
    );

    // A third pass has nothing left to do: a closed owner is not closed again.
    let third = pass(&s, &places, &quick("test"), None, now + 60_000).expect("a pass");
    assert!(third.acts.is_empty(), "{third:?}");
}

/// A held owner keeps everything and the pass says why, which is the one opt-out there is.
#[test]
fn a_held_owner_keeps_everything_and_says_why() {
    let b = Box_::new("held");
    let places = b.places();
    let s = b.store();
    let now = 1_000_000;
    let mut owner = package("s-1", 0, 60_000);
    owner.held_until_ms = Some(0);
    s.put_owner(&owner).expect("the owner");
    let out = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    assert!(out.acts.is_empty(), "a held owner lost something: {out:?}");
    assert_eq!(s.owner("s-1").unwrap().unwrap().state, OwnerState::Live);
    assert!(
        out.kept.iter().any(|k| k.contains("holds it")),
        "a pass that keeps something says why: {out:?}"
    );
}

/// A SIGKILLed daemon's owner is closed by a pass that never talks to a daemon: the process row's
/// `(pid, start)` is what ends the job, and the owner goes to `closed` once nothing is left.
#[test]
fn a_dead_daemons_job_is_ended_by_a_pass_that_asks_no_daemon() {
    let b = Box_::new("dead-daemon");
    let places = b.places();
    let s = b.store();
    let now = now_ms();
    let mut owner = package("s-1", now, 60 * 60 * 1000);
    // Its daemon's record is there and no process is behind it.
    b.daemon_record("gone", Path::new("/w"), 4_000_000_000);
    owner.state = OwnerState::Live;
    s.put_owner(&owner).expect("the owner");
    let mut job = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    let info = procs::read(job.id()).expect("its /proc entry");
    s.put_process(&ProcessRecord {
        identity: format!("start:{}", info.start),
        state: ProcState::Running,
        ..ProcessRecord::starting("s-1", "j1", None, job.id())
    })
    .expect("the job row");

    let out = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    let _ = job.wait();
    assert!(
        !procs::alive(job.id(), info.start),
        "the job outlived the pass: {out:?}"
    );
    let back = s.owner("s-1").unwrap().unwrap();
    assert_eq!(back.state, OwnerState::Closed, "{out:?}");
    let rec = s.process("s-1", "j1").unwrap().expect("the row");
    assert_eq!(rec.state, ProcState::Stopped, "the row still says running");
    assert!(
        s.reap_events_of("s-1")
            .unwrap()
            .iter()
            .any(|e| e.act == "kill" && e.handle.as_deref() == Some("j1")),
        "the kill is journaled"
    );
}

// On the host's real `/proc`, so Linux only: macOS has none, and a stand-in firecracker is found
// there by nothing.
#[cfg(target_os = "linux")]
/// A top-level package whose VM is up and whose daemon is gone: one pass brings the VM down with
/// firecode's own ladder and closes the owner, without talking to the daemon that booted it.
#[test]
fn a_vm_outliving_its_daemon_is_brought_down_and_seen_gone() {
    let b = Box_::new("vm");
    let places = b.places();
    let s = b.store();
    let now = now_ms();
    let owner = package("s-1", now, 60 * 60 * 1000);
    s.put_owner(&owner).unwrap();
    b.daemon_record("gone", Path::new("/w"), 4_000_000_000);

    let run = "firecode-20260101-120000-4242";
    // firecode's own records: a copy under the cache, named for the owner, and the run's files.
    let runs = places.firecode_runs.clone().unwrap();
    let copy = places.firecode_cache.clone().unwrap().join("s-1");
    std::fs::create_dir_all(&copy).unwrap();
    let dir = runs.join(run);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("project"), copy.display().to_string()).unwrap();
    std::fs::write(dir.join("owner"), "s-1\n").unwrap();
    // A stand-in firecracker: a script NAMED `firecracker`, run with `--id RUN`, ignoring SIGTERM
    // the way a jailed VM does.
    let script = b.at("firecracker");
    crate::testing::write_stub(
        &script,
        "#!/bin/sh\n[ \"$1\" = \"--id\" ] || exit 0\ntrap '' TERM\nwhile :; do sleep 0.2; done\n",
    );
    let mut fc = std::process::Command::new(&script)
        .args(["--id", run])
        .spawn()
        .expect("the stand-in firecracker");
    // The stand-in has to be in `/proc` before the pass looks for it.
    crate::testing::wait_until("the stand-in firecracker to be seen", || {
        !held::live_vms(&runs, &places.proc_root).is_empty()
    });
    // And firecode's CLI, whose `down` does nothing: the ladder below it is what takes the VM.
    let bin = b.at("down-here");
    crate::testing::write_stub(&bin, "#!/bin/sh\nexit 0\n");

    let ops = Ops {
        firecode: Some(bin),
        ..quick("test")
    };
    let out = pass(&s, &places, &ops, None, now).expect("a pass");
    let _ = fc.wait();
    // The stub's own `sleep 0.2` grandchild outlives the shell that started it by one nap, so
    // "nothing is running" is waited for: on an idle box the kill and this read are far enough
    // apart, and under a loaded one they are not. A VM the pass really left up still fails it.
    assert!(
        crate::testing::wait_within(crate::testing::PATIENCE, || {
            held::live_vms(&runs, &places.proc_root).is_empty()
        }),
        "the VM outlived the pass: {out:?}"
    );
    assert_eq!(
        s.owner("s-1").unwrap().unwrap().state,
        OwnerState::Closed,
        "{out:?}"
    );
    assert!(
        out.acts
            .iter()
            .any(|a| a.kind == "vm" && a.act == ReapAct::Kill),
        "the VM's end is journaled: {out:?}"
    );
}

// ---------------------------------------------------------------- whose store, whose daemon

/// A reaper whose own project file has nothing for the owner still finds the owner's running job
/// in the file of the daemon that ran it, and leaves the owner live.
#[test]
fn a_foreign_reaper_leaves_an_owner_whose_job_runs_in_another_project_file() {
    let b = Box_::new("foreign-file");
    let places = b.places();
    let dir = b.at("data");
    let reaper = Store::open_set(&dir, "aaaaaaaaaaaa").expect("the reaper's set");
    let theirs = Store::open_set(&dir, "bbbbbbbbbbbb").expect("the owner's set");
    let now = 10_000_000;
    reaper
        .put_owner(&package("s-1", now - 600_000, 60_000))
        .expect("the owner");
    theirs
        .put_process(&ProcessRecord {
            state: ProcState::Running,
            ..ProcessRecord::starting("s-1", "j1", None, 4_000_000_000)
        })
        .expect("the job row, in the owner's own file");
    assert!(
        reaper.processes_of("s-1").unwrap().is_empty(),
        "the fixture is the bug: the reaper's own file has no row"
    );

    let out = pass(&reaper, &places, &quick("test"), None, now).expect("a pass");
    assert_eq!(
        reaper.owner("s-1").unwrap().unwrap().state,
        OwnerState::Live,
        "a running job in the owner's file was judged idle: {out:?}"
    );
    assert!(
        !out.acts.iter().any(|a| a.kind == "notice"),
        "a busy owner was told it closes: {out:?}"
    );

    theirs
        .check_process("s-1", "j1", &Check::new(ProcState::Done, now, 0, "test"))
        .expect("the job ends");
    let out = pass(&reaper, &places, &quick("test"), None, now).expect("a pass");
    assert_ne!(
        reaper.owner("s-1").unwrap().unwrap().state,
        OwnerState::Live,
        "with the job ended the idle close happens: {out:?}"
    );
}

/// While the owner's daemon is up in another process, only that daemon judges the owner idle:
/// another reaper neither notices nor closes it.
#[test]
fn an_owner_served_by_another_live_daemon_is_not_closed_for_idleness() {
    let b = Box_::new("served");
    let places = b.places();
    let s = b.store();
    let mut daemon = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    b.daemon_record("k1", Path::new("/w"), daemon.id());
    let now = 10_000_000;
    s.put_owner(&package("s-1", now - 600_000, 60_000))
        .expect("the owner");
    let out = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    let state = s.owner("s-1").unwrap().unwrap().state;
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert_eq!(state, OwnerState::Live, "{out:?}");
    assert!(out.acts.is_empty(), "{out:?}");
}

/// A closing owner's daemon that still serves another live owner is drained, not signalled.
#[test]
fn a_daemon_serving_another_live_owner_is_not_stopped() {
    let b = Box_::new("drain");
    let places = b.places();
    let s = b.store();
    let mut daemon = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    b.daemon_record("k1", Path::new("/w"), daemon.id());
    let now = 10_000_000;
    let mut closing = package("s-1", now, 60_000);
    closing.state = OwnerState::Closing;
    closing.closed_why = Some("idle 1m: test".into());
    s.put_owner(&closing).expect("the closing owner");
    s.put_owner(&package("s-2", now, 60_000))
        .expect("a live owner on the same daemon");
    let out = pass(&s, &places, &quick("test"), Some("s-1"), now).expect("a pass");
    let alive = procs::read(daemon.id()).is_some_and(|i| procs::alive(daemon.id(), i.start));
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert!(
        alive,
        "a daemon with another live owner was stopped: {out:?}"
    );
    assert!(
        out.acts
            .iter()
            .any(|a| a.act == ReapAct::Keep && a.said.contains("draining")),
        "the keep says why: {out:?}"
    );
    assert_eq!(s.owner("s-1").unwrap().unwrap().state, OwnerState::Closing);
}

/// A daemon inside its start grace judges no owner idle or orphaned: its first pass runs before
/// its session is opened, on the lease the last daemon left. Past the grace the same owner closes.
#[test]
fn a_daemon_that_just_came_up_judges_no_owner_idle() {
    let b = Box_::new("start-grace");
    let places = b.places();
    let s = b.store();
    let now = 10_000_000;
    s.put_owner(&package("s-1", now - 600_000, 60_000))
        .expect("an owner with a stale lease");
    let starting = Ops {
        daemon_up_ms: Some(now - 1_000),
        ..quick("test")
    };
    let out = pass(&s, &places, &starting, None, now).expect("a pass");
    assert_eq!(
        s.owner("s-1").unwrap().unwrap().state,
        OwnerState::Live,
        "{out:?}"
    );
    assert!(out.acts.is_empty(), "no notice either: {out:?}");

    let a = Activity {
        daemon: Some(false),
        starting: true,
        ..activity(false)
    };
    assert!(
        close_due(&package("s-1", 0, 60_000), &a, now).is_none(),
        "a record its new daemon has not replaced yet is not a daemon gone"
    );

    let settled = Ops {
        daemon_up_ms: Some(now - START_GRACE_MS),
        ..quick("test")
    };
    let out = pass(&s, &places, &settled, None, now).expect("a pass");
    assert_eq!(
        s.owner("s-1").unwrap().unwrap().state,
        OwnerState::Closed,
        "past the grace the idle close happens: {out:?}"
    );
}

/// The reaper's stop leaves the restart marker beside the daemon's socket before the signal, so
/// the daemon keeps its host jobs, and removes one a daemon did not take. A hard close of an owner
/// with its own job open stops the daemon plainly, and that job ends.
#[test]
fn the_reapers_stop_asks_the_daemon_to_keep_its_jobs() {
    assert!(
        stop_saw_the_marker("keep-jobs", true),
        "the daemon was signalled with no marker"
    );
    assert!(
        !stop_saw_the_marker("end-jobs", false),
        "a hard close kept the owner's own job"
    );
}

/// Stop a fake daemon through `end_daemon` and answer whether it saw the marker on its SIGTERM.
fn stop_saw_the_marker(name: &str, keep_jobs: bool) -> bool {
    let b = Box_::new(name);
    let places = b.places();
    let marker = super::super::restart_marker(&b.at("run/k1.sock"));
    let seen = b.at("seen");
    let script = b.at("daemon.sh");
    crate::testing::write_stub(
        &script,
        &format!(
            "#!/bin/sh\n[ -n \"${p}\" ] && exit 0\ntrap 'if [ -e \"{m}\" ]; then : >\"{s}\"; fi; exit 0' TERM\nwhile :; do sleep 0.05; done\n",
            p = crate::testing::STUB_PROBE,
            m = marker.display(),
            s = seen.display()
        ),
    );
    let mut child = std::process::Command::new(&script)
        .spawn()
        .expect("a fake daemon");
    // The stub has to have run its first two lines - the TERM trap among them - before the record
    // names it, or the signal arrives before there is a trap to take it. A fixture's own startup,
    // not a measurement: nothing here is asserted about how long it took.
    std::thread::sleep(Duration::from_millis(100));
    b.daemon_record("k1", Path::new("/w"), child.id());
    let mut owner = package("s-1", 0, 60_000);
    owner.state = OwnerState::Closing;
    let ended = end_daemon(
        &places,
        &quick("test"),
        &owner,
        &format!("pid:{}", child.id()),
        keep_jobs,
    );
    let _ = child.kill();
    let _ = child.wait();
    assert!(matches!(ended, Ended::Gone(_)), "{ended:?}");
    assert!(
        !marker.exists(),
        "a marker the daemon left would keep a later plain stop's jobs"
    );
    seen.exists()
}

/// A session a person drives from a chat is never closed by the hard TTL or idleness, however
/// old: a reboot leaves its owner row live with the old clock, and the wake must stick.
#[test]
fn a_remote_controlled_session_is_never_closed_automatically() {
    let old = package("s-rc", 0, 60 * 60 * 1000);
    let a = Activity {
        remote_control: true,
        ..activity(false)
    };
    let week = 7 * 24 * 60 * 60 * 1000;
    assert_eq!(close_due(&old, &a, week), None);
    assert!(close_due(&old, &activity(false), week).is_some());
}

/// A daemon that takes an owner over after its previous daemon exited is not closed by a pass
/// whose owner list was read before the takeover, nor by the new daemon's own pass.
#[test]
fn a_daemon_that_took_an_owner_over_is_not_closed_by_a_pass_read_before_it() {
    let b = Box_::new("takeover");
    let places = b.places();
    let s = b.store();
    let now = now_ms();
    let mut owner = package("s-1", now, 60 * 60 * 1000);
    owner.daemon_pid = Some(4_000_000_000);
    owner.daemon_start = Some(1);
    s.put_owner(&owner).expect("the owner");
    // Another daemon's pass reads its list while the old daemon is gone.
    let read_by_the_pass = s.owner("s-1").unwrap().expect("the row");

    // The new daemon opens the owner: its open writes its own pid and start on the row.
    let mut new_daemon = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    let info = procs::read(new_daemon.id()).expect("its /proc entry");
    let mut taken =
        crate::lifecycle::owner_for_open(&s, "s-1", OwnerKind::Package, Some("/w".into()), now)
            .expect("the open's row");
    taken.daemon_pid = Some(new_daemon.id());
    taken.daemon_start = Some(info.start);
    s.put_owner(&taken).expect("the takeover");

    let mut out = Pass::default();
    compute(
        &s,
        &places,
        &quick("test"),
        &read_by_the_pass,
        now,
        &|_| false,
        &mut out,
    );
    let after_other = s.owner("s-1").unwrap().unwrap();

    let mine = Ops {
        daemon_up_ms: Some(now),
        ..quick("new daemon")
    };
    let own = pass(&s, &places, &mine, None, now + START_GRACE_MS + 1).expect("a pass");
    let after_own = s.owner("s-1").unwrap().unwrap();
    let _ = new_daemon.kill();
    let _ = new_daemon.wait();

    assert_eq!(
        after_other.state,
        OwnerState::Live,
        "a pass closed the owner on the daemon it read before the takeover: {out:?}"
    );
    assert_eq!(after_own.state, OwnerState::Live, "{own:?}");
    assert!(
        s.reap_events_of("s-1")
            .unwrap()
            .iter()
            .all(|e| e.act != "signal" && e.act != "close"),
        "{:?}",
        s.reap_events_of("s-1").unwrap()
    );

    // And with the new daemon gone too, the same pass closes it: the check can still fire.
    let gone = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    assert_eq!(
        s.owner("s-1").unwrap().unwrap().state,
        OwnerState::Closed,
        "{gone:?}"
    );
}

/// Past its hard TTL an owner another live daemon serves is that daemon's to close: only it sees
/// the turn in flight. A lease gone stale says nobody is judging it, and the bound holds again.
#[test]
fn a_hard_ttl_leaves_an_owner_to_the_live_daemon_that_serves_it() {
    let b = Box_::new("hard-served");
    let places = b.places();
    let s = b.store();
    let mut daemon = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a sleep");
    let info = procs::read(daemon.id()).expect("its /proc entry");
    let day = 24 * 60 * 60 * 1000;
    let now = 10 * day;
    let mut owner = package("s-1", now - 60_000, 30 * 60 * 1000);
    owner.kind = OwnerKind::Subagent;
    owner.hard_ttl_ms = Some(day);
    owner.live_since_ms = Some(now - day - 1);
    owner.daemon_pid = Some(daemon.id());
    owner.daemon_start = Some(info.start);
    s.put_owner(&owner).expect("the owner");
    let out = pass(&s, &places, &quick("test"), None, now).expect("a pass");
    let served = s.owner("s-1").unwrap().unwrap().state;
    let alive = procs::alive(daemon.id(), info.start);

    owner.lease_ms = now - 31 * 60 * 1000;
    s.put_owner(&owner).expect("a stale lease");
    pass(&s, &places, &quick("test"), None, now).expect("a pass");
    let wedged = s.owner("s-1").unwrap().unwrap().state;
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert_eq!(served, OwnerState::Live, "{out:?}");
    assert!(alive, "the daemon serving it was stopped: {out:?}");
    assert_ne!(wedged, OwnerState::Live, "the backstop did not fire");
}

/// Two reapers that reach one daemon signal it once: a daemon reads a second SIGTERM as *exit
/// now* and drops the rows of the turn it was settling.
#[test]
fn two_reapers_signal_one_daemon_once() {
    let b = Box_::new("one-term");
    let places = b.places();
    let seen = b.at("terms");
    let script = b.at("daemon.sh");
    crate::testing::write_stub(
        &script,
        &format!(
            "#!/bin/sh\n[ -n \"${p}\" ] && exit 0\nn=0\ntrap 'echo t >>\"{s}\"; n=1' TERM\n: >\"{s}\"\nwhile [ $n = 0 ]; do sleep 0.05; done\ni=0\nwhile [ $i -lt 20 ]; do sleep 0.05; i=$((i+1)); done\nexit 0\n",
            p = crate::testing::STUB_PROBE,
            s = seen.display()
        ),
    );
    let mut child = std::process::Command::new(&script)
        .spawn()
        .expect("a fake daemon");
    let pid = child.id();
    let up = Instant::now() + Duration::from_secs(20);
    while !seen.exists() && Instant::now() < up {
        std::thread::sleep(Duration::from_millis(10));
    }
    b.daemon_record("k1", Path::new("/w"), pid);
    let ops = Ops {
        daemon_grace: Duration::from_secs(20),
        ..quick("test")
    };
    // Reaped as it exits: a zombie would keep the pid until both stops gave up on it.
    let reaped = std::thread::spawn(move || child.wait());
    let terms = || std::fs::read_to_string(&seen).unwrap_or_default();
    std::thread::scope(|t| {
        for id in ["s-1", "s-2"] {
            // The second reaper comes once the first signal was taken: two pending SIGTERMs are one.
            let until = Instant::now() + Duration::from_secs(20);
            while id == "s-2" && terms().is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let (places, ops) = (&places, &ops);
            t.spawn(move || {
                let mut owner = package(id, 0, 60_000);
                owner.state = OwnerState::Closing;
                end_daemon(places, ops, &owner, &format!("pid:{pid}"), true)
            });
        }
    });
    let _ = reaped.join();
    assert_eq!(terms().lines().count(), 1, "{:?}", terms());
}
