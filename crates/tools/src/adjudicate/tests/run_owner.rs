//! The gate's half of the run record: a destroy or a signal aimed at a run ANOTHER session started
//! is refused with its owner named, whatever the asking model calls it and whatever the point is.
//!
//! On 2026-12-30 a package asked the `host` door twice to `kill -9` and `rm -rf` a sibling seat's
//! `rcheck-iso` run on lab1x2, once labelling it "own run". The matching itself is tested in
//! `runowner::tests`; here it is the door: which doors are read, which point cannot override it,
//! and what a seat with no record sees.

use super::*;
use crate::builtins::host::HOST_TOOL;
use crate::runowner::{CHECKOUT_PREFIX, LEDGER, LOCAL, Run};

const OTHER: &str = "s-1798000000000000001";
const ME: &str = "s-1798595060424384927";
const ID: &str = "1735000000-4321";
const LAB1X2: &str = "192.168.1.144";

/// One run of another session's, on lab1x2 under both spellings that line carries.
fn a_run(owner: &str, boxes: &[&str], pid: u32) -> Run {
    Run {
        run: ID.into(),
        owner: owner.into(),
        boxes: boxes.iter().map(|b| b.to_string()).collect(),
        paths: vec![format!("~/{CHECKOUT_PREFIX}{ID}")],
        pids: vec![pid],
        at_ms: letibot_metrics::now_ms(),
        derived: false,
        command: format!("bash ~/letibot-build/bin/rcheck-iso.sh /w {LAB1X2} lab1x2 letibot-tools"),
    }
}

/// A ledger file holding exactly these runs. A fixture path the test writes and the gate is told
/// to read: nothing here opens the box's own ledger. Every gate gets its OWN file — the suite runs
/// these tests in parallel in one process, and two gates reading one path read each other's runs.
fn ledger(runs: &[Run]) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let file = std::env::temp_dir().join(format!(
        "letibot-run-owner-{}-{}-{}.{LEDGER}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    let text: String = runs
        .iter()
        .map(|r| {
            format!(
                "{}\n",
                serde_json::to_string(r).expect("serialize a record")
            )
        })
        .collect();
    std::fs::write(&file, text).expect("write the fixture ledger");
    file
}

fn gate(mode: crate::mode::Mode, runs: &[Run]) -> AdjudicatedGate {
    gate_at(mode, runs, ME)
}

fn gate_at(mode: crate::mode::Mode, runs: &[Run], me: &str) -> AdjudicatedGate {
    AdjudicatedGate::closed()
        .with_surroundings(pinned())
        .with_mode(mode)
        .with_identity(me, "dead")
        .with_run_ledger(ledger(runs))
}

/// The `host` door: one command, on this box, from a seat whose own tools run elsewhere.
fn host<'a>(args: &'a Value) -> GateCall<'a> {
    GateCall {
        name: HOST_TOOL,
        access: Access::Exec,
        ..bash(args)
    }
}

/// The line the incident was spelled in, at an address, under the alias, and at a machine this
/// call does not aim at.
fn destroy_at(box_name: &str) -> String {
    format!("ssh {box_name} 'rm -rf ~/{CHECKOUT_PREFIX}{ID}'")
}

/// A destroy aimed at another session's run is refused, and the sentence says whose it was: the
/// asker is told whose work it nearly removed, not merely that something said no.
#[test]
fn another_sessions_run_is_refused_at_the_host_door() {
    let args = json!({ "command": destroy_at(LAB1X2) });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LAB1X2, "lab1x2"], 4321)],
    );
    match g.admit(&host(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(
                tell.contains(OTHER),
                "the refusal does not name the owner: {tell}"
            );
            assert!(
                tell.contains(ID),
                "the refusal does not name the run: {tell}"
            );
            assert!(tell.contains("Nothing was killed or removed"), "{tell}");
        }
        other => panic!("another session's run was not refused: {other:?}"),
    }
    assert_eq!(g.log[0].decision.by, "boundary:run-owner");
}

/// The same rule on the door a host seat has, or the rule would cover one hole and not the other.
#[test]
fn the_same_rule_reads_the_bash_door() {
    let args = json!({ "command": destroy_at(LAB1X2) });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LAB1X2, "lab1x2"], 4321)],
    );
    let d = g.admit(&bash(&args));
    assert!(matches!(d, GateDecision::Refuse { .. }), "{d:?}");
    assert_eq!(g.log[0].decision.by, "boundary:run-owner");
}

/// A standing answer that admits everything does not reach past this: the point decides what the
/// session may do to its OWN work, and another session's run is not its work.
#[test]
fn no_point_overrides_the_owners_refusal() {
    for mode in [
        crate::mode::Mode::ALLOW_ALL,
        crate::mode::Mode::WRITES_ALLOWED,
        crate::mode::Mode::AUTO,
    ] {
        let args = json!({ "command": destroy_at("lab1x2") });
        let mut g = gate(mode, &[a_run(OTHER, &[LAB1X2, "lab1x2"], 4321)]);
        let d = g.admit(&host(&args));
        assert!(matches!(d, GateDecision::Refuse { .. }), "{mode:?}: {d:?}");
        assert_eq!(g.log[0].decision.by, "boundary:run-owner", "{mode:?}");
    }
}

