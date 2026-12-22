//! The daemon's process supervisor - one record per started process, one liveness check per
//! HOST per tick, deadlines enforced, teardown by ownership, and a restart that finds what
//! is still running.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_tokencore::store::{Check, ProcState, ProcessRecord, Store};

/// How often the daemon looks at every open process - one second. A check is cheap on the
/// box that runs the job and one round trip on any other, and what this trades against is
/// *how late a deadline kill can be*: a second late on a build's own limit is nothing.
pub const TICK: Duration = Duration::from_secs(1);

/// One process, as a check is asked about it - the fields a probe needs and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub handle: String,
    pub pid: u32,
    /// What makes a reused pid not this process. See the module header.
    pub identity: String,
    /// Where this job's exit would be written down, for a host whose jobs record one in a file
    /// (a remote host's job directory). `None` for a local job, whose exit is the kernel's.
    pub exit_path: Option<String>,
}

/// What one check answered about one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The same process, still there.
    Alive,
    /// It ended: `Done` with a status, or `Dead`/`Stopped` without one.
    Ended { state: ProcState, exit: Option<i32> },
}

/// What one check of one host answered, with its own clock and its own failure. `error` is
/// the whole host's, not one job's: a connection that did not answer says nothing about any
/// of the processes behind it.
#[derive(Debug, Clone)]
pub struct Checked {
    /// A short word for how it was answered - `proc`, `ps`, `ssh`, `jobdir`.
    pub how: &'static str,
    pub took: Duration,
    /// By handle.
    pub answers: Vec<(String, Answer)>,
    pub error: Option<String>,
}

impl Checked {
    pub fn failed(how: &'static str, took: Duration, why: impl Into<String>) -> Checked {
        Checked {
            how,
            took,
            answers: Vec::new(),
            error: Some(why.into()),
        }
    }

    pub fn answer(&self, handle: &str) -> Option<Answer> {
        self.answers
            .iter()
            .find(|(h, _)| h == handle)
            .map(|(_, a)| *a)
    }
}

/// What the supervisor can ask of the world - the seam, so a test is a state machine and
/// not a farm of sleeping processes. One implementation serves every host
pub trait Probe: Send + Sync {
    /// Every open process of ONE host, in one call. See the module header for why this is the
    /// unit rather than the job.
    fn check(&self, host: Option<&str>, wants: &[Want]) -> Checked;

    /// End one process group. `by` is why, and it is what the record's reader is told.
    fn kill(&self, host: Option<&str>, rec: &ProcessRecord, by: &str) -> Result<(), String>;
}

/// What one tick did, for a test to assert and the daemon to log - because "it ran" and "it
/// found three processes and ended one" are different facts and only the second is a measurement.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tick {
    /// One per host that was checked.
    pub hosts: usize,
    /// Records a check found running (or still starting) - the transition to `running` counted here.
    pub running: usize,
    /// Records a check found ended, and the state it ended in.
    pub ended: Vec<(String, ProcState)>,
    /// Records whose deadline passed, whose group was killed.
    pub expired: Vec<String>,
    /// Records whose host could not be reached.
    pub lost: Vec<String>,
    /// Checks and writes that could not be done, said rather than dropped: a record nobody
    /// could update is checked again next tick, which is the safe half - but a supervisor whose
    /// every write fails is doing nothing, and a tick that called that quiet is a silence.
    pub errors: Vec<String>,
    /// Leases this tick gave back because their owner was gone, one line each - the block, what
    /// was removed from it, and any refusal the operator's never-touch list made.
    pub released: Vec<String>,
    /// Owner leases this tick renewed on another machine, and the renewals that failed: the host's
    /// own reaper closes an owner whose lease went stale, so a live home box says so once a minute
    /// (`docs/lifecycle.md` d.3's lease-renewal row).
    pub renewed: Vec<String>,
}

/// One host's group of open records, as a tick hands them to a probe.
fn group(open: Vec<ProcessRecord>) -> BTreeMap<Option<String>, Vec<ProcessRecord>> {
    let mut out: BTreeMap<Option<String>, Vec<ProcessRecord>> = BTreeMap::new();
    for rec in open {
        out.entry(rec.host.clone()).or_default().push(rec);
    }
    out
}

