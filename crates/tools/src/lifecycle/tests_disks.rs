//! G4's done-whens, each against a fixture: caches gone one pass after a close with the worktree
//! still there, a shared target under its lock, a firecode run retired by whichever door this CLI
//! has, a copy-out archived before it is removed, a stale remote lease swept and bundled, and a host
//! this box could not reach marked `lost` and retried. Plus the one the box found for us: a session's
//! `/tmp` is not on the runtime tmpfs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use letibot_tokencore::store::{
    HoldingClass, HoldingRow, HoldingState, OwnerKind, OwnerRow, OwnerState, Store,
};

use super::*;

/// A directory of its own per test, removed when it ends.
struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let p = std::env::temp_dir().join(format!(
            "letibot-disks-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Fixture(p)
    }

    fn at(&self, rel: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn file(&self, rel: &str, bytes: usize) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&p, "x".repeat(bytes)).unwrap();
        p
    }

    /// This box's places, pointed at the fixture: no firecode, no cgroup, no real `/proc`.
    fn places(&self) -> Places {
        Places {
            gc_root: self.at("gc"),
            box_id: "lab2x1".into(),
            settings: Settings::default(),
            data_dir: self.at("data"),
            rundir: self.at("run"),
            daemon_logs: self.at("logs"),
            firecode_runs: Some(self.at("runs")),
            firecode_cache: Some(self.at("cache")),
            proc_root: self.at("proc"),
            cgroup_fs: self.at("cg"),
            docker_engine: None,
        }
    }

    fn store(&self) -> Store {
        Store::open_in_memory().expect("an in-memory store")
    }

    fn owner(&self, _places: &Places, id: &str, state: OwnerState) -> OwnerRow {
        let repo = self.at("repo");
        OwnerRow {
            state,
            closed_ms: Some(now_ms() - 1000),
            ..OwnerRow::live(
                id,
                OwnerKind::Package,
                Some(repo.display().to_string()),
                now_ms(),
            )
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The hands, as a fixture: the firecode verb is a verdict the test sets, the lock is the REAL
/// `/proc/locks` read (`BoxHands::lock_held`), and a "host" is this machine's own shell - so a
/// script the production pass would send over ssh runs here against a fixture root.
type FirecodeFake = Box<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>;

struct StubHands {
    real: BoxHands,
    firecode: FirecodeFake,
    calls: Mutex<Vec<Vec<String>>>,
    /// `None`: a host that answers. `Some(why)`: a host this box cannot ask.
    unreachable: Mutex<Option<String>>,
    /// What this fixture's host shares with every session on it - a test's value, never
    /// `hosts.toml`, because a fixture that read the operator's file would test their machine.
    shared: Mutex<Vec<String>>,
    /// Every path this fixture was asked for over the "wire": one entry per bundle a pass READ.
    reads: Mutex<Vec<String>>,
}

impl StubHands {
    fn new(firecode: impl Fn(&[String]) -> Result<String, String> + Send + Sync + 'static) -> Self {
        StubHands {
            real: BoxHands::new(),
            firecode: Box::new(firecode),
            calls: Mutex::new(Vec::new()),
            unreachable: Mutex::new(None),
            shared: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
        }
    }

    /// How many files a pass read over the wire: a bundle read again is the whole of this bug.
    fn reads(&self) -> usize {
        self.reads.lock().unwrap().len()
    }
}

impl Hands for StubHands {
    fn firecode(&self, args: &[String]) -> Result<String, String> {
        self.calls.lock().unwrap().push(args.to_vec());
        (self.firecode)(args)
    }

    fn lock_held(&self, target: &Path) -> Result<bool, String> {
        self.real.lock_held(target)
    }

    fn shared_paths(&self, _host: &str) -> Vec<String> {
        self.shared.lock().unwrap().clone()
    }

    fn host_command(&self, _host: &str, script: &str) -> Result<String, String> {
        if let Some(why) = self.unreachable.lock().unwrap().clone() {
            return Err(why);
        }
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    fn host_read(&self, _host: &str, path: &str) -> Result<Vec<u8>, String> {
        self.reads.lock().unwrap().push(path.to_string());
        std::fs::read(path).map_err(|e| format!("{path}: {e}"))
    }
}

/// The one pass, with the fixture's hands and no firecode for the compute half: every owner here
/// is past its compute already, so the disk half is what runs.
fn pass(
    store: &Store,
    places: &Places,
    hands: &Arc<StubHands>,
    now: i64,
    only: Option<&str>,
) -> StoreResult<Pass> {
    let ops = Ops {
        by: "test".into(),
        firecode: None,
        hands: Arc::clone(hands) as Arc<dyn Hands>,
        ..Ops::here("test")
    };
    super::pass(store, places, &ops, only, now)
}

/// `git` with this box's config held out of it, so a fixture commits the same way everywhere.
fn git(root: &Path, args: &[&str]) -> String {
    let out = crate::testing::git(root).args(args).output().expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// **Done when** a package that builds leaves no directory under its owner root's `target/` one
/// pass after close, and its worktree (a `work` holding) is still there. Its `tmp/` is NOT among
/// what goes: a scratch holds what the package wrote and nothing rebuilds it, so it stays
/// `[gc] scratch_keep` and the pass says where it is.
#[test]
fn a_closed_owner_loses_its_caches_and_keeps_its_worktree() {
    let f = Fixture::new("caches");
    let places = f.places();
    let store = f.store();
    let owner = f.owner(&places, "s-1", OwnerState::Closed);
    register(&store, &places, &owner).expect("the owner and its root");
    let root = places.owner_root("s-1");
    f.file("gc/lab2x1/s-1/target/debug/deps/libx.rlib", 8192);
    f.file("gc/lab2x1/s-1/tmp/session/scratch.tmp", 1024);
    f.at("gc/lab2x1/s-1/wt");
    f.file("gc/lab2x1/s-1/wt/Cargo.toml", 32);
    refresh(&store, &owner, &places).expect("the pass that writes them down");

    let hands = Arc::new(StubHands::new(|_| Err("no firecode here".into())));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-1")).expect("a pass");

    assert!(!root.join("target").exists(), "a build's target is a cache");
    assert!(
        root.join("tmp/session/scratch.tmp").is_file(),
        "a session's scratch is kept: a stop of a finished audit took 194 screenshots this way"
    );
    assert!(
        report
            .kept
            .iter()
            .any(|k| k.contains("tmp") && k.contains("is kept until")),
        "the pass says where the kept scratch is: {:#?}",
        report.kept
    );
    assert!(root.join("wt").exists(), "a worktree is work, and it stays");
    assert!(
        report.kept.iter().any(|k| k.contains("wt")),
        "the pass says why the worktree stays: {:#?}",
        report.kept
    );
    let log = store.reap_events_of("s-1").expect("the journal");
    assert!(
        log.iter()
            .any(|e| e.act == "remove" && e.kind.as_deref() == Some("target")),
        "every removal is journaled: {log:#?}"
    );
    assert!(
        !log.iter()
            .any(|e| e.act == "remove" && e.kind.as_deref() == Some("tmp")),
        "a scratch inside its keep is never journaled as a removal: {log:#?}"
    );
    let rows = store.holdings_of("s-1").expect("a read");
    let state = |kind: &str| {
        rows.iter()
            .find(|r| r.kind == kind)
            .map(|r| r.state)
            .expect(kind)
    };
    assert_eq!(state("target"), HoldingState::Gone);
    assert_eq!(state("tmp"), HoldingState::Held);
    assert_eq!(state("worktree"), HoldingState::Held);
    // And a second pass has nothing to do: an act is done when the thing is ABSENT.
    let again = pass(&store, &places, &hands, now_ms(), Some("s-1")).expect("a second pass");
    assert!(again.acts.is_empty(), "{:#?}", again.acts);
}

/// **Done when** the scratch a stopped package left is there for `[gc] scratch_keep` and a pass
/// past that removes it, journalled with the sentence that says what went: a week is the operator's
/// working week, and the journal is how anyone later tells the difference between a scratch nobody
/// claimed and one that was never there.
#[test]
fn a_kept_scratch_goes_once_its_keep_is_over() {
    let f = Fixture::new("scratch-keep");
    let places = f.places();
    let store = f.store();
    let owner = f.owner(&places, "s-11", OwnerState::Closed);
    register(&store, &places, &owner).expect("the owner and its root");
    let shot = f.file("gc/lab2x1/s-11/tmp/finding-07.png", 2048);
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no firecode here".into())));

    let at_close = pass(&store, &places, &hands, now_ms(), Some("s-11")).expect("at close");
    assert!(shot.is_file(), "a stop keeps what the package wrote");
    assert!(
        at_close.acts.iter().all(|a| a.kind != "tmp"),
        "the scratch is not an act inside its keep: {:#?}",
        at_close.acts
    );

    // A day past the keep, with nothing having claimed it: this is the pass that ends it.
    let past = places.settings.scratch_keep() + 86_400_000;
    let later = pass(&store, &places, &hands, now_ms() + past, Some("s-11"))
        .expect("a pass past the scratch keep");
    assert!(!shot.exists(), "its keep is over: {:#?}", later.acts);
    let log = store.reap_events_of("s-11").expect("the journal");
    let gone = log
        .iter()
        .find(|e| e.act == "remove" && e.kind.as_deref() == Some("tmp"))
        .unwrap_or_else(|| panic!("the scratch removal is journaled: {log:#?}"));
    assert!(
        gone.said.contains("kept") && gone.said.contains("nothing claimed it"),
        "and it says what went: {}",
        gone.said
    );
}

/// **Done when** a package that is still running keeps its scratch: the keep window starts at the
/// close, and an owner whose compute stands is not a scratch yet.
#[test]
fn a_running_packages_scratch_is_untouched() {
    let f = Fixture::new("scratch-live");
    let places = f.places();
    let store = f.store();
    let mut owner = f.owner(&places, "s-12", OwnerState::Live);
    owner.closed_ms = None;
    // No idle TTL and a lease written this instant: nothing about this owner is reclaimable.
    owner.idle_ttl_ms = None;
    owner.hard_ttl_ms = None;
    owner.lease_ms = now_ms();
    register(&store, &places, &owner).expect("the owner and its root");
    let shot = f.file("gc/lab2x1/s-12/tmp/finding-07.png", 1024);
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no firecode here".into())));

    let report = pass(
        &store,
        &places,
        &hands,
        now_ms() + 30 * 86_400_000,
        Some("s-12"),
    )
    .expect("a pass a month on");
    assert!(
        shot.is_file(),
        "a live owner's scratch is in use, not kept: {:#?}",
        report.acts
    );
}

/// **Done when** the door that stopped a package says where its scratch is and until when, from the
/// close the store carries: the answer a coordinator reads instead of asking for the work to be run
/// again. An owner this box holds no scratch of gets no sentence at all.
#[test]
fn the_answer_for_a_stopped_session_names_its_kept_scratch() {
    let f = Fixture::new("scratch-answer");
    let places = f.places();
    let store = f.store();
    let mut owner = f.owner(&places, "s-13", OwnerState::Closed);
    owner.closed_ms = Some(now_ms() - 3_600_000);
    store.put_owner(&owner).expect("the closed owner");
    let dir = scratch_dir(&places, "s-13");
    f.file("gc/lab2x1/s-13/tmp/finding-07.png", 2048);

    let (at, until) = kept_scratch(&store, &places, "s-13", now_ms()).expect("its kept scratch");
    assert_eq!(at, dir, "the answer is the path, not a promise");
    assert_eq!(
        until,
        owner.closed_ms.unwrap() + places.settings.scratch_keep()
    );
    let said = kept_scratch_said(&at, until, now_ms());
    assert!(
        said.contains(&dir.display().to_string()) && said.contains("is kept until"),
        "and it is said with the path in it: {said}"
    );
    assert!(
        kept_scratch(&store, &places, "s-absent", now_ms()).is_none(),
        "nothing to name for a session whose scratch is not on this box"
    );
}

/// One reaper: the pass that closes an idle owner also removes its caches, and an owner held by the
/// operator keeps both its compute and its caches.
#[test]
fn the_pass_that_closes_an_owner_frees_its_caches_and_a_hold_keeps_both() {
    let f = Fixture::new("one-pass");
    let places = f.places();
    let store = f.store();
    let mut owner = f.owner(&places, "s-7", OwnerState::Live);
    owner.closed_ms = None;
    owner.idle_ttl_ms = Some(60_000);
    owner.hard_ttl_ms = None;
    owner.lease_ms = now_ms() - 120_000;
    register(&store, &places, &owner).expect("the owner and its root");
    let root = places.owner_root("s-7");
    f.file("gc/lab2x1/s-7/target/debug/deps/libx.rlib", 4096);
    refresh(&store, &owner, &places).expect("discovered");

    store.hold_owner("s-7", Some(0)).expect("a hold");
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let held = pass(&store, &places, &hands, now_ms(), Some("s-7")).expect("a pass");
    let state = || store.owner("s-7").unwrap().unwrap().state;
    assert_eq!(state(), OwnerState::Live, "{held:#?}");
    assert!(root.join("target").exists(), "a hold keeps the caches too");
    assert!(
        held.kept.iter().any(|k| k.contains("holds it")),
        "{:#?}",
        held.kept
    );

    store.hold_owner("s-7", None).expect("a release");
    let report = pass(&store, &places, &hands, now_ms(), Some("s-7")).expect("a pass");
    assert_eq!(state(), OwnerState::Closed, "{report:#?}");
    assert!(
        !root.join("target").exists(),
        "closed and freed in one pass: {report:#?}"
    );
}

/// **Done when** a shared target over its quota with no lock held is removed, and one with the lock
/// held is kept and said. The lock is a real `flock` and the answer is a real `/proc/locks` read.
#[test]
fn a_shared_target_over_its_quota_goes_only_under_a_free_lock() {
    let f = Fixture::new("shared");
    let mut places = f.places();
    let target = f.at("target-landing");
    f.file("target-landing/debug/deps/big.rlib", 64 * 1024);
    places.settings.shared = vec![SharedTarget {
        path: target.clone(),
        quota: Some(4096),
        idle_days: None,
    }];
    let store = f.store();
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));

    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    assert!(!target.exists(), "over quota and unlocked: removed");
    assert!(
        report.acts.iter().any(|a| a.kind == "target"),
        "{:#?}",
        report.acts
    );

    // The same target, rebuilt, with the lock `rrun-runner` takes BESIDE it held by this process.
    f.file("target-landing/debug/deps/big.rlib", 64 * 1024);
    let lock = std::fs::File::create(format!("{}.rrun.lock", target.display())).expect("the lock");
    use std::os::unix::io::AsRawFd;
    let took = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if !took {
        letibot_tokencore::apparatus::absent(
            "an exclusive `flock` on a file beside the target, which this box grants",
        );
        return;
    }
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    assert!(target.exists(), "a build holds it: nothing is removed");
    assert!(
        report
            .kept
            .iter()
            .any(|k| k.contains("holds its lock") && k.contains("over its quota")),
        "{:#?}",
        report.kept
    );
}

/// A firecode without `gc --run` still retires a run: the design's fallback move into
/// `runs-archive/`, and it says which door it used. With the verb, firecode's own removal is used
/// and nothing is moved.
#[test]
fn a_run_directory_is_retired_by_the_verb_or_by_the_move() {
    let f = Fixture::new("runs");
    let places = f.places();
    let runs = places.firecode_runs.clone().expect("the runs dir");
    let run = "firecode-20261112-111454-2218966";
    f.file(&format!("runs/{run}/project"), 16);
    f.file(&format!("runs/{run}/owner"), 8);
    std::fs::write(f.0.join(format!("runs/{run}/owner")), "s-2").unwrap();
    let store = f.store();
    let mut owner = f.owner(&places, "s-2", OwnerState::Settled);
    owner.state = OwnerState::Settled;
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("the run is discovered");
    assert!(
        store
            .holdings_of("s-2")
            .unwrap()
            .iter()
            .any(|r| r.kind == super::VM && r.class == HoldingClass::Record),
        "a run whose firecracker is gone is a record"
    );

    let hands = Arc::new(StubHands::new(|_| {
        Err("`gc --help` names no `--run`".into())
    }));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-2")).expect("a pass");
    assert!(!runs.join(run).exists(), "the run is out of `runs/`");
    let moved = runs
        .parent()
        .unwrap()
        .join("runs-archive")
        .join(stamp_of(now_ms()).get(..7).unwrap())
        .join(run);
    assert!(moved.is_dir(), "moved into {}", moved.display());
    assert!(
        report.acts.iter().any(|a| a.said.contains("runs-archive")),
        "{:#?}",
        report.acts
    );

    // And the other door: a firecode that has the verb removes it itself and nothing is moved.
    let run2 = "firecode-20261112-120000-99";
    f.file(&format!("runs/{run2}/project"), 16);
    std::fs::write(f.0.join(format!("runs/{run2}/owner")), "s-2").unwrap();
    let mut owner = owner.clone();
    owner.id = "s-2".into();
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("discovered");
    let runs2 = runs.clone();
    let path = runs.join(run2);
    let hands = Arc::new(StubHands::new(move |args| {
        assert!(
            args.starts_with(&["gc".to_string(), "--run".to_string()]),
            "{args:?}"
        );
        std::fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
        Ok(String::new())
    }));
    pass(&store, &places, &hands, now_ms(), Some("s-2")).expect("a pass");
    assert!(!runs2.join(run2).exists());
    assert!(!moved.with_file_name(run2).exists(), "nothing was moved");
}

/// **A copy-out is work**: its commits are fetched into `refs/letibot/archive/<owner>/` and read
/// back before the directory goes.
#[test]
fn a_copy_out_is_in_the_archive_namespace_before_it_is_removed() {
    let f = Fixture::new("copyout");
    let places = f.places();
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);

    // A copy-out: a clone with a commit the source does not have, and one changed file.
    let copy = f.at("cache/s-3-20261112-115500");
    git(
        &f.0,
        &[
            "clone",
            "-q",
            repo.to_str().unwrap(),
            copy.to_str().unwrap(),
        ],
    );
    std::fs::write(copy.join("b.txt"), "the guest's work\n").unwrap();
    git(&copy, &["add", "-A"]);
    git(&copy, &["commit", "-q", "-m", "the guest's own commit"]);
    std::fs::write(copy.join("a.txt"), "one\ntwo (uncommitted)\n").unwrap();
    let tip = git(&copy, &["rev-parse", "HEAD"]).trim().to_string();

    let store = f.store();
    let owner = f.owner(&places, "s-3", OwnerState::Settled);
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("the copy-out is discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-3")).expect("a pass");

    assert!(!copy.exists(), "the copy-out is gone");
    let heads = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/letibot/archive/s-3",
        ],
    );
    assert!(
        heads.contains(&tip),
        "the guest's commit is reachable from the archive: {heads}"
    );
    assert!(
        heads.contains("copy-out/20261112-115500/wip"),
        "and so is the uncommitted half: {heads}"
    );
    assert!(
        report
            .acts
            .iter()
            .any(|a| a.said.contains("refs/letibot/archive")),
        "{:#?}",
        report.acts
    );
}

