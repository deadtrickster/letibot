//! `letibot rooms` - the box's room coordinator (`harnessd --room`, docs/room.md). Bare it runs
//! the coordinator in the foreground; the verbs install and drive its socket activation, the
//! same ones `letibot browser` has.

use std::path::PathBuf;
use std::process::ExitCode;

use letibot_activation::control::{self, Verb};
use letibot_activation::state::{self, State};
use letibot_activation::{Manager, Spec};
use letibot_harnessd::room::{self as room, activation};
use letibot_room::client::Client;
use letibot_room::wire::PeeredBox;
use letibot_room::{Event, Request, Response, Seat, Speaker};

const USAGE: &str = "\
letibot rooms                  run the coordinator in the foreground (`harnessd --room`)
letibot rooms install          install socket activation: the coordinator starts on the first
                               connection to the room socket and stays up while it serves
letibot rooms uninstall        unload and remove the agent or units
letibot rooms start            run it now
letibot rooms stop             stop the running coordinator; activation keeps listening
letibot rooms restart          stop and start, running a rebuilt binary; sessions reconnect
letibot rooms off | on         disable or enable activation entirely
letibot rooms status           installed, activation, running (pid, binary, staleness), sessions,
                               peering: this box's beacon and each box's link, last heard and last error
letibot rooms logs             follow the log
  Without activation, `letibot --room` starts a detached coordinator under the lease, as before.";

/// Exit 0 when activation serves this box's room: the launcher then dials instead of spawning.
const IS_ON: &str = "is-on";

#[derive(Debug, PartialEq, Eq)]
enum Cmd {
    Help,
    Foreground,
    IsOn,
    Verb(Verb),
}

fn parse(args: &[String]) -> Result<Cmd, String> {
    match args {
        [] => Ok(Cmd::Foreground),
        [a] if a == "--help" || a == "-h" => Ok(Cmd::Help),
        [a] if a == IS_ON => Ok(Cmd::IsOn),
        [a] => Verb::parse(a)
            .map(Cmd::Verb)
            .ok_or_else(|| format!("no such argument: {a}")),
        [_, b, ..] => Err(format!("one verb at a time: {b}")),
    }
}

pub fn run(args: &[String]) -> ExitCode {
    let cmd = match parse(args) {
        Ok(Cmd::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(c) => c,
        Err(why) => {
            eprintln!("letibot rooms: {why}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match go(cmd) {
        Ok(code) => code,
        Err(why) => {
            eprintln!("letibot rooms: {why}");
            ExitCode::from(1)
        }
    }
}

struct Here {
    m: Manager,
    spec: Spec,
    home: PathBuf,
    uid: u32,
    socket: PathBuf,
}

fn here() -> Result<Here, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("no $HOME")?);
    let socket = room::socket_path().ok_or("this box has no data directory for the room socket")?;
    let m = Manager::native();
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let spec = activation::spec(&harnessd(), &socket, env(m), &home);
    Ok(Here {
        m,
        spec,
        home,
        uid,
        socket,
    })
}

fn go(cmd: Cmd) -> Result<ExitCode, String> {
    let h = here()?;
    match cmd {
        Cmd::Help => Ok(ExitCode::SUCCESS),
        Cmd::IsOn => {
            // The socket first: a coordinator that answers is the fact the launcher needs, and
            // the manager is asked only when it does not. Installed is read from the files.
            let installed = h.spec.files(h.m, &h.home).iter().all(|(p, _)| p.exists());
            if installed && answers(&h.socket, PING_BOUND) {
                return Ok(ExitCode::SUCCESS);
            }
            let st = control::status(h.m, &h.spec, &h.home, h.uid);
            if st.manager_silent {
                eprintln!(
                    "letibot rooms: the user manager did not answer within {}s and the room \
                     socket {} did not answer either",
                    letibot_activation::bounded::QUERY.as_secs(),
                    h.socket.display()
                );
            }
            Ok(if activation::launcher_spawns(activation::serves(&st)) {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            })
        }
        Cmd::Foreground => {
            let st = control::status(h.m, &h.spec, &h.home, h.uid);
            if activation::serves(&st) {
                return Err(activation::refusal(&h.socket, st.pid));
            }
            use std::os::unix::process::CommandExt;
            let e = std::process::Command::new(harnessd()).arg("--room").exec();
            Err(format!("{}: {e}", harnessd().display()))
        }
        Cmd::Verb(v) => verb_run(v, &h).map(|()| ExitCode::SUCCESS),
    }
}

const PING_BOUND: std::time::Duration = std::time::Duration::from_millis(1500);

/// A frame the coordinator answers before any `hello`, and answers with a `bye`: nothing is
/// registered, so asking leaves no presence behind.
const PING: &str = "{\"type\":\"rooms\"}\n";

/// Whether a coordinator reads `socket` and answers within `bound`.
fn answers(socket: &std::path::Path, bound: std::time::Duration) -> bool {
    use std::io::{BufRead, Write};
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(socket) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(bound));
    let _ = s.set_write_timeout(Some(bound));
    if s.write_all(PING.as_bytes()).is_err() {
        return false;
    }
    let mut line = String::new();
    matches!(std::io::BufReader::new(s).read_line(&mut line), Ok(n) if n > 0)
}

