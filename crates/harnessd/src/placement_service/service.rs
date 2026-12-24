//! The box socket and its verbs. A start is decided by the ladder over a fresh snapshot; a placed
//! start holds a seat until its session closes, so the next decision counts it before the server
//! has seen a request from it.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_placement::wire::{Answer, Call};
use letibot_placement::{Decision, Needs, Request, Snapshot, decide};
use letibot_room::lease::{Acquired, CoordinatorLease};
use serde_json::{Value, json};

use super::readers::{Fleet, ProbeCache, snapshot};

/// The environment variable that puts the box socket somewhere else: a test's door.
pub const SOCKET_ENV: &str = "LETIBOT_BOX_SOCKET";

/// How long a placed start may stay unbound to a session before its hold lapses. The lease
/// grace of the boxd design.
pub const LEASE_GRACE_MS: u64 = 60_000;

/// The service's own beat: sweep holds, beat the fleet lease, wake the queue.
pub const BEAT: Duration = Duration::from_secs(5);

/// `$XDG_RUNTIME_DIR/letibot/box-<host key>.sock`, or beside a test's room socket.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os(crate::room::SOCKET_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p).with_file_name("box.sock");
    }
    super::readers::rundir().join(format!("box-{}.sock", letibot_room::host_key()))
}

/// The fleet lease: one placement service per store, so two hubs cannot both place.
pub fn lease_path(socket: &Path) -> Option<PathBuf> {
    let overridden = std::env::var_os(SOCKET_ENV).is_some_and(|v| !v.is_empty())
        || std::env::var_os(crate::room::SOCKET_ENV).is_some_and(|v| !v.is_empty());
    if overridden {
        return Some(socket.with_extension("lock"));
    }
    letibot_paths::data_dir().map(|d| d.join("placement.lock"))
}

fn now_ms() -> u64 {
    letibot_room::server::now_ms()
}

/// A seat the service placed a start on.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    pub id: String,
    pub requester: String,
    pub door: String,
    pub pool: String,
    pub host: Option<String>,
    pub session: Option<String>,
    pub since_ms: u64,
    pub why: String,
}

#[derive(Default)]
pub(crate) struct State {
    next: u64,
    pub(crate) holds: BTreeMap<String, Held>,
}

impl State {
    fn mint(&mut self) -> String {
        self.next += 1;
        format!("p-{}", self.next)
    }

    /// The holds as the ladder counts them: one requester per seat, by pool.
    fn held(&self) -> BTreeMap<String, Vec<String>> {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for h in self.holds.values() {
            m.entry(h.pool.clone())
                .or_default()
                .push(h.requester.clone());
        }
        m
    }
}

pub(crate) struct Inner {
    pub(crate) fleet: Box<dyn Fleet>,
    cache: ProbeCache,
    pub(crate) state: Mutex<State>,
    pub(crate) wake: Condvar,
}

impl Inner {
    pub(crate) fn new(fleet: Box<dyn Fleet>) -> Inner {
        Inner {
            fleet,
            cache: ProbeCache::default(),
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn snapshot(&self, probe_hosts: bool, st: &State) -> Snapshot {
        let mut s = snapshot(&*self.fleet, probe_hosts, &self.cache, Instant::now());
        s.held = st.held();
        s
    }

    /// One call, one answer.
    pub(crate) fn handle(&self, c: Call) -> Answer {
        match c {
            Call::Start {
                needs,
                requester,
                seat,
                sticky,
                ..
            } => {
                let needs = match Needs::parse(&needs) {
                    Ok(n) => n,
                    Err(why) => return Answer::refused(why),
                };
                if requester.trim().is_empty() {
                    return Answer::refused("a start names its requester; the bridge fills it");
                }
                let req = Request {
                    needs,
                    requester,
                    seat,
                    sticky,
                    ..Request::default()
                };
                self.start(req)
            }
            Call::Started { hold, session } => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match st.holds.get_mut(&hold) {
                    Some(h) => {
                        h.session = Some(session);
                        ok("ok")
                    }
                    None => gone(&hold),
                }
            }
            Call::Cancel { hold } => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let found = st.holds.remove(&hold).is_some();
                drop(st);
                self.wake.notify_all();
                if found { ok("ok") } else { gone(&hold) }
            }
            Call::Closed { session } => {
                self.release_sessions(&[session]);
                ok("ok")
            }
            Call::Wait { hold, .. } => gone(&hold),
            Call::Status => {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let snap = self.snapshot(false, &st);
                Answer {
                    ok: true,
                    outcome: "ok".into(),
                    status: Some(status_json(&snap, &st)),
                    ..Answer::default()
                }
            }
        }
    }

