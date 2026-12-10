//! Monitors: a condition watched across turns, which wakes the model when it fires.
//! A monitor keys on a handle, a cgroup, a path, a port or a (pid, start time), never on a
//! string matched against processes, so no spelling of a command can match the poller itself.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::jobs::{Job, JobId};
use super::plugin_condition::PluginConditions;
use super::scope::ScopeId;

/// The longest a monitor may live without being renewed: a TTL the caller chooses is a bound
/// only if there is a bound on the choice.
pub const MAX_TTL: Duration = Duration::from_secs(3600);
/// What a monitor gets when nobody said: long enough for a build, short enough that a forgotten
/// one is gone before anybody has to decide about it.
pub const DEFAULT_TTL: Duration = Duration::from_secs(300);
/// How often the poller looks. Unhurried on purpose: a monitor exists because nobody is waiting
/// on it this instant.
const TICK: Duration = Duration::from_millis(250);
/// How often an `until: true` command is re-run when the call names no `every_s` (R511). The same
/// twenty seconds the loop this tool's own refusal suggests sleeps: one cadence, one sentence.
pub const UNTIL_EVERY: Duration = Duration::from_secs(20);
/// The shortest interval an `until: true` command may be re-run at: every attempt is a process,
/// and a remote `test -f` is a connection.
pub const UNTIL_EVERY_MIN: Duration = Duration::from_secs(5);
/// The pace a monitor may speak at besides its TTL: one ring a window. A condition that holds every
/// tick would otherwise spend a turn a tick. Thirty seconds is far below any TTL, and below the 60 s
/// a foreground command runs before the runtime promotes it to the background
/// ([`crate::builtins::bash::SLOW_FOREGROUND`]), so a ring never races that promotion.
pub const FIRING_RATE: Duration = Duration::from_secs(30);

/// What a monitor watches. The built-in conditions are the first-class, listable
/// ones; [`Watch::Custom`] carries a caller-supplied [`Condition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Watch {
    /// A job leaving `Running`. Keyed on the handle the model already holds.
    Job(JobId),
    /// A scope's cgroup emptying. Keyed on the cgroup, a question no waiter can match itself
    /// with.
    Scope(ScopeId),
    /// A path appearing, vanishing, or changing size or mtime.
    Path(PathBuf),
    /// A loopback TCP port reaching the wanted state. The absent host argument is what keeps
    /// this out of network access.
    Port { port: u16, want: PortState },
    /// A caller-supplied condition: a timer, a command, a log tail, a flowy watcher. The open
    /// seam, where everything that is not built in lives.
    Custom(CustomWatch),
}

/// A [`Watch::Custom`], behind an `Arc` so the enum stays `Clone`. Two of them are equal iff
/// they are the same condition object.
#[derive(Clone)]
pub struct CustomWatch(pub Arc<dyn Condition>);

impl std::fmt::Debug for CustomWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Custom({})", self.0.describe())
    }
}

impl PartialEq for CustomWatch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CustomWatch {}

/// A condition a monitor watches: the open seam where a flowy watcher, a log tail or a health
/// check lives. Evaluation is poll-based unless the condition can signal, in which case it
/// overrides [`Condition::wait`] and the runner blocks.
pub trait Condition: Send + Sync {
    /// Evaluate now. `Some(why)` when the condition is met, `None` otherwise.
    fn met(&self) -> Option<String>;

    /// Why the condition could not be evaluated at all, or `None` when it could be looked at.
    /// A look that cannot happen is not the condition happening, and the two must never
    /// collapse into one sentence: a watch whose command never ran read as news about what it
    /// watched.
    fn broke(&self) -> Option<String> {
        None
    }

    /// How the runner waits before the next evaluation: `Block` when the condition can signal,
    /// `Sleep` when it must poll. Defaults to polling on [`TICK`].
    fn wait(&self) -> Wait {
        Wait::Sleep(TICK)
    }

    /// Reset after a firing, so a continuous monitor watches for the next occurrence. Default:
    /// stateless, re-evaluated as-is.
    fn rearm(&self) {}

    /// One line for a listing.
    fn describe(&self) -> String;

    /// Called once at declaration with a signal the condition pings when it changes, so the
    /// poller wakes at once rather than on [`TICK`]. The default does nothing; `self: Arc<Self>`
    /// lets an implementation move itself into a notifier thread.
    fn install(self: Arc<Self>, _signal: Arc<dyn Fn() + Send + Sync>) {}

    /// This condition's own cap on how long it may watch, when it is not [`MAX_TTL`]: a pull
    /// request's review takes days. `None` is the ordinary cap.
    fn max_ttl(&self) -> Option<Duration> {
        None
    }

    /// The GitHub pull request or issue this watches, and for what, so a second watch on the
    /// same one can be refused in favour of one watch for all of it. `None` for everything else.
    fn github(&self) -> Option<(String, Vec<String>)> {
        None
    }
}

/// How a runner waits before the next evaluation.
#[derive(Debug, Clone, Copy)]
pub enum Wait {
    /// Block up to the deadline; the condition wakes the runner (push).
    Block(Duration),
    /// Sleep this long and evaluate again (poll).
    Sleep(Duration),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortState {
    Listening,
    Closed,
}

impl PortState {
    pub fn as_str(&self) -> &'static str {
        match self {
            PortState::Listening => "listening",
            PortState::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<PortState> {
        match s {
            "listening" | "listen" | "up" => Some(PortState::Listening),
            "closed" | "gone" | "down" => Some(PortState::Closed),
            _ => None,
        }
    }

    /// The other state, for a continuous port monitor that alternates.
    pub fn flip(self) -> PortState {
        match self {
            PortState::Listening => PortState::Closed,
            PortState::Closed => PortState::Listening,
        }
    }
}

impl Watch {
    /// What a listing calls this, in words that name the handle rather than the
    /// condition - because the handle is what a reader needs to go look.
    pub fn describe(&self) -> String {
        match self {
            Watch::Job(id) => format!("job `{id}` leaving the running state"),
            Watch::Scope(s) => format!("scope `{s}` emptying"),
            Watch::Path(p) => format!("path `{}` changing", p.display()),
            Watch::Port { port, want } => {
                format!("loopback port {port} becoming {}", want.as_str())
            }
            Watch::Custom(c) => c.0.describe(),
        }
    }

    /// The GitHub target and conditions of this watch, when it is one ([`Condition::github`]).
    pub fn github(&self) -> Option<(String, Vec<String>)> {
        match self {
            Watch::Custom(c) => c.0.github(),
            _ => None,
        }
    }

    /// The longest this watch may live - [`MAX_TTL`], or its condition's own cap.
    pub fn max_ttl(&self) -> Duration {
        match self {
            Watch::Custom(c) => c.0.max_ttl().unwrap_or(MAX_TTL),
            _ => MAX_TTL,
        }
    }
}

/// How a monitor ended. Five endings, and they never collapse: [`Fired::Expired`] is not a
/// firing, because a monitor whose TTL passed learned nothing about the world, and
/// [`Fired::Broke`] is not one either, because a command that would not run says nothing
/// about the thing it was watching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fired {
    /// The condition happened, and `why` says what changed rather than that something did.
    Fired {
        why: String,
        at: SystemTime,
        after: Duration,
    },
    /// The TTL passed and the condition never happened. Carries what the last
    /// look actually saw, so the absence is a measurement rather than a silence.
    Expired { after: Duration, last_seen: String },
    /// Somebody retired it by name.
    Cancelled { by: String, after: Duration },
    /// Its owning scope ended, so it went with it. This is the reaping half
    /// of the reaping rule applied to watchers: a monitor whose owner is gone is not something
    /// anybody is coming back for.
    OwnerEnded { scope: ScopeId, after: Duration },
    /// The condition could not be evaluated at all - the command would not start, or the shell
    /// that ran it could not find the program. Measured: a watch on a remote build exited 127
    /// twice and read as a firing, so the news was "your build finished" about a command that
    /// never ran. This is that fact instead, and it ends the watch because no later look would
    /// learn anything.
    Broke { why: String, after: Duration },
}

impl Fired {
    /// Did the thing being watched actually happen? Four of the five endings are ways a
    /// monitor stopped existing, and only one of them is an answer about the world.
    pub fn happened(&self) -> bool {
        matches!(self, Fired::Fired { .. })
    }

    pub fn word(&self) -> String {
        match self {
            Fired::Fired { why, after, .. } => {
                format!("FIRED after {:.1}s — {why}", after.as_secs_f32())
            }
            Fired::Broke { why, after } => format!(
                "could not be run after {:.1}s WITHOUT firing — {why}",
                after.as_secs_f32()
            ),
            Fired::Expired { after, last_seen } => format!(
                "expired after {:.0}s WITHOUT firing; at the last look, {last_seen}",
                after.as_secs_f32()
            ),
            Fired::Cancelled { by, after } => {
                format!("retired by {by} after {:.0}s", after.as_secs_f32())
            }
            Fired::OwnerEnded { scope, after } => format!(
                "its owner `{scope}` ended after {:.0}s, so it was retired with it",
                after.as_secs_f32()
            ),
        }
    }
}

/// One declared watch.
#[derive(Debug)]
pub struct Monitor {
    /// The name is the caller's, and it is the identity that enforces one waiter per
    /// name.
    pub name: String,
    /// Who owns its lifetime. There is no constructor without one:
    /// *no monitor without an owner*, as a type rather than as a
    /// convention.
    pub owner: ScopeId,
    pub watch: Watch,
    /// Attribution. A watcher nobody can trace to a declarer is the invisible
    /// one, and *"an invisible watcher is an unreapable one."*
    pub declared_by: String,
    pub created: SystemTime,
    started: Instant,
    /// Bounded, and renewed only by somebody asking. Behind the lock because a
    /// renewal moves it.
    deadline: Mutex<Instant>,
    ttl: Mutex<Duration>,
    probe: Probe,
    /// Presence before absence: a [`Watch::Scope`] must be seen holding something before an
    /// empty one means anything, or an empty cgroup at t=0 reads as a finish rather than as a
    /// boot window. Unused by the other probes, which have no such ambiguity.
    seen_populated: AtomicBool,
    /// Continuous rather than one-shot: it re-arms after a firing and lives until its TTL or
    /// an explicit retire, so a watcher does not die between firings.
    repeat: bool,
}

/// What the daemon is told about an ending (R458): one call per settled watch, from every
/// settling path. A name of its own so the field and the setter spell it once.
pub type SettleSink = Arc<dyn Fn(&Firing) + Send + Sync>;

/// One firing of a monitor: a message in the stream the harness wakes on. Recorded apart
/// from the live [`Monitor`] so a continuous monitor's firings are events, not a shared cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Firing {
    pub name: String,
    /// The condition, described.
    pub watch: String,
    pub declared_by: String,
    pub fired: Fired,
    pub at: SystemTime,
}

