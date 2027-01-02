//! `letibot-tui` as a function, so more than one binary can be it: the head is the role a person meets and the one
//! a substitute speaks for. The launcher hands it a socket, an identity and at most a session to resume or a title,
//! and everything else it learns from the daemon.

//! The TUI head.
//!
//! ```text
//!   letibot-tui                        attach to $XDG_RUNTIME_DIR/harnessd.sock
//!   letibot-tui --socket PATH          attach to a specific daemon
//!   letibot-tui --since SEQ            resume rather than take a snapshot
//!   letibot-tui --replay FILE.jsonl    render a recorded event log, no daemon
//!   letibot-tui --demo                 render the built-in recorded session
//!   letibot-tui --no-tty               render one frame to stdout and exit
//! ```
//!
//! `--replay` and `--demo` need no daemon, model or socket, so the whole head is buildable against a recorded log.

use std::io::BufRead;
use std::time::{Duration, Instant};

use letibot_metrics::now_ms;
use letibot_sessionlog::client::{ClientError, HeadClient, Inbound, pump};
use letibot_sessionlog::event::Envelope;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::server::default_socket_path;
use letibot_sessionlog::{SessionBrief, SessionEvent, testing};

use crate::app::App;
use crate::driver::{Link, RestartExec, exec_head};
use crate::ui::render::{Budget, RenderConfig};
use rano::term::Terminal;

struct Args {
    socket: std::path::PathBuf,
    session: String,
    /// A session to resume out of the store and switch to, once attached.
    resume: String,
    /// A session to create and switch to, once attached. `Some("")` is an untitled
    /// one - distinct from `None`, which is "do not make one".
    new_session: Option<String>,
    since: u64,
    replay: Option<String>,
    demo: bool,
    no_tty: bool,
    budget: Budget,
    /// The name this head draws as: `$USER`, and no flag - nothing ever passed another.
    identity: String,
    /// Headless shutdown helper: interrupt every session whose turn is running,
    /// wait for the turns to end, exit. `letibot --stop --force` runs this
    /// before it pkills.
    interrupt_all: bool,
    list_sessions: bool,
    /// Print the version and exit: an installer has to be able to prove the binary it just copied runs, and the
    /// cheapest proof is a question answered without a socket, a model or a store.
    version: bool,
    /// `-h`/`--help`: print the usage and exit 0, so a wrapper can tell a help request from a typo.
    help: bool,
    /// What the interrupt is recorded as (`--reason`): the command that sent it, so a plain
    /// `letibot --stop` is not written into the transcript as a forced one.
    reason: String,
    /// Answer "is there a daemon here, and does it speak this build's protocol" and
    /// exit. No screen, no snapshot, no frame - see [`probe`].
    probe: bool,
    /// `--models NAME`: the daemon's own `/models NAME`, its answer, and exit. A one-shot
    /// like `--interrupt-all`, because a script that moves a session's model has no screen.
    models: Option<String>,
}

/// `args` is a parameter, and that is the point of the move: the first version left `parse()` reading the process's
/// own arguments, so `run(args)` received them and then ignored them.
fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        socket: default_socket_path(),
        session: String::new(),
        resume: String::new(),
        new_session: None,
        since: 0,
        replay: None,
        demo: false,
        no_tty: false,
        budget: Budget::default(),
        identity: std::env::var("USER").unwrap_or_else(|_| "operator".into()),
        interrupt_all: false,
        list_sessions: false,
        version: false,
        help: false,
        reason: "letibot-tui --interrupt-all".into(),
        probe: false,
        models: None,
    };
    let mut it = args.iter().cloned();
    while let Some(arg) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        // The table is the parser's list: a removed flag is refused by name with its
        // replacement, and one this head never read is not read now either.
        if let Some((name, why)) = REMOVED.iter().find(|(n, _)| *n == arg) {
            return Err(format!("{name} is not a flag any more: {why}"));
        }
        if find(&arg).is_none() {
            return Err(format!("unknown argument {arg}\n\n{}", usage()));
        }
        match arg.as_str() {
            "--socket" => a.socket = next()?.into(),
            "--session" => a.session = next()?,
            "--resume" => a.resume = next()?,
            "--new-session" => a.new_session = Some(next()?),
            "--since" => a.since = next()?.parse().map_err(|e| format!("--since: {e}"))?,
            "--replay" => a.replay = Some(next()?),
            "--demo" => a.demo = true,
            "--no-tty" => a.no_tty = true,
            "--probe" => a.probe = true,
            "--interrupt-all" => a.interrupt_all = true,
            // Print this daemon's live sessions, one per line, and exit. For
            // `letibot --ls`, which draws the byobu-shaped view across folders.
            "--list-sessions" => a.list_sessions = true,
            // The name is the whole of the flag: a daemon sent a bare `/models` answers a
            // LISTING, which is not a switch, so an empty one never reaches the socket.
            "--models" => {
                let name = next()?;
                if name.trim().is_empty() {
                    return Err("--models: the name is empty".into());
                }
                a.models = Some(name)
            }
            "--reason" => a.reason = next()?,
            "-V" | "--version" => a.version = true,
            "-h" | "--help" => a.help = true,
            other => return Err(format!("unknown argument {other}\n\n{}", usage())),
        }
    }
    Ok(a)
}

/// One flag: its spellings, the placeholder for the word it consumes, and its help line.
struct Flag {
    names: &'static [&'static str],
    value: Option<&'static str>,
    about: &'static str,
}

/// Every flag this head parses, in one table the help is generated from, so the help cannot
/// offer a flag the parser refuses, or omit one it reads.
const FLAGS: &[Flag] = &[
    Flag {
        names: &["--socket"],
        value: Some("PATH"),
        about: "the daemon's socket (default: this folder's)",
    },
    Flag {
        names: &["--session"],
        value: Some("ID"),
        about: "attach to that session instead of the daemon's own",
    },
    Flag {
        names: &["--resume"],
        value: Some("ID"),
        about: "resume it out of the store and switch to it",
    },
    Flag {
        names: &["--new-session"],
        value: Some("TITLE"),
        about: "create a session and switch to it",
    },
    Flag {
        names: &["--since"],
        value: Some("SEQ"),
        about: "replay from that row",
    },
    Flag {
        names: &["--replay"],
        value: Some("FILE"),
        about: "draw a recorded envelope file, no daemon",
    },
    Flag {
        names: &["--demo"],
        value: None,
        about: "draw the fixture: no daemon, no store",
    },
    Flag {
        names: &["--no-tty"],
        value: None,
        about: "write no escape sequences and no final id",
    },
    Flag {
        names: &["--probe"],
        value: None,
        about: "answer whether a daemon is here, and exit",
    },
    Flag {
        names: &["--interrupt-all"],
        value: None,
        about: "interrupt every running turn, wait, exit (`--stop --force`)",
    },
    Flag {
        names: &["--reason"],
        value: Some("TEXT"),
        about: "what `--interrupt-all` records the interrupt as",
    },
    Flag {
        names: &["--list-sessions"],
        value: None,
        about: "this daemon's live sessions, one per line, and exit",
    },
    Flag {
        names: &["--models"],
        value: Some("NAME"),
        about: "the daemon's `/models NAME`, its answer, and exit",
    },
    Flag {
        names: &["-V", "--version"],
        value: None,
        about: "the version, for an installer",
    },
    Flag {
        names: &["-h", "--help"],
        value: None,
        about: "this page",
    },
];

/// Flags `--help` no longer offers, and what replaced them. A removed flag is refused by NAME: a
/// flag read as a prompt is a turn answering something nobody asked.
const REMOVED: &[(&str, &str)] = &[
    ("--identity", "the head draws as $USER"),
    ("--body-lines", "nothing to set - a body is 40 lines"),
    ("--reasoning-lines", "nothing to set - a thought is 8 lines"),
    ("--wait", "nothing to set - --interrupt-all waits 30s"),
    (
        "--theme-template",
        "copy ~/.config/letibot/themes/NAME.toml from a box you like",
    ),
];

/// The row for a spelling, if this head reads it.
fn find(name: &str) -> Option<&'static Flag> {
    FLAGS.iter().find(|f| f.names.contains(&name))
}

fn usage() -> String {
    let mut out = String::from(
        "letibot-tui — the head: the terminal interface, attached to a daemon.\n\nEVERY FLAG:\n",
    );
    let width = FLAGS
        .iter()
        .map(|f| {
            let mut l = f.names.join(", ");
            if let Some(v) = f.value {
                l.push(' ');
                l.push_str(v);
            }
            l.chars().count()
        })
        .max()
        .unwrap_or(20)
        + 2;
    for f in FLAGS {
        let mut label = f.names.join(", ");
        if let Some(v) = f.value {
            label.push(' ');
            label.push_str(v);
        }
        out.push_str(&format!("  {:width$}{}\n", label, f.about, width = width));
    }
    out.push_str("\nREMOVED IN THIS RELEASE — refused by name, with what replaced each\n");
    for (name, why) in REMOVED {
        out.push_str(&format!("  {name}: {why}\n"));
    }
    out
}

/// Run the head over `args`, returning the process exit code. `args` is what followed the program name, so the
/// launcher and `letibot tui` arrive here identically.
pub fn run(args: &[String]) -> i32 {
    run_with(args, None)
}

