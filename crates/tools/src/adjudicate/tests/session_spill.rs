//! The spill directory the daemon opened for this session, and nothing else under that name.
//!
//! `<owner root>/tmp/spill` is where a session's own tool output lands: `lifecycle::session_dirs`
//! makes it 0700 for that session alone (`lifecycle.rs`), `lifecycle::own_view` binds it read-write
//! into the confined view at its own path, and `open.rs` adds it to the file fence beside the
//! session's `/tmp`. The shell and the file tools can both write there already - only the gate did
//! not know the directory belongs to this session, so a `write` into it asked (R474, the gap R455
//! named and left for its own row).

use super::*;

use crate::backend::ExecBackend as _;

/// A nobody's-box spelling of one session's spill directory, in the layout
/// [`crate::lifecycle::session_dirs`] makes: `<owner root>/tmp/spill`. Like `/w`, a fixture path
/// this machine does not hold, so the test measures the rule rather than this box.
const SPILL: &str = "/gc/lab2x1/s-1796770647347739879/tmp/spill";

/// The sibling owner root: another session's spill, one character of the name away.
const OTHER: &str = "/gc/lab2x1/s-1796771172184004419/tmp/spill";

/// The gate as the opener wires it, with the spill it was handed (which is what the backend
/// answers, and nothing else).
fn gate(mode: crate::mode::Mode, spill: Option<String>) -> AdjudicatedGate {
    AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode)
        .with_session_spilldir(spill)
}

/// A `write` as the tool hands it to the gate, from the session's own workspace.
fn write_to(path: &str) -> Value {
    json!({"path": path, "content": "0123456789\n"})
}

/// The directory the session's output spills to is its own, in the same way its worktree is: no
/// card, no model call, and the row says which place made it the session's.
#[test]
fn a_write_to_the_sessions_own_spill_is_its_own_work() {
    for path in [
        format!("{SPILL}/job-j1.out"),
        format!("{SPILL}/web/fetch-8f3a.html"),
        // A directory the session's own command made under it is still inside it.
        format!("{SPILL}/tmux/default"),
    ] {
        let args = write_to(&path);
        let mut g = gate(crate::mode::Mode::AUTO, Some(SPILL.to_string()));
        let d = g.admit(&call("write", &args));
        assert!(
            matches!(d, GateDecision::Admit),
            "{path} is the session's own spill directory: {d:?}"
        );
        assert_eq!(g.log[0].decision.by, "gate:owned", "{path}");
        assert_eq!(
            g.log[0].ownership.as_deref(),
            Some("session_temp"),
            "{path}: the row names which place made it owned, as the temp beside it does"
        );
    }
}

/// Without the directory handed in the same call is the ask it was: this is the RED half, and the
/// reason neither `/tmp` (which `Owned::of` already owns) nor the scratch `Surroundings` carries
/// (the DAEMON's scratch root, which a confined session cannot even reach) can stand in for it.
#[test]
fn the_same_write_asks_when_the_gate_was_never_told_the_path() {
    let args = write_to(&format!("{SPILL}/job-j1.out"));
    let mut g = gate(crate::mode::Mode::AUTO, None);
    let d = g.admit(&call("write", &args));
    assert!(
        !matches!(d, GateDecision::Admit),
        "a path the gate was never handed is nobody's: {d:?}"
    );
}

/// The path is the BACKEND's answer and never a directory this process happens to hold. A local
/// `HostBackend` answers the one it was opened with and a gate fed that answer owns it; a session
/// placed on another box gets a backend whose [`crate::backend::ExecBackend::scratch_dir`] is the
/// trait default - `None` - and a gate fed that answer owns nothing of this box's. That is why the
/// door is on the backend rather than on a config field: `Config` is filled in from the LOCAL
/// backend, before the placement replaces it.
#[test]
fn the_spill_the_gate_owns_is_the_one_the_backend_answered() {
    let args = write_to(&format!("{SPILL}/job-j1.out"));

    // The local substrate answers the directory it was opened with, and that is what the gate owns.
    let local = crate::backend::HostBackend::new(std::env::temp_dir()).expect("a root that exists");
    let local = local.with_scratch_dir(SPILL);
    assert_eq!(
        local.scratch_dir().as_deref(),
        Some(SPILL),
        "the backend answers the spill it was given"
    );
    let mut g = gate(crate::mode::Mode::AUTO, local.scratch_dir());
    assert!(
        matches!(g.admit(&call("write", &args)), GateDecision::Admit),
        "the gate was handed this session's spill: {:?}",
        g.log[0]
    );

    // A placement names no directory of this box's, so a gate fed its answer owns nothing here.
    let placed = crate::testing::PlacedHost {
        host: "xmg over ssh".into(),
    };
    assert!(
        placed.scratch_dir().is_none(),
        "a backend whose tools run elsewhere has nothing of this box's to name"
    );
    let mut g = gate(crate::mode::Mode::AUTO, placed.scratch_dir());
    let d = g.admit(&call("write", &args));
    assert!(
        !matches!(d, GateDecision::Admit),
        "the gate was handed nothing, so this box's spill is still nobody's: {d:?}"
    );

    // And a sibling owner root's spill - another session's - is not this one's either.
    let mut g = gate(crate::mode::Mode::AUTO, Some(SPILL.to_string()));
    let d = g.admit(&call("write", &write_to(&format!("{OTHER}/job-j1.out"))));
    assert!(
        !matches!(d, GateDecision::Admit),
        "{OTHER} belongs to another session: {d:?}"
    );
}
