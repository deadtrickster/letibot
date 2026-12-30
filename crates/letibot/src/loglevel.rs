//! `letibot log-level <session|room> [LEVEL] [--persist]` - a running daemon's log level, moved
//! without a restart. The level belongs to the daemon's process, so this attaches to the daemon
//! and sends its own `/log-level` slash ([`letibot_harnessd::slash`]) rather than parsing it again.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use letibot_bridge::daemon;
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{Caps, ServerFrame};

const USAGE: &str = "\
letibot log-level session [LEVEL] [--persist]
letibot log-level room    [LEVEL] [--persist]
  A running daemon's log level, changed live and reported. The level is the daemon's process, not
  a session's, so this reaches the daemon itself - the same `/log-level` a head types - and the
  change takes effect on the next log line, with no restart.

  LEVEL    `warn` (the default: warnings and the once-per-life lines), `info` (those plus the
           idle pass's activity), or `debug` (those plus memwatch's readings and the
           large-allocation backtraces). Omit it to READ the current level and nothing is changed.
  --persist  also write the level to the file daemons read at start, so it survives a restart;
             without it the change lives until this daemon stops.

  session  the daemon serving this folder (its git toplevel, as the launcher resolves it)
  room     this box's room daemon - the `harnessd --room` that arbitrates the machine

  example:
    letibot log-level session            (what is this folder's daemon printing?)
    letibot log-level session debug      (make it loud, until it stops)
    letibot log-level session debug --persist
    letibot log-level room info";

pub fn run(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some((target, rest)) = args.split_first() else {
        eprintln!("letibot log-level: which daemon? `session` or `room`.\n{USAGE}");
        return ExitCode::FAILURE;
    };
    if target != "session" && target != "room" {
        eprintln!(
            "letibot log-level: `{target}` is not a daemon; it is `session` or `room`.\n{USAGE}"
        );
        return ExitCode::FAILURE;
    }
    // The level and `--persist` are the daemon's to parse, so they are passed through as typed;
    // only a flag that is not the daemon's is refused here, where the usage can be shown.
    for a in rest {
        if a.starts_with("--") && a != "--persist" {
            eprintln!("letibot log-level: no such flag: {a}\n{USAGE}");
            return ExitCode::FAILURE;
        }
    }
    let slash_line = if rest.is_empty() {
        "log-level".to_string()
    } else {
        format!("log-level {}", rest.join(" "))
    };
    let socket = if *target == "session" {
        session_socket()
    } else {
        room_daemon_socket()
    };
    let socket = match socket {
        Ok(s) => s,
        Err(why) => {
            eprintln!("letibot log-level: {why}");
            return ExitCode::FAILURE;
        }
    };
    match ask(&socket, &slash_line) {
        Ok(reply) => {
            println!("{reply}");
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("letibot log-level: {why}");
            ExitCode::FAILURE
        }
    }
}

/// The daemon serving this folder, as `bridge::daemon` resolves it - the same socket `letibot
/// where` names. A folder with no daemon has no socket to answer, and that is said rather than
/// started: changing a level is an act on something already running.
fn session_socket() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir()
        .map_err(|e| format!("there is no current directory to resolve a daemon from: {e}"))?;
    let d = daemon::resolve(&cwd)?;
    if !daemon::is_up(&d.socket) {
        return Err(format!(
            "no daemon is serving {} - start one with `letibot` in that folder, because a log \
             level is a fact of a running process",
            d.workspace.display()
        ));
    }
    Ok(d.socket)
}

/// The room daemon's own socket, not the room's: the coordinator binds both, and `/log-level` must
/// reach the arbiter's session through `daemon-<room name>`. Deriving the name the same way is the
/// coordinator's rule spelled twice, not a second rule.
fn room_daemon_socket() -> Result<PathBuf, String> {
    let room_socket = letibot_harnessd::room::socket_path()
        .ok_or_else(|| "this box has no data directory for the room socket".to_string())?;
    let named = room_socket
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "room.sock".to_string());
    let daemon_socket = room_socket.with_file_name(format!("daemon-{named}"));
    if !daemon::is_up(&daemon_socket) {
        return Err(format!(
            "no room daemon is listening on {} - start it with `letibot rooms start`, because a \
             log level is a fact of a running process",
            daemon_socket.display()
        ));
    }
    Ok(daemon_socket)
}

/// Attach, send the slash, and print the daemon's answer: the session's `SessionEvent::Warning`
/// with the echoed line and reply, the same frame a head draws. A bare attach (`since_seq = 0`)
/// gets a snapshot and no backlog (`hub.rs` `attach_as`), so no earlier reply is mistaken for it.
fn ask(socket: &Path, slash_line: &str) -> Result<String, String> {
    let (mut client, hello, mut reader) = HeadClient::attach(
        socket,
        "",
        0,
        "log-level",
        "letibot log-level",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .map_err(|e| {
        format!(
            "could not attach to {} ({e}) - is the daemon still running?",
            socket.display()
        )
    })?;
    match &hello {
        ServerFrame::Hello { .. } => {}
        ServerFrame::Bye { reason } => {
            return Err(format!(
                "the daemon would not seat this connection: {reason}"
            ));
        }
        other => {
            let _ = other;
            return Err("the daemon answered the attach with something other than a Hello".into());
        }
    }
    client
        .slash(0, slash_line)
        .map_err(|e| format!("the slash could not be sent: {e}"))?;
    // The reply is a Warning fanned out once the daemon's worker runs the command, so this waits
    // for it - the same wait any head waits through for its own slash. A daemon that stops closes
    // the socket and the read ends; a daemon mid-turn answers at the next boundary.
    let echo = format!("/{}", slash_line);
    loop {
        let frame = reader
            .read()
            .map_err(|e| format!("the daemon's answer could not be read: {e}"))?;
        match frame {
            ServerFrame::Event(env) => {
                if let SessionEvent::Warning { code, detail, .. } = env.event
                    && code.starts_with("slash")
                    && detail.starts_with(&echo)
                {
                    let _ = client.detach();
                    // The first line is the echoed command, which the reader already knows; the
                    // rest is the daemon's answer.
                    return Ok(match detail.split_once('\n') {
                        Some((_cmd, reply)) => reply.to_string(),
                        None => detail,
                    });
                }
            }
            ServerFrame::Rejected { reason, .. } => {
                let _ = client.detach();
                return Err(format!("the daemon refused the command: {reason}"));
            }
            ServerFrame::Bye { reason } => {
                return Err(format!("the daemon closed the connection: {reason}"));
            }
            _ => {}
        }
    }
}