/// [`run`], with a reader of the other daemons' packages for the sessions list.
pub fn run_with(args: &[String], fleet: Option<letibot_sessionlog::FleetReader>) -> i32 {
    // The head renders a document's pages in its own process - a page is drawn here, unlike a model's
    // copy of it, which the daemon renders - so the renderer is registered before any frame.
    letibot_plugins_rano::pdf::install();
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if args.help {
        println!("{}", usage());
        return 0;
    }
    let cfg = RenderConfig {
        budget: args.budget,
        // Whether the terminal draws exact colours is the one thing here the environment answers:
        // the severity table's orange needs one, and a terminal that says nothing keeps the slots.
        exact: rano::style::Palette::detected(false).is_exact(),
        ..RenderConfig::default()
    };

    if args.demo || args.replay.is_some() {
        replay(&args, cfg);
        return 0;
    }

    if args.version {
        println!("letibot-tui {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    if args.list_sessions {
        if let Err(e) = list_sessions(&args) {
            eprintln!("letibot-tui: {e}");
            return 1;
        }
        return 0;
    }
    if args.interrupt_all {
        if let Err(e) = interrupt_all(&args) {
            eprintln!("letibot-tui: {e}");
            return 1;
        }
        return 0;
    }

    if let Some(name) = args.models.as_deref() {
        return models(&args, name, &mut std::io::stdout(), &mut std::io::stderr());
    }

    if args.probe {
        return probe(&args);
    }

    // The id, on stdout, as the last thing this head says: the launcher execs the head, so this stream is the
    // launcher's, and it is the one place an exit can leave something for the next command to read.
    match live(&args, cfg, fleet) {
        Ok(served) => {
            if !args.no_tty
                && let Err(e) = print_exit_session(&mut std::io::stdout(), &served)
            {
                eprintln!("letibot-tui: {e}");
                return 1;
            }
            0
        }
        Err(e) => {
            eprintln!("letibot-tui: {e}");
            1
        }
    }
}

/// The id this head was serving, as the one line an exit leaves on stdout. The head prints it because the launcher
/// execs it, so a head's stdout is the terminal the person is sitting at, where the daemon's is not.
fn print_exit_session<W: std::io::Write>(out: &mut W, served: &str) -> std::io::Result<()> {
    if served.is_empty() {
        return Ok(());
    }
    writeln!(out, "{served}")
}

/// How long the head waits for the daemon's `Hello` before giving up: the `Hello` carries the whole snapshot, so
/// this allows for a big session on a busy daemon, and it is bounded because a daemon that accepted a connection
/// and never answered is what the person gets stuck on.
const ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Is there a daemon here, and can this build attach to it? `0` when there is and it answers, `1` when there is and
/// it refuses, `2` when there is not, and a version skew is not a refusal from a current daemon.
fn probe(args: &Args) -> i32 {
    match HeadClient::attach(
        &args.socket,
        &args.session,
        0,
        "probe",
        &args.identity,
        Caps::drawing_rows(),
    ) {
        Ok((mut client, _hello, _reader)) => {
            let _ = client.detach();
            0
        }
        Err(ClientError::Refused(reason)) => {
            // The same line `live` prints, because the launcher greps for it.
            eprintln!("letibot-tui: the daemon refused the attach: {reason}");
            1
        }
        // A daemon that is here and cannot be talked to is exit 1 and not 2: the launcher reads 2 as *no daemon* and
        // starts one, which unlinks the socket of the daemon that is there, which is the hazard the probe exists for.
        Err(e @ ClientError::Protocol(_)) => {
            eprintln!("letibot-tui: {e}");
            1
        }
        Err(e) => {
            eprintln!("letibot-tui: {e}");
            2
        }
    }
}

/// Render a recorded log. No daemon, no model, no socket.
fn replay(args: &Args, cfg: RenderConfig) {
    let mut app = App::new(cfg);
    app.load_prefs();
    // The same warming a live head does: a replay a person reads is a head with a loop too.
    app.preload_layers.set(!args.no_tty);
    app.warm_plugin_layers();
    let envelopes: Vec<Envelope> = if args.demo {
        testing::recorded_session()
            .into_iter()
            .enumerate()
            .map(|(i, event)| Envelope {
                session_id: "demo".into(),
                seq: i as u64 + 1,
                ts: 0,
                event,
            })
            .collect()
    } else {
        let path = args.replay.as_ref().unwrap();
        let f = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("letibot-tui: {path}: {e}");
                std::process::exit(1);
            }
        };
        std::io::BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Envelope>(&l).ok())
            .collect()
    };

    let term = if args.no_tty {
        Err(())
    } else {
        Terminal::enter_with(any_motion()).map_err(|_| ())
    };
    match term {
        Err(()) => {
            for env in envelopes {
                app.apply(ServerFrame::Event(env));
            }
            if args.demo {
                for (id, item) in testing::recorded_items() {
                    app.record_item(&id, item);
                }
            }
            for line in app.screen(100, 40) {
                println!("{line}");
            }
        }
        Ok(term) => {
            set_features(&mut app, term.features());
            // Paced, so the demo shows the streaming behaviour rather than the
            // finished document. `LETIBOT_REPLAY_REALTIME=1` keeps the log's own gaps
            // instead, and the head paces text as a live one does.
            let realtime = std::env::var("LETIBOT_REPLAY_REALTIME").is_ok_and(|v| v == "1");
            app.stream_smoothing =
                realtime && std::env::var("LETIBOT_TUI_SMOOTH").map_or(true, |v| v != "0");
            let first_ts = envelopes.first().map_or(0, |e| e.ts);
            let began = now_ms();
            for env in envelopes {
                // Whoever started this head to look at a log may have died looking at it: leave
                // rather than paint the rest of the log for nobody.
                if terminal_is_gone(&term) {
                    return;
                }
                while realtime && now_ms().saturating_sub(began) < env.ts.saturating_sub(first_ts) {
                    // The log's clock can hold this wait for minutes, and a frame per pace is a
                    // core spent on a terminal nobody is reading.
                    if terminal_is_gone(&term) {
                        return;
                    }
                    app.tick(now_ms());
                    let (w, h) = term.size();
                    term.draw_with_cursor(&app.screen(w, h), app.cursor());
                    std::thread::sleep(Duration::from_millis(crate::stream_pace::PACE_MS));
                }
                if realtime {
                    // The log's clock is the schedule: the wait above draws and reads nothing
                    // per frame, so a fast stream does not fall behind it.
                    app.tick(now_ms());
                    app.apply(ServerFrame::Event(env));
                    continue;
                }
                app.apply(ServerFrame::Event(env));
                let (w, h) = term.size();
                if app.take_repaint() {
                    term.invalidate();
                }
                let frame = app.screen(w, h);
                term.draw_with_cursor(&frame, app.cursor());
                outside_the_frame(&term, &mut app);
                for k in read_routed(&term, &mut app).0 {
                    if app.key(k).is_some() {
                        break;
                    }
                }
                if app.should_quit() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            if args.demo {
                for (id, item) in testing::recorded_items() {
                    app.record_item(&id, item);
                }
            }
            loop {
                // The log is drawn and this is the loop an orphaned head never leaves: it has no
                // sleep in it, because a read is supposed to be what paces it, and a hung-up
                // terminal answers a read at once. One pass of this is a full frame rendered.
                if terminal_is_gone(&term) {
                    return;
                }
                // The composer's double-tap windows are measured against a clock
                // the head is told about, so a replay that never tells it one has
                // an Esc from ten minutes ago still armed.
                app.tick(now_ms());
                let (w, h) = term.size();
                if app.take_repaint() {
                    term.invalidate();
                }
                let frame = app.screen(w, h);
                term.draw_with_cursor(&frame, app.cursor());
                outside_the_frame(&term, &mut app);
                for k in read_routed(&term, &mut app).0 {
                    app.key(k);
                }
                if app.should_quit() {
                    return;
                }
            }
        }
    }
}

/// This daemon's sessions, one TSV line each, for `--ls`. It reuses `discover`, which learns the ids from the
/// daemon's refusal of a bogus one, so no session id is needed from the caller.
fn list_sessions(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let held = discover(&args.socket)?;
    let Some(first) = held.first() else {
        return Ok(());
    };
    let (mut client, _hello, reader) = HeadClient::attach(
        &args.socket,
        first,
        u64::MAX,
        "remote",
        "ls",
        Caps::drawing_rows(),
    )?;
    let (tx, rx) = std::sync::mpsc::channel();
    let pump_thread = std::thread::spawn(move || pump(reader, tx));
    let out = ask_sessions(&mut client, &rx, Instant::now() + Duration::from_secs(5));
    let _ = client.detach();
    let _ = pump_thread.join();
    for s in out? {
        // id, title, live, running, heads, rows, model
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            s.session_id,
            one_line(&s.title),
            s.live,
            s.status.running,
            s.status.heads,
            s.status.items,
            if s.status.model.is_empty() {
                "-"
            } else {
                &s.status.model
            },
        );
    }
    Ok(())
}

