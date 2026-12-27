//! A subagent on Claude Code: `task model: "claude[/model]"` (or the session's `/models claude
//! --subagents`) starts the child on the engine, one `claude -p` of its own, and its answer comes
//! back as any child's. A seat that is tight, narrowed or placed elsewhere is refused at the call.
//! `claude` is the fixture's fake on PATH; the real Claude Code is never run.

use letibot_sessionlog::event::SessionEvent;
use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec, TaskStatus};
use letibot_tools::mode::Mode;

use super::*;
use crate::harness::children::HarnessTaskRunner;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/claude_engine/fixtures/fake-claude"
);

/// The fixture's box, with the fake as the first `claude` on PATH. The fake logs beside itself.
pub(super) fn a_box_with_claude(tag: &str) -> (OwnBox, std::path::PathBuf) {
    let mut own = OwnBox::new(tag, "");
    let bin = own.workspace().join("bin");
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    std::fs::copy(FAKE, bin.join("claude")).expect("the fake claude");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    own.env().set(
        "PATH",
        std::env::join_paths(dirs).expect("a PATH from the fixture's directories"),
    );
    (own, bin)
}

fn a_runner(
    own: &OwnBox,
    point: Mode,
    depth: u32,
) -> (HarnessTaskRunner, std::sync::Arc<letibot_sessionlog::Hub>) {
    let mut base = Config::for_this_box(own.workspace());
    base.mode = point;
    base.depth = depth;
    base.session_id = "s-parent".into();
    base.store = Some(own.workspace().join("sessions.db"));
    base.notes_home = Some(own.notes().to_path_buf());
    base.providers_file = Some(own.providers().to_path_buf());
    base.web_search = None;
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry
        .create_under("s-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    (runner, hub)
}

fn on(model: &str) -> TaskSpec {
    TaskSpec {
        placement: Placement::Host,
        // Unasked: the seat default would place a headless child in a VM, and Claude Code runs here.
        placement_asked: false,
        model: Some(model.into()),
        ..TaskSpec::default()
    }
}

fn settled(runner: &HarnessTaskRunner, handle: &str) -> TaskStatus {
    let slot = runner
        .slots
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(h, _)| h == handle)
        .map(|(_, s)| s.clone())
        .expect("a slot for the child");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(status) = slot.settled_status() {
            return status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the child did not settle: {:?}",
            slot.status()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn refused(runner: &HarnessTaskRunner, spec: &TaskSpec) -> String {
    let why = runner
        .start("look at the parser", spec)
        .expect_err("refused at the call");
    assert!(
        runner
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "a refused spawn leaves no slot: {why}"
    );
    why
}

#[test]
fn a_roots_claude_child_runs_on_its_own_claude_and_answers_the_parent() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let (own, bin) = a_box_with_claude("claude-child");
    let (runner, hub) = a_runner(&own, Mode::ALLOW_ALL_HERE, 0);
    let handle = runner
        .start("CHILD-BRIEF: look at the parser", &on("claude/opus"))
        .expect("a root at allow-all may start a Claude Code child");
    match settled(&runner, &handle) {
        TaskStatus::Done { answer, .. } => {
            assert!(answer.contains("FAKE-CLAUDE-ANSWER"), "{answer}")
        }
        other => panic!("expected the engine's answer, got {other:?}"),
    }
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude was started");
    assert_eq!(argv.lines().count(), 1, "one claude -p per child: {argv}");
    for want in [
        "-p",
        "--permission-mode auto",
        "--model opus",
        "--disallowedTools",
        "--settings",
    ] {
        assert!(argv.contains(want), "`{want}` in {argv}");
    }
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("the brief was written");
    assert!(stdin.contains("CHILD-BRIEF"), "{stdin}");

    let store =
        letibot_tokencore::Store::open(&own.workspace().join("sessions.db")).expect("the store");
    let row = store
        .session(&handle)
        .expect("the store reads")
        .expect("the child's own row");
    assert_eq!(row.parent_session_id.as_deref(), Some("s-parent"));
    assert_eq!(
        store
            .provider_choice(&handle)
            .expect("the store reads")
            .as_deref(),
        Some("claude/opus"),
        "a restart brings the child back on Claude Code"
    );
    let models: Vec<String> = hub
        .retained()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::Subagent {
                subagent_id, model, ..
            } if subagent_id == handle => Some(model),
            _ => None,
        })
        .collect();
    assert!(
        models.iter().all(|m| m == "claude/opus") && !models.is_empty(),
        "{models:?}"
    );
}

