//! What would be reaped and why - the read-only plan (`docs/lifecycle.md` d.6 step 4, d.9).
//!
//! Nothing here acts. A verdict is a sentence and a time, and G1's whole contract is that running
//! this changes neither the store nor the disk: the pass reads what is there, judges it from the
//! owner's state, and says so. The hands are G2 (compute), G3 (work) and G4 (caches and records).

use std::collections::BTreeMap;
use std::path::Path;

use letibot_tokencore::store::{
    HoldingClass, HoldingState, OwnerKind, OwnerRow, OwnerState, Result as StoreResult, Store,
};

use super::autoarchive::Here;
use super::{
    Found, Places, SCRATCH_KIND, discover_all, human_bytes, human_millis, kept_scratch_said,
    scratch_kept_until, unowned,
};
use crate::exec::scope::ScopeUse;

/// How long a closed owner's work is kept once the queue proved it landed (`docs/lifecycle.md`
/// d.3's settle triggers).
pub const LANDED_GRACE_MS: i64 = 60 * 60 * 1000;

/// How long a closed, unlanded owner's work is kept: a day to fetch or restore it, then it is
/// archived and removed.
pub const UNLANDED_GRACE_MS: i64 = 24 * 60 * 60 * 1000;

/// The kind a job kept across a restart is listed as.
pub const DETACHED_JOB: &str = "job";

/// What the plan says about one holding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It would go now, and why.
    Now(String),
    /// It would go at that instant, unix ms, and why.
    At(i64, String),
    /// It stays, and why. A verdict that reaps nothing is a verdict: "not being able to tell is a
    /// reason to keep".
    Keep(String),
}

impl Verdict {
    /// `reap now`, `reap at`, `keep`: the word a row leads with.
    pub fn word(&self) -> &'static str {
        match self {
            Verdict::Now(_) => "reap now",
            Verdict::At(_, _) => "reap at",
            Verdict::Keep(_) => "keep",
        }
    }

    /// The sentence after the word.
    pub fn said(&self) -> &str {
        match self {
            Verdict::Now(why) | Verdict::At(_, why) | Verdict::Keep(why) => why,
        }
    }

    /// Would anything be removed by this row? `false` for every row G1 itself can produce on a
    /// live owner, which is what the package's tests assert.
    pub fn reaps(&self) -> bool {
        matches!(self, Verdict::Now(_) | Verdict::At(_, _))
    }
}

/// One holding as the plan prints it: the store's row merged with what this pass found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingView {
    pub kind: String,
    pub class: HoldingClass,
    pub host: Option<String>,
    pub handle: String,
    pub state: HoldingState,
    pub stamp: String,
    pub bytes: Option<u64>,
    /// How old a cached size is; `None` for a size measured on this call or read from the store.
    pub size_age_ms: Option<u64>,
    /// The size is a lower bound: the walk that measured it hit its deadline or its entry bound.
    /// Drawn `>= 4 MiB` and never as the size, because the reader of a `holds:` row settles on the
    /// number it is given (`docs/lifecycle.md` d.9).
    pub size_partial: bool,
    /// Where its content was preserved, once it was.
    pub archive: Option<String>,
    /// What the resource itself says: a live VM's pid and tap, a cgroup's process count and memory.
    pub why: Option<String>,
    /// The cgroup's own numbers, when this holding IS one the kernel measures: `memory.current`,
    /// `memory.peak` and the OOM counters. `None` for a row the plan could only read from the
    /// store, which is the absence of a measurement rather than a zero.
    pub memory: Option<ScopeUse>,
    /// What would happen to it, and why.
    pub verdict: Verdict,
}

impl HoldingView {
    /// The measured number as text, prefixed `>= ` when the walk that produced it hit its bound: a
    /// truncated walk is a lower bound and must not read as the tree (gap 12-30).
    fn size_text(&self) -> Option<String> {
        self.bytes.map(|bytes| {
            if self.size_partial {
                format!(">= {}", human_bytes(bytes))
            } else {
                human_bytes(bytes)
            }
        })
    }

    /// `6.1 MiB`, or `?` for a size nobody measured - which is said rather than shown as nothing.
    pub fn size(&self) -> String {
        self.size_text().unwrap_or_else(|| "?".into())
    }

    /// The size with its cache age when it came from the background cache: `52 MiB, 3m ago`, or
    /// `>= 52 MiB, 3m ago` when the walk that measured it was truncated.
    pub fn size_with_age(&self) -> String {
        match (self.size_text(), self.size_age_ms) {
            (Some(size), Some(age)) => format!("{size}, {} ago", human_millis(age)),
            _ => self.size(),
        }
    }

    /// One line: `worktree <path> 38G keep — …`.
    pub fn line(&self) -> String {
        // The HANDLE is in the line: a plan row about a worktree that does not say which worktree
        // cannot be acted on (`docs/lifecycle.md` d.9's line names the thing, `wt/pk/r193`).
        let mut out = format!(
            "{} {} {} {}",
            self.kind,
            self.handle,
            self.size(),
            self.verdict.word()
        );
        if let Verdict::At(at, _) = &self.verdict {
            out.push_str(&format!(" (at {})", stamp_of(*at)));
        }
        out.push_str(" — ");
        out.push_str(self.verdict.said());
        if let Some(why) = &self.why
            && !why.is_empty()
            && !self.verdict.said().contains(why.as_str())
        {
            out.push_str(&format!(" [{why}]"));
        }
        out
    }
}

/// One owner and everything the plan says it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerView {
    pub id: String,
    pub kind: OwnerKind,
    pub state: OwnerState,
    pub repo: Option<String>,
    pub closed_ms: Option<i64>,
    /// Held by the operator until, unix ms (`0` for ever).
    pub held_until_ms: Option<i64>,
    /// The idle TTL the owner row names, if any: what `closes in` is measured from.
    pub ttl_ms: Option<i64>,
    /// The last activity, from the owner row: an idle span is measured from it.
    pub lease_ms: i64,
    pub holds: Vec<HoldingView>,
}

impl OwnerView {
    /// The bytes this owner holds, all classes together.
    pub fn bytes(&self) -> u64 {
        self.holds.iter().filter_map(|h| h.bytes).sum()
    }

    /// What the kernel says this owner holds in memory right now, and the most it ever did: its
    /// session cgroup and its VM's run cgroup, read from `memory.current`/`memory.peak` by the
    /// discovery walk (G5, `docs/lifecycle.md` d.7). `(0, 0)` is an owner that runs nothing, which
    /// is a fact; a cgroup nobody could read is simply not counted and says so on its own row.
    pub fn memory(&self) -> (u64, u64) {
        let mut now = 0;
        let mut peak = 0;
        for h in &self.holds {
            if matches!(h.state, HoldingState::Gone) || !matches!(h.kind.as_str(), "scope" | "vm") {
                continue;
            }
            if let Some(u) = &h.memory {
                now += u.memory_current.unwrap_or(0);
                peak += u.memory_peak.unwrap_or(0);
            }
        }
        (now, peak)
    }