/// A session title as one TSV field: a title is the first words of a prompt, so it can hold tabs and newlines, and
/// a reader splitting on tabs would see one title as three columns.
fn one_line(title: &str) -> String {
    if title.trim().is_empty() {
        return "-".into();
    }
    let flat: String = title
        .chars()
        .map(|c| if c.is_control() || c == '\t' { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 60 {
        flat.chars().take(59).collect::<String>() + "…"
    } else {
        flat
    }
}

/// How long `--interrupt-all` waits for the turns to end. A constant, not a flag: nothing passed
/// one, and the operator quits a session in tens of seconds or not at all.
const INTERRUPT_WAIT: Duration = Duration::from_secs(30);

/// `--interrupt-all`: [`interrupt_turns`], said on stdout the way `scripts/letibot` has
/// always read it.
fn interrupt_all(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    match interrupt_turns(&args.socket, INTERRUPT_WAIT, &args.reason, |id| {
        println!("  {id} · interrupted")
    })? {
        Interrupted::NoSessions => println!("the daemon holds no sessions"),
        Interrupted::NoneRunning => println!("no turns in flight"),
        Interrupted::Ended(_) => println!("all turns stopped"),
    }
    Ok(())
}

/// How long a `/models NAME` sent from the command line may take: the daemon rewrites
/// `providers.toml` and may have to ask a provider about its key, and neither is this head's
/// clock to measure.
const MODELS_WAIT: Duration = Duration::from_secs(30);

/// What the daemon said to a `/models NAME` this head sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    /// The verb's answer, in the daemon's own words.
    pub said: String,
    /// Whether the switch was made: the event's code, never a reading of the prose.
    pub ok: bool,
}

/// `--models NAME`: a one-shot in `--interrupt-all`'s shape. The daemon's own sentence is
/// stdout's and a refusal is stderr's, so a script reads an answer or nothing.
fn models<W: std::io::Write, E: std::io::Write>(
    args: &Args,
    name: &str,
    out: &mut W,
    err: &mut E,
) -> i32 {
    // `--resume` first: it names a session out of the store, and it is the one the caller
    // asked about when both flags are there.
    let session = if args.resume.is_empty() {
        args.session.as_str()
    } else {
        args.resume.as_str()
    };
    match switch_model(&args.socket, session, name, MODELS_WAIT) {
        Ok(Switched { said, ok: true }) => {
            let _ = writeln!(out, "{said}");
            0
        }
        Ok(Switched { said, ok: false }) => {
            let _ = writeln!(err, "{said}");
            1
        }
        Err(e) => {
            let _ = writeln!(err, "letibot-tui: {e}");
            1
        }
    }
}

/// Send `models NAME` over the frame a typed `/models` uses, and wait for the daemon's answer
/// under one of the two codes its slash door publishes.
pub fn switch_model(
    socket: &std::path::Path,
    session: &str,
    name: &str,
    wait: Duration,
) -> Result<Switched, Box<dyn std::error::Error>> {
    let line = format!("models {name}");
    let deadline = Instant::now() + wait;
    let (mut client, _hello, reader) =
        HeadClient::attach(socket, session, 0, "remote", "models", Caps::default())?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));
    client.slash(0, &line)?;
    let out = loop {
        if Instant::now() >= deadline {
            return Err(format!("no answer to `/{line}` within {}s", wait.as_secs()).into());
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Inbound::Frame(ServerFrame::Event(env))) => {
                let SessionEvent::Warning { code, detail, .. } = env.event else {
                    continue;
                };
                let Some(ok) = letibot_sessionlog::slash_verdict(&code) else {
                    continue;
                };
                // Another head's verb lands on this stream too, and the echo is the only thing
                // that says the answer is the one this command asked for.
                let (echo, said) = detail.split_once('\n').unwrap_or((&detail, ""));
                if echo.trim().trim_start_matches('/')
                    != letibot_sessionlog::hub::redact_key_args(&line)
                {
                    continue;
                }
                break Switched {
                    said: said.trim().to_string(),
                    ok,
                };
            }
            // A frame this head cannot read is not a reason to lose the round trip: the
            // answer may be the very next one.
            Ok(Inbound::Unreadable(u)) => {
                eprintln!("letibot-tui: {}", u.said());
                continue;
            }
            Ok(Inbound::Frame(_)) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the daemon closed the connection".into());
            }
        }
    };
    let _ = client.detach();
    Ok(out)
}

/// How long one ask for the session list may take, on its own clock (see [`interrupt_turns`]).
const SESSION_LIST_WAIT: Duration = Duration::from_secs(5);

/// What [`interrupt_turns`] found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupted {
    /// The daemon holds no sessions at all.
    NoSessions,
    /// It holds some and none had a turn running.
    NoneRunning,
    /// This many turns were interrupted, and every one has ended.
    Ended(usize),
}

/// Interrupt every session whose turn is running, through the same frame an Esc-Esc sends, and wait for the turns
/// to end. This is `--stop --force`'s first half and the head's own force path's.
pub fn interrupt_turns(
    socket: &std::path::Path,
    wait: Duration,
    reason: &str,
    mut each: impl FnMut(&str),
) -> Result<Interrupted, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + wait;
    // Each question gets its own time to be answered: the list was asked with the OVERALL deadline, so an ask after
    // it had passed timed out at once and the count of turns still running could never be printed.
    let ask_by = || Instant::now() + SESSION_LIST_WAIT;
    let held = discover(socket)?;
    if held.is_empty() {
        return Ok(Interrupted::NoSessions);
    }
    // One seat, moved across the sessions that need the interrupt: `Switch`
    // exists so a connection can change sessions, and an interrupt is scoped to
    // the seat's session, so the moving is how one client covers many.
    let (mut client, _hello, reader) =
        HeadClient::attach(socket, &held[0], 0, "remote", "stop-force", Caps::default())?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));

    let sessions = ask_sessions(&mut client, &rx, ask_by())?;
    let running: Vec<SessionBrief> = sessions.into_iter().filter(|s| s.status.running).collect();
    if running.is_empty() {
        return Ok(Interrupted::NoneRunning);
    }
    for s in &running {
        client.switch(&s.session_id, 0)?;
        // `expected_seq = 0` is "no expectation" at the hub - never stale  -
        // which is what a client that is not following the stream gets to say.
        client.interrupt(0, reason)?;
        each(&s.session_id);
    }
    loop {
        if Instant::now() >= deadline {
            let left = ask_sessions(&mut client, &rx, ask_by())?
                .into_iter()
                .filter(|s| s.status.running)
                .count();
            return Err(format!("{left} turn(s) still running after {}s", wait.as_secs()).into());
        }
        std::thread::sleep(Duration::from_millis(400));
        if !ask_sessions(&mut client, &rx, ask_by())?
            .into_iter()
            .any(|s| s.status.running)
        {
            return Ok(Interrupted::Ended(running.len()));
        }
    }
}

/// How the force path sends a signal: `kill(pid, sig)`. A parameter rather than a
/// call so a test can stand in a process that survives everything - the one case the
/// head's last sentence is for - without needing a process the kernel cannot kill.
pub type Signaller = std::sync::Arc<dyn Fn(i32, i32) -> std::io::Result<()> + Send + Sync>;