#[test]
fn the_sessions_subagent_choice_seats_a_child_on_claude() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let (own, bin) = a_box_with_claude("claude-subagents");
    let (runner, _hub) = a_runner(&own, Mode::ALLOW_ALL_HERE, 0);
    *runner
        .subagent_choice
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some("claude".into());
    let spec = TaskSpec {
        placement: Placement::Host,
        ..TaskSpec::default()
    };
    let handle = runner
        .start("look at the parser", &spec)
        .expect("the session's choice is the child's model");
    assert!(
        matches!(settled(&runner, &handle), TaskStatus::Done { .. }),
        "the child answered"
    );
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude was started");
    assert!(
        !argv.contains("--model"),
        "bare `claude` is its default: {argv}"
    );
}

#[test]
fn a_tight_narrowed_or_placed_seat_gets_no_claude_child() {
    let (own, bin) = a_box_with_claude("claude-refused");
    // A child's own child: the tight seat this would let out.
    let (runner, _) = a_runner(&own, Mode::ALLOW_ALL_HERE, 1);
    let why = refused(&runner, &on("claude"));
    assert!(why.contains("tight seat"), "{why}");

    let (runner, _) = a_runner(&own, Mode::ALLOW_ALL_HERE, 0);
    let narrowed = TaskSpec {
        downgrade: letibot_tools::schema::Downgrade::parse("no-write").expect("a downgrade"),
        ..on("claude")
    };
    let why = refused(&runner, &narrowed);
    assert!(why.contains("narrowed"), "{why}");
    let in_a_vm = TaskSpec {
        placement: Placement::Firecode,
        placement_asked: true,
        ..on("claude")
    };
    let why = refused(&runner, &in_a_vm);
    assert!(why.contains("VM"), "{why}");

    // A parent where a person answers: Claude Code's auto mode would answer for them.
    let (runner, _) = a_runner(&own, Mode::WRITES_ALLOWED, 0);
    let why = refused(&runner, &on("claude/sonnet"));
    assert!(why.contains("writes allowed"), "{why}");
    assert!(
        !bin.join("argv").exists(),
        "no refused spawn started claude"
    );
}

#[test]
fn models_claude_for_subagents_keeps_the_engine_word() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("claude-subagents-line-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.session_id = "s-claude-subagents".into();
    cfg.store = Some(dir.join("sessions.db"));
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let hub = registry.new_hub(cfg.session_id.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let said = h.apply_models_line("claude", Some("opus"), None, true, None, Vec::new());
    assert!(said.ok, "{:?}", said.lines);
    assert_eq!(
        h.subagent_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref(),
        Some("claude/opus"),
        "not the metered `anthropic` door the resolver reads `claude` as"
    );
    assert_eq!(
        h.config().engine,
        crate::claude_engine::Engine::Letibot,
        "the scope is the subagents': this session's own turns stay"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `task_model` and a typed `/models claude` at a child both land in the child's own
/// `run_on_claude`, which reads the seat it has: a grandchild stays where it is.
#[test]
fn a_grandchild_is_not_moved_onto_claude_code() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("claude-grandchild-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.session_id = "s-claude-grandchild".into();
    cfg.store = Some(dir.join("sessions.db"));
    cfg.web_search = None;
    cfg.depth = 2;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let hub = registry.new_hub(cfg.session_id.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let said = h.apply_a_models_line("models claude");
    assert!(!said.ok, "{:?}", said.lines);
    assert!(
        said.lines.iter().any(|l| l.contains("tight seat")),
        "{:?}",
        said.lines
    );
    assert_eq!(h.config().engine, crate::claude_engine::Engine::Letibot);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Claude Code child's permission is any child's: a card at the root of its tree, named by the
/// child, and the answer given there reaches the child's Claude Code.
#[test]
fn a_claude_childs_permission_is_a_card_at_its_trees_root() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let (own, bin) = a_box_with_claude("claude-child-ask");
    let (runner, hub) = a_runner(&own, Mode::ALLOW_ALL_HERE, 0);
    let caps = letibot_sessionlog::protocol::Caps {
        can_decide: true,
        ..Default::default()
    };
    let head = hub.attach("tui", "operator", caps, 0).head_id;
    let handle = runner
        .start("FAKE-ASK+HOLD", &on("claude"))
        .expect("the child starts");
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || {
            !hub.snapshot().open_decisions.is_empty()
        }),
        "the root shows the child's card"
    );
    let card = hub.snapshot().open_decisions[0].clone();
    let who = card.subagent.expect("the card says whose ask it is");
    assert_eq!(who.handle, handle);
    assert_eq!(who.root, "s-parent");
    assert!(!who.task.is_empty(), "titled as the child is");
    hub.submit(
        &head,
        "c1",
        0,
        letibot_sessionlog::hub::CommandKind::Answer {
            req_id: card.req_id,
            reply: letibot_sessionlog::hub::Reply::Permission {
                option_id: "allow_once".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    assert!(matches!(settled(&runner, &handle), TaskStatus::Done { .. }));
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("the answer was written");
    assert!(
        stdin.contains(r#""response":{"behavior":"allow""#),
        "{stdin}"
    );
    assert!(hub.snapshot().open_decisions.is_empty());
}
