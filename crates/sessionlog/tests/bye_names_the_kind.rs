//! A `Bye` says WHICH ending it is. On the socket a daemon going away for good, one handing its
//! sessions to the build on disk, one restarting into a fresh scope and one closing a single
//! session are the same frame - and a head must do opposite things with them: the first is the end
//! of the session's wait, the second and third a pause the session survives, the fourth not the
//! daemon's failure at all. Measured cause of `failed: the daemon closed this connection: daemon
//! shutting down` on every package a deploy re-exec'd (2026-12-31, three sessions in one night):
//! all four goodbyes carried the one fallback sentence, so a holder could not tell a handover from
//! a death.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame, bye};
use letibot_sessionlog::registry::{Registry, SessionSource, SessionWiring, StoredBrief};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::stop::StopCause;
use letibot_sessionlog::wire::FrameReader;

const SESSION: &str = "s-kind";

fn socket_in(name: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("bye-names-the-kind-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch dir");
    letibot_sessionlog::testing::socket_path(&dir, "harnessd")
}

/// Read frames until one satisfies `want`: the pump delivers whatever the session had first.
fn until(
    reader: &mut FrameReader<std::os::unix::net::UnixStream>,
    want: impl Fn(&ServerFrame) -> bool,
) -> ServerFrame {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            Instant::now() < deadline,
            "the daemon never said the goodbye this test waited for"
        );
        let frame: ServerFrame = reader.read().expect("a frame");
        if want(&frame) {
            return frame;
        }
    }
}

/// Seat a head and hand it to the caller to close, then return the goodbye it was given.
fn goodbye_after(name: &str, close: impl FnOnce(&Registry)) -> String {
    let registry = Registry::new();
    registry
        .create(
            SESSION,
            "the session the head came for",
            SessionWiring::default(),
        )
        .expect("a session to attach to");
    let socket = socket_in(name);
    let server = serve_registry(registry.clone(), &socket).expect("bind");
    let (_head, _hello, mut reader) =
        HeadClient::attach(&socket, SESSION, 0, "tui", "operator", Caps::default())
            .expect("attach");

    close(&registry);

    let bye = until(&mut reader, |f| matches!(f, ServerFrame::Bye { .. }));
    server.shutdown();
    match bye {
        ServerFrame::Bye { reason } => reason,
        other => panic!("expected the Bye, got {other:?}"),
    }
}

/// A store that answers an archive write, so `Registry::archive` gets past its no-store refusal.
#[derive(Default)]
struct Store(std::sync::Mutex<Vec<String>>);

impl SessionSource for Store {
    fn list(&self) -> Vec<StoredBrief> {
        Vec::new()
    }
    fn set_archived(&self, session_id: &str, archived: bool, _reason: &str) -> Result<(), String> {
        if archived {
            self.0.lock().unwrap().push(session_id.to_string());
        }
        Ok(())
    }
}

#[test]
fn a_stop_that_is_the_end_says_the_daemon_is_shutting_down() {
    assert_eq!(
        goodbye_after("stop", |registry| registry.close()),
        bye::SHUTTING_DOWN,
        "the plain stop keeps the sentence the head's `farewell` is built on"
    );
}

#[test]
fn a_restart_says_it_is_restarting_rather_than_shutting_down() {
    assert_eq!(
        goodbye_after("restart", |registry| registry.close_for_restart()),
        bye::RESTARTING,
        "a daemon that is about to come back must not say the sentence that means it will not"
    );
}

#[test]
fn a_handover_onto_another_build_names_that_build() {
    let build = "v0.7.2+1614745d2eadb2c196c03ae79c04cb89a89c2767";
    assert_eq!(
        goodbye_after("update", |registry| {
            registry.close_for_restart_saying(bye::updated(build));
        }),
        format!("daemon updated to {build}"),
        "the holder is told the build the session is now running on, in the same words the \
         reopened session is told"
    );
}

#[test]
fn a_closed_session_names_the_session_and_not_the_daemon() {
    let said = goodbye_after("close-session", |registry| {
        registry.close_session(SESSION, StopCause::DaemonClose);
    });
    assert_eq!(said, bye::SESSION_CLOSED, "{said}");
    assert!(
        !said.contains("shutting down"),
        "one session closing is not the daemon going, and a holder that reads it as that \
         reports a failure that did not happen: {said}"
    );
}

#[test]
fn an_archived_session_says_it_was_archived() {
    let said = goodbye_after("archive", |registry| {
        registry.set_source(std::sync::Arc::new(Store::default()));
        registry
            .archive(SESSION, "the operator put it away", StopCause::Person)
            .expect("the archive is written and the session closed");
    });
    assert_eq!(said, bye::SESSION_ARCHIVED, "{said}");
}

#[test]
fn a_goodbye_reads_back_as_the_ending_it_names() {
    assert_eq!(
        bye::handover(&bye::updated("v0.7.2+abcd")),
        Some("v0.7.2+abcd".into()),
        "the build comes back out of the sentence, which is what the holder is told"
    );
    // The endings that are NOT a handover. A restart is deliberately among them: whoever brings an
    // aged daemon back is the holder's next call, and a head that raced that by starting a daemon of
    // its own would be the bridge placing a daemon the launcher was about to place. The rest are the
    // ones this build cannot tell: an older daemon's goodbye, a socket that died mid-flight, and a
    // refusal naming somebody else's daemon.
    for reason in [
        bye::SHUTTING_DOWN.to_string(),
        bye::RESTARTING.to_string(),
        bye::SESSION_CLOSED.to_string(),
        bye::SESSION_ARCHIVED.to_string(),
        // `daemon updated to ` with nothing behind it names no build to sit back in.
        bye::UPDATED.to_string(),
        "the daemon went away without saying goodbye".to_string(),
        "session s-kind is held by the daemon of /home/dead/Projects/elsewhere, pid 42".to_string(),
    ] {
        assert_eq!(bye::handover(&reason), None, "{reason}");
    }
}

/// A daemon that refuses to start for a session held elsewhere closes THAT hub with the refusal and
/// then shuts down, and the shutdown sweep closes every hub still held with the shutdown sentence.
/// The sweep is not what happened to this session. Measured on lab1x2 (`held-fix5`, 2027-01-01):
/// the sweep overwrote the refusal and the head that attached in that gap read
/// `daemon shutting down` — the fallback this change exists to retire, arriving by a new route.
#[test]
fn a_hub_closed_for_one_reason_keeps_that_word_through_the_shutdown_sweep() {
    let held = "session s-kind is held by the daemon of /home/dead/Projects/elsewhere, pid 42";
    let registry = Registry::new();
    registry
        .create(SESSION, "held elsewhere", SessionWiring::default())
        .expect("a session");
    let hub = registry.get(SESSION).expect("the hub is here");
    hub.close_saying(held);
    registry.close();
    assert_eq!(
        hub.closing_reason().as_deref(),
        Some(held),
        "the shutdown relabelled the refusal: {:?}",
        hub.closing_reason()
    );
}

#[test]
fn only_a_session_ending_is_quiet_for_the_holder() {
    for reason in [bye::SESSION_CLOSED, bye::SESSION_ARCHIVED] {
        assert!(bye::ends_the_session(reason), "{reason}");
    }
    for reason in [
        bye::SHUTTING_DOWN,
        bye::RESTARTING,
        "the daemon went away without saying goodbye",
    ] {
        assert!(!bye::ends_the_session(reason), "{reason}");
    }
    assert!(
        !bye::ends_the_session(&bye::updated("v0.7.2+abcd")),
        "a handover is neither an ending nor a failure"
    );
}
