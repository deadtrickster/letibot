//! The fleet's clock: schedules from `projects.toml`, fired by the hub's room coordinator beside the
//! placement service and under its fleet lease, so there is one clock and one kill switch.
//! A run is a child process (`letibot-multi schedule exec <run dir>`) the engine only supervises.

pub mod config;
pub mod consent;
pub mod cron;
pub mod engine;
pub mod parts;
pub mod state;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use config::{Action, Loaded, Missed, Schedule};
pub use engine::Engine;

/// How often the engine looks at the clock, the requests and its runs.
pub const TICK: Duration = Duration::from_secs(5);
/// The registry file under the letibot config dir.
pub const REGISTRY_FILE: &str = "projects.toml";
/// The operator's stop from any shell: while it exists nothing fires.
pub const OFF_FILE: &str = "scheduler.off";
/// The board seat's local half: `<host>/scheduler`, printed `scheduler@<host>`.
pub const SEAT: &str = "scheduler";

pub fn now_ms() -> u64 {
    letibot_room::server::now_ms()
}

/// `<data dir>/scheduler`: `state.json`, `runs/<id>/`, `requests/`.
pub fn state_dir() -> Option<PathBuf> {
    letibot_paths::data_dir().map(|d| d.join("scheduler"))
}

pub fn registry_path() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join(REGISTRY_FILE))
}

pub fn off_path() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join(OFF_FILE))
}

/// This box's name as seat ids spell it.
pub fn here() -> String {
    match letibot_paths::data_dir() {
        Some(d) => letibot_room::id::seat_host(&d),
        None => letibot_room::lease::host_name(),
    }
}

/// What a run is told, written as `spec.json` in its dir before it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    pub run: String,
    pub schedule: String,
    pub project: String,
    pub action: Action,
    #[serde(default)]
    pub verify: Option<Vec<String>>,
    pub folders: BTreeMap<String, String>,
    /// The hub: where a box-less command and every prompt's daemon run.
    pub here: String,
    pub started_ms: u64,
    /// The engine kills the run's process group here; the run stops its own work a little before.
    pub deadline_ms: u64,
    pub owner: String,
}

/// What a run leaves as `result.json`. A run that leaves none is judged by its exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    pub ok: bool,
    /// `action`, `verify`, `deadline` or `setup`: where it stopped.
    pub stage: String,
    pub said: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
}

/// `<run dir>/session.json`: the session this run started, written by the runner as soon as it has
/// one. The clock needs it when the watcher is gone and no `result.json` was left: the session's
/// daemon is the only witness to what became of the work, and only the runner knows which daemon it
/// asked. Written early and once, so a coordinator killed mid-run has already left the way to ask.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSession {
    pub session: String,
    /// The daemon that was asked, when the runner knew it. Empty sends the witness to the box's own
    /// records: the writer row's pid, and that pid's launcher record.
    #[serde(default)]
    pub socket: String,
    /// Unix ms the prompt went in. The witness reads an answer as the session's ending only if the
    /// session has moved since; before that the prompt is queued or lost, which is not an ending.
    #[serde(default)]
    pub sent_ms: u64,
}

/// The runner the coordinator spawns: `$LETIBOT_SCHEDULER_RUNNER`, else `letibot-multi` beside this
/// executable, else on `PATH`. harnessd cannot link the bridge's start chain, the multicall can.
pub fn runner_argv() -> Vec<String> {
    if let Some(r) = std::env::var_os("LETIBOT_SCHEDULER_RUNNER").filter(|v| !v.is_empty()) {
        return vec![r.to_string_lossy().into_owned()];
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("letibot-multi")))
        .filter(|p| p.is_file());
    let program = beside
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "letibot-multi".into());
    vec![program, "schedule".into(), "exec".into()]
}

/// The runs the clock has going: pid to the row that started it, and when that process began.
/// The room asks this when a prompt stands on a schedule's name, because only the engine knows
/// which process it started for which row - and a pid that has been recycled since is not that run.
#[derive(Clone, Default)]
pub struct Live(Arc<Mutex<BTreeMap<u32, (String, u64)>>>);

impl Live {
    /// A run is going: the engine spawned it, or adopted one a previous coordinator left behind.
    pub fn started(&self, pid: u32, start: u64, schedule: &str) {
        self.0
            .lock()
            .expect("the live runs")
            .insert(pid, (schedule.to_string(), start));
    }

    /// A run the engine reaped. Until this happens its pid still answers for the row.
    pub fn ended(&self, pid: u32) {
        self.0.lock().expect("the live runs").remove(&pid);
    }

    /// The row whose run the process at `pid` is, when it is still the process recorded there.
    /// A start time of 0 is a run whose start was never read, so it is matched on its pid alone -
    /// the same rule the engine's own waits use. A pid nobody recorded is nobody's run, however
    /// alive it is.
    pub fn schedule_of(&self, pid: u32) -> Option<String> {
        let (id, start) = self.0.lock().expect("the live runs").get(&pid).cloned()?;
        letibot_tools::exec::procs::alive_edge(pid, start).then_some(id)
    }

    /// How many runs are going. For a test that wants to say a reap happened.
    pub fn running(&self) -> usize {
        self.0.lock().expect("the live runs").len()
    }
}

/// Start the clock on the coordinator's own thread. Only a coordinator whose placement service
/// holds the fleet lease runs one, so two hubs cannot both fire.
pub fn spawn(server: &letibot_room::Server, holds_lease: bool, stop: Arc<AtomicBool>) {
    if !holds_lease {
        eprintln!(
            "harnessd: no scheduler here: the placement service did not take the fleet lease"
        );
        return;
    }
    let (Some(dir), Some(registry), Some(off)) = (state_dir(), registry_path(), off_path()) else {
        eprintln!("harnessd: no scheduler here: no data or config directory");
        return;
    };
    let here = here();
    let notify = parts::RoomNotify::new(server.path().to_path_buf(), server.name(), &here);
    let board = parts::StoreBoard::new(letibot_paths::data_dir(), &here);
    let mut engine = Engine::new(
        dir,
        registry.clone(),
        off,
        here,
        Box::new(now_ms),
        Box::new(parts::ProcessRunner::new(runner_argv())),
        Box::new(notify),
        Box::new(board),
    );
    // The fourth door: what became of the session a run started. A run whose watcher died - an
    // update, a kill, the unit that hosts the coordinator restarting - is not over while its
    // session is still working, and its end belongs to the session's daemon, not to a pid.
    engine = engine.with_watch(Box::new(parts::SessionWitness::new(
        letibot_paths::data_dir(),
    )));
    // The room asks this door when a prompt into another project's session stands on a schedule's
    // name. It answers from the engine's live runs, so it is attached once the engine exists and
    // stays good for as long as the clock runs.
    let live = engine.live().clone();
    let _ = std::thread::Builder::new()
        .name("scheduler".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                for line in engine.tick() {
                    eprintln!("scheduler: {line}");
                }
                let mut slept = Duration::ZERO;
                while slept < TICK && !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(250));
                    slept += Duration::from_millis(250);
                }
            }
        });
    server.with_schedules(Arc::new(consent::ScheduleConsent::new(live, registry)));
}

#[cfg(test)]
mod tests;
