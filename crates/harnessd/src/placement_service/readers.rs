//! The snapshot readers: the operator's files, the doors' own seat counts, the host probe, the
//! daemons on this box and the store's counts, read-only. Every source sits behind [`Fleet`] so a
//! test hands in a fake and the ladder sees the same snapshot shape.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use letibot_placement::{Door, Files, HostState, Probe, Snapshot};
use letibot_provider::catalogue::Catalogue;
use letibot_provider::registry::Registry;
use letibot_tools::remote::{Host, Hosts};

/// How long a host probe is believed. A probe is an ssh round trip, so it is asked on demand
/// and kept for a minute.
pub const PROBE_FRESH: Duration = Duration::from_secs(60);

/// How long one probe may take.
pub const PROBE_WITHIN: Duration = Duration::from_secs(10);

/// A door as `providers.toml` declares it, before its server is read.
#[derive(Debug, Clone, PartialEq)]
pub struct DoorDecl {
    pub name: String,
    pub model: String,
    pub url: String,
    pub window: Option<u64>,
    pub vision: bool,
    pub metered: bool,
    pub cap: Option<usize>,
    pub price: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Declared {
    pub doors: Vec<DoorDecl>,
    pub default_door: Option<String>,
    pub fallback: Vec<String>,
    pub file: PathBuf,
}

/// A daemon serving on this box, and where it recorded its tools run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDaemon {
    pub socket: PathBuf,
    pub placement: Option<String>,
}

/// The store's counts. `None` from [`Fleet::counts`] is an unreadable store, which never blocks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// Hosts running a gate now, by their `hosts.toml` name (`local` is this box).
    pub gates_on: BTreeSet<String>,
    /// Sessions active in the last hour per door.
    pub sessions_per_door: BTreeMap<String, usize>,
}

/// Every source the snapshot is read from.
pub trait Fleet: Send + Sync {
    /// This box's name in `hosts.toml`.
    fn local(&self) -> String;
    fn declared(&self) -> Declared;
    /// The server's busy count behind `url`, `None` when it said nothing.
    fn taken(&self, url: &str) -> Option<usize>;
    fn hosts(&self) -> (Hosts, PathBuf);
    fn probe(&self, host: &Host) -> Probed;
    fn daemons(&self) -> Vec<LiveDaemon>;
    fn counts(&self) -> Option<Counts>;
    /// Of `sessions`, the ones still open somewhere on this box.
    fn live_sessions(&self, sessions: &[String]) -> BTreeSet<String>;
    /// Whether `session` is stopped on a card. Unknown reads as not: the move is a proposal.
    fn on_card(&self, _session: &str) -> bool {
        false
    }
}

/// Read the doors from `providers.toml`. A metered door with no key is left out: it cannot answer.
pub fn declared_doors(
    file: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
    has_key: &dyn Fn(&letibot_provider::presets::Preset) -> bool,
    catalogue: &Catalogue,
) -> Declared {
    let reg = Registry::read_with(file, env);
    let path = file
        .map(Path::to_path_buf)
        .unwrap_or_else(letibot_provider::keys::config_file);
    let mut doors = Vec::new();
    for p in reg.doors() {
        let metered = !reg.self_hosted(p.name);
        if metered && !has_key(p) {
            continue;
        }
        let model = if metered {
            letibot_provider::keys::preset_model(p.name, Some(&path))
                .unwrap_or_else(|| p.fallback_model.to_string())
        } else {
            p.fallback_model.to_string()
        };
        let facts = catalogue.model(p.catalogue_id, &model);
        doors.push(DoorDecl {
            name: p.name.to_string(),
            model: model.clone(),
            url: p.url.to_string(),
            window: p.window.or(facts.map(|f| f.context)),
            vision: reg
                .vision(p.name)
                .or_else(|| catalogue.takes_images(p.catalogue_id, &model))
                .unwrap_or(false),
            metered,
            cap: reg.max_concurrent(p.name),
            price: if metered {
                facts.and_then(|f| f.prices).map(|pr| pr.output)
            } else {
                Some(0.0)
            },
        });
    }
    let default_door = letibot_provider::keys::default_choice(Some(&path))
        .ok()
        .flatten()
        .map(|d| d.provider);
    let mut fallback: Vec<String> = Vec::new();
    for m in letibot_provider::keys::fallback_models(Some(&path)).unwrap_or_default() {
        let door = m.split('/').next().unwrap_or(&m).to_string();
        if !fallback.contains(&door) {
            fallback.push(door);
        }
    }
    Declared {
        doors,
        default_door,
        fallback,
        file: path,
    }
}

