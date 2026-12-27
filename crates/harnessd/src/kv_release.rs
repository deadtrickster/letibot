//! A session that is done for good is released on the doors that hold its KV
//! ([`letibot_provider::release`]). One worker thread sends: ending a session never waits for a
//! server, and a daemon's stop waits for it no longer than [`DRAIN`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use letibot_provider::release::{DOORS_FILE, HeldDoors, Outcome, Released, Releaser};
use letibot_sessionlog::SessionOrigin;
use letibot_sessionlog::registry::{Registry, SessionEnd};
use letibot_tokencore::store::Store;

use crate::config::{Config, StoreAt};

/// The most a stopping daemon waits for releases already queued.
pub const DRAIN: Duration = Duration::from_secs(3);

/// The record of the doors `cfg`'s session was sent to.
pub fn held_doors(cfg: &Config) -> HeldDoors {
    Records::of(cfg).held(&cfg.session_id)
}

/// Where every session's record is, and the file that says which doors are ours.
#[derive(Debug, Clone)]
pub struct Records {
    logs: PathBuf,
    providers: Option<PathBuf>,
}

impl Records {
    pub fn of(cfg: &Config) -> Records {
        Records {
            logs: cfg.logs_for(""),
            providers: cfg.providers_file.clone(),
        }
    }

    /// This box's own, for a command with no daemon config. `None` with no data directory.
    pub fn here() -> Option<Records> {
        Some(Records {
            logs: letibot_paths::logs_root()?,
            providers: None,
        })
    }

    fn held(&self, session: &str) -> HeldDoors {
        HeldDoors::at(self.logs.join(session).join(DOORS_FILE))
    }
}

enum Job {
    Ended(String, SessionEnd),
    /// Answered once everything queued before it is sent.
    Drain(Sender<()>),
}

/// The queue to a daemon's release worker.
#[derive(Clone)]
pub struct Releases {
    jobs: Sender<Job>,
}

impl Releases {
    /// Wait for what is queued, for at most `patience`. `false` when it ran out.
    pub fn drain(&self, patience: Duration) -> bool {
        let (done, wait) = channel();
        if self.jobs.send(Job::Drain(done)).is_err() {
            return true;
        }
        !matches!(wait.recv_timeout(patience), Err(RecvTimeoutError::Timeout))
    }
}

/// Release this daemon's ended sessions from now on.
pub fn install(registry: &Arc<Registry>, cfg: &Config) -> Releases {
    let (jobs, queue) = channel();
    let worker = Worker {
        records: Records::of(cfg),
        at: cfg.store_at(),
        registry: Arc::downgrade(registry),
        releaser: Releaser::default(),
    };
    let _ = std::thread::Builder::new()
        .name("kv-release".into())
        .spawn(move || worker.run(&queue));
    let hook = jobs.clone();
    registry.on_session_end(Arc::new(move |session: &str, end| {
        let _ = hook.send(Job::Ended(session.to_string(), end));
    }));
    Releases { jobs }
}

struct Worker {
    records: Records,
    at: Option<StoreAt>,
    registry: std::sync::Weak<Registry>,
    releaser: Releaser,
}

impl Worker {
    fn run(mut self, queue: &Receiver<Job>) {
        while let Ok(job) = queue.recv() {
            match job {
                Job::Ended(session, end) => self.ended(&session, end),
                Job::Drain(done) => {
                    let _ = done.send(());
                }
            }
        }
    }

    fn ended(&mut self, session: &str, end: SessionEnd) {
        let held = self.records.held(session);
        if held.load().is_empty() || !self.is_over(session, end) {
            return;
        }
        let file = self.records.providers.as_deref();
        let sent = self.releaser.ended(&held, session, file);
        record(session, end.word(), &sent);
    }