/// The resolved thing a monitor looks at each tick, holding live handles. A job monitor keeps
/// the `Arc<Job>` it was declared against rather than looking the id up every tick, because a
/// reused id would silently re-target the watch.
enum Probe {
    Job(Arc<Job>),
    Scope(ScopeId),
    Path {
        path: PathBuf,
        /// Behind a lock so a continuous monitor can re-baseline at the new
        /// state after each firing.
        baseline: Mutex<PathFacts>,
    },
    Port {
        port: u16,
        /// Behind a lock so a continuous monitor can flip its target after firing.
        want: Mutex<PortState>,
    },
    Custom(Arc<dyn Condition>),
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Probe")
    }
}

/// What a path looked like when the monitor was declared. The baseline - a
/// path monitor with no baseline could only report existence, and "it changed"
/// is the question people actually have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PathFacts {
    exists: bool,
    len: u64,
    mtime: Option<SystemTime>,
}

impl PathFacts {
    fn read(p: &Path) -> PathFacts {
        match std::fs::metadata(p) {
            Ok(m) => PathFacts {
                exists: true,
                len: m.len(),
                mtime: m.modified().ok(),
            },
            Err(_) => PathFacts {
                exists: false,
                len: 0,
                mtime: None,
            },
        }
    }

    /// What changed, in a sentence, or `None` if nothing did.
    fn changed_from(&self, base: &PathFacts) -> Option<String> {
        if self.exists != base.exists {
            return Some(if self.exists {
                "it now exists; it did not when the monitor was declared".into()
            } else {
                "it is gone; it existed when the monitor was declared".into()
            });
        }
        if !self.exists {
            return None;
        }
        if self.len != base.len {
            return Some(format!(
                "its size went from {} to {} bytes",
                base.len, self.len
            ));
        }
        if self.mtime != base.mtime {
            return Some("its modification time moved".into());
        }
        None
    }

    fn describe(&self) -> String {
        if !self.exists {
            return "it does not exist".into();
        }
        format!("it exists and is {} bytes", self.len)
    }
}

impl Monitor {
    pub fn ttl(&self) -> Duration {
        *self.ttl.lock().expect("monitor ttl")
    }

    /// How long before the TTL takes it. A monitor is live until it expires,
    /// retires or its owner ends; `remaining` is the TTL countdown.
    pub fn remaining(&self) -> Option<Duration> {
        let d = *self.deadline.lock().expect("monitor deadline");
        Some(d.saturating_duration_since(Instant::now()))
    }

    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    /// Continuous: it re-arms after each firing rather than settling.
    pub fn repeats(&self) -> bool {
        self.repeat
    }

    /// The other half: an explicit renewal. Nothing renews a
    /// monitor by looking at it, because a monitor that lives as long as somebody
    /// keeps listing it is a monitor with no bound.
    fn renew(&self, ttl: Duration) {
        *self.ttl.lock().expect("monitor ttl") = ttl;
        *self.deadline.lock().expect("monitor deadline") = Instant::now() + ttl;
    }

    /// One firing event for this monitor, carrying the ending and the attribution.
    fn firing(&self, fired: Fired) -> Firing {
        Firing {
            name: self.name.clone(),
            watch: self.watch.describe(),
            declared_by: self.declared_by.clone(),
            fired,
            at: SystemTime::now(),
        }
    }

    /// One look. `Some(why)` when the condition has happened.
    fn look(&self) -> Option<String> {
        match &self.probe {
            Probe::Job(job) => {
                let st = job.state();
                if st.is_running() {
                    return None;
                }
                // The state, not "it is gone": `exited 0`, `killed by job_kill` and
                // `not run (could not join its scope)` are three different things, and
                // flattening them reports the fact this probe exists to distinguish.
                Some(format!(
                    "`{}` {} after {:.1}s",
                    job.id,
                    st.word(),
                    job.elapsed().as_secs_f32()
                ))
            }
            Probe::Scope(s) => {
                // Presence, then absence: a scope directory that is gone has ended, and one
                // that exists and holds nothing must have been seen holding something first,
                // or a boot window reads as a finish.
                if std::fs::metadata(&s.path).is_err() {
                    return Some(format!("`{s}` no longer exists — the scope ended"));
                }
                if !super::scope::populated_at(&s.path) {
                    if !self.seen_populated.load(Ordering::Relaxed) {
                        return None;
                    }
                    return Some(format!(
                        "`{s}` held at least one process while this monitor was \
                         watching, and now holds none"
                    ));
                }
                self.seen_populated.store(true, Ordering::Relaxed);
                None
            }
            Probe::Path { path, baseline } => PathFacts::read(path)
                .changed_from(&baseline.lock().expect("path baseline"))
                .map(|w| format!("`{}`: {w}", path.display())),
            Probe::Port { port, want } => {
                let want = *want.lock().expect("port want");
                let now = if super::host::port_is_listening(*port) {
                    PortState::Listening
                } else {
                    PortState::Closed
                };
                (now == want).then(|| format!("loopback port {port} is {}", want.as_str()))
            }
            Probe::Custom(c) => c.met(),
        }
    }

    /// Why the probe could not be looked at at all. Only a condition that RUNS something can be
    /// in this state; every other probe reads the machine, and a read that fails is a look that
    /// saw nothing rather than a watch that broke.
    fn broke(&self) -> Option<String> {
        match &self.probe {
            Probe::Custom(c) => c.broke(),
            _ => None,
        }
    }

    /// What the last look saw, for an expiry that has to say something.
    fn last_seen(&self) -> String {
        match &self.probe {
            Probe::Job(job) => format!("`{}` was {}", job.id, job.state().word()),
            Probe::Scope(s) => {
                if std::fs::metadata(&s.path).is_err() {
                    format!("`{s}` did not exist")
                } else if super::scope::populated_at(&s.path) {
                    format!("`{s}` still held at least one process")
                } else {
                    format!("`{s}` was empty and had never been seen populated")
                }
            }
            Probe::Path { path, .. } => {
                format!("`{}`: {}", path.display(), PathFacts::read(path).describe())
            }
            Probe::Port { port, .. } => format!(
                "loopback port {port} was {}",
                if super::host::port_is_listening(*port) {
                    "listening"
                } else {
                    "not listening"
                }
            ),
            Probe::Custom(c) => format!("the condition `{}` was not met", c.describe()),
        }
    }
}

/// A scope watch's presence flag, kept out of the struct literal above so the
/// field order reads.
impl Monitor {
    fn new(
        name: String,
        owner: ScopeId,
        watch: Watch,
        probe: Probe,
        declared_by: String,
        ttl: Duration,
        repeat: bool,
    ) -> Monitor {
        Monitor {
            name,
            owner,
            watch,
            declared_by,
            created: SystemTime::now(),
            started: Instant::now(),
            deadline: Mutex::new(Instant::now() + ttl),
            ttl: Mutex::new(ttl),
            probe,
            seen_populated: AtomicBool::new(false),
            repeat,
        }
    }

    /// Re-arm in place after a firing: the path is re-read at its new state, the port's
    /// target flips, a custom condition re-arms itself. A job or a scope is terminal and has
    /// no next occurrence.
    fn rearm(&self) {
        match &self.probe {
            Probe::Path { path, baseline } => {
                *baseline.lock().expect("path baseline") = PathFacts::read(path);
            }
            Probe::Port { want, .. } => {
                let flip = want.lock().expect("port want").flip();
                *want.lock().expect("port want") = flip;
            }
            Probe::Custom(c) => c.rearm(),
            Probe::Job(_) | Probe::Scope(_) => {}
        }
    }
}

/// Why a monitor was not declared. Every variant hands over what the retry needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorError {
    /// One waiter per name, and the fleet's own words:
    /// *two processes under one reader means the roster shows a seat attached
    /// while the real one hears nothing.*
    NameTaken {
        name: String,
        watching: String,
        owner: ScopeId,
        declared_by: String,
        age: Duration,
    },
    /// The TTL asked for is past the cap.
    Unbounded { asked: Duration, cap: Duration },
    /// The job named is not one this session started. The tool layer resolves a
    /// job before it gets here and supplies the listing, so this is the
    /// defensive path rather than the one a model sees.
    NoSuchJob { name: String },
    /// Renew or retire named something that is not watching.
    NoSuchMonitor { name: String, live: Vec<String> },
}