/// The supervisor itself - the record, the probe, and the two verbs a tick needs. Not a
/// thread: [`Supervisor::tick`] is called by whatever loop owns the clock, which is what
/// makes a restart, a deadline and a teardown assertable without a sleep.
pub struct Supervisor {
    /// Behind a `Mutex`, and not a bare `Store`. A `rusqlite::Connection` is `Send` and not
    /// `Sync`, so `Arc<Store>` is not `Send` either, and a component that cannot move onto the
    /// thread that ticks it is one the daemon cannot run. The lock is uncontended: one thread.
    store: Arc<std::sync::Mutex<Store>>,
    probe: Arc<dyn Probe>,
    /// The clock, injected so a deadline is tested by moving the clock rather than by waiting.
    now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
    /// The daemon's answer to *is this session still served*, or `None` for a supervisor a test
    /// drives by hand - which reaps nothing, because a lease released on a guess is worse than one
    /// held a minute too long.
    owner: Option<Arc<dyn Owner>>,
    /// `hosts.toml`, when it is not the operator's - a test's door, so a never-touch test never
    /// depends on the machine's own file.
    hosts: Option<std::path::PathBuf>,
    /// How long each session named by a held lease has been unseen, for the reaper's grace.
    lease_seen: std::sync::Mutex<BTreeMap<String, i64>>,
    /// When the store was last walked for owners whose home is on another machine. The walk is a
    /// minute, like the renewal it feeds; a tick is a second.
    lease_scan: std::sync::Mutex<Option<i64>>,
    /// The home box's side of a remote owner's lease (`docs/lifecycle.md` d.3): renewed once a
    /// minute per host, so the host's own reaper can tell a live home box from one that stopped.
    /// `None` on a box with no remote session, and in a test that drives the tick by hand.
    leases: Option<Arc<dyn letibot_tools::lifecycle::RemoteLeases>>,
}

impl Supervisor {
    pub fn new(store: Arc<std::sync::Mutex<Store>>, probe: Arc<dyn Probe>) -> Supervisor {
        Supervisor {
            store,
            probe,
            now_ms: Box::new(now_ms),
            owner: None,
            hosts: None,
            lease_seen: std::sync::Mutex::new(BTreeMap::new()),
            lease_scan: std::sync::Mutex::new(None),
            leases: None,
        }
    }