/// `scheme://host:port` of a door's URL: doors posting to one origin share one server's seats.
pub fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split('/').next().unwrap_or(rest);
    if scheme.is_empty() {
        host.to_string()
    } else {
        format!("{scheme}://{host}")
    }
}

/// `(cores, load)` from a host, or why not.
pub type Probed = Result<(u64, String), String>;

/// Probes kept for [`PROBE_FRESH`], so a beat does not ssh every host.
#[derive(Default)]
pub struct ProbeCache {
    held: Mutex<BTreeMap<String, (Instant, Probed)>>,
}

impl ProbeCache {
    fn get(&self, fleet: &dyn Fleet, h: &Host, now: Instant) -> Probed {
        if let Some((at, r)) = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&h.name)
            && now.duration_since(*at) < PROBE_FRESH
        {
            return r.clone();
        }
        let r = fleet.probe(h);
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(h.name.clone(), (now, r.clone()));
        r
    }

    /// Forget a host's probe, so the next wake asks again.
    pub fn forget(&self, host: &str) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(host);
    }
}

/// One snapshot. Hosts are probed only when `probe_hosts`: a start that names no host need runs
/// on this box and pays no ssh.
pub fn snapshot(
    fleet: &dyn Fleet,
    probe_hosts: bool,
    cache: &ProbeCache,
    now: Instant,
) -> Snapshot {
    let local = fleet.local();
    let declared = fleet.declared();
    let mut taken_at: BTreeMap<String, Option<usize>> = BTreeMap::new();
    let doors: Vec<Door> = declared
        .doors
        .iter()
        .map(|d| {
            let pool = origin(&d.url);
            let taken = if d.metered {
                None
            } else {
                *taken_at
                    .entry(pool.clone())
                    .or_insert_with(|| fleet.taken(&d.url))
            };
            Door {
                name: d.name.clone(),
                model: d.model.clone(),
                pool,
                window: d.window,
                vision: d.vision,
                metered: d.metered,
                cap: d.cap,
                taken,
                quota_out: false,
                fail_rate: None,
                fail_by_need: Default::default(),
                tps: None,
                price: d.price,
            }
        })
        .collect();
    let counts = fleet.counts().unwrap_or_default();
    let mut placed: BTreeMap<String, usize> = BTreeMap::new();
    for d in fleet.daemons() {
        if let Some(h) = d.placement.as_deref().and_then(placement_host) {
            *placed.entry(h.to_ascii_lowercase()).or_default() += 1;
        }
    }
    let (hosts, hosts_file) = fleet.hosts();
    let mut states = Vec::new();
    for name in hosts.names() {
        let Some(h) = hosts.get(&name) else { continue };
        let gate_held = counts.gates_on.iter().any(|g| {
            g.eq_ignore_ascii_case(&h.name) || (g == "local" && h.name.eq_ignore_ascii_case(&local))
        });
        let (cores, spare, probe) = if probe_hosts {
            match cache.get(fleet, h, now) {
                Ok((cores, load)) => (Some(cores), h.spare_cores(cores, &load), Probe::Ok),
                Err(why) => (None, None, Probe::Failed(first_line(&why))),
            }
        } else {
            (None, None, Probe::NotAsked)
        };
        states.push(HostState {
            name: h.name.clone(),
            flags: h.flags.clone(),
            reserve: h.reserve,
            cores,
            spare,
            probe,
            rust: h.has_flag(letibot_placement::snapshot::FLAG_BUILD)
                || h.rustc_wrapper.is_some()
                || h.cargo_home.is_some()
                || h.stable_paths,
            gate_held,
            placed: placed
                .get(&h.name.to_ascii_lowercase())
                .copied()
                .unwrap_or(0),
            vm_ready: None,
        });
    }
    Snapshot {
        local,
        doors,
        hosts: states,
        files: Files {
            providers: declared.file.display().to_string(),
            hosts: hosts_file.display().to_string(),
        },
        default_door: declared.default_door,
        fallback: declared.fallback,
        held: BTreeMap::new(),
        waiters: BTreeMap::new(),
    }
}

/// The host a `.placement` spelling names: `host:NAME`, `vm:NAME`, `remote-vm:NAME`.
fn placement_host(spelling: &str) -> Option<&str> {
    let (_, name) = spelling.split_once(':')?;
    Some(name.trim()).filter(|n| !n.is_empty())
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(160).collect()
}

