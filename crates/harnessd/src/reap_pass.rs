//! The daemon's own reaper: close what is idle, past a hard TTL, or under a daemon that is gone,
//! let go of it, and free its disk (`docs/lifecycle.md`).
//!
//! The same pass also runs as `letibot gc --now` and on a timer; this is the fast one, in a daemon
//! that is up. It reads the store and the kernel and asks no daemon anything, so an owner whose
//! daemon was SIGKILLed is closed by the one that replaced it.
//!
//! Every daemon runs the idle half each [`SWEEP`]. The disk half, which walks caches, shared
//! targets and remote hosts over ssh, is one daemon's per box at `[gc] disk_every` ([`DiskTurn`]).
//!
//! A close here is the same close a `leticode_stop` is (registry entry, head detach, `Work::Close`,
//! `close_settle`). This file adds the decision and the journal, never a second way to close.

use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{ReapAct, Store};
use letibot_tools::lifecycle::{self, Places};

use crate::config::StoreAt;

/// How often the daemon looks, when nothing asks it to look sooner. The idle TTLs are half an hour
/// and the notice five minutes, so a minute is fine grain enough for both.
pub const SWEEP: Duration = Duration::from_secs(60);

/// How often the disk half runs when `[gc] disk_every` names no period. It walks every owner's
/// disks and every remote host over ssh, so one daemon per box runs it, and not every minute.
pub const DISK_EVERY: Duration = Duration::from_secs(600);

static LOOK_NOW: AtomicBool = AtomicBool::new(false);

/// Ask the pass to look at its next second rather than its next sweep.
pub fn look_now() {
    LOOK_NOW.store(true, Ordering::Relaxed);
}

/// One pass, with what the daemon does about each act it made. `by` is the journal's word for who
/// ran it. Answers the lines the daemon's log says.
pub fn pass(store: &Store, registry: Option<&Registry>, by: &str) -> Vec<String> {
    pass_with(store, registry, &lifecycle::Ops::here(by))
}

/// The daemon's own hands: [`lifecycle::Ops::here`] with when it came up, for the start grace.
fn daemon_ops(registry: &Registry) -> lifecycle::Ops {
    lifecycle::Ops {
        daemon_up_ms: Some(registry.started_ms() as i64),
        ..lifecycle::Ops::here(format!("daemon {}", registry.instance()))
    }
}

/// [`pass`] with hands the caller keeps, so the ssh connections a remote host's pass opens are
/// reused from one sweep to the next.
pub fn pass_with(store: &Store, registry: Option<&Registry>, ops: &lifecycle::Ops) -> Vec<String> {
    sweep(store, registry, ops, true)
}