/// The real one: `kill(2)`.
pub fn kill_signaller() -> Signaller {
    std::sync::Arc::new(|pid, sig| {
        if unsafe { libc::kill(pid, sig) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

/// The daemon the force path may signal: the one this head attached to and nothing else.
#[derive(Debug, Clone)]
pub struct ForceTarget {
    /// The daemon's socket, for the interrupt half.
    pub socket: std::path::PathBuf,
    /// `App::daemon_pid` - the process at the other end of this head's socket, from
    /// `SO_PEERCRED`. `None` and no signal is sent at all.
    pub pid: Option<i32>,
    /// When that process started, read when the stop began and re-read before every signal: a pid that now names a
    /// process that started at a different time is not the daemon this head attached to, and it is not signalled.
    pub started: Option<u64>,
}

/// How long the force path waits for the interrupt half to answer at all. A daemon that
/// accepted the connection and then says nothing is exactly the wedge being forced, so the
/// interrupt is not allowed to hold the signals up past this.
pub const FORCE_INTERRUPT_WAIT: Duration = Duration::from_secs(3);

/// How long the force path waits for the process after SIGKILL - the wrapper's
/// `wait_gone "$p" 4`, four half-second steps.
pub const FORCE_KILL_WAIT: Duration = Duration::from_secs(2);

/// `--stop --force`, in process: what the head runs itself when the daemon is an older build, or when an ordinary
/// stop did not finish. It is the head's own act, made only after the deadline passed with the process still there.
pub fn force_stop(t: &ForceTarget, signal: &Signaller) -> crate::app::ForceOutcome {
    use crate::driver::{process_gone, process_started};
    let mut said: Vec<String> = Vec::new();
    // ---- The interrupt, bounded. On its own thread because a wedged daemon accepts the
    // connection and never answers it, and `HeadClient::attach` has no deadline of its own.
    let (tx, rx) = std::sync::mpsc::channel();
    let socket = t.socket.clone();
    std::thread::spawn(move || {
        let r = interrupt_turns(
            &socket,
            FORCE_INTERRUPT_WAIT,
            "the head's exit-and-stop (force)",
            |_| {},
        )
        .map_err(|e| e.to_string());
        let _ = tx.send(r);
    });
    said.push(
        match rx.recv_timeout(FORCE_INTERRUPT_WAIT + SESSION_LIST_WAIT + Duration::from_secs(1)) {
            Ok(Ok(Interrupted::NoSessions)) => "it held no sessions to interrupt".into(),
            Ok(Ok(Interrupted::NoneRunning)) => "no turns were in flight".into(),
            Ok(Ok(Interrupted::Ended(n))) => format!("{n} turn(s) interrupted and ended"),
            Ok(Err(e)) => format!("the interrupt did not go through ({e})"),
            Err(_) => format!(
                "the daemon did not answer the interrupt within {}s",
                FORCE_INTERRUPT_WAIT.as_secs()
            ),
        },
    );
    let gone = |pid| process_gone(pid) == Some(true);
    let finish = |said: Vec<String>, gone: bool| crate::app::ForceOutcome {
        gone,
        said: said.join("; "),
    };
    let Some(pid) = t.pid else {
        said.push("no signal sent: the kernel did not name the daemon's pid".into());
        return finish(said, false);
    };
    if gone(pid) {
        said.push(format!("it went without a signal (pid {pid})"));
        return finish(said, true);
    }
    // Never this process. A head whose daemon runs in its own process (a test's
    // in-process server is the only such case) must not be the one it kills.
    if pid == std::process::id() as i32 {
        said.push(format!("no signal sent: pid {pid} is this head itself"));
        return finish(said, false);
    }
    let steps = [
        (
            libc::SIGTERM,
            "SIGTERM",
            Duration::from_millis(crate::app::FORCE_TERM_GRACE_MS),
        ),
        (libc::SIGKILL, "SIGKILL", FORCE_KILL_WAIT),
    ];
    for (sig, name, grace) in steps {
        // Still the same process? Read immediately before the signal, so the window in
        // which the pid could be handed on is a syscall wide.
        if process_started(pid) != t.started || t.started.is_none() {
            said.push(format!(
                "no {name} sent: pid {pid} is no longer the process this head attached to"
            ));
            return finish(said, gone(pid));
        }
        if let Err(e) = signal(pid, sig) {
            if e.raw_os_error() == Some(libc::ESRCH) {
                said.push(format!("it went before {name} (pid {pid})"));
                return finish(said, true);
            }
            said.push(format!("{name} could not be sent to pid {pid} ({e})"));
            return finish(said, false);
        }
        let until = Instant::now() + grace;
        while Instant::now() < until {
            if gone(pid) {
                said.push(format!("{name} ended it (pid {pid})"));
                return finish(said, true);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        said.push(format!("{name} did not end it within {}s", grace.as_secs()));
    }
    let g = gone(pid);
    finish(said, g)
}

/// Which sessions does the daemon hold? No frame lists them without a seat, but the ATTACH refusal for an unknown
/// id is a `Bye` that lists what is held, so the refusal is the directory and a probe costs one round trip.
fn discover(path: &std::path::Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    match HeadClient::attach(path, "\0probe", 0, "remote", "stop-force", Caps::default()) {
        // A daemon that accepted the probe id would be one that mints sessions
        // on attach, which none does; treat it as "held nothing useful".
        Ok(_) => Ok(Vec::new()),
        Err(ClientError::Refused(reason)) => match reason.split_once("it holds ") {
            // The list is capped and counts the rest, so a count is not an id (`and 2 more`).
            Some((_, list)) => Ok(list
                .split(", ")
                .filter(|id| !(id.starts_with("and ") && id.ends_with(" more")))
                .map(str::to_string)
                .collect()),
            // "this daemon holds none live" - nothing held, nothing to interrupt.
            None => Ok(Vec::new()),
        },
        Err(e) => Err(e.into()),
    }
}

/// One `ListSessions` round trip: send it, then read frames until the reply
/// arrives, discarding everything else - the seat's event stream keeps
/// arriving on the same channel, and an interrupt in progress makes it loud.
fn ask_sessions(
    client: &mut HeadClient,
    rx: &std::sync::mpsc::Receiver<Inbound>,
    deadline: Instant,
) -> Result<Vec<SessionBrief>, Box<dyn std::error::Error>> {
    client.list_sessions()?;
    loop {
        if Instant::now() >= deadline {
            return Err("timed out waiting for the session list".into());
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Inbound::Frame(ServerFrame::Sessions { sessions, .. })) => return Ok(sessions),
            // A frame this head cannot read is not a reason to lose the round trip:
            // the answer may be the very next one. Said and counted like any other.
            Ok(Inbound::Unreadable(u)) => {
                eprintln!("letibot-tui: {}", u.said());
                continue;
            }
            Ok(Inbound::Frame(_)) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the daemon closed the connection".into());
            }
        }
    }
}

/// Run the head until it quits, and return the session it was serving. The id is returned rather than printed here
/// so the caller can write it after the terminal is restored. See [`print_exit_session`].
fn live(
    args: &Args,
    cfg: RenderConfig,
    fleet: Option<letibot_sessionlog::FleetReader>,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut app = App::new(cfg);
    app.load_prefs();
    // A head with a loop warms its plugin layers from its first tick, so the session list is
    // compiled before anybody opens it. One frame to a pipe has no later frame to warm for.
    app.preload_layers.set(!args.no_tty);
    if let Some(reader) = fleet {
        app.set_fleet_reader(reader);
    }

    // Take the screen and draw chrome before the round trip: `attach` blocks until the `Hello` arrives, and that
    // carries the whole snapshot, so a head that waited drew nothing at all for the length of a big session's.
    let term = if args.no_tty {
        None
    } else {
        Terminal::enter_with(any_motion()).ok()
    };
    // The focus reports, asked for directly and taken back on the way out. Declared after `term`
    // so it is dropped first: the mode comes off while the terminal is still the head's.
    let mut focus = term.as_ref().map(FocusReporting::arm);
    // The handshake goes to a thread and the cat walks while it waits: a `Hello` carries the whole snapshot, so on
    // a big session this is a real wait. The reader thread starts inside `Link::open` and its first frame is the
    // `Hello`.
    let mut link = Link::open(
        &args.socket,
        &args.session,
        args.since,
        "tui",
        &args.identity,
    )?;

    if let Some(t) = &term {
        set_features(&mut app, t.features());
        app.begin_attach_at(now_ms());
        let (w, h) = t.size();
        let frame = app.screen(w, h);
        t.draw_with_cursor(&frame, app.cursor());
        outside_the_frame(t, &mut app);
    }

    // Wait for the `Hello`: with a screen, draw the cat as the clock moves, and without one block properly rather
    // than sleeping in 120 ms steps for a frame nobody sees. The wait has to be escapable, which is why the keys are
    // read while it runs.
    let hello: Option<Inbound> = match &term {
        None => link.frames().recv().ok(),
        Some(t) => {
            let started = Instant::now();
            let deadline = started + ATTACH_WAIT;
            let mut got = None;
            loop {
                match link.frames().recv_timeout(Duration::from_millis(120)) {
                    Ok(f) => {
                        got = Some(f);
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // Keys first: two Ctrl-Cs on an empty composer quit, which is what the hint bar under this
                        // frame has promised since before there was a frame.
                        for k in read_keys(t) {
                            let _ = app.key(k);
                        }
                        if app.should_quit() {
                            return Ok(app.session_id().to_string());
                        }
                        // The terminal went while the `Hello` was still on its way: nobody is
                        // left to draw the waiting cat for.
                        if terminal_is_gone(t) {
                            return Ok(app.session_id().to_string());
                        }
                        app.clock(now_ms());
                        let (w, h) = t.size();
                        let frame = app.screen(w, h);
                        t.draw_with_cursor(&frame, app.cursor());
                        outside_the_frame(t, &mut app);
                        if Instant::now() >= deadline {
                            return Err(format!(
                                "the daemon did not answer within {}s. It accepted the \
                                 connection and sent no `Hello`, which is a hung daemon \
                                 rather than an absent one — `letibot --status` says what \
                                 is on the socket, and `letibot --stop` stops it.",
                                ATTACH_WAIT.as_secs()
                            )
                            .into());
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            got
        }
    };
    // A first frame this build cannot read is a skew, and it is named.
    let hello = match hello {
        Some(Inbound::Frame(f)) => f,
        Some(Inbound::Unreadable(u)) => return Err(u.said().into()),
        None => return Err("the daemon closed the connection before answering".into()),
    };
    // A refusal arrives as a `Bye`, exactly as `HeadClient::attach` treats it.
    if let ServerFrame::Bye { reason } = &hello {
        return Err(ClientError::Refused(reason.clone()).into());
    }
    // A daemon holding no live session answers the bare attach with a control connection named no
    // session: there is nothing to draw, so the head says what gives it one rather than
    // sitting in a session that is not there.
    if matches!(&hello, ServerFrame::Hello { session_id, .. } if session_id.is_empty()) {
        return Err(
            "the daemon on this socket holds no live session, so there is nothing to \
                    attach to. `letibot --new-session <title>` makes one."
                .into(),
        );
    }
    link.seated_by(&hello);
    // Which process that is, read off the socket this head just connected to.
    app.set_daemon_pid(link.daemon_pid());
    app.watch_daemon_build(&args.socket);

    app.apply(hello);
    // And the plugin layers are asked for now, for the folder the head has just learned it is in:
    // the panes' layers are two wasm compiles, and the first `ctrl-s` must not be what starts them.
    app.warm_plugin_layers();
    // After the `Hello`, so the head knows what the daemon holds before it asks for
    // something else - a resume of a session that is already live is then a switch
    // rather than a round trip through the store.
    if !args.resume.is_empty() {
        app.request_session(&args.resume);
    }
    if let Some(title) = &args.new_session {
        app.request_new_session(title);
    }

    match term {
        None => {
            // One frame to stdout. Useful in a pipeline and in CI, and it is what
            // makes "does it render" answerable without a pty.
            let mut sink = |lines: &[String], _cursor| {
                for l in lines {
                    println!("{l}");
                }
            };
            link.tick(&mut app, (100, 40), &[], &[], &mut sink);
        }
        Some(term) => {
            // A person is reading: pace streamed text, unless told not to.
            app.stream_smoothing = std::env::var("LETIBOT_TUI_SMOOTH").map_or(true, |v| v != "0");
            let mut term = Some(term);
            // Declared after the terminal so it goes first on the way out, while there is still a tty
            // to say `end=` to. See `PaneContext`.
            let mut pane_ctx = PaneContext::default();
            while !app.should_quit() {
                // A failed handover puts the screen back before the next pass, so a pass that runs
                // has one. See the restart block at the bottom of the loop.
                let Some(t) = term.as_ref() else { break };
                // The glass is gone. The daemon may be perfectly well and the link perfectly up,
                // and the reconnect logic below would happily hold this head alive on the socket
                // forever: what a head is for is a person at a terminal, and there is neither.
                if terminal_is_gone(t) {
                    break;
                }
                // The read, as rano's events and routed: the editor pane takes every key while it has the keyboard
                // and every mouse report inside it, and what comes back is this head's keys.
                let (keys, raw) = read_routed(t, &mut app);
                let size = t.size();
                if app.take_repaint() {
                    t.invalidate();
                }
                let mut draw = |lines: &[String], cursor| t.draw_with_cursor(lines, cursor);
                link.tick(&mut app, size, &keys, &raw, &mut draw);
                // The window title, after the tick: `draw` holds the terminal while `tick` holds
                // the app, so it is read here - once a tick, written only when it changed.
                outside_the_frame(t, &mut app);
                // The `!term` shell's context (OSC 3008), after the draw: it is a fact about what the
                // person is looking at, and this is the one point a tick knows it.
                pane_ctx.sync(|b| t.write_raw(b), app.session_id(), app.pane_context());
                // A CLOSED CHILD view aims the link at the parent: the seated child's session is gone,
                // so a reconnect that named it would ask for a conversation that no longer exists. Said
                // every tick and cheap - the aim holds the parent's id until a seating clears the view.
                if let Some(parent) = app.closed_view_of() {
                    let parent = parent.to_string();
                    link.aim_at(&parent);
                }
                // Getting back is this loop's job, because the socket is this layer's: the head knows that the link
                // is down and how long, and only here is there a path to open and a `Link` to replace.
                if app.should_reconnect() {
                    match link.reconnect(&args.socket, app.seq) {
                        // The attempt is out, so the head waits for its answer: the `ATTACH` is on a live socket and
                        // the `Hello` a moment away, and asking again would open a second socket and close the first.
                        Ok(()) => {
                            app.reconnect_sent();
                            // A reconnect is a new connection, so the daemon at the far end can be a different
                            // process; the pid is re-read rather than letting `/status` show the old one.
                            app.set_daemon_pid(link.daemon_pid());
                        }
                        // Said and counted, then tried again after the backoff. A
                        // `Err` here is the socket nobody is listening on yet.
                        Err(e) => app.reconnect_failed(&e.to_string()),
                    }
                }
                // A `/restart` ends in a NEW PROCESS and not in a reconnect: the daemon that answered
                // above is the build on disk, so the head has to be that build too. Taken after the
                // reconnect, because the `Hello` saying the daemon is back is what says there is a new
                // binary to become.
                if let Some(session) = app.take_restart_handover() {
                    // Raw mode and the alternate screen belong to the terminal, and the process that
                    // set them is the one about to be replaced: it hands the terminal back first. The
                    // pane's context too - an `exec` runs no destructors, and a tint with no `end=`
                    // outlives this head into the one it becomes.
                    pane_ctx.close();
                    drop(focus.take());
                    drop(term.take());
                    let plan = RestartExec::of(&args.socket, &session, &app.wiring.workspace);
                    // `exec` returns only when it did NOT happen, so this is the fallback already: the
                    // head goes on being the process it is, attached to the daemon it has, and says why.
                    let why = exec_head(&plan);
                    app.restart_fell_back(&why.to_string());
                    term = Terminal::enter_with(any_motion()).ok();
                    focus = term.as_ref().map(FocusReporting::arm);
                    // Leaving the screen dropped its pictures.
                    app.forget_pictures();
                    if let Some(t) = &term {
                        set_features(&mut app, t.features());
                    }
                }
            }
        }
    }
    // A detach is for a head leaving a daemon it is not stopping: while a stop is in flight the head has already
    // asked, and a `Detach` here would be a second, contradictory instruction racing the first.
    if app.wants_detach() {
        link.detach();
    }
    // After the terminal is back, because this is the one message that must outlive the screen: the alternate
    // screen is torn down by now, so a reason said into the transcript is gone and the head looks like it crashed.
    if let Some(said) = app.stop_farewell() {
        eprintln!("letibot: {said}");
    }
    if let Some(reason) = app.farewell() {
        eprintln!("letibot: the daemon ended this head — {reason}");
    }
    // The id, read last and read live: a head that switched with ctrl-s, or was switched by a `--resume` at
    // attach, served something other than the daemon's first session, and the next command needs the one it was in.
    Ok(app.session_id().to_string())
}

#[cfg(test)]
mod exit_tests {
    use super::*;

    /// The exit line is the id and nothing else, so it is asserted on the bytes rather than described: the next
    /// command is `letibot` in a shell, and it reads this stream.
    #[test]
    fn the_exit_prints_the_id_it_was_serving_and_nothing_else() {
        let mut out: Vec<u8> = Vec::new();
        print_exit_session(&mut out, "s-1788987496351498881").expect("writing");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            "s-1788987496351498881\n"
        );
    }

    /// `-h` is a question and not a mistake: it printed the usage and left with 2's status, so
    /// nothing wrapping this head could tell a help request from a typo.
    #[test]
    fn help_is_answered_on_stdout_and_exits_zero() {
        let help = vec!["-h".to_string()];
        assert!(parse(&help).expect("parses").help, "-h asks for the usage");
        assert_eq!(run(&help), 0, "a help request is not a failure");
        assert_eq!(run(&["--help".to_string()]), 0);
        assert_eq!(
            run(&["--nope".to_string()]),
            2,
            "a typo keeps the status that says so"
        );
    }

    /// A head that never seated a session prints nothing at all. An empty line is still a
    /// line: a script reading stdout would take it for an id, and the operator would see a blank
    /// where the answer should be - which is how a refusal comes to look like a bug in the exit.
    #[test]
    fn a_head_that_never_seated_a_session_prints_nothing() {
        let mut out: Vec<u8> = Vec::new();
        print_exit_session(&mut out, "").expect("writing");
        assert!(out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
    }

    /// The words `/restart` runs this head with are words THIS parser reads. They are built in
    /// `driver::RestartExec` and handed to an `exec`, so nothing on this side would otherwise notice
    /// a `--resume` that stopped parsing: the new head would either refuse the attach or land on the
    /// daemon's current session instead of the one the person was in.
    #[test]
    fn the_words_a_restart_runs_the_head_with_are_words_this_parser_reads() {
        let plan = crate::driver::RestartExec::of(
            std::path::Path::new("/run/user/1000/letibot/abc.sock"),
            "s-1791",
            "/work/arangodb",
        );
        // Everything after the program, as text: what the kernel hands this `main`.
        let words: Vec<String> = plan.argv()[1..]
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        let parsed = parse(&words).expect("the restart's own argv is this head's argv");
        assert_eq!(
            parsed.socket,
            std::path::PathBuf::from("/run/user/1000/letibot/abc.sock"),
            "the socket the head was on is the socket it attaches to"
        );
        assert_eq!(
            parsed.resume, "s-1791",
            "and it resumes the session it was in"
        );
        assert!(
            !parsed.no_tty && parsed.replay.is_none(),
            "a restart is a live head, not a frame to a pipe"
        );
    }
}

#[cfg(test)]
mod cell_tests {
    use super::*;

    /// The answer to `CSI 16 t` is read out of the bytes the input decoder swallowed as the unknown
    /// CSI it is: `CSI 16 ; height ; width t`, and the `CSI 6 ; …` spelling some terminals answer
    /// with. The pair is `(width, height)` - the report spells them the other way round, which is
    /// the whole reason this is a function with a test rather than an inline parse.
    #[test]
    fn the_cell_report_is_read_in_both_spellings_and_in_width_height_order() {
        assert_eq!(cell_report(b"\x1b[16;34;17t"), Some((17, 34)));
        assert_eq!(cell_report(b"\x1b[6;34;17t"), Some((17, 34)));
        // In the middle of the keys it arrived beside.
        assert_eq!(cell_report(b"a\x1b[16;34;17t"), Some((17, 34)));
        // Not a cell report: the screen's own size, and a report with a zero in it, which is a
        // terminal that filled the numbers in rather than measuring them.
        assert_eq!(cell_report(b"\x1b[8;46;140t"), None);
        assert_eq!(cell_report(b"\x1b[16;0;17t"), None);
        assert_eq!(cell_report(b"\x1b[16;34t"), None);
        assert_eq!(cell_report(b""), None);
    }

    /// A terminal that fills `ws_xpixel`/`ws_ypixel` gives the cell as the window's pixels over its
    /// columns and rows; one that leaves them at zero - most pty emulators - gives nothing, which is
    /// why the report above is asked as well. Under a test runner there is no terminal at all, so
    /// the only honest assertion is that it answers rather than panics.
    #[test]
    fn the_window_size_answers_or_says_nothing() {
        let _ = winsize_cell();
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use letibot_sessionlog::Hub;
    use letibot_sessionlog::server::{self, ServerHandle};

    fn socket_path(tag: &str) -> std::path::PathBuf {
        // `scratch_root`, not `temp_dir`: a socket path must fit `sun_path`, and a long
        // `TMPDIR` made this one too long to bind (see `scratch_root`).
        let mut p = letibot_sessionlog::testing::scratch_root();
        p.push(format!("letibot-probe-{tag}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn start(tag: &str) -> (std::sync::Arc<Hub>, ServerHandle) {
        let hub = Hub::new("s");
        let h = server::serve(hub.clone(), socket_path(tag)).expect("bind");
        (hub, h)
    }

    fn args_for(socket: std::path::PathBuf) -> Args {
        Args {
            socket,
            session: "s".into(),
            resume: String::new(),
            new_session: None,
            since: 0,
            replay: None,
            demo: false,
            no_tty: false,
            budget: Budget::default(),
            identity: "probe-test".into(),
            interrupt_all: false,
            list_sessions: false,
            version: false,
            help: false,
            reason: "test".into(),
            probe: true,
            models: None,
        }
    }

    /// A turn that does not end in time is said as one, under the command that asked: the deadline
    /// must not already be past, or this answers *timed out waiting for the session list*.
    #[test]
    fn a_turn_still_running_at_the_deadline_is_counted_and_the_reason_is_the_callers() {
        let (hub, h) = start("running");
        hub.publish(letibot_sessionlog::SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: "m".into(),
            ledger_head: String::new(),
            began_ms: None,
        });
        let mut told = Vec::new();
        let r = interrupt_turns(h.path(), Duration::from_secs(1), "letibot --stop", |id| {
            told.push(id.to_string())
        });
        let e = r.expect_err("nothing here ends the turn").to_string();
        assert_eq!(e, "1 turn(s) still running after 1s");
        assert_eq!(told, vec!["s".to_string()]);
        let mut reasons = Vec::new();
        while let Some(c) = hub.try_command() {
            if let letibot_sessionlog::CommandKind::Interrupt { reason, .. } = c.kind {
                reasons.push(reason);
            }
        }
        assert_eq!(reasons, vec!["letibot --stop".to_string()]);
        h.shutdown();
    }

    /// A live daemon is a `0`, which is what the launcher reads as "there is one
    /// here, do not start another over it".
    #[test]
    fn a_live_daemon_probes_yes() {
        let (_hub, h) = start("live");
        assert_eq!(probe(&args_for(h.path().to_path_buf())), 0);
        h.shutdown();
    }

    /// Nothing there is a `2`, and it says so on stderr rather than silently.
    #[test]
    fn nothing_there_probes_no() {
        let mut p = std::env::temp_dir();
        p.push(format!("letibot-probe-absent-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&p);
        assert_eq!(probe(&args_for(p)), 2);
    }

    /// A peer that answers with a frame this build cannot read is a daemon that is here and is not this build, which
    /// is a `1` and must never be a `2`: the launcher reads `2` as no daemon and starts one over the live socket.
    #[test]
    fn a_hello_this_build_cannot_read_is_a_one_not_a_two() {
        let path = socket_path("skew");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        let peer = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            // Read the Attach line, then answer in a dialect from the future.
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            std::io::BufRead::read_line(&mut r, &mut line).expect("the Attach");
            assert!(line.contains("attach"), "{line}");
            use std::io::Write;
            s.write_all(b"{\"frame\":\"hello_v2\",\"session_id\":\"s\"}\n")
                .expect("write");
        });
        let code = probe(&args_for(path.clone()));
        peer.join().unwrap();
        assert_eq!(code, 1, "the launcher must not start a second daemon here");
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod models_tests {
    use super::*;
    use letibot_sessionlog::server;
    use letibot_sessionlog::{CommandKind, Hub, SessionEvent};

    fn socket_path(tag: &str) -> std::path::PathBuf {
        let mut p = letibot_sessionlog::testing::scratch_root();
        p.push(format!("letibot-models-{tag}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// The daemon's half of `/models`: take the queued command and publish the answer under the
    /// codes its own slash door uses. Returns the line the head sent, or `None` if none came.
    fn daemon(
        hub: &std::sync::Arc<Hub>,
        ok: bool,
        said: &'static str,
    ) -> std::thread::JoinHandle<Option<String>> {
        let hub = hub.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                let Some(cmd) = hub.try_command() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let CommandKind::Slash { line } = cmd.kind else {
                    continue;
                };
                hub.publish(SessionEvent::Warning {
                    code: if ok { "slash" } else { "slash_refused" }.into(),
                    detail: format!("/{line}\n{said}"),
                    compaction: None,
                });
                return Some(line);
            }
            None
        })
    }

    fn args_with(socket: &std::path::Path, models: &str) -> Args {
        let argv: Vec<String> = vec![
            "--socket".into(),
            socket.display().to_string(),
            "--session".into(),
            "s".into(),
            "--models".into(),
            models.into(),
        ];
        parse(&argv).expect("a parsable command line")
    }

    /// The flag is the daemon's own verb: the line it sends is `models NAME`, the answer is
    /// stdout's, and the exit code is the daemon's verdict rather than this head's reading of it.
    #[test]
    fn the_models_flag_moves_a_running_session_and_says_so() {
        let hub = Hub::new("s");
        let h = server::serve(hub.clone(), socket_path("moves")).expect("bind");
        let said = "now answering on dense78 (deepseek); the next turn uses it";
        let worker = daemon(&hub, true, said);
        let args = args_with(h.path(), "dense78");
        let name = args.models.as_deref().expect("the flag's value");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = models(&args, name, &mut out, &mut err);
        assert_eq!(worker.join().unwrap().as_deref(), Some("models dense78"));
        h.shutdown();
        assert_eq!(String::from_utf8(out).unwrap(), format!("{said}\n"));
        assert_eq!(String::from_utf8(err).unwrap(), "");
        assert_eq!(code, 0, "the daemon accepted the switch");
    }

    /// A refusal is a `1` and its words are stderr's, so a script that reads stdout gets an answer
    /// or nothing and never a refusal it would take for one.
    #[test]
    fn a_refused_models_switch_is_a_one_and_the_refusal_is_on_stderr() {
        let hub = Hub::new("s");
        let h = server::serve(hub.clone(), socket_path("refused")).expect("bind");
        let said = "no provider named \"nosuch\" in providers.toml; /models lists what is there";
        let worker = daemon(&hub, false, said);
        let args = args_with(h.path(), "nosuch");
        let name = args.models.as_deref().expect("the flag's value");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = models(&args, name, &mut out, &mut err);
        assert_eq!(worker.join().unwrap().as_deref(), Some("models nosuch"));
        h.shutdown();
        assert_eq!(String::from_utf8(out).unwrap(), "");
        assert_eq!(String::from_utf8(err).unwrap(), format!("{said}\n"));
        assert_eq!(code, 1, "the daemon refused the switch");
    }

    /// An empty name is refused by the flag's own name and before a socket is opened: a daemon
    /// sent `/models` with nothing after it answers a LISTING, which is not what was asked.
    #[test]
    fn an_empty_models_name_is_refused_before_anything_is_sent() {
        let e = parse(&["--models".to_string(), "  ".to_string()])
            .err()
            .expect("refused");
        assert!(e.contains("--models"), "{e}");
    }
}

/// The terminal's modes for this head: every motion reported, not only the buttons' - what
/// the pointer is over is drawn (`app::pointer`), and that needs motion with no button held.
fn any_motion() -> rano::term::Options {
    rano::term::Options {
        mouse: rano::term::Mouse::Any,
        ..Default::default()
    }
}

/// Everything the head writes to the terminal that is not the frame: the window title, the tab's progress bar, a
/// notification, a clipboard copy. Once a tick, after it, and only what changed.
fn outside_the_frame(term: &Terminal, app: &mut App) {
    term.set_title(&app.window_title());
    term.set_progress(app.progress());
    // Under tmux neither focus report reaches a pane that is not the one a client shows, so the
    // pane is asked where it stands - while something waits on the person, and no more than once a
    // `PANE_ASK_MS`, since the answer costs a process. Asked BEFORE the notice is taken: the answer
    // is one of the two things that notice's own gate reads.
    if app.pane_state_due() {
        app.set_pane_hidden(pane_in_front().map(|front| !front));
    }
    if let Some(n) = app.take_notice() {
        term.notify_about(&n);
    }
    // An ask that is settled takes its toast off the desktop. A button left over from an answered
    // card is a press that opens a card with nothing left to answer.
    for id in app.take_notice_dismissals() {
        term.dismiss_notice(&id);
    }
    if let Some(text) = app.take_clipboard() {
        term.copy(&text);
    }
    // The hand over what a click would act on, the default off it (OSC 22). A terminal that
    // does not speak it ignores it; the underline says the same thing everywhere.
    if let Some(hand) = app.take_pointer() {
        term.write_raw(if hand {
            b"\x1b]22;pointer\x1b\\"
        } else {
            b"\x1b]22;default\x1b\\"
        });
    }
    for upload in app.take_image_uploads() {
        term.write_raw(&upload);
    }
    // A picture the frame has no placeholders for is placed AT THE CURSOR, which draws it into the
    // screen buffer: the frame's own rows are painted over that region, so the bytes go out AFTER
    // the draw (every loop here writes them in that order, as the live one always did). The
    // placement leaves the caret inside the picture, and the cell the frame parked it in is
    // `app.cursor()`, which is what the draw was given.
    if app.take_picture_caret()
        && let Some((r, c)) = app.cursor()
    {
        term.write_raw(format!("\x1b[{};{}H", r + 1, c + 1).as_bytes());
    }
    // How big one of this terminal's cells is, asked once. The picture's fit and its 1:1 are
    // measured in those, and a head that assumes a cell is twice as tall as it is wide draws a
    // Retina picture at a fraction of the pane it was fitted to.
    if app.pictures_speak() && !app.cell_asked() {
        term.write_raw(CELL_REPORT_QUERY);
        app.mark_cell_asked();
    }
    if app.cell_px().is_none()
        && let Some(px) = winsize_cell()
    {
        app.set_cell_px(Some(px));
    }
}

/// `CSI 16 t`: the terminal's report of one cell's size, in device pixels. Its answer comes back
/// on stdin as `CSI 16 ; height ; width t` (some terminals spell the answer `CSI 6 ; …`), and the
/// input decoder consumes an unknown CSI without making a key of it — so the answer reaches this
/// head as bytes its own read already took, read out of them by [`cell_report`]. A terminal that
/// does not implement the report sends nothing, and the head is left with the window size.
pub(crate) const CELL_REPORT_QUERY: &[u8] = b"\x1b[16t";

/// The cell as the window size reports it: a terminal that fills `ws_xpixel`/`ws_ypixel` gives the
/// frame's pixels, and one cell is that over the columns and the rows. `None` for one that leaves
/// them zero, which is most pty emulators and a fair number of terminals — and which is why the
/// report above is asked as well.
pub(crate) fn winsize_cell() -> Option<(u32, u32)> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    for fd in [1, 0] {
        // stdout first: the head draws there, and a head with stdout redirected still has its
        // terminal on stdin.
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } != 0 {
            continue;
        }
        let (cols, rows) = (ws.ws_col as u32, ws.ws_row as u32);
        let (px, py) = (ws.ws_xpixel as u32, ws.ws_ypixel as u32);
        if cols == 0 || rows == 0 || px == 0 || py == 0 {
            continue;
        }
        // The guard above is what makes these divisions safe; the values are the frame's pixels
        // over the grid the terminal says it has.
        let (w, h) = (px / cols, py / rows);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    None
}

/// The answer to [`CELL_REPORT_QUERY`] in the bytes a read consumed, as `(width, height)` in device
/// pixels: `CSI 16 ; height ; width t`, or the `CSI 6 ; …` spelling some terminals answer with.
/// Nothing else in the stream is — this is the only question of that shape the head ever asks, and
/// a stray report of the screen's own size would be the same numbers over a cell either way, so it
/// is read for the ratio it gives rather than the fact it was asked for.
pub(crate) fn cell_report(bytes: &[u8]) -> Option<(u32, u32)> {
    let at = [b"\x1b[16;".as_slice(), b"\x1b[6;".as_slice()]
        .iter()
        .find_map(|head| bytes.windows(head.len()).position(|w| w == *head))?;
    let rest = &bytes[at + 2..];
    let end = rest.iter().position(|b| *b == b't')?;
    let mut nums = rest[..end].split(|b| *b == b';').skip(1);
    let h: u32 = std::str::from_utf8(nums.next()?).ok()?.parse().ok()?;
    let w: u32 = std::str::from_utf8(nums.next()?).ok()?.parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// The tmux command that lets this head's own pane pass things through while its window is hidden.
/// `allow-passthrough on` drops a DCS from a pane no client shows, and what is dropped there is
/// never sent again: a picture's card and viewer stay empty, and a notification - which is sent
/// precisely because nobody is looking at this window - never arrives. `all` is set on this pane
/// only, never globally. Under a tmux that said its passthrough is off, rano turns `notify` off
/// with it, so this is not asked for and the option is left as its owner set it.
fn pane_passthrough_args(f: rano::term::Features, pane: Option<&str>) -> Option<Vec<String>> {
    let pane = pane.filter(|p| !p.is_empty())?;
    let wants = f.proto == rano::term::Proto::KittyPassthrough || (f.tmux && f.notify);
    wants.then(|| {
        ["set-option", "-p", "-t", pane, "allow-passthrough", "all"]
            .map(String::from)
            .to_vec()
    })
}

/// Ask the tmux server one thing and bring back its answer, bounded: a hung server must not hold
/// the first frame, and must not hold a tick either. `None` when there is no tmux to ask, when it
/// did not answer in `budget`, or when it said nothing.
fn tmux_said(args: &[&str], budget: Duration) -> Option<String> {
    let mut child = std::process::Command::new("tmux")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + budget;
    let out = loop {
        match child.try_wait().ok()? {
            Some(_) => break child.wait_with_output().ok()?,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Whether tmux says THIS pane is the one a client is looking at: the active pane of the active
/// window of an attached session. It is the only word about being looked at that crosses a tmux,
/// since the multiplexer keeps `?1004` and mode 2033 for itself, and `None` says tmux is not there
/// to be asked - which leaves the two reports alone rather than guessing.
fn pane_in_front() -> Option<bool> {
    let said = tmux_said(
        &[
            "display-message",
            "-p",
            "#{pane_active}:#{window_active}:#{?session_attached,1,0}",
        ],
        Duration::from_millis(250),
    )?;
    Some(pane_is_front(&said))
}

/// The answer above as a fact, kept apart so the shape tmux is asked for is the shape a test names.
fn pane_is_front(said: &str) -> bool {
    said == "1:1:1"
}

/// Ask the terminal for its focus reports (`?1004`) and take the ask back on the way out. rano only
/// sets it for desktop terminals it recognises, not under tmux, and the daemon uses focus to put an
/// unwatched session on the batch queue. A guard, so a head that dies never leaves the mode on.
struct FocusReporting(bool);

impl FocusReporting {
    /// On, unless rano already turned it on as part of entering the terminal - in which case it
    /// takes it back with every other mode and this has nothing to undo.
    fn arm(term: &Terminal) -> Self {
        if term.features().notify {
            FocusReporting(false)
        } else {
            term.write_raw(b"\x1b[?1004h");
            FocusReporting(true)
        }
    }
}

impl Drop for FocusReporting {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        // Not `Terminal::write_raw`: this runs while the terminal is on its way out, and the byte
        // has to reach the tty whichever way the rest of the teardown goes.
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x1b[?1004l");
        let _ = out.flush();
    }
}

/// The OSC 3008 context (UAPI.15) of the `!term` shell this head is drawing, so a terminal that
/// follows contexts - Ghostty, kitty, wezterm - tints the tab while a remote shell, a container
/// or a VM has the screen. One per head, synced once a tick: it opens when a pane the person is
/// actually looking at arrives, closes when that pane ends or the operator leaves it with
/// `ctrl-\`, and closes on the way out too, because Ghostty keeps the context stack across a reset
/// and a tint with no `end=` outlives the head that opened it.
#[derive(Default)]
struct PaneContext {
    /// The pane whose context is open: the daemon's number, the type it opened as, and the session
    /// it is in - the number with the session is the whole id. Rebuilt rather than stored, so the
    /// same bytes close what opened. The type is part of it because a number can come back holding
    /// another program, and a `remote` colour over a container lies about where the shell is.
    open: Option<(u32, &'static str, String)>,
}

/// The context id: this head's session and the daemon's pane number, both of which the terminal
/// can show a person, and short enough for the 64 characters UAPI.15 gives an id.
fn pane_context_id(session: &str, pane: u32) -> String {
    format!("letibot-{session}-p{pane}")
}

impl PaneContext {
    /// Open, close or leave alone, as the pane says. Cheap when nothing changed, which is every
    /// tick but the one where the pane arrived or went. `emit` is the tty in the head and a `Vec`
    /// in the tests below: the contract is the order of the bytes, and only a sink can say what
    /// one tick said.
    fn sync(
        &mut self,
        mut emit: impl FnMut(&[u8]),
        session: &str,
        pane: Option<(&'static str, u32)>,
    ) {
        let same = self
            .open
            .as_ref()
            .is_some_and(|(p, k, s)| pane == Some((*k, *p)) && s == session);
        if same {
            return;
        }
        if let Some(end) = self.take_end() {
            emit(&end);
        }
        if let Some((kind, p)) = pane {
            emit(&crate::app::pane_context_start(
                &pane_context_id(session, p),
                kind,
            ));
            self.open = Some((p, kind, session.to_string()));
        }
    }

    /// The `end=` for whatever is open, and the state cleared. `None` when nothing is open, which
    /// is what most ways out look like.
    fn take_end(&mut self) -> Option<Vec<u8>> {
        let (p, _, s) = self.open.take()?;
        Some(crate::app::pane_context_end(&pane_context_id(&s, p)))
    }

    /// The end, when one is open, for a path that never reaches `Drop`: the `/restart` handover
    /// `exec`s over this process, and an `exec` runs no destructors.
    fn close(&mut self) {
        let Some(end) = self.take_end() else {
            return;
        };
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(&end);
        let _ = out.flush();
    }
}

impl Drop for PaneContext {
    fn drop(&mut self) {
        // The same write `close` does. Direct to stdout, as with `FocusReporting`: this runs while
        // the terminal is on its way out, and the byte has to reach the tty whichever way the rest
        // of the teardown goes.
        self.close();
    }
}

#[cfg(test)]
mod pane_context_tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).expect("the context bytes are ascii")
    }

    /// The guard's contract, on a sink instead of a tty: one `start=` when a pane arrives, nothing
    /// on the ticks that change nothing, and an `end=` naming exactly what opened.
    #[test]
    fn one_pane_opens_once_and_closes_itself() {
        let mut ctx = PaneContext::default();
        let mut out: Vec<String> = Vec::new();
        {
            let mut emit = |b: &[u8]| out.push(text(b));
            ctx.sync(&mut emit, "s-1", Some(("remote", 2)));
            for _ in 0..9 {
                ctx.sync(&mut emit, "s-1", Some(("remote", 2)));
            }
        }
        assert_eq!(
            out,
            ["\x1b]3008;start=letibot-s-1-p2;type=remote;comm=letibot-tui\x1b\\"],
            "one start, and the nine ticks that change nothing say nothing"
        );
        {
            // `ctrl-\`: the screen no longer has the pane, so the tint goes and nothing opens.
            let mut emit = |b: &[u8]| out.push(text(b));
            ctx.sync(&mut emit, "s-1", None);
            ctx.sync(&mut emit, "s-1", None);
        }
        assert_eq!(out.len(), 2, "the end is said once: {out:?}");
        assert_eq!(out[1], "\x1b]3008;end=letibot-s-1-p2\x1b\\");
    }

    /// A second pane is not a second context left on top of the first: a terminal that follows
    /// contexts keeps a stack, and the person would carry both tints.
    #[test]
    fn a_new_pane_closes_the_one_it_replaces() {
        let mut ctx = PaneContext::default();
        let mut out: Vec<String> = Vec::new();
        {
            let mut emit = |b: &[u8]| out.push(text(b));
            ctx.sync(&mut emit, "s-1", Some(("remote", 2)));
            ctx.sync(&mut emit, "s-1", Some(("container", 7)));
        }
        assert_eq!(
            out,
            [
                "\x1b]3008;start=letibot-s-1-p2;type=remote;comm=letibot-tui\x1b\\",
                "\x1b]3008;end=letibot-s-1-p2\x1b\\",
                "\x1b]3008;start=letibot-s-1-p7;type=container;comm=letibot-tui\x1b\\",
            ]
        );
    }

    /// The number is the daemon's, and a number can come back holding something else. The type is
    /// part of what is open, or a container keeps the colour of the ssh that had that pane.
    #[test]
    fn the_same_number_with_another_type_reopens() {
        let mut ctx = PaneContext::default();
        let mut out: Vec<String> = Vec::new();
        {
            let mut emit = |b: &[u8]| out.push(text(b));
            ctx.sync(&mut emit, "s-1", Some(("remote", 4)));
            ctx.sync(&mut emit, "s-1", Some(("vm", 4)));
        }
        assert_eq!(out.len(), 3, "end then start, not a silent keep: {out:?}");
        assert_eq!(out[1], "\x1b]3008;end=letibot-s-1-p4\x1b\\");
        assert!(
            out[2].ends_with(";type=vm;comm=letibot-tui\x1b\\"),
            "{out:?}"
        );
    }

    /// ctrl-s switches the session this head serves. The `end=` names the id that was opened, the
    /// old session's, and the start the new one, or a context nobody owns stays open.
    #[test]
    fn a_switched_session_closes_under_the_old_id() {
        let mut ctx = PaneContext::default();
        let mut out: Vec<String> = Vec::new();
        {
            let mut emit = |b: &[u8]| out.push(text(b));
            ctx.sync(&mut emit, "s-old", Some(("remote", 1)));
            ctx.sync(&mut emit, "s-new", Some(("remote", 1)));
        }
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(out[1], "\x1b]3008;end=letibot-s-old-p1\x1b\\");
        assert_eq!(
            out[2],
            "\x1b]3008;start=letibot-s-new-p1;type=remote;comm=letibot-tui\x1b\\"
        );
    }

    /// The way out writes to stdout (captured here: this path has no tty handle left) and clears
    /// the state, so `Drop` after a `/restart` handover has nothing left to say twice.
    #[test]
    fn close_leaves_nothing_for_drop_to_say() {
        let mut ctx = PaneContext::default();
        ctx.sync(|_: &[u8]| {}, "s-1", Some(("remote", 3)));
        assert!(ctx.take_end().is_some(), "the context is open");
        ctx.sync(|_: &[u8]| {}, "s-1", Some(("remote", 3)));
        ctx.close();
        assert!(ctx.open.is_none(), "the state is cleared, not only written");
        assert!(ctx.take_end().is_none(), "a second way out says nothing");
    }
}

/// Tell the terminal what it speaks, and under tmux open this pane's passthrough before the first
/// upload. A tmux that does not answer leaves the pane as it was.
fn set_features(app: &mut App, f: rano::term::Features) {
    let pane = std::env::var("TMUX_PANE").ok();
    if let Some(args) = pane_passthrough_args(f, pane.as_deref()) {
        // Bounded: a hung tmux server must not hold the first frame.
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let _ = tmux_said(&args, Duration::from_millis(500));
    }
    app.set_features(f);
}

/// Wait up to `timeout` for the terminal or a decoder's wake descriptor; true when the terminal
/// itself has input to read.
fn poll_media(
    term: &Terminal,
    wake: Option<std::os::fd::RawFd>,
    timeout: std::time::Duration,
) -> bool {
    let mut fds = [
        libc::pollfd {
            fd: term.raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let n = if wake.is_some() { 2 } else { 1 };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: `fds` is a live initialised array of `n` pollfds and its count is passed.
    let r = unsafe { libc::poll(fds.as_mut_ptr(), n, ms) };
    r > 0 && fds[0].revents & libc::POLLIN != 0
}

/// Has this head's terminal gone away?
///
/// A shot or tap driver starts a head on a pty, reads it, and dies without killing it. The head
/// survives with a descriptor that reads EOF, answers every write with `EIO` and reports
/// `POLLHUP`, and the loop it is left in paints a whole frame per pass for nobody: 51 of these
/// held lab2x1 at load ~95 on 2026-12-31 and voided a production model gate.
///
/// The kernel's own ending is not the mechanism here. `SIGHUP` on a hang-up goes to the terminal's
/// foreground process group and to the session holding the line as *controlling*, and a head a
/// driver started in the background belongs to neither; a head spawned by a process that BLOCKS
/// `SIGHUP` (the bridge does, so everything under it does) inherits that mask and never takes the
/// signal even when it is addressed. So the head asks its own descriptor, once a pass, and the
/// same answer covers the read (EOF) and the write (`EIO`): both are this hang-up.
fn terminal_is_gone(term: &Terminal) -> bool {
    let mut fd = libc::pollfd {
        fd: term.raw_fd(),
        // Asking for nothing costs nothing: `POLLERR`, `POLLHUP` and `POLLNVAL` are reported
        // whether or not they were asked for, so this never waits.
        events: 0,
        revents: 0,
    };
    // SAFETY: one live initialised `pollfd`, and the count passed is 1.
    let n = unsafe { libc::poll(&mut fd, 1, 0) };
    n > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// One read of the terminal, as this head's keys: whatever `Terminal::events` returns  -
/// at most ~100 ms of quiet, the `VMIN=0 VTIME=1` read the loops above are paced by - mapped
/// through [`crate::app::key_of`]. The bytes that read consumed are `Terminal::raw_input`.
fn read_keys(term: &Terminal) -> Vec<crate::app::Key> {
    term.events()
        .into_iter()
        .filter_map(crate::app::key_of)
        .collect()
}

/// One read of the terminal with the editor pane's share taken out, then rano's work between events: what comes
/// back is this head's keys and the raw bytes a `!term` pane reads. The live loop and `--replay` both read here.
fn read_routed(term: &Terminal, app: &mut App) -> (Vec<crate::app::Key>, Vec<u8>) {
    // Keys a click typed come first, and stand for this read: a click on `esc closes` is the
    // Esc key, by the route a keypress takes (see `app::keyhints`), and the terminal is read
    // again on the next pass.
    let injected = app.take_injected();
    if !injected.is_empty() {
        let (keys, _) = app.route(rano::term::decode(&injected));
        app.editor_tick(Instant::now());
        return (keys, Vec::new());
    }
    // A viewer that needs a tick before the next terminal read - a model spinning, a video
    // waiting on its decoder - polls the decoder's wake descriptor beside the terminal, for no
    // longer than its own deadline. Nothing readable means nothing to read.
    if let Some((wake, wait)) = app.media_wait()
        && wait < crate::app::READ_PACE
        && !poll_media(term, wake, wait)
    {
        app.editor_tick(Instant::now());
        return (Vec::new(), Vec::new());
    }
    // Held stream text is released on the clock, so the read comes back at the pacer's beat.
    let wait = match (app.editor_wait(), app.stream_wait()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let (events, raw) = match wait {
        Some(wait) if wait < crate::app::READ_PACE && !term.poll(wait) => (Vec::new(), Vec::new()),
        // The same read as bytes: the pane's program reads what the person's terminal sent and not this head's
        // decoding of it, and `ctrl-\` is a byte `key_of` maps to nothing, so this head never sees it.
        _ => {
            let events = term.events();
            (events, term.raw_input())
        }
    };
    // The cell-size report, if this read is where it landed: the terminal answered a question the
    // head asked, and the decoder swallowed the answer as the unknown CSI it is, so these bytes are
    // the only place it exists. It overrides the window size's number, which a HiDPI terminal may
    // be reporting in logical pixels.
    if let Some(px) = cell_report(&raw) {
        app.report_cell_px(px);
    }
    let (keys, rano_took) = app.route(events);
    // Bytes rano read are not a `!term` pane's: `ctrl-\` is rano's replace, and a byte the editor consumed must not
    // reach the pane's way-out scan as though the terminal had sent it at a pane.
    let raw = if rano_took { Vec::new() } else { raw };
    // rano's work between events, before the frame - rano's rule for a host.
    app.editor_tick(Instant::now());
    (keys, raw)
}

#[cfg(test)]
mod flag_tests {
    use super::*;

    /// Every row the table holds is one this parser reads, and the help prints it, checked in
    /// both directions.
    #[test]
    fn the_help_lists_every_flag_the_table_holds() {
        let help = usage();
        for f in FLAGS {
            for name in f.names {
                assert!(
                    help.contains(name),
                    "the help does not print {name}, which this head reads"
                );
                let mut args = vec![(*name).to_string()];
                for _ in 0..f.value.map(|v| v.split_whitespace().count()).unwrap_or(0) {
                    args.push("x".into());
                }
                if let Err(e) = parse(&args) {
                    assert!(
                        !e.contains("unknown argument"),
                        "{name} is in the table and the parser has no arm for it: {e}"
                    );
                }
            }
        }
    }

    /// A removed flag is refused BY NAME, with what replaced it — not read as something else.
    #[test]
    fn a_removed_flag_is_refused_by_name_with_its_replacement() {
        for (name, why) in REMOVED {
            let e = parse(&[(*name).to_string()])
                .err()
                .expect("a removed flag is refused");
            assert!(e.contains(name), "{name}: {e}");
            assert!(e.contains(why), "{name} must name its replacement: {e}");
            assert!(!e.contains("unknown argument"), "{name}: {e}");
            assert!(usage().contains(name), "the help should say {name} is gone");
        }
    }

    /// Every flag the launcher hands the head is one the head reads: a flag removed here and
    /// left in `scripts/letibot` refuses every start.
    #[test]
    fn the_launcher_passes_only_flags_the_head_reads() {
        let script = include_str!("../../../scripts/letibot");
        let mut checked = 0;
        let mut lines = script.lines();
        while let Some(line) = lines.next() {
            let Some(rest) = line.trim_start().strip_prefix("exec \"$HEAD\"") else {
                continue;
            };
            let mut call = rest.to_string();
            while call.trim_end().ends_with('\\') {
                call = call.trim_end().trim_end_matches('\\').to_string();
                call.push(' ');
                call.push_str(lines.next().unwrap_or_default());
            }
            for word in call.split_whitespace().filter(|w| w.starts_with("--")) {
                assert!(
                    find(word).is_some(),
                    "scripts/letibot passes {word}: {line}"
                );
                checked += 1;
            }
        }
        assert!(
            checked >= 6,
            "found {checked} flags on the launcher's head calls"
        );
    }

    /// No spelling appears in two rows: a name that means two flags resolves by table order.
    #[test]
    fn no_flag_appears_twice() {
        let mut seen: Vec<&str> = Vec::new();
        for f in FLAGS {
            for name in f.names {
                assert!(!seen.contains(name), "{name} appears twice in the table");
                seen.push(name);
            }
        }
        for (name, _) in REMOVED {
            assert!(
                !seen.contains(name),
                "{name} is removed and still in the table"
            );
        }
    }
}

#[cfg(test)]
mod passthrough_tests {
    use super::*;
    use rano::term::Proto;

    /// tmux's `allow-passthrough on` forwards only from a pane in the window a client shows, so
    /// an upload made while the head's window is in the background never reaches the terminal and
    /// its card stays a grid of placeholders. The head widens its own pane to `all`.
    ///
    /// The same option is what carries a desktop notice, and that one matters more: a notification
    /// is written precisely when nobody is looking at this window, so a pane that may not pass
    /// anything through is a seat that asks and is never heard.
    #[test]
    fn behind_tmux_the_head_lets_its_own_pane_pass_pictures_while_hidden() {
        let kitty_behind_tmux = rano::term::Features {
            proto: Proto::KittyPassthrough,
            tmux: true,
            notify: true,
            ..rano::term::Features::ALL
        };
        assert_eq!(
            pane_passthrough_args(kitty_behind_tmux, Some("%3")),
            Some(vec![
                "set-option".to_string(),
                "-p".into(),
                "-t".into(),
                "%3".into(),
                "allow-passthrough".into(),
                "all".into(),
            ])
        );
        // A tmux that speaks no pictures at all still gets the option, for the notice's sake.
        let no_pictures = rano::term::Features {
            proto: Proto::None,
            tmux: true,
            notify: true,
            ..rano::term::Features::ALL
        };
        assert!(
            pane_passthrough_args(no_pictures, Some("%3")).is_some(),
            "a notice a hidden pane may not carry is a seat nobody hears"
        );
        for (what, f) in [
            (
                "no tmux",
                rano::term::Features {
                    tmux: false,
                    notify: true,
                    proto: Proto::None,
                    ..rano::term::Features::ALL
                },
            ),
            (
                "no notify",
                rano::term::Features {
                    tmux: true,
                    notify: false,
                    proto: Proto::None,
                    ..rano::term::Features::ALL
                },
            ),
            (
                "a direct kitty terminal",
                rano::term::Features {
                    tmux: false,
                    notify: false,
                    proto: Proto::Kitty,
                    ..rano::term::Features::ALL
                },
            ),
            (
                "a direct iterm one",
                rano::term::Features {
                    tmux: false,
                    notify: false,
                    proto: Proto::Iterm,
                    ..rano::term::Features::ALL
                },
            ),
        ] {
            assert_eq!(pane_passthrough_args(f, Some("%3")), None, "{what}");
        }
        assert_eq!(pane_passthrough_args(kitty_behind_tmux, None), None);
        assert_eq!(pane_passthrough_args(kitty_behind_tmux, Some("")), None);
    }

    /// The one word tmux gives about a pane behind another, and the three shapes that are not it.
    #[test]
    fn the_pane_is_in_front_only_when_tmux_says_all_three() {
        assert!(
            pane_is_front("1:1:1"),
            "active pane, active window, attached"
        );
        for said in ["0:1:1", "1:0:1", "1:1:0", "", "1:1:1 extra"] {
            assert!(!pane_is_front(said), "{said:?} is not in front");
        }
    }
}
