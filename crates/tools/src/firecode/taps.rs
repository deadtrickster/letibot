//! Can a firecode VM be booted on this box RIGHT NOW? Two directory walks answer it: which
//! `fccode*` taps the host has, and which of them a live firecracker is holding. No `firecode`
//! is run, so this is cheap enough to ask before a start commits to a two-minute boot.
//!
//! Every function answers `None` when a half of the facts cannot be read. A start must never be
//! refused on a guess: no facts means boot as before and let firecode say what it says.

use std::path::Path;

use super::firecode_bin;
use super::held;

/// The name prefix every firecode tap shares (`fccode1`, `fccode2`, ...).
pub const TAP_PREFIX: &str = "fccode";

/// The taps this host has, sorted: the interface directories in `net_dir` (`/sys/class/net`)
/// named `fccode*`. `None` when the directory cannot be read - no facts, not zero taps.
pub fn taps(net_dir: &Path) -> Option<Vec<String>> {
    let read = std::fs::read_dir(net_dir).ok()?;
    let mut out: Vec<String> = read
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.len() > TAP_PREFIX.len() && n.starts_with(TAP_PREFIX))
        .collect();
    out.sort();
    Some(out)
}

/// One box's VM tap capacity, as its own records describe it at this moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capacity {
    /// The taps the host has, sorted.
    pub taps: Vec<String>,
    /// The taps a live VM's jail names, sorted. A VM whose jail records nothing holds a slot
    /// without naming it, which is why [`Capacity::live`] counts separately.
    pub held: Vec<String>,
    /// Live firecrackers firecode has a record of.
    pub live: usize,
    /// Those VMs themselves - run id, tap, pids, project - for a caller that names who holds
    /// each slot rather than counting them.
    pub vms: Vec<held::HeldVm>,
}

impl Capacity {
    /// Slots in use: at least one per live VM, and at least every tap a jail names.
    pub fn busy(&self) -> usize {
        self.held.len().max(self.live)
    }

    /// Taps nobody is holding. A VM that holds an unrecorded tap counts against the box, so this
    /// reaches zero before every tap is named.
    pub fn free(&self) -> usize {
        self.taps.len().saturating_sub(self.busy())
    }

    /// The box is out of VM capacity: it HAS taps and none is free. A host with no tap at all is
    /// not a shortage - nothing frees one by waiting, and firecode's own refusal there
    /// ("none, gone after a reboot") is the sentence a person has to see.
    pub fn full(&self) -> bool {
        !self.taps.is_empty() && self.free() == 0
    }

    /// The taps a start could have: the ones no live VM names. Empty whenever [`Capacity::free`]
    /// is, and only exact when every live VM records its tap.
    pub fn free_names(&self) -> Vec<String> {
        if self.free() == 0 {
            return Vec::new();
        }
        self.taps
            .iter()
            .filter(|t| !self.held.iter().any(|h| h == *t))
            .cloned()
            .collect()
    }

    /// "2 of 8 firecode taps are held by a live VM", with the clause that says there is no room.
    pub fn busy_line(&self) -> String {
        let head = format!(
            "{} of {} firecode taps are held by a live VM",
            self.busy(),
            self.taps.len()
        );
        if self.free() == 0 {
            format!("{head}; none is free")
        } else {
            head
        }
    }

    /// One line per live VM holding a tap - the same line the merge queue's capacity notice
    /// prints, so a person sees the same holder in both places.
    pub fn holders(&self) -> Vec<String> {
        self.vms.iter().map(|vm| vm.line()).collect()
    }
}

/// The capacity of the box this runs on: firecode's taps, the runs beside the CLI it names, and
/// `/proc`. `None` when any half is out of reach - see the module's rule.
pub fn here() -> Option<Capacity> {
    let runs = held::runs_dir(&firecode_bin())?;
    capacity(Path::new("/sys/class/net"), &runs, Path::new("/proc"))
}

/// The same facts for the three directories a test names. `None` when the taps cannot be listed
/// or firecode's `runs/` is not there: half a picture refuses nothing.
pub fn capacity(net_dir: &Path, runs_dir: &Path, proc_dir: &Path) -> Option<Capacity> {
    let taps = taps(net_dir)?;
    if !runs_dir.is_dir() {
        return None;
    }
    let vms = held::live_vms(runs_dir, proc_dir);
    let mut held_taps: Vec<String> = vms.iter().filter_map(|vm| vm.tap.clone()).collect();
    held_taps.sort();
    held_taps.dedup();
    Some(Capacity {
        taps,
        held: held_taps,
        live: vms.len(),
        vms,
    })
}

#[cfg(test)]
mod tests;