/// **Done when** a remote owner whose lease is not renewed has its processes ended and its caches
/// removed by the host's own pass, a bundle holds its unfetched commit, and the home box later
/// fetches that bundle into the archive namespace - after which the bundle goes.
#[test]
fn a_stale_remote_lease_is_swept_bundled_and_fetched_home() {
    let f = Fixture::new("remote");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let root = f.at("host");
    let work = f.at("host/repo/abc");
    git(&work, &["init", "-q", "-b", "main"]);
    std::fs::write(work.join("unfetched.txt"), "only here\n").unwrap();
    git(&work, &["add", "-A"]);
    git(
        &work,
        &["commit", "-q", "-m", "a commit the home box does not have"],
    );
    let tip = git(&work, &["rev-parse", "HEAD"]).trim().to_string();

    // The stamp the placement writes, with a lease two hours older than its own idle TTL.
    let owner = remote::RemoteOwner {
        owner: "s-4".into(),
        box_id: "lab2x1".into(),
        kind: "package".into(),
        created_ms: now_ms() - 7_200_000,
        lease_ms: now_ms() - 7_200_000,
        idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
        work: Some(work.display().to_string()),
        ledger: Some(f.at("host/.letibot-jobs/abc").display().to_string()),
    };
    let home = remote::owner_root(&root, "s-4");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(OWNER_JSON), owner.line()).unwrap();
    f.file("host/.letibot-home/s-4/tmp/worker.tmp", 4096);
    f.file("host/.letibot-home/s-4/target/debug/blob", 8192);
    f.file("host/.letibot-home/s-4/build/rano-src/x.c", 2048);
    // A scratch is kept `[gc] scratch_keep`, and this test is about the build output: this one has
    // stood eight days with nobody claiming it, which is the answer the sweep is asked for.
    age_scratch(&f, "host/.letibot-home/s-4/tmp/worker.tmp", 8 * 24 * 3600);

    let store = f.store();
    let mut row = OwnerRow::live(
        "s-4",
        OwnerKind::Package,
        Some(f.at("repo").display().to_string()),
        now_ms(),
    );
    row.state = OwnerState::Closed;
    store.put_owner(&row).unwrap();
    store
        .put_holding(
            &HoldingRow::new(
                "s-4",
                REMOTE_HOME,
                HoldingClass::Cache,
                home.display().to_string(),
                "owner.json there names the owner",
                now_ms(),
            )
            .on_host(Some("lubuntu2".into())),
        )
        .unwrap();
    // The home box's copy of the work is a repository the bundle can be fetched into.
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let mut row = row.clone();
    row.repo = Some(repo.display().to_string());
    store.put_owner(&row).unwrap();

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(
        !home.join("tmp").exists(),
        "the stale owner's scratch, eight days past its keep, is gone from that host too"
    );
    assert!(
        !home.join("target").exists() && !home.join("build").exists(),
        "and so is the build output its lease stopped needing: the 549G xmg lost"
    );
    assert!(
        home.join(OWNER_JSON).exists(),
        "the stamp stays, so whatever is left is still attributable"
    );
    assert!(
        work.exists(),
        "its tree stays: it is not on the branch a placement would have called home, so \
         nothing here proves the bundle is every commit in it"
    );
    assert!(
        report.kept.join("\n").contains("is not only on"),
        "and the pass says why it stayed: {:#?}",
        report.kept
    );
    let bundle = root.join(".letibot-archive/s-4.bundle");
    assert!(!bundle.exists(), "the bundle came home and was removed");
    let heads = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/letibot/archive/s-4",
        ],
    );
    assert!(
        heads.contains(&tip),
        "the unfetched commit is in the archive namespace: {heads}"
    );
    assert!(
        report.acts.iter().any(|a| a.kind == "bundle"),
        "{:#?}",
        report.acts
    );
    let row = store
        .holdings_of("s-4")
        .unwrap()
        .into_iter()
        .find(|r| r.host.as_deref() == Some("lubuntu2"))
        .expect("its row");
    assert_eq!(row.state, HoldingState::Gone, "the host's pass touched it");
}

