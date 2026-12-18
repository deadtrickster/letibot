//! With no vocabulary reachable (no GGUF, the local vocab endpoint refusing connections), the
//! ledger counts one id per BYTE. The banner and every counted line must use the four-bytes-a-token
//! estimate and mark it as an estimate, not report the byte count as tokens.

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;
use letibot_tokencore::store::Store;
use letibot_turn::Endpoint;

/// A loopback port that refused every connection: bound, addressed, and closed again.
fn refused_endpoint() -> Endpoint {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = l.local_addr().unwrap().port();
    drop(l);
    Endpoint::new("127.0.0.1", port)
}

fn config(tag: &str, provider: bool) -> (Config, std::path::PathBuf) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("vocab-unreachable-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the temp dir");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.endpoint = refused_endpoint();
    cfg.context_window = Some(262_144);
    cfg.system = format!("system {}", "s".repeat(40_000));
    if provider {
        cfg.provider = Some(ProviderConfig {
            name: "deepseek".into(),
            model: None,
            api_key: Some("sk-not-used".into()),
            thinking: false,
        });
    }
    (cfg, dir)
}

fn assert_estimated(h: &Harness, raw_prefix: u64, tag: &str) {
    // R614: the seat's working rules ride in the late tier, so the prompt's ledger bytes
    // (`ledger_len`) are the prefix plus that block; each count is estimated from its own bytes.
    let raw_ledger = h.ledger_len() as u64;
    for (what, shown, raw) in [
        ("prefix", h.wall_count(raw_prefix), raw_prefix),
        ("ledger", h.wall_count(raw_ledger), raw_ledger),
    ] {
        let estimate = raw / 4;
        assert!(
            shown.abs_diff(estimate) <= 1,
            "{tag}: {what} shown as {shown}, expected the bytes/4 estimate {estimate} of {raw} ledger bytes"
        );
        assert!(
            shown * 3 < raw,
            "{tag}: {what} is still the ledger's bytes: {shown} of {raw}"
        );
    }
    let unit = h.token_unit();
    assert!(
        unit.contains("estimated") && unit.contains("four bytes a token"),
        "{tag}: unit does not mark the estimate: {unit}"
    );
}

#[test]
fn a_refusing_vocab_endpoint_estimates_the_prefix_at_four_bytes_a_token() {
    let (cfg, dir) = config("local", false);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let h = Harness::open(&parts, cfg.clone(), Hub::new("s-vocab-local")).expect("opens");
    let raw = h.prefix_tokens().len() as u64;
    assert!(raw >= 40_000, "the fixture prompt is sizeable: {raw}");
    assert_estimated(&h, raw, "local");

    let settings = cfg.settings("", false, &[]);
    let vocab = settings
        .iter()
        .find(|r| r.key == "vocab")
        .map(|r| r.value.clone())
        .expect("a vocab settings row");
    assert!(
        vocab.starts_with("none") && vocab.contains("unreachable") && vocab.contains("estimated"),
        "the status row says the vocab is unreachable and the count estimated: {vocab}"
    );
    let disclosure = cfg
        .disclosures(&letibot_harnessd::config::GateWiring::read_only())
        .into_iter()
        .find(|d| d.subject == "vocab")
        .expect("the vocab disclosure");
    assert!(
        disclosure.detail.contains("unreachable") && disclosure.detail.contains("four bytes"),
        "{disclosure}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The answering model is a provider with its own window; the daemon holds a local vocab binding
/// nobody serves. The provider answer still counts, and the local ledger's estimate is not its
/// measured usage - the estimate carries its marker while no round has measured the provider.
#[test]
fn a_provider_session_with_an_unreachable_vocab_endpoint_marks_the_estimate() {
    let (cfg, dir) = config("provider", true);
    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let h = Harness::open(&parts, cfg.clone(), Hub::new("s-vocab-provider")).expect("opens");
    let raw = h.prefix_tokens().len() as u64;
    assert!(raw >= 40_000, "the fixture prompt is sizeable: {raw}");
    assert_estimated(&h, raw, "provider");
    assert!(
        h.token_unit().contains("deepseek tokens"),
        "the provider's name is in the unit: {}",
        h.token_unit()
    );
    // The stored row's old byte count is the whole prompt's bytes (R614: prefix plus late tier).
    let prompt_bytes = h.ledger_len() as u64;
    drop(h);

    // A stored row whose context_tokens is the old byte count is replaced by the estimate on
    // open; a row with the provider's measured pair is kept as the measurement it is.
    let path = dir.join("sessions.db");
    let mut with_store = cfg;
    with_store.store = Some(path.clone());
    with_store.session_id = "s-vocab-stored".into();
    let h = Harness::open(&parts, with_store.clone(), Hub::new("s-vocab-stored"))
        .expect("the stored session opens");
    drop(h);
    let store = Store::open(&path).expect("the store");
    store
        .set_context("s-vocab-stored", Some(prompt_bytes), None, None)
        .expect("seed the byte count");
    drop(store);
    let h = Harness::open(&parts, with_store.clone(), Hub::new("s-vocab-stored"))
        .expect("the stored session reopens");
    drop(h);
    let store = Store::open(&path).expect("the store");
    let row = store
        .session("s-vocab-stored")
        .expect("the session row")
        .expect("a row");
    let estimate = letibot_harnessd::config::estimated_before_a_scale(None, prompt_bytes, true);
    assert_eq!(
        row.context_tokens,
        Some(estimate),
        "the stored byte count became the estimate, not bytes as tokens"
    );

    let measured = estimate - 7;
    store
        .set_context(
            "s-vocab-stored",
            Some(measured),
            Some(12),
            Some(prompt_bytes),
        )
        .expect("seed the provider's measured pair");
    drop(store);
    let h = Harness::open(&parts, with_store, Hub::new("s-vocab-stored"))
        .expect("the stored session reopens with the pair");
    assert_eq!(
        h.config().ledger_scale,
        Some((prompt_bytes, measured)),
        "the provider's measured usage is recovered, not replaced by the estimate"
    );
    drop(h);
    let store = Store::open(&path).expect("the store");
    let row = store
        .session("s-vocab-stored")
        .expect("the session row")
        .expect("a row");
    assert_eq!(
        row.context_tokens,
        Some(measured),
        "the measured count survives"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
