//! The box socket and its verbs. A start is decided by the ladder over a fresh snapshot; a placed
//! start holds a seat until its session closes, so the next decision counts it before the server
//! has seen a request from it. A start that fits nothing free waits in the queue.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_placement::wire::{Answer, Call};
use letibot_placement::{
    Candidate, DecidedBy, Event, HoldState, Needs, Offer, Placed, Queue, Request, Rule,
    SeatDefault, Snapshot, Sticky, pick,
};
use letibot_room::lease::{Acquired, CoordinatorLease};
use serde_json::{Value, json};

use super::brain::{self, Brain, Gate};
use super::journal::{self, Journal, Learned, NoJournal};
use super::readers::{Fleet, ProbeCache, snapshot};
use super::watch::{self, Watch};

/// How often the placement log is read back for what the doors learned.
pub const LEARN_EVERY: Duration = Duration::from_secs(30);

/// Lines kept for `placement.status`.
pub const NOTES_KEPT: usize = 50;

/// Where the service's lines go: a requester's seat, or `operator`.
pub trait Tell: Send + Sync {
    fn tell(&self, to: &str, line: &str);
}

/// The daemon's own log, when nothing better is wired.
pub struct LogTell;

impl Tell for LogTell {
    fn tell(&self, to: &str, line: &str) {
        eprintln!("harnessd: placement -> {to}: {line}");
    }
}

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

/// Where bound holds are kept across a restart: the data directory, which a reboot keeps.
pub fn holds_path(socket: &Path) -> Option<PathBuf> {
    let overridden = std::env::var_os(SOCKET_ENV).is_some_and(|v| !v.is_empty())
        || std::env::var_os(crate::room::SOCKET_ENV).is_some_and(|v| !v.is_empty());
    if overridden {
        return Some(socket.with_extension("holds.json"));
    }
    letibot_paths::data_dir().map(|d| d.join("placement-holds.json"))
}

fn now_ms() -> u64 {
    letibot_room::server::now_ms()
}

/// How often the queue is woken while starts wait: the daemon's seat beat.
pub const PROBE_BEAT: Duration = Duration::from_secs(3);

/// Where a start's `[seat] default` comes from. Production is [`seat_default_of`]: the operator's
/// files, the same reader a spawn applies. A test answers it, so a placement is decided on the
/// seat the test means and not on the config of whatever box the suite runs on.
type SeatDefaultFor = fn(&str) -> SeatDefault;

pub struct Inner {
    pub(crate) fleet: Box<dyn Fleet>,
    cache: ProbeCache,
    pub(crate) queue: Mutex<Queue>,
    pub(crate) wake: Condvar,
    journal: Box<dyn Journal>,
    brain: Option<Box<dyn Brain>>,
    learned: Mutex<Option<(Instant, Arc<Learned>)>>,
    pub(crate) gate: Mutex<Gate>,
    watch: Mutex<Watch>,
    tell: Box<dyn Tell>,
    notes: Mutex<Vec<String>>,
    holds_file: Option<PathBuf>,
    seat_default: SeatDefaultFor,
}

/// A bound hold as kept across a restart of the service.
#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    session: String,
    request: Request,
    placed: Placed,
}

impl Inner {
    pub fn new(fleet: Box<dyn Fleet>) -> Inner {
        Inner {
            fleet,
            cache: ProbeCache::default(),
            queue: Mutex::new(Queue::new()),
            wake: Condvar::new(),
            journal: Box::new(NoJournal),
            brain: None,
            learned: Mutex::new(None),
            gate: Mutex::new(Gate::default()),
            watch: Mutex::new(Watch::default()),
            tell: Box::new(LogTell),
            notes: Mutex::new(Vec::new()),
            holds_file: None,
            seat_default: seat_default_of,
        }
    }

    /// Answer `[seat] default` with `f` instead of reading the operator's files - the way
    /// [`crate::seat_default::Ready`] is injected for the same reason: the decision is the thing
    /// under test, and a config file is minutes of box to reason about.
    pub fn with_seat_default(mut self, f: SeatDefaultFor) -> Inner {
        self.seat_default = f;
        self
    }