impl std::fmt::Display for MonitorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MonitorError::NameTaken {
                name,
                watching,
                owner,
                declared_by,
                age,
            } => write!(
                f,
                "a monitor called `{name}` is already watching {watching}. It was \
                 declared by {declared_by} {:.0}s ago and is owned by `{owner}`. \
                 NOTHING was declared and the existing one is untouched — one waiter \
                 per name is the rule, because two watchers under one name means a \
                 listing shows the name attached while one of them hears nothing. \
                 Either use a different `name`, or retire this one with \
                 action=\"retire\" first.",
                age.as_secs_f32()
            ),
            MonitorError::Unbounded { asked, cap } => write!(
                f,
                "a ttl of {:.0}s is past the cap of {:.0}s, so nothing was declared. \
                 A monitor is bounded so that one whose reason has passed dies \
                 without anybody remembering it; a ttl nobody caps is not a bound. \
                 Ask for {:.0}s or less, and renew it with action=\"renew\" if the \
                 reason is still live.",
                asked.as_secs_f32(),
                cap.as_secs_f32(),
                cap.as_secs_f32()
            ),
            MonitorError::NoSuchJob { name } => write!(
                f,
                "no job called `{name}`, so nothing was declared. `job_list` shows the \
                 jobs this session has started; monitor one of those ids."
            ),
            MonitorError::NoSuchMonitor { name, live } => {
                if live.is_empty() {
                    write!(
                        f,
                        "no monitor called `{name}`, and nothing is watching right now \
                         — so there is nothing to look in. `job_list` shows what has \
                         already settled and why."
                    )
                } else {
                    write!(
                        f,
                        "no monitor called `{name}`. Watching right now: {}.",
                        live.join(", ")
                    )
                }
            }
        }
    }
}

impl std::error::Error for MonitorError {}

/// Every monitor this session has, and the one thread that looks at them. A monitor this does
/// not hold cannot be declared, so no monitor is missing from a listing.
#[derive(Default)]
pub struct Monitors {
    inner: Mutex<Registry>,
    /// Woken when a monitor settles. This is the wake seam - see
    /// [`Monitors::wait_for_any`].
    settled: Condvar,
    /// Woken by a blockable condition (push) so the poller re-polls immediately
    /// instead of waiting out [`TICK`]. Guarded by [`Monitors::wake_guard`].
    wake: Condvar,
    wake_guard: Mutex<()>,
    /// The plugin conditions this session may arm, wired by the daemon. `None` in a test or a
    /// daemon that serves no plugins.
    plugins: Mutex<Option<Arc<dyn PluginConditions>>>,
    /// Told about every ENDING, once the registry lock is dropped: the daemon's one chance to
    /// write down that a watch is over (its row in the store, so a restart cannot re-arm it -
    /// R458, mac1 #4224). `None` in a test or a daemon with no store to write to.
    settle_sink: Mutex<Option<SettleSink>>,
}

#[derive(Debug, Default)]
struct Registry {
    /// Ordered by name so a listing is stable across calls; an unstable listing
    /// re-renders differently every turn and costs the prefix cache.
    live: BTreeMap<String, Arc<Monitor>>,
    /// The stream of firings, kept so that "why did it fire" survives the firing. A
    /// record that is deleted at the moment it becomes interesting is not a record.
    /// A continuous monitor appends one entry per firing without leaving `live`.
    events: Vec<Firing>,
    /// Whether the poller thread is running. Not a handle: the thread exits on
    /// its own when nothing is watching, and holding a `JoinHandle` for a thread
    /// nobody joins is bookkeeping that can only go stale.
    polling: bool,
}

