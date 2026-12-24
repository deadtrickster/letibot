//! One process appends to a session's transcript, and this is what says so: the
//! daemon's half of `letibot_tokencore::store::writers`.
//!
//! Two daemons appending to one session leave a conversation with a hole in it: the store's
//! trigger refuses the second writer's rows, too late to help. So a session is claimed when a
//! harness opens it, and a claim another live process holds refuses the open by name, before a
//! single row is written.
//!
//! Taken at open, not at the first append: an open is where the harm is decided
//! and it is not a write lock (SQLite has that) nor the per-repository lease.

use std::path::{Path, PathBuf};

use letibot_tokencore::store::Store;
use letibot_tokencore::store::writers::{SessionWriter, WriterOutcome};

/// How old a claim's heartbeat may be before another process may take it over long enough
/// that a daemon held up by a slow store is not mistaken for dead.
pub const TTL_MS: u64 = crate::mergequeue::lease::LEASE_TTL_MS;

/// The right to append to one session's transcript, for as long as this value lives.
/// Dropping it gives the session back, guarded on the owner so a claim that was taken over
/// cannot delete the successor's row.
pub struct Claim {
    /// `None` for an in-memory store, which no other process can reach and which has no file for
    /// the release to open.
    path: Option<PathBuf>,
    session_id: String,
    owner: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        // Best effort, and silent: a store that cannot be opened on the way out is a store that
        // has already gone, and the claim it leaves behind is one the pid's death will retire.
        if let Some(path) = &self.path
            && let Ok(store) = Store::open(path)
        {
            let _ = store.release_session_writer(&self.session_id, &self.owner);
        }
    }
}

/// This daemon's identity for one claim: host and pid from the lease identity, and a
/// nanosecond suffix so two claims in one process are two claims. The suffix is
/// load-bearing
fn me() -> (String, String, u32) {
    let lease = crate::mergequeue::lease::this_daemon();
    let owner = format!("{}/{}/{}", lease.host, lease.pid, crate::config::now_ns());
    (owner, lease.host.clone(), lease.pid)
}

/// Whether `pid` names a live, non-zombie process: `mergequeue::lease`'s
/// reading, so a claim and a lease agree about what *gone* means on this host.
fn alive(pid: u32) -> bool {
    letibot_tools::exec::procs::read(pid).is_some_and(|p| p.state != 'Z')
}

/// What the holder of a session is to this process, read once for the two doors that must agree:
/// the resume door, which must not announce a restore this daemon cannot perform, and [`claim`],
/// which refuses the open by name.
#[derive(Debug)]
pub(crate) enum Held {
    /// Nobody's, or a holder this process may take over. `expired_before` is the cutoff the store's
    /// own compare takes, under its transaction, so a holder that beats in between keeps its session.
    Takeable { expired_before: u64 },
    /// A live process holds it, and the open is refused naming who.
    By(SessionWriter),
}

/// Whether `session_id` is held, by the rule [`claim`] refuses by: the same three arms, read for
/// the door that answers a head before any open is attempted.
pub(crate) fn held(store: &Store, session_id: &str) -> Result<Held, String> {
    let host = crate::mergequeue::lease::this_daemon().host.clone();
    held_at(
        store,
        session_id,
        &host,
        letibot_sessionlog::registry::now_ms(),
    )
}

/// The live process that holds `session_id`'s transcript open, by the rule [`claim`] refuses by:
/// `None` when nobody holds it, or when the claim is one this box may take over (its pid is gone,
/// or another box's claim is past its TTL). head-api's session list reads this, so a row that
/// says a session is held and a wake that answers `held_elsewhere` cannot disagree.
pub fn holder(store: &Store, session_id: &str) -> Result<Option<SessionWriter>, String> {
    Ok(match held(store, session_id)? {
        Held::By(holder) => Some(holder),
        Held::Takeable { .. } => None,
    })
}

fn held_at(store: &Store, session_id: &str, host: &str, now: u64) -> Result<Held, String> {
    Ok(
        match store
            .session_writer(session_id)
            .map_err(|e| e.to_string())?
        {
            None => Held::Takeable { expired_before: 0 },
            // This pid before a re-exec: the claim outlived the image that made it.
            Some(h)
                if h.host == host
                    && crate::reexec::claimed_by_an_earlier_image(h.pid, h.claimed_ms) =>
            {
                Held::Takeable {
                    expired_before: u64::MAX,
                }
            }
            // On this host the pid is the whole fact: alive is never taken over, dead is taken over at
            // once (`u64::MAX`).
            Some(h) if h.host == host && alive(h.pid) => Held::By(h),
            Some(h) if h.host == host => Held::Takeable {
                expired_before: u64::MAX,
            },
            // Another host's claim cannot be asked about its pid, so it expires on the TTL alone.
            Some(h) if h.heartbeat_ms < now.saturating_sub(TTL_MS) => Held::Takeable {
                expired_before: now.saturating_sub(TTL_MS),
            },
            Some(h) => Held::By(h),
        },
    )
}

