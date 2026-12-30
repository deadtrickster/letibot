//! What a closed session leaves that the worker cannot reach: its VM, and the owner row that says
//! its compute is gone.
//!
//! A close is answered on the connection's thread, but the firecode backend that owns the guest
//! belongs to the worker, which may be inside that guest's tool call for minutes. This settles the
//! VM without waiting for the worker, through the backend's own `down`, so the copy-out still happens.
//!
//! The owner's row is the other half (`docs/lifecycle.md` d.3): `closed` is a state nothing goes
//! back from on its own, so a closed session's leftovers are not live and hold no daemon up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_sessionlog::registry::{CloseSettler, Registry};
use letibot_tokencore::store::{OwnerState, ReapAct, ReapEvent};

use crate::config::StoreAt;

/// How long the worker gets to close the harness itself first. A worker between items answers in
/// milliseconds; one that has not after this is inside a call, and that call is holding the guest.
pub const CLOSE_GRACE: Duration = Duration::from_secs(3);

/// How often that window is looked at: the answer is usually the first look, so the wait is cheap.
const POLL: Duration = Duration::from_millis(250);

/// Install the settler on a daemon's registry. `at` is where the owner row lives: a daemon with no
/// store settles only the VM.
pub fn install(registry: &Arc<Registry>, at: Option<StoreAt>) {
    registry.set_close_settler(Arc::new(Settles { at }));
}

/// [`CloseSettler`] over this process's own record of the VMs it booted, and over the owner row.
struct Settles {
    at: Option<StoreAt>,
}

impl CloseSettler for Settles {
    fn closed(&self, session_id: &str) {
        let session = session_id.to_string();
        let at = self.at.clone();
        // Its own thread: the connection's next act is the ack a head is waiting for, and a `down`
        // waits on a client and then on the copy-out.
        std::thread::spawn(move || {
            // On the record: a session closed a minute after it started is how a daemon ends
            // with nothing built, and the owner row's sentence is the why.
            match owner_closed(at.as_ref(), &session) {
                Some(why) => {
                    crate::start_record::say(format!("session {session} closed: {why}"));
                }
                None => crate::start_record::say(format!("session {session} closed")),
            }
            // And where its evidence is: a close keeps the scratch, it does not delete it. Said on
            // the same record the operator reads when they ask what a stopped package left.
            if let Some(said) = scratch_kept(at.as_ref(), &session) {
                crate::start_record::say(format!("session {session} scratch: {said}"));
            }
            if !letibot_tools::firecode::held_for(&session) {
                return;
            }
            let started = Instant::now();
            while started.elapsed() < CLOSE_GRACE {
                // The worker got there first, which is the ordinary case, and it already did the
                // copy-out: nothing here to settle.
                if !letibot_tools::firecode::held_for(&session) {
                    return;
                }
                std::thread::sleep(POLL);
            }
            if letibot_tools::firecode::down_session(&session) {
                eprintln!(
                    "  {session} · closed while its worker was busy; its VM was brought down here, \
                     and the client blocked in it comes back"
                );
            }
        });
    }
}

/// Write the owner's `closed` state down, once: this is the close trigger the design calls
/// `leticode_stop`, and what it leaves is the row the plan and the daemon's idle exit read.
/// Answers the sentence it wrote, for the record.
fn owner_closed(at: Option<&StoreAt>, session: &str) -> Option<&'static str> {
    let at = at?;
    let store = at.open().ok()?;
    let owner = store.owner(session).ok()??;
    if owner.state.compute_gone() {
        return None;
    }
    let now = letibot_metrics::now_ms() as i64;
    let why =
        "closed by `leticode_stop` (or a head quitting): its compute is gone and the rows stay";
    store
        .set_owner_state(session, OwnerState::Closed, why, now)
        .ok()?;
    let _ = store.put_reap_event(&ReapEvent {
        at_ms: now,
        owner_id: session.to_string(),
        kind: None,
        host: None,
        handle: None,
        act: ReapAct::Close.word().to_string(),
        said: why.to_string(),
        by: "the session's close".into(),
    });
    Some(why)
}

/// Where the close left the session's evidence, said for the record and journaled as a `keep`.
/// The scratch is kept `[gc] scratch_keep` and then a pass removes it; before this a stop took it
/// with the session, which is how a finished audit lost 194 screenshots on 2026-12-30. `None`
/// when this box holds no scratch for that session — a session placed on another host wrote its
/// scratch there, and that host's sweep keeps it by the same rule.
fn scratch_kept(at: Option<&StoreAt>, session: &str) -> Option<String> {
    let now = letibot_tools::lifecycle::now_ms();
    let (dir, until) = letibot_tools::lifecycle::kept_scratch_here(session, now)?;
    let said = letibot_tools::lifecycle::kept_scratch_said(&dir, until, now);
    if let Some(at) = at
        && let Ok(store) = at.open()
    {
        let _ = store.put_reap_event(&ReapEvent {
            at_ms: now,
            owner_id: session.to_string(),
            kind: Some(letibot_tools::lifecycle::SCRATCH_KIND.to_string()),
            host: None,
            handle: Some(dir.display().to_string()),
            act: ReapAct::Keep.word().to_string(),
            said: said.clone(),
            by: "the session's close".into(),
        });
    }
    Some(said)
}
