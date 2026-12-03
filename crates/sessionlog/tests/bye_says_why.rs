//! The last frame a seated head is owed is a `Bye`, and what it carries is the hub's to say: a
//! hub closed with nothing to add still says the daemon is shutting down, and one closed SAYING
//! something hands the head that sentence — which is how a daemon started for a session another
//! process holds tells the head where the session really is instead of only that it went.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::wire::FrameReader;

const SESSION: &str = "s-bye";

fn socket_in(name: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("bye-says-why-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch dir");
    letibot_sessionlog::testing::socket_path(&dir, "harnessd")
}

/// Read frames until one satisfies `want`. The pump delivers whatever the session had first, so a
/// bare `read` next is not the `Bye`.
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

/// The goodbye, after a close that said `reason` - or after one that said nothing.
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

#[test]
fn a_hub_closed_with_a_reason_hands_it_to_the_head() {
    let said = "session s-bye is held by the daemon of /home/dead/Projects/llama.cpp-cachetier, \
                pid 1914980 — open it there: cd /home/dead/Projects/llama.cpp-cachetier && \
                letibot --session s-bye";
    assert_eq!(
        goodbye_after("with-a-reason", |registry| {
            registry
                .get(SESSION)
                .expect("the hub this daemon holds")
                .close_saying(said)
        }),
        said,
        "the reason a hub was closed with is what the head reads, so a refusal is not reported \
         as a shutdown"
    );
}

#[test]
fn a_hub_closed_with_nothing_to_say_still_says_the_daemon_is_shutting_down() {
    assert_eq!(
        goodbye_after("without-a-reason", |registry| {
            registry.get(SESSION).expect("the hub").close()
        }),
        "daemon shutting down",
        "an orderly stop has nothing else to say, and the head's `farewell` is built on this"
    );
}
