//! The host side of a workflow (`docs/design/wasm-workflows.md`): [`run::Run`] is one run's
//! directory and journal, [`driver::drive`] calls the guest and settles what it asks for,
//! [`step`] is the child process that does one step, [`board`] draws the run as todo rows,
//! [`progress`] writes the run's own picture of where each node stands, and [`view`] folds a run's
//! directory into the one document every reader of it — the CLI, a pane, `GET /v1/workflows` — draws
//! itself from.

pub mod board;
pub mod driver;
pub mod grant;
pub mod journal;
pub mod progress;
pub mod run;
pub mod schema;
pub mod step;
pub mod view;

#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// `<data dir>/workflows`: `runs/<run>/`, and the lock of the one board they share.
pub fn root_in(data: &Path) -> PathBuf {
    data.join("workflows")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A process by pid and start time: a pid with another start time is another process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proc {
    pub pid: u32,
    pub start: u64,
}

impl Proc {
    pub fn of(pid: u32) -> Proc {
        let start = letibot_tools::exec::procs::read(pid).map_or(0, |p| p.start);
        Proc { pid, start }
    }

    pub fn me() -> Proc {
        Proc::of(std::process::id())
    }

    pub fn alive(self) -> bool {
        letibot_tools::exec::procs::alive_edge(self.pid, self.start)
    }
}

/// Write a file whole or not at all, on disk before this returns.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| format!("{}: {e}", path.display()))?;
    write_atomic(path, &bytes)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}
