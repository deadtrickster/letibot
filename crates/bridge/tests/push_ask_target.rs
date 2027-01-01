//! A relayed seat ask - a card one seat's package asked, posted on the hub of the session that
//! hosts it, with `subagent.handle` naming the seat it was asked of - reaches only that seat's
//! channel. Another bridge holding the same session must not see it: the question is not that
//! seat's to answer, and every seat that did answered or relayed it (the report: asks
//! "for lab2x1/cc-053ad213…" arriving as another seat's channel events). A card asked of THIS
//! seat still arrives, and says whose it is.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::event::SubagentAsk;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::testing;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SESSION: &str = "s-push-ask-target";
/// Another seat of another Claude Code conversation, in the shape the relay writes:
/// `host/cc-<claude session>`. A child's handle (`s-…-agent-…`) and a session id never take it.
const OTHER: &str = "lab2x1/cc-someone-elses-seat";

/// A relayed question card asked of `seat`, in the shape `seat_asks` posts it.
fn seat_ask(seat: &str, n: &str) -> SessionEvent {
    SessionEvent::DecisionRequested {
        req_id: format!("seat-ask:{seat}:{n}"),
        subagent: Some(SubagentAsk {
            handle: seat.to_string(),
            task: "which name for the pane?".into(),
            root: SESSION.to_string(),
            role: String::new(),
        }),
        kind: "question".into(),
        call_id: None,
        access: String::new(),
        summary: "which name for the pane?".into(),
        target: String::new(),
        write_targets: Vec::new(),
        edits: Vec::new(),
        detail: String::new(),
        options: Vec::new(),
        options_note: String::new(),
        choices: vec!["pane".into(), "panel".into()],
        because: "naming the pane before it ships".into(),
        advice: None,
        shadow: None,
        deadline: None,
        on_timeout: letibot_sessionlog::event::OnTimeout::Ask,
    }
}

/// Every note that arrives within `for_dur`.
fn drain(rx: &mpsc::Receiver<serde_json::Value>, for_dur: Duration) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let until = std::time::Instant::now() + for_dur;
    while let Ok(note) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
    {
        out.push(note);
        if std::time::Instant::now() >= until {
            break;
        }
    }
    out
}

#[test]
fn an_ask_for_another_seat_does_not_reach_this_seats_channel() {
    let root = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-mcp-ask-target-{}", std::process::id()));
    let _dir = TempDir(root.clone());
    for d in ["config", "data", "worktree"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    let socket = root.join("daemon.sock");
    // SAFETY: this binary runs one test, and these are set before the socket, the head and the
    // first read of `rooms::seat()` exist.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        );
        std::env::set_var("XDG_RUNTIME_DIR", root.join("run"));
        std::env::set_var("LETIBOT_SOCKET", &socket);
        std::env::remove_var("LETIBOT_STORE");
        // The seat this bridge speaks for, minted the way a real bridge's is.
        std::env::set_var("CLAUDE_CODE_SESSION_ID", "push-ask-target-own");
        std::env::remove_var("LETIBOT_ROOM_SESSION");
        std::env::remove_var("LETIBOT_ROOM_NAME");
    }
    let own = letibot_bridge::rooms::seat();
    assert!(
        own.ends_with("/cc-push-ask-target-own") && own != OTHER,
        "the seat this bridge speaks for: {own}"
    );

    let registry = Registry::new();
    registry
        .create(SESSION, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    let hub = registry.get(SESSION).expect("the session's hub");
    let head = Arc::new(
        Head::attach(
            &daemon::resolve(&root.join("worktree")).expect("the daemon resolves"),
            SESSION,
        )
        .expect("the head attaches"),
    );
    let (tx, rx) = mpsc::channel();
    letibot_bridge::push::watch(
        &head,
        std::sync::Arc::new(letibot_bridge::push::Rules::none()),
    )
    .attach(tx);

    // The card the relay posts: asked of another seat, on the session this bridge holds.
    hub.publish(seat_ask(OTHER, "1"));
    // Not this seat's question. Today the ask arrives here as an `ask` event - which is the
    // report: every seat holding the session was handed a card asked of one.
    let arrived = drain(&rx, Duration::from_secs(6));
    assert!(
        arrived
            .iter()
            .all(|n| n["params"]["meta"]["event"] != "ask"),
        "an ask for {OTHER} landed on this seat's channel: {arrived:?}"
    );

    // A card asked of THIS seat is its channel's news, and names whose it is.
    hub.publish(seat_ask(&own, "2"));
    let note = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the ask for this seat is pushed");
    assert_eq!(note["method"], "notifications/claude/channel", "{note}");
    assert_eq!(note["params"]["meta"]["event"], "ask", "{note}");
    let content = note["params"]["content"].as_str().unwrap_or("");
    assert!(content.contains(&format!("for `{own}`")), "{content}");

    // And the other seat's card settling changes nothing here: this seat was never asked,
    // so it has nothing to report about the answer either.
    hub.publish(testing::answered(&format!("seat-ask:{OTHER}:1"), "pane"));
    let after = drain(&rx, Duration::from_secs(6));
    assert!(
        after.iter().all(|n| n["params"]["meta"]["event"] != "ask"),
        "the settling of a card asked of {OTHER} was said to this seat: {after:?}"
    );
}