    /// `session s-… (live, 3 procs)` - the heading of its block in the plan.
    pub fn heading(&self, now_ms: i64) -> String {
        let mut out = format!("{} {}", self.kind.noun(), self.id);
        out.push_str(&format!(" ({})", self.state.word()));
        if self.kind != OwnerKind::Session {
            out.push_str(&format!(", idle {}", human_millis(self.idle_for(now_ms))));
        }
        if let Some(until) = self.held_until_ms {
            out.push_str(&match until {
                0 => ", held for ever by the operator".to_string(),
                u => format!(
                    ", held by the operator for {}",
                    human_millis((u - now_ms).max(0) as u64)
                ),
            });
        }
        out
    }

    /// How long since this owner last did anything: the lease is the clock an idle TTL is measured
    /// from, so it is also the number a caller asks for.
    pub fn idle_for(&self, now_ms: i64) -> u64 {
        (now_ms - self.lease_ms).max(0) as u64
    }

    /// The single `holds:` line (`docs/lifecycle.md` d.9), which `--status`, `leticode_status` and
    /// `letibot holds` all print: what this owner holds, its sizes, and how long it has been quiet.
    pub fn holds_line(&self, now_ms: i64) -> String {
        let mut parts: Vec<String> = Vec::new();
        for h in &self.holds {
            if matches!(h.state, HoldingState::Gone) {
                continue;
            }
            parts.push(match h.kind.as_str() {
                "scope" => format!("scope {}", h.why.clone().unwrap_or_default()),
                "vm" => format!("vm {} ({})", h.handle, h.size_with_age()),
                "daemon" => format!("daemon {}", h.handle),
                // d.9's line names the thing - `wt pk/r193`, not a bare size - because the reader
                // of a `holds:` row is deciding what to settle.
                "worktree" => format!(
                    "wt {} ({})",
                    std::path::Path::new(&h.handle)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| h.handle.clone()),
                    h.size_with_age()
                ),
                "branch" => format!("branch {} ({})", h.handle, h.size_with_age()),
                DETACHED_JOB => format!("job {} detached", h.handle),
                other => format!("{other} {}", h.size_with_age()),
            });
        }
        let mut line = format!("holds: {}", parts.join(", "));
        if parts.is_empty() {
            line = "holds: nothing on this box".to_string();
        }
        line.push_str(&format!(" · idle {}", human_millis(self.idle_for(now_ms))));
        if self.state.compute_gone() {
            line.push_str(&format!(", {} (no compute)", self.state.word()));
        } else if let Some(ttl) = self.idle_ttl_ms() {
            let left = ttl - self.idle_for(now_ms) as i64;
            if left > 0 && self.kind != OwnerKind::Session {
                line.push_str(&format!(", closes in {}", human_millis(left as u64)));
            }
        }
        line
    }

    /// The idle TTL the owner row names, if any.
    pub fn idle_ttl_ms(&self) -> Option<i64> {
        self.ttl_ms
    }
}

/// A directory or a cache directory that names no owner this store knows: reported, never reaped
/// (`docs/lifecycle.md` d.4 rules 3 and 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stranger {
    pub handle: String,
    pub owner: String,
    pub kind: String,
    pub bytes: Option<u64>,
    pub why: String,
}

impl Stranger {
    pub fn line(&self) -> String {
        format!(
            "{} {} — {}",
            self.kind,
            self.bytes.map(human_bytes).unwrap_or_else(|| "?".into()),
            self.why
        )
    }
}

/// One project's spill store under `<data dir>/spills/` or a recorded `--spill-dir` root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillHolding {
    pub project: String,
    pub path: std::path::PathBuf,
    pub usage: crate::spill::Usage,
    /// Under a `--spill-dir` root, not the data dir: the line names where.
    pub elsewhere: bool,
    /// An older daemon's per-session directory, read but never written.
    pub legacy: bool,
}

impl SpillHolding {
    pub fn line(&self) -> String {
        let mut line = format!(
            "spills {} — {} in {} spill(s), {} evicted, kept: only the store's budget evicts",
            self.project,
            human_bytes(self.usage.bytes),
            self.usage.spills,
            self.usage.evicted
        );
        if self.legacy {
            line.push_str(", an older daemon's per-session store");
        }
        if self.elsewhere {
            line.push_str(&format!(", at {}", self.path.display()));
        }
        line
    }
}

/// The data dir's stores, then each recorded `--spill-dir` root's.
pub fn all_spill_holdings(spills: &std::path::Path) -> Vec<SpillHolding> {
    let mut out = spill_holdings(spills);
    for root in crate::spill::recorded_roots(spills) {
        out.extend(spill_holdings(&root).into_iter().map(|mut h| {
            h.elsewhere = true;
            h
        }));
    }
    out
}

/// Every project store under `root`, biggest first.
pub fn spill_holdings(root: &std::path::Path) -> Vec<SpillHolding> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<SpillHolding> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let project = e.file_name().to_string_lossy().into_owned();
            SpillHolding {
                legacy: crate::spill::is_legacy_dir(&project),
                project,
                usage: crate::spill::DirStore::usage(&e.path()),
                path: e.path(),
                elsewhere: false,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.usage
            .bytes
            .cmp(&a.usage.bytes)
            .then_with(|| a.project.cmp(&b.project))
    });
    out
}

/// The whole plan: every owner on this box, then what the places hold that no owner claims.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub owners: Vec<OwnerView>,
    /// Directories and copies that look like letibot's and name no owner the store knows.
    pub looks_like_ours: Vec<Stranger>,
    /// Each project's spill store. Not an owner's: a spill follows the conversation, so no reap
    /// removes one and only the store's own budget evicts.
    pub spills: Vec<SpillHolding>,
    /// Daemon logs, store journals and job captures: the box's files that grow on their own.
    pub bounded: Vec<super::logs::BoundedHolding>,
    /// The `target/` of every gate placement on this box: the merge gate's build caches. No owner
    /// row names one - a gate leaves no owner - so this is the one holding read off the disk with
    /// no stamp, and it is read only by a caller that knows where the gates build
    /// ([`Plan::read_gate_caches`]).
    pub gate_caches: Vec<super::gate_cache::Placement>,
    /// The instant the plan was built.
    pub now_ms: i64,
    /// What the user manager holds, when `letibot gc` asked it: the unit table is G5's, and
    /// `holds` does not ask, because a plan a model reads on every turn must not shell out.
    pub systemd: Option<crate::lifecycle::UnitTable>,
    /// Why the manager could not be asked, when it could not. A box with no user manager is a
    /// fact the plan prints - not a reason for it to fail.
    pub systemd_why: Option<String>,
}

