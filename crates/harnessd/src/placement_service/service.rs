//! The box socket and its verbs. A start is decided by the ladder over a fresh snapshot; a placed
//! start holds a seat until its session closes, so the next decision counts it before the server
//! has seen a request from it. A start that fits nothing free waits in the queue.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_placement::wire::{Answer, Call};
use letibot_placement::{Event, HoldState, Needs, Offer, Queue, Request, Snapshot};
use letibot_room::lease::{Acquired, CoordinatorLease};
use serde_json::{Value, json};

use super::readers::{Fleet, ProbeCache, snapshot};

/// The environment variable that puts the box socket somewhere else: a test's door.
pub const SOCKET_ENV: &str = "LETIBOT_BOX_SOCKET";

pub use letibot_placement::queue::LEASE_GRACE_MS;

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

/// How often the queue is woken while starts wait: the daemon's seat beat.
pub const PROBE_BEAT: Duration = Duration::from_secs(3);

pub(crate) struct Inner {
    pub(crate) fleet: Box<dyn Fleet>,
    cache: ProbeCache,
    pub(crate) queue: Mutex<Queue>,
    pub(crate) wake: Condvar,
}

impl Inner {
    pub(crate) fn new(fleet: Box<dyn Fleet>) -> Inner {
        Inner {
            fleet,
            cache: ProbeCache::default(),
            queue: Mutex::new(Queue::new()),
            wake: Condvar::new(),
        }
    }

    /// A fresh reading, taken outside the queue's lock: seat and host reads are network calls.
    fn read(&self, probe_hosts: bool) -> Snapshot {
        snapshot(&*self.fleet, probe_hosts, &self.cache, Instant::now())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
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
                if self.lock().bind(&hold, &session) {
                    ok("ok")
                } else {
                    gone(&hold, self.lock().ended(&hold))
                }
            }
            Call::Cancel { hold } => {
                let found = self.lock().cancel(&hold);
                self.tick(now_ms());
                if found { ok("ok") } else { gone(&hold, None) }
            }
            Call::Closed { session } => {
                self.lock().closed(&session);
                self.tick(now_ms());
                ok("ok")
            }
            Call::Wait { hold, timeout_ms } => self.wait(&hold, Duration::from_millis(timeout_ms)),
            Call::Status => {
                let snap = self.read(false);
                let q = self.lock();
                Answer {
                    ok: true,
                    outcome: "ok".into(),
                    status: Some(status_json(&q.fold(snap), &q)),
                    ..Answer::default()
                }
            }
        }
    }

    fn start(&self, req: Request) -> Answer {
        let snap = self.read(req.needs.asks_for_a_host(&self.fleet.local()));
        if let Err(why) = req.needs.validate(&snap) {
            return Answer::refused(why);
        }
        let (offer, events) = self.lock().offer(&snap, req, now_ms());
        if !events.is_empty() {
            self.wake.notify_all();
        }
        match offer {
            Offer::Placed { hold, placed } => placed_answer(&placed, hold),
            Offer::Queued {
                hold,
                position,
                why,
            } => queued_answer(hold, position, &why, false),
            Offer::Refused { why } => Answer::refused(why),
            Offer::Pinned => ok("pinned"),
        }
    }

    /// Block until `hold` is placed or gone, or `within` passes. Each wait is the requester
    /// saying it still wants the start.
    fn wait(&self, hold: &str, within: Duration) -> Answer {
        let deadline = Instant::now() + within.min(Duration::from_secs(120));
        let mut q = self.lock();
        loop {
            q.touch(hold, now_ms());
            match q.hold(hold) {
                None => return gone(hold, q.ended(hold)),
                Some(h) => match &h.state {
                    HoldState::Placed {
                        session: Some(s), ..
                    } => {
                        return Answer {
                            ok: true,
                            outcome: "started".into(),
                            hold: Some(hold.to_string()),
                            line: format!("{hold} already started as {s}"),
                            ..Answer::default()
                        };
                    }
                    HoldState::Placed { placed, .. } => {
                        return placed_answer(placed, hold.to_string());
                    }
                    HoldState::Queued { why, overdue } => {
                        let now = Instant::now();
                        if now >= deadline {
                            let position = q.position(hold).unwrap_or(0);
                            return queued_answer(hold.to_string(), position, why, *overdue);
                        }
                        q = self
                            .wake
                            .wait_timeout(q, deadline - now)
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                },
            }
        }
    }

    /// The beat, and every event that may free a seat: lapse what nobody holds, release the holds
    /// of closed sessions, then try the queued starts.
    pub(crate) fn tick(&self, now: u64) -> Vec<Event> {
        let (sessions, probe) = {
            let q = self.lock();
            let local = self.fleet.local();
            let probe = q
                .holds()
                .any(|h| h.is_queued() && h.request.needs.asks_for_a_host(&local));
            (q.sessions(), probe)
        };
        let live = if sessions.is_empty() {
            Default::default()
        } else {
            self.fleet.live_sessions(&sessions)
        };
        let mut events = {
            let mut q = self.lock();
            q.close_sessions(&live);
            q.sweep(now)
        };
        if self.lock().queued() > 0 {
            let snap = self.read(probe);
            events.extend(self.lock().wake(&snap, now));
        }
        for e in &events {
            eprintln!("harnessd: placement {}", event_line(e));
        }
        self.wake.notify_all();
        events
    }
}