/// The store's record of the one bundle on a host.
fn bundle_row(store: &Store, id: &str) -> HoldingRow {
    store
        .holdings_of(id)
        .expect("a read")
        .into_iter()
        .find(|r| r.kind == REMOTE_BUNDLE)
        .unwrap_or_else(|| panic!("no bundle row for {id}"))
}

/// The mtime a file carries, in the whole seconds the host's own `stat` reports.
fn mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Put a file's mtime into the past, so "was it written again?" is a question with an answer.
fn age(path: &Path, secs: u64) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    let f = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("the file to age");
    f.set_modified(when).expect("its mtime");
}

/// Age a scratch the way a host's sweep reads it: `find -newermt` looks at the scratch directory's
/// own mtime as well as what is inside it, so a fixture that wants one past `[gc] scratch_keep`
/// ages the file and the directory holding it. `rel` is the file inside the scratch.
fn age_scratch(f: &Fixture, rel: &str, secs: u64) {
    let path = f.0.join(rel);
    age(&path, secs);
    let dir = path
        .parent()
        .expect("a scratch file sits inside its scratch directory");
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    let d = std::fs::File::options()
        .read(true)
        .open(dir)
        .expect("the scratch directory to age");
    d.set_modified(when).expect("its mtime");
}

/// A stale owner on a host, with the checkout its bundle is made of, a placement home carrying its
/// stamp, and this box's own row for it. `repo` is what the home box would fetch into: a commit
/// here when the repository is real, and a plain directory when it is not.
fn stale_owner_on_host(
    f: &Fixture,
    store: &Store,
    id: &str,
    homes: &[&str],
    repo: &Path,
) -> PathBuf {
    let work = f.at(&format!("host/repo/{id}"));
    git(&work, &["init", "-q", "-b", "main"]);
    f.file(&format!("host/repo/{id}/a.txt"), 16);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "the work a bundle carries"]);
    for home in homes {
        let at = f.at(home);
        let stamp = remote::RemoteOwner {
            owner: id.into(),
            box_id: "lab2x1".into(),
            kind: "package".into(),
            created_ms: now_ms() - 7_200_000,
            lease_ms: now_ms() - 7_200_000,
            idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
            work: Some(work.display().to_string()),
            ledger: None,
        };
        std::fs::write(at.join(OWNER_JSON), stamp.line()).unwrap();
    }
    let mut row = OwnerRow::live(
        id,
        OwnerKind::Package,
        Some(repo.display().to_string()),
        now_ms(),
    );
    row.state = OwnerState::Closed;
    store.put_owner(&row).unwrap();
    store
        .put_holding(
            &HoldingRow::new(
                id,
                REMOTE_HOME,
                HoldingClass::Cache,
                f.at(homes[0]).display().to_string(),
                "owner.json there names the owner",
                now_ms(),
            )
            .on_host(Some("lubuntu2".into())),
        )
        .unwrap();
    work
}

/// **Done when** one pass collects one bundle ONCE however many owner homes name it, and the copy
/// it fetches through waits on this box's gc root rather than the root disk's `/tmp`.
#[test]
fn a_pass_collects_one_bundle_once_however_many_homes_name_it() {
    let f = Fixture::new("bundle-once");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let root = f.at("host");
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    f.file("repo/a.txt", 16);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let store = f.store();
    // Two placements of ONE owner: the host's pass reaps each home and each names the same bundle.
    stale_owner_on_host(
        &f,
        &store,
        "s-30",
        &["host/.letibot-home/a", "host/.letibot-home/b"],
        &repo,
    );

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert_eq!(hands.reads(), 1, "one bundle was read: {:#?}", report.acts);
    assert_eq!(
        report
            .acts
            .iter()
            .filter(|a| a.kind == REMOTE_BUNDLE)
            .count(),
        1,
        "{:#?}",
        report.acts
    );
    assert!(
        places.gc_root.join("bundles").is_dir(),
        "the copy waited on the gc root, not in the root disk's /tmp"
    );
    assert!(
        !root.join(".letibot-archive/s-30.bundle").exists(),
        "and the bundle came home"
    );
    let heads = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/letibot/archive/s-30",
        ],
    );
    assert!(
        heads.contains("refs/letibot/archive/s-30/remote/heads/main"),
        "{heads}"
    );
}

/// **Done when** a bundle whose fetch cannot work is recorded on its holding row, said ONCE, and
/// not read again until the wait is over. Measured: the owner's `repo` here is a plain directory
/// (a fuzzing tree, not a checkout), so every pass read 116 MB to fail the same way, for ever.
#[test]
fn a_bundle_whose_fetch_fails_is_recorded_said_once_and_waited_for() {
    let f = Fixture::new("bundle-backoff");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    f.at("host");
    // This box's copy of the work is a directory that is not a repository: nothing to fetch into.
    let repo = f.at("repo");
    let store = f.store();
    stale_owner_on_host(&f, &store, "s-31", &["host/.letibot-home/a"], &repo);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let now = now_ms();
    let report = pass(&store, &places, &hands, now, None).expect("a pass");

    assert_eq!(
        hands.reads(),
        0,
        "no bytes are read to learn what this box already knows"
    );
    let row = bundle_row(&store, "s-31");
    assert_eq!(row.state, HoldingState::Held, "{row:#?}");
    assert_eq!(row.attempts, 1, "{row:#?}");
    let why = row.why.clone().unwrap_or_default();
    assert!(why.contains("not a git repository"), "{why}");
    assert_eq!(
        report
            .acts
            .iter()
            .filter(|a| a.kind == REMOTE_BUNDLE)
            .count(),
        1,
        "said once: {:#?}",
        report.acts
    );

    // A minute later: not due, so nothing is asked and nothing is said again.
    let again = pass(&store, &places, &hands, now + 60_000, None).expect("a pass");
    assert!(
        again.acts.iter().all(|a| a.kind != REMOTE_BUNDLE),
        "{:#?}",
        again.acts
    );
    assert_eq!(
        bundle_row(&store, "s-31").attempts,
        1,
        "an attempt that was not made is not counted"
    );

    // Past the wait it is tried again - and the same reason is still not news.
    let later = now + super::remote::bundle_retry_ms(1) + 1;
    let third = pass(&store, &places, &hands, later, None).expect("a pass");
    assert!(
        third.acts.iter().all(|a| a.kind != REMOTE_BUNDLE),
        "{:#?}",
        third.acts
    );
    assert_eq!(bundle_row(&store, "s-31").attempts, 2);
    assert_eq!(hands.reads(), 0, "and still nothing was read");
}

/// **Done when** a bundle this box already fetched is not read a second time: its row's `stamp` is
/// the file the host still holds, so the pass retires it instead of pulling it home again.
#[test]
fn a_bundle_already_home_is_retired_not_read_again() {
    let f = Fixture::new("bundle-already-home");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    f.at("host");
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    f.file("repo/a.txt", 16);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let store = f.store();
    let work = stale_owner_on_host(&f, &store, "s-32", &["host/.letibot-home/a"], &repo);

    // The bundle the host's own pass would have left, two hours old: a rewrite cannot hide in the
    // same second, and the row says this exact file is the one that came home.
    let archive = f.at("host/.letibot-archive");
    let bundle = archive.join("s-32.bundle");
    git(
        &work,
        &["bundle", "create", &bundle.display().to_string(), "--all"],
    );
    age(&bundle, 7_200);
    let size = std::fs::metadata(&bundle).expect("the bundle").len();
    let stamp = format!("{size}:{}", mtime_secs(&bundle));
    store
        .put_holding(&HoldingRow {
            owner_id: "s-32".into(),
            kind: REMOTE_BUNDLE.into(),
            host: Some("lubuntu2".into()),
            handle: bundle.display().to_string(),
            class: HoldingClass::Work,
            state: HoldingState::Gone,
            stamp,
            bytes: Some(size),
            archive: Some("refs/letibot/archive/s-32/remote".into()),
            why: Some("fetched on an earlier pass".into()),
            created_ms: now_ms() - 7_200_000,
            checked_ms: Some(now_ms() - 7_200_000),
            attempts: 0,
        })
        .unwrap();

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert_eq!(hands.reads(), 0, "the file was not read again");
    assert!(
        !bundle.exists(),
        "and it was retired off the host: {:#?}",
        report.kept
    );
}

/// **Done when** the copy a bundle is fetched through is written where the caller put it: the
/// production pass names the box's gc root, and a file in that place stops it there rather than
/// quietly landing the bytes somewhere else.
#[test]
fn a_bundle_is_fetched_through_the_scratch_it_is_given() {
    let f = Fixture::new("bundle-scratch");
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    f.file("repo/a.txt", 16);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let scratch = f.0.join("not-a-dir");
    std::fs::write(&scratch, "x").unwrap();
    let bundle = remote::Bundle {
        owner: "s-33".into(),
        bundle: "/h/.letibot-archive/s-33.bundle".into(),
        size: 10,
        mtime: 20,
    };
    let hands = Says(b"not a bundle".to_vec());

    let err = remote::collect_bundle(&hands, "lubuntu2", &repo, &scratch, &bundle)
        .expect_err("a file cannot be a directory to write in");
    assert!(
        err.contains(&scratch.display().to_string()),
        "the copy was to be written here: {err}"
    );
}

/// Hands that answer with one body and reach nothing: a file read is all this test needs.
struct Says(Vec<u8>);

impl Hands for Says {
    fn firecode(&self, _: &[String]) -> Result<String, String> {
        Err("no firecode".into())
    }
    fn lock_held(&self, _: &Path) -> Result<bool, String> {
        Ok(false)
    }
    fn host_command(&self, _: &str, _: &str) -> Result<String, String> {
        Ok(String::new())
    }
    fn host_read(&self, _: &str, _: &str) -> Result<Vec<u8>, String> {
        Ok(self.0.clone())
    }
}

/// **Done when** the host's own pass writes no bundle it already has, and nothing at all once this
/// box has said that tree's heads are in the archive - the 59 bundles of one old tree that were
/// rewritten every pass on xmg.
#[test]
fn a_host_does_not_bundle_a_tree_twice() {
    let f = Fixture::new("bundle-reuse");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let root = f.at("host");
    let repo = f.at("repo");
    let store = f.store();
    let work = stale_owner_on_host(&f, &store, "s-34", &["host/.letibot-home/a"], &repo);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let now = now_ms();
    let first = pass(&store, &places, &hands, now, None).expect("a pass");
    let bundle = root.join(".letibot-archive/s-34.bundle");
    assert!(
        bundle.exists(),
        "the host wrote a bundle: {:#?}",
        first.kept
    );
    // Two hours old: a rewrite would be a new mtime, and the file would be a different file.
    age(&bundle, 7_200);
    let size = std::fs::metadata(&bundle).expect("the bundle").len();
    let written = mtime_secs(&bundle);

    // A pass past the collection's wait: the host is asked again and only LOOKS.
    let later = now + super::remote::bundle_retry_ms(9) + 1;
    let second = pass(&store, &places, &hands, later, None).expect("a pass");
    assert!(
        second.kept.iter().any(|k| k.contains("is bundled at")),
        "the host still names the bundle it has: {:#?}",
        second.kept
    );
    assert_eq!(
        (
            std::fs::metadata(&bundle).expect("the bundle").len(),
            mtime_secs(&bundle)
        ),
        (size, written),
        "and it was not written again"
    );

    // Once this box says the tree's heads are home, the host has nothing left to write.
    let heads = git(
        &work,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads",
        ],
    );
    std::fs::write(root.join(".letibot-archive/s-34.bundle.home"), heads).unwrap();
    std::fs::remove_file(&bundle).unwrap();
    let third = pass(&store, &places, &hands, later + 60_000, None).expect("a pass");
    assert!(!bundle.exists(), "nothing was bundled: {:#?}", third.kept);
}

