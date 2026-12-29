//! The file's `subagent_model` answers at the SPAWN, not once at the daemon's start.
//!
//! Measured on arangodb1: the operator moved `subagent_model` from `deepseek` to
//! `darwin/darwin-180b` in `~/.config/letibot/leticode.toml`, and two running daemons kept
//! spawning children on `deepseek`. The spawn read `base.leticode`, which `cli.rs` merges from the
//! files once at start; the reference says only `[gc]`, `[docker]`, `[firecode]` and `[memory]`
//! need a restart.

use crate::harness::children::HarnessTaskRunner;
use letibot_sessionlog::event::SessionEvent;
use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec};

use super::*;

/// One test at a time: `XDG_CONFIG_HOME` is process-wide, and a spawn reads the daemon-wide door
/// marks, so this file waits on the one lock every file that touches those tables takes.
fn alone() -> crate::harness::door_limits::MarksGuard {
    crate::harness::door_limits::marks_are_mine()
}

/// Two canned doors, on ports nothing listens on: no round is taken here, only the door a spawn
/// that names no model resolves to and publishes on its parent's wall.
const PROVIDERS: &str = "\
# Written by subagent_model_live.rs. Nothing here is the operator's file.
[provider.alpha]
protocol = \"chat-completions\"
url = \"http://127.0.0.1:9/v1/chat/completions\"
key = \"k\"
model = \"alpha-1\"
hosting = \"self\"

[provider.beta]
protocol = \"chat-completions\"
url = \"http://127.0.0.1:10/v1/chat/completions\"
key = \"k\"
model = \"beta-1\"
hosting = \"self\"
";

/// A box whose user `leticode.toml` says `subagent_model = <word>`. The file comes back so the test
/// can rewrite it the way the operator does: while the daemon is running.
fn a_box_naming(
    tag: &str,
    word: &str,
) -> (
    letibot_testenv::EnvGuard,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let mut env = letibot_testenv::EnvGuard::lock();
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config").join("letibot");
    std::fs::create_dir_all(&config).expect("the scratch config directory");
    std::fs::write(config.join("providers.toml"), PROVIDERS).expect("the fixture's providers");
    let user_file = config.join("leticode.toml");
    std::fs::write(&user_file, format!("subagent_model = \"{word}\"\n")).expect("the user file");
    env.set("XDG_CONFIG_HOME", dir.join("config"));
    (env, dir, user_file)
}

/// Every model a child's row has been published with on its parent's wall, empty ones aside. The
/// spawn's own row is `opening` and carries the model the spawn RESOLVED, which is what a head
/// draws and what the child's first request goes to.
fn the_models_a_child_was_published_on(hub: &letibot_sessionlog::Hub, handle: &str) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let rows: Vec<String> = hub
            .retained()
            .into_iter()
            .filter_map(|e| match e.event {
                SessionEvent::Subagent {
                    subagent_id, model, ..
                } if subagent_id == handle && !model.is_empty() => Some(model),
                _ => None,
            })
            .collect();
        if !rows.is_empty() || std::time::Instant::now() >= deadline {
            return rows;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The edit lands, the next child is on it. A child that names no `model:` and whose session made
/// no `/models --subagents` choice takes its door from the file, and the file is the one on disk at
/// the spawn rather than the one that was on disk when the daemon started.
#[test]
fn a_child_lands_on_the_subagent_model_the_file_says_now() {
    let _alone = alone();
    let (_env, dir, user_file) = a_box_naming("subagent-model-live", "alpha");
    // The daemon's own start read of the two levels — the user file, and no project file at or
    // above this workspace — and no read after it: a daemon running since the file said `alpha`.
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent-of-a-live-file".into();
    // Both halves of what `run` hands every session: the merged reading, and the user level on its
    // own - which is where the path a spawn re-reads lives.
    let user = crate::leticode_config::load_user().expect("the one key parses");
    base.leticode_user = user.clone();
    base.leticode = user.overridden_by(&crate::leticode_config::LeticodeConfig::default());
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry
        .create_under(
            "s-parent-of-a-live-file",
            "the parent",
            Default::default(),
            None,
        )
        .expect("the parent's hub");
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));

    // What the operator did on arangodb1, with this daemon running.
    std::fs::write(&user_file, "subagent_model = \"beta\"\n").expect("the edit");

    let spec = TaskSpec {
        placement: Placement::Host,
        placement_asked: true,
        ..TaskSpec::default()
    };
    let handle = runner
        .start("read the file", &spec)
        .expect("a spawn that names no model is not refused");
    let models = the_models_a_child_was_published_on(&hub, &handle);
    assert!(
        models.iter().all(|m| m == "beta/beta-1"),
        "the child is on the door the file names NOW, not the one it named at the daemon's \
         start: {models:?}"
    );
    // The child's round goes to a port nothing listens on, so it ends; its thread must be done
    // before the dir it was opened in goes.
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