impl Plan {
    /// The bytes each class holds, summed over every owner.
    pub fn totals(&self) -> BTreeMap<&'static str, u64> {
        let mut out: BTreeMap<&'static str, u64> = BTreeMap::new();
        for o in &self.owners {
            for h in &o.holds {
                if matches!(h.state, HoldingState::Gone) {
                    continue;
                }
                *out.entry(h.class.word()).or_default() += h.bytes.unwrap_or(0);
            }
        }
        out
    }

    /// How many holdings the plan would remove, and their bytes: the one number that says whether a
    /// plan is worth acting on, and `0` for the only answer G1 can give about a live session.
    pub fn would_reap(&self) -> (usize, u64) {
        let mut n = 0;
        let mut bytes = 0;
        for o in &self.owners {
            for h in o.holds.iter().filter(|h| h.verdict.reaps()) {
                n += 1;
                bytes += h.bytes.unwrap_or(0);
            }
        }
        (n, bytes)
    }

    /// `letibot holds --top`: owners by the memory they hold, biggest first, and then the box's own
    /// `MemAvailable` - the number that says whether the biggest of them is why the box is short.
    /// Nobody's cgroup is guessed at: an owner with none is `0 B`, which is what it runs.
    pub fn top(&self) -> String {
        let mut rows: Vec<(&str, &str, u64, u64)> = self
            .owners
            .iter()
            .map(|o| {
                let (now, peak) = o.memory();
                (o.kind.word(), o.id.as_str(), now, peak)
            })
            .collect();
        rows.sort_by_key(|(_, _, now, peak)| std::cmp::Reverse((*now, *peak)));
        let mut out = String::new();
        for (kind, id, now, peak) in &rows {
            out.push_str(&format!(
                "{:>10} now  {:>10} peak  {kind} {id}\n",
                human_bytes(*now),
                human_bytes(*peak)
            ));
        }
        match crate::exec::memory::Meminfo::read() {
            Some(m) => out.push_str(&format!(
                "box: {} available of {} · {} owner(s) measured\n",
                human_bytes(m.available),
                human_bytes(m.total),
                rows.len()
            )),
            None => out.push_str(
                "box: `/proc/meminfo` cannot be read here, so this box's free memory is unknown\n",
            ),
        }
        out
    }

    /// The operator's plan, grouped by owner, one line per holding, then the strangers
    /// (`docs/lifecycle.md` d.9). A plan that removed nothing says so in as many words.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if self.owners.is_empty() {
            out.push_str("no owners in this store; nothing to plan\n");
        }
        for o in &self.owners {
            out.push_str(&format!("\n{}\n", o.heading(self.now_ms)));
            if o.holds.is_empty() {
                out.push_str("  (nothing found on this box)\n");
            }
            for h in &o.holds {
                out.push_str(&format!("  {}\n", h.line()));
            }
        }
        if !self.spills.is_empty() {
            out.push_str("\nspill stores — part of the conversation, never reaped:\n");
            for sp in &self.spills {
                out.push_str(&format!("  {}\n", sp.line()));
            }
        }
        if !self.bounded.is_empty() {
            out.push_str("\nlogs, journals and captures — bounded by `[gc.logs]`:\n");
            for b in &self.bounded {
                out.push_str(&format!("  {}\n", b.line()));
            }
        }
        if !self.gate_caches.is_empty() {
            let bytes: u64 = self.gate_caches.iter().map(|p| p.bytes).sum();
            out.push_str(&format!(
                "\ngate build caches — one per gate placement, {} in all. A cache nothing has \
                 written to for `[queue] gate_cache_days` is removed when the next gate starts:\n",
                human_bytes(bytes)
            ));
            for p in &self.gate_caches {
                out.push_str(&format!("  {}\n", p.line(self.now_ms)));
            }
        }
        if !self.looks_like_ours.is_empty() {
            out.push_str(
                "\nunrecorded — looks like ours, and nothing here proves whose. Not reaped by \
                 anything; `letibot gc --adopt PATTERN` takes one under an owner:\n",
            );
            for s in &self.looks_like_ours {
                out.push_str(&format!("  {} — {}\n", s.handle, s.line()));
            }
        }
        let (n, bytes) = self.would_reap();
        let totals = self
            .totals()
            .into_iter()
            .map(|(class, b)| format!("{class} {}", human_bytes(b)))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "\nwould be reaped: {} ({})\nheld: {totals}\n",
            match n {
                0 => "nothing".to_string(),
                1 => "1 holding".to_string(),
                n => format!("{n} holdings"),
            },
            human_bytes(bytes)
        ));
        out.push_str("this is a plan: nothing was removed, and nothing was stopped.\n");
        if let Some(t) = &self.systemd {
            out.push_str(&format!("{}\n", t.line()));
        } else if let Some(why) = &self.systemd_why {
            out.push_str(&format!("user manager: {why}\n"));
        }
        out
    }

    /// The plan as JSON: what a bridge tool answers, so an agent reads the same facts the operator
    /// prints without parsing prose.
    pub fn to_json(&self) -> serde_json::Value {
        let owners: Vec<serde_json::Value> = self
            .owners
            .iter()
            .map(|o| {
                serde_json::json!({
                    "owner": o.id,
                    "kind": o.kind.word(),
                    "state": o.state.word(),
                    "repo": o.repo,
                    "closed_ms": o.closed_ms,
                    "held_until_ms": o.held_until_ms,
                    "idle_ms": o.idle_for(self.now_ms),
                    "bytes": o.bytes(),
                    "holds": o.holds.iter().map(|h| serde_json::json!({
                        "kind": h.kind,
                        "class": h.class.word(),
                        "host": h.host,
                        "handle": h.handle,
                        "state": h.state.word(),
                        "stamp": h.stamp,
                        "bytes": h.bytes,
                        "size": h.size(),
                        "size_partial": h.size_partial,
                        "size_age_ms": h.size_age_ms,
                        "archive": h.archive,
                        "why": h.why,
                        "verdict": h.verdict.word(),
                        "verdict_said": h.verdict.said(),
                        "reap_at_ms": match &h.verdict {
                            Verdict::At(at, _) => Some(*at),
                            _ => None,
                        },
                    })).collect::<Vec<_>>(),
                    "holds_line": o.holds_line(self.now_ms),
                })
            })
            .collect();
        let (reaping, bytes) = self.would_reap();
        serde_json::json!({
            "now_ms": self.now_ms,
            "owners": owners,
            "looks_like_ours": self.looks_like_ours.iter().map(|s| serde_json::json!({
                "handle": s.handle,
                "owner": s.owner,
                "kind": s.kind,
                "bytes": s.bytes,
                "why": s.why,
            })).collect::<Vec<_>>(),
            "spills": self.spills.iter().map(|sp| serde_json::json!({
                "project": sp.project,
                "path": sp.path,
                "spills": sp.usage.spills,
                "bytes": sp.usage.bytes,
                "evicted": sp.usage.evicted,
                "elsewhere": sp.elsewhere,
                "legacy": sp.legacy,
            })).collect::<Vec<_>>(),
            "bounded": self.bounded.iter().map(|b| b.to_json()).collect::<Vec<_>>(),
            "gate_caches": self.gate_caches.iter().map(|p| p.json(self.now_ms)).collect::<Vec<_>>(),
            "would_reap": { "holdings": reaping, "bytes": bytes },
            "totals": self.totals().into_iter()
                .map(|(c, b)| (c.to_string(), b))
                .collect::<BTreeMap<String, u64>>(),
            "systemd": self.systemd.as_ref().map(|t| serde_json::json!({
                "units": t.units,
                "limit": crate::lifecycle::systemd::UNIT_LIMIT,
                "ours_failed": t.ours_failed,
                "other_failed": t.other_failed,
                "line": t.line(),
            })),
            "systemd_why": self.systemd_why,
        })
    }

    /// The owners as COUNTS, one row each, and no per-holding list: what a model asking "what do
    /// I hold" needs, because the full list is megabytes of a turn's context for one folder's
    /// owner. Every number is the same one [`Plan::to_json`] reports, so the two cannot disagree.
    pub fn summary_json(&self) -> serde_json::Value {
        let owners: Vec<serde_json::Value> = self
            .owners
            .iter()
            .map(|o| {
                let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
                let mut here = 0usize;
                for h in &o.holds {
                    *counts.entry(h.class.word()).or_default() += 1;
                    if !matches!(h.state, HoldingState::Gone) {
                        here += 1;
                    }
                }
                let (now, peak) = o.memory();
                serde_json::json!({
                    "owner": o.id,
                    "kind": o.kind.word(),
                    "state": o.state.word(),
                    "repo": o.repo,
                    "idle_ms": o.idle_for(self.now_ms),
                    "bytes": o.bytes(),
                    "count": o.holds.len(),
                    "live": here,
                    "counts": counts,
                    "memory_now": now,
                    "memory_peak": peak,
                    "holds_line": o.holds_line(self.now_ms),
                })
            })
            .collect();
        let (reaping, bytes) = self.would_reap();
        serde_json::json!({
            "now_ms": self.now_ms,
            "owners": owners,
            "looks_like_ours": self.looks_like_ours.len(),
            "spills": self.spills.len(),
            "bounded": self.bounded.len(),
            "gate_caches": self.gate_caches.iter().map(|p| p.json(self.now_ms)).collect::<Vec<_>>(),
            "would_reap": { "holdings": reaping, "bytes": bytes },
            "totals": self.totals().into_iter()
                .map(|(c, b)| (c.to_string(), b))
                .collect::<BTreeMap<String, u64>>(),
            "full": false,
            "more": "the rows themselves are `full: true` — one owner of a build folder holds \
                     tens of thousands of them and the list is megabytes",
        })
    }

    /// The gate build caches under `roots`, read off the disk - a gate leaves no owner row, so
    /// this is the one holding the plan cannot find through the store. A read-only caller (a
    /// person, or an agent over the bridge) says where the box's gates build; nothing here does.
    pub fn read_gate_caches(&mut self, roots: &super::gate_cache::Roots, here: &Here) -> &mut Self {
        self.gate_caches = super::gate_cache::placements(roots, here);
        self
    }
}