/// The owner asking for its own run is the job it was opened for. Nothing about that path changed.
#[test]
fn the_owner_of_the_run_is_not_refused() {
    let args = json!({ "command": destroy_at(LAB1X2) });
    let mut g = gate_at(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LAB1X2, "lab1x2"], 4321)],
        OTHER,
    );
    let d = g.admit(&host(&args));
    assert_ne!(
        g.log[0].decision.by, "boundary:run-owner",
        "the owner was refused its own run: {d:?}"
    );
}

/// `rm -rf ~/letibot-check-*` takes every run on the box with it. It is refused while one of them
/// belongs to somebody else and is unremarkable once none does.
#[test]
fn a_wildcard_over_every_run_is_refused_while_one_belongs_to_another_session() {
    let args = json!({ "command": format!("rm -rf ~/{CHECKOUT_PREFIX}*") });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LOCAL], 4321)],
    );
    let d = g.admit(&bash(&args));
    assert!(matches!(d, GateDecision::Refuse { .. }), "{d:?}");
    assert_eq!(g.log[0].decision.by, "boundary:run-owner");

    let mut clean = gate(crate::mode::Mode::ALLOW_ALL, &[]);
    let d = clean.admit(&bash(&args));
    assert_ne!(
        clean.log[0].decision.by, "boundary:run-owner",
        "with no foreign run recorded the wildcard is a cleanup: {d:?}"
    );
}

/// A record of a run on another machine does not refuse a call that aims elsewhere: the paths are
/// per-box, and `~/letibot-check-<id>` on one box is not the directory on another.
#[test]
fn a_run_on_another_box_is_not_reached() {
    let args = json!({ "command": destroy_at("lab1x2") });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &["10.0.0.9"], 4321)],
    );
    let d = g.admit(&host(&args));
    assert_ne!(
        g.log[0].decision.by, "boundary:run-owner",
        "a record of another box refused this call: {d:?}"
    );
}

/// The second spelling of the incident: a signal at the process this box started for that run.
/// Pids are this box's always, so this one does not ask which box the call named.
#[test]
fn a_signal_at_a_recorded_pid_is_refused() {
    let args = json!({ "command": "kill -9 4321" });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LAB1X2], 4321)],
    );
    match g.admit(&bash(&args)) {
        GateDecision::Refuse { tell, .. } => {
            assert!(tell.contains(OTHER), "{tell}");
            assert!(tell.contains("4321"), "{tell}");
        }
        other => panic!("a signal at another session's pid was not refused: {other:?}"),
    }
    assert_eq!(g.log[0].decision.by, "boundary:run-owner");
    // A pid no record claims is today's behaviour: the ask, not this refusal.
    let args = json!({ "command": "kill -9 9999" });
    let mut g = gate(
        crate::mode::Mode::ALLOW_ALL,
        &[a_run(OTHER, &[LAB1X2], 4321)],
    );
    g.admit(&bash(&args));
    assert_ne!(g.log[0].decision.by, "boundary:run-owner");
}

/// No record, no refusal: a box that has never started a check run, or a session whose ledger is
/// empty, decides as it did the day before this rule existed.
#[test]
fn with_no_record_the_door_behaves_as_it_did() {
    let args = json!({ "command": destroy_at(LAB1X2) });
    let mut g = gate(crate::mode::Mode::ALLOW_ALL, &[]);
    let d = g.admit(&host(&args));
    assert_ne!(
        g.log[0].decision.by, "boundary:run-owner",
        "an empty ledger refused this: {d:?}"
    );
}

/// A ledger file that is not there is the same as an empty one, and a call that destroys nothing
/// never goes looking: the gate admits the work it always admitted.
#[test]
fn a_missing_ledger_refuses_nothing_and_a_read_only_call_never_opens_one() {
    let absent = std::env::temp_dir().join(format!(
        "letibot-run-owner-{}-absent.jsonl",
        std::process::id()
    ));
    let at_absent = |me: &str| {
        AdjudicatedGate::closed()
            .with_surroundings(pinned())
            .with_mode(crate::mode::Mode::ALLOW_ALL)
            .with_identity(me, "dead")
            .with_run_ledger(absent.clone())
    };
    let args = json!({ "command": "git status" });
    let mut g = at_absent(ME);
    assert_eq!(g.admit(&bash(&args)), GateDecision::Admit);
    let args = json!({ "command": destroy_at(LAB1X2) });
    let mut g = at_absent(ME);
    let d = g.admit(&host(&args));
    assert_ne!(
        g.log[0].decision.by, "boundary:run-owner",
        "a ledger that is not there refused this: {d:?}"
    );
}
