//! A turn that only RE-ARMS a wait is not news again. The report: a held child sent three
//! turn-ends in a row with the same words - *"still waiting on j113"* - because every check woke
//! a turn that ended exactly where the last one had, and each end is keyed by its own turn id,
//! so nothing repeated them. The holder still reads every turn; the CHANNEL says the same
//! sentence once while the state behind it is unchanged.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::testing;
use letibot_transcript::TranscriptItem;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SESSION: &str = "s-push-rewake";
/// The words the model repeats on every check that wakes it while its job runs.
const WAITING: &str = "Still waiting on j113 to finish the soak.";

fn turn(hub: &Hub, id: &str, text: &str) {
    hub.publish(SessionEvent::ActivityChanged {
        activity: Activity::of(vec![Waiting::Turn]),
    });
    hub.publish(testing::turn_started(id));
    hub.publish(SessionEvent::TranscriptContent {
        item_id: format!("i-{id}"),
        item: Box::new(TranscriptItem::Assistant {
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        }),
    });
    hub.publish(testing::turn_finished(id));
    hub.publish(SessionEvent::ActivityChanged {
        activity: Activity::of(Vec::new()),
    });
}

#[test]
fn a_turn_that_only_rearms_the_same_wait_is_quiet() {
    let root = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-mcp-rewake-{}", std::process::id()));
    let _dir = TempDir(root.clone());
    for d in ["config", "data", "worktree"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    let socket = root.join("daemon.sock");
    // SAFETY: this binary runs one test, and these are set before the socket or the head exists.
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
    }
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

    // The first turn that says it is waiting is news, and is pushed.
    turn(&hub, "t1", WAITING);
    let note = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the first waiting turn end is pushed");
    assert_eq!(note["params"]["meta"]["event"], "turn_ended", "{note}");
    assert!(
        note["params"]["content"]
            .as_str()
            .unwrap_or("")
            .contains(WAITING),
        "{note}"
    );

    // The exact reported shape: two more checks wake a turn, each ends with the same words on
    // the same unchanged wait. Said once already - the channel stays quiet.
    turn(&hub, "t2", WAITING);
    turn(&hub, "t3", WAITING);
    let again = drain_turn_ends(&rx, Duration::from_secs(10));
    assert!(
        again.is_empty(),
        "a turn that only re-armed the same wait was pushed: {again:?}"
    );

    // Different words end a turn: that is news, and the silence is only ever for the unchanged
    // repeat.
    turn(&hub, "t4", "j113 ended; pushing the branch now.");
    let note = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("a turn that says something new is pushed");
    assert_eq!(note["params"]["meta"]["event"], "turn_ended", "{note}");
    assert!(
        note["params"]["content"]
            .as_str()
            .unwrap_or("")
            .contains("j113 ended"),
        "{note}"
    );
}

/// The `turn_ended` notes that arrive within `for_dur` - other events on the channel (none are
/// expected here, and one would not make this assertion's point either way) are ignored.
fn drain_turn_ends(
    rx: &mpsc::Receiver<serde_json::Value>,
    for_dur: Duration,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let until = std::time::Instant::now() + for_dur;
    while let Ok(note) = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
    {
        if note["params"]["meta"]["event"] == "turn_ended" {
            out.push(note);
        }
        if std::time::Instant::now() >= until {
            break;
        }
    }
    out
}
