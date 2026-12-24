//! `task`'s description lists the models `providers.toml` configures. Those names are the
//! operator's data, not prose we wrote, so the clause-6 lint must not refuse them: a version or a
//! year in a configured model name once made every daemon on the box exit at start.

use super::*;

/// Two doors whose configured model names carry what the clause-6 lint looks for: a `v1.2`
/// version and a 20xx year. The session opens and `task`'s description names both.
#[test]
fn a_versioned_or_dated_model_name_in_providers_toml_does_not_stop_the_session_opening() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("task-config-models-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "# Written by task_config_models.rs. Nothing here is the operator's file.\n\
         [provider.vex]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"x-v4.1-flash\"\nhosting = \"self\"\n\n\
         [provider.vyear]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\n\
         model = \"m-2026\"\nhosting = \"self\"\n",
    )
    .expect("the fixture's providers");
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = "s-task-config-models".into();
    // A seat that seats `task` and runs no command: a confined seat needs a cgroup and bwrap, and
    // what is under test is the description, not a boundary.
    cfg.seat = crate::config::Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(file);
    cfg.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry.new_hub(cfg.session_id.clone());
    registry
        .adopt(
            hub.clone(),
            cfg.session_id.clone(),
            crate::Sessions::wiring(&cfg),
            None,
        )
        .expect("the session is registered");
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("a configured model name must not stop the session opening");
    let description = h
        .runtime
        .registry
        .get("task")
        .expect("`task` is seated")
        .schema()
        .description;
    assert!(
        description.contains("vex/x-v4.1-flash"),
        "the versioned model is listed: {description}"
    );
    assert!(
        description.contains("vyear/m-2026"),
        "the dated model is listed: {description}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