/// The coordinator binary: `harnessd` beside this one, resolved, so a rebuild in place is what
/// `restart` runs.
fn harnessd() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| "letibot".into());
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.with_file_name("harnessd")
}

/// What the agent's environment carries over from this shell, so the coordinator derives the
/// same socket, data and config paths. No API keys: those stay in `providers.toml`.
fn env(m: Manager) -> Vec<(String, String)> {
    let mut out = vec![("CUDA_VISIBLE_DEVICES".to_string(), String::new())];
    let mut keys = vec![
        room::SOCKET_ENV,
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "LETIBOT_ROOM_SHORT_DIR",
    ];
    if m == Manager::Launchd {
        keys.extend(["XDG_RUNTIME_DIR", "PATH"]);
    }
    out.extend(keys.into_iter().filter_map(|k| {
        std::env::var(k)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| (k.to_string(), v))
    }));
    out
}

/// A live coordinator that activation did not start, named by the lease. Installing over it
/// would leave two rooms on one name until it stopped.
fn stray(activated: Option<u32>) -> Option<letibot_room::Holder> {
    let lease = letibot_room::CoordinatorLease::new(room::lease_path()?);
    lease
        .read()
        .filter(|l| letibot_room::lease::pid_alive(l.pid) && Some(l.pid) != activated)
}

fn verb_run(verb: Verb, h: &Here) -> Result<(), String> {
    let (m, spec, home, uid) = (h.m, &h.spec, &h.home, h.uid);
    if verb == Verb::Status {
        print_status(h);
        return Ok(());
    }
    if verb == Verb::Install {
        let st = control::status(m, spec, home, uid);
        if let Some(l) = stray(st.pid) {
            return Err(format!(
                "a coordinator not under activation runs as pid {} ({}); `letibot --room --stop` \
                 it first, then install",
                l.pid, l.owner
            ));
        }
        if !harnessd().is_file() {
            return Err(format!("no harnessd at {}", harnessd().display()));
        }
        // The socket path is baked into the unit and the manager binds it on first dial: a data
        // dir too deep for `sun_path` puts it in a short directory, which has to be there (mode
        // 0700, the user's own) before the manager binds into it.
        if let Some(dir) = h.socket.parent() {
            letibot_room::ensure_room_dir(dir)?;
        }
        control::execute(&control::plan(verb, m, spec, home, uid))?;
        eprintln!(
            "letibot rooms: installed; the coordinator starts on the first connection to {}",
            h.socket.display()
        );
        eprintln!(
            "  the agent does not inherit this shell's keys: the tie-breaker's key must be in \
             ~/.config/letibot/providers.toml"
        );
        return Ok(());
    }
    if !control::status(m, spec, home, uid).installed {
        return Err("not installed: `letibot rooms install` first".into());
    }
    let before = control::status(m, spec, home, uid).pid;
    control::execute(&control::plan(verb, m, spec, home, uid))?;
    if verb == Verb::Stop
        && let Some(p) = before
    {
        // `launchctl kill` returns at once; a `start` right after must find it gone.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state::alive(p) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    if verb != Verb::Logs {
        let st = control::status(m, spec, home, uid);
        eprintln!(
            "letibot rooms: activation {}, {}",
            if st.on { "on" } else { "off" },
            st.pid
                .map_or("not running".to_string(), |p| format!("running as pid {p}"))
        );
    }
    Ok(())
}