/// The box's logs, journals and captures, as the plan lists them.
pub fn bounded_holdings(
    places: &Places,
    store: &Store,
    now_ms: i64,
) -> Vec<super::logs::BoundedHolding> {
    let policy = &places.settings.logs;
    let mut out = super::logs::log_holdings(&places.daemon_logs, policy);
    out.extend(super::logs::wal_holdings(&places.data_dir));
    out.extend(super::logs::capture_holding(&places.box_dir(), policy));
    let root = super::session_logs_dir(places);
    out.extend(super::logs::session_log_holding(
        &root,
        policy,
        &session_ages(store),
        now_ms,
    ));
    out
}

/// What the session-log age rule needs from the store: when each session was archived, and whether
/// its owner root is still open - a session the store holds open is one a daemon may be writing,
/// and its logs are never aged out under it.
pub fn session_ages(store: &Store) -> BTreeMap<String, super::logs::SessionAge> {
    let open: std::collections::BTreeSet<String> = store
        .owners()
        .unwrap_or_default()
        .into_iter()
        .filter(|o| o.state != OwnerState::Closed)
        .map(|o| o.id)
        .collect();
    store
        .list_sessions_archived(letibot_tokencore::store::Archived::Yes)
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let live = open.contains(&s.id);
            (
                s.id,
                super::logs::SessionAge {
                    archived_ms: s.archived_ms,
                    live,
                },
            )
        })
        .collect()
}

/// Build the plan: every owner in `store` (or the one named), its holdings from the rows merged
/// with a fresh discovery walk, and whatever the places hold that no owner claims. Reads only.
pub fn plan(store: &Store, places: &Places, only: Option<&str>, now_ms: i64) -> StoreResult<Plan> {
    let owners: Vec<OwnerRow> = match only {
        Some(id) => store.owner(id)?.into_iter().collect(),
        None => store.owners()?,
    };
    let known: std::collections::BTreeSet<String> =
        store.owners()?.into_iter().map(|o| o.id).collect();
    let here = Here {
        host: places.box_id.clone(),
        pid: std::process::id(),
        proc_root: places.proc_root.clone(),
        rundir: places.rundir.clone(),
    };
    let in_use = InUse { store, here: &here };
    let mut out = Plan {
        owners: Vec::new(),
        looks_like_ours: Vec::new(),
        spills: all_spill_holdings(&places.data_dir.join(crate::spill::SPILLS_DIR)),
        bounded: bounded_holdings(places, store, now_ms),
        gate_caches: Vec::new(),
        now_ms,
        systemd: None,
        systemd_why: None,
    };
    for owner in &owners {
        let rows = store.holdings_of(&owner.id)?;
        let found: BTreeMap<HoldKey, Found> = discover_all(store, owner, places)
            .into_iter()
            .map(|f| ((f.kind.clone(), f.host.clone(), f.handle.clone()), f))
            .collect();
        let mut holds = merged_holds(&rows, &found, places);
        for h in &mut holds {
            h.verdict = judge(owner, h, places, now_ms, Some(&in_use));
        }
        out.owners.push(owner_view(owner, holds));
    }
    out.looks_like_ours = unowned(places, &known)
        .into_iter()
        .map(|f| Stranger {
            handle: f.handle,
            owner: f.owner,
            kind: f.kind,
            bytes: f.bytes,
            why: f
                .why
                .unwrap_or_else(|| "it looks like ours and nothing proves whose".into()),
        })
        .collect();
    Ok(out)
}