    /// A supervisor whose clock the test moves.
    pub fn with_clock(
        store: Arc<std::sync::Mutex<Store>>,
        probe: Arc<dyn Probe>,
        now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Supervisor {
        Supervisor {
            store,
            probe,
            now_ms,
            owner: None,
            hosts: None,
            lease_seen: std::sync::Mutex::new(BTreeMap::new()),
            lease_scan: std::sync::Mutex::new(None),
            leases: None,
        }
    }

    /// The lease renewal a tick runs over every host it finds a job on.
    pub fn with_leases(
        mut self,
        leases: Arc<dyn letibot_tools::lifecycle::RemoteLeases>,
    ) -> Supervisor {
        self.leases = Some(leases);
        self
    }

    /// Who serves a session - what the lease reaper asks. Without it no lease is ever reaped
    /// which is the honest state of a supervisor that cannot tell a closed session from one about to
    /// be opened.
    pub fn with_owner(mut self, owner: Arc<dyn Owner>) -> Supervisor {
        self.owner = Some(owner);
        self
    }

    /// Read this `hosts.toml` instead of the operator's - a test's door, so the never-touch tests
    /// never depend on the machine's own file.
    pub fn with_hosts(mut self, file: impl Into<std::path::PathBuf>) -> Supervisor {
        self.hosts = Some(file.into());
        self
    }

    /// May letibot signal this process at all? - the never-touch list, asked *before* anything
    /// is signalled and never after. Two lists, one rule.
    fn may_touch(&self, rec: &ProcessRecord) -> Result<(), String> {
        let hosts = match &self.hosts {
            Some(file) => letibot_tools::remote::Hosts::load_from(file),
            None => letibot_tools::remote::Hosts::load(),
        };
        let Some(host) = &rec.host else {
            return match hosts.local().never_touch_hit(&rec.command) {
                Some(pattern) => Err(format!(
                    "`{}` on this box matches never_touch `{pattern}`, so letibot will not signal, \
                     stop or remove it — it is this machine's owner's own work. The record is left \
                     as it was and this tick tries nothing further; if the pattern is too broad it \
                     is one word in the `[local]` table of `hosts.toml`.",
                    rec.handle
                )),
                None => Ok(()),
            };
        };
        let Some(declared) = hosts.get(host) else {
            // A record naming a host this file no longer declares: nothing is known about it, and a
            // rule that refused every such record would strand them for ever.
            return Ok(());
        };
        // The command line, because that is what the far side answers *which process is this*
        // with - the field the record's identity is built from.
        match declared.never_touch_hit(&rec.command) {
            Some(pattern) => Err(format!(
                "`{}` on `{host}` matches never_touch `{pattern}`, so letibot will not signal, stop \
                 or remove it — it is the machine owner's own work. The record is left as it was \
                 and this tick tries nothing further; if the pattern is too broad it is one word in \
                 `hosts.toml`.",
                rec.handle
            )),
            None => Ok(()),
        }
    }

    /// Check every open process, once per host, and write down what was found. The order inside
    /// one record is the rule's order: an answer first (is it there at all), then the deadline.
    pub fn tick(&self) -> Tick {
        let mut report = Tick::default();
        let open = match self
            .store
            .lock()
            .expect("the supervisor's store")
            .open_processes()
        {
            Ok(v) => v,
            Err(e) => {
                report.errors.push(format!("reading the open records: {e}"));
                return report;
            }
        };
        let groups = group(open);
        // The home box's half of a remote owner's lease, once a minute per host, before the probe:
        // a probe that fails still leaves the placement there.
        self.renew_leases(&groups, &mut report);
        for (host, recs) in groups {
            report.hosts += 1;
            let wants: Vec<Want> = recs
                .iter()
                .map(|r| Want {
                    handle: r.handle.clone(),
                    pid: r.pid,
                    identity: r.identity.clone(),
                    exit_path: r.log_path.as_ref().and_then(|p| exit_path_of(p)),
                })
                .collect();
            let checked = self.probe.check(host.as_deref(), &wants);
            let at = (self.now_ms)();
            let took = checked.took.as_millis() as u64;
            for rec in recs {
                if let Some(err) = &checked.error {
                    // The host said nothing, so nothing is claimed about the job. `lost` and a
                    // retry: a breaker-open host is this arm, and so is a dropped connection.
                    report.lost.push(rec.handle.clone());
                    self.write(
                        &mut report,
                        &rec,
                        Check::new(ProcState::Lost, at, took, checked.how),
                        Some(err.as_str()),
                    );
                    continue;
                }
                match checked.answer(&rec.handle) {
                    Some(Answer::Alive) => {
                        if let Some(deadline) = rec.deadline_ms
                            && at >= deadline
                        {
                            // The owner's own workloads are not ours to end, and this is the one
                            // door every deadline kill goes through.
                            let killed = self.may_touch(&rec).and_then(|()| {
                                self.probe.kill(host.as_deref(), &rec, expired_by())
                            });
                            match killed {
                                Ok(()) => {
                                    report.expired.push(rec.handle.clone());
                                    report.ended.push((rec.handle.clone(), ProcState::Stopped));
                                    self.write(
                                        &mut report,
                                        &rec,
                                        Check::new(ProcState::Stopped, at, took, "expired"),
                                        None,
                                    );
                                }
                                Err(e) => {
                                    // A kill that could not be delivered is not a kill. The record
                                    // stays open and says what went wrong, so the next tick tries again
                                    // rather than reporting a job as ended while it runs.
                                    report.lost.push(rec.handle.clone());
                                    self.write(
                                        &mut report,
                                        &rec,
                                        Check::new(ProcState::Lost, at, took, "expired"),
                                        Some(&format!("ending it: {e}")),
                                    );
                                }
                            }
                            continue;
                        }
                        report.running += 1;
                        self.write(
                            &mut report,
                            &rec,
                            Check::new(ProcState::Running, at, took, checked.how),
                            None,
                        );
                    }
                    Some(Answer::Ended { state, exit }) => {
                        report.ended.push((rec.handle.clone(), state));
                        let mut check = Check::new(state, at, took, checked.how);
                        if let Some(code) = exit {
                            check = check.with_exit(code);
                        }
                        self.write(&mut report, &rec, check, None);
                    }
                    // A process this check did not report on is not a process that ended. The
                    // probe's silence about one handle is a bug in the probe or a host that answered
                    // a different list; either way the record is left as it was.
                    None => {
                        report.lost.push(rec.handle.clone());
                        self.write(
                            &mut report,
                            &rec,
                            Check::new(ProcState::Lost, at, took, checked.how),
                            Some("the check did not report on it"),
                        );
                    }
                }
            }
        }
        // A block whose owner is gone goes back, and the store's own lock is dropped first: a
        // release reaches the store by path and tears down on a host, and holding the tick's lock
        // across an ssh round trip would stall every other writer on the box.
        self.reap_leases(&mut report);
        report
    }

    /// Renew the remote home's stamp on every host this box has a live owner on - whether or not
    /// a job of that owner is open there. The open records are half the story: a session whose
    /// commands all ran in the foreground leaves none, and a stamp only a job renews ages past
    /// `idle_ttl + 1 h` while the session is still working, which the host reads as abandoned.
    fn renew_leases(
        &self,
        groups: &BTreeMap<Option<String>, Vec<ProcessRecord>>,
        report: &mut Tick,
    ) {
        let Some(leases) = &self.leases else {
            return;
        };
        let at = (self.now_ms)();
        let mut renew: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (host, recs) in groups {
            let Some(named) = host.as_deref() else {
                continue;
            };
            renew
                .entry(named.to_string())
                .or_default()
                .extend(recs.iter().map(|r| r.session.clone()));
        }
        for (host, sessions) in self.live_host_homes(at) {
            renew.entry(host).or_default().extend(sessions);
        }
        for (host, mut sessions) in renew {
            sessions.sort();
            sessions.dedup();
            report.renewed.extend(leases.renew(&host, &sessions, at));
        }
    }

    /// The hosts each owner this box still serves has a home on, once a minute: the owner row's
    /// own daemon answers whether the session is live here, and a `home` holding says which host
    /// it is working on. An owner whose daemon is gone renews nothing - its home is the host's to
    /// reap, which is what the lease is for.
    fn live_host_homes(&self, at: i64) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        {
            let mut last = self.lease_scan.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| at.saturating_sub(t) < letibot_tools::lifecycle::RENEW_MS) {
                return out;
            }
            *last = Some(at);
        }
        let places = letibot_tools::lifecycle::Places::here();
        let store = self.store.lock().expect("the supervisor's store");
        let live: Vec<String> = store
            .owners()
            .unwrap_or_default()
            .iter()
            .filter(|o| {
                !o.state.compute_gone()
                    && letibot_tools::lifecycle::daemon_state(o, &places) == Some(true)
            })
            .map(|o| o.id.clone())
            .collect();
        if live.is_empty() {
            return out;
        }
        for row in store.holdings().unwrap_or_default() {
            if row.kind != letibot_tools::lifecycle::REMOTE_HOME
                || row.state == letibot_tokencore::store::HoldingState::Gone
                || row.host.as_deref() == Some(places.box_id.as_str())
            {
                continue;
            }
            if !live.iter().any(|id| *id == row.owner_id) {
                continue;
            }
            let Some(host) = row.host.as_deref() else {
                continue;
            };
            out.entry(host.to_string())
                .or_default()
                .push(row.owner_id.clone());
        }
        out
    }

    /// The leases whose owner nobody serves, after the grace. See `crate::leases::due` for the
    /// rule and `leases::GRACE_MS` for why a restart is not an owner being gone. The decision
    /// is taken under the locks and the releasing is not
    fn reap_leases(&self, report: &mut Tick) {
        let Some(owner) = &self.owner else {
            return;
        };
        let at = (self.now_ms)();
        // An in-memory store has no path, so nothing could release through one. The honest answer
        // is to say so rather than to pretend the reaper ran. A split set's handle answers
        // `shared.db`, which is where every lease is - so this is that one file, not the set.
        let Some(store_at) = self
            .store
            .lock()
            .expect("the supervisor's store")
            .path()
            .map(|p| crate::config::StoreAt::File(p.to_path_buf()))
        else {
            return;
        };
        let mut seen = match self.lease_seen.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let due = {
            let store = self.store.lock().expect("the supervisor's store");
            let held = match store.held_leases() {
                Ok(v) => v,
                Err(e) => {
                    report
                        .errors
                        .push(format!("the leases could not be read: {e}"));
                    return;
                }
            };
            crate::leases::due(&held, &|s| owner.alive(s), &mut seen, at)
        };
        for session in &due {
            seen.remove(session);
        }
        drop(seen);
        // Now the locks are down. A release may run an ssh round trip, so it must not happen
        // with the tick's store lock held.
        for session in due {
            for line in crate::leases::release_session(&store_at, &session, "its owner was gone") {
                report.released.push(line);
            }
        }
    }

    /// Write one answer down, and say so rather than dropping it: a record nobody updated is checked
    /// again next tick, which is the safe half - but a write that fails on every tick is a supervisor
    /// doing nothing, and the log must say so.
    fn write(&self, report: &mut Tick, rec: &ProcessRecord, check: Check, why: Option<&str>) {
        if let Err(e) = self
            .store
            .lock()
            .expect("the supervisor's store")
            .check_process(&rec.session, &rec.handle, &check)
        {
            let said = match why {
                Some(w) => format!("{} ({}): {w}", rec.handle, e),
                None => format!("{}: {e}", rec.handle),
            };
            report.errors.push(said);
        }
    }

    /// A session is going: end every process it owns, on every host. The one rule worth
    /// repeating at the call site: a turn ending does not call this - a job started to outlive
    /// its turn is the whole of `background: true`.
    pub fn teardown_session(&self, session: &str, by: &str) -> Vec<ProcessRecord> {
        let open: Vec<ProcessRecord> = self
            .store
            .lock()
            .expect("the supervisor's store")
            .processes_of(session)
            .unwrap_or_default()
            .into_iter()
            // A restart's kept job is `detached` and open on purpose: it belongs to the daemon
            // that opens the session next, and this stop signalling it is what broke that promise.
            .filter(|r| r.state.is_open() && !r.state.is_kept())
            .collect();
        let at = (self.now_ms)();
        for rec in &open {
            // A teardown is not exempt from the operator's list: it is the path that ends the
            // most, so it is the one a never-touch check has to guard hardest.
            let killed = self
                .may_touch(rec)
                .and_then(|()| self.probe.kill(rec.host.as_deref(), rec, by));
            let written = match killed {
                Ok(()) => Check::new(ProcState::Stopped, at, 0, "teardown"),
                Err(why) => {
                    // Said, and not folded into `lost`. A teardown that refused is a different
                    // fact from a host that did not answer, and its sentence names the pattern and
                    // the file, which is the one thing the operator can act on.
                    eprintln!("  {} · {} was NOT ended: {why}", rec.session, rec.handle);
                    Check::new(ProcState::Lost, at, 0, "refused")
                }
            };
            let _ = self
                .store
                .lock()
                .expect("the supervisor's store")
                .check_process(session, &rec.handle, &written);
        }
        open
    }

    /// A daemon is starting: find out which of yesterday's processes are still there. One
    /// [`Supervisor::tick`], and the records it leaves open are the ones a session has to be
    /// re-attached to - the caller's half, since re-arming a watcher is the harness's.
    pub fn recover(&self) -> Tick {
        self.tick()
    }
}