fn print_status(h: &Here) {
    let (m, spec, home, uid) = (h.m, &h.spec, &h.home, h.uid);
    let st = control::status(m, spec, home, uid);
    let now = state::now();
    let ago = |t: u64| crate::browser::ago(now.saturating_sub(t));
    let mut out = Vec::new();
    let mut row = |k: &str, v: String| out.push(format!("{k:<11} {v}"));
    if !st.installed {
        row("installed", "no - `letibot rooms install`".into());
    } else {
        let names: Vec<String> = spec
            .files(m, home)
            .iter()
            .map(|(p, _)| p.display().to_string())
            .collect();
        row("installed", format!("yes, {}", names.join(", ")));
        for s in &st.stale {
            row(
                "",
                format!("stale: {s} - `letibot rooms install` rewrites it"),
            );
        }
        row(
            "activation",
            if st.on {
                "on".into()
            } else {
                "off - `letibot rooms on`".into()
            },
        );
    }
    let note_path = activation::state_path(&h.socket);
    let note_text = std::fs::read_to_string(&note_path).unwrap_or_default();
    let note = State::parse(&note_text).filter(|s| state::alive(s.pid));
    // The lease names a coordinator activation did not start, too.
    let pid = st.pid.or(note.as_ref().map(|s| s.pid));
    match pid {
        None if st.on => row("running", "no; the next connection starts it".into()),
        None => row("running", "no".into()),
        Some(pid) => match note.filter(|s| s.pid == pid) {
            None => row("running", format!("pid {pid}")),
            Some(s) => {
                row(
                    "running",
                    format!("pid {pid}, {}, started {}", s.exe.display(), ago(s.started)),
                );
                if s.stale() {
                    let built = state::mtime(&s.exe).unwrap_or(now);
                    row(
                        "",
                        format!(
                            "STALE: the binary was rebuilt {} - `letibot rooms restart` runs it",
                            ago(built)
                        ),
                    );
                } else {
                    row(
                        "",
                        format!("binary built {}, the one running", ago(s.exe_mtime)),
                    );
                }
                if let Some(n) = activation::read_sessions(&note_text) {
                    row("sessions", format!("{n} connected"));
                }
                if st.pid.is_none() && st.on {
                    row("", "not started by activation".into());
                }
            }
        },
    }
    let me = harnessd();
    let built = state::mtime(&me).map_or("?".into(), ago);
    row("this", format!("{} (built {built})", me.display()));
    row("socket", h.socket.display().to_string());
    row(
        "log",
        match m {
            Manager::Launchd if st.installed => spec.log.display().to_string(),
            Manager::Systemd if st.installed => format!("journalctl --user -u {}", spec.unit),
            _ => "`letibot --room` logs to ~/logs/<room>.log".into(),
        },
    );
    if pid.is_some() {
        for line in peering_status(&h.socket, now) {
            out.push(line);
        }
    }
    println!("{}", out.join("\n"));
}

/// What this box's peering is doing, asked of the running coordinator: its own beacon and one row
/// per box it knows of, so a link that is away and why is visible without reading a log.
fn peering_status(socket: &std::path::Path, now_secs: u64) -> Vec<String> {
    let wake: letibot_room::client::Wake = std::sync::Arc::new(|_: &Event| {});
    let client = match Client::connect_as(
        socket,
        Speaker::top_level("letibot-rooms-status"),
        String::new(),
        Seat::External,
        wake,
    ) {
        Ok(client) => client,
        Err(e) => return vec![format!("{:<11} {e}", "peering")],
    };
    match client.request(&Request::Mesh) {
        Ok(Response::Mesh {
            peering,
            boxes,
            beacon_ok,
            beacon_error,
        }) => mesh_lines(now_secs, peering, &boxes, beacon_ok, &beacon_error),
        Ok(other) => vec![format!("{:<11} unexpected answer: {other:?}", "peering")],
        Err(e) => vec![format!("{:<11} {e}", "peering")],
    }
}