type HoldKey = (String, Option<String>, String);

fn owner_view(owner: &OwnerRow, holds: Vec<HoldingView>) -> OwnerView {
    OwnerView {
        id: owner.id.clone(),
        kind: owner.kind,
        state: owner.state,
        repo: owner.repo.clone(),
        closed_ms: owner.closed_ms,
        held_until_ms: owner.held_until_ms,
        ttl_ms: owner.idle_ttl_ms,
        lease_ms: owner.lease_ms,
        holds,
    }
}

/// One owner's holdings as the store's rows merged with what discovery found. No verdict is
/// judged here: the caller either judges in full or only renders the status line.
fn merged_holds(
    rows: &[letibot_tokencore::store::HoldingRow],
    found: &BTreeMap<HoldKey, Found>,
    places: &Places,
) -> Vec<HoldingView> {
    let mut holds = Vec::new();
    for row in rows {
        // A job a restart kept: no walk finds it, so its row and its stamp are what is said.
        if row.kind == DETACHED_JOB {
            if row.state != HoldingState::Gone {
                holds.push(HoldingView {
                    kind: row.kind.clone(),
                    class: row.class,
                    host: row.host.clone(),
                    handle: row.handle.clone(),
                    state: row.state,
                    stamp: row.stamp.clone(),
                    bytes: None,
                    size_age_ms: None,
                    size_partial: false,
                    archive: None,
                    why: row.why.clone(),
                    memory: None,
                    verdict: Verdict::Keep(String::new()),
                });
            }
            continue;
        }
        let key = (row.kind.clone(), row.host.clone(), row.handle.clone());
        let view = match found.get(&key) {
            Some(f) => {
                let (bytes, size_age_ms, size_partial) = match f.bytes {
                    Some(bytes) => (Some(bytes), f.size_age_ms, f.size_partial),
                    // A number only the store's row carries is nobody's fresh measurement: the
                    // lower bound travels with the size that was just walked.
                    None => (row.bytes, None, false),
                };
                HoldingView {
                    kind: row.kind.clone(),
                    class: row.class,
                    host: row.host.clone(),
                    handle: row.handle.clone(),
                    // A stuck holding is carried as stuck: the plan keeps naming it and finding
                    // the resource again does not start the step over in the dark.
                    state: if row.state == HoldingState::Stuck {
                        HoldingState::Stuck
                    } else {
                        HoldingState::Held
                    },
                    stamp: f.stamp.clone(),
                    bytes,
                    size_age_ms,
                    size_partial,
                    archive: row.archive.clone(),
                    why: f.why.clone().or_else(|| row.why.clone()),
                    memory: f.use_,
                    verdict: Verdict::Keep(String::new()),
                }
            }
            None => HoldingView {
                kind: row.kind.clone(),
                class: row.class,
                host: row.host.clone(),
                handle: row.handle.clone(),
                // The walk sees this box. A row on another machine is not "not found" - it is
                // nobody's look, so the row's own state is the only witness there is.
                state: if row.host.as_deref().is_some_and(|h| h != places.box_id) {
                    row.state
                } else {
                    HoldingState::Gone
                },
                stamp: row.stamp.clone(),
                bytes: row.bytes,
                size_age_ms: None,
                size_partial: false,
                archive: row.archive.clone(),
                why: row.why.clone(),
                memory: None,
                verdict: Verdict::Keep(String::new()),
            },
        };
        holds.push(view);
    }
    // Found and not in the store: a resource the index has not learned yet. A plan reports it
    // as it is rather than hiding it - that is the case `refresh` exists to write down.
    for (key, f) in found {
        let (kind, host, handle) = key;
        if rows
            .iter()
            .any(|r| r.kind == *kind && r.host == *host && r.handle == *handle)
        {
            continue;
        }
        holds.push(HoldingView {
            kind: kind.clone(),
            class: f.class,
            host: host.clone(),
            handle: handle.clone(),
            state: HoldingState::Held,
            stamp: f.stamp.clone(),
            bytes: f.bytes,
            size_age_ms: f.size_age_ms,
            size_partial: f.size_partial,
            archive: None,
            why: f.why.clone(),
            memory: f.use_,
            verdict: Verdict::Keep(String::new()),
        });
    }
    holds
}

/// One owner's status line plan, for `leticode_status`: only this owner, sizes read from the
/// background cache, and none of the box-wide stranger, log or gate-cache scans. A request
/// thread never walks an owner's tree here; the worker fills the cache and a later call shows it.
pub fn owner_status(store: &Store, places: &Places, only: &str) -> StoreResult<Option<OwnerView>> {
    let Some(owner) = store.owner(only)? else {
        return Ok(None);
    };
    let rows = store.holdings_of(&owner.id)?;
    let found: BTreeMap<HoldKey, Found> = super::discover_all_cached(store, &owner, places)
        .into_iter()
        .map(|f| ((f.kind.clone(), f.host.clone(), f.handle.clone()), f))
        .collect();
    let holds = merged_holds(&rows, &found, places);
    Ok(Some(owner_view(&owner, holds)))
}

/// The one in-use predicate, handed to [`judge`] read-only: the same witness the executor asks
/// before a destructive step (`in_use::why_kept`), so the plan cannot promise a removal the
/// settle step refuses. `None` is the pure verdict of the owner's state alone.
pub struct InUse<'a> {
    pub store: &'a Store,
    pub here: &'a Here,
}

impl InUse<'_> {
    /// Why this holding's tree is in use, when it is: work on this box, whose handle is a path
    /// that exists. Everything else the executor never asks about.
    fn keeps(&self, h: &HoldingView) -> Option<String> {
        if h.class != HoldingClass::Work || h.host.as_deref().is_some_and(|h| !h.is_empty()) {
            return None;
        }
        let path = Path::new(&h.handle);
        if !path.exists() {
            return None;
        }
        super::in_use::why_kept(path, Some(self.store), self.here)
    }
}