/// The daemon's half of the tool crate's process book - where a `fanout` branch or a
/// `scenario` role is written into the supervisor's table. See [`book`].
pub use book::StoreBook;

/// The exit file a remote job's log implies, or `None` for a local job: `<jobs>/<id>.out` sits beside
/// `<jobs>/<id>.exit`, the job directory's own convention. Reading it out of the path keeps one field
/// where the shape is already written down.
fn exit_path_of(log_path: &str) -> Option<String> {
    let stem = log_path.strip_suffix(".out")?;
    Some(format!("{stem}.exit"))
}

/// What [`Supervisor::tick`] records as the cause of a deadline kill. The same string the tools'
/// own deadline watchdog writes (`exec::jobs::DEADLINE_KILL`), so a row read after either says one
/// thing.
pub fn expired_by() -> &'static str {
    "its deadline"
}

/// The clock a supervisor gets when nobody injected one: the tree's, in the `i64` a process row
/// stamps with.
fn now_ms() -> i64 {
    letibot_metrics::now_ms() as i64
}

/// Which process has this pid, and is it the one we recorded? There is one implementation
/// of this answer and it is not this file's `letibot_tools::exec::procs` reads a process
/// from `/proc` on Linux and from `libproc` on macOS and its `start` field is the half of a
pub fn identity_of(pid: u32) -> Option<String> {
    let p = letibot_tools::exec::procs::read(pid)?;
    Some(format!("start:{}", p.start))
}