    pub fn with_journal(mut self, j: Box<dyn Journal>) -> Inner {
        self.journal = j;
        self
    }

    pub fn with_brain(mut self, b: Option<Box<dyn Brain>>) -> Inner {
        self.brain = b;
        self
    }

    pub fn with_tell(mut self, t: Box<dyn Tell>) -> Inner {
        self.tell = t;
        self
    }

    /// Bound holds are kept in `file`, so a restarted service says what came back.
    pub fn with_holds_file(mut self, file: PathBuf) -> Inner {
        self.holds_file = Some(file);
        self
    }

    /// A fresh reading, taken outside the queue's lock: seat and host reads are network calls.
    /// The doors carry what the placement log learned about them.
    fn read(&self, probe_hosts: bool) -> Snapshot {
        let mut snap = snapshot(&*self.fleet, probe_hosts, &self.cache, Instant::now());
        self.learned().apply(&mut snap);
        snap
    }

    /// The log's aggregates, read again every [`LEARN_EVERY`]; a fresh read scores qwen4.
    pub(crate) fn learned(&self) -> Arc<Learned> {
        let mut g = self.learned.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, l)) = g.as_ref()
            && at.elapsed() < LEARN_EVERY
        {
            return Arc::clone(l);
        }
        let l = Arc::new(journal::learn(&self.journal.rows()));
        *g = Some((Instant::now(), Arc::clone(&l)));
        drop(g);
        let said = self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .score(&l);
        for line in said {
            self.say(watch::OPERATOR, &line);
        }
        l
    }

    /// Forget the learned aggregates, so the next read takes the log again.
    pub(crate) fn relearn(&self) {
        *self.learned.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn say(&self, to: &str, line: &str) {
        let mut n = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        n.push(format!("{to}: {line}"));
        let len = n.len();
        if len > NOTES_KEPT {
            n.drain(..len - NOTES_KEPT);
        }
        drop(n);
        self.tell.tell(to, line);
    }

    /// Ask qwen4 for a close call the ladder left, and swap the hold onto its pick. Anything but a
    /// strict pick from the list leaves rule 9's winner, with the word why on the row.
    fn refine(&self, hold: &str, snap: &Snapshot, req: &Request, base: &Placed) -> Placed {
        if base.decided_by != DecidedBy::Default || base.candidates.len() < 2 {
            return base.clone();
        }
        let mut p = base.clone();
        let need = req.needs.need_class();
        let off = self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_off(need);
        p.brain = Some(match &self.brain {
            None => "qwen4_absent".into(),
            Some(_) if off => "qwen4_off".into(),
            Some(b) => {
                let user = brain::prompt(snap, req, base, &self.learned());
                match brain::ask(&**b, &user) {
                    Err(word) => word,
                    Ok(raw) => {
                        let raw = raw.trim().chars().take(64).collect::<String>();
                        match brain::parse(&raw, &base.candidates, &snap.local)
                            .ok()
                            .and_then(|c: Candidate| pick(snap, req, base, &c, DecidedBy::Qwen4))
                        {
                            Some(mut np) => {
                                np.brain = Some(raw);
                                p = np;
                                p.brain.clone().unwrap_or_default()
                            }
                            None if raw == "NONE" => "qwen4_none".into(),
                            None => format!("qwen4_off_list: {raw}"),
                        }
                    }
                }
            }
        });
        self.lock().repick(hold, p.clone());
        p
    }

    /// Keep the bound holds on disk; a write failure only costs the restart report.
    fn keep(&self) {
        let Some(file) = &self.holds_file else { return };
        let kept: Vec<Kept> = self
            .lock()
            .holds()
            .filter_map(|h| match &h.state {
                HoldState::Placed {
                    placed,
                    session: Some(s),
                } => Some(Kept {
                    session: s.clone(),
                    request: h.request.clone(),
                    placed: (**placed).clone(),
                }),
                _ => None,
            })
            .collect();
        if let Ok(text) = serde_json::to_string(&kept) {
            let tmp = file.with_extension("tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, file);
            }
        }
    }

    /// After a restart: hold the seats of the sessions that came back, and say which did not.
    pub(crate) fn restore(&self) {
        let Some(file) = &self.holds_file else { return };
        let Ok(text) = std::fs::read_to_string(file) else {
            return;
        };
        let kept: Vec<Kept> = serde_json::from_str(&text).unwrap_or_default();
        if kept.is_empty() {
            return;
        }
        let sessions: Vec<String> = kept.iter().map(|k| k.session.clone()).collect();
        let live = self.fleet.live_sessions(&sessions);
        let (mut back, mut gone) = (Vec::new(), Vec::new());
        {
            let mut q = self.lock();
            for k in kept {
                if live.contains(&k.session) {
                    q.adopt(k.request, k.placed, &k.session, now_ms());
                    back.push(k.session);
                } else {
                    gone.push(format!(
                        "{} ({}, {})",
                        k.session,
                        k.placed.door,
                        k.placed.host.as_deref().unwrap_or("this box")
                    ));
                }
            }
        }
        self.keep();
        let line = if gone.is_empty() {
            format!(
                "placement restarted: all {} placed sessions came back",
                back.len()
            )
        } else {
            format!(
                "placement restarted: {} came back, {} did not: {}. Resume them from committed \
                 state (leticode_start with `needs`, or `letibot --session`)",
                back.len(),
                gone.len(),
                gone.join(", ")
            )
        };
        self.say(watch::OPERATOR, &line);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One call, one answer.
    pub(crate) fn handle(&self, c: Call) -> Answer {
        match c {
            Call::Start {
                worktree,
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
                    seat_default: (self.seat_default)(&worktree),
                    ..Request::default()
                };
                self.start(req)
            }
            Call::Started { hold, session } => self.started(&hold, &session),
            Call::Move {
                session,
                needs,
                requester,
            } => self.move_session(&session, &needs, requester),
            Call::Rearm { need } => {
                if self
                    .gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rearm(&need)
                {
                    let line = format!("qwen4 re-armed for `{need}` starts");
                    self.say(watch::OPERATOR, &line);
                    Answer { line, ..ok("ok") }
                } else {
                    Answer::refused(format!("qwen4 is not off for `{need}` starts"))
                }
            }
            Call::Cancel { hold } => {
                let found = self.lock().cancel(&hold);
                self.tick(now_ms());
                if found { ok("ok") } else { gone(&hold, None) }
            }
            Call::Closed { session } => {
                self.lock().closed(&session);
                self.keep();
                self.tick(now_ms());
                ok("ok")
            }
            Call::Wait { hold, timeout_ms } => self.wait(&hold, Duration::from_millis(timeout_ms)),
            Call::Status => {
                let snap = self.read(false);
                let mut status = {
                    let q = self.lock();
                    status_json(&q.fold(snap), &q)
                };
                status["notes"] = json!(*self.notes.lock().unwrap_or_else(|e| e.into_inner()));
                status["qwen4_off"] =
                    json!(self.gate.lock().unwrap_or_else(|e| e.into_inner()).off);
                status["brain"] = json!(self.brain.is_some());
                Answer {
                    ok: true,
                    outcome: "ok".into(),
                    status: Some(status),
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
        let q_req = req.clone();
        let (offer, events) = self.lock().offer(&snap, req, now_ms());
        if !events.is_empty() {
            self.wake.notify_all();
        }
        match offer {
            Offer::Placed { hold, placed } => {
                let placed = self.refine(&hold, &snap, &q_req, &placed);
                placed_answer(&placed, hold)
            }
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

    /// Bind a placed hold to its session, and write the log's `start` row, or its `move` row when
    /// the session was placed before.
    fn started(&self, hold: &str, session: &str) -> Answer {
        let (before, now_held) = {
            let mut q = self.lock();
            let before =
                q.bound_to(session)
                    .filter(|h| h.id != hold)
                    .and_then(|h| match &h.state {
                        HoldState::Placed { placed, .. } => Some((**placed).clone()),
                        _ => None,
                    });
            if !q.bind(hold, session) {
                return gone(hold, q.ended(hold));
            }
            let now_held = q.hold(hold).and_then(|h| match &h.state {
                HoldState::Placed { placed, .. } => {
                    Some(((**placed).clone(), h.request.clone(), h.since_ms))
                }
                _ => None,
            });
            (before, now_held)
        };
        if let Some((placed, req, since)) = now_held {
            let local = self.fleet.local();
            let waited = now_ms().saturating_sub(since);
            match before {
                Some(from) => self.journal.write(
                    "move",
                    session,
                    journal::move_fields(&from, &placed, &req, &local, waited),
                ),
                None => self.journal.write(
                    "start",
                    session,
                    journal::start_fields(&placed, &req, &local, waited),
                ),
            }
            self.relearn();
        }
        self.keep();
        ok("ok")
    }

    /// `placement.move`: the ladder again for a running session, its current place sticky. The
    /// answer is a proposal with a hold; the requester runs the move and binds the hold.
    fn move_session(&self, session: &str, needs: &Value, requester: String) -> Answer {
        let needs = match Needs::parse(needs) {
            Ok(n) => n,
            Err(why) => return Answer::refused(why),
        };
        if self.fleet.on_card(session) {
            return Answer::refused(format!(
                "{session} is stopped on a card, and a person is the only thing that clears it: \
                 answer the card, then move"
            ));
        }
        let current = self.lock().bound_to(session).and_then(|h| match &h.state {
            HoldState::Placed { placed, .. } => Some(Sticky {
                door: placed.door.clone(),
                host: placed.host.clone(),
            }),
            _ => None,
        });
        let req = Request {
            needs,
            requester,
            sticky: current.clone(),
            moving: Some(session.to_string()),
            // `[seat] default` is a fact about a WORKTREE and a move names only a session, so
            // the crate's default stands - which is the key's own default, not a guess about
            // the file. A move that must know better carries the word on the call.
            ..Request::default()
        };
        let a = self.start(req);
        if a.outcome != "placed" {
            return a;
        }
        if let Some(cur) = &current
            && a.door.as_deref() == Some(cur.door.as_str())
            && a.host == cur.host
        {
            if let Some(h) = &a.hold {
                self.lock().cancel(h);
            }
            return Answer {
                ok: true,
                outcome: "stays".into(),
                door: a.door,
                host: a.host,
                line: format!("{session} stays: {} still fits these needs", cur.door),
                ..Answer::default()
            };
        }
        Answer {
            line: format!(
                "move {session} to {}: run `/models` (or `--migrate` for another host), then \
                 `placement.started` with this hold",
                a.line
            ),
            ..a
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
        let (mut events, closed) = {
            let mut q = self.lock();
            let closed = q.close_sessions(&live);
            (q.sweep(now), closed)
        };
        if closed > 0 {
            self.keep();
        }
        let (queued, bound_on_host) = {
            let q = self.lock();
            let on_host = q.holds().any(|h| {
                matches!(&h.state, HoldState::Placed { placed, session: Some(_) } if placed.host.is_some())
            });
            (q.queued(), on_host)
        };
        let watching = !self.lock().sessions().is_empty();
        if queued > 0 || watching {
            let snap = self.read(probe || bound_on_host);
            if queued > 0 {
                let granted = self.lock().wake(&snap, now);
                for e in &granted {
                    if let Event::Granted { hold, .. } = e {
                        let held = self.lock().hold(hold).and_then(|h| match &h.state {
                            HoldState::Placed { placed, .. } => {
                                Some(((**placed).clone(), h.request.clone()))
                            }
                            _ => None,
                        });
                        if let Some((p, req)) = held {
                            self.refine(hold, &snap, &req, &p);
                        }
                    }
                }
                events.extend(granted);
            }
            let learned = self.learned();
            let told = {
                let q = self.lock();
                let folded = q.fold(snap);
                self.watch.lock().unwrap_or_else(|e| e.into_inner()).beat(
                    &folded,
                    &q,
                    &learned,
                    &|s| self.journal.key(s),
                )
            };
            events.extend(told);
        }
        for e in &events {
            match e {
                Event::Told {
                    requester, line, ..
                } => self.say(requester, line),
                e => eprintln!("harnessd: placement {}", event_line(e)),
            }
        }
        self.wake.notify_all();
        events
    }
}

/// `[seat] default` for a start's worktree, in the ladder's words: rule 8 takes a warm VM slot
/// only for a seat whose file wants a guest. The same reader the bridge and a spawn use, so the
/// service and the start it answers cannot disagree about what the file says. An unreadable file
/// is not said twice from here - the start itself says it once, and the key's default stands.
fn seat_default_of(worktree: &str) -> SeatDefault {
    match crate::seat_default::default_for(Path::new(worktree), true).0 {
        crate::seat_default::SeatDefault::Vm => SeatDefault::Vm,
        crate::seat_default::SeatDefault::Host => SeatDefault::Host,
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
        Event::Told {
            hold,
            requester,
            line,
        } => format!("{hold} told {requester}: {line}"),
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
    /// Set once the room's peering is up: calls then route through the relay (P8).
    relay: Arc<OnceLock<Arc<super::relay::Relay>>>,
}

impl Service {
    /// Bind `path` and serve. `lease`, when given, must be taken first: a second hub is refused.
    pub fn start(
        path: &Path,
        fleet: Box<dyn Fleet>,
        lease: Option<PathBuf>,
    ) -> Result<Service, String> {
        Service::start_with(path, Inner::new(fleet), lease)
    }

    /// As [`Service::start`], with the journal, brain and teller already set on `inner`.
    pub fn start_with(
        path: &Path,
        inner: Inner,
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
        let inner = Arc::new(inner);
        inner.restore();
        let stop = Arc::new(AtomicBool::new(false));
        let relay = Arc::new(OnceLock::new());
        spawn_accept(
            listener,
            Arc::clone(&inner),
            Arc::clone(&stop),
            Arc::clone(&relay),
        );
        spawn_beat(Arc::clone(&inner), lease.clone(), Arc::clone(&stop));
        Ok(Service {
            inner,
            path: path.to_path_buf(),
            lease,
            stop,
            relay,
        })
    }

    /// The box's own service, on its socket with the fleet lease and the live sources.
    pub fn start_for_box(tell: Box<dyn Tell>) -> Result<Service, String> {
        let path = socket_path();
        let lease = lease_path(&path);
        let fleet = super::readers::LiveFleet::of_this_box();
        let brain = brain::of_this_box(&fleet.declared());
        if brain.is_none() {
            eprintln!(
                "harnessd: placement: no `{}` door (or {} = off), so close calls take rule 9's \
                 winner",
                brain::DOOR,
                brain::BRAIN_ENV
            );
        }
        let journal: Box<dyn Journal> = match journal::LogJournal::of_this_box() {
            Some(j) => Box::new(j),
            None => Box::new(NoJournal),
        };
        let mut inner = Inner::new(Box::new(fleet))
            .with_journal(journal)
            .with_brain(brain.map(|b| Box::new(b) as Box<dyn Brain>))
            .with_tell(tell);
        if let Some(f) = holds_path(&path) {
            inner = inner.with_holds_file(f);
        }
        Service::start_with(&path, inner, lease)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Join the room's mesh: offer placement when this box is the hub, relay to it otherwise.
    pub fn peered(&self, peer: letibot_room::peer::Peer) {
        let _ = self.relay.set(super::relay::attach(&self.inner, peer));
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

fn spawn_accept(
    listener: UnixListener,
    inner: Arc<Inner>,
    stop: Arc<AtomicBool>,
    relay: Arc<OnceLock<Arc<super::relay::Relay>>>,
) {
    let _ = std::thread::Builder::new()
        .name("placement-accept".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) => {
                        let inner = Arc::clone(&inner);
                        let relay = relay.get().cloned();
                        let _ = std::thread::Builder::new()
                            .name("placement-conn".into())
                            .spawn(move || serve(s, &inner, relay.as_deref()));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        });
}

fn serve(s: UnixStream, inner: &Inner, relay: Option<&super::relay::Relay>) {
    let _ = s.set_nonblocking(false);
    let Ok(mut w) = s.try_clone() else { return };
    let r = BufReader::new(s);
    for line in r.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Call>(&line) {
            Ok(c) => match relay {
                Some(r) => r.route(c, inner),
                None => inner.handle(c),
            },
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
