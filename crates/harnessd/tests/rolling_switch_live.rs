//! `[rolling_compaction]` follows the user's `leticode.toml` under a running session: an edit
//! applies at the session's next look, with no daemon restart, and the daemon's environment wins.

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;

#[test]
fn an_edited_table_is_the_next_pauses() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-rolling-switch-live");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("the scratch config dir");
    // SAFETY: this binary has one test; nothing reads the environment concurrently.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("LETIBOT_ROLLING_COMPACTION");
    }
    std::fs::write(
        dir.join("providers.toml"),
        "[provider.darwin-test]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"m\"\n\
         hosting = \"self\"\nwindow = 65536\n",
    )
    .expect("providers.toml");
    let file = dir.join("leticode.toml");
    std::fs::write(&file, "").expect("leticode.toml");

    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.store = Some(scratch.join("switch.db"));
    cfg.socket = scratch.join("switch.sock");
    cfg.logs_root = Some(scratch.join("logs"));
    cfg.session_id = "s-rolling-switch".into();
    cfg.providers_file = Some(dir.join("providers.toml"));
    let parts = Parts::load(&cfg).expect("the parts load");
    let mut h = Harness::open(&parts, cfg, Hub::new("s-rolling-switch")).expect("the session");
    h.set_provider(Some(ProviderConfig {
        name: "darwin-test".into(),
        model: None,
        api_key: None,
        thinking: false,
    }))
    .expect("the door");

    assert!(!h.rolling_compaction_now(), "off with nothing said");

    // A different length, so the file's stamp moves within one mtime tick.
    std::fs::write(&file, "[rolling_compaction]\ndoors = [\"darwin-test\"]\n").unwrap();
    assert!(
        h.rolling_compaction_now(),
        "the edit applies without a restart"
    );

    std::fs::write(
        &file,
        "[rolling_compaction]\ndoors = [\"some-other-door\"]\n",
    )
    .unwrap();
    assert!(
        !h.rolling_compaction_now(),
        "another door's key leaves this one off"
    );

    std::fs::write(
        &file,
        "[rolling_compaction]\ndoors = [\"darwin-test\", \"x\"]\n",
    )
    .unwrap();
    assert!(h.rolling_compaction_now());
    // SAFETY: as above.
    unsafe { std::env::set_var("LETIBOT_ROLLING_COMPACTION", "0") };
    assert!(
        !h.rolling_compaction_now(),
        "the daemon's 0 wins over the file"
    );
}
