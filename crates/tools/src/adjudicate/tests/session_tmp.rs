//! The temp directory the daemon opened for this session, and nothing else under that name.
//!
//! A confined session is given `<owner root>/tmp/session`: the daemon makes it 0700 for that
//! session alone, binds it as the command's `/tmp`, adds it to the file fence, hands it to
//! `close()` to be removed, and prints it to the model as its scratch. Every one of those says
//! "this is where you write" - and a `write` into it asked (R456, 2026-12-29: a session writing
//! its own gate script to `tmp/session/r456-gate.sh`). The gate never knew the path existed:
//! [`crate::intent::Surroundings::scratch`] is the DAEMON's scratch root, which a confined
//! session's view does not even hold.

use super::*;

/// A nobody's-box spelling of one session's temp directory, in the layout
/// [`crate::lifecycle::session_dirs`] makes. Like `/w`, a fixture path this machine does not
/// hold, so the test measures the rule rather than this box.
const TMP: &str = "/gc/lab2x1/s-1796770647347739879/tmp/session";

/// The sibling owner root: another session's temp, one character of the name away.
const OTHER: &str = "/gc/lab2x1/s-1796771172184004419/tmp/session";

fn gate(mode: crate::mode::Mode) -> AdjudicatedGate {
    AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode)
        .with_session_tmpdir(Some(TMP.to_string()))
}

/// A `write` as the tool hands it to the gate, from the session's own workspace.
fn write_to(path: &str) -> Value {
    json!({"path": path, "content": "#!/bin/sh\ncargo test\n"})
}

/// The directory the session was opened with is its own, in the same way its worktree is: no
/// card, no model call, and the row says which place made it the session's.
#[test]
fn a_write_to_the_sessions_own_temp_is_its_own_work() {
    for path in [
        format!("{TMP}/r456-gate.sh"),
        format!("{TMP}/build/msg.txt"),
        // A directory the session's own command made under it is still inside it.
        format!("{TMP}/probe/out.txt"),
    ] {
        let args = write_to(&path);
        let mut g = gate(crate::mode::Mode::AUTO);
        let d = g.admit(&call("write", &args));
        assert!(
            matches!(d, GateDecision::Admit),
            "{path} is the session's own temp directory: {d:?}"
        );
        assert_eq!(g.log[0].decision.by, "gate:owned", "{path}");
        assert_eq!(
            g.log[0].ownership.as_deref(),
            Some("session_temp"),
            "{path}: the row names which place made it owned"
        );
    }
}

/// Without the directory handed in the same call is the ask it was: this is the RED half, and it
/// is the reason the rung cannot be satisfied by `/tmp` (which `Owned::of` already owns) or by
/// the scratch `Surroundings` carries (which is the daemon's).
#[test]
fn the_same_write_asks_when_the_gate_was_never_told_the_path() {
    let args = write_to(&format!("{TMP}/r456-gate.sh"));
    let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(crate::mode::Mode::AUTO);
    let d = g.admit(&call("write", &args));
    assert!(
        !matches!(d, GateDecision::Admit),
        "a path the gate was never handed is nobody's: {d:?}"
    );
}

/// The screen is about THIS session's temp and not about paths that look like it. A sibling
/// owner root is another session's - `lifecycle::child_prefix` puts a child beside this session,
/// never under it - and the daemon's scratch root, where every session's spill lives, is not one
/// directory the opener handed over.
#[test]
fn a_write_to_another_sessions_temp_still_asks() {
    for path in [
        format!("{OTHER}/r456-gate.sh"),
        // The parent of this session's own temp: the owner root is one session's, but a write
        // to the root itself was never handed over and is not admitted on a prefix.
        "/gc/lab2x1/s-1796770647347739879/tmp/elsewhere".to_string(),
        "/gc/lab2x1/tmp/session/x".to_string(),
        "/etc/letibot.conf".to_string(),
    ] {
        let args = write_to(&path);
        let mut g = gate(crate::mode::Mode::AUTO);
        let d = g.admit(&call("write", &args));
        assert!(
            !matches!(d, GateDecision::Admit),
            "{path} is not this session's own temp: {d:?}"
        );
    }
}

/// What the directory is NOT: an always-ask call in it stays an always-ask call, and a delete of
/// the directory itself is not the write that was asked about. `ownership::admits` refuses the
/// always-ask list by name, and this is the rung where that has to hold.
#[test]
fn destroying_inside_the_sessions_temp_is_not_admitted_by_this_rung() {
    let args = json!({"command": format!("rm -rf {TMP}/build")});
    let mut g = gate(crate::mode::Mode::AUTO);
    let d = g.admit(&bash(&args));
    assert!(
        !matches!(d, GateDecision::Admit),
        "a delete of a tree the session did not create on the record still asks: {d:?}"
    );
}
