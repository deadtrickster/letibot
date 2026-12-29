//! The model word a spawn names is resolved BEFORE the child exists.
//!
//! Three spawns were spent on the Mac finding this out: `darwin` read as a machine and placed the
//! child on lab2x1, `local` was tried on a daemon with no local vocabulary, and then
//! `darwin/darwin` spawned and died with `404 Unknown model id`. A word no door answers, a word TWO
//! doors answer, a model its door does not serve and a `local` this session cannot seat are all
//! answerable at the call - which is where they are answered now.

use crate::harness::children::HarnessTaskRunner;
use letibot_sessionlog::event::SessionEvent;
use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec};

use super::*;

/// One test at a time: `XDG_CONFIG_HOME` is process-wide, and a spawn reads the daemon-wide door
/// marks, so this file waits on the one lock every file that touches those tables takes.
fn alone() -> crate::harness::door_limits::MarksGuard {
    crate::harness::door_limits::marks_are_mine()
}

/// A box whose own `providers.toml` is the operator's fleet: two servers of one machine, both
/// answering the alias `darwin`. Both ports are ones nothing listens on - no round is taken here.
fn a_box_of_two_darwins(tag: &str) -> (letibot_testenv::EnvGuard, std::path::PathBuf) {
    let mut env = letibot_testenv::EnvGuard::lock();
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config").join("letibot");
    std::fs::create_dir_all(&config).expect("the scratch config directory");
    std::fs::write(
        config.join("providers.toml"),
        "# Written by spawn_model_words.rs. Nothing here is the operator's file.\n\
         [provider.darwin-local]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\nmodel = \"Darwin-R3\"\n\
         hosting = \"self\"\naliases = [\"darwin\"]\n\n\
         [provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\nmodel = \"darwin-180b\"\n\
         hosting = \"self\"\naliases = [\"darwin\"]\n",
    )
    .expect("the fixture's providers");
    env.set("XDG_CONFIG_HOME", dir.join("config"));
    (env, dir)
}

/// A runner over the byte vocabulary whose parent has a hub in the registry, so a refusal and a
/// spawn are told apart by what the parent's pane holds.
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
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    (runner, hub)
}

fn asking_for(model: &str) -> TaskSpec {
    TaskSpec {
        placement: Placement::Host,
        placement_asked: true,
        model: Some(model.into()),
        ..TaskSpec::default()
    }
}

/// The model the parent's pane draws for a child: the first row published for it is the spawn's own.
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

/// A word TWO doors answer is refused with both, before a handle is minted: this is the spawn that
/// went to `darwin-local` because it came first in the file.
#[test]
fn a_word_two_doors_answer_is_refused_with_both_named() {
    let _alone = alone();
    let (_env, dir) = a_box_of_two_darwins("spawn-ambiguous");
    let (runner, hub) = a_runner(&dir);
    let why = runner
        .start("review the branch", &asking_for("darwin"))
        .expect_err("two doors answer `darwin`");
    assert!(why.contains("darwin-local"), "{why}");
    assert!(why.contains("darwin-lab2x1"), "{why}");
    assert!(
        why.contains("Nothing was spawned"),
        "the refusal says nothing started: {why}"
    );
    assert!(
        runner.slots.lock().expect("task slots").is_empty(),
        "a refused spawn leaves no handle and no slot"
    );
    assert!(hub.retained().is_empty(), "and no row on the parent's pane");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model half is checked against the door's own entry: `darwin/darwin` never reaches a server,
/// and the refusal names the model the door serves.
#[test]
fn a_model_its_door_does_not_serve_is_refused_with_the_one_it_does() {
    let _alone = alone();
    let (_env, dir) = a_box_of_two_darwins("spawn-model");
    let (runner, _hub) = a_runner(&dir);
    let why = runner
        .start("review the branch", &asking_for("darwin-lab2x1/darwin"))
        .expect_err("`darwin` is not the model that entry names");
    assert!(why.contains("darwin-lab2x1/darwin"), "{why}");
    assert!(why.contains("darwin-180b"), "the model it serves: {why}");
    assert!(why.contains("Nothing was spawned"), "{why}");
    assert!(runner.slots.lock().expect("task slots").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `local` on a session whose engine tokenizes with the BYTE vocabulary: no local model can be
/// seated, and the refusal is the one `/models local` gives, plus the doors that CAN be used.
#[test]
fn local_is_refused_when_this_daemon_has_no_model_vocabulary() {
    let _alone = alone();
    let (_env, dir) = a_box_of_two_darwins("spawn-local");
    let (runner, hub) = a_runner(&dir);
    assert!(
        runner.vocab.is_bytes(),
        "the fixture is a byte-vocabulary session, which is the point"
    );
    let why = runner
        .start("review the branch", &asking_for("local"))
        .expect_err("no local model is seated here");
    assert!(why.contains("no model vocabulary"), "{why}");
    assert!(
        why.contains("darwin-lab2x1/darwin-180b"),
        "and the doors that can be used are named: {why}"
    );
    assert!(runner.slots.lock().expect("task slots").is_empty());
    assert!(hub.retained().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A word that names no door but IS the start of exactly one resolves to it, and the spawn's answer
/// says which door that is - a hidden pick is what the operator's report was about.
#[test]
fn a_unique_prefix_of_one_door_resolves_to_it_and_the_answer_says_so() {
    let _alone = alone();
    let (_env, dir) = a_box_of_two_darwins("spawn-prefix");
    let (runner, hub) = a_runner(&dir);
    let handle = runner
        .start("review the branch", &asking_for("darwin-lab"))
        .expect("one door starts with `darwin-lab`");
    let said = runner
        .moved_at_spawn(&handle)
        .expect("the answer says which door the word named");
    assert!(said.contains("darwin-lab2x1/darwin-180b"), "{said}");
    let models = the_models_the_parent_was_told(&hub, &handle);
    assert!(
        models.iter().any(|m| m == "darwin-lab2x1/darwin-180b"),
        "and the child is really on it: {models:?}"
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
    let _ = std::fs::remove_dir_all(&dir);
}
