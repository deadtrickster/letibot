//! Stopping an IDLE session must not wait out `CLOSE_PATIENCE`.
//!
//! A head's `CloseSession` closes the hub and drops the registry entry before the worker's
//! `Work::Close` asks the session's own thread to close the harness. That thread has already been
//! woken by the closed hub, and the job asking it to close arrives behind that. The close must be
//! answered rather than timing out as an "inside a turn" session.

use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Dialect, Parts, Sessions};
use letibot_sessionlog::hub::Owner;
use letibot_sessionlog::registry::Registry;
use letibot_sessionlog::stop::StopCause;
use letibot_tools::builtins::task::StopBy;

mod support;

const ONLY: &str = "s-idle-close";

#[test]
fn closing_an_idle_session_returns_promptly() {
    let dir = TempDir::new("idle-close");
    let root = dir.path();
    std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
    // SAFETY: this binary has ONE test, and these are set before any thread that reads config
    // or opens the harness exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
        std::env::remove_var("LETIBOT_MODE");
    }
    // No turn runs here, so the endpoint is never contacted; it only has to parse.
    std::fs::write(
        root.join("config/letibot/providers.toml"),
        "# Written by crates/harnessd/tests/close_idle_promptly.rs — never contacted.\n\
         [deepseek]\nkey = \"sk-not-used\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("providers.toml");

    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut cfg = Config::for_this_box(&workspace);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.http_retries = 0;
    cfg.session_id = ONLY.into();
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    let parts: &'static Parts = Box::leak(Box::new(
        Parts::load(&cfg).expect("the byte vocabulary needs no model file"),
    ));
    let registry = Registry::new();
    registry
        .create(ONLY.to_string(), "", Sessions::wiring(&cfg))
        .expect("the session");
    let mut sessions =
        Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the daemon opens it");
    sessions.serve_each_on_its_own_thread(Arc::new(|_, _| {}));
    let hub = registry.get(ONLY).expect("the session's hub");

    assert!(
        support::wait::wait_until(Duration::from_secs(30), || {
            hub.owner() == Owner::OwnThread
        }),
        "the session never got its own thread: {:?}",
        hub.owner()
    );
    // Let the idle court park in the hub's condvar, as it is when nobody is asking it anything.
    std::thread::sleep(Duration::from_millis(500));

    // The daemon's order exactly: `CloseSession` closes the hub and takes the registry entry
    // first, then the worker's `Work::Close` asks the session's own thread to close the harness.
    registry.close_session(ONLY, StopCause::Person);
    let began = Instant::now();
    let said = sessions.close(ONLY, StopBy::Person);
    let took = began.elapsed();

    assert!(
        took < Duration::from_secs(5),
        "closing an idle session took {took:?} (CLOSE_PATIENCE is 20 s): {said:?}"
    );
    let said = said.unwrap_or_default();
    assert!(
        !said.contains("did not answer within") && !said.contains("inside a turn"),
        "closing an idle session logged the close-patience line: {said}"
    );
    drop(sessions);
}

/// A directory that removes itself, because a test that leaks a store per run eventually fills the
/// disk and the run that finds out is not this one.
struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch(tag);
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
