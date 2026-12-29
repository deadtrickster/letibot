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

/// Whether a tap has carrier - whether a VM is on it, in firecode's own words ("N tap(s) exist
/// and N have carrier"). A tap whose `carrier` cannot be read is NOT counted busy: a guest that
/// is down reads as free, which is what a start wants.
fn has_carrier(net_dir: &Path, tap: &str) -> bool {
    std::fs::read_to_string(net_dir.join(tap).join("carrier"))
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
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
    /// The taps with carrier. This is what firecode counts when it says a slot is taken, and it
    /// is the one fact that catches a VM that died without giving its tap back: its carrier
    /// stays, so no new guest can be put on it.
    pub carrier: Vec<String>,
    /// Those VMs themselves - run id, tap, pids, project - for a caller that names who holds
    /// each slot rather than counting them.
    pub vms: Vec<held::HeldVm>,
}

impl Capacity {
    /// Slots in use: at least one per live VM, at least every tap a jail names, and at least
    /// every tap with carrier - which is firecode's own measure of a taken slot.
    pub fn busy(&self) -> usize {
        self.held.len().max(self.live).max(self.carrier.len())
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

    /// The taps a start could have: no live VM names one, and none of them has carrier. Empty
    /// whenever [`Capacity::free`] is, and only exact when every VM records its tap.
    pub fn free_names(&self) -> Vec<String> {
        if self.free() == 0 {
            return Vec::new();
        }
        self.taps
            .iter()
            .filter(|t| !self.held.iter().any(|h| h == *t))
            .filter(|t| !self.carrier.iter().any(|c| c == *t))
            .cloned()
            .collect()
    }

    /// "2 of 8 firecode taps are busy", with the clause that says there is no room. `busy` counts
    /// live VMs and taps with carrier, whichever is more: a dead VM's tap is not free.
    pub fn busy_line(&self) -> String {
        let head = format!(
            "{} of {} firecode taps are busy",
            self.busy(),
            self.taps.len()
        );
        if self.free() == 0 {
            format!("{head}; none is free")
        } else {
            head
        }
    }

    /// The taps with carrier that NO live VM's jail claims: the guest is gone and the tap was
    /// never given back. These are the slots a start cannot use and no VM list explains, so a
    /// refusal names them separately - and they are why `busy` counts carrier and not only the
    /// live VMs.
    pub fn stale(&self) -> Vec<String> {
        self.carrier
            .iter()
            .filter(|c| !self.held.iter().any(|h| h == *c))
            .cloned()
            .collect()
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

/// Where a caller reads the box's VM capacity, so a start is decided on a stated answer and not
/// on whatever `/sys/class/net` holds on the machine the test runs on. Production hands in
/// [`Here`]; a test hands in a `Capacity` it built itself.
pub trait Source: Send + Sync {
    /// `None` is no facts, and no facts moves nothing and refuses nothing.
    fn capacity(&self) -> Option<Capacity>;
}

/// The box this runs on. The production [`Source`], and the one place a start asks [`here`].
pub struct Here;

impl Source for Here {
    fn capacity(&self) -> Option<Capacity> {
        here()
    }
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
    let carrier: Vec<String> = taps
        .iter()
        .filter(|t| has_carrier(net_dir, t))
        .cloned()
        .collect();
    Some(Capacity {
        taps,
        held: held_taps,
        live: vms.len(),
        carrier,
        vms,
    })
}

#[cfg(test)]
mod tests;
