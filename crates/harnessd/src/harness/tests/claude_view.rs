//! The Claude engine's half of the header: the window is the engine's own report, and a resumed
//! session's cost is the delta from the first cumulative total this daemon saw.

use super::*;

fn scratch(tag: &str) -> (std::path::PathBuf, Config) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("claude-view-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = format!("s-claude-view-{tag}");
    at_always_ask(&mut cfg);
    cfg.web_search = None;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.engine = crate::claude_engine::Engine::Claude;
    cfg.context_window = Some(524_288);
    (dir, cfg)
}

fn open(
    cfg: &Config,
) -> (
    Harness,
    std::sync::Arc<letibot_sessionlog::registry::Registry>,
) {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", crate::Sessions::wiring(cfg))
        .expect("a fresh registry has no session by that name");
    let hub = registry.new_hub(cfg.session_id.clone());
    let h = Harness::open_with_registry(&parts, cfg.clone(), hub, None, None, registry.clone())
        .expect("the session opens");
    (h, registry)
}

fn setting(
    registry: &std::sync::Arc<letibot_sessionlog::registry::Registry>,
    id: &str,
    key: &str,
) -> Option<String> {
    registry
        .settings(id)
        .into_iter()
        .find(|r| r.key == key)
        .map(|r| r.value)
}

#[test]
fn a_claude_session_publishes_the_engines_window_and_not_letibots() {
    use letibot_sessionlog::protocol::{
        CONTEXT_ESTIMATED_KEY, CONTEXT_MARK_KEY, CONTEXT_WINDOW_KEY,
    };
    let (dir, cfg) = scratch("window");
    let (mut h, registry) = open(&cfg);
    assert_eq!(
        setting(&registry, &cfg.session_id, CONTEXT_WINDOW_KEY),
        None,
        "before the engine reports, the header gets no window row and never letibot's 524288"
    );
    assert_eq!(
        setting(&registry, &cfg.session_id, CONTEXT_ESTIMATED_KEY).as_deref(),
        Some("no"),
        "Claude Code's counts are its own provider tokens, not a ledger estimate"
    );

    h.claude_window_reported(1_000_000);
    assert_eq!(
        setting(&registry, &cfg.session_id, CONTEXT_WINDOW_KEY).as_deref(),
        Some("1000000")
    );
    assert_eq!(
        setting(&registry, &cfg.session_id, CONTEXT_MARK_KEY).as_deref(),
        Some("937500"),
        "the mark is the window less one round's headroom"
    );
    let store = letibot_tokencore::Store::open(&cfg.store.clone().unwrap()).expect("the store");
    assert_eq!(
        store
            .session(&cfg.session_id)
            .unwrap()
            .unwrap()
            .context_window,
        Some(1_000_000),
        "the head API reads the window the engine reported"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_resumed_claude_session_shows_spend_since_its_first_total_and_keeps_the_lifetime() {
    let (dir, cfg) = scratch("resumed");
    let (mut h, _registry) = open(&cfg);
    crate::harness::claude_turn::seed_spend(&cfg.session_id, true);
    let finish = |usd: f64| crate::claude_engine::Finish {
        subtype: "success".into(),
        cost_usd: Some(usd),
        input_tokens: 10,
        ..Default::default()
    };
    let first = h.claude_finish_metrics("t1", &finish(12.34), false, Instant::now());
    assert_eq!(
        first.cost.micros_usd,
        Some(0),
        "the first cumulative total on a resumed transcript is the baseline"
    );
    assert_eq!(first.lifetime_cost_micros_usd, Some(12_340_000));

    let second = h.claude_finish_metrics("t2", &finish(12.50), false, Instant::now());
    assert_eq!(
        second.cost.micros_usd,
        Some(160_000),
        "only what this daemon spent since the baseline"
    );
    assert_eq!(second.lifetime_cost_micros_usd, Some(12_500_000));
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_fresh_claude_session_counts_its_first_total_in_full() {
    let (dir, cfg) = scratch("fresh");
    let (mut h, _registry) = open(&cfg);
    crate::harness::claude_turn::seed_spend(&cfg.session_id, false);
    let finish = crate::claude_engine::Finish {
        subtype: "success".into(),
        cost_usd: Some(0.25),
        input_tokens: 10,
        ..Default::default()
    };
    let first = h.claude_finish_metrics("t1", &finish, false, Instant::now());
    assert_eq!(first.cost.micros_usd, Some(250_000));
    assert_eq!(first.lifetime_cost_micros_usd, Some(250_000));
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
