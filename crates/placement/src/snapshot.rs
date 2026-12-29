//! One reading of the fleet: doors, hosts and what the service itself holds. Built by the readers
//! on a beat; the ladder only reads it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// A host flag that keeps every start off a machine.
pub const FLAG_OUT: &str = "out";

/// A host flag that marks a machine for rust builds.
pub const FLAG_BUILD: &str = "build";

/// `<class>-only`: the machine takes starts of that class and nothing else.
pub const ONLY_SUFFIX: &str = "-only";

/// Where the facts were read from, so a refusal names the file to edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {
    pub providers: String,
    pub hosts: String,
}

impl Default for Files {
    fn default() -> Files {
        Files {
            providers: "providers.toml".into(),
            hosts: "hosts.toml".into(),
        }
    }
}

/// A model door, as `providers.toml` declares it and its server reads now.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Door {
    pub name: String,
    pub model: String,
    /// Doors posting to one server share its seats: a llama-router pool is one door's worth.
    pub pool: String,
    pub window: Option<u64>,
    pub vision: bool,
    /// Billed per token (no `hosting = "self"`).
    pub metered: bool,
    /// `max_concurrent`, when declared.
    pub cap: Option<usize>,
    /// The server's own busy count, when it answered.
    pub taken: Option<usize>,
    /// Past its quota, or in the limit ledger.
    pub quota_out: bool,
    /// Learned share of failed starts on this door, 0..1.
    pub fail_rate: Option<f64>,
    /// Learned fail share per need class, where enough turns of that class were seen.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fail_by_need: BTreeMap<String, f64>,
    /// Learned decode rate, tokens per second.
    pub tps: Option<f64>,
    /// Output price per million tokens; 0 for a self-hosted door.
    pub price: Option<f64>,
}

/// A pool's seats: every door on one server, summed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Seats {
    pub cap: Option<usize>,
    pub taken: Option<usize>,
}

impl Seats {
    pub fn free(self) -> Option<usize> {
        Some(self.cap?.saturating_sub(self.taken?))
    }

    pub fn full(self) -> bool {
        self.free() == Some(0)
    }
}

/// Whether a host answered its last probe.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "why")]
pub enum Probe {
    #[default]
    NotAsked,
    Ok,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HostState {
    pub name: String,
    pub flags: Vec<String>,
    pub reserve: u32,
    pub cores: Option<u64>,
    /// cores - load - reserve, when probed.
    pub spare: Option<f64>,
    pub probe: Probe,
    /// A build host: flagged `build`, or `rustc_wrapper`, `cargo_home` or `stable_paths` declared.
    pub rust: bool,
    /// Holds the box's `gate` build slot now.
    pub gate_held: bool,
    /// Sessions placed there recently.
    pub placed: usize,
    /// A firecode guest could boot there RIGHT NOW: the box answered, has made at least one
    /// `fccode*` tap, and one of them is free. `Some(false)` is the box with no tap at all - never
    /// made, or gone after a reboot - where nothing frees a slot by waiting. Everything else is
    /// `None`: the box was not read, or was read without its busy count, or has taps with every
    /// one held (which `vm_free` says better than this field does). Rule 8 reads this together
    /// with `[seat] default` on the request, so a `true` here is an offer of a guest to a seat
    /// that wants one and never a guest forced on a seat whose file says the machine.
    pub vm_ready: Option<bool>,
    /// Taps free for a new guest there now. `None` when the box was never read; `Some(0)` is a box
    /// that hosts guests but has none for THIS one - a live VM holds its tap, a dead one keeps its
    /// carrier - so a start that boots anyway waits minutes to die in `firecode up`.
    pub vm_free: Option<usize>,
}

impl HostState {
    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f.eq_ignore_ascii_case(flag))
    }

    pub fn out(&self) -> bool {
        self.has_flag(FLAG_OUT)
    }

    /// The class a `<class>-only` flag restricts this host to.
    pub fn only_class(&self) -> Option<String> {
        self.flags.iter().find_map(|f| {
            f.to_ascii_lowercase()
                .strip_suffix(ONLY_SUFFIX)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
        })
    }

    /// Whether the host's flags name `class`, as itself or as `<class>-only`.
    pub fn has_class(&self, class: &str) -> bool {
        self.has_flag(class)
            || self
                .only_class()
                .is_some_and(|c| c.eq_ignore_ascii_case(class))
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Snapshot {
    /// This box's host name: where a start with no host need runs its tools.
    pub local: String,
    pub doors: Vec<Door>,
    pub hosts: Vec<HostState>,
    pub files: Files,
    /// `[default] provider`, ranked first among equals.
    pub default_door: Option<String>,
    /// `[fallback]` order, ranked next.
    pub fallback: Vec<String>,
    /// Seats the service holds per pool, one requester per seat.
    #[serde(default)]
    pub held: BTreeMap<String, Vec<String>>,
    /// Requesters with a queued start that fits a pool but finds it full.
    #[serde(default)]
    pub waiters: BTreeMap<String, BTreeSet<String>>,
}

impl Snapshot {
    pub fn door(&self, name: &str) -> Option<&Door> {
        self.doors
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
    }

    pub fn host(&self, name: &str) -> Option<&HostState> {
        self.hosts
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
    }

    pub fn host_names(&self) -> Vec<String> {
        self.hosts.iter().map(|h| h.name.clone()).collect()
    }

    /// The pool's seats: caps summed over its doors, the server's count, and the service's own
    /// holds when they are more than the server has seen yet.
    pub fn seats(&self, pool: &str) -> Seats {
        let doors: Vec<&Door> = self.doors.iter().filter(|d| d.pool == pool).collect();
        let caps: Vec<usize> = doors.iter().filter_map(|d| d.cap).collect();
        let cap = (!caps.is_empty()).then(|| caps.iter().sum());
        let read = doors.iter().filter_map(|d| d.taken).max();
        let held = self.held.get(pool).map_or(0, Vec::len);
        let taken = match read {
            Some(r) => Some(r.max(held)),
            None if held > 0 => Some(held),
            None => None,
        };
        Seats { cap, taken }
    }

    /// Seats `requester` holds in `pool`.
    pub fn held_by(&self, pool: &str, requester: &str) -> usize {
        self.held
            .get(pool)
            .map_or(0, |v| v.iter().filter(|r| *r == requester).count())
    }

    /// Whether a requester holding fewer of `pool`'s seats than `requester` waits for it. Fewer,
    /// not any: two waiters at the same share must not both leave a free seat idle.
    pub fn contended(&self, pool: &str, requester: &str) -> bool {
        let mine = self.held_by(pool, requester);
        self.waiters.get(pool).is_some_and(|w| {
            w.iter()
                .any(|r| r != requester && self.held_by(pool, r) < mine)
        })
    }

    /// Rank among equals: `[default]` first, then `[fallback]` order, then the rest.
    pub fn rank(&self, door: &str) -> usize {
        if self
            .default_door
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case(door))
        {
            return 0;
        }
        match self
            .fallback
            .iter()
            .position(|f| f.eq_ignore_ascii_case(door))
        {
            Some(i) => 1 + i,
            None => 1 + self.fallback.len(),
        }
    }
}
