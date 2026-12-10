//! R509: a door the daemon has been told cannot pay is MARKED, and both paths that could spend a
//! request on it ask before they do. This file is the spawn's half - the turn's is
//! `crates/harnessd/tests/billing_refusal.rs`, where a stub provider answers the refusal.
//!
//! The fixture is two doors of one vendor on two hosts, because `Preset::account` is the host and
//! the key variable: a test that puts two wallets on one host could not tell the door rule from the
//! account rule, and the operator's case is exactly two wallets - `glm` pay-as-you-go and
//! `glm-coding`, the coding plan.

use crate::harness::children::HarnessTaskRunner;
use crate::harness::door_limits::{self, Kept};
use letibot_sessionlog::event::SessionEvent;
use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec};

use super::*;

/// One test at a time: the marks are daemon-wide (process-wide), and `XDG_CONFIG_HOME` is too.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // Nothing another run left behind: a mark is for the daemon's life, and this process runs
    // several daemons' worth of them.
    door_limits::forget_daemon_wide_limits();
    guard
}

/// The refusal the operator met, in the shape the provider crate renders it.
fn said_1113() -> Kept {
    Kept {
        status: 429,
        body: "余额不足或无可用资源包,请充值 (1113)".into(),
        at_ms: letibot_sessionlog::event::now_ms(),
    }
}

/// A box whose own `providers.toml` has the vendor's two wallets on two hosts. Both doors are
/// pointed at ports nothing listens on: no round is taken in this file, which is about where a
/// spawn is sent rather than about what answers there.
fn a_box_with_two_glm_doors(tag: &str) -> (letibot_testenv::EnvGuard, std::path::PathBuf) {
    let mut env = letibot_testenv::EnvGuard::lock();
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config").join("letibot");
    std::fs::create_dir_all(&config).expect("the scratch config directory");
    std::fs::write(
        config.join("providers.toml"),
        "# Written by billing_door.rs. Nothing here is the operator's file.\n\
         [glm]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nwindow = 131072\n\n\
         [glm-coding]\nkey = \"k\"\nurl = \"http://127.0.0.1:10/v1/chat/completions\"\nwindow = 131072\n",
    )
    .expect("the fixture's providers");
    env.set("XDG_CONFIG_HOME", dir.join("config"));
    (env, dir)
}