impl std::fmt::Debug for Monitors {
    /// Not derived, because the plugin seam is a `dyn` trait with no `Debug` - and a listing that
    /// printed it would be printing the daemon's wiring rather than a monitor.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitors")
            .field("registry", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Monitors {
    /// The plugin conditions this session may arm, once the daemon has wired them. A field
    /// rather than a parameter because it is a fact only the host it opened inside can answer;
    /// `None` refuses a `plugin` monitor by name instead of declaring one nobody polls.
    pub fn plugin_conditions(&self) -> Option<Arc<dyn PluginConditions>> {
        self.plugins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Wire the seam. Idempotent: a daemon that opens a session twice wires the same one.
    pub fn set_plugin_conditions(&self, conditions: Arc<dyn PluginConditions>) {
        *self.plugins.lock().unwrap_or_else(|e| e.into_inner()) = Some(conditions);
    }

    pub fn new() -> Monitors {
        Monitors {
            inner: Mutex::new(Registry::default()),
            settled: Condvar::new(),
            wake: Condvar::new(),
            wake_guard: Mutex::new(()),
            plugins: Mutex::new(None),
            settle_sink: Mutex::new(None),
        }
    }

    /// Wire the daemon's record of an ENDING. Held as a hook because this crate has no store:
    /// the daemon hands over a closure that closes the monitor's row, so a watch that is over
    /// leaves the restore set at the moment it stops watching, and not at the next restart.
    /// Called from every settling path, without the registry lock (the hook reads `get`).
    pub fn set_settle_sink(&self, sink: SettleSink) {
        *self.settle_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// One settling batch: tell the sink (if any), then wake the waiters. The caller has
    /// already dropped the registry lock, because the hook may read it back through `get`.
    fn announce(&self, fired: &[Firing]) {
        if fired.is_empty() {
            return;
        }
        let sink = self
            .settle_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sink) = sink {
            for f in fired {
                sink(f);
            }
        }
        self.settled.notify_all();
    }

    /// Push: a blockable condition calls this when it changes, so the poller
    /// wakes now rather than on the next [`TICK`]. Cheap and idempotent - a wake
    /// with nothing new to look at costs one re-poll.
    pub fn signal(&self) {
        self.wake.notify_all();
    }

    /// The signal a [`Condition::install`] gets: a `'static` closure that pings this
    /// registry's poller.
    fn signal_fn(self: &Arc<Self>) -> Arc<dyn Fn() + Send + Sync> {
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(me) = weak.upgrade() {
                me.signal();
            }
        })
    }

    /// Declare a watch, refusing rather than replacing when the name is taken. `job` is the
    /// live handle rather than an id, so a monitor cannot be declared against a job that does
    /// not exist; `repeat` makes it continuous.
    #[allow(clippy::too_many_arguments)] // a watch is declared in one call; a builder would hide which half is optional
    pub fn declare(
        self: &Arc<Self>,
        name: &str,
        owner: ScopeId,
        watch: Watch,
        job: Option<Arc<Job>>,
        declared_by: &str,
        ttl: Duration,
        repeat: bool,
    ) -> Result<Arc<Monitor>, Box<MonitorError>> {
        let cap = watch.max_ttl();
        if ttl > cap {
            return Err(Box::new(MonitorError::Unbounded { asked: ttl, cap }));
        }
        let probe = match (&watch, job) {
            (Watch::Job(_), Some(j)) => Probe::Job(j),
            (Watch::Job(id), None) => {
                return Err(Box::new(MonitorError::NoSuchJob { name: id.0.clone() }));
            }
            (Watch::Scope(s), _) => Probe::Scope(s.clone()),
            (Watch::Path(p), _) => Probe::Path {
                path: p.clone(),
                // The baseline is read HERE, at declaration, and not at the first
                // tick: a baseline read a quarter-second late has already missed
                // the change it exists to detect.
                baseline: Mutex::new(PathFacts::read(p)),
            },
            (Watch::Port { port, want }, _) => Probe::Port {
                port: *port,
                want: Mutex::new(*want),
            },
            (Watch::Custom(c), _) => {
                let cond = c.0.clone();
                // Install the push signal, so a blockable condition wakes the
                // poller instead of waiting out TICK. Clone into `install` - it
                // takes `self` by value - and keep the original for the probe.
                cond.clone().install(self.signal_fn());
                Probe::Custom(cond)
            }
        };

        let mut reg = self.inner.lock().expect("monitors");
        if let Some(existing) = reg.live.get(name) {
            return Err(Box::new(MonitorError::NameTaken {
                name: name.to_string(),
                watching: existing.watch.describe(),
                owner: existing.owner.clone(),
                declared_by: existing.declared_by.clone(),
                age: existing.age(),
            }));
        }
        let m = Arc::new(Monitor::new(
            name.to_string(),
            owner,
            watch,
            probe,
            declared_by.to_string(),
            ttl,
            repeat,
        ));
        reg.live.insert(name.to_string(), Arc::clone(&m));
        let start = !reg.polling;
        reg.polling = true;
        drop(reg);
        if start {
            self.spawn_poller();
        }
        Ok(m)
    }

    /// Extend a monitor's TTL: the explicit renewal.
    pub fn renew(&self, name: &str, ttl: Duration) -> Result<Arc<Monitor>, Box<MonitorError>> {
        let reg = self.inner.lock().expect("monitors");
        let Some(m) = reg.live.get(name).cloned() else {
            return Err(Box::new(MonitorError::NoSuchMonitor {
                name: name.to_string(),
                live: reg.live.keys().cloned().collect(),
            }));
        };
        let cap = m.watch.max_ttl();
        if ttl > cap {
            return Err(Box::new(MonitorError::Unbounded { asked: ttl, cap }));
        }
        m.renew(ttl);
        Ok(m)
    }

    /// Retire one by name. Returns the firing record (`Cancelled`).
    pub fn retire(&self, name: &str, by: &str) -> Option<Firing> {
        let mut reg = self.inner.lock().expect("monitors");
        let m = reg.live.remove(name)?;
        let f = m.firing(Fired::Cancelled {
            by: by.to_string(),
            after: m.age(),
        });
        reg.events.push(f.clone());
        drop(reg);
        self.announce(std::slice::from_ref(&f));
        Some(f)
    }

    /// Give one of this registry's watchers to another, keeping the one-waiter-per-name rule: a name
    /// the heir already watches is refused and the monitor stays here, since dropping it would be an
    /// end with nothing recorded. The heir's poller starts if it had none.
    pub fn hand_over(
        self: &Arc<Self>,
        name: &str,
        to: &Arc<Monitors>,
    ) -> Result<(), Box<MonitorError>> {
        if Arc::ptr_eq(self, to) {
            return Err(Box::new(MonitorError::NoSuchMonitor {
                name: name.to_string(),
                live: self.live_names(),
            }));
        }
        // Two locks, taken in one fixed order so two sessions handing over in opposite directions
        // cannot hold them the other way round.
        let self_first = (Arc::as_ptr(self) as usize) < (Arc::as_ptr(to) as usize);
        // One block, so both locks are released before the poller is started.
        let (m, start) = {
            let (from_lock, into_lock) = if self_first {
                (&self.inner, &to.inner)
            } else {
                (&to.inner, &self.inner)
            };
            let mut a = from_lock.lock().expect("monitors");
            let mut b = into_lock.lock().expect("monitors");
            let (from, into) = if self_first {
                (&mut *a, &mut *b)
            } else {
                (&mut *b, &mut *a)
            };
            let Some(m) = from.live.get(name).cloned() else {
                return Err(Box::new(MonitorError::NoSuchMonitor {
                    name: name.to_string(),
                    live: from.live.keys().cloned().collect(),
                }));
            };
            if let Some(held) = into.live.get(name) {
                return Err(Box::new(MonitorError::NameTaken {
                    name: name.to_string(),
                    watching: held.watch.describe(),
                    owner: held.owner.clone(),
                    declared_by: held.declared_by.clone(),
                    age: held.age(),
                }));
            }
            from.live.remove(name);
            into.live.insert(name.to_string(), Arc::clone(&m));
            let start = !into.polling;
            into.polling = true;
            (m, start)
        };
        if let Probe::Custom(c) = &m.probe {
            c.clone().install(to.signal_fn());
        }
        if start {
            to.spawn_poller();
        }
        Ok(())
    }

    /// Retire every monitor a scope owned, because the scope ended. Called from the reaping
    /// path so the record lands when the scope goes: a monitor merely left unpolled would look
    /// exactly like one whose condition never fired.
    pub fn retire_under(&self, scope: &ScopeId) -> Vec<Firing> {
        let mut reg = self.inner.lock().expect("monitors");
        let doomed: Vec<String> = reg
            .live
            .iter()
            .filter(|(_, m)| m.owner.path.starts_with(&scope.path))
            .map(|(n, _)| n.clone())
            .collect();
        let mut out = Vec::new();
        for n in doomed {
            if let Some(m) = reg.live.remove(&n) {
                let f = m.firing(Fired::OwnerEnded {
                    scope: scope.clone(),
                    after: m.age(),
                });
                reg.events.push(f.clone());
                out.push(f);
            }
        }
        drop(reg);
        self.announce(&out);
        out
    }

    /// Everything watching now, oldest name first.
    pub fn list(&self) -> Vec<Arc<Monitor>> {
        self.inner
            .lock()
            .expect("monitors")
            .live
            .values()
            .cloned()
            .collect()
    }

    /// The firings, in order. A session with no monitors and one whose monitors all expired
    /// are different facts, and a continuous monitor adds one entry per firing.
    pub fn firings(&self) -> Vec<Firing> {
        self.inner.lock().expect("monitors").events.clone()
    }

    /// One live monitor by name. A settled one is no longer watching, so it is not
    /// here - its firing is in [`Monitors::firings`].
    pub fn get(&self, name: &str) -> Option<Arc<Monitor>> {
        self.inner.lock().expect("monitors").live.get(name).cloned()
    }

    /// The names watching right now, for a refusal that has to say what there is.
    pub fn live_names(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("monitors")
            .live
            .keys()
            .cloned()
            .collect()
    }

    /// The wake seam: block until a monitor fires or the deadline passes, so a loop can call
    /// it between turns. Returns the firings during this call, which is why it takes a `since`.
    pub fn wait_for_any(&self, since: usize, deadline: Duration) -> Vec<Firing> {
        let reg = self.inner.lock().expect("monitors");
        let (reg, _) = self
            .settled
            .wait_timeout_while(reg, deadline, |r| r.events.len() <= since)
            .expect("monitors");
        reg.events.iter().skip(since).cloned().collect()
    }

    /// How many firings have happened. The cursor [`Monitors::wait_for_any`] takes.
    pub fn settled_count(&self) -> usize {
        self.inner.lock().expect("monitors").events.len()
    }

    /// One pass over every live monitor. Exposed so a test does not have to sleep
    /// for the poller - a test that waits on a thread it cannot see is a test that
    /// is flaky on a loaded box.
    pub fn tick(&self) -> Vec<Firing> {
        let mut fired = Vec::new();
        let live: Vec<(String, Arc<Monitor>)> = {
            let reg = self.inner.lock().expect("monitors");
            reg.live
                .iter()
                .map(|(n, m)| (n.clone(), Arc::clone(m)))
                .collect()
        };
        for (name, m) in live {
            // The owner first. A monitor whose scope is gone must not fire on a
            // condition it noticed after nobody was left to care.
            let owner_gone = std::fs::metadata(&m.owner.path).is_err();
            let ending = if owner_gone {
                Some(Fired::OwnerEnded {
                    scope: m.owner.clone(),
                    after: m.age(),
                })
            } else if let Some(why) = m.broke() {
                // A watch that cannot run says so and ends: no later look would learn anything
                // about the world, and silence here is what made a broken command read as a
                // watched one.
                Some(Fired::Broke {
                    why,
                    after: m.age(),
                })
            } else if let Some(why) = m.look() {
                Some(Fired::Fired {
                    why,
                    at: SystemTime::now(),
                    after: m.age(),
                })
            } else if m.remaining().is_some_and(|r| r.is_zero()) {
                // Expiry is checked LAST, so a condition that happened inside the
                // final tick is reported as a firing rather than as a timeout.
                Some(Fired::Expired {
                    after: m.age(),
                    last_seen: m.last_seen(),
                })
            } else {
                None
            };
            let Some(ending) = ending else { continue };
            let is_fire = matches!(ending, Fired::Fired { .. });
            let event = m.firing(ending);
            let mut reg = self.inner.lock().expect("monitors");
            if m.repeat && is_fire {
                // Continuous: the monitor persists - it does not die and get
                // re-declared. It re-baselines its probe for the next occurrence and
                // keeps watching; the firing is one message in the stream.
                m.rearm();
            } else {
                reg.live.remove(&name);
            }
            reg.events.push(event.clone());
            fired.push(event);
        }
        // No lock is held here: the daemon's sink reads `get` back.
        self.announce(&fired);
        fired
    }

    /// One thread for all monitors, held weakly so a session dropping its `Monitors` lets it
    /// finish rather than keeping the registry alive to be polled for ever.
    fn spawn_poller(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("letibot-monitors".into())
            .spawn(move || {
                loop {
                    // Wait for a push signal or the poll interval, whichever comes
                    // first. A blockable condition (a job, a channel) wakes this
                    // immediately; everything else is re-polled every TICK.
                    let Some(me) = weak.upgrade() else { return };
                    let g = me.wake_guard.lock().expect("monitor wake");
                    let _ = me.wake.wait_timeout(g, TICK).expect("monitor wake");
                    me.tick();
                    let mut reg = me.inner.lock().expect("monitors");
                    if reg.live.is_empty() {
                        // Nothing is watching, so nothing needs a thread. The next
                        // `declare` starts a new one.
                        reg.polling = false;
                        return;
                    }
                }
            });
    }
}

// Shipped conditions: the examples of the [`Condition`] seam that a caller builds its own
// on top of.

/// Where a timer reads the time. A caller that owns the clock - a test, a replay - needs one
/// place to drive it, or the timer measures the machine it runs on.
type Now = Arc<dyn Fn() -> Instant + Send + Sync>;

/// A timer: fires when the deadline passes. One-shot by default; on a continuous
/// monitor it re-arms and fires every `interval`.
pub struct TimerCondition {
    interval: Duration,
    next: Mutex<Instant>,
    now: Now,
}

impl std::fmt::Debug for TimerCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerCondition")
            .field("interval", &self.interval)
            .field("next", &self.next)
            .finish()
    }
}

/// `from + interval`, held to a century so an absurd interval never overflows `Instant`.
fn due(from: Instant, interval: Duration) -> Instant {
    const FAR: Duration = Duration::from_secs(100 * 365 * 24 * 3600);
    from + interval.min(FAR)
}

impl TimerCondition {
    /// Fire after `interval`, and - when the monitor is continuous - every
    /// `interval` after each firing.
    pub fn after(interval: Duration) -> Arc<Self> {
        let clock: Now = Arc::new(Instant::now);
        Self::on(interval, clock)
    }

    /// The same timer, reading the time from `now` instead of this box's clock.
    pub fn on(interval: Duration, now: Now) -> Arc<Self> {
        Arc::new(TimerCondition {
            interval,
            next: Mutex::new(due(now(), interval)),
            now,
        })
    }
}

impl Condition for TimerCondition {
    fn met(&self) -> Option<String> {
        let next = *self.next.lock().expect("timer");
        ((self.now)() >= next)
            .then(|| format!("the {:.1}s timer elapsed", self.interval.as_secs_f32()))
    }

    fn rearm(&self) {
        let mut next = self.next.lock().expect("timer");
        *next = due((self.now)(), self.interval);
    }

