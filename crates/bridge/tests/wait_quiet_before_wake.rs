//! A `wait` armed on a job is owed the turn its settlement WAKES, not the moment the job clears
//!.
//!
//! The fold is allowed to state the quiet first. On a loaded box the frames arrive in one batch;
//! a resync seed replaces the whole reading at once. A `wait` that answers at that quiet hands
//! back the turn that STARTED the job - which is exactly how `wait_jobs.rs` failed on a busy
//! machine: `wait` came back carrying `started-answer-marker` while the job was still open, and
//! the head only learned the job was open afterwards.
//!
//! This is `wait_activity.rs`'s shape with the two halves of the settlement's arrival put in the
//! order that a healthy fold does not promise: the activity going quiet, then - later - the woken
//! turn's message and end.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::head::{Attention, Head, START_GRACE};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_sessionlog::registry::SessionWiring;
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::testing;
use letibot_transcript::{Backgrounding, ToolOutcome, TranscriptItem};

/// Long past the start grace: by the time the woken turn lands, a wait that was going to answer
/// with the started turn's message has had every chance to do so.
const PAST_THE_GRACE: Duration = Duration::from_millis(START_GRACE.as_millis() as u64 + 1500);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SESSION: &str = "s-quiet-before-wake";

/// An assistant row, as the engine publishes one: the words a quiet wait answers with.
fn said(hub: &Hub, text: &str) {
    hub.publish(SessionEvent::TranscriptContent {
        item_id: format!("i-{text}"),
        item: Box::new(TranscriptItem::Assistant {
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        }),
    });
}

/// The backgrounded call that put the handle in play.
fn started_a_job(hub: &Hub, handle: &str) {
    hub.publish(SessionEvent::ToolFinished {
        turn_id: "t1".into(),
        call_id: format!("c-{handle}"),
        outcome: ToolOutcome::Backgrounded {
            handle: handle.into(),
            ran_for_ms: 0,
            how: Backgrounding::Asked,
            next: format!("job_output {handle}"),
        },
        payload_digest: String::new(),
        inline_bytes: 0,
        full_bytes: 0,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    });
}

#[test]
fn the_quiet_before_the_woken_turn_does_not_answer_the_wait_with_the_started_one() {
    let dir = TempDir::new("quiet-before-wake");
    let root = dir.path().clone();
    std::fs::create_dir_all(root.join("config")).expect("config dir");
    std::fs::create_dir_all(root.join("data")).expect("data dir");
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let socket = root.join("daemon.sock");
    // SAFETY: this binary runs one test, and these are set before the socket or the head exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        );
        std::env::set_var("LETIBOT_SOCKET", &socket);
        std::env::remove_var("LETIBOT_STORE");
    }

    let registry = Registry::new();
    registry
        .create(SESSION, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    let hub = registry.get(SESSION).expect("the session's own hub");

    let head = Arc::new(
        Head::attach(
            &daemon::resolve(&worktree).expect("the daemon resolves"),
            SESSION,
        )
        .expect("the head attaches"),
    );

    // The brief's turn: it ran, said its answer, ended, and left a job running. The daemon says so
    // in the only order it promises - the turn's frames, then the activity.
    hub.publish(testing::turn_started("t1"));
    said(&hub, "the turn that started the job");
    hub.publish(testing::turn_finished("t1"));
    started_a_job(&hub, "j7");
    hub.publish(SessionEvent::ActivityChanged {
        activity: Activity::of(vec![Waiting::Job("j7".into())]),
    });
    // The head's own thread folds these; the sample is taken once it holds them. Nothing here
    // waits for the job list: it is the SEAT's mirror, and a `wait` reads the daemon's activity,
    // which already names the job - a head that never fetched its list still ends a turn
    // (`head_reap`).
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = head.snapshot();
        if seen.turned
            && seen
                .activity
                .waiting_on()
                .iter()
                .any(|w| *w == Waiting::Job("j7".into()))
            && seen.last_message() == "the turn that started the job"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the head did not fold the turn, the job and its list: {:?}",
            seen.activity
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // The settlement, from another thread, in the order a loaded fold can deliver it: the
    // activity going quiet FIRST, and the turn it wakes only after the grace has gone by.
    let awakening = hub.clone();
    let settler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        awakening.publish(SessionEvent::ActivityChanged {
            activity: Activity::Quiet,
        });
        std::thread::sleep(PAST_THE_GRACE);
        awakening.publish(testing::turn_started("t2"));
        said(&awakening, "the turn the settlement woke");
        awakening.publish(testing::turn_finished("t2"));
        awakening.publish(SessionEvent::ActivityChanged {
            activity: Activity::Quiet,
        });
    });

    let began = Instant::now();
    let answer = head.wait(Instant::now() + Duration::from_secs(30));
    let took = began.elapsed();
    settler.join().expect("the settler thread");

    match answer {
        Attention::TurnEnded { message } => {
            assert!(
                message.contains("the turn the settlement woke"),
                "the wait answered with the turn the job's settlement started, not with the one \
                 that started the job (after {took:?}): {message}"
            );
            assert!(
                took >= PAST_THE_GRACE,
                "it answered at the quiet that arrived before the woken turn, rather than holding \
                 for the turn the settlement wakes ({took:?})"
            );
        }
        other => panic!(
            "the woken turn ended while this wait was parked, so it is answered with that turn: \
             {other:?} after {took:?}"
        ),
    }
    drop(server);
}