    fn start(&self, req: Request) -> Answer {
        let probe = req.needs.asks_for_a_host(&self.fleet.local());
        if probe {
            // The ssh round trips go here, outside the lock; the snapshot under it reads the cache.
            snapshot(&*self.fleet, true, &self.cache, Instant::now());
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let snap = self.snapshot(probe, &st);
        if let Err(why) = req.needs.validate(&snap) {
            return Answer::refused(why);
        }
        match decide(&snap, &req) {
            Decision::Placed(p) => {
                let id = st.mint();
                st.holds.insert(
                    id.clone(),
                    Held {
                        id: id.clone(),
                        requester: req.requester.clone(),
                        door: p.door.clone(),
                        pool: p.pool.clone(),
                        host: p.host.clone(),
                        session: None,
                        since_ms: now_ms(),
                        why: p.why.clone(),
                    },
                );
                placed_answer(&p, id)
            }
            Decision::Wait { why, .. } => Answer::refused(format!("nothing free now: {why}")),
            Decision::Refused { why, .. } => Answer::refused(why),
            Decision::Pinned => Answer {
                ok: true,
                outcome: "pinned".into(),
                ..Answer::default()
            },
        }
    }

    /// Release the holds of these sessions.
    pub(crate) fn release_sessions(&self, sessions: &[String]) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.holds
            .retain(|_, h| !h.session.as_ref().is_some_and(|s| sessions.contains(s)));
        drop(st);
        self.wake.notify_all();
    }

    /// The beat: a bound hold whose session is gone, and an unbound one past the grace, lapse.
    pub(crate) fn sweep(&self, now: u64) {
        let bound: Vec<String> = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.holds
                .values()
                .filter_map(|h| h.session.clone())
                .collect()
        };
        let live = if bound.is_empty() {
            Default::default()
        } else {
            self.fleet.live_sessions(&bound)
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let before = st.holds.len();
        st.holds.retain(|_, h| match &h.session {
            Some(s) => live.contains(s),
            None => now.saturating_sub(h.since_ms) < LEASE_GRACE_MS,
        });
        let changed = st.holds.len() != before;
        drop(st);
        if changed {
            self.wake.notify_all();
        }
    }
}

fn ok(outcome: &str) -> Answer {
    Answer {
        ok: true,
        outcome: outcome.into(),
        ..Answer::default()
    }
}

fn gone(hold: &str) -> Answer {
    Answer {
        ok: false,
        outcome: "gone".into(),
        hold: Some(hold.to_string()),
        why: format!("no hold `{hold}`: it was released, lapsed or never existed"),
        ..Answer::default()
    }
}

pub(crate) fn placed_answer(p: &letibot_placement::Placed, hold: String) -> Answer {
    let tools = match &p.host {
        Some(h) => format!("tools on {h}"),
        None => "tools on this box".into(),
    };
    Answer {
        ok: true,
        outcome: "placed".into(),
        hold: Some(hold),
        door: Some(p.door.clone()),
        model: Some(p.model.clone()),
        host: p.host.clone(),
        vm: p.vm,
        placement: Some(p.placement()),
        rule: Some(p.rule.name().into()),
        decided_by: Some(
            serde_json::to_value(p.decided_by)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
        ),
        cargo_jobs: p.cargo_jobs,
        why: p.why.clone(),
        line: format!("{}, {tools} ({})", p.door, p.why),
        ..Answer::default()
    }
}