    /// Whether the end that was said still stands. A child taken up again since is running, and
    /// the operator's own conversation is only let go of by a close, for `--continue` to reopen.
    fn is_over(&self, session: &str, end: SessionEnd) -> bool {
        let store = || self.at.as_ref().and_then(|at| at.open_existing().ok());
        match end {
            SessionEnd::Landed | SessionEnd::Archived => true,
            SessionEnd::Closed => store().is_some_and(|s| !operators_own(&s, session)),
            SessionEnd::Collected => {
                let busy = self
                    .registry
                    .upgrade()
                    .and_then(|r| r.get(session))
                    .is_some_and(|hub| hub.turn_in_flight());
                let running = store()
                    .and_then(|s| s.subagent_run(session).ok().flatten())
                    .is_some_and(|run| run.state == "running");
                !busy && !running
            }
        }
    }
}

/// A row with no parent and no origin is read as the operator's, as every listing reads it. So is
/// a session whose row cannot be read.
fn operators_own(store: &Store, session: &str) -> bool {
    match store.session(session) {
        Ok(Some(s)) => {
            s.parent_session_id.is_none()
                && s.origin
                    .as_deref()
                    .and_then(SessionOrigin::parse)
                    .unwrap_or_default()
                    == SessionOrigin::Operator
        }
        _ => true,
    }
}

/// The metrics row for each door, and the log line where there is something to say.
fn record(session: &str, end: &str, sent: &[Released]) {
    for r in sent {
        crate::instruments::kv_release(session, end, r);
        if !matches!(r.outcome, Outcome::Unsupported(_)) || first_time(&r.door) {
            eprintln!("  {session} · {end}; {}", said(r));
        }
    }
}

/// A server without the route says so for every session: one line per door is enough.
fn first_time(door: &str) -> bool {
    static SAID: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SAID.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(door.to_string())
}

/// One door's answer, for a person.
pub fn said(r: &Released) -> String {
    match &r.outcome {
        Outcome::Freed(f) => {
            let mut line = if f.deferred {
                format!("`{}` drops its KV when the turn in flight ends", r.door)
            } else {
                format!(
                    "`{}` dropped its KV: {} freed ({} cell(s), {} seat(s), {} in ram, {} on disk)",
                    r.door,
                    letibot_tools::lifecycle::human_bytes(f.bytes_freed),
                    f.cells,
                    f.seats,
                    f.ram_entries,
                    f.disk_records
                )
            };
            if f.backends_failed > 0 {
                line.push_str(&format!(
                    "; {} of its {} server(s) did not release",
                    f.backends_failed, f.backends
                ));
            }
            line
        }
        Outcome::Unsupported(status) => format!(
            "`{}` has no session release (HTTP {status}), so its KV ages out there",
            r.door
        ),
        Outcome::Failed(why) => format!("`{}` did not release its KV: {why}", r.door),
    }
}

/// Release sessions that ended in this process, which has no daemon's worker: `session archive`
/// and `gc --archive-settled`. Waits for the doors, each bounded.
pub fn archived_here<'a>(records: &Records, sessions: impl IntoIterator<Item = &'a str>) {
    let mut releaser = Releaser::default();
    for session in sessions {
        let held = records.held(session);
        let sent = releaser.ended(&held, session, records.providers.as_deref());
        record(session, SessionEnd::Archived.word(), &sent);
    }
}

/// `letibot session release ID`: ask every door that takes a release, and say what each answered.
/// The exit status is 1 when a door failed.
pub fn by_hand(cfg: &Config, session: &str) -> Result<i32, String> {
    if letibot_provider::release::session_url("", session).is_none() {
        return Err(format!("`{session}` is not a session id"));
    }
    let held = Records::of(cfg).held(session);
    let sent = Releaser::default().by_hand(&held, session, cfg.providers_file.as_deref());
    if sent.is_empty() {
        let file: PathBuf = cfg
            .providers_file
            .clone()
            .unwrap_or_else(|| "providers.toml".into());
        return Err(format!(
            "no door takes a release: none in {} is `hosting = \"self\"` with `release_on_end` on",
            file.display()
        ));
    }
    for r in &sent {
        crate::instruments::kv_release(session, "by_hand", r);
        println!("{session}: {}", said(r));
    }
    let failed = sent.iter().any(|r| matches!(r.outcome, Outcome::Failed(_)));
    Ok(i32::from(failed))
}

#[cfg(test)]
mod tests;