/// Claim this session's transcript for the harness about to open it, or refuse naming who
/// has it. The refusal carries the four facts a person needs: which session, which process
/// what two writers do to the store, and what to do about it.
pub fn claim(store: &Store, session_id: &str) -> Result<Claim, String> {
    let (owner, host, pid) = me();
    let now = letibot_sessionlog::registry::now_ms();
    // The cutoff is the caller's judgement and the whole of the liveness rule: 0 is never take
    // this over, `u64::MAX` is every claim is older than this.
    let expired_before = match held_at(store, session_id, &host, now)? {
        Held::Takeable { expired_before } => expired_before,
        Held::By(h) => return Err(refusal(session_id, &h, now)),
    };
    let outcome = store
        .claim_session_writer(session_id, &owner, pid, &host, now, expired_before)
        .map_err(|e| format!("claiming the session's writer row: {e}"))?;
    match outcome {
        WriterOutcome::Claimed { previous } => {
            if let Some(p) = previous {
                // A takeover is never silent: the other side of it is a process
                // this one decided was dead, and the log is where the judgement
                // lands so that a wrong one is legible afterwards.
                eprintln!(
                    "  {session_id}: took the session over from {owner_of} — pid {pid} on {host}, \
                     which claimed it {} s ago and is no longer running (or is on a host this \
                     daemon cannot ask about pids)",
                    now.saturating_sub(p.claimed_ms) / 1000,
                    owner_of = p.owner,
                    pid = p.pid,
                    host = p.host,
                );
            }
            Ok(Claim {
                path: store.path().map(Path::to_path_buf),
                session_id: session_id.to_string(),
                owner,
            })
        }
        WriterOutcome::HeldBy(h) => Err(refusal(session_id, &h, now)),
    }
}

/// The one sentence a refused open answers with; see [`claim`].
fn refusal(session_id: &str, holder: &SessionWriter, now_ms: u64) -> String {
    format!(
        "session {session_id} is being written by another process — {owner}, pid {pid} on {host}, \
         which claimed it {held} ago and is still running. Two processes appending to one \
         transcript is what corrupts it: the store's append-only trigger refuses the second \
         writer's rows (`transcript_item seq must be the next one`) and the conversation is left \
         with a hole no restart repairs. Nothing was opened and nothing was written. Attach to \
         the daemon that holds it (`leticode_attach`, or `letibot --status` for the folder), or \
         stop that process and open this one again — its claim is given back when it goes.",
        owner = holder.owner,
        pid = holder.pid,
        host = holder.host,
        held = human_age(now_ms.saturating_sub(holder.claimed_ms)),
    )
}

/// How long ago, in the words a diagnosis wants: seconds up to a minute, then minutes.
fn human_age(ms: u64) -> String {
    match ms / 1000 {
        s if s < 60 => format!("{s} s"),
        s => format!("{} min", s / 60),
    }
}

/// The workspace of the daemon `pid` is, from the runtime records the launchers write beside their
/// sockets: what a refused resume names as the holder. `None` when no record names the pid - a
/// one-shot, or a daemon no launcher started - and the sentence then names the process alone.
pub(crate) fn daemon_workspace(pid: u32) -> Option<String> {
    let entries = std::fs::read_dir(letibot_tools::lifecycle::rundir()).ok()?;
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| letibot_tools::lifecycle::daemon_record(&text))
        .find(|(_, at, _)| *at == Some(pid))
        .map(|(workspace, _, _)| workspace)
}

/// The sentence a head is owed when a daemon started for `session_id` finds the writer row held by
/// another live process: who holds it, the folder that process serves, and the one command that
/// opens the session there. `None` when the row is nobody else's, so a start refused for some other
/// reason still says the plain goodbye. The folder is the runtime record's ([`daemon_workspace`]).
pub(crate) fn held_elsewhere(store: &Store, session_id: &str) -> Option<String> {
    let Held::By(h) = held(store, session_id).ok()? else {
        return None;
    };
    // Our own claim is not a refusal: this daemon took the row and failed at something else, and
    // naming itself as the holder would send the operator to the folder they are already in.
    if h.pid == std::process::id() {
        return None;
    }
    Some(match daemon_workspace(h.pid) {
        Some(ws) => format!(
            "session {session_id} is held by the daemon of {ws}, pid {pid} — open it there: \
             cd {ws} && letibot --session {session_id}",
            pid = h.pid
        ),
        None => format!(
            "session {session_id} is held by pid {pid} on {host}, which no launcher record places \
             — stop it, or `letibot --status` in each folder to find the daemon that serves it",
            pid = h.pid,
            host = h.host
        ),
    })
}
