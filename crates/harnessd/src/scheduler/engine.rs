//! One tick: take requests, settle runs that ended, enforce deadlines, then fire what is due.
//! Requests come first so a `pause --all` dropped while the coordinator was down holds at start.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::config::{Loaded, Missed, Schedule};
use super::cron::{Zone, stamp};
use super::parts::{Board, Handle, Notify, Row, Runner, SessionEnd, Watch};
use super::state::{self, Entry, Outcome, Running, State, Verb};
use super::{Live, RunResult, RunSession, RunSpec};

/// How late a slot may be seen and still count as on time, not missed.
pub const GRACE_MS: u64 = 120_000;
/// Between the SIGTERM at the deadline and the SIGKILL.
pub const KILL_GRACE_MS: u64 = 10_000;
/// Board rows kept: one per run, newest first.
pub const BOARD_ROWS: usize = 50;
/// The longest run result quoted in an `fyi`; the run dir has the rest.
const SAID_MAX: usize = 600;
/// How often an orphaned run asks the session's daemon again. The tick is 5s and a live session
/// needs no asking that often; every ask is a head on that daemon.
pub const WATCH_ASK_MS: u64 = 30_000;

pub struct Engine {
    dir: PathBuf,
    registry: PathBuf,
    off: PathBuf,
    here: String,
    zone: Zone,
    clock: Box<dyn Fn() -> u64 + Send>,
    runner: Box<dyn Runner>,
    notify: Box<dyn Notify>,
    board: Box<dyn Board>,
    state: State,
    handles: HashMap<String, Box<dyn Handle>>,
    rows: Option<Vec<Row>>,
    loaded: Loaded,
    loaded_mtime: Option<SystemTime>,
    started: bool,
    /// Which pid belongs to which row, for the room's consent door.
    live: Live,
    /// The fourth door: what became of the session a run started. `None` - every engine built
    /// without one - keeps the old reading, where the watcher's exit code is the whole story.
    watch: Option<Box<dyn Watch>>,
    /// When each run last asked it, so a live session is not attached to on every tick.
    asked: HashMap<String, u64>,
    /// Which orphaned runs have had their one line said.
    orphan_said: std::collections::HashSet<String>,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dir: PathBuf,
        registry: PathBuf,
        off: PathBuf,
        here: String,
        clock: Box<dyn Fn() -> u64 + Send>,
        runner: Box<dyn Runner>,
        notify: Box<dyn Notify>,
        board: Box<dyn Board>,
    ) -> Engine {
        Engine {
            dir,
            registry,
            off,
            here,
            zone: Zone::Local,
            clock,
            runner,
            notify,
            board,
            state: State::default(),
            handles: HashMap::new(),
            rows: None,
            loaded: Loaded::default(),
            loaded_mtime: None,
            started: false,
            live: Live::default(),
            watch: None,
            asked: HashMap::new(),
            orphan_said: std::collections::HashSet::new(),
        }
    }

    pub fn with_zone(mut self, zone: Zone) -> Engine {
        self.zone = zone;
        self
    }

    /// Install the door that answers for the session a run started. See [`SessionEnd`].
    pub fn with_watch(mut self, watch: Box<dyn Watch>) -> Engine {
        self.watch = Some(watch);
        self
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The runs going, shared with the room's consent door: it answers "is this process that row's
    /// run?" from here, and only the engine ever writes it.
    pub fn live(&self) -> &Live {
        &self.live
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    fn reload(&mut self, said: &mut Vec<String>) {
        let mtime = std::fs::metadata(&self.registry)
            .and_then(|m| m.modified())
            .ok();
        if self.started && mtime == self.loaded_mtime {
            return;
        }
        self.loaded = super::config::load(&self.registry);
        self.loaded_mtime = mtime;
        for e in &self.loaded.errors {
            said.push(e.clone());
        }
    }

    /// Off when the file exists or `pause --all` was asked. Runs already going still settle.
    fn off(&self) -> bool {
        self.state.paused_all || self.off.exists()
    }

    pub fn tick(&mut self) -> Vec<String> {
        let mut said = Vec::new();
        let now = (self.clock)();
        if !self.started {
            let (s, bad) = State::load(&self.state_path());
            self.state = s;
            said.extend(bad);
            self.adopt(&mut said);
        }
        self.reload(&mut said);
        self.started = true;
        let asked = state::take_requests(&self.dir);
        // A box with no schedules and nothing asked writes nothing: only the hub keeps a state.
        let idle = asked.is_empty()
            && self.loaded.schedules.is_empty()
            && self.state.schedules.is_empty()
            && !self.state.paused_all;
        let mut by_hand: Vec<String> = Vec::new();
        for r in asked {
            match r.verb {
                Verb::Pause if r.target == "all" => self.state.paused_all = true,
                Verb::Resume if r.target == "all" => self.state.paused_all = false,
                Verb::Pause | Verb::Resume => {
                    let e = self.state.schedules.entry(r.target.clone()).or_default();
                    e.paused = r.verb == Verb::Pause;
                }
                Verb::Run => by_hand.push(r.target),
            }
        }
        self.settle(now, &mut said);
        let hub_elsewhere = self.loaded.hub.as_ref().is_some_and(|h| *h != self.here);
        let schedules = self.loaded.schedules.clone();
        let off = self.off();
        for s in &schedules {
            let e = self.state.schedules.entry(s.id.clone()).or_default();
            let Some(last) = e.last_slot_ms else {
                // A schedule seen for the first time starts from now: nothing fires retroactively.
                e.last_slot_ms = Some(now);
                continue;
            };
            let Some((n, newest)) = s.trigger.due(last, now, self.zone) else {
                continue;
            };
            e.last_slot_ms = Some(newest);
            if off || hub_elsewhere || e.paused {
                continue;
            }
            let late = now.saturating_sub(newest) > GRACE_MS;
            if late && s.missed == Missed::Skip {
                said.push(format!(
                    "{}: missed {n} slot(s), waiting for the next",
                    s.id
                ));
                continue;
            }
            let why = if n > 1 || late {
                format!(
                    "catch-up for {n} missed slot(s), the last {}",
                    stamp(newest)
                )
            } else {
                format!("slot {}", stamp(newest))
            };
            self.fire(s, now, why, &mut said);
        }
        for id in by_hand {
            if self.off() || hub_elsewhere {
                said.push(format!(
                    "{id}: run by hand refused, the scheduler is off here"
                ));
                continue;
            }
            match schedules.iter().find(|s| s.id == id) {
                Some(s) => self.fire(s, now, "by hand".into(), &mut said),
                None => said.push(format!("{id}: no such schedule")),
            }
        }
        self.state.beat_ms = now;
        if idle {
            return said;
        }
        if let Err(e) = self.state.save(&self.state_path()) {
            said.push(format!("state not saved: {e}"));
        }
        said
    }

    /// Runs a previous coordinator left going are watched again, not restarted.
    fn adopt(&mut self, said: &mut Vec<String>) {
        for (id, e) in &self.state.schedules {
            if let Some(r) = &e.running {
                self.handles
                    .insert(id.clone(), self.runner.adopt(r.pid, r.start));
                self.live.started(r.pid, r.start, id);
                said.push(format!("{id}: watching run {} again", r.run));
            }
        }
    }

    fn fire(&mut self, s: &Schedule, now: u64, why: String, said: &mut Vec<String>) {
        if let Some(r) = self
            .state
            .schedules
            .get(&s.id)
            .and_then(|e| e.running.clone())
        {
            let o = Outcome {
                run: format!("{}-{now}", s.id.replace('/', ".")),
                started_ms: now,
                ended_ms: now,
                result: "skipped".into(),
                said: format!("{why}: run {} is still running", r.run),
            };
            said.push(format!("{}: {}", s.id, o.said));
            self.row(&s.id, &o, false);
            self.entry(&s.id).push(o);
            return;
        }
        let run = format!("{}-{now}", s.id.replace('/', "."));
        let dir = self.dir.join("runs").join(&run);
        let deadline_ms = now + s.deadline.as_millis() as u64;
        let spec = RunSpec {
            run: run.clone(),
            schedule: s.id.clone(),
            project: s.project.clone(),
            action: s.action.clone(),
            verify: s.verify.clone(),
            folders: s.folders.clone(),
            here: self.here.clone(),
            started_ms: now,
            deadline_ms,
            owner: s.owner.clone(),
        };
        let spawned = serde_json::to_vec_pretty(&spec)
            .map_err(|e| e.to_string())
            .and_then(|b| state::write_atomic(&dir.join("spec.json"), &b))
            .and_then(|()| self.runner.spawn(&dir));
        match spawned {
            Ok(h) => {
                let r = Running {
                    run: run.clone(),
                    pid: h.pid(),
                    start: h.start(),
                    started_ms: now,
                    deadline_ms,
                    killed_ms: None,
                    why: why.clone(),
                };
                self.handles.insert(s.id.clone(), h);
                // The handle is moved into `handles` above, so the pid and start are read first.
                self.live.started(r.pid, r.start, &s.id);
                let e = self.entry(&s.id);
                e.running = Some(r);
                e.last_fire_ms = Some(now);
                said.push(format!("{}: started {run} ({why})", s.id));
                let words = format!("{} {run}: running, {why}", s.id);
                self.put_row(&run, words, true);
            }
            Err(e) => {
                let o = Outcome {
                    run: run.clone(),
                    started_ms: now,
                    ended_ms: now,
                    result: "failed".into(),
                    said: format!("did not start: {e}"),
                };
                self.finish(s.id.clone(), s.owner.clone(), o, &dir, said);
            }
        }
    }

    fn entry(&mut self, id: &str) -> &mut Entry {
        self.state.schedules.entry(id.to_string()).or_default()
    }

    /// Reap what ended, and signal what is past its deadline.
    fn settle(&mut self, now: u64, said: &mut Vec<String>) {
        let ids: Vec<String> = self
            .state
            .schedules
            .iter()
            .filter(|(_, e)| e.running.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let r = self.state.schedules[&id].running.clone().expect("filtered");
            let h = self
                .handles
                .entry(id.clone())
                .or_insert_with(|| self.runner.adopt(r.pid, r.start));
            if let Some(exit) = h.poll() {
                self.handles.remove(&id);
                // The pid is nobody's run from here: a recycled number must not answer for the row.
                self.live.ended(r.pid);
                let dir = self.dir.join("runs").join(&r.run);
                let result: Option<RunResult> = std::fs::read(dir.join("result.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok());
                // A watcher that ended with no result is not the end of the work when the run had
                // started a session for it. The coordinator dies - an update, a kill, the unit that
                // hosts it restarting - and the session it prompted goes on working: the record is
                // keyed on the session, not on the pid that watched it.
                let mut taken: Option<(&'static str, String)> = None;
                let mut missing = String::new();
                if result.is_none() && r.killed_ms.is_none() {
                    match self.witness(&id, &dir, now) {
                        None => {}
                        // Still working: the row stays open on the session's own clock, and the
                        // deadline below is what bounds it.
                        Some(SessionEnd::Live) if now < r.deadline_ms => {
                            if self.orphan_said.insert(id.clone()) {
                                said.push(format!(
                                    "{id}: {} 's watcher is gone; its session is still working, so \
                                     the run stays open",
                                    r.run
                                ));
                            }
                            continue;
                        }
                        Some(SessionEnd::Live) => {
                            taken = Some((
                                "deadline",
                                "the watcher is gone and its session was still working at the \
                                 deadline; the session was left running"
                                    .into(),
                            ))
                        }
                        Some(SessionEnd::Ended { ok, said: words }) => {
                            // The run dir keeps the end it took, for whoever reads the dir next.
                            let _ = state::write_atomic(
                                &dir.join("result.json"),
                                &serde_json::to_vec_pretty(&RunResult {
                                    ok,
                                    stage: "session".into(),
                                    said: words.clone(),
                                    session: named_session(&dir),
                                    worktree: None,
                                })
                                .unwrap_or_default(),
                            );
                            taken = Some((
                                if ok { "ok" } else { "failed" },
                                format!(
                                    "the watcher ended without a result; the session ended: {words}"
                                ),
                            ));
                        }
                        // Which half is missing goes into the failure's own words.
                        Some(SessionEnd::Unknown { why }) => missing = format!("; {why}"),
                    }
                }
                let (kind, words) = match taken {
                    Some(kw) => kw,
                    None => match (&r.killed_ms, result) {
                        (Some(_), res) => (
                            "deadline",
                            format!(
                                "killed at its deadline {}{}",
                                stamp(r.deadline_ms),
                                res.map(|x| format!(" - {}", x.said)).unwrap_or_default()
                            ),
                        ),
                        (None, Some(res)) if res.ok => ("ok", res.said),
                        (None, Some(res)) if res.stage == "deadline" => ("deadline", res.said),
                        (None, Some(res)) => {
                            ("failed", format!("{} failed: {}", res.stage, res.said))
                        }
                        (None, None) if exit.code == Some(0) => ("ok", "exited 0".into()),
                        (None, None) => (
                            "failed",
                            match exit.code {
                                Some(c) => format!("exited {c} and left no result{missing}"),
                                None => format!("ended with no exit code and no result{missing}"),
                            },
                        ),
                    },
                };
                self.asked.remove(&id);
                self.orphan_said.remove(&id);
                let owner = self
                    .loaded
                    .schedules
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.owner.clone())
                    .unwrap_or_else(|| "operator".into());
                self.entry(&id).running = None;
                let o = Outcome {
                    run: r.run.clone(),
                    started_ms: r.started_ms,
                    ended_ms: now,
                    result: kind.into(),
                    said: words,
                };
                self.finish(id, owner, o, &dir, said);
                continue;
            }
            if now >= r.deadline_ms {
                match r.killed_ms {
                    None => {
                        h.signal(false);
                        said.push(format!("{id}: {} past its deadline, SIGTERM", r.run));
                        if let Some(run) = self.entry(&id).running.as_mut() {
                            run.killed_ms = Some(now);
                        }
                    }
                    Some(k) if now >= k + KILL_GRACE_MS => h.signal(true),
                    Some(_) => {}
                }
            }
        }
    }

    /// What became of the session this run started, for a watcher that left no result. `None` when
    /// there is no door at all, and then the exit code is the whole story as it always was. Between
    /// asks the last answer stands: only a live session is still open to be asked, and a live
    /// session is worth one head per [`WATCH_ASK_MS`], not one per tick.
    fn witness(&mut self, id: &str, dir: &Path, now: u64) -> Option<SessionEnd> {
        let watch = self.watch.as_ref()?;
        let named: RunSession = std::fs::read(dir.join("session.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if named.session.is_empty() {
            return Some(SessionEnd::Unknown {
                why: "the run never named a session".into(),
            });
        }
        if self
            .asked
            .get(id)
            .is_some_and(|t| now.saturating_sub(*t) < WATCH_ASK_MS)
        {
            return Some(SessionEnd::Live);
        }
        self.asked.insert(id.to_string(), now);
        Some(watch.session_end(&named))
    }

    /// Record an ended run. Success is silent; anything else is one `fyi` to the owner.
    fn finish(
        &mut self,
        id: String,
        owner: String,
        o: Outcome,
        dir: &Path,
        said: &mut Vec<String>,
    ) {
        said.push(format!("{id}: {} {} - {}", o.run, o.result, o.said));
        self.row(&id, &o, false);
        if o.result != "ok" {
            let mut words = o.said.clone();
            if words.len() > SAID_MAX {
                let mut cut = SAID_MAX;
                while !words.is_char_boundary(cut) {
                    cut -= 1;
                }
                words.truncate(cut);
                words.push_str("...");
            }
            let text = format!(
                "schedule {id}: run {} {} - {words}. Log: {}",
                o.run,
                o.result,
                dir.join("log").display()
            );
            if let Err(e) = self.notify.fyi(&owner, &text) {
                said.push(format!("{id}: the fyi to {owner} did not go: {e}"));
            }
        }
        self.entry(&id).push(o);
    }

    fn row(&mut self, id: &str, o: &Outcome, running: bool) {
        let words = format!("{id} {}: {} - {}", o.run, o.result, o.said);
        self.put_row(&o.run, words, running);
    }

    /// One row per run, keyed by the run id at the start of its words after the schedule id.
    fn put_row(&mut self, run: &str, content: String, running: bool) {
        let rows = self.rows.get_or_insert_with(|| self.board.load());
        let key = format!(" {run}:");
        rows.retain(|r| !r.content.contains(&key));
        rows.insert(0, Row { content, running });
        rows.truncate(BOARD_ROWS);
        self.board.write(rows);
    }
}

/// The session this run started, from the `session.json` the runner left. The end is recorded with
/// the run, so whoever reads the dir sees which session the words came from.
fn named_session(dir: &Path) -> Option<String> {
    std::fs::read(dir.join("session.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<RunSession>(&b).ok())
        .map(|n| n.session)
        .filter(|s| !s.is_empty())
}
