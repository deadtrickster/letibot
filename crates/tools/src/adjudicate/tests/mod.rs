//! The adjudicated gate's tests, one file per theme, plus the fixtures they share. A theme file
//! reaches everything here through `use super::*`.

use super::*;

use serde_json::json;

use std::collections::BTreeSet;

fn call<'a>(name: &'a str, args: &'a Value) -> GateCall<'a> {
    GateCall {
        name,
        access: Access::Write,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: "/w",
        target_exists: Some(true),
        scripts: &[],
        preview: &[],
    }
}

// ---------------------------------------------------------------- fixtures

/// An adjudicator that always picks the first option whose kind matches, and records what it was
/// shown.
struct Fixed {
    id: &'static str,
    allow: bool,
    seen: std::sync::Mutex<Option<Option<ModelAdvice>>>,
}

impl Fixed {
    fn new(id: &'static str, allow: bool) -> Self {
        Fixed {
            id,
            allow,
            seen: std::sync::Mutex::new(None),
        }
    }
}

impl Adjudicator for Fixed {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        *self.seen.lock().unwrap() = Some(req.advice.clone());
        let want = |o: &&DecisionOption| o.kind.admits() == self.allow;
        match req.options.iter().find(want) {
            Some(o) => AdjudicationDecision::selected(req, &o.id, self.id, "because"),
            None => AdjudicationDecision::unavailable(req, self.id, "no such option"),
        }
    }
    /// Stands in for a model adjudicator, so it reports like one: a double that answered without
    /// saying whether an oracle was consulted would exercise the `consulted: false` fallback in
    /// every test and never the real path.
    fn last_advice(&self) -> Option<ModelAdvice> {
        self.id.starts_with("model").then(|| ModelAdvice {
            consulted: true,
            would: if self.allow { "admit" } else { "ask" },
            by: self.id.to_string(),
            basis: "because".into(),
            cites: Vec::new(),
            latency_ms: 1,
            unsure: None,
        })
    }
    fn describe(&self) -> String {
        self.id.to_string()
    }

    /// The corpus columns come from the adjudicator that asked an oracle, so the fixture carries
    /// both halves of the exchange.
    fn last_brief(&self) -> Option<String> {
        Some(format!(
            "brief — {}\ntrail: 1 operator message(s) of 1 scanned",
            self.id
        ))
    }

    fn last_reply(&self) -> Option<String> {
        Some("It follows from what was asked.\nALLOW 0".to_string())
    }
}

// -----------------------------------------------------------------------
// The four outcome classes, at the gate.
// -----------------------------------------------------------------------

/// A boundary that encloses, for the fixtures whose subject is something a boundary then admits:
/// every namespace entered, both seals held rather than merely not open, and egress denied, which
/// is the least `Bwrap::probe` will accept.
fn measured_boundary() -> crate::exec::Boundary {
    use crate::exec::{Egress, Namespace, NsState, Seal, SealKind, ViewSpec};
    let mut ns = std::collections::BTreeMap::new();
    for n in Namespace::ALL {
        ns.insert(
            n,
            NsState::Entered {
                inode: format!("{}:[1]", n.proc_name()),
            },
        );
    }
    let mut seals = std::collections::BTreeMap::new();
    for k in SealKind::ALL {
        seals.insert(
            k,
            Seal::Held {
                how: "the fixture says it was tried and did not take".into(),
            },
        );
    }
    crate::exec::Boundary {
        mechanism: "bubblewrap 0.11.1 (fixture)".into(),
        platform: crate::exec::confine::Mechanism::Namespaces,
        view: ViewSpec::project_only("/w"),
        egress: Egress::Denied,
        ns,
        seals,
        props: std::collections::BTreeMap::new(),
        measured_at: std::time::SystemTime::now(),
    }
}

fn pinned() -> crate::intent::Surroundings {
    crate::intent::Surroundings {
        scratch: None,
        home: Some("/home/dead".into()),
        workspace: Some("/w".into()),
        shell: crate::intent::ShellTrust::Pinned {
            how: "test fixture".into(),
        },
        seen_hosts: BTreeSet::new(),
        session: Default::default(),
        programs: Default::default(),
        shell_path: None,
        granted: Vec::new(),
        guest: false,
        fleet_hosts: Default::default(),
    }
}

fn bash<'a>(args: &'a Value) -> GateCall<'a> {
    GateCall {
        name: "bash",
        access: Access::Exec,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: "/w",
        target_exists: None,
        scripts: &[],
        preview: &[],
    }
}

/// The ladder's inputs for a call nothing was left off: a durable rule when one is named, and a session
/// grant that would be honoured. A test that wants a missing rung asks the gate for it instead of
/// assembling an [`Offer`] by hand, so a rung and its note cannot disagree only in a fixture.
fn offered(derived: Option<&str>, program: &str) -> Offer {
    Offer {
        derived: derived.map(str::to_string),
        program: program.to_string(),
        session: true,
        note: None,
    }
}

// -------------------------------------------------------------------------
// The audit rows, read back at decision time
// -------------------------------------------------------------------------

/// The same call with a turn id that carries a sequence, so ages are computable. `bash` names its
/// turn "t1", which parses to nothing and is the honest `None` everywhere else.
fn bash_at<'a>(args: &'a Value, turn_id: &'a str) -> GateCall<'a> {
    GateCall {
        turn_id,
        ..bash(args)
    }
}

/// The same `bash` call with the script it names handed over at these bytes, which is how the real
/// tool reaches the gate: [`crate::runtime::scripts_for`] measures the file and puts the digest on
/// the row, and a pin the gate cannot measure is a pin that never gets written.
fn bash_script_at<'a>(
    args: &'a Value,
    turn_id: &'a str,
    scripts: &'a [crate::runtime::ScriptSource],
) -> GateCall<'a> {
    GateCall {
        scripts,
        ..bash_at(args, turn_id)
    }
}

/// One script's bytes, with the digest the runtime would have computed for exactly those bytes.
fn one_script(path: &str, text: &str) -> crate::runtime::ScriptSource {
    crate::runtime::ScriptSource {
        path: path.into(),
        body: crate::runtime::ScriptBody::Read(text.into()),
        digest: Some(crate::runtime::digest_of(text.as_bytes())),
    }
}

mod allow_all;
mod automode_in_scope;
mod boundary;
mod breaker;
mod briefed;
mod card;
mod config;
mod created_paths;
mod floor;
mod gate;
mod grants;
mod guest;
mod history;
mod internals;
mod late;
mod memory;
mod outcomes;
/// A session waiting on its own job with a `sleep` or a loop, instead of trusting the delivery:
/// the rung that refuses it, and the shape it must leave alone.
mod own_job_poll;
mod own_resource;
mod owned_tree;
mod read_grant;
mod refusal;
/// A destroy or a signal aimed at a run another session started, refused on the record of who
/// started what. The matching itself is in `runowner::tests`; this is the door.
mod run_owner;
/// The session's spill directory as an owned root too: the same door, opened on the path the
/// backend's `scratch_dir` names, so a `write` of tool overflow there is the session's own work.
mod session_spill;
/// The session's own temp directory as an owned root: the gate learns the path from the backend
/// that made it, and nothing under a sibling owner root comes with it.
mod session_tmp;
/// The one `git stash` list every worktree of a repository shares, and the sessions who take
/// from it.
mod stash;
mod supervised;
mod unasked;
mod view;
mod worktree_scope;