/// `placement.status`: doors with their seats, hosts, and who holds what since when.
pub(crate) fn status_json(snap: &Snapshot, st: &State) -> Value {
    let mut pools: Vec<String> = snap.doors.iter().map(|d| d.pool.clone()).collect();
    pools.dedup();
    let doors: Vec<Value> = snap
        .doors
        .iter()
        .map(|d| {
            let s = snap.seats(&d.pool);
            json!({"door": d.name, "pool": d.pool, "taken": s.taken, "cap": s.cap,
                   "window": d.window, "metered": d.metered})
        })
        .collect();
    let hosts: Vec<Value> = snap
        .hosts
        .iter()
        .map(
            |h| json!({"host": h.name, "flags": h.flags, "reserve": h.reserve, "placed": h.placed}),
        )
        .collect();
    let holds: Vec<Value> = st
        .holds
        .values()
        .map(|h| {
            json!({"hold": h.id, "kind": "seat", "door": h.door, "host": h.host,
                   "holder": h.requester, "session": h.session, "since_ms": h.since_ms,
                   "why": h.why})
        })
        .collect();
    json!({"doors": doors, "hosts": hosts, "holds": holds})
}

/// A running service. Dropping it stops the socket and gives the lease back.
pub struct Service {
    pub(crate) inner: Arc<Inner>,
    path: PathBuf,
    lease: Option<CoordinatorLease>,
    stop: Arc<AtomicBool>,
}

impl Service {
    /// Bind `path` and serve. `lease`, when given, must be taken first: a second hub is refused.
    pub fn start(
        path: &Path,
        fleet: Box<dyn Fleet>,
        lease: Option<PathBuf>,
    ) -> Result<Service, String> {
        let lease = match lease {
            Some(p) => {
                let l = CoordinatorLease::new(p);
                match l.acquire(now_ms()) {
                    Ok(Acquired::Fresh) | Ok(Acquired::TookOver { .. }) => Some(l),
                    Err(held) => {
                        return Err(format!(
                            "another placement service holds {} ({}): one service per fleet",
                            held.path.display(),
                            held.holder
                        ));
                    }
                }
            }
            None => None,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        }
        if UnixStream::connect(path).is_ok() {
            return Err(format!("{} already answers", path.display()));
        }
        let _ = std::fs::remove_file(path);
        let listener =
            UnixListener::bind(path).map_err(|e| format!("binding {}: {e}", path.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let inner = Arc::new(Inner::new(fleet));
        let stop = Arc::new(AtomicBool::new(false));
        spawn_accept(listener, Arc::clone(&inner), Arc::clone(&stop));
        spawn_beat(Arc::clone(&inner), lease.clone(), Arc::clone(&stop));
        Ok(Service {
            inner,
            path: path.to_path_buf(),
            lease,
            stop,
        })
    }

    /// The box's own service, on its socket with the fleet lease and the live sources.
    pub fn start_for_box() -> Result<Service, String> {
        let path = socket_path();
        let lease = lease_path(&path);
        Service::start(
            &path,
            Box::new(super::readers::LiveFleet::of_this_box()),
            lease,
        )
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.inner.wake.notify_all();
        let _ = std::fs::remove_file(&self.path);
        if let Some(l) = &self.lease {
            let _ = l.release();
        }
    }
}

fn spawn_accept(listener: UnixListener, inner: Arc<Inner>, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("placement-accept".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let inner = Arc::clone(&inner);
                        let _ = std::thread::Builder::new()
                            .name("placement-conn".into())
                            .spawn(move || serve(s, &inner));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        });
}

fn serve(s: UnixStream, inner: &Inner) {
    let _ = s.set_nonblocking(false);
    let Ok(mut w) = s.try_clone() else { return };
    let r = BufReader::new(s);
    for line in r.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Call>(&line) {
            Ok(c) => inner.handle(c),
            Err(e) => Answer::refused(format!("not a placement call: {e}")),
        };
        let mut out = serde_json::to_string(&answer).unwrap_or_else(|_| "{}".into());
        out.push('\n');
        if w.write_all(out.as_bytes()).is_err() {
            return;
        }
    }
}

fn spawn_beat(inner: Arc<Inner>, lease: Option<CoordinatorLease>, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("placement-beat".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(BEAT);
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Some(l) = &lease {
                    let _ = l.beat(now_ms());
                }
                inner.sweep(now_ms());
            }
        });
}

#[cfg(test)]
mod tests;