/// The production sources.
pub struct LiveFleet {
    pub providers: Option<PathBuf>,
    pub hosts: Option<PathBuf>,
    pub rundir: PathBuf,
    pub store: Option<PathBuf>,
}

impl LiveFleet {
    pub fn of_this_box() -> LiveFleet {
        LiveFleet {
            providers: None,
            hosts: None,
            rundir: rundir(),
            store: letibot_paths::data_dir(),
        }
    }
}

/// `$XDG_RUNTIME_DIR/letibot`, where the daemons' sockets are.
pub fn rundir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join("letibot"),
        // SAFETY: getuid cannot fail.
        None => PathBuf::from(format!("/run/user/{}/letibot", unsafe { libc::getuid() })),
    }
}

/// This box's short hostname.
pub fn short_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is ours and its length is passed.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let full = String::from_utf8_lossy(&buf[..end]).to_string();
    full.split('.').next().unwrap_or(&full).to_string()
}

impl Fleet for LiveFleet {
    fn local(&self) -> String {
        let me = short_hostname();
        let (hosts, _) = self.hosts();
        hosts
            .names()
            .into_iter()
            .find(|n| n.eq_ignore_ascii_case(&me))
            .unwrap_or(me)
    }

    fn declared(&self) -> Declared {
        let file = self.providers.as_deref();
        declared_doors(
            file,
            &|v| std::env::var(v).ok(),
            &|p| letibot_provider::keys::resolve(p, None, file).is_ok(),
            &Catalogue::load(),
        )
    }

    fn taken(&self, url: &str) -> Option<usize> {
        letibot_provider::seats::seats(url).taken()
    }

    fn hosts(&self) -> (Hosts, PathBuf) {
        let file = self
            .hosts
            .clone()
            .unwrap_or_else(letibot_tools::remote::hosts_file);
        (Hosts::load_from(&file), file)
    }

    fn probe(&self, host: &Host) -> Probed {
        let facts = letibot_tools::remote::probe(
            host,
            None,
            letibot_tools::remote::Paths::from_env(),
            PROBE_WITHIN,
        )?;
        Ok((facts.cores, facts.load))
    }

    fn daemons(&self) -> Vec<LiveDaemon> {
        let Ok(dir) = std::fs::read_dir(&self.rundir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in dir.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "sock") {
                continue;
            }
            let placement = letibot_sessionlog::placement::read(&p);
            if placement.is_none() {
                continue;
            }
            if std::os::unix::net::UnixStream::connect(&p).is_ok() {
                out.push(LiveDaemon {
                    socket: p,
                    placement,
                });
            }
        }
        out
    }

    fn counts(&self) -> Option<Counts> {
        let shared = self
            .store
            .as_ref()?
            .join(letibot_tokencore::store::split::SHARED_FILE);
        if !shared.is_file() {
            return None;
        }
        let store = letibot_tokencore::store::Store::open_reader(&shared).ok()?;
        let mut c = Counts::default();
        for g in store.live_gates().unwrap_or_default() {
            let h = g.host.trim_end_matches(" (firecode)").trim().to_string();
            c.gates_on.insert(h);
        }
        let since = letibot_sessionlog::registry::now_ms() as i64 - 3_600_000;
        for s in store.list_sessions().unwrap_or_default() {
            if s.last_activity_ms < since {
                continue;
            }
            if let Some(choice) = s.provider_choice.as_deref() {
                let door = choice.split('/').next().unwrap_or(choice).to_string();
                *c.sessions_per_door.entry(door).or_default() += 1;
            }
        }
        Some(c)
    }

    fn live_sessions(&self, sessions: &[String]) -> BTreeSet<String> {
        let Some(store) = self.store.as_ref() else {
            return BTreeSet::new();
        };
        let shared = store.join(letibot_tokencore::store::split::SHARED_FILE);
        let Ok(store) = letibot_tokencore::store::Store::open_reader(&shared) else {
            // An unreadable store never closes a hold: every session reads as live.
            return sessions.iter().cloned().collect();
        };
        sessions
            .iter()
            .filter(|s| match store.session_writer(s) {
                Ok(Some(w)) => pid_alive(w.pid),
                Ok(None) => false,
                Err(_) => true,
            })
            .cloned()
            .collect()
    }
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 checks existence and sends nothing.
    pid > 0 && unsafe { libc::kill(pid as i32, 0) } == 0
}

#[cfg(test)]
pub(crate) mod tests;