fn event_line(e: &Event) -> String {
    match e {
        Event::Granted { hold, requester } => format!("{hold} granted to {requester}"),
        Event::Refused {
            hold,
            requester,
            why,
        } => format!("{hold} of {requester} refused: {why}"),
        Event::Overdue {
            hold,
            requester,
            why,
        } => format!("{hold} of {requester} overdue: {why}"),
        Event::Lapsed {
            hold,
            requester,
            why,
        } => format!("{hold} of {requester} lapsed: {why}"),
    }
}

fn queued_answer(hold: String, position: usize, why: &str, overdue: bool) -> Answer {
    let ahead = position.saturating_sub(1);
    let line = if overdue {
        format!(
            "queued #{position}, past its bound: {why}. Take the best available with a smaller \
             need, or cancel"
        )
    } else {
        format!("queued #{position}: {why}, {ahead} ahead; it starts when a seat frees")
    };
    Answer {
        ok: true,
        outcome: "queued".into(),
        hold: Some(hold),
        position: Some(position),
        why: why.to_string(),
        line,
        ..Answer::default()
    }
}

fn ok(outcome: &str) -> Answer {
    Answer {
        ok: true,
        outcome: outcome.into(),
        ..Answer::default()
    }
}

fn gone(hold: &str, ended: Option<&str>) -> Answer {
    let why = match ended {
        Some(how) => format!("the hold `{hold}` is gone: {how}"),
        None => format!("no hold `{hold}`: it was released, lapsed or never existed"),
    };
    Answer {
        ok: false,
        outcome: "gone".into(),
        hold: Some(hold.to_string()),
        line: why.clone(),
        why,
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

/// `placement.status`: doors with their seats, hosts, and every hold - who, what, since when.
pub(crate) fn status_json(snap: &Snapshot, q: &Queue) -> Value {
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
    let holds: Vec<Value> = q
        .holds()
        .map(|h| {
            let (state, door, host, session) = match &h.state {
                HoldState::Placed { placed, session } => (
                    "placed",
                    Some(placed.door.clone()),
                    placed.host.clone(),
                    session.clone(),
                ),
                HoldState::Queued { .. } => ("queued", None, None, None),
            };
            json!({"hold": h.id, "kind": h.kind, "resource": h.resource, "state": state,
                   "door": door, "host": host, "holder": h.holder, "session": session,
                   "since_ms": h.since_ms, "expires_ms": h.expires_ms,
                   "position": q.position(&h.id), "why": h.why})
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
                let every = if inner.lock().queued() > 0 {
                    PROBE_BEAT
                } else {
                    BEAT
                };
                std::thread::sleep(every);
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Some(l) = &lease {
                    let _ = l.beat(now_ms());
                }
                inner.tick(now_ms());
            }
        });
}

#[cfg(test)]
mod tests;