/// The daemon's own re-read of the user file - what a spawn, settings row and `/models`
/// ask - keeps the last good provider override and seat default when the file gains an unknown
/// nested key, and warns once for that distinct error rather than losing the whole level.
#[test]
fn a_broken_user_file_keeps_the_last_good_provider_override_and_seat_default() {
    let _alone = alone();
    let mut env = letibot_testenv::EnvGuard::lock();
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("config-last-good-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config").join("letibot");
    std::fs::create_dir_all(&config).expect("the scratch config directory");
    std::fs::write(config.join("providers.toml"), PROVIDERS).expect("the fixture's providers");
    let user_file = config.join("leticode.toml");
    std::fs::write(
        &user_file,
        "subagent_model = \"alpha\"\n\
         [seat]\ndefault = \"host\"\n\
         [provider.alpha]\nanswer_seconds = 90\n",
    )
    .expect("the user file");
    env.set("XDG_CONFIG_HOME", dir.join("config"));
    env.set("LETIBOT_CONFIG_GOOD_DIR", dir.join("good"));

    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent-of-a-broken-file".into();
    let user = crate::leticode_config::load_user().expect("the clean file parses");
    base.leticode_user = user.clone();
    base.leticode = user.overridden_by(&crate::leticode_config::LeticodeConfig::default());

    let first = crate::harness::children::leticode_now(&base).expect("clean read");
    assert_eq!(
        first.config.seat.default,
        Some(crate::leticode_config::SeatDefault::Host)
    );
    assert_eq!(
        first
            .config
            .provider
            .overrides
            .get("alpha")
            .and_then(|k| k.deadlines.answer_seconds),
        Some(90)
    );

    // The file gains an unknown nested key while the daemon runs.
    std::fs::write(
        &user_file,
        "subagent_model = \"alpha\"\n\
         [seat]\ndefault = \"host\"\nnot_a_key = true\n\
         [provider.alpha]\nanswer_seconds = 90\n",
    )
    .expect("the bad edit");
    let bad = crate::harness::children::leticode_now(&base).expect("the last good copy is kept");
    assert_eq!(
        bad.config.seat.default,
        Some(crate::leticode_config::SeatDefault::Host),
        "the seat default survives the bad edit"
    );
    assert_eq!(
        bad.config
            .provider
            .overrides
            .get("alpha")
            .and_then(|k| k.deadlines.answer_seconds),
        Some(90),
        "the provider override survives the bad edit"
    );
    assert_eq!(bad.warnings.len(), 1, "one warning: {:?}", bad.warnings);
    assert!(
        bad.warnings[0].contains("not_a_key"),
        "the key is named: {}",
        bad.warnings[0]
    );
    assert!(
        bad.warnings[0].contains("kept the settings from"),
        "{}",
        bad.warnings[0]
    );

    // A second re-read of the same broken file is the same fact: no second warning.
    let again = crate::harness::children::leticode_now(&base).expect("still last good");
    assert!(
        again.warnings.is_empty(),
        "warned once for the error: {:?}",
        again.warnings
    );
    assert_eq!(
        again.config.seat.default,
        Some(crate::leticode_config::SeatDefault::Host)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