/// An owner whose lease ran out with no settle reaching the host: the host's own pass frees its
/// build output, writes a bundle of its work, and takes the checkout because the bundle is now
/// that work's copy. The store row says `live` throughout - nobody ever closed it.
#[test]
fn a_stale_lease_takes_a_clean_checkout_once_the_bundle_holds_it() {
    let f = Fixture::new("remote-stale-tree");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let root = f.at("host");
    let checkout = host_checkout(&f, "s-16");
    let home = remote::owner_root(&root, "s-16");
    std::fs::create_dir_all(&home).unwrap();
    let stamp = remote::RemoteOwner {
        owner: "s-16".into(),
        box_id: "lab2x1".into(),
        kind: "session".into(),
        created_ms: now_ms() - 7_200_000,
        lease_ms: now_ms() - 7_200_000,
        idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
        work: Some(checkout.display().to_string()),
        ledger: Some("host/.letibot-jobs/s-16".to_string()),
    };
    std::fs::write(home.join(OWNER_JSON), stamp.line()).unwrap();
    f.file("host/.letibot-home/s-16/target/debug/blob", 8192);

    // The home box's copy of the work, so the bundle has somewhere to come home to.
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    f.file("repo/a.txt", 16);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let store = f.store();
    store
        .put_owner(&OwnerRow::live(
            "s-16",
            OwnerKind::Session,
            Some(repo.display().to_string()),
            now_ms() - 7_200_000,
        ))
        .unwrap();
    store
        .put_holding(
            &HoldingRow::new(
                "s-16",
                REMOTE_HOME,
                HoldingClass::Cache,
                home.display().to_string(),
                "owner.json there names the owner",
                now_ms(),
            )
            .on_host(Some("lubuntu2".into())),
        )
        .unwrap();

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(
        !checkout.exists(),
        "the bundle held every commit in it, so the tree went: {:#?}",
        report.kept
    );
    assert!(!home.join("target").exists(), "{:#?}", report.acts);
    assert!(home.join(OWNER_JSON).exists(), "the stamp stays");
    assert!(
        report
            .acts
            .iter()
            .any(|a| a.kind == "checkout" && a.bytes > 0),
        "the pass says what the tree was worth: {:#?}",
        report.acts
    );
    assert!(
        !root.join(".letibot-archive/s-16.bundle").exists(),
        "and its bundle came home"
    );
}

/// **Done when** a session a daemon on this box still serves is left alone by the host's own pass,
/// however stale its lease reads. A lease is renewed while a job of the session is open
/// (`supervise::tick` takes its sessions from the open process records), so a live session that runs
/// its builds in the foreground lets its stamp age past `idle_ttl + 1 h` with its working copy
/// sitting there. The owner row's own daemon answers whether the session is live, keyed on the
/// session id, and a live one is nobody's to sweep, bundle or remove.
#[test]
fn a_session_a_live_daemon_holds_is_never_reaped_however_stale_its_lease() {
    let f = Fixture::new("remote-live-session");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let store = f.store();
    let root = f.at("host");
    let repo = f.at("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    f.file("repo/a.txt", 16);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);

    // Two placements of one worktree on one host, both with a lease two hours past its TTL: one
    // session's daemon is running, the other's is not.
    let live = "s-1797891217776340598";
    let gone = "s-1797894995784953624";
    let stale = now_ms() - 7_200_000;
    for (id, daemon) in [
        (live, Some(std::process::id())),
        // A pid no process is at: this owner's daemon is gone, and the lease keeps judging.
        (gone, Some(u32::MAX)),
    ] {
        let checkout = host_checkout(&f, id);
        let home = remote::owner_root(&root, id);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(OWNER_JSON),
            remote::RemoteOwner {
                owner: id.into(),
                box_id: "lab2x1".into(),
                kind: "session".into(),
                created_ms: stale,
                lease_ms: stale,
                idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
                work: Some(checkout.display().to_string()),
                ledger: Some(format!("host/.letibot-jobs/{id}")),
            }
            .line(),
        )
        .unwrap();
        f.file(&format!("host/.letibot-home/{id}/target/debug/blob"), 8192);
        // Past the floor an orphan pass waits, so the only thing that may keep this tree is the
        // session being live here. The tree is clean at its commit, as the report's was: what a
        // pass takes then is the whole checkout, not only its build output.
        backdate(&checkout);
        store
            .put_holding(
                &HoldingRow::new(
                    id,
                    REMOTE_HOME,
                    HoldingClass::Cache,
                    home.display().to_string(),
                    "owner.json there names the owner",
                    now_ms(),
                )
                .on_host(Some("lubuntu2".into())),
            )
            .unwrap();
        let mut owner = OwnerRow::live(
            id,
            OwnerKind::Session,
            Some(repo.display().to_string()),
            stale,
        );
        owner.daemon_pid = daemon;
        owner.daemon_start = daemon.and_then(|p| crate::exec::procs::read(p).map(|p| p.start));
        store.put_owner(&owner).unwrap();
    }

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    let live_tree = host_checkout_path(&f, live);
    let live_home = remote::owner_root(&root, live);
    assert!(
        live_tree.exists(),
        "a live session's working copy was removed: {:#?}",
        report.acts
    );
    assert!(
        live_tree.join("a.txt").is_file(),
        "and its tracked sources: {}",
        live_tree.display()
    );
    assert!(
        live_home.join("target").exists(),
        "and its home's: {:#?}",
        report.acts
    );
    let live_short = crate::remote::short_branch_id(live);
    assert!(
        !report.acts.iter().any(|a| a.owner == live
            || a.owner == live_short
            || a.handle.contains(live_short.as_str())),
        "nothing of a live session is an act of this pass: {:#?}",
        report.acts
    );
    assert!(
        !root
            .join(".letibot-archive")
            .join(format!("{live}.bundle"))
            .exists(),
        "a live session's work is not bundled away behind it"
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains(live) && kept.contains("live"),
        "the pass says why it kept it: {kept}"
    );

    // The same pass still does its job for the owner whose daemon is gone.
    assert!(
        !host_checkout_path(&f, gone).exists(),
        "the gone owner's tree should have gone with its bundle: {kept}"
    );
    assert!(
        !remote::owner_root(&root, gone).join("target").exists(),
        "and its build output"
    );
    assert!(
        !root
            .join(".letibot-archive")
            .join(format!("{gone}.bundle"))
            .exists(),
        "and its bundle came home"
    );
}

/// **Done when** a pass with the remote unreachable marks its holdings `lost`, removes nothing local
/// that belongs to it, and succeeds on the next pass.
#[test]
fn an_unreachable_host_is_lost_and_the_next_pass_succeeds() {
    let f = Fixture::new("lost");
    let mut places = f.places();
    places.box_id = "lab2x1".into();
    let root = f.at("host");
    let home = remote::owner_root(&root, "s-5");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(OWNER_JSON),
        remote::RemoteOwner {
            owner: "s-5".into(),
            box_id: "lab2x1".into(),
            kind: "package".into(),
            created_ms: 1,
            lease_ms: 1,
            idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
            work: None,
            ledger: None,
        }
        .line(),
    )
    .unwrap();

    let store = f.store();
    let mut owner = OwnerRow::live(
        "s-5",
        OwnerKind::Package,
        Some(f.at("repo").display().to_string()),
        now_ms(),
    );
    owner.state = OwnerState::Closed;
    store.put_owner(&owner).unwrap();
    let row = HoldingRow::new(
        "s-5",
        REMOTE_HOME,
        HoldingClass::Cache,
        home.display().to_string(),
        "owner.json there names the owner",
        now_ms(),
    )
    .on_host(Some("lubuntu2".into()));
    store.put_holding(&row).unwrap();

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    *hands.unreachable.lock().unwrap() = Some("ssh: no route to host".into());
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    assert_eq!(report.lost.len(), 1, "{:#?}", report.lost);
    assert!(report.lost[0].2.contains("no route"), "{:#?}", report.lost);
    assert!(
        home.exists(),
        "nothing local was removed for an unreachable host"
    );
    let back = store
        .holdings_of("s-5")
        .unwrap()
        .into_iter()
        .find(|r| r.host.as_deref() == Some("lubuntu2"))
        .unwrap();
    assert_eq!(back.state, HoldingState::Lost);
    assert_eq!(back.attempts, 1);

    // The host answers on the next pass, and the pass succeeds.
    *hands.unreachable.lock().unwrap() = None;
    let report = pass(&store, &places, &hands, now_ms(), None).expect("the next pass");
    assert!(report.lost.is_empty(), "{:#?}", report.lost);
    let back = store
        .holdings_of("s-5")
        .unwrap()
        .into_iter()
        .find(|r| r.host.as_deref() == Some("lubuntu2"))
        .unwrap();
    assert_ne!(back.state, HoldingState::Lost);
}

/// A session's `/tmp` and its spill directory are under its owner root, on disk - never the
/// runtime directory, which is RAM.
#[test]
fn a_sessions_tmp_is_not_under_the_runtime_directory() {
    let f = Fixture::new("tmpdir");
    let runtime = f.at("run-user");
    // The value is a trap for a `session_dirs` that reads the runtime directory, held under the
    // one env lock for the test's run and put back when the guard drops.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_RUNTIME_DIR", &runtime);
    let places = f.places();
    let (spill, session) = session_dirs(&places, "s-6").expect("the session's temp directories");
    for p in [&spill, &session] {
        assert!(
            !p.starts_with(&runtime),
            "{} is on the runtime tmpfs",
            p.display()
        );
        assert!(
            p.starts_with(places.owner_root("s-6")),
            "{} is not under the owner root",
            p.display()
        );
    }
    assert!(spill.is_dir() && session.is_dir());
}

/// A gc root reached through a link is answered in the canonical spelling. `box_id` reads
/// `/etc/hostname`, which on a renamed box is the OLD name and is kept only as a link to the new
/// one, so a session handed the alias is handed a directory that exists only through that link.
#[test]
fn a_session_is_handed_the_canonical_spelling_of_its_scratch() {
    let f = Fixture::new("scratch-canonical");
    let real = f.at("gc");
    let alias = f.0.join("gc-through-a-link");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut places = f.places();
    places.gc_root = alias;
    let (spill, session) = session_dirs(&places, "s-8").expect("the session's temp directories");
    let real = std::fs::canonicalize(&real).unwrap();
    for p in [&spill, &session] {
        assert!(
            p.starts_with(&real),
            "{} is still spelled through the link",
            p.display()
        );
    }
    assert!(spill.is_dir() && session.is_dir());
}