/// One sweep: the idle half always, the disk half only when `disk` says this daemon's turn.
fn sweep(
    store: &Store,
    registry: Option<&Registry>,
    ops: &lifecycle::Ops,
    disk: bool,
) -> Vec<String> {
    let places = Places::here();
    let now = letibot_metrics::now_ms() as i64;
    if let Some(registry) = registry {
        renew_held(store, registry, now);
    }
    let working = |id: &str| registry.and_then(|r| r.get(id)).is_some_and(|h| works(&h));
    let made = match lifecycle::pass_halves(store, &places, ops, None, now, disk, &working) {
        Ok(made) => made,
        Err(e) => return vec![format!("the pass stopped on the store: {e}")],
    };
    let mut said = Vec::new();
    for act in &made.acts {
        said.push(act.line());
        let hub = registry.and_then(|r| r.get(&act.owner));
        match (act.act, act.kind.as_str()) {
            // The heads are told a close is coming; the conversation keeps no row for it, because
            // this pass holds no ledger and a row is what the model is charged for.
            (ReapAct::Plan, "notice") => {
                if let Some(hub) = hub {
                    hub.warn("idle_closing", act.said.clone());
                }
            }
            // And the close is the daemon's own: the registry entry goes, a head is detached and
            // the worker serves `Work::Close` when it next can. Nothing here reaches into the
            // worker's map from a second thread.
            (ReapAct::Close, _) => {
                let hub = registry.and_then(|r| r.get(&act.owner));
                if let Some(hub) = hub {
                    hub.warn("idle_closed", act.said.clone());
                }
                if let Some(registry) = registry
                    && registry
                        .close_session(&act.owner, letibot_sessionlog::stop::StopCause::DaemonClose)
                {
                    // This daemon held the session, so this close is its own act: the closed
                    // session's own record must stop saying `running`, and `daemon:close` is the
                    // cause a resume accepts. A session this daemon does not hold is another
                    // daemon's to settle, and it is not closing anything here.
                    if let Some(said) =
                        crate::subagent_record::closed_by_daemon(Some(store), registry, &act.owner)
                    {
                        eprintln!("  {} · closed; {said}", act.owner);
                    }
                    if let Some(settler) = registry.close_settler() {
                        settler.closed(&act.owner);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(registry) = registry {
        said.extend(auto_archive(store, registry, now));
    }
    // Item 5: firecode's own half. It is last, so a VM whose session this pass just closed is
    // reaped in the same pass rather than the next one.
    said.extend(firecode_half(store, now));
    said
}

/// The owner ids the store still calls live, in the spelling firecode's `state reap --owners -`
/// reads: a run whose stamp names one of these is somebody's, and every other run is a leak.
fn live_owner_ids(store: &Store) -> Vec<String> {
    use letibot_tokencore::store::OwnerState;
    store
        .owners()
        .unwrap_or_default()
        .into_iter()
        .filter(|o| o.state == OwnerState::Live)
        .map(|o| o.id)
        .collect()
}

/// Item 5: `state reap --owners -` and `pool sleep --idle 300` every pass, `gc --state` hourly on
/// `[firecode] budget`/`max_age_days`. A box with no firecode says nothing at all, and a firecode
/// that refuses is said once and not retried in a loop.
fn firecode_half(store: &Store, now_ms: i64) -> Vec<String> {
    use letibot_tools::firecode::cli;
    let Some(bin) = cli::installed() else {
        return Vec::new();
    };
    let spec = letibot_tools::firecode::FirecodeSpec::new("", "");
    let live = live_owner_ids(store);
    let pass = cli::reap_pass(&bin, &live, &spec.cache);
    let mut said = pass.lines;
    said.extend(pass.refusals);
    let settings = lifecycle::Settings::load_or_default();
    let policy = settings.firecode_policy();
    // The hourly quota, on the disk turn's own discipline: a lock file beside the store holds when
    // the box's last `gc --state` began, so one daemon per box runs it and a restart keeps the hour.
    let dir = lifecycle::data_dir();
    let mut turn = DiskTurn::new(dir.join("firecode-gc.lock"), cli::GC_EVERY);
    let hourly = turn.due(now_ms);
    if hourly {
        turn.ran(now_ms);
        match cli::gc_state(&bin, &policy.budget, &policy.max_age()) {
            Ok(gc) => {
                said.push(gc.sentence());
                cli::save_gc_note(
                    &dir,
                    &cli::GcNote {
                        at_ms: now_ms as u64,
                        gc,
                    },
                );
            }
            Err(e) => said.push(e.sentence()),
        }
        // `pool_per_project` is this box's answer, and firecode's own limit is what it enforces: a
        // disagreement is said once an hour rather than silently doing nothing.
        if let Ok(status) = cli::pool_status(&bin)
            && let Some(n) = status.limits.get("per_project").and_then(|v| v.as_u64())
            && n != u64::from(policy.pool_per_project)
        {
            said.push(format!(
                "firecode's own pool keeps {n} VM(s) per project; `[firecode] pool_per_project` \
                 says {} - firecode's limit is the one it enforces",
                policy.pool_per_project
            ));
        }
    }
    said
}

/// Put away what settled since this daemon came up (plan 1.6), then backfill a bounded batch of
/// older settled rows so a reboot never leaves a backlog. `letibot gc --archive-settled` lists
/// everything first, for a person who wants to see the whole plan.
pub fn auto_archive(store: &Store, registry: &Registry, now: i64) -> Vec<String> {
    use letibot_tools::lifecycle::autoarchive;
    let live = |id: &str| live_hold(registry, id);
    // The row only: an idle session this daemon serves stays served, so a parent can still
    // send to the child it collected, and the open that follows takes it back into the list.
    let act = autoarchive::write_to(store);
    let here = autoarchive::Here::this_process();
    let started = registry.started_ms() as i64;
    let fresh = autoarchive::sweep(store, &here, &live, started, now, Some(&act));
    let mut said = Vec::new();
    for d in fresh.iter().filter(|d| d.archived) {
        said.push(d.line());
        say_expired_ask(registry, d);
    }
    let older = autoarchive::backfill(
        store,
        &here,
        &live,
        started,
        now,
        Some(&act),
        autoarchive::BACKFILL_BATCH,
    );
    let archived_old: Vec<_> = older.iter().filter(|d| d.archived).collect();
    if !archived_old.is_empty() {
        for d in &archived_old {
            said.push(d.line());
            say_expired_ask(registry, d);
        }
        said.push(format!(
            "backfill: archived {} older settled session(s) (at most {} per pass)",
            archived_old.len(),
            autoarchive::BACKFILL_BATCH
        ));
    }
    said
}

/// A stale ask expired to the operator: a head this daemon holds reads the line that names the
/// session and the question. A session with no hub still has its line in the reaper log.
fn say_expired_ask(registry: &Registry, d: &letibot_tools::lifecycle::autoarchive::Decision) {
    if !d.expired_asks.is_empty()
        && let Some(hub) = registry.get(&d.id)
    {
        hub.warn("operator_ask_expired", d.line());
    }
}

/// What this daemon's own hub says holds a session: a head, a turn or an open card.
pub fn live_hold(registry: &Registry, id: &str) -> Option<Option<String>> {
    let hub = registry.get(id)?;
    Some(if hub.attached_heads() > 0 {
        Some("a head is attached".into())
    } else if hub.turn_in_flight() {
        Some("a turn is in flight".into())
    } else if !hub.open_ask_ids().is_empty() {
        Some("an ask is open".into())
    } else {
        None
    })
}

/// Is this session working, as far as the hard TTL cares: a turn in flight or owed, a subagent
/// running, or - while a head holds it - a job, a card or a limit it waits on. Without a head a
/// wait that never ends would keep it for ever, and a monitor never ends by itself.
fn works(hub: &Hub) -> bool {
    use letibot_sessionlog::activity::Waiting;
    if hub.turn_in_flight() || hub.work_pending() {
        return true;
    }
    let held = hub.attached_heads() > 0;
    hub.activity().waiting_on().iter().any(|w| match w {
        Waiting::Turn | Waiting::Calls | Waiting::Delivery | Waiting::Child(_) => true,
        Waiting::Job(_) | Waiting::Ask(_) | Waiting::Limit(_) => held,
        Waiting::Monitor(_) => false,
    })
}

/// How far up the parent chain one renewal travels. The chain is a real parent tree, so this
/// bounds nothing real: it is the guard against a cycle a corrupted store could hold, the same
/// shape as the walk in `harness::open`'s `unconfined_by_inheritance`.
const MAX_ANCESTORS: usize = 32;

/// Renew in `shared.db` the lease of every owner the TREE still holds: a head, a turn or a job of
/// its own, or one of a session it started, at any depth. Idleness is measured from the lease, so
/// a parent whose only activity is a child's turn must not age out and take the child with it.
///
/// The witnesses are a head (a landed package's head does not count, so it still idles out), a
/// session that [`works`], or a job through [`lifecycle::busy`] - the closer's own witnesses, so
/// the lease renews on what a close would refuse to fire on - and each renews its ancestors too.
///
/// Two readings, because a daemon sees its own hubs and the store sees the rest: a child another
/// daemon serves is in no hub here, and this pass may not ask a daemon anything. A child that has
/// answered and gone quiet holds nothing, so an idle parent still idles out.
fn renew_held(store: &Store, registry: &Registry, now: i64) {
    for id in registry.ids() {
        let Some(hub) = registry.get(&id) else {
            continue;
        };
        let Ok(Some(owner)) = store.owner(&id) else {
            continue;
        };
        if owner.state != letibot_tokencore::store::OwnerState::Live {
            continue;
        }
        let head = hub.attached_heads() > 0 && owner.landed_sha.is_none();
        if head || works(&hub) || lifecycle::busy(store, &owner) {
            let parent = registry.parent_of(&id).or(owner.parent_id);
            renew_up(store, &id, parent, now);
        }
    }
    for owner in store.owners().unwrap_or_default() {
        // Only a CHILD needs this reading: the closer reads a live owner's own `busy` itself, so
        // renewing it would change nothing, and a row with no parent has nothing above it to hold.
        let Some(parent) = owner.parent_id.clone() else {
            continue;
        };
        if owner.state != letibot_tokencore::store::OwnerState::Live || registry.holds(&owner.id) {
            continue;
        }
        if lifecycle::busy(store, &owner) {
            renew_up(store, &owner.id, Some(parent), now);
        }
    }
}

/// Touch `id` and every live ancestor of it. The parent edge is the registry's when it holds the
/// session and the owner row's after that - both are written from the spawn's own parent. A parent
/// that is not live has no lease to renew and nothing above it is reached: a closed parent takes
/// its children with it (`close_due`'s first arm), so the chain is over there.
fn renew_up(store: &Store, id: &str, parent: Option<String>, now: i64) {
    let _ = store.touch_owner(id, now);
    let mut parent = parent;
    let mut seen = 0usize;
    while let Some(at) = parent {
        seen += 1;
        if seen > MAX_ANCESTORS {
            return;
        }
        let Ok(Some(row)) = store.owner(&at) else {
            return;
        };
        if row.state != letibot_tokencore::store::OwnerState::Live {
            return;
        }
        let _ = store.touch_owner(&at, now);
        parent = row.parent_id;
    }
}

/// The reaper's thread: a pass at start, then every [`SWEEP`] or sooner when [`look_now`] asks,
/// until the daemon stops. Its own store connection; nothing at all when there is no store.
pub fn spawn(store_at: Option<impl Into<StoreAt>>, registry: Arc<Registry>) {
    let Some(at) = store_at.map(Into::into) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("owner-reaper".into())
        .spawn(move || {
            let Ok(store) = at.open() else {
                return;
            };
            let ops = daemon_ops(&registry);
            let every = lifecycle::Settings::load_or_default()
                .disk_every_ms
                .map_or(DISK_EVERY, |ms| Duration::from_millis(ms as u64));
            let mut turn = DiskTurn::for_store(&at, every);
            loop {
                let now = letibot_metrics::now_ms() as i64;
                let disk = turn.due(now);
                for line in sweep(&store, Some(&registry), &ops, disk) {
                    eprintln!("  reaper: {line}");
                }
                if disk {
                    turn.ran(now);
                }
                let began = std::time::Instant::now();
                while began.elapsed() < SWEEP && !LOOK_NOW.swap(false, Ordering::Relaxed) {
                    if registry.is_closing() || registry.is_closed() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                if registry.is_closing() || registry.is_closed() {
                    return;
                }
            }
        });
}

/// Which daemon on a box runs the disk half: the one holding `reaper.lock` beside the store. The
/// lock is `flock`, so a daemon that stops or is killed hands it over with no lease to expire.
/// The file holds when the box's last disk pass began, so a new holder keeps the period.
pub struct DiskTurn {
    path: PathBuf,
    every_ms: i64,
    held: Option<std::fs::File>,
}

impl DiskTurn {
    pub fn new(path: impl Into<PathBuf>, every: Duration) -> DiskTurn {
        DiskTurn {
            path: path.into(),
            every_ms: every.as_millis() as i64,
            held: None,
        }
    }

    /// The lock beside a store: one per data directory, which is one per box.
    pub fn for_store(at: &StoreAt, every: Duration) -> DiskTurn {
        DiskTurn::new(lock_path(at), every)
    }

    /// Whether this daemon runs the disk half at `now_ms`: it holds the lock, and the box's last
    /// disk pass is a period old. A clock that went back counts as due rather than stalling.
    pub fn due(&mut self, now_ms: i64) -> bool {
        if self.held.is_none() {
            self.held = take_lock(&self.path);
        }
        let Some(file) = self.held.as_mut() else {
            return false;
        };
        let mut text = String::new();
        let last = file
            .rewind()
            .and_then(|_| file.read_to_string(&mut text))
            .ok()
            .and_then(|_| text.trim().parse::<i64>().ok());
        last.is_none_or(|last| now_ms < last || now_ms - last >= self.every_ms)
    }

    /// Record that a disk pass began at `now_ms`.
    pub fn ran(&mut self, now_ms: i64) {
        if let Some(file) = self.held.as_mut() {
            let _ = file
                .set_len(0)
                .and_then(|_| file.rewind())
                .and_then(|_| writeln!(file, "{now_ms}"));
        }
    }

    pub fn holds(&self) -> bool {
        self.held.is_some()
    }
}

fn lock_path(at: &StoreAt) -> PathBuf {
    match at {
        StoreAt::Set { dir, .. } => dir.join("reaper.lock"),
        StoreAt::File(path) => path.with_extension("reaper.lock"),
    }
}

fn take_lock(path: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// The owner's lease renewed on a clock while a turn runs. A round renews it once, and one tool
/// call can outlast the idle TTL inside a round; a turn in flight is never idle (d.3).
pub struct LeaseBeat {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LeaseBeat {
    /// Start beating for `owner`, a quarter of its idle TTL apart, on a connection of its own.
    /// Nothing starts for an owner with no row or no idle TTL: there is no idle close to hold off.
    pub fn start(at: Option<&StoreAt>, owner: &str) -> LeaseBeat {
        let none = LeaseBeat {
            stop: None,
            thread: None,
        };
        let Some(at) = at.cloned() else {
            return none;
        };
        let Some(ttl) = at
            .open_existing()
            .ok()
            .and_then(|s| s.owner(owner).ok().flatten())
            .and_then(|o| o.idle_ttl_ms)
        else {
            return none;
        };
        let every = Duration::from_millis((ttl / 4).clamp(50, 60_000) as u64);
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let owner = owner.to_string();
        let thread = std::thread::Builder::new()
            .name("lease-beat".into())
            .spawn(move || {
                let Ok(store) = at.open_existing() else {
                    return;
                };
                loop {
                    let _ = store.touch_owner(&owner, letibot_metrics::now_ms() as i64);
                    match stopped.recv_timeout(every) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .ok();
        LeaseBeat {
            stop: Some(stop),
            thread,
        }
    }

    /// Whether a beat is running, for a test to tell an owner with no idle TTL from a failed start.
    pub fn beating(&self) -> bool {
        self.thread.is_some()
    }
}

impl Drop for LeaseBeat {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_in(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reap-turn-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("reaper.lock")
    }

    /// Three daemons sweep every minute for an hour: the disk half runs once per period, by one
    /// of them, and when that one stops another takes over without running early.
    #[test]
    fn one_daemon_per_box_runs_the_disk_half() {
        let path = lock_in("three");
        let every = Duration::from_secs(600);
        let mut daemons: Vec<Option<DiskTurn>> =
            (0..3).map(|_| Some(DiskTurn::new(&path, every))).collect();
        let minute = 60_000i64;
        let mut runs: Vec<(i64, usize)> = Vec::new();
        for m in 0..60 {
            let now = 1_000_000 + m * minute;
            if m == 25 {
                let holder = daemons
                    .iter()
                    .position(|d| d.as_ref().is_some_and(DiskTurn::holds))
                    .expect("someone holds the turn");
                daemons[holder] = None;
                // A fork elsewhere can hold a copy of the lock's fd until its exec, for seconds,
                // while this test clock runs in microseconds. So the clock waits until a live
                // daemon holds the lock.
                let until = std::time::Instant::now() + Duration::from_secs(60);
                while !daemons.iter_mut().flatten().any(|d| {
                    let _ = d.due(now);
                    d.holds()
                }) {
                    assert!(
                        std::time::Instant::now() < until,
                        "the dead holder's lock was not released within 60 s"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            for (i, d) in daemons.iter_mut().enumerate() {
                let Some(d) = d else { continue };
                if d.due(now) {
                    d.ran(now);
                    runs.push((now, i));
                }
            }
        }
        let at: Vec<i64> = runs.iter().map(|(t, _)| (t - 1_000_000) / minute).collect();
        assert_eq!(at, vec![0, 10, 20, 30, 40, 50], "{runs:?}");
        let first = runs[0].1;
        assert!(runs[..3].iter().all(|(_, i)| *i == first), "{runs:?}");
        let next = runs[3].1;
        assert_ne!(next, first, "{runs:?}");
        assert!(runs[3..].iter().all(|(_, i)| *i == next), "{runs:?}");
    }

    /// A fresh box runs the disk half at once, and a lock file it cannot read is no stall.
    #[test]
    fn the_first_holder_runs_at_once() {
        let path = lock_in("first");
        std::fs::write(&path, "not a time\n").unwrap();
        let mut d = DiskTurn::new(&path, Duration::from_secs(600));
        assert!(d.due(5));
        d.ran(5);
        assert!(!d.due(6));
        assert!(d.due(3), "a clock that went back is due");
    }

    /// The daemon's pass backfills older settled rows a bounded batch at a time, and says the
    /// count once per pass so a reboot never leaves a backlog silently.
    #[test]
    fn a_daemon_pass_backfills_older_settled_rows_in_a_bounded_batch() {
        use letibot_tokencore::store::{OwnerKind, OwnerRow, OwnerState, SessionRecord};
        let store = Store::open_in_memory().unwrap();
        for i in 0..205 {
            let id = format!("s-old-{i:03}");
            store
                .put_session(&SessionRecord {
                    id: id.clone(),
                    title: None,
                    model_id: "qwen".into(),
                    dialect_sha: "d".into(),
                    workspace_root: "/repo".into(),
                    owner: "tester".into(),
                    role: None,
                    approvers: vec![],
                    parent_session_id: None,
                })
                .unwrap();
            let mut o = OwnerRow::live(&id, OwnerKind::Package, Some("/repo".into()), 1);
            o.state = OwnerState::Settled;
            o.settled_ms = Some(2);
            store.put_owner(&o).unwrap();
        }
        let registry = Registry::new();
        let first = auto_archive(&store, &registry, i64::MAX / 2);
        assert_eq!(
            store.unarchived_stubs().unwrap().len(),
            5,
            "one pass archives at most a batch: {first:?}"
        );
        assert!(
            first
                .iter()
                .any(|l| l.contains("backfill") && l.contains("200")),
            "the pass logs its count once: {first:?}"
        );
        let second = auto_archive(&store, &registry, i64::MAX / 2);
        assert_eq!(store.unarchived_stubs().unwrap().len(), 0);
        assert!(
            second
                .iter()
                .any(|l| l.contains("backfill") && l.contains("5")),
            "the next pass logs the rest: {second:?}"
        );
    }
}
