//! R481: the `harness` view's `[session model]` line headlines the door the session's turns go
//! to NOW - the live provider after a `/models` switch - with the configured precedence as a
//! secondary line, and the session's children are listed with the model each runs on.

use super::*;
use letibot_tools::builtins::harness_view::HarnessFacts;

/// The facts object the `harness` view holds, composed the way `open` composes it: the hub the
/// children are read from, the static slot filled with the config's own render, and the live door.
fn facts_for(h: &Harness) -> crate::facts::DaemonFacts {
    let slot: crate::facts::DisclosureSlot = Default::default();
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = h
        .cfg
        .disclosures(&h.wiring)
        .into_iter()
        .map(|d| (d.subject, d.state, d.detail))
        .collect();
    crate::facts::DaemonFacts::new(h.hub.clone(), slot, h.model_door.clone())
}

/// A session opened on this box's own config, with a providers file that resolves without the
/// network - the fixture `model_switch_cancel` uses, so a switch needs nothing but a name.
fn opened(session: &str, dir_name: &str) -> (Harness, std::path::PathBuf) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("{dir_name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = session.into();
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(file);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let h = Harness::open(&parts, cfg, Hub::new(session)).expect("the session opens");
    (h, dir)
}

fn on(name: &str, model: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: None,
        thinking: false,
    }
}

#[test]
fn the_session_model_line_headlines_the_switched_model_not_the_configured_one() {
    let (mut h, dir) = opened("s-status-model", "status-model");
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the switch");

    let disclosures = facts_for(&h).disclosures();
    let (_, _, detail) = disclosures
        .iter()
        .find(|(s, _, _)| s == "session model")
        .expect("the session model is disclosed");
    let mut lines = detail.lines();
    let headline = lines.next().unwrap_or_default();
    assert!(
        headline.contains("deepseek/deepseek-flash"),
        "the headline names the door the turns go to now: {headline}"
    );
    assert!(
        !headline.contains("The order is"),
        "the configured precedence is not the headline any more: {headline}"
    );
    let configured = lines.find(|l| l.starts_with("configured: "));
    assert!(
        configured.is_some(),
        "the configured precedence follows as a secondary line: {detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_status_lists_a_running_subagent_with_the_model_it_runs_on() {
    let (h, dir) = opened("s-status-kids", "status-kids");
    // A child, opening: the event the spawn itself publishes on the parent's hub.
    h.hub
        .publish(letibot_sessionlog::event::SessionEvent::Subagent {
            subagent_id: "s-child".into(),
            state: "running".into(),
            prompt: "look at the port".into(),
            role: "coder".into(),
            task: String::new(),
            model: "glm-coding/glm-5.4".into(),
            answer: None,
            slug: "port".into(),
        });
    let disclosures = facts_for(&h).disclosures();
    let (_, state, detail) = disclosures
        .iter()
        .find(|(s, _, _)| s == "subagents")
        .expect("the children are listed");
    assert!(state.contains('1'), "one child is counted: {state}");
    assert!(
        detail.contains("port (s-child) — glm-coding/glm-5.4"),
        "the child is listed with the model it runs on: {detail}"
    );
    // A model-only update - `note_the_live_model`'s shape, which says the model and nothing
    // else - keeps the child in the list carrying the NEW model rather than reading as finished.
    h.hub
        .publish(letibot_sessionlog::event::SessionEvent::Subagent {
            subagent_id: "s-child".into(),
            state: String::new(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: "deepseek/deepseek-flash".into(),
            answer: None,
            slug: String::new(),
        });
    let disclosures = facts_for(&h).disclosures();
    let detail = disclosures
        .iter()
        .find(|(s, _, _)| s == "subagents")
        .map(|(_, _, d)| d.clone())
        .expect("the child is still listed");
    assert!(
        detail.contains("deepseek/deepseek-flash") && !detail.contains("glm-coding/glm-5.4"),
        "the model-only update carries the new model: {detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