/// The same for the two directories a build writes in: `CARGO_TARGET_DIR` and the build's `TMPDIR`
/// are printed on a card and read by an operator, and the alias spelling is the one a retired link
/// takes with it.
#[test]
fn a_build_is_handed_the_canonical_spelling_of_its_directories() {
    let f = Fixture::new("build-canonical");
    let real = f.at("gc");
    let alias = f.0.join("gc-through-a-link");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut places = f.places();
    places.gc_root = alias;
    let (target, tmp) = places.build_dirs("s-9");
    let real = std::fs::canonicalize(&real).unwrap();
    for p in [&target, &tmp] {
        assert!(
            p.starts_with(&real),
            "{} is still through the link",
            p.display()
        );
    }
    assert!(target.is_dir() && tmp.is_dir());
}

/// The home box's lease renewal, over a fixture host: the stamp's lease moves, and a second renewal
/// inside the same minute costs nothing - a supervisor ticks every second.
#[test]
fn a_lease_is_renewed_on_the_host_and_only_once_a_minute() {
    let f = Fixture::new("renew");
    let root = f.at("host");
    let home = remote::owner_root(&root, "s-7");
    std::fs::create_dir_all(&home).unwrap();
    let stamp = remote::RemoteOwner {
        owner: "s-7".into(),
        box_id: "lab2x1".into(),
        kind: "package".into(),
        created_ms: 1,
        lease_ms: 1,
        idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
        work: None,
        ledger: None,
    };
    std::fs::write(home.join(OWNER_JSON), stamp.line()).unwrap();

    let mut roots = std::collections::BTreeMap::new();
    roots.insert("lubuntu2".to_string(), root.display().to_string());
    let renewer = LeaseRenewer::with_roots(
        std::sync::Arc::new(StubHands::new(|_| Err("no firecode".into()))),
        roots,
    );
    let sessions = vec!["s-7".to_string()];
    assert!(renewer.renew("lubuntu2", &sessions, 50_000).is_empty());
    let back = remote::parse_stamps(&std::fs::read_to_string(home.join(OWNER_JSON)).unwrap());
    assert_eq!(back[0].lease_ms, 50_000, "the lease moved");
    assert_eq!(back[0].created_ms, 1, "and nothing else did");

    // Inside the minute: no call, so the stamp stays where it was.
    assert!(renewer.renew("lubuntu2", &sessions, 50_100).is_empty());
    let back = remote::parse_stamps(&std::fs::read_to_string(home.join(OWNER_JSON)).unwrap());
    assert_eq!(back[0].lease_ms, 50_000);
    // A minute later it is due again.
    assert!(
        renewer
            .renew("lubuntu2", &sessions, 50_000 + RENEW_MS)
            .is_empty()
    );
    let back = remote::parse_stamps(&std::fs::read_to_string(home.join(OWNER_JSON)).unwrap());
    assert_eq!(back[0].lease_ms, 50_000 + RENEW_MS);
}

/// A closed owner's run, its booted copy and a rescue bundle beside it, with `copy_out` saying
/// `state` - the shape firecode leaves while `down` is still copying the project out.
fn copy_out_fixture(f: &Fixture, id: &str, run: &str, state: &str) -> (PathBuf, PathBuf, PathBuf) {
    f.file(&format!("runs/{run}/project"), 16);
    std::fs::write(f.0.join(format!("runs/{run}/owner")), id).unwrap();
    std::fs::write(
        f.0.join(format!("runs/{run}/copy_out")),
        format!("{state}\n"),
    )
    .unwrap();
    f.file(&format!("cache/{id}/src/lib.rs"), 64);
    let bundle = f.file(&format!("cache/{id}.rescue.bundle"), 128);
    (
        f.0.join("runs").join(run),
        f.0.join("cache").join(id),
        bundle,
    )
}

/// A sweep one second after close must not retire the run and remove the copy while firecode is
/// still copying it out: a `pending` copy-out keeps all of it.
#[test]
fn a_pending_copy_out_keeps_the_run_and_the_copy() {
    let f = Fixture::new("copyout-pending");
    let places = f.places();
    let run = "firecode-20261113-083420-2574138";
    let (dir, copy, bundle) = copy_out_fixture(&f, "s-7", run, "pending");
    let dest = f.at("cache/s-7-20261113-083420");
    let store = f.store();
    let owner = f.owner(&places, "s-7", OwnerState::Closed);
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no `gc --run` here".into())));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-7")).expect("a pass");
    assert!(dir.is_dir(), "the run dir stays: {:#?}", report.acts);
    assert!(copy.is_dir(), "the copy stays: {:#?}", report.acts);
    assert!(dest.is_dir(), "the copy-out destination stays");
    assert!(bundle.is_file(), "the rescue bundle stays");
    assert!(
        report
            .kept
            .iter()
            .any(|k| k.contains("kept: copy-out still running")),
        "{:#?}",
        report.kept
    );
    assert!(
        !report
            .acts
            .iter()
            .any(|a| a.kind == "copy" || a.kind == "vm"),
        "{:#?}",
        report.acts
    );
}

/// The same with the launcher alive and the deadline long past: a live process is still copying.
#[test]
fn a_live_launcher_keeps_the_copy_past_the_deadline() {
    let f = Fixture::new("copyout-live");
    let places = f.places();
    let run = "firecode-20261113-083420-77";
    let (dir, copy, _) = copy_out_fixture(&f, "s-8", run, "pending");
    std::fs::write(f.0.join(format!("runs/{run}/launcher")), "4242\n").unwrap();
    let stat = f.file("proc/4242/stat", 0);
    std::fs::write(stat, "4242 (firecode) S 1 1 1").unwrap();
    let store = f.store();
    let owner = OwnerRow {
        closed_ms: Some(now_ms() - 2 * COPY_OUT_DEADLINE_MS),
        ..f.owner(&places, "s-8", OwnerState::Closed)
    };
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no `gc --run` here".into())));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-8")).expect("a pass");
    assert!(dir.is_dir() && copy.is_dir(), "{:#?}", report.acts);
    assert!(
        report.kept.iter().any(|k| k.contains("pid 4242 alive")),
        "{:#?}",
        report.kept
    );
}

/// A finished copy-out lets the run be retired and the copy go; the rescue bundle beside the copy
/// is not the disk half's to remove.
#[test]
fn a_done_copy_out_lets_the_run_and_the_copy_go() {
    let f = Fixture::new("copyout-done");
    let places = f.places();
    let run = "firecode-20261113-083420-78";
    let (dir, copy, bundle) =
        copy_out_fixture(&f, "s-9", run, "done /tmp/elsewhere/s-9-20261113-083420");
    let store = f.store();
    let owner = f.owner(&places, "s-9", OwnerState::Closed);
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no `gc --run` here".into())));
    let report = pass(&store, &places, &hands, now_ms(), Some("s-9")).expect("a pass");
    assert!(!dir.exists(), "the run is retired: {:#?}", report.kept);
    assert!(!copy.exists(), "the copy is gone: {:#?}", report.kept);
    assert!(bundle.is_file(), "the rescue bundle stays");
}

/// `pending` past the deadline with nothing alive is a failed copy-out: the copy stays, both rows
/// are `stuck`, and the journal says so once.
#[test]
fn a_pending_copy_out_past_its_deadline_is_stuck_and_keeps_the_copy() {
    let f = Fixture::new("copyout-stuck");
    let places = f.places();
    let run = "firecode-20261113-083420-79";
    let (dir, copy, bundle) = copy_out_fixture(&f, "s-10", run, "pending");
    let store = f.store();
    let owner = OwnerRow {
        closed_ms: Some(now_ms() - COPY_OUT_DEADLINE_MS - 1000),
        ..f.owner(&places, "s-10", OwnerState::Closed)
    };
    store.put_owner(&owner).unwrap();
    refresh(&store, &owner, &places).expect("discovered");
    let hands = Arc::new(StubHands::new(|_| Err("no `gc --run` here".into())));
    for _ in 0..2 {
        let report = pass(&store, &places, &hands, now_ms(), Some("s-10")).expect("a pass");
        assert!(
            dir.is_dir() && copy.is_dir() && bundle.is_file(),
            "{:#?}",
            report.acts
        );
        assert!(
            report
                .kept
                .iter()
                .any(|k| k.contains("copy-out did not finish")),
            "{:#?}",
            report.kept
        );
    }
    for kind in ["copy", "vm"] {
        let row = holding(&store, "s-10", kind).expect("a row");
        assert_eq!(row.state, HoldingState::Stuck, "{kind}: {row:?}");
    }
    let stuck = store
        .reap_events_of("s-10")
        .unwrap()
        .into_iter()
        .filter(|e| e.act == "stuck")
        .count();
    assert_eq!(stuck, 2, "one `stuck` per holding, not one per pass");
}

/// Every holding of one owner in the store, for a test that wants to look at one.
#[allow(dead_code)]
fn holding(store: &Store, owner: &str, kind: &str) -> Option<HoldingRow> {
    store
        .holdings_of(owner)
        .ok()?
        .into_iter()
        .find(|r| r.kind == kind)
}

/// A placed session's home (with a read-only Go module cache and a build's output in it), its
/// ledger, and a fanout call's work dir and ledger, all recorded on one host, under one owner in
/// `state`. The checkout is a `git` tree on the branch a placement names it by, so a pass can tell
/// whether its work is elsewhere.
fn remote_fixture(f: &Fixture, store: &Store, id: &str, state: OwnerState) -> Vec<PathBuf> {
    let root = f.at("host");
    let home = remote::owner_root(&root, id);
    std::fs::create_dir_all(&home).unwrap();
    let checkout = host_checkout(f, id);
    let stamp = remote::RemoteOwner {
        owner: id.into(),
        box_id: "lab2x1".into(),
        kind: "session".into(),
        created_ms: now_ms(),
        lease_ms: now_ms(),
        idle_ttl_ms: Some(super::PACKAGE_IDLE_TTL_MS),
        work: Some(checkout.display().to_string()),
        ledger: Some(format!("host/.letibot-jobs/{id}")),
    };
    std::fs::write(home.join(OWNER_JSON), stamp.line()).unwrap();
    let module = f.file(
        &format!("host/.letibot-home/{id}/go/pkg/mod/x@v1/x.go"),
        2048,
    );
    // What a build leaves in a session's own `$HOME`, and what filled xmg's disk: `target` (also
    // the `stable_paths` build dir), the operator's `target-<package>`, `build` and `tmp`.
    f.file(&format!("host/.letibot-home/{id}/target/debug/blob"), 8192);
    f.file(
        &format!("host/.letibot-home/{id}/target-pkg/debug/blob"),
        4096,
    );
    f.file(&format!("host/.letibot-home/{id}/build/rano.tgz"), 2048);
    f.file(&format!("host/.letibot-home/{id}/tmp/worker.tmp"), 1024);
    // The scratch is kept `[gc] scratch_keep` after the last write inside it. These fixtures are
    // about the build output, so theirs has stood eight days; a fresh one is its own test.
    age_scratch(
        f,
        &format!("host/.letibot-home/{id}/tmp/worker.tmp"),
        8 * 24 * 3600,
    );
    let ledger = f.at(&format!("host/.letibot-jobs/{id}"));
    let fanout = f.at(&format!("host/fanout-call_{id}"));
    f.file(&format!("host/fanout-call_{id}/out.log"), 4096);
    let fanout_ledger = f.at(&format!("host/.letibot-jobs/fanout-call_{id}"));
    use std::os::unix::fs::PermissionsExt;
    let ro = |p: &Path, mode| std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
    ro(&module, 0o444).unwrap();
    for d in module.ancestors().skip(1).take(4) {
        ro(d, 0o555).unwrap();
    }

    let mut owner = f.owner(&f.places(), id, state);
    owner.lease_ms = now_ms();
    store.put_owner(&owner).unwrap();
    let paths = vec![home, ledger, fanout, fanout_ledger];
    for (kind, p) in [REMOTE_HOME, REMOTE_JOBS, REMOTE_FANOUT, REMOTE_JOBS]
        .iter()
        .zip(&paths)
    {
        store
            .put_holding(
                &HoldingRow::new(
                    id,
                    *kind,
                    HoldingClass::Cache,
                    p.display().to_string(),
                    "recorded when it was made",
                    now_ms(),
                )
                .on_host(Some("lubuntu2".into())),
            )
            .unwrap();
    }
    paths
}

