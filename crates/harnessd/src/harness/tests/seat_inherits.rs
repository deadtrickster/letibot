//! An unplaced child of a session at `allow-all` sits where its parent sits - the operator's standing
//! decision that allow-all reaches children: **no VM, no asks**. `[seat] default` places a child nobody
//! placed, and it used to place that one too: the child went to the default's VM, and a VM child that
//! needs a file on this box asks for it with a `host` card, so an allow-all session's child put cards
//! to the operator (MEASURED 2026-11-29: `ls`/`tail` of `~/Library/Logs/letibot`, from
//! `beacon-survives-a-rebuilt-binary`).

use std::path::Path;

use super::*;
use letibot_tools::builtins::task::{Placement, TaskSpec};
use letibot_tools::mode::Mode;

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A runner for a parent session at `at`, as the daemon would have built it: the seat default applies
/// to its children, as it does for every session a daemon opens. The point is the parent's live one.
fn runner_at(under: &Path, at: Mode, parent_in_a_vm: bool) -> HarnessTaskRunner {
    let mut cfg = Config::for_this_box(under);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = "s-parent".into();
    cfg.mode = at;
    cfg.seat_default_applies = true;
    // A search key on the box seats `web_search`; none is needed to decide a placement.
    cfg.web_search = None;
    if parent_in_a_vm {
        cfg.placement = Placement::Firecode;
    }
    let parts = Parts::load(&cfg).expect("the tokeniser loads");
    HarnessTaskRunner::for_enqueue(
        &parts,
        cfg,
        letibot_sessionlog::registry::Registry::new(),
        Vec::new(),
    )
}

#[test]
fn a_child_of_an_allow_all_session_is_not_placed_by_the_seat_default() {
    let dir = Scratch::new("seat-inherits");
    let runner = runner_at(&dir.0, Mode::ALLOW_ALL_HERE, false);
    let (placement, copy) = runner
        .child_placement(&TaskSpec::default())
        .expect("a child nobody placed still gets a placement");
    assert_eq!(
        placement,
        Placement::Host,
        "an allow-all session's child runs where its parent runs, not in the seat default's VM"
    );
    assert!(copy.is_none(), "no VM, so no tree is copied for one");
}

/// The rule apart from the machine: which parent takes its child out of the seat default's hands.
#[test]
fn only_a_parent_at_allow_all_on_this_box_keeps_its_child_out_of_the_seat_default() {
    use crate::seat_default::Seat;
    let dir = Scratch::new("seat-inherits-seat");
    for (at, in_a_vm, want, why) in [
        (
            Mode::ALLOW_ALL_HERE,
            false,
            Seat::Interactive,
            "allow-all, consented on this box",
        ),
        (
            Mode::ALLOW_ALL,
            false,
            Seat::Interactive,
            "allow-all, wherever the box allows it",
        ),
        (
            Mode::AUTO_EDITS,
            false,
            Seat::Headless,
            "automode with edits, however it was earned",
        ),
        (
            Mode::WRITES_ALLOWED,
            false,
            Seat::Headless,
            "writes allowed",
        ),
        (Mode::ALWAYS_ASK, false, Seat::Headless, "always-ask"),
        (
            Mode::ALLOW_ALL_HERE,
            true,
            Seat::Headless,
            "a parent INSIDE a VM: its allow-all speaks for its guest, not for this box",
        ),
    ] {
        let runner = runner_at(&dir.0, at, in_a_vm);
        assert_eq!(
            runner.seat_of_an_unplaced_child(),
            want,
            "{why} ({at:?}, parent in a VM: {in_a_vm})"
        );
    }
}

/// A placement somebody ASKED for is returned as it was asked: the standing decision takes a child
/// out of the DEFAULT's hands, not out of its caller's.
#[test]
fn a_placement_somebody_asked_for_is_still_theirs() {
    let dir = Scratch::new("seat-inherits-asked");
    let runner = runner_at(&dir.0, Mode::ALLOW_ALL_HERE, false);
    for asked in [Placement::Firecode, Placement::Host] {
        let spec = TaskSpec {
            placement: asked.clone(),
            placement_asked: true,
            ..TaskSpec::default()
        };
        let (placement, _) = runner
            .child_placement(&spec)
            .expect("a child somebody placed gets its placement");
        assert_eq!(
            placement, asked,
            "a caller that wrote `where` gets what it wrote, whatever the parent's point"
        );
    }
}
