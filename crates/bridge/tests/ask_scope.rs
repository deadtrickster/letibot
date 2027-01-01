//! Asks are per session. Two sessions on one daemon, the bridge holding one: the other asks before
//! any head of its own is attached (a `leticode_start` turn that reaches a gated call before the
//! bridge's attach). The held session lists no ask and pushes no `ask` event, and the asker, once
//! held, lists its own card and takes its answer.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
use letibot_bridge::tools::Bridge;
use letibot_harnessd::{Answers, HeadAdjudicator};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_tools::adjudicate::{
    ActionClass, AdjudicationRequest, Adjudicator, DecisionOutcome, Offer, OnTimeout, RequestKind,
    Tier,
};
use letibot_tools::schema::Access;
use serde_json::{Value, json};

const ASKER: &str = "s-1798285430726242890";
const HELD: &str = "s-1798285433757357037";
const PATIENCE: Duration = Duration::from_secs(20);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `bash` card with the id the gate mints: `adj-<session>-<seq>`.
fn request(session: &str) -> AdjudicationRequest {
    let offer = Offer {
        derived: None,
        program: letibot_tools::adjudicate::NO_PROGRAM.into(),
        session: true,
        note: None,
    };
    AdjudicationRequest {
        scripts: Vec::new(),
        preview: Vec::new(),
        id: format!("adj-{session}-0003"),
        session_id: session.into(),
        turn_id: "t1".into(),
        call_id: "c1".into(),
        agent: "a".into(),
        tool: "bash".into(),
        target: "cargo test".into(),
        class: ActionClass::host(Access::Exec, true, false),
        summary: "`bash` wants to run `cargo test`".into(),
        arguments: json!({"command": "cargo test"}),
        arguments_digest: "fnv1a:0".into(),
        boundary_facts: vec!["workspace: /tmp/p".into()],
        kind: RequestKind::Permission,
        options: letibot_tools::adjudicate::permission_options(&offer),
        options_note: None,
        on_timeout: OnTimeout::Deny,
        tier: Tier::MayApprove,
        resolved: true,
        baseline: "runs the tests".into(),
        trail: Default::default(),
        prior: Vec::new(),
        examples: Vec::new(),
        brief_variant: letibot_tools::authorise::BriefVariant::AskedForIt,
        agent_claim: None,
        reading: None,
        shape: None,
        advice: None,
    }
}

fn ask_ids(asks: &Value) -> Vec<String> {
    asks["asks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["ask"].as_str())
        .map(str::to_string)
        .collect()
}

#[test]
fn an_ask_names_only_the_session_that_asked() {
    let root = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-mcp-ask-scope-{}", std::process::id()));
    let _dir = TempDir(root.clone());
    for d in ["config", "data", "worktree"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    let socket = root.join("daemon.sock");
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_CONFIG_HOME", root.join("config"))
        .set("XDG_DATA_HOME", root.join("data"))
        .set(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        )
        .set("XDG_RUNTIME_DIR", root.join("run"))
        .set("LETIBOT_SOCKET", &socket)
        .remove("LETIBOT_STORE");

    // One daemon, two sessions, one answer path, and each hub knowing the other - as `open.rs`
    // wires every session of a daemon.
    let registry = Registry::new();
    let peers: letibot_sessionlog::hub::Peers = Default::default();
    let answers = Arc::new(Answers::new());
    let hubs: Vec<Arc<Hub>> = [ASKER, HELD]
        .iter()
        .map(|id| {
            let hub = registry
                .create(*id, "", SessionWiring::default())
                .expect("a fresh registry takes the session");
            hub.share_peers(peers.clone());
            peers.lock().unwrap().push(Arc::downgrade(&hub));
            hub.set_answer_sink(answers.clone());
            // Both are `leticode_start` sessions, whose cards a bridge seat may answer.
            hub.set_started_by_a_package(true);
            hub
        })
        .collect();
    let asker = hubs[0].clone();
    let server = serve_registry(registry.clone(), &socket).expect("the socket binds");

    // The bridge holds one session, with its channel push running.
    let worktree = root.join("worktree").display().to_string();
    let bridge = Bridge::new();
    bridge
        .attach(&worktree, HELD, false)
        .expect("the bridge holds the session");
    let d = daemon::resolve(&root.join("worktree")).expect("the daemon resolves");
    let held_head = Arc::new(Head::attach(&d, HELD).expect("a second head on it"));
    let (tx, rx) = mpsc::channel();
    letibot_bridge::push::watch(&held_head, Arc::new(letibot_bridge::push::Rules::none()))
        .attach(tx);

    // The other session asks with no head of its own yet.
    let adj = HeadAdjudicator::new(asker.clone(), answers.clone()).with_budget(PATIENCE);
    let pending = std::thread::spawn(move || adj.decide(&request(ASKER)));
    let card = format!("adj-{ASKER}-0003");
    let end = Instant::now() + PATIENCE;
    while !asker
        .snapshot()
        .open_decisions
        .iter()
        .any(|o| o.req_id == card)
    {
        assert!(Instant::now() < end, "the asker never raised its card");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Long enough for a relay and for the push to have said it.
    let quiet = Instant::now() + Duration::from_secs(3);
    while Instant::now() < quiet {
        if let Ok(note) = rx.recv_timeout(Duration::from_millis(100)) {
            assert_ne!(
                note["params"]["meta"]["event"], "ask",
                "an ask event for a session that asked nothing: {note}"
            );
        }
        let asks = bridge.asks(HELD).expect("the held session's asks");
        assert!(
            ask_ids(&asks).is_empty(),
            "another session's ask is listed under {HELD}: {asks}"
        );
    }
    assert!(held_head.asks().is_empty(), "{:?}", held_head.asks());

    // The asker, once held, lists its own card and nothing else, and its answer settles the call.
    bridge
        .attach(&worktree, ASKER, false)
        .expect("the bridge holds the asker");
    let end = Instant::now() + PATIENCE;
    let ids = loop {
        let ids = ask_ids(&bridge.asks(ASKER).expect("the asker's asks"));
        if !ids.is_empty() {
            break ids;
        }
        assert!(
            Instant::now() < end,
            "the asker's card never reached its head"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(ids, vec![card.clone()]);
    bridge
        .answer(ASKER, &card, "allow_once", None)
        .expect("the answer is taken");
    let decided = pending.join().expect("the adjudicator");
    assert_eq!(
        decided.outcome,
        DecisionOutcome::Selected {
            option_id: "allow_once".into()
        },
        "{decided:?}"
    );
    drop(env);
    server.shutdown();
}
