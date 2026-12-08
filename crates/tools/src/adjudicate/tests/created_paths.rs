//! R445: a path the session's own command created is owned for the session's lifetime.
//!
//! The four live cases (2026-12-08): `git worktree remove --force /build/main-wt-r443` refused
//! three times with *nothing in the trail asks for this*, although the worktree was one the session
//! had just added; a build log the session's own command redirected into `/tmp`, and its `rm -f`
//! of it afterwards, on the always-ask list; `git -C <its own worktree> branch --show-current`
//! asked at automode; an inline read-only `/proc` loop refused as unresolved.
//!
//! The contract these pin: a path this session's own command created - a worktree it added, a file
//! it wrote, a directory it made - is owned for the session's lifetime, so writing and removing
//! inside it is admitted at automode; a path the session did NOT create still asks; and a PURE read
//! - even a read of the record's own path - is judged by the ladder, not by the record.

use super::*;

/// A gate at `mode` with `created` already recorded, the way the runtime records what a command
/// made: the path goes into the view record, and [`AdjudicatedGate::owned`] reads it live.
fn gate_with(mode: crate::mode::Mode, created: &[&str]) -> AdjudicatedGate {
    let view = std::sync::Arc::new(crate::view::ViewGrants::new());
    let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode)
        .with_view_grants(view);
    for p in created {
        g.own_created(std::path::Path::new(p));
    }
    g
}

/// The gate's word for the call: `Ok(the row's `by`)` when it admitted, `Err(why)` when it put
/// the call to somebody. With no adjudicator attached an ask comes back a refusal, which is the
/// ask, and these assertions read it as one.
fn verdict(g: &mut AdjudicatedGate, command: &str) -> Result<String, String> {
    let args = json!({ "command": command });
    let before = g.log.len();
    match g.admit(&bash(&args)) {
        GateDecision::Admit => Ok(g.log[before..]
            .last()
            .map(|r| r.decision.by.clone())
            .unwrap_or_default()),
        GateDecision::Refuse { tell, .. } => Err(tell
            .lines()
            .find(|l| l.starts_with("reading:"))
            .unwrap_or("asked")
            .to_string()),
    }
}

/// Case 1: the worktree the session added is the session's own work, so removing it lands in what
/// the session owns. `git worktree remove` itself carries no scoped operand - it finds the tree from
/// the repository - so what the record admits is the part of the same removal a person can name:
/// clearing the tree, the writes a `remove --force` stands for, before the removal itself.
#[test]
fn a_worktree_the_session_added_is_removed_without_a_card() {
    for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::AUTO_EDITS] {
        let mut g = gate_with(mode, &["/build/main-wt-r443"]);
        let at = verdict(&mut g, "rm -rf /build/main-wt-r443")
            .unwrap_or_else(|why| panic!("rm -rf of its own worktree at `{mode:?}`: {why}"));
        assert_eq!(at, "gate:owned");
    }
}

/// And the worktree nobody made is still nobody's to remove: the record is about the path this
/// session's command made, not about the directory it sits in.
#[test]
fn a_worktree_no_one_created_still_asks() {
    let mut g = gate_with(crate::mode::Mode::AUTO, &[]);
    assert!(
        verdict(&mut g, "git worktree remove --force /build/main-wt-r443").is_err(),
        "a worktree the session did not create is not its own work"
    );
    let mut g = gate_with(crate::mode::Mode::AUTO, &["/build/main-wt-r443"]);
    assert!(
        verdict(&mut g, "git worktree remove --force /build/other-wt").is_err(),
        "a sibling of the created worktree is covered by nothing"
    );
}

/// Case 2: the log the session's own command wrote is its own artefact, and removing it is not
/// the destruction the always-ask list is for - the list exists to put the operator's files to
/// the operator. This is the one entry the created-path rung speaks for.
#[test]
fn a_file_the_session_wrote_is_removed_without_a_card() {
    for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::AUTO_EDITS] {
        let mut g = gate_with(mode, &["/tmp/r439-clippy2.log"]);
        let at = verdict(&mut g, "rm -f /tmp/r439-clippy2.log")
            .unwrap_or_else(|why| panic!("rm -f of its own log at `{mode:?}`: {why}"));
        assert_eq!(at, "gate:owned");
    }
}

/// The three ways case 2 must NOT be widened: a file in the same directory the session did not
/// write, the file with no record at all, and the directory the file sits in.
#[test]
fn a_destruction_of_nothing_created_still_asks() {
    let mut g = gate_with(crate::mode::Mode::AUTO, &["/tmp/r439-clippy2.log"]);
    assert!(
        verdict(&mut g, "rm -f /tmp/someone-elses.log").is_err(),
        "the directory is not the record"
    );
    let mut g = gate_with(crate::mode::Mode::AUTO, &[]);
    assert!(
        verdict(&mut g, "rm -f /tmp/r439-clippy2.log").is_err(),
        "an unrecorded file asks whatever directory it is in"
    );
    let mut g = gate_with(crate::mode::Mode::AUTO, &["/tmp/r439-clippy2.log"]);
    assert!(
        verdict(&mut g, "rm -rf /tmp").is_err(),
        "the parent of a created file is not the session's"
    );
}

/// Case 3: reading the tree the session added - `git -C` into it - is judged with the tree as the
/// call's own directory, and a read whose every placed path is the record's own lands in what the
/// session owns (the `effects` region screen consults the record). The row says the record, not
/// the mode: `gate:owned`, with the tree named.
#[test]
fn a_read_of_a_created_tree_is_admitted_on_the_record() {
    for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::AUTO_EDITS] {
        let mut g = gate_with(mode, &["/build/main-wt-r443"]);
        let at = verdict(&mut g, "git -C /build/main-wt-r443 branch --show-current")
            .unwrap_or_else(|why| panic!("{mode:?}: {why}"));
        assert_eq!(at, "gate:owned", "the row must name the record");
    }
}

/// And the record admits no read it did not record: a tree nobody made, and a sibling of the made
/// one, are read as the host's - whatever rung then admits them, the row does not claim the record.
#[test]
fn a_read_of_a_tree_no_one_created_still_asks() {
    for created in [vec![], vec!["/build/main-wt-r443"]] {
        let paths: Vec<&str> = created.iter().map(|s| s.as_ref()).collect();
        let mut g = gate_with(crate::mode::Mode::AUTO, &paths);
        let probe = if created.is_empty() {
            "git -C /build/main-wt-r443 branch --show-current"
        } else {
            "git -C /build/other-wt branch --show-current"
        };
        if let Ok(at) = verdict(&mut g, probe) {
            assert_ne!(at, "gate:owned", "{probe} is not on the record");
        }
    }
}