    fn describe(&self) -> String {
        format!("a timer every {:.1}s", self.interval.as_secs_f32())
    }
}

/// What a command condition fires on: `AnyExit` when it exits whatever the code,
/// `OutputContains` when stdout contains the string, `NumberAbove`/`NumberBelow` when stdout
/// is a number crossing the threshold.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandExpect {
    AnyExit,
    OutputContains(String),
    NumberAbove(f64),
    NumberBelow(f64),
}

/// What the declaring call's two-second probe learned. Three answers, because each is a
/// different thing to tell the caller and the empty `Ok(())` said none of them (R511).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandProbe {
    /// The line was still running when the window closed: the first look watches it.
    Running,
    /// The line had already exited 0 inside the window, so the watch fires on its first look
    /// about a state that was already true when it was declared.
    ExitedZero,
    /// `until: true` only: the line exited with this code, which that shape reads as "not yet"
    /// and re-runs. `None` is an exit by a signal.
    SaidNotYet(Option<i32>),
}

/// A command returning: met by the exit, by its output matching, or by a number crossing a
/// threshold. The command is spawned once and polled, so one that blocks until an external
/// event works without stalling the poller.
#[derive(Debug)]
pub struct CommandCondition {
    argv: Vec<String>,
    expect: CommandExpect,
    /// `until: true` (R511): the line is re-run until it exits 0, once every this interval, the
    /// way a `github` watch asks `gh` again. `None` is the ordinary shape - the line runs ONCE
    /// and its exit is the news.
    retry: Option<Duration>,
    /// When the last attempt ended without exit 0, so the next attempt waits `retry` rather
    /// than spinning on the poller's tick.
    waited: Mutex<Option<Instant>>,
    /// How many times the line has run, so a firing can say which attempt it was.
    tries: AtomicU32,
    /// The environment the command is given: `PATH` as this session's seat pins it, and the
    /// pairs every command of it carries. `None` is the daemon's own environment, which is a
    /// fact about how the daemon was started and not about the seat - measured, a watch whose
    /// command needed `ssh` inherited a `PATH` without it.
    env: Option<Vec<(String, String)>>,
    /// The running child, spawned lazily on the first look and re-checked each look.
    /// Behind the `Mutex` so a continuous monitor's `rearm` can restart it.
    child: Mutex<Option<std::process::Child>>,
    /// Why the command could not be run at all, once that is known. Set once and never cleared:
    /// a program that was not there at the first look is not going to appear at the second, and
    /// a watch that keeps polling it is one nobody hears from.
    broke: Mutex<Option<String>>,
}

impl CommandCondition {
    /// Fire when the command exits, whatever the code.
    pub fn any(argv: Vec<String>) -> Arc<Self> {
        Self::any_in(argv, None)
    }

    /// Fire when the command exits, run in `env` rather than in the daemon's own environment.
    pub fn any_in(argv: Vec<String>, env: Option<Vec<(String, String)>>) -> Arc<Self> {
        Self::make(argv, CommandExpect::AnyExit, env, None)
    }

    /// R511: fire when the command exits 0, re-running it every `every` until it does - the
    /// shape a `test -f X` on another machine needs, where a non-zero exit is "not yet" rather
    /// than news. Bounded by the monitor's ttl, like every watch.
    pub fn until_zero_in(
        argv: Vec<String>,
        env: Option<Vec<(String, String)>>,
        every: Duration,
    ) -> Arc<Self> {
        Self::make(
            argv,
            CommandExpect::AnyExit,
            env,
            Some(every.max(UNTIL_EVERY_MIN)),
        )
    }

    /// Fire when the command's stdout contains `s`.
    pub fn containing(argv: Vec<String>, s: impl Into<String>) -> Arc<Self> {
        Self::make(argv, CommandExpect::OutputContains(s.into()), None, None)
    }

    /// Fire when the command's stdout is a number strictly above `n`.
    pub fn above(argv: Vec<String>, n: f64) -> Arc<Self> {
        Self::new(argv, CommandExpect::NumberAbove(n))
    }

    /// Fire when the command's stdout is a number strictly below `n`.
    pub fn below(argv: Vec<String>, n: f64) -> Arc<Self> {
        Self::new(argv, CommandExpect::NumberBelow(n))
    }

    pub fn new(argv: Vec<String>, expect: CommandExpect) -> Arc<Self> {
        Self::make(argv, expect, None, None)
    }

    fn make(
        argv: Vec<String>,
        expect: CommandExpect,
        env: Option<Vec<(String, String)>>,
        retry: Option<Duration>,
    ) -> Arc<Self> {
        Arc::new(CommandCondition {
            argv,
            expect,
            retry,
            waited: Mutex::new(None),
            tries: AtomicU32::new(0),
            env,
            child: Mutex::new(None),
            broke: Mutex::new(None),
        })
    }

    /// Spawn the child on the first look, if it is not already running.
    fn ensure_spawned(&self) -> Result<(), String> {
        let mut child = self.child.lock().expect("command child");
        if child.is_some() {
            return Ok(());
        }
        let Some(prog) = self.argv.first() else {
            return Err("the command was empty, so there was nothing to run".into());
        };
        let mut cmd = std::process::Command::new(prog);
        cmd.args(&self.argv[1..])
            .stdout(std::process::Stdio::piped())
            // Kept, so a command that could not run can quote what the shell said about it.
            .stderr(std::process::Stdio::piped());
        if let Some(env) = &self.env {
            cmd.env_clear();
            for (k, v) in env {
                cmd.env(k, v);
            }
        }
        let c = cmd
            .spawn()
            .map_err(|e| format!("it could not be started: {e}"))?;
        *child = Some(c);
        Ok(())
    }