/// The rows [`peering_status`] prints, split out so the words are testable without a coordinator.
fn mesh_lines(
    now_secs: u64,
    peering: bool,
    boxes: &[PeeredBox],
    beacon_ok: bool,
    beacon_error: &str,
) -> Vec<String> {
    let line = |k: &str, v: String| format!("{k:<11} {v}");
    if !peering {
        return vec![line("peering", "off - this box has no cookie".into())];
    }
    let mut out = vec![line(
        "beacon",
        if beacon_ok {
            "ok".into()
        } else if beacon_error.is_empty() {
            "failing".into()
        } else {
            format!("failing - {beacon_error}")
        },
    )];
    let mut rows = boxes.to_vec();
    rows.sort_by(|a, b| a.host.cmp(&b.host));
    for peer in rows {
        let heard = crate::browser::ago(now_secs.saturating_sub(peer.last_heard_ms / 1000));
        let state = if peer.up {
            format!("linked, last heard {heard} ({})", peer.addr)
        } else if peer.last_error.is_empty() {
            format!("away, last heard {heard} ({})", peer.addr)
        } else {
            format!(
                "away, last heard {heard} ({}) - {}",
                peer.addr, peer.last_error
            )
        };
        out.push(line(&format!("box {}", peer.host), state));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn arguments_parse_to_one_command() {
        assert_eq!(parse(&a(&[])), Ok(Cmd::Foreground));
        assert_eq!(parse(&a(&["-h"])), Ok(Cmd::Help));
        assert_eq!(parse(&a(&["is-on"])), Ok(Cmd::IsOn));
        for (w, v) in Verb::ALL {
            assert_eq!(parse(&a(&[w])), Ok(Cmd::Verb(*v)));
        }
        assert!(parse(&a(&["start", "stop"])).is_err());
        assert!(parse(&a(&["launch"])).unwrap_err().contains("no such"));
    }

    #[test]
    fn the_usage_names_every_verb() {
        for (w, _) in Verb::ALL {
            assert!(
                USAGE.contains(&format!("rooms {w}")) || USAGE.contains(&format!("| {w}")),
                "{w}"
            );
        }
    }

    #[test]
    fn the_agent_gets_no_api_key() {
        for (k, _) in env(Manager::Launchd) {
            assert!(!k.ends_with("_API_KEY"), "{k}");
        }
    }

    #[test]
    fn status_rows_show_a_boxes_error_and_then_ok() {
        let now = 1_000_000u64;
        let away = PeeredBox {
            host: "mac1".into(),
            addr: "10.0.0.5:47100".into(),
            up: false,
            last_heard_ms: (now - 120) * 1000,
            last_error: "No route to host (os error 65)".into(),
        };
        let text = mesh_lines(now, true, &[away], false, "eh").join("\n");
        assert!(text.contains("box mac1"), "{text}");
        assert!(text.contains("away"), "{text}");
        assert!(text.contains("No route to host"), "{text}");
        assert!(text.contains("min ago"), "{text}");
        assert!(
            text.contains("beacon") && text.contains("failing"),
            "{text}"
        );

        let back = PeeredBox {
            host: "mac1".into(),
            addr: "10.0.0.5:47100".into(),
            up: true,
            last_heard_ms: now * 1000,
            last_error: String::new(),
        };
        let text = mesh_lines(now, true, &[back], true, "").join("\n");
        assert!(text.contains("box mac1"), "{text}");
        assert!(text.contains("linked"), "{text}");
        assert!(!text.contains("No route"), "{text}");
        assert!(text.contains("beacon") && text.contains("ok"), "{text}");
    }
}
