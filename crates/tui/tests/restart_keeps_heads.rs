//! `/restart` typed in ONE head restarts the daemon every attached head is on, and the heads that
//! did not ask for it must survive: the daemon's goodbye names the ending (`bye::RESTARTING` from
//! the launcher's restart, `bye::updated` from its own re-exec), so each head reads it as the link
//! going down, reconnects to the new daemon and resumes its own session. Measured 2027-01-02 13:59:
//! window 6 typed `/restart`, and window 2 (`s-1797541287947235456`, "letibot-artifacts") exited to
//! bash with `letibot: the daemon ended this head — daemon shutting down`.

use std::path::PathBuf;

use letibot_sessionlog::protocol::bye;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::{ServerHandle, serve_registry};
use letibot_sessionlog::testing::{PATIENCE, wait_within};
use letibot_tui::app::App;
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

/// The session the operator was reading in window 2 and did not restart.
const ARTIFACTS: &str = "s-1797541287947235456";
/// The session in window 6, the head that typed `/restart`.
const TYPIST: &str = "s-typist";

fn socket_path(tag: &str) -> PathBuf {
    let mut p = letibot_sessionlog::testing::scratch_root();
    p.push(format!(
        "letibot-restart-heads-{tag}-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&p);
    p
}

fn app() -> App {
    App::new(RenderConfig {
        width: 100,
        color: false,
        ..RenderConfig::default()
    })
}

/// One pass, drawing into a throwaway sink. A test has no terminal.
fn step(link: &mut Link, a: &mut App) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &[], &[], &mut sink);
}

/// Tick until `until` holds, so a frame the daemon already wrote is drained before it is asserted on.
fn tick_until(link: &mut Link, a: &mut App, what: &str, mut until: impl FnMut(&App) -> bool) {
    let done = wait_within(PATIENCE, || {
        step(link, a);
        until(a)
    });
    assert!(done, "{what}");
}

/// A daemon holding `ids`, served on `path` - one process's registry and its socket.
fn daemon_on(path: &std::path::Path, ids: &[&str]) -> (std::sync::Arc<Registry>, ServerHandle) {
    let registry = Registry::new();
    for id in ids {
        registry
            .create(*id, format!("session {id}"), SessionWiring::default())
            .expect("a session to attach to");
    }
    let server = serve_registry(registry.clone(), path).expect("the socket binds");
    (registry, server)
}

/// The head's own half of the recovery, exactly as the binary does it: tick, and when the backoff
/// has passed, open the socket here; the retry resumes the session named in the last `Hello`.
fn wait_for_the_new_daemon(link: &mut Link, a: &mut App, path: &std::path::Path, id: &str) {
    let back = wait_within(PATIENCE, || {
        step(link, a);
        if a.should_reconnect() {
            match link.reconnect(path, a.seq) {
                Ok(()) => a.reconnect_sent(),
                Err(e) => a.reconnect_failed(&e.to_string()),
            }
        }
        !a.detached()
    });
    assert!(back, "{id}: the head did not get the new daemon back");
    tick_until(link, a, &format!("{id}: the new daemon seated it"), |a| {
        a.session_id() == id
    });
}