    /// R458: the declaring call's probe. Spawn the child HERE and watch it for `within`: a
    /// child that is already dead fails its declare, instead of being accepted and quietly
    /// dying between turns as a broken watch nobody hears from. What the window saw is a
    /// [`CommandProbe`], because "still running", "already true" and "not yet" are three
    /// different things to say back (R511).
    ///
    /// Three refusals: a child that could not be spawned at all, one that exited with a
    /// shell's 126/127 ("never ran", the same reading [`CommandCondition::met`] gives - and the
    /// one answer `until: true` does not re-run, because no later attempt would change it), and -
    /// for the ordinary one-shot shape - one that exited with any other non-zero code or by a
    /// signal; each carries the tail of its stderr. An `until: true` line that exited non-zero is
    /// `SaidNotYet`: the watch re-runs it `every` later.
    ///
    /// A child that exited inside the window is settled here too - drained and the slot emptied -
    /// because a reaped `Child` reads `try_wait` as `Ok(None)` forever, and a slot left holding
    /// one would be a monitor that never fires and never breaks. The first look spawns it again
    /// (for `until`, only when the interval has passed) and it fires as the news it is.
    pub fn probe_start(&self, within: std::time::Duration) -> Result<CommandProbe, String> {
        self.ensure_spawned()?;
        let deadline = std::time::Instant::now() + within;
        loop {
            // Polled WITHOUT the lock held across the sleep: a look at a stopped child
            // must not hold a concurrent `met` off for the length of the window.
            let exited = {
                let mut child = self.child.lock().expect("command child");
                match child.as_mut() {
                    Some(c) => match c.try_wait() {
                        Ok(status) => status,
                        Err(e) => return Err(format!("it could not be waited: {e}")),
                    },
                    // Nothing else fills the slot between `ensure_spawned` and here.
                    None => return Ok(CommandProbe::Running),
                }
            };
            if let Some(status) = exited {
                // The child has exited, so draining its pipes cannot block.
                let mut child = self.child.lock().expect("command child");
                let c = child.as_mut().expect("the child just exited");
                let (text, err) = drained(c);
                // Whatever the code: the slot is emptied, so nothing after the probe ever
                // reads a reaped child as a running one.
                *child = None;
                if let Some(why) = did_not_run(status.code(), &text, &err) {
                    return Err(why);
                }
                if status.success() {
                    self.tries.fetch_add(1, Ordering::Relaxed);
                    return Ok(CommandProbe::ExitedZero);
                }
                match self.retry {
                    None => {
                        let why = match status.code() {
                            Some(n) => format!("it exited {n}{}", stderr_tail(&err)),
                            None => format!("it exited (signalled){}", stderr_tail(&err)),
                        };
                        return Err(why);
                    }
                    Some(_) => {
                        // One attempt already made: the first look waits its interval.
                        self.tries.fetch_add(1, Ordering::Relaxed);
                        *self.waited.lock().expect("command waited") =
                            Some(std::time::Instant::now());
                        return Ok(CommandProbe::SaidNotYet(status.code()));
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                return Ok(CommandProbe::Running);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Drain an exited child's pipes into `(stdout, stderr)`. Safe only once it has exited, when a
/// read cannot block.
fn drained(child: &mut std::process::Child) -> (String, String) {
    let mut out = Vec::new();
    if let Some(mut so) = child.stdout.take() {
        let _ = std::io::Read::read_to_end(&mut so, &mut out);
    }
    let mut err = Vec::new();
    if let Some(mut se) = child.stderr.take() {
        let _ = std::io::Read::read_to_end(&mut se, &mut err);
    }
    (
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

impl Condition for CommandCondition {
    fn broke(&self) -> Option<String> {
        self.broke.lock().expect("command broke").clone()
    }

    fn met(&self) -> Option<String> {
        if self.broke().is_some() {
            return None;
        }
        if self.retry.is_some() {
            return self.met_until();
        }
        if let Err(e) = self.ensure_spawned() {
            *self.broke.lock().expect("command broke") = Some(e);
            return None;
        }
        let mut child = self.child.lock().expect("command child");
        let c = child.as_mut()?;
        match c.try_wait() {
            Ok(Some(status)) => {
                let (text, err) = drained(c);
                if let Some(why) = did_not_run(status.code(), &text, &err) {
                    *self.broke.lock().expect("command broke") = Some(why);
                    return None;
                }
                match &self.expect {
                    CommandExpect::AnyExit => Some(match status.code() {
                        Some(0) => "the command exited 0".into(),
                        Some(n) => format!("the command exited {n}"),
                        None => "the command exited (signalled)".into(),
                    }),
                    CommandExpect::OutputContains(s) if text.contains(s.as_str()) => {
                        Some(format!("the command's output contained `{s}`"))
                    }
                    CommandExpect::NumberAbove(n) => parse_number(&text)
                        .and_then(|v| (v > *n).then(|| format!("{v} is above {n}"))),
                    CommandExpect::NumberBelow(n) => parse_number(&text)
                        .and_then(|v| (v < *n).then(|| format!("{v} is below {n}"))),
                    _ => None,
                }
            }
            Ok(None) => None,
            Err(e) => Some(format!("the command could not be waited: {e}")),
        }
    }

    fn rearm(&self) {
        // A continuous command monitor restarts the command after each firing - unless it never
        // ran, which is the one case where a second look would ask the same question.
        if self.broke().is_some() {
            return;
        }
        *self.child.lock().expect("command child") = None;
        *self.waited.lock().expect("command waited") = None;
    }

    fn describe(&self) -> String {
        match (&self.expect, self.retry) {
            (_, Some(every)) => format!(
                "command `{}` exiting 0, re-run every {:.0}s until it does",
                self.argv.join(" "),
                every.as_secs_f32()
            ),
            (CommandExpect::AnyExit, None) => format!("command `{}` exiting", self.argv.join(" ")),
            (CommandExpect::OutputContains(s), None) => {
                format!("command `{}` printing `{s}`", self.argv.join(" "))
            }
            (CommandExpect::NumberAbove(n), None) => {
                format!(
                    "command `{}` printing a number above {n}",
                    self.argv.join(" ")
                )
            }
            (CommandExpect::NumberBelow(n), None) => {
                format!(
                    "command `{}` printing a number below {n}",
                    self.argv.join(" ")
                )
            }
        }
    }
}

impl CommandCondition {
    /// `until: true`'s look: one attempt at a time, re-run `every` after an attempt that said
    /// "not yet" - the rhythm a `github` watch asks `gh` on, and for the same reason (each look
    /// costs a connection). A firing is the exit 0; a 126/127 is [`Condition::broke`], because no
    /// later attempt would change what the shell said about the program.
    fn met_until(&self) -> Option<String> {
        let every = self.retry?;
        if self.child.lock().expect("command child").is_none() {
            let due = self
                .waited
                .lock()
                .expect("command waited")
                .is_none_or(|t| t.elapsed() >= every);
            if !due {
                return None;
            }
            if let Err(e) = self.ensure_spawned() {
                *self.broke.lock().expect("command broke") = Some(e);
                return None;
            }
        }
        let (status, out, err) = {
            let mut child = self.child.lock().expect("command child");
            let c = child.as_mut()?;
            let status = match c.try_wait() {
                Ok(Some(s)) => s,
                Ok(None) => return None,
                Err(e) => {
                    *self.broke.lock().expect("command broke") =
                        Some(format!("the command could not be waited: {e}"));
                    return None;
                }
            };
            let (out, err) = drained(c);
            *child = None;
            (status, out, err)
        };
        if let Some(why) = did_not_run(status.code(), &out, &err) {
            *self.broke.lock().expect("command broke") = Some(why);
            return None;
        }
        let tries = self.tries.fetch_add(1, Ordering::Relaxed) + 1;
        if status.success() {
            return Some(if tries == 1 {
                "the command exited 0 on its first run".to_string()
            } else {
                format!(
                    "the command exited 0 on attempt {tries} (re-run every {:.0}s)",
                    every.as_secs_f32()
                )
            });
        }
        *self.waited.lock().expect("command waited") = Some(Instant::now());
        None
    }
}

/// Why a command that exited 126 or 127 never ran: those two are the shell's own answers about
/// the PROGRAM (not found, or not executable), and with nothing on stdout there is no other
/// reading. Measured on a fleet box: a watch on a remote build exited 127 twice and was reported
/// as a firing, so the news was about a build that never started.
fn did_not_run(code: Option<i32>, out: &str, err: &str) -> Option<String> {
    let code = code?;
    if !matches!(code, 126 | 127) || !out.trim().is_empty() {
        return None;
    }
    let said = err
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let what = match code {
        127 => "a shell's answer for a program it could not find on the PATH it was given",
        _ => "a shell's answer for a program it could not execute",
    };
    Some(if said.is_empty() {
        format!("it exited {code} with nothing on stdout — {what}")
    } else {
        format!("it exited {code} with nothing on stdout — {what}: `{said}`")
    })
}

/// The tail of a command's stderr for a failure sentence (R458): its last three non-empty
/// lines, joined. Empty when there was nothing there, so the sentence carries the code alone.
fn stderr_tail(err: &str) -> String {
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let take = &lines[lines.len().saturating_sub(3)..];
    format!(": {}", take.join("; "))
}

/// The first number in a command's stdout, for a numeric threshold. Whitespace is
/// trimmed; a unit suffix like `°C` or `ms` is ignored.
fn parse_number(text: &str) -> Option<f64> {
    text.split_whitespace()
        .find_map(|w| w.trim_end_matches(['C', 'c', 's', 'm']).parse::<f64>().ok())
}

/// A log tail: fires on each new line that matches a filter. A continuous
/// monitor's example - the condition is stateless between firings except for how
/// far it has read, which `rearm` advances.
#[derive(Debug)]
pub struct LogTailCondition {
    path: PathBuf,
    contains: String,
    read: Mutex<u64>,
}

impl LogTailCondition {
    pub fn new(path: impl Into<PathBuf>, contains: impl Into<String>) -> Arc<Self> {
        Arc::new(LogTailCondition {
            path: path.into(),
            contains: contains.into(),
            read: Mutex::new(0),
        })
    }
}

impl Condition for LogTailCondition {
    fn met(&self) -> Option<String> {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return None;
        };
        let mut read = self.read.lock().expect("log tail");
        let start = (*read).min(bytes.len() as u64) as usize;
        let tail = &bytes[start..];
        // Advance only when there is a matching line, so a continuous monitor
        // fires once per new matching line and not once per tick.
        for line in String::from_utf8_lossy(tail).lines() {
            if line.contains(&self.contains) {
                *read = bytes.len() as u64;
                return Some(format!("a line matched `{}`: {line}", self.contains));
            }
        }
        None
    }

    fn describe(&self) -> String {
        format!(
            "path `{}` growing a line containing `{}`",
            self.path.display(),
            self.contains
        )
    }
}

/// The poller a message pings, named rather than printed: a closure's contents are not a
/// [`Debug`] a reader can use.
#[derive(Clone)]
struct Pinger(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Pinger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the poller to ping")
    }
}

/// A channel-fed condition: each message from the `Sender` is a firing, which is the push
/// case where the condition pings the poller instead of being polled.
#[derive(Debug)]
pub struct ChannelCondition {
    /// The receiver, moved into the notifier thread by [`Condition::install`]. It is `Send`
    /// but not `Sync`, and a `Mutex` would hold a lock for the whole of a blocking `recv`.
    rx: Mutex<Option<std::sync::mpsc::Receiver<String>>>,
    /// The poller to ping, which a second `install` REPLACES: the notifier thread is already
    /// draining the receiver for the giver, and a handed monitor must wake the heir instead.
    signal: Mutex<Option<Pinger>>,
    /// Messages the notifier has received and the poller has not yet drained.
    pending: Mutex<VecDeque<String>>,
}

impl ChannelCondition {
    /// A condition and the sender that feeds it. Drop the last `Sender` to end the
    /// monitor's stream (the notifier thread exits; the monitor then idles until
    /// its TTL).
    pub fn channel() -> (Arc<Self>, std::sync::mpsc::Sender<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Arc::new(ChannelCondition {
                rx: Mutex::new(Some(rx)),
                signal: Mutex::new(None),
                pending: Mutex::new(VecDeque::new()),
            }),
            tx,
        )
    }
}

impl Condition for ChannelCondition {
    fn met(&self) -> Option<String> {
        self.pending.lock().expect("channel pending").pop_front()
    }

    fn install(self: Arc<Self>, signal: Arc<dyn Fn() + Send + Sync>) {
        // The poller as it stands NOW, so a second install - the handover - is not lost to the
        // thread the first one started, which has held the receiver since.
        *self.signal.lock().expect("channel signal") = Some(Pinger(Arc::clone(&signal)));
        // Take the receiver out and move it into a notifier thread that pings the
        // poller per message, so the monitor fires the instant one lands.
        let Some(rx) = self.rx.lock().expect("channel rx").take() else {
            return;
        };
        let weak = Arc::downgrade(&self);
        let _ = std::thread::Builder::new()
            .name("letibot-condition".into())
            .spawn(move || {
                for m in rx {
                    let Some(me) = weak.upgrade() else { return };
                    me.pending.lock().expect("channel pending").push_back(m);
                    let now = me.signal.lock().expect("channel signal").clone();
                    if let Some(Pinger(ping)) = now {
                        ping();
                    }
                }
            });
    }

    fn describe(&self) -> String {
        "a channel that messages are pushed into".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(dir: &Path) -> ScopeId {
        ScopeId {
            kind: super::super::scope::ScopeKind::Session,
            name: "t".into(),
            path: dir.to_path_buf(),
        }
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "letibot-mon-{}-{:?}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Move a test's own clock forward, so a timer's interval is elapsed on purpose and never
    /// waited out.
    fn advance(clock: &Mutex<Instant>, by: Duration) {
        *clock.lock().expect("clock") += by;
    }

    /// Tick until something fires or the budget runs out. The command condition
    /// spawns and polls a child, so its first firing is asynchronous; a fixed
    /// single `tick()` races the spawn.
    fn tick_until(ms: &Monitors, budget: Duration) -> Vec<Firing> {
        let deadline = Instant::now() + budget;
        loop {
            let f = ms.tick();
            if !f.is_empty() {
                return f;
            }
            if Instant::now() >= deadline {
                return Vec::new();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_second_monitor_under_one_name_is_refused_with_what_holds_it() {
        // The fleet's most expensive lesson, as a refusal:
        // two watchers under one name means a listing shows the name attached
        // while one of them hears nothing.
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let p = dir.join("f");
        ms.declare(
            "build",
            scope(&dir),
            Watch::Path(p.clone()),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .expect("first");
        let e = ms
            .declare(
                "build",
                scope(&dir),
                Watch::Path(p),
                None,
                "turn-2",
                DEFAULT_TTL,
                false,
            )
            .unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("already watching"), "{msg}");
        assert!(msg.contains("turn-1"), "{msg}");
        assert!(msg.contains("NOTHING was declared"), "{msg}");
        // And the existing one is untouched, which is the half a "replace"
        // implementation would silently get wrong.
        assert_eq!(ms.list().len(), 1);
        assert_eq!(ms.list()[0].declared_by, "turn-1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monitor_says_what_changed_and_not_merely_that_something_did() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let p = dir.join("out.log");
        ms.declare(
            "log",
            scope(&dir),
            Watch::Path(p.clone()),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        assert!(ms.tick().is_empty(), "nothing has changed yet");
        std::fs::write(&p, b"hello").unwrap();
        let fired = ms.tick();
        assert_eq!(fired.len(), 1);
        match &fired[0].fired {
            Fired::Fired { why, .. } => {
                assert!(why.contains("now exists"), "{why}");
                assert!(why.contains("out.log"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expiry_is_not_a_firing_and_says_what_it_last_saw() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        ms.declare(
            "gone",
            scope(&dir),
            Watch::Path(dir.join("never")),
            None,
            "turn-1",
            Duration::from_millis(1),
            false,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let settled = ms.tick();
        assert_eq!(settled.len(), 1);
        let f = &settled[0].fired;
        assert!(!f.happened(), "an expiry learned nothing about the world");
        match f {
            Fired::Expired { last_seen, .. } => {
                assert!(last_seen.contains("does not exist"), "{last_seen}")
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ttl_past_the_cap_is_refused_rather_than_clamped() {
        // Clamping would be a monitor that outlives what the caller asked for
        // while reporting the number they gave. The refusal names the cap.
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let e = ms
            .declare(
                "forever",
                scope(&dir),
                Watch::Path(dir.join("x")),
                None,
                "turn-1",
                MAX_TTL + Duration::from_secs(1),
                false,
            )
            .unwrap_err();
        assert!(e.to_string().contains("past the cap"), "{e}");
        assert!(ms.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monitor_dies_with_the_scope_that_owns_it_and_the_record_says_which() {
        // An owner is only an owner if its
        // end actually takes the thing it owns.
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let owner = scope(&dir);
        ms.declare(
            "w",
            owner.clone(),
            Watch::Path(dir.join("x")),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let retired = ms.retire_under(&owner);
        assert_eq!(retired.len(), 1);
        match &retired[0].fired {
            Fired::OwnerEnded { scope, .. } => assert_eq!(scope, &owner),
            other => panic!("{other:?}"),
        }
        assert!(
            ms.list().is_empty(),
            "a retired monitor is not still listed"
        );
        assert_eq!(ms.firings().len(), 1, "and it is still in the record");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monitor_handed_to_an_heir_watches_there_and_leaves_the_giver() {
        // A watcher a session cannot take with it is handed to the session that outlives it, and must be
        // watching there: a registry row whose poller never started reads like a condition that never held.
        let dir = tmp();
        let giver = Arc::new(Monitors::new());
        let heir = Arc::new(Monitors::new());
        let watched = dir.join("appears");
        giver
            .declare(
                "logs",
                scope(&dir),
                Watch::Path(watched.clone()),
                None,
                "turn-1",
                DEFAULT_TTL,
                false,
            )
            .expect("declared");

        giver.hand_over("logs", &heir).expect("handed over");
        assert!(
            giver.list().is_empty(),
            "a monitor in two registries is two owners"
        );
        assert_eq!(heir.live_names(), vec!["logs".to_string()]);

        // And it WORKS in the heir: the path it was baselined against changes, and the heir's
        // own pass is what finds it.
        std::fs::write(&watched, "x").unwrap();
        assert!(
            heir.get("logs").is_some(),
            "the heir holds the very monitor, not a copy"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut fired = Vec::new();
        while Instant::now() < deadline {
            // The RECORD, not `tick`'s return: handing over starts the heir's poller, so either
            // that thread or this call may be the one that looks.
            fired = heir.firings();
            if !fired.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fired.len(),
            1,
            "the heir's pass must evaluate what it was given"
        );
        assert!(fired[0].fired.happened(), "{:?}", fired[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hand_over_into_a_name_the_heir_already_watches_is_refused_and_nothing_moves() {
        // Requirement 4 has to survive the move: if handing over could replace a watcher, a
        // monitor would disappear with no record at the exact moment somebody asked for a
        // second one under that name.
        let dir = tmp();
        let giver = Arc::new(Monitors::new());
        let heir = Arc::new(Monitors::new());
        for (ms, who) in [(&giver, "giver"), (&heir, "heir")] {
            ms.declare(
                "build",
                scope(&dir),
                Watch::Path(dir.join(who)),
                None,
                who,
                DEFAULT_TTL,
                false,
            )
            .expect("declared");
        }
        let e = giver.hand_over("build", &heir).unwrap_err();
        assert!(e.to_string().contains("already"), "{e}");
        assert_eq!(
            giver.live_names(),
            vec!["build".to_string()],
            "a refused hand-over leaves the monitor where it was"
        );
        assert_eq!(
            heir.list()[0].declared_by,
            "heir",
            "and the heir's own watcher is not the one that moved"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monitor_that_does_not_exist_cannot_be_handed_over() {
        let dir = tmp();
        let giver = Arc::new(Monitors::new());
        let heir = Arc::new(Monitors::new());
        let e = giver.hand_over("nothing", &heir).unwrap_err();
        assert!(e.to_string().contains("nothing"), "{e}");
        assert!(heir.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_renewal_moves_the_deadline_and_a_listing_does_not() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        ms.declare(
            "r",
            scope(&dir),
            Watch::Path(dir.join("x")),
            None,
            "turn-1",
            Duration::from_secs(1),
            false,
        )
        .unwrap();
        let before = ms.list()[0].remaining().unwrap();
        // Listing it must not extend it: a monitor that lives as long as somebody
        // keeps looking at it has no bound at all.
        let _ = ms.list();
        assert!(ms.list()[0].remaining().unwrap() <= before);
        ms.renew("r", Duration::from_secs(600)).unwrap();
        assert!(ms.list()[0].remaining().unwrap() > Duration::from_secs(500));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scope_watch_counts_absence_only_after_presence() {
        // The seat brief's rule, in the primitive that would otherwise get it
        // wrong: an empty cgroup at t=0 is a boot window, not a finish.
        let dir = tmp();
        let cg = dir.join("scope");
        std::fs::create_dir_all(&cg).unwrap();
        let ms = Arc::new(Monitors::new());
        ms.declare(
            "s",
            scope(&dir),
            Watch::Scope(scope(&cg)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        // There is no `cgroup.events` here, so `populated_at` reads false - which
        // is exactly the "empty before startup" case. It must NOT fire.
        assert!(
            ms.tick().is_empty(),
            "an empty scope that was never seen populated is a boot window"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_continuous_path_monitor_fires_on_each_change_without_dying() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let p = dir.join("f");
        ms.declare(
            "c",
            scope(&dir),
            Watch::Path(p.clone()),
            None,
            "turn-1",
            DEFAULT_TTL,
            true,
        )
        .unwrap();
        assert!(ms.tick().is_empty());
        std::fs::write(&p, b"one").unwrap();
        let f1 = ms.tick();
        assert_eq!(f1.len(), 1);
        assert!(matches!(&f1[0].fired, Fired::Fired { .. }));
        // A continuous monitor is persistent: it does not die between firings.
        assert_eq!(ms.list().len(), 1, "a continuous monitor does not die");
        std::fs::write(&p, b"two").unwrap();
        let f2 = ms.tick();
        assert_eq!(f2.len(), 1);
        assert!(matches!(&f2[0].fired, Fired::Fired { .. }));
        assert_eq!(ms.firings().len(), 2, "two firings, one monitor");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_timer_of_u64_max_ms_neither_panics_nor_fires() {
        let t = TimerCondition::after(Duration::from_millis(u64::MAX));
        assert!(t.met().is_none());
        t.rearm();
        assert!(t.met().is_none());
    }

    #[test]
    fn a_timer_condition_fires_after_its_interval_and_rearms() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        // A clock this test sets, so the firing and the re-arm are facts about the timer and not
        // about how long the box took between two statements.
        let clock = Arc::new(Mutex::new(Instant::now()));
        let read = Arc::clone(&clock);
        let timer = TimerCondition::on(
            Duration::from_millis(10),
            Arc::new(move || *read.lock().expect("clock")),
        );
        ms.declare(
            "t",
            scope(&dir),
            Watch::Custom(CustomWatch(timer)),
            None,
            "turn-1",
            DEFAULT_TTL,
            true,
        )
        .unwrap();
        assert!(
            ms.tick().is_empty(),
            "not due at the instant it was declared"
        );
        advance(&clock, Duration::from_millis(9));
        assert!(
            ms.tick().is_empty(),
            "a millisecond short is not the interval"
        );
        advance(&clock, Duration::from_millis(1));
        assert_eq!(ms.tick().len(), 1);
        // Re-armed from the firing: no immediate re-fire, then fires again after another interval.
        assert!(ms.tick().is_empty(), "the re-arm starts the interval again");
        advance(&clock, Duration::from_millis(9));
        assert!(ms.tick().is_empty());
        advance(&clock, Duration::from_millis(1));
        assert_eq!(ms.tick().len(), 1);
        assert_eq!(ms.firings().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_condition_fires_on_any_exit_and_on_output_match() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        // Any exit: a command that exits non-zero still fires.
        let no = CommandCondition::any(vec!["false".into()]);
        ms.declare(
            "no",
            scope(&dir),
            Watch::Custom(CustomWatch(no)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let f = tick_until(&ms, Duration::from_secs(2));
        assert_eq!(f.len(), 1, "any exit fires, even non-zero");
        assert!(
            f[0].fired.word().contains("exited"),
            "the firing says the code: {}",
            f[0].fired.word()
        );

        // Output contains: fires only when the output matches. `true` prints
        // nothing, so a `marker` match never fires.
        let out = CommandCondition::containing(vec!["true".into()], "marker");
        ms.declare(
            "out",
            scope(&dir),
            Watch::Custom(CustomWatch(out)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        assert!(ms.tick().is_empty(), "no match, no firing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A monitor runs in the seat's environment, not the daemon's: the `PATH` is the one the
    /// session's own commands get, so a bare name resolves to the same binary `bash` would run.
    /// Measured on a fleet box, a watch on a remote build inherited a `PATH` with no `ssh` in it
    /// and exited 127 twice.
    #[test]
    fn a_monitors_command_runs_with_the_environment_it_was_declared_with() {
        let dir = tmp();
        // A stub reachable only through the PATH the monitor is given, like `ssh` on a seat whose
        // pinned PATH names a directory the daemon's own environment does not.
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let stub = bin.join("only-here");
        std::fs::write(&stub, "#!/bin/sh\nexit 3\n").unwrap();
        let mut perms = std::fs::metadata(&stub).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&stub, perms).unwrap();
        let ms = Arc::new(Monitors::new());
        let env = vec![("PATH".to_string(), bin.display().to_string())];
        let cond = CommandCondition::any_in(vec!["only-here".into()], Some(env));
        ms.declare(
            "seat",
            scope(&dir),
            Watch::Custom(CustomWatch(cond)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let f = tick_until(&ms, Duration::from_secs(2));
        assert_eq!(f.len(), 1, "the stub on the given PATH ran and exited");
        assert!(
            f[0].fired.happened(),
            "a command that ran is a firing: {}",
            f[0].fired.word()
        );
        assert!(
            f[0].fired.word().contains("exited 3"),
            "the exit is the stub's, so the PATH was the one it was given: {}",
            f[0].fired.word()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A command that could not run is not the condition happening. It is a watch that broke,
    /// the model is told so, and it does not read as `the command exited 127`.
    #[test]
    fn a_monitor_whose_command_cannot_run_says_so_and_does_not_read_as_a_firing() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let cond = CommandCondition::any(vec!["/nonexistent/definitely-not-a-program".into()]);
        ms.declare(
            "broken",
            scope(&dir),
            Watch::Custom(CustomWatch(cond)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let f = tick_until(&ms, Duration::from_secs(2));
        assert_eq!(f.len(), 1, "the watch ends with an answer");
        assert!(
            !f[0].fired.happened(),
            "a command that never ran did not watch anything happen: {}",
            f[0].fired.word()
        );
        assert!(
            matches!(f[0].fired, Fired::Broke { .. }),
            "it is the ending that says the watch broke: {:?}",
            f[0].fired
        );
        let words = f[0].fired.word();
        assert!(
            words.contains("could not be run"),
            "the ending says the command never ran: {words}"
        );
        assert!(
            ms.live_names().is_empty(),
            "and nothing is left polling a command that cannot run"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The measured shape: a shell that could not find the program exits 127 with nothing on
    /// stdout. That is the same news as a spawn that failed, and it must not be reported as
    /// `the command exited 127` - which is what made three of one session's watches lie.
    #[test]
    fn a_command_that_exits_127_with_nothing_to_show_is_not_a_firing() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let cond = CommandCondition::any(vec![
            "sh".into(),
            "-c".into(),
            "definitely-not-a-program-xyz".into(),
        ]);
        ms.declare(
            "missing",
            scope(&dir),
            Watch::Custom(CustomWatch(cond)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let f = tick_until(&ms, Duration::from_secs(2));
        assert_eq!(f.len(), 1);
        assert!(
            matches!(f[0].fired, Fired::Broke { .. }),
            "127 with nothing on stdout is a program the shell could not find: {:?}",
            f[0].fired
        );
        let words = f[0].fired.word();
        assert!(
            words.contains("127") && words.contains("could not find"),
            "the ending names the code and what it means: {words}"
        );
        // And the converse, so the rule means something: an exit 127 WITH output is a command
        // that ran and answered, and it still fires.
        let dir2 = tmp();
        let ms2 = Arc::new(Monitors::new());
        let said =
            CommandCondition::any(vec!["sh".into(), "-c".into(), "echo gone; exit 127".into()]);
        ms2.declare(
            "answered",
            scope(&dir2),
            Watch::Custom(CustomWatch(said)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let f2 = tick_until(&ms2, Duration::from_secs(2));
        assert_eq!(f2.len(), 1);
        assert!(
            f2[0].fired.happened(),
            "a command that printed and then exited 127 fired: {}",
            f2[0].fired.word()
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn a_bash_script_waits_for_a_marker_and_fires_when_it_appears() {
        let dir = tmp();
        let script = dir.join("wait.sh");
        let marker = dir.join("marker");
        std::fs::write(
            &script,
            "#!/bin/bash\n# Wait for the marker file to appear, then exit.\n\
             while [ ! -f \"$1\" ]; do sleep 0.01; done\n",
        )
        .unwrap();
        let ms = Arc::new(Monitors::new());
        // Run the script through `bash`; its exit is the condition. It blocks
        // until the marker exists, which is what a second process provides.
        let cond = CommandCondition::any(vec![
            "bash".into(),
            script.display().to_string(),
            marker.display().to_string(),
        ]);
        ms.declare(
            "w",
            scope(&dir),
            Watch::Custom(CustomWatch(cond)),
            None,
            "turn-1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        // The script is blocked waiting: nothing has fired.
        assert!(
            tick_until(&ms, Duration::from_millis(60)).is_empty(),
            "nothing fires while the script waits"
        );
        // The second process (the test) makes the marker; the script exits and the
        // monitor fires.
        std::fs::write(&marker, b"x").unwrap();
        let f = tick_until(&ms, Duration::from_secs(2));
        assert_eq!(f.len(), 1, "the marker made the script exit");
        assert!(
            f[0].fired.word().contains("exited"),
            "the firing names the exit: {}",
            f[0].fired.word()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_channel_condition_fires_on_each_pushed_message() {
        let dir = tmp();
        let ms = Arc::new(Monitors::new());
        let (cond, tx) = ChannelCondition::channel();
        ms.declare(
            "ch",
            scope(&dir),
            Watch::Custom(CustomWatch(cond)),
            None,
            "turn-1",
            DEFAULT_TTL,
            true,
        )
        .unwrap();
        // The push path: the notifier pings the poller, which fires and settles the
        // wake seam. Wait on that seam rather than racing the poller thread.
        tx.send("first".into()).unwrap();
        let fired = ms.wait_for_any(0, Duration::from_secs(2));
        assert_eq!(fired.len(), 1, "the pushed message fires");
        assert!(
            matches!(&fired[0].fired, Fired::Fired { why, .. } if why == "first"),
            "{:?}",
            fired[0].fired
        );
        // Continuous: a second message is a second firing, from one monitor.
        tx.send("second".into()).unwrap();
        let again = ms.wait_for_any(1, Duration::from_secs(2));
        assert_eq!(again.len(), 1);
        assert_eq!(ms.firings().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A handed channel monitor must ping the HEIR's poller. `install` moved the receiver out on
    /// its first call and returned early on every later one, so the handover's install was a no-op
    /// and each message waited out `TICK` on the heir instead of arriving at once.
    #[test]
    fn a_channel_condition_installed_twice_pings_the_second_poller() {
        let (cond, tx) = ChannelCondition::channel();
        let giver = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let heir = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (g, h) = (Arc::clone(&giver), Arc::clone(&heir));
        cond.clone().install(Arc::new(move || {
            g.fetch_add(1, Ordering::SeqCst);
        }));
        // The second install is the handover's, and it is the poller a message must wake.
        cond.clone().install(Arc::new(move || {
            h.fetch_add(1, Ordering::SeqCst);
        }));
        tx.send("handed".into()).unwrap();
        let began = Instant::now();
        while heir.load(Ordering::SeqCst) == 0 && began.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            heir.load(Ordering::SeqCst),
            1,
            "the poller installed last is the one a message pings"
        );
        assert_eq!(
            giver.load(Ordering::SeqCst),
            0,
            "and the one it replaced - the giver's dead poller - is not pinged"
        );
    }
}
