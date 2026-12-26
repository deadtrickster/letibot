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

/// A session open on this box at `at`, with a shell: its open puts it in the tree table at its
/// point, which is what a spawn reads of a session that is not the parent. Bind it: dropped, it
/// leaves the table.
fn open_at(parts: &Parts, dir: &Path, id: &str, at: Mode) -> Harness {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    // The Mac's own daemon seat, which carries a shell behind `allow_bash`: a session with a
    // process host is the one whose open registers it in the tree table.
    cfg.seat = crate::config::Seat::Leticode;
    cfg.mode = at;
    cfg.allow_bash = true;
    // A search key on the box seats `web_search`, and a gated tool with nobody behind the gate
    // refuses the open. The box's own permission file is not the fixture's either.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.store = Some(dir.join("sessions.db"));
    // No adjudicator handed in: the open builds the head's own, as it does for every session a
    // daemon opens. `NoAdjudicator` refuses to open a seat with gated tools (`open.rs`, the
    // *attach an adjudicator* error), and a seat with a shell is one.
    Harness::open_with(parts, cfg, letibot_sessionlog::Hub::new(id), None, None)
        .expect("the session opens")
}

fn runner_of(parts: &Parts, dir: &Path, at: Mode) -> HarnessTaskRunner {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.mode = at;
    HarnessTaskRunner::for_enqueue(
        parts,
        cfg,
        letibot_sessionlog::registry::Registry::new(),
        Vec::new(),
    )
}

/// The operator: *the rano session is allow-all, yet its queue reviewer put an exec card to me.*
/// A reviewer is a child of the review queue's session and took ITS point, and the operator's
/// allow-all is their own session's. It now takes the point of the session that put the branch up.
#[test]
fn a_reviewer_of_a_live_allow_all_owner_opens_at_its_point_with_no_asks() {
    use crate::config::Seat;
    use letibot_tools::{Access, GateCall, GateDecision};
    // Its sessions seat a shell, whose boundary binds paths under `$HOME`.
    let _env = letibot_testenv::EnvGuard::lock();
    let dir = Scratch::new("seat-inherits-reviewer");
    let parts = Parts::load(&Config::for_this_box(&dir.0)).expect("the tokeniser loads");
    // The owner: the operator's session at `allow-all`, as `/mode` leaves it on this box. And the
    // review queue's own session, at a narrower point, which is what the reviewer used to inherit.
    let owner = open_at(&parts, &dir.0, "s-owner", Mode::ALLOW_ALL_HERE);
    let queue = open_at(&parts, &dir.0, "s-queue", Mode::WRITES_ALLOWED);
    let runner = runner_of(&parts, &dir.0, Mode::WRITES_ALLOWED);
    assert_eq!(
        runner.inherited_point_of(Some("s-owner")),
        Some(("s-owner".into(), Mode::ALLOW_ALL_HERE)),
        "an owner open here at allow-all hands its point down"
    );
    // The reviewer the queue starts for the owner's row: a gatekeeper-seated child of the queue's.
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = "s-owner-sub-1".into();
    cfg.parent_session_id = Some("s-queue".into());
    cfg.point_of = Some("s-owner".into());
    cfg.seat = Seat::Gatekeeper;
    // The queue's point, which is what the spawn hands every other child.
    cfg.mode = Mode::WRITES_ALLOWED;
    cfg.allow_bash = true;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.store = Some(dir.0.join("sessions.db"));
    let h = Harness::open_with(
        &parts,
        cfg,
        letibot_sessionlog::Hub::new("s-owner-sub-1"),
        None,
        None,
    )
    .expect("the reviewer opens");
    assert_eq!(
        h.config().mode.name,
        Mode::ALLOW_ALL_HERE.name,
        "the reviewer opens at its owner's point, not the queue's"
    );
    assert!(
        h.config().unconfined,
        "and as its owner stands: allow-all here is nothing confining it"
    );
    assert_eq!(
        h.parent_mode(),
        Some(Mode::ALLOW_ALL_HERE),
        "held under the owner's live point, so the queue narrowing never reaches it"
    );
    assert_eq!(
        h.mode_source(),
        "inherited from `s-owner`",
        "the settings row says whose point it is"
    );
    let at = dir.0.display().to_string();
    let admit = |cmd: &str| {
        let args = serde_json::json!({ "command": cmd });
        h.runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&GateCall {
                name: "bash",
                access: Access::Exec,
                args: &args,
                turn_id: "t1",
                call_id: "c1",
                workspace: &at,
                target_exists: None,
                scripts: &[],
                preview: &[],
            })
    };
    assert_eq!(admit("clippy-driver --version"), GateDecision::Admit);
    assert_eq!(
        admit("python3 -c \"open('/tmp/mc.rs','w').write('x')\""),
        GateDecision::Admit,
        "what leaves the clone is admitted too: at the owner's point a reviewer has no clone limit"
    );
    // The operator's own call: backticks inside double quotes, which the scope resolver could
    // not resolve, and which then became a card.
    assert_eq!(
        admit("grep -a -c \"with 60 s to answer; `ESC` stops it\" /tmp/letibot/plugin.wasm"),
        GateDecision::Admit,
        "the call that reached the operator as a card is admitted at the owner's point"
    );
    drop(runner);
    drop(queue);
    drop(owner);
}

/// The rule apart from the machine, and the half that keeps today's behaviour: a point nobody
/// hands down, and an owner that is not open here (or open at another point).
#[test]
fn only_a_live_allow_all_owner_hands_its_point_to_a_reviewer() {
    let _env = letibot_testenv::EnvGuard::lock();
    for (at, hands) in [
        (Mode::ALLOW_ALL_HERE, true),
        // A VM's allow-all speaks for its guest; a confined host's must not hand down less
        // boundary than it has.
        (Mode::ALLOW_ALL, false),
        (Mode::AUTO_EDITS, false),
        (Mode::WRITES_ALLOWED, false),
        (Mode::ALWAYS_ASK, false),
        (Mode::READ_ONLY, false),
    ] {
        assert_eq!(
            crate::harness::children::hands_its_point_down(at),
            hands,
            "{at:?}"
        );
    }
    let dir = Scratch::new("seat-inherits-reviewer-away");
    let parts = Parts::load(&Config::for_this_box(&dir.0)).expect("the tokeniser loads");
    let runner = runner_of(&parts, &dir.0, Mode::WRITES_ALLOWED);
    assert_eq!(
        runner.inherited_point_of(None),
        None,
        "a child named by nobody has its parent's point"
    );
    assert_eq!(
        runner.inherited_point_of(Some("s-away")),
        None,
        "a row whose owner is not open here keeps the queue's point, as before"
    );
    // An owner that IS open, at a point that is not allow-all: unchanged too, which pins that
    // the fix widens nothing. (A reviewer kept at the queue's point is a confined seat, and that
    // seat does not open on a Mac: `which-seat-a-test-must-fixture-on-a-mac`.)
    let other = open_at(&parts, &dir.0, "s-other", Mode::WRITES_ALLOWED);
    assert_eq!(
        runner.inherited_point_of(Some("s-other")),
        None,
        "an owner at a point that is not allow-all hands nothing down"
    );
    drop(other);
}