/// Is `pid` still the process whose identity is `identity`? `None` when the question cannot
/// be asked of this identity at all - a remote record's `cmd:<marker>` is answered on the
/// far side by [`SshProbe`], never here, and a pid nobody can read is not evidence either
pub fn alive_with_identity(pid: u32, identity: &str) -> Option<bool> {
    let start: u64 = identity.strip_prefix("start:")?.parse().ok()?;
    Some(letibot_tools::exec::procs::alive(pid, start))
}

/// A pid is a number, and this is the box that can tell you which process has it - the
/// local half of the probe seam. One pass, no subprocess on Linux at all: eight running
/// builds are eight reads of `/proc/<pid>/stat`, not eight forks.
#[derive(Debug, Default)]
pub struct LocalProbe;

impl LocalProbe {
    pub fn new() -> LocalProbe {
        LocalProbe
    }
}

impl Probe for LocalProbe {
    fn check(&self, host: Option<&str>, wants: &[Want]) -> Checked {
        let started = Instant::now();
        if host.is_some() {
            // Asked of the wrong probe: `check` on a name is the dispatcher's business, and a local
            // probe told about a remote host must not answer `gone` for every job on it.
            return Checked::failed(
                "local",
                started.elapsed(),
                format!(
                    "a check of `{}` was handed to the local probe",
                    host.unwrap_or_default()
                ),
            );
        }
        let mut answers = Vec::with_capacity(wants.len());
        for w in wants {
            let state = match alive_with_identity(w.pid, &w.identity) {
                // The same process. Not "a process with this pid".
                Some(true) => Answer::Alive,
                // The pid is somebody else's now, or nothing is there. Either way the job this
                // record is about is no longer running, and this box has no exit status to give: the
                // child that could have reported one died with the daemon.
                _ => Answer::Ended {
                    state: ProcState::Dead,
                    exit: None,
                },
            };
            answers.push((w.handle.clone(), state));
        }
        Checked {
            how: "proc",
            took: started.elapsed(),
            answers,
            error: None,
        }
    }