/// Window 6 runs `/restart` and window 2 is only attached to the same daemon: both heads survive the
/// restart, each reconnects to the new daemon and resumes its own session, and each is handed its
/// own session id to become the new binary on.
#[test]
fn a_restart_typed_in_one_head_keeps_the_other_head_and_both_resume_their_sessions() {
    let path = socket_path("two-heads");
    let (registry, server) = daemon_on(&path, &[TYPIST, ARTIFACTS]);

    let mut typist = app();
    let mut typist_link = Link::open(&path, TYPIST, 0, "tui", "operator").expect("the typing head");
    let mut other = app();
    let mut other_link =
        Link::open(&path, ARTIFACTS, 0, "tui", "operator").expect("the other head");
    tick_until(
        &mut typist_link,
        &mut typist,
        "the typing head seated",
        |a| a.session_id() == TYPIST,
    );
    tick_until(&mut other_link, &mut other, "the other head seated", |a| {
        a.session_id() == ARTIFACTS
    });

    // `/restart`: the driver records the intent before the launcher signals the daemon, and the
    // daemon's stop closes every hub with `bye::RESTARTING`.
    typist.restart_asked();
    registry.close_for_restart();

    tick_until(
        &mut typist_link,
        &mut typist,
        "the typing head reads the goodbye as the wait",
        |a| a.detached(),
    );
    tick_until(
        &mut other_link,
        &mut other,
        "the other head got the daemon's goodbye",
        |a| a.detached() || a.should_quit(),
    );

    assert!(
        !typist.should_quit(),
        "the head that typed /restart does not leave"
    );
    assert!(
        !other.should_quit(),
        "a head that did not ask for the restart does not leave either: the daemon it is attached \
         to is being replaced, not ended"
    );
    assert_eq!(
        other.farewell(),
        None,
        "nothing ended this head, so there is no last words to print after the screen"
    );
    assert!(other.detached(), "the link is down, which is the wait");
    assert!(
        other.restarting(),
        "the handover is owed to every head on the daemon, not only the one that typed /restart"
    );
    assert!(
        typist.take_restart_handover().is_none() && other.take_restart_handover().is_none(),
        "neither head has seen the new daemon yet"
    );

    // The launcher's new daemon comes up on the same socket with the sessions the old one served
    // (`--session` and `--also-session`).
    server.shutdown();
    let (registry, server) = daemon_on(&path, &[TYPIST, ARTIFACTS]);

    wait_for_the_new_daemon(&mut typist_link, &mut typist, &path, TYPIST);
    wait_for_the_new_daemon(&mut other_link, &mut other, &path, ARTIFACTS);

    for (a, id) in [(&mut typist, TYPIST), (&mut other, ARTIFACTS)] {
        assert!(
            !a.should_quit(),
            "{id}: attached to the new daemon and staying"
        );
        assert_eq!(a.farewell(), None, "{id}: nothing ended it");
        assert_eq!(
            a.take_restart_handover().as_deref(),
            Some(id),
            "{id}: this head becomes the new binary on the session it was in"
        );
        assert_eq!(
            a.take_restart_handover(),
            None,
            "{id}: one handover per restart"
        );
    }

    drop(registry);
    server.shutdown();
    let _ = std::fs::remove_file(&path);
}

/// The daemon's own re-exec onto the installed build says `daemon updated to <build>`. A head that
/// never typed `/restart` must read that handover the same way: the link is going down and the head
/// comes back on its own session.
#[test]
fn a_daemons_reexec_handover_keeps_a_head_and_resumes_its_session() {
    let path = socket_path("reexec-handover");
    let (registry, server) = daemon_on(&path, &[ARTIFACTS]);

    let mut a = app();
    let mut link = Link::open(&path, ARTIFACTS, 0, "tui", "operator").expect("the head");
    tick_until(&mut link, &mut a, "the head seated", |a| {
        a.session_id() == ARTIFACTS
    });

    registry.close_for_restart_saying(bye::updated("v0.7.2+abcd"));

    tick_until(
        &mut link,
        &mut a,
        "the head got the daemon's handover goodbye",
        |a| a.detached() || a.should_quit(),
    );
    assert!(
        !a.should_quit(),
        "a handover onto another build is a pause the head survives"
    );
    assert_eq!(a.farewell(), None);
    assert!(a.detached());
    assert!(a.restarting(), "the handover is owed");

    server.shutdown();
    let (registry, server) = daemon_on(&path, &[ARTIFACTS]);

    wait_for_the_new_daemon(&mut link, &mut a, &path, ARTIFACTS);
    assert!(!a.should_quit());
    assert_eq!(
        a.take_restart_handover().as_deref(),
        Some(ARTIFACTS),
        "the head becomes the new binary on the session it was in"
    );

    drop(registry);
    server.shutdown();
    let _ = std::fs::remove_file(&path);
}

/// The boundary the two above rely on: a daemon going for good says `daemon shutting down`, and
/// that goodbye still ends a head. Only a goodbye that names the daemon being replaced is the wait.
#[test]
fn a_plain_stop_still_ends_a_head() {
    let path = socket_path("plain-stop");
    let (registry, server) = daemon_on(&path, &[ARTIFACTS]);

    let mut a = app();
    let mut link = Link::open(&path, ARTIFACTS, 0, "tui", "operator").expect("the head");
    tick_until(&mut link, &mut a, "the head seated", |a| {
        a.session_id() == ARTIFACTS
    });

    registry.close();

    tick_until(&mut link, &mut a, "the head got the stop's goodbye", |a| {
        a.should_quit() || a.detached()
    });
    assert!(a.should_quit(), "a plain stop is the daemon going for good");
    assert_eq!(a.farewell(), Some(bye::SHUTTING_DOWN));
    assert!(!a.restarting(), "no handover is owed on a plain stop");

    server.shutdown();
    let _ = std::fs::remove_file(&path);
}