/// A runner over the byte vocabulary whose parent has a hub in the registry, so a spawn publishes
/// its row where this file can read it. No child opens a session here for long: the doors answer
/// nothing, and the row this file reads is written before the child's first turn.
fn a_runner(
    workspace: &std::path::Path,
) -> (HarnessTaskRunner, std::sync::Arc<letibot_sessionlog::Hub>) {
    let mut base = Config::for_this_box(workspace);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry
        .create_under("s-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    // The daemon's server window as a session that measured it knows it: a child inheriting `local`
    // is refused before its turn for having no window to plan against.
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    (runner, hub)
}

/// A plain `task` asking for `model`, on this box in so many words.
fn asking_for(model: &str) -> TaskSpec {
    TaskSpec {
        placement: Placement::Host,
        placement_asked: true,
        model: Some(model.into()),
        ..TaskSpec::default()
    }
}

/// The model the parent's pane draws for a child: the FIRST row published for it is the spawn's own.
/// Waited for, because the row is published by the child's THREAD - `start` has returned before the
/// child has said anything, and a test that read the pane at once would read an empty one.
fn the_models_the_parent_was_told(hub: &letibot_sessionlog::Hub, handle: &str) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let rows: Vec<String> = hub
            .retained()
            .into_iter()
            .filter_map(|e| match e.event {
                SessionEvent::Subagent {
                    subagent_id, model, ..
                } if subagent_id == handle => Some(model),
                _ => None,
            })
            .collect();
        if !rows.is_empty() || std::time::Instant::now() >= deadline {
            return rows;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The whole of the spawn's rule: a bare FAMILY word ("glm", which is the word the operator used)
/// lands on a door of that vendor that can pay, and the spawn's answer says where it really went -
/// the child is not started onto the wallet that already refused.
#[test]
fn a_bare_family_word_lands_on_a_door_that_can_pay_and_the_answer_says_so() {
    let _alone = alone();
    let (_env, dir) = a_box_with_two_glm_doors("billing-door-family");
    door_limits::note_out_of_balance("glm", said_1113());
    let (runner, hub) = a_runner(&dir);

    let handle = runner
        .start("count the files", &asking_for("glm"))
        .expect("the spawn is admitted: the vendor has a door that can pay");
    let said = runner
        .moved_at_spawn(&handle)
        .expect("the spawn's answer carries where the child went");
    assert!(
        said.contains("glm-coding"),
        "the answer must name the door the child is really on: {said}"
    );
    assert!(
        said.contains("balance exhausted / no resource package - top up"),
        "and what the vendor said, in English: {said}"
    );
    assert!(
        said.contains("1113"),
        "with the code that is the whole diagnosis: {said}"
    );
    // The row the pane draws, and the session row: the child's model is the sibling's, not the door
    // the caller named.
    let models = the_models_the_parent_was_told(&hub, &handle);
    assert!(
        models.iter().any(|m| m.starts_with("glm-coding/")),
        "the child's own row says which model answers it: {models:?}"
    );
    assert!(
        !models.iter().any(|m| m.starts_with("glm/")),
        "and never the door it was moved off: {models:?}"
    );
    if let Some(slot) = runner
        .slots
        .lock()
        .expect("task slots")
        .iter()
        .find(|(h, _)| h == &handle)
        .map(|(_, s)| s.clone())
    {
        slot.wait_until_exited(std::time::Duration::from_secs(20));
    }
    door_limits::forget_daemon_wide_limits();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A model the caller NAMED is only moved to a door that serves THAT model: `glm/glm-5.4` answers
/// `glm-coding/glm-5.4`, because a different model is a different question.
#[test]
fn a_named_model_moves_to_the_same_model_on_a_door_that_can_pay() {
    let _alone = alone();
    let (_env, dir) = a_box_with_two_glm_doors("billing-door-same-model");
    door_limits::note_out_of_balance("glm", said_1113());
    let (runner, hub) = a_runner(&dir);

    let handle = runner
        .start("count the files", &asking_for("glm/glm-5.4"))
        .expect("the spawn is admitted on the sibling door");
    let models = the_models_the_parent_was_told(&hub, &handle);
    assert!(
        models.iter().any(|m| m == "glm-coding/glm-5.4"),
        "the same model, on the door that can pay: {models:?}"
    );
    if let Some(slot) = runner
        .slots
        .lock()
        .expect("task slots")
        .iter()
        .find(|(h, _)| h == &handle)
        .map(|(_, s)| s.clone())
    {
        slot.wait_until_exited(std::time::Duration::from_secs(20));
    }
    door_limits::forget_daemon_wide_limits();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other half of the rule: when every door of the vendor that can serve the model is out, the
/// spawn is REFUSED - before a child exists - and the sentence is the vendor's own, translated.
/// That is the defect the row was filed for: four children started and died instead.
///
/// EVERY door of the family is marked, and the two the fixture's providers file does not declare are
/// marked in their own right rather than left to the key lookup: a door nobody declared can still
/// answer a name when the box has a key for it (`keys::resolve`'s opencode fallback is R495's own
/// finding), and a test whose refusal depends on what the box holds is a test of the box.
#[test]
fn a_spawn_with_no_door_left_is_refused_before_a_child_exists() {
    let _alone = alone();
    let (mut env, dir) = a_box_with_two_glm_doors("billing-door-refused");
    for door in ["glm", "glm-coding", "glm-coding-cn", "glm-anthropic"] {
        door_limits::note_out_of_balance(door, said_1113());
    }
    // And no key from anywhere else: a door this file did not declare must not be able to pay by
    // reading the machine's own environment.
    for key in ["GLM_API_KEY", "ZHIPU_API_KEY", "ZAI_API_KEY"] {
        env.remove(key);
    }
    let (runner, hub) = a_runner(&dir);

    let why = runner
        .start("count the files", &asking_for("glm/glm-5.4"))
        .expect_err("every door of that vendor that could serve it cannot pay");
    assert!(
        why.contains("balance exhausted / no resource package - top up"),
        "the refusal says what the vendor said, in English: {why}"
    );
    assert!(
        why.contains("nothing was spawned"),
        "and that no child was started to die: {why}"
    );
    assert!(
        runner.slots.lock().expect("task slots").is_empty(),
        "a refused spawn leaves no handle, no slot and no row"
    );
    assert!(
        hub.retained().is_empty(),
        "and nothing on the parent's pane"
    );
    door_limits::forget_daemon_wide_limits();
    let _ = std::fs::remove_dir_all(&dir);
}