/// The host's checkout for one owner, made the way `place` makes it: a bare mirror holding the
/// session's branch, and a `git worktree` of that mirror on `remote/<short>` at
/// `<root>/<repo>/<short>`. A pass then reads it, and prunes the mirror, as it reads a real one.
fn host_checkout(f: &Fixture, id: &str) -> PathBuf {
    let short = crate::remote::short_branch_id(id);
    let branch = format!("remote/{short}");
    let mirror = host_mirror(f);
    if !mirror.join("HEAD").exists() {
        let seed = f.at("host/seed");
        git(&seed, &["init", "-q", "-b", "main"]);
        f.file("host/seed/a.txt", 16);
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-q", "-m", "a session's work"]);
        git(
            &f.at("host"),
            &[
                "clone",
                "-q",
                "--bare",
                &seed.display().to_string(),
                &mirror.display().to_string(),
            ],
        );
    }
    let at = host_checkout_path(f, id);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    git(
        &mirror,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &at.display().to_string(),
            "main",
        ],
    );
    at
}

/// The mirror that checkout is a worktree of: the one a real placement shares.
fn host_mirror(f: &Fixture) -> PathBuf {
    f.0.join("host/repo.git")
}

/// Where that checkout sits, without making it.
fn host_checkout_path(f: &Fixture, id: &str) -> PathBuf {
    f.0.join("host/repo")
        .join(crate::remote::short_branch_id(id))
}

/// The same, in a second repository under the host's root. Two checkouts that share a directory
/// name cannot both sit under `host/repo`, and the shared name is the whole point.
fn host_checkout_of(f: &Fixture, dir: &str, id: &str) -> PathBuf {
    let short = crate::remote::short_branch_id(id);
    let mirror = f.0.join(format!("host/{dir}.git"));
    if !mirror.join("HEAD").exists() {
        // The seed is outside the host root: a checkout of its own in there would be a candidate.
        let seed = f.at(&format!("seeds/{dir}"));
        git(&seed, &["init", "-q", "-b", "main"]);
        f.file(&format!("seeds/{dir}/a.txt"), 16);
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-q", "-m", "a session's work"]);
        git(
            &f.at("host"),
            &[
                "clone",
                "-q",
                "--bare",
                &seed.display().to_string(),
                &mirror.display().to_string(),
            ],
        );
    }
    let at = f.0.join("host").join(dir).join(&short);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    git(
        &mirror,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("remote/{short}"),
            &at.display().to_string(),
            "main",
        ],
    );
    // What `place` excludes so a build directory is not `git status` work: a tree with an
    // untracked `target` in it is a dirty tree, and a dirty tree is never taken. `--git-path` is
    // the shared one, which is where git reads excludes from for a linked worktree.
    let excl = git(&at, &["rev-parse", "--git-path", "info/exclude"]);
    let mut excl = PathBuf::from(excl.trim());
    if !excl.is_absolute() {
        excl = at.join(excl);
    }
    std::fs::create_dir_all(excl.parent().unwrap()).unwrap();
    std::fs::write(&excl, "target/\n.letibot-remote/\n").unwrap();
    at
}

/// The file a placement leaves in the checkout's own git state: the full id of the session it was
/// made for, which is what tells two trees named by the same eight characters apart.
fn stamp_host_checkout(tree: &Path, owner: &str) {
    let admin = git(tree, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(
        Path::new(admin.trim()).join(worktree::OWNER_FILE),
        format!("{owner}\ttest-box\t{}\n", now_ms()),
    )
    .unwrap();
}

/// `remote/<host>/<short>` in the fixture's own repository: what says the branch is home.
fn branch_home_in(f: &Fixture, id: &str) {
    let repo = f.at("repo");
    if !repo.join(".git").exists() {
        git(&repo, &["init", "-q", "-b", "main"]);
        f.file("repo/a.txt", 16);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
    }
    let branch = crate::remote::back_branch_for("lubuntu2", id);
    git(&repo, &["branch", "-f", &branch]);
}

fn remote_rows(store: &Store, id: &str) -> Vec<HoldingRow> {
    store
        .holdings_of(id)
        .unwrap()
        .into_iter()
        .filter(|r| r.host.as_deref() == Some("lubuntu2"))
        .collect()
}

/// **Done when** a settled owner's build output on a host is gone after one pass, its `owner.json`
/// and a read-only module cache's siblings are still there, its ledger and fanout dirs are gone,
/// and its checkout went because its branch is home here.
#[test]
fn a_settled_owners_remote_build_output_is_freed_and_its_stamp_kept() {
    let f = Fixture::new("remote-settled");
    let places = f.places();
    let store = f.store();
    let paths = remote_fixture(&f, &store, "s-8", OwnerState::Settled);
    branch_home_in(&f, "s-8");
    let home = paths[0].clone();
    let checkout = host_checkout_path(&f, "s-8");
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    for at in ["target", "target-pkg", "build", "tmp"] {
        assert!(
            !home.join(at).exists(),
            "{} is still in the settled owner's home",
            home.join(at).display()
        );
    }
    assert!(
        home.join(OWNER_JSON).exists(),
        "the stamp stays: it is what keeps whatever is left attributable to an owner"
    );
    assert!(
        !checkout.exists(),
        "the checkout went with its branch home and its tree clean"
    );
    // And the mirror holds neither a worktree of a directory that is gone nor a branch a second
    // placement of the same session would collide with.
    let mirror = host_mirror(&f);
    let refs = git(&mirror, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        !refs.contains("remote/"),
        "the placement's branch went with the checkout: {refs}"
    );
    let worktrees = git(&mirror, &["worktree", "list"]);
    assert_eq!(worktrees.lines().count(), 1, "{worktrees}");
    for p in &paths[1..] {
        assert!(!p.exists(), "{} is still on the host", p.display());
    }
    let rows = remote_rows(&store, "s-8");
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter().all(|r| r.state == HoldingState::Gone),
        "{rows:#?}"
    );
    let freed: u64 = report
        .acts
        .iter()
        .filter(|a| a.owner == "s-8" && a.act == letibot_tokencore::store::ReapAct::Remove)
        .map(|a| a.bytes)
        .sum();
    assert!(freed >= 8192 + 4096 + 2048 + 1024, "{:#?}", report.acts);
    let kinds: Vec<&str> = report
        .acts
        .iter()
        .filter(|a| a.owner == "s-8")
        .map(|a| a.kind.as_str())
        .collect();
    for want in ["target", "build", "tmp", "checkout"] {
        assert!(kinds.contains(&want), "no `{want}` act: {kinds:?}");
    }
    assert!(
        remote::remote_holdings(&store, "lab2x1")
            .unwrap()
            .is_empty(),
        "nothing left to list"
    );
}

/// A removal aimed at a path the host does not have is not written up as a free: the row stays,
/// the journal says the host has nothing there, and the dir that really was there still frees.
#[test]
fn a_removal_of_a_path_that_was_never_there_is_not_recorded_as_a_free() {
    let f = Fixture::new("remote-absent");
    let places = f.places();
    let store = f.store();
    let paths = remote_fixture(&f, &store, "s-14", OwnerState::Settled);
    branch_home_in(&f, "s-14");
    // The row a stale root leaves: a fanout dir recorded under a root this host never had, beside
    // one it does have.
    let stale = f.0.join("host/old-root/fanout-s-14");
    let stale_at = stale.display().to_string();
    store
        .put_holding(
            &HoldingRow::new(
                "s-14",
                REMOTE_FANOUT,
                HoldingClass::Cache,
                &stale_at,
                "recorded when it was made",
                now_ms(),
            )
            .on_host(Some("lubuntu2".into())),
        )
        .unwrap();
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    // The dir the host does have still goes, row and all.
    assert!(
        !paths[2].exists(),
        "the fanout dir that was there is still on the host"
    );
    let row = store
        .holdings_of("s-14")
        .unwrap()
        .into_iter()
        .find(|r| r.handle == stale_at)
        .expect("the row under the stale root");
    assert_ne!(
        row.state,
        HoldingState::Gone,
        "a path that was never there dropped its row anyway: {row:?}"
    );
    assert!(
        row.why
            .as_deref()
            .unwrap_or_default()
            .contains("nothing was freed"),
        "the row says nothing of itself: {row:?}"
    );
    let said: Vec<String> = store
        .reap_events_of("s-14")
        .unwrap()
        .into_iter()
        .filter(|e| e.handle.as_deref() == Some(stale_at.as_str()))
        .map(|e| format!("{}: {}", e.act, e.said))
        .collect();
    assert!(
        said.iter().any(|l| l.contains("nothing was freed")),
        "nothing in the journal says the host had no such path: {said:?}"
    );
    assert!(
        !said.iter().any(|l| l.starts_with("remove")),
        "an absent path was journalled as a removal: {said:?}"
    );
    assert!(
        report.kept.join("\n").contains("nothing was freed"),
        "{:?}",
        report.kept
    );
}

/// A checkout with an uncommitted change is the only copy of that work, so it stays and the pass
/// says which file: a clean branch is not the same as a clean tree.
#[test]
fn a_checkout_with_uncommitted_work_stays_and_says_so() {
    let f = Fixture::new("remote-dirty");
    let places = f.places();
    let store = f.store();
    let paths = remote_fixture(&f, &store, "s-12", OwnerState::Settled);
    branch_home_in(&f, "s-12");
    let checkout = host_checkout_path(&f, "s-12");
    f.file(
        &format!(
            "host/repo/{}/notes.txt",
            crate::remote::short_branch_id("s-12")
        ),
        32,
    );
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(checkout.exists(), "the only copy of that work stays");
    let kept = report.kept.join("\n");
    assert!(
        kept.contains("holds uncommitted work") && kept.contains("notes.txt"),
        "{kept}"
    );
    // And the build output went anyway: it is not work.
    assert!(!paths[0].join("target").exists(), "{:#?}", report.acts);
}

