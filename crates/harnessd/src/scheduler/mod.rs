//! The fleet's clock: schedules from `projects.toml`, fired by the hub's room coordinator beside the
//! placement service and under its fleet lease, so there is one clock and one kill switch.
//! A run is a child process (`letibot-multi schedule exec <run dir>`) the engine only supervises.

pub mod config;
pub mod cron;
pub mod engine;
pub mod parts;
pub mod state;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
        registry,
        off,
        here,
        Box::new(now_ms),
        Box::new(parts::ProcessRunner::new(runner_argv())),
        Box::new(notify),
        Box::new(board),
    );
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
}

#[cfg(test)]
mod tests;