/// Whether one holding would be reaped, and why. Pure in its owner-state half, so every case is
/// asserted without a disk; the `in_use` witness, when one is handed in, is the executor's own
/// keep, checked first so the two can never disagree.
pub fn judge(
    owner: &OwnerRow,
    h: &HoldingView,
    places: &Places,
    now_ms: i64,
    in_use: Option<&InUse<'_>>,
) -> Verdict {
    if let Some(why) = in_use.and_then(|u| u.keeps(h)) {
        return Verdict::Keep(format!("in use - {why}"));
    }
    if matches!(h.state, HoldingState::Gone) {
        return Verdict::Keep(
            "its row is here and the resource is not on this box: nothing to remove".into(),
        );
    }
    if h.state == HoldingState::Stuck {
        return Verdict::Keep(format!(
            "a reap step failed twice on this {kind}, so nothing further is removed for it until \
             `letibot gc --log {owner}` is read and settled",
            kind = h.kind,
            owner = owner.id,
        ));
    }
    if owner.held(now_ms) {
        return Verdict::Keep(match owner.held_until_ms {
            Some(0) => "the operator holds this owner for ever".to_string(),
            Some(until) => format!(
                "the operator holds this owner for another {}",
                human_millis((until - now_ms).max(0) as u64)
            ),
            None => "the operator holds this owner".to_string(),
        });
    }
    if let Some(host) = &h.host
        && host != &places.box_id
    {
        // These bytes are on a machine this box can only reach over ssh, and the one that removes
        // them is the host's own pass or this box's, in the disk turn. A settled owner's build
        // output is the bytes xmg ran out of, so the plan names them instead of keeping them.
        return match owner.state {
            OwnerState::Settled | OwnerState::Swept => Verdict::Now(format!(
                "its owner is `{}`: when this box's pass reaches `{host}` it frees that host's \
                 build output and its ledgers, and keeps its owner.json",
                owner.state.word()
            )),
            _ => Verdict::Keep(format!(
                "it is on `{host}`: that host's own pass reads it (G4), and this box cannot see it"
            )),
        };
    }
    match owner.state {
        OwnerState::Live => Verdict::Keep(format!(
            "its owner is `live`: the {} is in use, and nothing here acts on a live owner",
            h.kind
        )),
        OwnerState::Closing => Verdict::Keep(
            "its owner is `closing`: its compute is being reaped by the daemon that closed it"
                .into(),
        ),
        OwnerState::Stuck => Verdict::Keep(format!(
            "its owner is `stuck` — a reap step failed twice, so nothing further is removed until \
             `letibot gc --log {}` is read and settled",
            owner.id
        )),
        OwnerState::Closed | OwnerState::Settling | OwnerState::Settled | OwnerState::Swept => {
            match h.class {
                HoldingClass::Compute => Verdict::Now(format!(
                    "its owner is `{}`: compute ends at close, and the session can be reopened",
                    owner.state.word()
                )),
                HoldingClass::Cache if h.kind == SCRATCH_KIND => {
                    // The scratch is the one cache with nothing to rebuild it: the screenshot, the
                    // metrics file, the triage page a package wrote. It goes `[gc] scratch_keep`
                    // after the close rather than at it, and the row says where it is while it
                    // waits, so a person told only `reap at` can still go and look.
                    let keep = places.settings.scratch_keep();
                    match scratch_kept_until(owner, keep, now_ms) {
                        Some(until) if now_ms < until => Verdict::At(
                            until,
                            format!(
                                "its owner is `{}`: a scratch holds what the owner wrote, not what \
                                 a build rebuilds, so {} — `letibot hold {}` keeps it longer",
                                owner.state.word(),
                                kept_scratch_said(Path::new(&h.handle), until, now_ms),
                                owner.id
                            ),
                        ),
                        Some(until) => Verdict::Now(format!(
                            "its scratch keep of {} is over: {} has stood since {} and nothing \
                             claimed it",
                            human_millis(keep as u64),
                            h.handle,
                            stamp_of(owner.closed_at().unwrap_or(until - keep))
                        )),
                        None => Verdict::Keep(
                            "its owner's compute has not gone: the scratch is in use".into(),
                        ),
                    }
                }
                HoldingClass::Cache => Verdict::Now(format!(
                    "its owner is `{}`: a cache is rebuilt, never kept past the owner",
                    owner.state.word()
                )),
                HoldingClass::Work => {
                    let base = owner.closed_at().unwrap_or(now_ms);
                    let (grace, why) = match &owner.landed_sha {
                        Some(sha) => (
                            LANDED_GRACE_MS,
                            format!("its owner's work landed at {}", short(sha)),
                        ),
                        None => (
                            UNLANDED_GRACE_MS,
                            "its owner's work is not proved landed".to_string(),
                        ),
                    };
                    let at = base + grace;
                    let archive = format!(
                        "its work is archived to `refs/letibot/archive/{}/` and read back first",
                        owner.id
                    );
                    if owner.state == OwnerState::Settled || owner.state == OwnerState::Swept {
                        return Verdict::Now(format!(
                            "its owner is `{}` — {archive}",
                            owner.state.word()
                        ));
                    }
                    if now_ms >= at {
                        Verdict::Now(format!("{why} and the grace is over — {archive}"))
                    } else {
                        Verdict::At(at, format!("{why} — {archive}"))
                    }
                }
                HoldingClass::Record => Verdict::Keep(format!(
                    "a record outlives its owner: `letibot gc` archives one and never deletes it on \
                 its own ({})",
                    owner.state.word()
                )),
            }
        }
    }
}

/// A sha as a line says it: the first eight, which is what `git log --oneline` used first.
fn short(sha: &str) -> String {
    sha.chars().take(8).collect()
}

/// An instant as the plan prints it: `2026-11-13 04:12Z`, from unix ms. Written by hand rather
/// than pulled in with a date crate: one format, one place, no dependency.
pub fn stamp_of(at_ms: i64) -> String {
    let secs = at_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);
    let (y, m, d) = civil_of(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}Z",
        time / 3600,
        (time % 3600) / 60
    )
}