/// A held owner, a closed one and one with a live process there keep every dir, and `holds` lists
/// them per host with the size the pass measured.
#[test]
fn held_live_and_unsettled_owners_keep_their_remote_dirs() {
    let f = Fixture::new("remote-kept");
    let places = f.places();
    let store = f.store();
    let held = remote_fixture(&f, &store, "s-9", OwnerState::Settled);
    let mut row = store.owner("s-9").unwrap().unwrap();
    row.held_until_ms = Some(0);
    store.put_owner(&row).unwrap();
    let closed = remote_fixture(&f, &store, "s-10", OwnerState::Closed);
    let live = remote_fixture(&f, &store, "s-11", OwnerState::Settled);
    // It reads a pipe this test holds open, so it lives until the pass is over however long that is.
    let mut child = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .env(crate::remote::SESSION_MARK, "s-11")
        .spawn()
        .expect("cat");

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    let _ = child.kill();
    let _ = child.wait();

    for p in held.iter().chain(&closed).chain(&live) {
        assert!(p.exists(), "{} was removed", p.display());
    }
    // Not only the directories: a live owner's build output is the whole point of leaving it alone.
    assert!(
        held[0].join("target").exists(),
        "a held owner's target stays"
    );
    assert!(
        closed[0].join("target").exists(),
        "a closed owner's target waits for the settle"
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains("s-9 on lubuntu2: its dirs stay, the operator holds it"),
        "{kept}"
    );
    assert!(
        kept.contains("s-10 on lubuntu2: its dirs stay, its owner is `closed`"),
        "{kept}"
    );
    assert!(
        kept.contains("s-11 on lubuntu2: a process of it still runs"),
        "{kept}"
    );

    let by_host = remote::remote_holdings(&store, "lab2x1").unwrap();
    let rows = &by_host["lubuntu2"];
    assert_eq!(rows.len(), 12, "{rows:#?}");
    let fanout = rows
        .iter()
        .find(|r| r.owner_id == "s-10" && r.kind == REMOTE_FANOUT)
        .expect("the fanout row");
    assert!(fanout.bytes.is_some_and(|b| b >= 4096), "{fanout:#?}");
    let lines = remote::remote_holdings_lines(&by_host);
    assert!(
        lines[0].starts_with("lubuntu2: 12 holding(s), "),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("s-10 fanout") && l.contains("fanout-call_s-10")),
        "{lines:#?}"
    );

    // The read-only cache would otherwise stop the fixture's own cleanup.
    let _ = std::process::Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(f.at("host"))
        .status();
}

/// Age a directory and the build names in it past the pass's own floor, so a test never waits the
/// hour and a half a real pass does: the gate is read on the host's clock, from `stat`.
fn backdate(p: &Path) {
    let secs = (std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();
    let mut at: Vec<PathBuf> = vec![p.to_path_buf()];
    for name in ["target", "build", "tmp", ".cache"] {
        at.push(p.join(name));
    }
    for one in at.iter().filter(|one| one.exists()) {
        let out = std::process::Command::new("touch")
            .args(["-d", &format!("@{secs}"), &one.display().to_string()])
            .output()
            .expect("touch");
        assert!(out.status.success(), "touch {}: {out:?}", one.display());
    }
}

/// A host this store has holdings on, whose one recorded owner is HELD: the pass reaches the host,
/// keeps everything that owner recorded, and the only dirs left for it to act on are the ones no
/// row and no home explains.
fn host_with_a_held_owner(f: &Fixture, store: &Store, id: &str) -> Vec<PathBuf> {
    let paths = remote_fixture(f, store, id, OwnerState::Settled);
    let mut row = store.owner(id).unwrap().expect("its owner row");
    row.held_until_ms = Some(0);
    store.put_owner(&row).unwrap();
    paths
}

/// **Done when** a checkout whose owner home is gone loses its build output in one pass and keeps
/// every file of its tree: what xmg held 650G of was these `target`s, and a source is not output.
/// The checkout itself stays - no row here proves its branch is home - and the pass says so.
#[test]
fn an_orphan_checkouts_build_output_goes_and_its_sources_stay() {
    let f = Fixture::new("orphan-checkout");
    let places = f.places();
    let store = f.store();
    host_with_a_held_owner(&f, &store, "s-20");
    // A placement whose home was removed - by an older build, or by hand - leaves the tree behind
    // and no stamp that explains it.
    let orphan = host_checkout(&f, "s-77");
    let short = crate::remote::short_branch_id("s-77");
    assert!(
        !remote::owner_root(Path::new(&f.at("host").display().to_string()), "s-77").exists(),
        "no home names this checkout"
    );
    f.file(&format!("host/repo/{short}/src/main.rs"), 512);
    f.file(&format!("host/repo/{short}/target/debug/blob"), 8192);
    backdate(&orphan);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(
        !orphan.join("target").exists(),
        "its build output is gone: {:#?}",
        report.acts
    );
    assert!(
        orphan.join("src/main.rs").exists(),
        "a file in the tree is not output"
    );
    assert!(
        orphan.join("a.txt").exists(),
        "nor is a tracked file, dirty or not"
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains("no owner row on this box names that checkout"),
        "the pass says why the tree stays: {kept}"
    );
    let act = report
        .acts
        .iter()
        .find(|a| a.owner == short)
        .unwrap_or_else(|| panic!("no act for {short}: {:#?}", report.acts));
    assert_eq!(act.kind, "target", "{act:#?}");
    assert!(act.bytes >= 8192, "{act:#?}");
    assert_eq!(act.host.as_deref(), Some("lubuntu2"));
    // Logged in the journal every other act goes through, with what it was worth.
    let events = store.reap_events_of(&short).expect("the journal");
    let event = events
        .iter()
        .find(|e| e.act == "remove")
        .unwrap_or_else(|| panic!("nothing journalled for {short}: {events:#?}"));
    assert!(
        event.said.contains("KiB")
            && event
                .handle
                .as_deref()
                .is_some_and(|h| h.ends_with("/target")),
        "{event:#?}"
    );
}

/// A host that answers both round trips with canned text: the listing, then what a removal said.
/// No shell, so this measures the folding of a host's pass rather than the script's own GNU
/// tools (`stat -c`, `touch -d`), which is what makes it runnable on a Mac as well as on the box.
struct Canned {
    root: PathBuf,
    said: String,
    scripts: Mutex<Vec<String>>,
}

impl Hands for Canned {
    fn firecode(&self, _args: &[String]) -> Result<String, String> {
        Err("no firecode".into())
    }
    fn lock_held(&self, _t: &Path) -> Result<bool, String> {
        Ok(false)
    }
    fn host_command(&self, _host: &str, script: &str) -> Result<String, String> {
        self.scripts.lock().unwrap().push(script.to_string());
        if script.contains("owner.json") {
            // The host root holds one unregistered checkout and no owner home of its own.
            Ok(format!(
                "D checkout {}/myrepo/mytree\n",
                self.root.display()
            ))
        } else {
            Ok(self.said.clone())
        }
    }
    fn host_read(&self, _host: &str, _path: &str) -> Result<Vec<u8>, String> {
        Err("no bundle here".into())
    }
}

/// The measured complaint: three trees made by hand under a host's placement root lost their
/// `build/` dirs and nothing said what took them. A reap now names every path it freed, with the
/// reason the tree was nobody's: the act's handle IS the path, so a reader can argue with it.
#[test]
fn a_hand_made_trees_build_output_is_reaped_by_name() {
    let f = Fixture::new("orphan-named");
    let dir = f.at("host");
    let tree = dir.join("myrepo/mytree");
    std::fs::create_dir_all(tree.join("build")).expect("the tree a person made");
    let root = dir.clone();
    let freed = format!("FREED 8 {}/build\n", tree.display());
    let hands = Arc::new(Canned {
        root,
        said: freed,
        scripts: Mutex::new(Vec::new()),
    });
    let owners = vec![f.owner(&f.places(), "s-40", OwnerState::Settled)];

    let pass = crate::lifecycle::remote::host_pass(
        "lab2x1",
        &dir,
        &*hands as &dyn Hands,
        &[],
        Some(&owners),
        // Nobody's session runs here: this pass judges every home by its lease.
        &[],
        now_ms(),
    )
    .expect("a host that answers");

    let act = pass
        .acts
        .iter()
        .find(|a| a.handle.ends_with("/build"))
        .unwrap_or_else(|| panic!("nothing named the freed build dir: {:#?}", pass.acts));
    assert_eq!(act.kind, "build", "{act:#?}");
    assert!(act.bytes >= 8192, "and what it was worth: {act:#?}");
    assert!(
        act.said.contains("no owner home"),
        "the line says why the tree was nobody's: {act:#?}"
    );
    assert!(
        act.handle.contains("mytree"),
        "and names the tree a person made, not a session id: {act:#?}"
    );
    assert!(
        hands
            .scripts
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("mytree")),
        "the removal was asked for at that path"
    );
}

/// A checkout a live process stands in is being worked in, whatever its build output's age says: the
/// cwd is read before the clock, and the line names the pid that kept it.
#[test]
fn a_checkout_a_process_stands_in_is_kept() {
    let f = Fixture::new("orphan-held");
    let places = f.places();
    let store = f.store();
    host_with_a_held_owner(&f, &store, "s-24");
    let orphan = host_checkout(&f, "s-78");
    let short = crate::remote::short_branch_id("s-78");
    let blob = f.file(&format!("host/repo/{short}/target/debug/blob"), 8192);
    backdate(&orphan);
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .current_dir(&orphan)
        .spawn()
        .expect("a process standing in the checkout");

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    let pid = child.id();
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        blob.exists(),
        "nothing removed a tree a process stands in: {:#?}",
        report.acts
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains(&format!("a process works in it (pid {pid})")),
        "{kept}"
    );
}

/// A checkout a fresh lease covers is the home box's business, whatever its age: the lease is the
/// owner's own clock, and a box that is renewing it is a box whose build output is still needed.
#[test]
fn a_checkout_inside_a_live_lease_is_kept() {
    let f = Fixture::new("orphan-leased");
    let places = f.places();
    let store = f.store();
    let paths = remote_fixture(&f, &store, "s-25", OwnerState::Closed);
    let checkout = host_checkout_path(&f, "s-25");
    let short = crate::remote::short_branch_id("s-25");
    let blob = f.file(&format!("host/repo/{short}/target/debug/blob"), 8192);
    backdate(&checkout);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(
        blob.exists() && checkout.join("target").exists(),
        "a live lease keeps its build output: {:#?}",
        report.acts
    );
    assert!(
        paths[0].join("target").exists() && paths[0].join(OWNER_JSON).exists(),
        "and its home, stamp and all"
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains("its lease on that host was renewed"),
        "{kept}"
    );
}

/// Two sessions share the eight characters a checkout is named for whenever the tails of their ids
/// agree, and then the directory's name is not an identity. A pass that asks the name alone keeps a
/// dead owner's tree because a live one shares it, or takes the live one's on the dead one's proof.
/// The tree says whose it is: a placement stamps the owner's full id where git keeps its own state.
#[test]
fn an_orphan_dir_is_judged_by_its_own_owner_stamp_not_by_its_directory_name() {
    let f = Fixture::new("orphan-stamped");
    let places = f.places();
    let store = f.store();
    host_with_a_held_owner(&f, &store, "s-24");
    let live = "s-1797000000abcd1234";
    let swept = "s-1798111111abcd1234";
    let short = crate::remote::short_branch_id(live);
    assert_eq!(
        short,
        crate::remote::short_branch_id(swept),
        "a collision on the name is what this test measures"
    );

    // Two checkouts, in two repositories, named by the same eight characters, each stamping itself
    // with the full id of the session it was placed for. Neither has an owner home.
    let live_tree = host_checkout_of(&f, "repo-live", live);
    let swept_tree = host_checkout_of(&f, "repo-swept", swept);
    stamp_host_checkout(&live_tree, live);
    stamp_host_checkout(&swept_tree, swept);
    f.file(&format!("host/repo-live/{short}/target/debug/blob"), 8192);
    f.file(&format!("host/repo-swept/{short}/target/debug/blob"), 8192);
    backdate(&live_tree);
    backdate(&swept_tree);

    let mut row = f.owner(&places, live, OwnerState::Live);
    row.daemon_pid = Some(std::process::id());
    row.daemon_start = crate::exec::procs::read(std::process::id()).map(|p| p.start);
    store.put_owner(&row).unwrap();
    let mut row = f.owner(&places, swept, OwnerState::Settled);
    row.lease_ms = now_ms() - 3 * 60 * 60 * 1000;
    store.put_owner(&row).unwrap();
    branch_home_in(&f, swept);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    let kept = report.kept.join("\n");

    assert!(
        live_tree.exists() && live_tree.join("a.txt").is_file(),
        "a live session's checkout was taken on another owner's eight characters: {:#?}",
        report.acts
    );
    assert!(
        !swept_tree.exists(),
        "the swept owner's tree should have gone on its own proof: its branch is home and its \
         tree is clean. {kept}"
    );
    assert!(
        kept.contains(live) && kept.contains("a live session of this box works in it"),
        "the pass says which live session kept the tree, by its full id: {kept}"
    );
}

