//! WHO stopped a session travels with the act, from the door that took it.
//!
//! It used to be read back out of the request id: the prefix before the first `-` was taken as the
//! head's KIND, and `tui`/`remote`/`acp`/`editor` meant a person. `Client::next_id` mints
//! `"{head_id}-{n}"` and the hub mints the head id as `h<n>`, so every id a real head sends is
//! `h1-7` - which named no door at all, and every person's interrupt read as "a door that did not
//! say who". These tests drive a REAL `HeadClient`, so the ids are the ones production produces, and
//! they assert the cause the daemon's queue actually holds.

use std::path::PathBuf;
use std::sync::Arc;

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::hub::{CommandKind, Hub};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::server::{ServerHandle, serve};
use letibot_sessionlog::stop::StopCause;
use letibot_sessionlog::testing::wait_for;

fn socket_path(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-stop-cause-{tag}-{}-{n}.sock",
        std::process::id()
    ))
}

fn start(tag: &str) -> (Arc<Hub>, ServerHandle, PathBuf) {
    let socket = socket_path(tag);
    let hub = Hub::new("s");
    let server = serve(hub.clone(), &socket).expect("bind");
    (hub, server, socket)
}

/// One interrupt sent by a real head of `kind`, and the command the daemon queued for it: the id the
/// client minted, and the cause the door stated.
fn interrupt_from(tag: &str, kind: &str) -> (String, CommandKind) {
    let (hub, _server, socket) = start(tag);
    let (mut head, _hello, _reader) =
        HeadClient::attach(&socket, "s", 0, kind, "whoever", Caps::default()).expect("attach");
    let id = head.interrupt(0, "stop this").expect("send");
    let cmd = wait_for("the daemon to queue the interrupt", || {
        hub.try_steering_command()
    });
    (id, cmd.kind)
}

/// The launcher's own interrupt, under its reserved identity: the daemon is going away, so the
/// children stop with the daemon's word and not with a person's.
#[test]
fn a_persons_esc_reaches_the_queue_as_a_persons_act() {
    let (id, kind) = interrupt_from("person", "tui");
    // The id is the REAL shape: `h<n>` from the hub, then the client's counter. Nothing here is
    // `tui-1`, which is what the old reader was written against and what production never sends.
    assert_eq!(id, "h1-1", "the head's own id is the hub's, not its kind's");
    match kind {
        CommandKind::Interrupt { by, .. } => {
            assert_eq!(
                by,
                StopCause::Person,
                "a person's own head is a person's act, whatever the id looks like"
            );
        }
        other => panic!("{other:?}"),
    }
}

/// A head whose kind is not one an operator attaches as: a program, so the stop says nobody rather
/// than naming a hand that was not there. It is still FINAL - refusing a resume is the safe way to
/// be wrong - which is the row's to say, not this door's.
#[test]
fn a_programs_esc_reaches_the_queue_as_nobodys_act() {
    let (id, kind) = interrupt_from("program", "flowy");
    assert_eq!(id, "h1-1", "the id shape is the same for every head");
    match kind {
        CommandKind::Interrupt { by, .. } => assert_eq!(
            by,
            StopCause::Unsaid,
            "a program's connection is not a person's, and the cause says so"
        ),
        other => panic!("{other:?}"),
    }
}

/// A BRIDGE's head is the operator's on the socket and not a person (R535's rule, the same one its
/// `!` lines and its mode consent read): its Esc-Esc is nobody's act, which is final - so a child it
/// stops is not resumed - and does not name a hand that was not at a keyboard.
#[test]
fn a_bridges_esc_reaches_the_queue_as_nobodys_act() {
    for heading in ["remote", "editor"] {
        let (_id, kind) = interrupt_from(heading, heading);
        match kind {
            CommandKind::Interrupt { by, .. } => assert_eq!(
                by,
                StopCause::Unsaid,
                "a `{heading}` head is a seat's program, not a person at a keyboard"
            ),
            other => panic!("{other:?}"),
        }
    }
}

/// The editors' agent (`acp`) IS a person at a keyboard, as the terminal's is.
#[test]
fn an_editors_agent_reaches_the_queue_as_a_persons_act() {
    let (_id, kind) = interrupt_from("acp", "acp");
    match kind {
        CommandKind::Interrupt { by, .. } => assert_eq!(by, StopCause::Person),
        other => panic!("{other:?}"),
    }
}

/// The launcher's stop, which interrupts every turn before its SIGTERM: the daemon's own going, so
/// the children it stops stay resumable. Its connection attaches under `STOP_FORCE_OPENER` as
/// `letibot-tui --interrupt-all`, and the door reads the identity rather than the kind.
#[test]
fn the_launchers_interrupt_is_the_daemons_own_going() {
    let (hub, _server, socket) = start("launcher");
    let (mut head, _hello, _reader) = HeadClient::attach(
        &socket,
        "s",
        0,
        "tui",
        letibot_sessionlog::registry::STOP_FORCE_OPENER,
        Caps::default(),
    )
    .expect("attach");
    head.interrupt(0, "the daemon is stopping").expect("send");
    let cmd = wait_for("the daemon to queue the interrupt", || {
        hub.try_steering_command()
    });
    match cmd.kind {
        CommandKind::Interrupt { by, .. } => {
            assert_eq!(
                by,
                StopCause::DaemonStop,
                "the launcher is stopping the daemon, not a person a child"
            );
            // And the daemon's own word is not final, which is what leaves the child resumable.
            assert!(
                !matches!(
                    by,
                    StopCause::Person
                        | StopCause::Parent
                        | StopCause::Ancestor(_)
                        | StopCause::JobsKilled
                        | StopCause::Unsaid
                ),
                "a daemon's stop is not an act anybody asked for"
            );
        }
        other => panic!("{other:?}"),
    }
}