/// Days since the epoch to a civil date, by the one algorithm that needs no table
/// (Howard Hinnant's `civil_from_days`).
fn civil_of(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::Settings;

    fn places() -> Places {
        Places {
            gc_root: "/nonexistent/gc".into(),
            box_id: "lab2x1".into(),
            settings: Settings::default(),
            data_dir: "/nonexistent/data".into(),
            rundir: "/nonexistent/run".into(),
            daemon_logs: "/nonexistent/logs".into(),
            firecode_runs: None,
            firecode_cache: None,
            proc_root: "/nonexistent/proc".into(),
            cgroup_fs: "/nonexistent/cgroup".into(),
            docker_engine: None,
        }
    }

    fn owner(state: OwnerState) -> OwnerRow {
        OwnerRow {
            state,
            closed_ms: Some(1_000_000),
            ..OwnerRow::live("s-1", OwnerKind::Package, Some("/w".into()), 0)
        }
    }

    fn holding(class: HoldingClass, kind: &str) -> HoldingView {
        HoldingView {
            kind: kind.into(),
            class,
            host: None,
            handle: format!("/w/{kind}"),
            state: HoldingState::Held,
            stamp: "a stamp".into(),
            bytes: Some(1024),
            size_age_ms: None,
            size_partial: false,
            archive: None,
            why: None,
            memory: None,
            verdict: Verdict::Keep(String::new()),
        }
    }

    /// A truncated measurement is a lower bound and is drawn as one. `1 MiB` for a 4 MiB tree is
    /// what made a seat's `holds:` line lie (gap 12-30): the walk hit its bound and the partial
    /// number read as a measurement, so a settle step judged on bytes that were not all there.
    #[test]
    fn a_truncated_size_is_drawn_as_a_lower_bound() {
        let mut partial = holding(HoldingClass::Work, "worktree");
        partial.bytes = Some(1024 * 1024);
        partial.size_partial = true;
        assert_eq!(partial.size(), ">= 1 MiB");
        partial.size_age_ms = Some(10_000);
        assert_eq!(partial.size_with_age(), ">= 1 MiB, 10s ago");

        let whole = HoldingView {
            size_partial: false,
            ..partial.clone()
        };
        assert_eq!(whole.size(), "1 MiB", "a whole measurement says the size");
        assert_eq!(whole.size_with_age(), "1 MiB, 10s ago");
        let unmeasured = HoldingView {
            bytes: None,
            ..whole
        };
        assert_eq!(
            unmeasured.size(),
            "?",
            "no measurement is said, not shown as nothing"
        );

        let o = OwnerView {
            id: "s-1".into(),
            kind: OwnerKind::Package,
            state: OwnerState::Live,
            repo: None,
            closed_ms: None,
            held_until_ms: None,
            ttl_ms: None,
            lease_ms: 0,
            holds: vec![partial],
        };
        let line = o.holds_line(0);
        assert!(
            line.contains("wt worktree (>= 1 MiB, 10s ago)"),
            "the status line showed a lower bound as the size: {line}"
        );
    }

    /// An owner's memory is its session cgroup plus its VM's run cgroup, both read from the kernel:
    /// `holds --top` orders owners by that sum, biggest first, and prints the box's own available
    /// memory beside it (G5). An owner whose cgroup the walk could not read is not guessed at.
    #[test]
    fn the_top_view_sums_the_cgroups_and_puts_the_biggest_owner_first() {
        let use_ = |now: u64, peak: u64| crate::exec::scope::ScopeUse {
            populated: true,
            procs: 2,
            memory_current: Some(now),
            memory_peak: Some(peak),
            ..Default::default()
        };
        let with = |id: &str, kind: OwnerKind, holds: Vec<HoldingView>| OwnerView {
            id: id.into(),
            kind,
            state: OwnerState::Live,
            repo: None,
            closed_ms: None,
            held_until_ms: None,
            ttl_ms: None,
            lease_ms: 0,
            holds,
        };
        let mut small = holding(HoldingClass::Compute, "scope");
        small.memory = Some(use_(1 << 30, 2 << 30));
        let mut big_scope = holding(HoldingClass::Compute, "scope");
        big_scope.memory = Some(use_(3 << 30, 4 << 30));
        let mut big_vm = holding(HoldingClass::Compute, "vm");
        big_vm.memory = Some(use_(2 << 30, 5 << 30));
        let p = Plan {
            owners: vec![
                with("s-small", OwnerKind::Package, vec![small]),
                with("s-big", OwnerKind::Package, vec![big_scope, big_vm]),
                // A cgroup nobody could read is not a zero it earned, and it is not counted.
                with(
                    "s-blind",
                    OwnerKind::Package,
                    vec![holding(HoldingClass::Cache, "target")],
                ),
            ],
            looks_like_ours: Vec::new(),
            spills: Vec::new(),
            bounded: Vec::new(),
            gate_caches: Vec::new(),
            now_ms: 0,
            systemd: None,
            systemd_why: None,
        };
        assert_eq!(
            p.owners[1].memory(),
            (5 << 30, 9 << 30),
            "scope + vm, current and peak"
        );
        assert_eq!(
            p.owners[2].memory(),
            (0, 0),
            "a target directory holds no memory"
        );
        let top = p.top();
        let lines: Vec<&str> = top.lines().collect();
        assert!(
            lines[0].contains("s-big"),
            "the box's biggest owner is first: {top}"
        );
        assert!(lines[1].contains("s-small"), "{top}");
        assert!(lines[2].contains("s-blind"), "{top}");
        assert!(top.contains("5 GiB now"), "{top}");
        assert!(
            top.contains("available") || top.contains("cannot be read here"),
            "the box's own answer is said, or said to be unknown: {top}"
        );
    }

    /// A live owner loses nothing: every class of holding is kept, and each says why in its own
    /// words rather than one shared silence.
    #[test]
    fn a_live_owner_keeps_every_class_of_holding() {
        let o = owner(OwnerState::Live);
        let p = places();
        for class in [
            HoldingClass::Compute,
            HoldingClass::Work,
            HoldingClass::Cache,
            HoldingClass::Record,
        ] {
            let v = judge(&o, &holding(class, "scope"), &p, 2_000_000, None);
            assert!(!v.reaps(), "{class:?} was reaped under a live owner");
            assert!(v.said().contains("live"), "{v:?}");
        }
    }

    /// A closed owner's compute and caches go now; its scratch waits `[gc] scratch_keep`, said with
    /// the path it waits at; its work waits out its grace; its records stay.
    #[test]
    fn a_closed_owner_loses_compute_and_caches_but_never_records() {
        let o = owner(OwnerState::Closed);
        let p = places();
        assert!(matches!(
            judge(
                &o,
                &holding(HoldingClass::Compute, "scope"),
                &p,
                2_000_000,
                None
            ),
            Verdict::Now(_)
        ));
        assert!(matches!(
            judge(
                &o,
                &holding(HoldingClass::Cache, "target"),
                &p,
                2_000_000,
                None
            ),
            Verdict::Now(_)
        ));
        // The scratch is the cache nothing rebuilds. Until its keep is over the row says where it
        // is, so a person told only `reap at` can still go and look at the screenshots.
        match &judge(
            &o,
            &holding(HoldingClass::Cache, SCRATCH_KIND),
            &p,
            2_000_000,
            None,
        ) {
            Verdict::At(at, why) => {
                assert_eq!(*at, 1_000_000 + crate::lifecycle::SCRATCH_KEEP_MS);
                assert!(
                    why.contains("/w/tmp") && why.contains("is kept until"),
                    "the plan names the kept scratch: {why}"
                );
            }
            other => panic!("a closed owner's scratch should wait its keep: {other:?}"),
        }
        // And past the keep it goes, because nothing claimed it.
        assert!(matches!(
            judge(
                &o,
                &holding(HoldingClass::Cache, SCRATCH_KIND),
                &p,
                1_000_000 + crate::lifecycle::SCRATCH_KEEP_MS + 1,
                None
            ),
            Verdict::Now(_)
        ));
        let work = judge(
            &o,
            &holding(HoldingClass::Work, "worktree"),
            &p,
            2_000_000,
            None,
        );
        match &work {
            Verdict::At(at, why) => {
                assert_eq!(*at, 1_000_000 + UNLANDED_GRACE_MS);
                assert!(why.contains("archive"), "{why}");
            }
            other => panic!("a closed owner's unlanded work should wait its grace: {other:?}"),
        }
        let record = judge(
            &o,
            &holding(HoldingClass::Record, "run"),
            &p,
            2_000_000,
            None,
        );
        assert!(!record.reaps(), "a record was reaped: {record:?}");
    }

    /// Landed work waits an hour, not a day; and past its grace the verdict is `reap now`.
    #[test]
    fn the_grace_is_the_owners_and_it_ends() {
        let p = places();
        let mut o = owner(OwnerState::Closed);
        o.landed_sha = Some("0123456789abcdef".into());
        let work = holding(HoldingClass::Work, "worktree");
        let at = match judge(&o, &work, &p, 1_000_000, None) {
            Verdict::At(at, why) => {
                assert!(why.contains("01234567"), "{why}");
                at
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(at, 1_000_000 + LANDED_GRACE_MS);
        assert!(matches!(
            judge(&o, &work, &p, at + 1, None),
            Verdict::Now(_)
        ));
    }

    /// The plan and the executor answer the same question about a tree a session still uses:
    /// `letibot gc --plan` says `keep — in use`, not `reap now`, for work the settle step keeps.
    #[test]
    fn plan_and_executor_agree_on_a_tree_in_use() {
        let dir = crate::backend::tempdir::TempDir::new();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        let store = Store::open_in_memory().unwrap();
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: "s-in-use".into(),
                title: None,
                model_id: "m".into(),
                dialect_sha: "sha".into(),
                workspace_root: wt.join("src").display().to_string(),
                owner: "dead".into(),
                role: None,
                approvers: vec![],
                parent_session_id: None,
            })
            .unwrap();
        let mut daemon = std::process::Command::new("sleep")
            .arg("120")
            .spawn()
            .unwrap();
        store
            .claim_session_writer("s-in-use", "o/1/1", daemon.id(), "lab2x1", 1, 0)
            .unwrap();
        let mut owner = OwnerRow::live("s-plan", OwnerKind::Package, None, 0);
        owner.state = OwnerState::Closed;
        owner.closed_ms = Some(0);
        store.put_owner(&owner).unwrap();
        store
            .put_holding(&letibot_tokencore::store::HoldingRow::new(
                "s-plan",
                "worktree",
                HoldingClass::Work,
                wt.display().to_string(),
                "",
                0,
            ))
            .unwrap();
        let places = Places {
            gc_root: dir.path().join("gc"),
            box_id: "lab2x1".into(),
            settings: Settings::default(),
            data_dir: dir.path().join("data"),
            rundir: dir.path().join("run"),
            daemon_logs: dir.path().join("logs"),
            firecode_runs: None,
            firecode_cache: None,
            proc_root: "/proc".into(),
            cgroup_fs: "/nonexistent/cgroup".into(),
            docker_engine: None,
        };
        let now = 10 * UNLANDED_GRACE_MS;
        // The executor's own keep, taken while the session's daemon is still alive: the one
        // predicate the settle step asks before it archives.
        let here = crate::lifecycle::autoarchive::Here {
            host: "lab2x1".into(),
            pid: std::process::id(),
            proc_root: "/proc".into(),
            rundir: places.rundir.clone(),
        };
        let executor = crate::lifecycle::in_use::why_kept(&wt, Some(&store), &here);
        let plan = plan(&store, &places, Some("s-plan"), now).unwrap();
        let _ = daemon.kill();
        let _ = daemon.wait();
        let row = plan
            .owners
            .iter()
            .flat_map(|o| o.holds.iter())
            .find(|h| h.kind == "worktree")
            .expect("the worktree row");
        assert!(executor.is_some(), "the executor keeps this tree");
        match &row.verdict {
            Verdict::Keep(why) => assert!(why.contains("in use"), "the plan said: {why}"),
            other => panic!("the plan said {other:?} while the executor kept the tree"),
        }
    }

    /// Being unable to see a resource is a reason to keep it, and a host this box cannot reach is
    /// the same case one machine over.
    #[test]
    fn what_this_box_cannot_see_is_kept_and_said() {
        let p = places();
        let o = owner(OwnerState::Closed);
        let gone = HoldingView {
            state: HoldingState::Gone,
            ..holding(HoldingClass::Cache, "target")
        };
        assert!(!judge(&o, &gone, &p, 2_000_000, None).reaps());
        let elsewhere = HoldingView {
            host: Some("lubuntu2".into()),
            ..holding(HoldingClass::Work, "home")
        };
        let v = judge(&o, &elsewhere, &p, 2_000_000, None);
        assert!(!v.reaps());
        assert!(v.said().contains("lubuntu2"), "{v:?}");
    }

    /// The operator's hold is the one opt-out, and an expired one is said rather than acted on.
    #[test]
    fn a_hold_stops_every_trigger_except_their_own_commands() {
        let p = places();
        let mut o = owner(OwnerState::Closed);
        o.held_until_ms = Some(0);
        assert!(
            !judge(
                &o,
                &holding(HoldingClass::Compute, "scope"),
                &p,
                2_000_000,
                None
            )
            .reaps()
        );
        o.held_until_ms = Some(3_000_000);
        assert!(
            !judge(
                &o,
                &holding(HoldingClass::Compute, "scope"),
                &p,
                2_000_000,
                None
            )
            .reaps(),
            "a hold that has not run out keeps everything"
        );
        o.held_until_ms = Some(1_500_000);
        let v = judge(
            &o,
            &holding(HoldingClass::Compute, "scope"),
            &p,
            2_000_000,
            None,
        );
        assert!(v.reaps(), "an expired hold no longer keeps it");
    }

    /// A stuck owner is loud and still: the failure is the operator's to settle, so nothing else
    /// is removed for it either.
    #[test]
    fn a_stuck_owner_keeps_everything_and_names_the_command() {
        let o = owner(OwnerState::Stuck);
        let v = judge(
            &o,
            &holding(HoldingClass::Compute, "scope"),
            &places(),
            2_000_000,
            None,
        );
        assert!(!v.reaps());
        assert!(v.said().contains("letibot gc --log"), "{v:?}");
    }

    /// The instant the plan prints is the one a person can compare with `date`.
    #[test]
    fn an_instant_is_written_the_one_way() {
        assert_eq!(stamp_of(0), "1970-01-01 00:00Z");
        assert_eq!(stamp_of(1_700_000_000_000), "2023-11-14 22:13Z");
    }
}