/// A checkout with no stamp and no home leaves its eight characters as the only key. When two owner
/// rows answer to them, neither tree can be told from the other, so both keep their sources and the
/// line names the shared name as the reason - the build output of both still goes.
#[test]
fn two_owners_sharing_a_checkouts_name_keep_both_trees_and_say_so() {
    let f = Fixture::new("orphan-ambiguous");
    let places = f.places();
    let store = f.store();
    host_with_a_held_owner(&f, &store, "s-24");
    let one = "s-1797000000abcd1234";
    let two = "s-1798111111abcd1234";
    let short = crate::remote::short_branch_id(one);
    let t1 = host_checkout_of(&f, "repo-one", one);
    let t2 = host_checkout_of(&f, "repo-two", two);
    f.file(&format!("host/repo-one/{short}/target/debug/blob"), 8192);
    f.file(&format!("host/repo-two/{short}/target/debug/blob"), 8192);
    backdate(&t1);
    backdate(&t2);
    for id in [one, two] {
        let mut row = f.owner(&places, id, OwnerState::Settled);
        row.lease_ms = now_ms() - 3 * 60 * 60 * 1000;
        store.put_owner(&row).unwrap();
    }
    // Only one of the two has its branch home here. Named by the shared eight characters, that
    // proof reads as if it covered both trees.
    branch_home_in(&f, one);

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    let kept = report.kept.join("\n");

    for t in [&t1, &t2] {
        assert!(
            !t.join("target").exists(),
            "the build output of both still goes: {:#?}",
            report.acts
        );
        assert!(
            t.join("a.txt").is_file(),
            "a tree nobody can name one owner of keeps its sources: {kept}"
        );
    }
    assert!(
        kept.contains("share") && kept.contains(&short),
        "and the pass says the shared name is why both stay: {kept}"
    );
}

/// **Done when** a fanout call's work dir that no row records is reaped once nothing works in it and
/// it is past the floor, while one a process stands in stays - and a dir a held owner recorded is
/// that owner's business, not the pass's.
#[test]
fn a_fanout_dir_nobody_records_is_reaped_and_a_live_one_kept() {
    let f = Fixture::new("fanout-orphan");
    let places = f.places();
    let store = f.store();
    let recorded = host_with_a_held_owner(&f, &store, "s-26")[2].clone();
    let old = f.at("host/fanout-call_1");
    f.file("host/fanout-call_1/out.log", 4096);
    let live = f.at("host/fanout-call_2");
    f.file("host/fanout-call_2/out.log", 4096);
    backdate(&old);
    backdate(&live);
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .current_dir(&live)
        .spawn()
        .expect("a branch standing in its work dir");

    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");
    let pid = child.id();
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        !old.exists(),
        "the work dir of a fanout whose job is over is gone: {:#?}",
        report.acts
    );
    assert!(
        live.join("out.log").exists(),
        "one a branch still stands in stays"
    );
    assert!(
        recorded.exists(),
        "{} is recorded, so it is its owner's business",
        recorded.display()
    );
    let kept = report.kept.join("\n");
    assert!(
        kept.contains(&format!("a process works in it (pid {pid})")),
        "{kept}"
    );
    let act = report
        .acts
        .iter()
        .find(|a| a.owner == "fanout-call_1")
        .unwrap_or_else(|| panic!("no act for fanout-call_1: {:#?}", report.acts));
    assert_eq!(act.kind, "fanout", "{act:#?}");
    assert!(act.bytes >= 4096, "{act:#?}");
    assert_eq!(
        store
            .reap_events_of("fanout-call_1")
            .expect("the journal")
            .iter()
            .filter(|e| e.act == "remove")
            .count(),
        1,
        "one line, and it says what it was worth"
    );
}

/// The host's shared paths are never removed, however a row spells them: `cargo_home` is the
/// registry every session on that machine fetches into, and a reaped one is everybody's cold build.
#[test]
fn a_shared_cargo_home_on_a_host_is_never_removed() {
    let f = Fixture::new("remote-shared");
    let places = f.places();
    let store = f.store();
    let cargo = f.at("host/cargo-home");
    f.file("host/cargo-home/registry/blob.crate", 4096);
    let cache = f.at("host/sccache");
    f.file("host/sccache/entry", 4096);
    let owner = f.owner(&f.places(), "s-13", OwnerState::Settled);
    store.put_owner(&owner).unwrap();
    for (kind, at) in [(REMOTE_HOME, &cargo), (REMOTE_FANOUT, &cache)] {
        store
            .put_holding(
                &HoldingRow::new(
                    "s-13",
                    kind,
                    HoldingClass::Cache,
                    at.display().to_string(),
                    "a row that should never have been written",
                    now_ms(),
                )
                .on_host(Some("lubuntu2".into())),
            )
            .unwrap();
    }
    let hands = Arc::new(StubHands::new(|_| Err("no firecode".into())));
    *hands.shared.lock().unwrap() = vec![
        cargo.display().to_string(),
        cache.display().to_string(),
        "/usr/local/bin".into(),
    ];
    let report = pass(&store, &places, &hands, now_ms(), None).expect("a pass");

    assert!(cargo.exists(), "the shared cargo home was removed");
    assert!(cache.exists(), "the shared cache dir was removed");
    let kept = report.kept.join("\n");
    assert!(
        kept.contains("is this host's shared path"),
        "a shared path is refused by name: {kept}"
    );
    assert!(
        remote_rows(&store, "s-13")
            .iter()
            .all(|r| r.state != HoldingState::Gone),
        "and its rows stay, so nothing counts them as freed"
    );
}

/// `removable_shape` refuses a handle that is not one of the three shapes, so a bad row cannot aim
/// `rm -rf` at a host's root or home.
#[test]
fn only_homes_ledgers_and_fanout_dirs_are_removable() {
    assert!(remote::removable_shape(
        "~/letibot-remote/.letibot-home/abc"
    ));
    assert!(remote::removable_shape("/r/.letibot-jobs/fanout-call_1"));
    assert!(remote::removable_shape("/r/fanout-call_1"));
    assert!(!remote::removable_shape("/r"));
    assert!(!remote::removable_shape("/r/.letibot-home"));
    assert!(!remote::removable_shape("/r/.letibot-home/.."));
    assert!(!remote::removable_shape("/r/fanout-"));
    assert!(!remote::removable_shape("/home/dead"));
}

/// The cargo home every session on a host shares is the MACHINE's, so it is not one of the three
/// shapes a reaper removes and no holding row is ever written for it. The one spelling that would be
/// a removable shape is the spelling the placement refuses, which is why it refuses it.
#[test]
fn a_shared_cargo_home_is_never_a_sessions_own_data() {
    assert!(
        !remote::removable_shape("/home/dead/.cargo"),
        "a shared cargo home outside the owner homes is not a shape the reaper removes"
    );
    assert!(
        remote::removable_shape("/r/.letibot-home/shared-cargo"),
        "and one INSIDE the owner homes is, which is why `cargo_home` there is refused at the \
         placement: the home would be counted and removed as one session's data"
    );
    // What a reaper does to a session's own home: what a build regenerates, and nothing else.
    let owner = remote::RemoteOwner {
        owner: "s-1".into(),
        box_id: "lab2x1".into(),
        kind: "session".into(),
        created_ms: 1,
        lease_ms: 2,
        idle_ttl_ms: Some(1_800_000),
        work: None,
        ledger: None,
    };
    let script = remote::reap_script(Path::new("/r"), "/r/.letibot-home/s-1", &owner, 10);
    assert!(
        !script.contains(".cargo") && !script.contains("registry"),
        "a reaper that named a cargo home would be reaping the one every session shares:\n{script}"
    );
}

/// `letibot gc` names a settled owner's remote build output as planned, with the size the last pass
/// measured, before anything is asked of that host: a plan that kept every remote row silent is the
/// list xmg's 985G was missing from. A live owner's stays kept.
#[test]
fn the_plan_names_a_settled_owners_remote_build_output_as_planned() {
    let f = Fixture::new("plan-remote");
    let places = f.places();
    let store = f.store();
    remote_fixture(&f, &store, "s-14", OwnerState::Settled);
    remote_fixture(&f, &store, "s-15", OwnerState::Live);
    // What a pass that could not reach the host yet has: a measured size and a live row.
    for id in ["s-14", "s-15"] {
        for row in remote_rows(&store, id) {
            store
                .put_holding(&HoldingRow {
                    bytes: Some(8192),
                    ..row
                })
                .unwrap();
        }
    }

    let plan = plan(&store, &places, None, now_ms()).expect("a plan");
    let line = plan.render();
    // Printed so `--nocapture` shows what a person reading `letibot gc` would see.
    println!("{line}");
    assert!(
        line.contains("frees that host's build output") && line.contains("keeps its owner.json"),
        "{line}"
    );
    let settled = plan.owners.iter().find(|o| o.id == "s-14").expect("s-14");
    assert!(
        settled.holds.iter().all(|h| h.verdict.reaps()),
        "a settled owner's remote rows are planned: {:#?}",
        settled.holds
    );
    let (n, bytes) = plan.would_reap();
    assert!(n >= 4 && bytes >= 8192, "{n} holding(s), {bytes} bytes");
    let live = plan.owners.iter().find(|o| o.id == "s-15").expect("s-15");
    assert!(
        live.holds.iter().all(|h| !h.verdict.reaps()),
        "and a live owner's are not: {:#?}",
        live.holds
    );
}

/// The gate build caches a box's roots hold are in the plan a person and a bridge agent read: a
/// gate leaves no owner row, so without this they are in nobody's list.
#[test]
fn the_plan_lists_the_gate_build_caches_with_their_size_and_age() {
    let f = Fixture::new("gatecaches");
    let target = f.0.join("landing/letibot-0123abcdef/target/debug");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("blob"), vec![b'x'; 8192]).unwrap();
    let roots = gate_cache::Roots {
        landing: Some(f.0.join("landing")),
        ..Default::default()
    };
    let here = autoarchive::Here::this_process();
    let mut plan = Plan {
        now_ms: now_ms(),
        ..Default::default()
    };
    plan.read_gate_caches(&roots, &here);
    assert_eq!(plan.gate_caches.len(), 1, "{plan:#?}");
    let line = plan.render();
    assert!(
        line.contains("gate build caches") && line.contains("letibot-0123abcdef"),
        "{line}"
    );
    assert!(line.contains("8 KiB"), "the size is in the line: {line}");
    let json = plan.to_json();
    assert_eq!(json["gate_caches"][0]["bytes"], 8192);
    assert_eq!(
        json["gate_caches"][0]["dir"],
        f.0.join("landing/letibot-0123abcdef").display().to_string()
    );
}