    /// `TERM`, a second of grace, then `KILL` - the group when the record says the pid leads one
    /// the process alone otherwise. See the module header for why the group test is not optional.
    fn kill(&self, host: Option<&str>, rec: &ProcessRecord, by: &str) -> Result<(), String> {
        if host.is_some() {
            return Err(format!(
                "a kill of `{}` was handed to the local probe",
                host.unwrap_or_default()
            ));
        }
        let _ = by;
        signal(rec, "-TERM")?;
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            if alive_with_identity(rec.pid, &rec.identity) != Some(true) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        signal(rec, "-KILL")?;
        std::thread::sleep(Duration::from_millis(50));
        if alive_with_identity(rec.pid, &rec.identity) == Some(true) {
            return Err(format!(
                "pid {} is still there after TERM and KILL",
                rec.pid
            ));
        }
        Ok(())
    }
}

/// The one `kill` invocation, with the group rule.
fn signal(rec: &ProcessRecord, sig: &str) -> Result<(), String> {
    let target = match (rec.pgid, rec.pid) {
        // A group only when the pid really leads it: `kill -TERM -<pid>` on a non-leader signals
        // the caller's own group - the daemon's - which ends the harness instead of the job.
        (Some(pgid), pid) if pgid == pid && pgid != 0 => format!("-{pgid}"),
        _ => rec.pid.to_string(),
    };
    let out = std::process::Command::new("kill")
        .args([sig, &target])
        .output()
        .map_err(|e| format!("kill {sig} {target}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    // A kill that said `no such process` is a job that is already gone, which is what the caller
    // wanted; anything else is a refusal to report.
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if said.contains("No such process") || said.contains("no such process") {
        return Ok(());
    }
    Err(format!("kill {sig} {target}: {said}"))
}

/// One script, one connection, every job of one host - the remote half of the probe seam.
/// The runner is injected rather than built here: reaching a host is `rpc`'s business, and
/// a second spelling of ssh in this file would be a second policy.
pub struct SshProbe {
    run: Run,
}

/// How one host is reached - `(host, script) -> (what it said, its exit status)`, or why it could
/// not be reached at all. A named alias so the field, the constructor and the doc say one thing.
pub type Run = Arc<dyn Fn(&str, &str) -> Result<(String, i32), String> + Send + Sync>;

impl SshProbe {
    pub fn new(run: Run) -> SshProbe {
        SshProbe { run }
    }

    /// The script that answers for every job of one host, in one pass. Per job
    pub fn script(wants: &[Want]) -> String {
        let mut s = String::from("set +e\n");
        for w in wants {
            s.push_str(&format!("printf '%s\\t' {}\n", shell_word(&w.handle)));
            match &w.exit_path {
                Some(exit) => {
                    let e = shell_word(exit);
                    s.push_str(&format!(
                        "if [ -s {e} ]; then printf 'exit\\t%s\\n' \"$(cat {e})\"\n"
                    ));
                }
                None => {
                    // A record with no exit file is not a job directory's; the pid is all there is.
                    s.push_str("if false; then :\n");
                }
            }
            s.push_str(&format!(
                "elif ps -p {pid} -o command= 2>/dev/null | grep -qF -- {marker}; then \
                 printf 'alive\\n'\nelse printf 'gone\\n'; fi\n",
                pid = w.pid,
                marker = shell_word(&marker_of(&w.identity)),
            ));
        }
        s
    }

    /// The answers out of the script's output. A line this build cannot read is skipped rather than
    /// guessed at: the handle has no answer, and the tick says so for that one record.
    pub fn parse(said: &str) -> Vec<(String, Answer)> {
        let mut out = Vec::new();
        for line in said.lines() {
            let mut f = line.split('\t');
            let (Some(handle), Some(word)) = (f.next(), f.next()) else {
                continue;
            };
            let handle = handle.trim();
            if handle.is_empty() {
                continue;
            }
            let answer = match word.trim() {
                "alive" => Answer::Alive,
                "gone" => Answer::Ended {
                    state: ProcState::Dead,
                    exit: None,
                },
                "exit" => {
                    let code = f.next().map(str::trim).and_then(|c| c.parse::<i32>().ok());
                    Answer::Ended {
                        state: ProcState::Done,
                        exit: code,
                    }
                }
                _ => continue,
            };
            out.push((handle.to_string(), answer));
        }
        out
    }
}

impl Probe for SshProbe {
    fn check(&self, host: Option<&str>, wants: &[Want]) -> Checked {
        let started = Instant::now();
        let Some(host) = host else {
            return Checked::failed(
                "ssh",
                started.elapsed(),
                "the ssh probe was handed a local job",
            );
        };
        if wants.is_empty() {
            return Checked {
                how: "ssh",
                took: started.elapsed(),
                answers: Vec::new(),
                error: None,
            };
        }
        match (self.run)(host, &SshProbe::script(wants)) {
            // A non-zero exit is not an error here. The script's own `ps`/`grep` fail on purpose
            // for a job that is gone, and the last of them decides the shell's status - which is why
            // the answers are read out of the output and never out of the status.
            Ok((said, _)) => Checked {
                how: "ssh",
                took: started.elapsed(),
                answers: SshProbe::parse(&said),
                error: None,
            },
            Err(e) => Checked::failed(
                "ssh",
                started.elapsed(),
                format!("`{host}` could not be reached: {e}"),
            ),
        }
    }

    fn kill(&self, host: Option<&str>, rec: &ProcessRecord, by: &str) -> Result<(), String> {
        let Some(host) = host else {
            return Err("the ssh probe was handed a local job".to_string());
        };
        let pid = rec.pid;
        let _ = by;
        // The same group rule as the local path, asked on the far side: `ps -o pgid=`.
        let script = format!(
            "g=$(ps -p {pid} -o pgid= 2>/dev/null | tr -d ' ')\n\
             if [ \"$g\" = \"{pid}\" ]; then kill -TERM -{pid}; else kill -TERM {pid}; fi\n\
             sleep 1\n\
             if ps -p {pid} -o command= >/dev/null 2>&1; then \
             if [ \"$g\" = \"{pid}\" ]; then kill -KILL -{pid}; else kill -KILL {pid}; fi; fi\n\
             echo done\n"
        );
        match (self.run)(host, &script) {
            // The script says the kill was attempted; whether the process is gone is the next tick's
            // question, and reading it here would be a second, slower check.
            Ok((_, 0)) => Ok(()),
            Ok((_, code)) => Err(format!("ending it on `{host}` exited {code}")),
            Err(e) => Err(format!("`{host}` could not be reached: {e}")),
        }
    }
}

/// The marker inside a remote record's identity - `cmd:<the command's own words>`, or the whole
/// string for a record written before the marker convention, which is the honest reading of a field
/// this build did not write.
fn marker_of(identity: &str) -> String {
    identity
        .strip_prefix("cmd:")
        .unwrap_or(identity)
        .to_string()
}

static SUPERVISOR: std::sync::OnceLock<Arc<Supervisor>> = std::sync::OnceLock::new();

/// Is anyone still working in this session? - the one question the lease reaper asks, and
/// the one answer only the daemon has. A seam rather than a `Registry` field: the
/// supervisor needs one bit per name, and a test's answer is a closure.
pub trait Owner: Send + Sync {
    /// `true` when this daemon serves the session - its harness is open, or a court holds it.
    /// `false` is not yet *gone*: see `leases::GRACE_MS` for why the reaper waits.
    fn alive(&self, session: &str) -> bool;
}

/// The daemon's answer, over the registry: a session is alive while this process holds it.
pub struct RegistryOwner(pub Arc<letibot_sessionlog::Registry>);

impl Owner for RegistryOwner {
    fn alive(&self, session: &str) -> bool {
        self.0.holds(session)
    }
}

/// End every process a session owns, on every host - what a session's close and the
/// daemon's own stop do, in one place, and `0` when this process has no supervisor (a
/// one-shot run, a test).
pub fn teardown_session(session: &str, by: &str) -> usize {
    match SUPERVISOR.get() {
        Some(sup) => sup.teardown_session(session, by).len(),
        None => 0,
    }
}

/// The supervisor this process has, if it has one - read by a test and by nothing in production.
pub fn running() -> Option<Arc<Supervisor>> {
    SUPERVISOR.get().cloned()
}

/// One shell word, single-quoted, with the `'\''` escape - a command is arbitrary text and half of
/// what it contains is quotes.
fn shell_word(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// The probe a daemon runs: this box's processes here, a host's over the one ssh policy the
/// tree has.
pub struct HostProbe {
    local: LocalProbe,
    /// One connection per host, opened on first use and cached: `Ssh::connect` is where the identity
    /// file and the host key are refused, and paying that per tick would be paying a refusal that has
    /// not changed.
    ssh: std::sync::Mutex<std::collections::HashMap<String, Arc<SshProbe>>>,
}

impl HostProbe {
    pub fn new() -> HostProbe {
        HostProbe {
            local: LocalProbe,
            ssh: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// The ssh probe for one host, or the refusal that says why this machine cannot be reached -
    /// which the tick turns into `lost` for every job of it, rather than into eight dead ones.
    fn for_host(&self, host: &str) -> Result<Arc<SshProbe>, String> {
        if let Some(p) = self.ssh.lock().expect("ssh probes").get(host) {
            return Ok(Arc::clone(p));
        }
        let hosts = letibot_tools::remote::Hosts::load();
        let named = hosts
            .get(host)
            .ok_or_else(|| hosts.refusal(host))
            .cloned()?;
        let ssh = letibot_tools::remote::Ssh::connect(
            named,
            None,
            letibot_tools::remote::Paths::from_env(),
        )?;
        let probe = Arc::new(SshProbe::new(Arc::new(
            move |_host: &str, script: &str| match ssh.sh_once("checking a job", script) {
                Ok((said, _, code)) => Ok((said, code)),
                Err(e) => Err(e.to_string()),
            },
        )));
        self.ssh
            .lock()
            .expect("ssh probes")
            .insert(host.to_string(), Arc::clone(&probe));
        Ok(probe)
    }
}

impl Default for HostProbe {
    fn default() -> HostProbe {
        HostProbe::new()
    }
}

impl Probe for HostProbe {
    fn check(&self, host: Option<&str>, wants: &[Want]) -> Checked {
        match host {
            None => self.local.check(None, wants),
            Some(h) => match self.for_host(h) {
                Ok(probe) => probe.check(Some(h), wants),
                Err(why) => Checked::failed("ssh", Duration::ZERO, why),
            },
        }
    }

    fn kill(&self, host: Option<&str>, rec: &ProcessRecord, by: &str) -> Result<(), String> {
        match host {
            None => self.local.kill(None, rec, by),
            Some(h) => self.for_host(h)?.kill(Some(h), rec, by),
        }
    }
}

/// Start the supervisor as the daemon's own thread - after [`crate::vm_reap::spawn`] and
/// for its reason: its own thread, its own clock, and no session's work waiting on it. The
/// first tick IS the recovery.
pub fn spawn(
    store_at: Option<impl Into<crate::config::StoreAt>>,
    registry: Arc<letibot_sessionlog::Registry>,
) {
    let Some(at) = store_at.map(Into::into) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("supervisor".into())
        .spawn(move || {
            // The daemon's own start, so a fresh data directory's two files are made here.
            let Ok(store) = at.open() else {
                eprintln!("  supervisor: the store did not open; no process is supervised");
                return;
            };
            // The lease renewal a tick runs on another machine, over the same hands the reap pass
            // uses: a placement's `owner.json` there is renewed once a minute, so that host's own
            // reaper can tell a live home box from one that stopped.
            let hands: Arc<dyn letibot_tools::lifecycle::Hands> =
                Arc::new(letibot_tools::lifecycle::BoxHands::new());
            let leases: Arc<dyn letibot_tools::lifecycle::RemoteLeases> = Arc::new(
                letibot_tools::lifecycle::LeaseRenewer::for_this_box(hands),
            );
            let sup = Arc::new(
                Supervisor::with_clock(
                    Arc::new(std::sync::Mutex::new(store)),
                    Arc::new(HostProbe::new()),
                    Box::new(now_ms),
                )
                .with_owner(Arc::new(RegistryOwner(Arc::clone(&registry))))
                .with_leases(leases),
            );
            let _ = SUPERVISOR.set(Arc::clone(&sup));
            loop {
                let tick = sup.tick();
                // Said only when something happened: a tick that found eight jobs still running
                // is silence, and a log that said so every second would bury the one line that
                // matters.
                if !tick.ended.is_empty()
                    || !tick.expired.is_empty()
                    || !tick.lost.is_empty()
                    || !tick.errors.is_empty()
                    || !tick.released.is_empty()
                    || !tick.renewed.is_empty()
                {
                    eprintln!(
                        "  supervisor: {} host(s), {} running, ended {:?}, expired {:?}, lost {:?}{}{}{}",
                        tick.hosts,
                        tick.running,
                        tick.ended,
                        tick.expired,
                        tick.lost,
                        if tick.errors.is_empty() {
                            String::new()
                        } else {
                            format!(", errors {:?}", tick.errors)
                        },
                        if tick.released.is_empty() {
                            String::new()
                        } else {
                            format!(", released {:?}", tick.released)
                        },
                        if tick.renewed.is_empty() {
                            String::new()
                        } else {
                            format!(", leases not renewed {:?}", tick.renewed)
                        }
                    );
                }
                let until = Instant::now() + TICK;
                while Instant::now() < until {
                    if registry.is_closing() || registry.is_closed() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
}

#[cfg(test)]
mod tests;

/// Where a fanout's and a scenario's processes are written down - the daemon's half of
/// `letibot_tools::fleet::ProcessBook`: the same table and the same supervisor, one writer further
/// out.
mod book;
