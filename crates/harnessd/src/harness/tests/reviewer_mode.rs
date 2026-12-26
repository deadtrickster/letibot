//! The review queue's seats at the operator's point: a project at `allow-all` (as `/mode` leaves
//! it) opens a gatekeeper-seated session there, and its calls run without a card (R416). The
//! clone limits narrow every point that can still ask, and a point that admits everything asks
//! nobody - confined substrate or not.

use std::path::Path;

use letibot_tools::{Access, GateCall, GateDecision};

use crate::config::{Config, ProviderConfig, Seat};
use crate::sessions::Sessions;

fn config(session: &str, ws: &Path) -> Config {
    let mut cfg = Config::for_this_box(ws);
    cfg.seat = Seat::Gatekeeper;
    cfg.session_id = session.to_string();
    cfg.vocab_gguf = None;
    cfg.allow_bash = true;
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: None,
        api_key: Some("sk-not-used".into()),
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // Nobody is attached, so a card would wait out its whole budget; refusing at once is the
    // same verdict, decided without the wait.
    cfg.leticode.automode.unattended = Some("refuse".into());
    let scratch = letibot_sessionlog::testing::scratch_root();
    cfg.store = Some(scratch.join(format!("{session}.db")));
    cfg.socket = scratch.join(format!("{session}.sock"));
    cfg
}

fn bash<'a>(args: &'a serde_json::Value, ws: &'a str) -> GateCall<'a> {
    GateCall {
        name: "bash",
        access: Access::Exec,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: ws,
        target_exists: None,
        scripts: &[],
        preview: &[],
    }
}

#[test]
fn a_reviewer_at_the_operators_allow_all_asks_nothing_at_all() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    let ws = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-reviewer-mode-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    std::fs::create_dir_all(&ws).expect("a clone");
    let ws = std::fs::canonicalize(&ws).expect("canonical");
    let tag = ws.file_name().unwrap().to_string_lossy().into_owned();
    let cfg = config(&format!("s-{tag}"), &ws);
    let parts: &'static crate::Parts = Box::leak(Box::new(
        crate::Parts::load(&cfg).expect("the byte vocabulary loads"),
    ));
    // The operator's `/mode allow-all`, answered: the project row and its consent.
    {
        let mut store = parts.mode_store.write().unwrap();
        store
            .set(&ws, letibot_tools::mode::Mode::ALLOW_ALL)
            .expect("the row");
        store
            .set_consent(&ws, "2026-11-15T00:00:00Z")
            .expect("consent");
    }
    let registry = letibot_sessionlog::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry");
    let sessions = Sessions::open_first(parts, cfg.clone(), registry).expect("the session opens");
    let h = sessions.harness_of(&cfg.session_id).expect("held");
    assert_eq!(
        h.config().mode.name,
        letibot_tools::mode::Mode::ALLOW_ALL_HERE.name,
        "the seat opens at the operator's point"
    );
    let at = ws.display().to_string();
    let admit = |cmd: &str| {
        let args = serde_json::json!({ "command": cmd });
        h.runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&bash(&args, &at))
    };
    // No head is attached, so anything that asks fails closed instead of admitting; every one of
    // these calls admits, so nothing here depends on that.
    assert_eq!(admit("clippy-driver --version"), GateDecision::Admit);
    assert_eq!(
        admit(&format!(
            "python3 -c \"open('{at}/mc.rs','w').write('fn main() {{}}')\""
        )),
        GateDecision::Admit,
        "a write inside the clone is the probe's own"
    );
    // R416: what a review seat used to put to a person even at the operator's `allow-all` - the
    // shared /tmp, a write outside the clone, a push - runs unasked too. The word that opened the
    // box was for the whole box; the clone limits narrow a point that can still ask, not this one.
    assert_eq!(
        admit("python3 -c \"open('/tmp/mc.rs','w').write('fn main() {}')\""),
        GateDecision::Admit,
        "a write into /tmp was asked"
    );
    assert_eq!(
        admit("python3 -c \"open('/home/dead/mc.rs','w').write('x')\""),
        GateDecision::Admit,
        "a write outside the clone was asked"
    );
    assert_eq!(
        admit("git push origin HEAD"),
        GateDecision::Admit,
        "a push was asked"
    );
    let _ = std::fs::remove_dir_all(&ws);
    if let Some(db) = &cfg.store {
        let _ = std::fs::remove_file(db);
    }
}

/// A box that cannot make a command a cgroup of its own seats no `bash` and refuses a confined
/// seat, so a test that runs a command or opens one needs the tree. Held with the environment
/// still: the boundary binds paths under `$HOME`, which another test may move and delete meanwhile.
fn a_scope_tree() -> Option<letibot_testenv::EnvGuard> {
    let env = letibot_testenv::EnvGuard::lock();
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().map(|t| t.prune()).is_ok(),
    )
    .map(|()| env)
}
