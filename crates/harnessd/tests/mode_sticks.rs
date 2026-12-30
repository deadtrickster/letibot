//! A session keeps the approval mode it was put at, on every way it continues: `allow-all` until
//! the person narrows it, and a narrowing until they widen it. One test per path; each runs every
//! way a session is started, in both directions, and names every cell that lost its mode.
//!
//! The restarts name a `--mode` that argues with the session's own: `writes-allowed` (what an
//! attach passes) against `allow-all`, and `allow-all` against a narrowing.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::{Registry, now_ms};
use letibot_tools::mode::Mode;
use letibot_transcript::TranscriptItem;

mod support;

use support::stub::{answer_probe, is_probe, read_request};
use support::wait::{PATIENCE, wait_until};

const SESSION: &str = "s-sticks";
const SIBLING: &str = "s-sibling";
const SEAT: &str = "box/cc-starter";
const ANSWER: &str = "the stub answered";
const DAY: u64 = 24 * 60 * 60 * 1000;

/// A loopback model: one plain answer, or a 503 for ever.
fn door(answers: bool) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            std::thread::spawn(move || {
                let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    return;
                }
                let (status, kind, body) = if answers {
                    (
                        "200 OK",
                        "text/event-stream",
                        format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                             data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                             data: [DONE]\n\n"
                        ),
                    )
                } else {
                    (
                        "503 Service Unavailable",
                        "application/json",
                        "{\"error\":{\"message\":\"down\"}}".to_string(),
                    )
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.flush();
            });
        }
    });
    port
}

/// This binary's own box, once: no live door, scratch XDG dirs, and three stub models - `grok` is
/// the one that is down.
fn own_box() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        letibot_testenv::isolate();
        let dir = letibot_paths::config_dir().expect("the scratch config dir");
        std::fs::create_dir_all(&dir).expect("the config dir");
        let section = |name: &str, port: u16| {
            format!("[{name}]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{port}/v1/chat/completions\"\n")
        };
        std::fs::write(
            dir.join("providers.toml"),
            format!(
                "# Written by crates/harnessd/tests/mode_sticks.rs.\n{}{}{}",
                section("deepseek", door(true)),
                section("glm", door(true)),
                section("grok", door(false)),
            ),
        )
        .expect("providers.toml");
        // SAFETY: every test of this binary comes through this `OnceLock` before it starts a
        // thread, so nothing reads the environment while it is written.
        unsafe {
            for key in ["DEEPSEEK_API_KEY", "GLM_API_KEY", "GROK_API_KEY", "XAI_API_KEY"] {
                std::env::remove_var(key);
            }
            // The scope-age restart comes at the first idle look.
            std::env::set_var("LETIBOT_REEXEC_QUIET_MS", "0");
            std::env::set_var(letibot_harnessd::room::SOCKET_ENV, room_socket());
        }
    });
}

fn room_socket() -> PathBuf {
    std::env::temp_dir().join(format!("sticks-room-{}.sock", std::process::id()))
}

/// How a session is first put at `allow-all`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    /// `letibot --mode allow-all`.
    PersonFlag,
    /// `/mode allow-all` in a TUI, confirmed on its card.
    PersonSlash,
    /// letichat's start: a root daemon on the flag, and the start's own mode frame after it.
    Chat,
    /// `leticode_start`: the flag, the seat's name, and the start's own mode frame.
    Package,
    /// `leticode_start` into a daemon already running: the seat is the session's parent edge, and
    /// it asks for the mode by name.
    PackageShared,
}

const STARTS: [Start; 5] = [
    Start::PersonFlag,
    Start::PersonSlash,
    Start::Chat,
    Start::Package,
    Start::PackageShared,
];

struct Head {
    client: HeadClient,
}

struct World {
    root: PathBuf,
    start: Start,
    provider: &'static str,
    fallback: Vec<String>,
    scope_started_ms: Option<u64>,
    room_link: bool,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
    socket: PathBuf,
    ups: usize,
    /// Mode confirmation cards any head of this world was shown.
    cards: Arc<AtomicUsize>,
    forks: Arc<AtomicUsize>,
    /// The session a `/fork` named in its own reply, once the reply has landed.
    fork_said: Arc<Mutex<Option<String>>>,
}

impl World {
    /// A session started as `start` says and standing at `allow-all`.
    fn started(start: Start, provider: &'static str, fallback: &[&str]) -> World {
        own_box();
        static N: AtomicUsize = AtomicUsize::new(0);
        let root = letibot_sessionlog::testing::scratch(&format!(
            "sticks-{}",
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("ws")).expect("the workspace");
        let mut w = World {
            root,
            start,
            provider,
            fallback: fallback.iter().map(|s| s.to_string()).collect(),
            scope_started_ms: None,
            room_link: false,
            registry: Registry::new(),
            worker: None,
            socket: PathBuf::new(),
            ups: 0,
            cards: Arc::default(),
            forks: Arc::default(),
            fork_said: Arc::default(),
        };
        match start {
            Start::PersonSlash => {
                w.up(Mode::WRITES_ALLOWED);
                w.type_mode(SESSION, Mode::ALLOW_ALL);
            }
            Start::PersonFlag => w.up(Mode::ALLOW_ALL),
            Start::PackageShared => {
                w.up(Mode::WRITES_ALLOWED);
                let mut h = w.head(SESSION, "remote");
                h.client.mode_confirm(0, "allow-all", SEAT).expect("sent");
                w.reaches(SESSION, Mode::ALLOW_ALL);
            }
            Start::Chat | Start::Package => {
                w.up(Mode::ALLOW_ALL);
                // The bridge's own frame carries nobody's consent; refused or not, it must not
                // cost the session its point.
                let mut h = w.head(SESSION, "remote");
                h.client.set_mode(0, "allow-all", false).expect("the frame");
            }
        }
        w.reaches(SESSION, Mode::ALLOW_ALL);
        w
    }

    fn db(&self) -> PathBuf {
        self.root.join("sessions.db")
    }

    fn ws(&self) -> PathBuf {
        self.root.join("ws")
    }

    /// A daemon over this world's store, its command line naming `argv`.
    fn up(&mut self, argv: Mode) {
        self.ups += 1;
        let mut cfg = Config::for_this_box(self.ws());
        cfg.dialect = Dialect::Qwen;
        cfg.seat = Seat::Leticode;
        cfg.allow_bash = false;
        cfg.vocab_gguf = None;
        cfg.web_search = None;
        cfg.permission = Vec::new();
        cfg.http_retries = 0;
        cfg.endpoint_waits = Vec::new();
        cfg.context_window = Some(200_000);
        cfg.auto_compact = false;
        cfg.fallback = self.fallback.clone();
        cfg.provider = Some(ProviderConfig {
            name: self.provider.into(),
            model: None,
            api_key: None,
            thinking: false,
        });
        cfg.store = Some(self.db());
        cfg.socket = self.root.join(format!("{}.sock", self.ups));
        cfg.session_id = SESSION.into();
        cfg.mode = argv;
        cfg.parent_seat = (self.start == Start::Package).then(|| SEAT.to_string());
        cfg.room_link = self.room_link;
        cfg.scope_started_ms = self.scope_started_ms;
        cfg.restart_after = Some(Duration::from_millis(DAY));
        self.socket = cfg.socket.clone();
        let parts: &'static Parts =
            Box::leak(Box::new(Parts::load(&cfg).expect("the byte vocabulary")));
        self.registry = Registry::new();
        let parent = (self.start == Start::PackageShared).then(|| "cc-starter".to_string());
        self.registry
            .create_under(SESSION, "", Sessions::wiring(&cfg), parent)
            .expect("the registry takes the session");
        let daemon = Daemon::serve(self.registry.clone(), &cfg.socket).expect("the socket binds");
        let registry = self.registry.clone();
        self.worker = Some(std::thread::spawn(move || {
            let mut sessions =
                Sessions::open_first(parts, cfg, registry).expect("the session opens");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        }));
        self.published(SESSION);
    }

    fn joined(&mut self) {
        if let Some(w) = self.worker.take() {
            w.join().expect("the daemon's worker");
        }
    }

    fn down(&mut self) {
        self.registry.close();
        self.joined();
    }

    /// A head that counts the confirmation cards it is shown, for as long as it is attached.
    fn head(&self, session: &str, kind: &str) -> Head {
        let (client, _hello, reader) = HeadClient::attach(
            &self.socket,
            session,
            0,
            kind,
            if kind == "tui" { "dead" } else { "letibot-mcp" },
            Caps {
                can_decide: true,
                ..Caps::default()
            },
        )
        .expect("a head attaches");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || pump(reader, tx));
        let (cards, forks, fork_said) = (
            self.cards.clone(),
            self.forks.clone(),
            self.fork_said.clone(),
        );
        std::thread::spawn(move || {
            for inb in rx {
                match inb {
                    Inbound::Frame(ServerFrame::ModeConfirm { .. }) => {
                        cards.fetch_add(1, Ordering::SeqCst);
                    }
                    Inbound::Frame(ServerFrame::Event(env))
                        if matches!(env.event, SessionEvent::TranscriptForked { .. }) =>
                    {
                        forks.fetch_add(1, Ordering::SeqCst);
                    }
                    Inbound::Frame(ServerFrame::Event(env)) => {
                        if let SessionEvent::Warning { code, detail, .. } = &env.event
                            && code == "slash"
                            && let Some(id) = fork_named(detail)
                        {
                            *fork_said.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
                        }
                    }
                    _ => {}
                }
            }
        });
        Head { client }
    }

    fn row(&self, session: &str, key: &str) -> String {
        self.registry
            .settings(session)
            .into_iter()
            .find(|r| r.key == key)
            .map(|r| r.value)
            .unwrap_or_default()
    }

    fn mode(&self, session: &str) -> String {
        self.row(session, "mode")
    }

    fn reaches(&self, session: &str, mode: Mode) {
        assert!(
            wait_until(PATIENCE, || at(&self.mode(session), mode)),
            "{:?}: `{session}` never reached `{}`: `{}`",
            self.start,
            mode.name,
            self.mode(session)
        );
    }

    fn published(&self, session: &str) {
        assert!(
            wait_until(PATIENCE, || !self.mode(session).is_empty()),
            "`{session}` never opened"
        );
    }

    /// `/mode` typed in a TUI, its `allow-all` card answered yes.
    fn type_mode(&self, session: &str, mode: Mode) {
        let mut h = self.head(session, "tui");
        h.client
            .set_mode(0, mode.name, mode.name == Mode::ALLOW_ALL.name)
            .expect("the line goes out");
        self.reaches(session, mode);
        let _ = h.client.detach();
    }

    /// Another session of this folder, open in the same daemon.
    fn sibling(&self) {
        let wiring = self.registry.wiring(SESSION);
        self.registry
            .create(SIBLING, "", wiring)
            .expect("the sibling registers");
    }

    fn project_mode(&self) -> &'static str {
        let rows = ModeStore::load(&self.db());
        if rows.is_set(&self.ws()) {
            rows.for_project(&self.ws()).name
        } else {
            "unset"
        }
    }

    fn answers(&self, session: &str) -> usize {
        let hub = self.registry.get(session).expect("the session's hub");
        hub.snapshot()
            .items
            .iter()
            .filter_map(|i| i.item.as_ref())
            .filter(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text == ANSWER))
            .count()
    }

    /// The session id the last `/fork` reply of this world named.
    fn fork_said(&self) -> Option<String> {
        self.fork_said
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn a_turn(&self, h: &mut Head) {
        let before = self.answers(SESSION);
        h.client.prompt(0, "say hello").expect("a prompt");
        assert!(
            wait_until(PATIENCE, || self.answers(SESSION) > before),
            "the turn never answered"
        );
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Whether a settings row's mode is `want`, `allow-all` under either of its names.
fn at(said: &str, want: Mode) -> bool {
    if want.name == Mode::ALLOW_ALL.name {
        said.starts_with(Mode::ALLOW_ALL.name)
    } else {
        said == want.name
    }
}

/// One path over every start and both directions. `go` gets the world and the `--mode` a restart on
/// this path is given, and answers the session that continues.
fn row(path: &str, go: impl Fn(&mut World, Mode) -> String) {
    row_on(path, "deepseek", &[], go)
}

fn row_on(
    path: &str,
    provider: &'static str,
    fallback: &[&str],
    go: impl Fn(&mut World, Mode) -> String,
) {
    let mut lost = Vec::new();
    for start in STARTS {
        for (want, argv) in [
            (Mode::ALLOW_ALL, Mode::WRITES_ALLOWED),
            (Mode::ALWAYS_ASK, Mode::ALLOW_ALL),
        ] {
            let mut w = World::started(start, provider, fallback);
            if want.name != Mode::ALLOW_ALL.name {
                w.type_mode(SESSION, want);
            }
            let session = go(&mut w, argv);
            w.published(&session);
            let (now, cards) = (w.mode(&session), w.cards.load(Ordering::SeqCst));
            let green = at(&now, want) && cards == 0;
            eprintln!(
                "MATRIX | {path} | {start:?} | {} | {}",
                want.name,
                if green { "green" } else { "RED" }
            );
            if !green {
                lost.push(format!(
                    "{start:?}: `{}` came back as `{now}`, {cards} card(s)",
                    want.name
                ));
            }
        }
    }
    assert!(lost.is_empty(), "{path}:\n  {}", lost.join("\n  "));
}

/// The session a `/fork` reply names: `forked at message N into s-…: 1 row(s) carried…`.
fn fork_named(said: &str) -> Option<String> {
    said.lines()
        .find_map(|l| l.strip_prefix("forked at message "))?
        .split(" into ")
        .nth(1)
        .map(|rest| rest.split(':').next().unwrap_or(rest).to_string())
}

fn same() -> String {
    SESSION.to_string()
}

#[test]
fn over_a_daemon_restart() {
    row("daemon restart / attach to a stopped daemon", |w, argv| {
        w.down();
        w.up(argv);
        same()
    });
}

#[test]
fn over_two_restarts() {
    row("two restarts", |w, argv| {
        w.down();
        w.up(argv);
        w.down();
        w.up(argv);
        same()
    });
}

#[test]
fn over_the_restart_verb() {
    row("/restart", |w, argv| {
        w.registry.close_for_restart();
        w.joined();
        w.up(argv);
        same()
    });
}

#[test]
fn over_a_scope_age_restart() {
    row("scope-age restart", |w, argv| {
        // A daemon whose scope is a day old stops at its first idle look, by itself.
        w.down();
        w.scope_started_ms = Some(now_ms() - DAY - 60_000);
        w.up(argv);
        w.joined();
        assert!(w.registry.is_restarting(), "the stop was not a restart");
        w.scope_started_ms = Some(now_ms());
        w.up(argv);
        same()
    });
}

#[test]
fn over_a_heads_reconnect() {
    row("TUI head reconnect / live reattach", |w, _| {
        for kind in ["tui", "remote"] {
            let mut h = w.head(SESSION, kind);
            let _ = h.client.detach();
            let _again = w.head(SESSION, kind);
        }
        same()
    });
}

#[test]
fn over_a_compaction() {
    row("compaction", |w, argv| {
        let mut h = w.head(SESSION, "tui");
        w.a_turn(&mut h);
        w.a_turn(&mut h);
        h.client.compact(0).expect("the compaction is asked for");
        assert!(
            wait_until(PATIENCE, || w.forks.load(Ordering::SeqCst) > 0),
            "the conversation never folded"
        );
        w.down();
        w.up(argv);
        same()
    });
}

#[test]
fn over_a_model_switch_now() {
    row("model switch, now", |w, argv| {
        switch(w, "now");
        w.down();
        w.up(argv);
        same()
    });
}

#[test]
fn over_a_model_switch_at_the_next_round() {
    row("model switch, next-round", |w, argv| {
        switch(w, "next-round");
        w.down();
        w.up(argv);
        same()
    });
}

fn switch(w: &World, when: &str) {
    let mut h = w.head(SESSION, "tui");
    w.a_turn(&mut h);
    h.client
        .slash(0, &format!("models glm/glm-4.6 {when}"))
        .expect("the switch");
    assert!(
        wait_until(PATIENCE, || w.row(SESSION, "model").contains("glm")),
        "the switch never applied: `{}`",
        w.row(SESSION, "model")
    );
    w.a_turn(&mut h);
}

#[test]
fn over_a_fallback_door_move() {
    row_on("fallback door move", "grok", &["glm/glm-4.6"], |w, argv| {
        let mut h = w.head(SESSION, "tui");
        h.client.prompt(0, "say hello").expect("a prompt");
        assert!(
            wait_until(PATIENCE, || w.row(SESSION, "model").contains("glm")),
            "the session never moved: `{}`",
            w.row(SESSION, "model")
        );
        w.down();
        w.up(argv);
        same()
    });
}

#[test]
fn over_a_rooms_restart() {
    row("letibot rooms restart", |w, argv| {
        let room = || letibot_room::Server::serve(&room_socket(), letibot_room::Room::new());
        w.down();
        w.room_link = true;
        let first = room().expect("the room server");
        w.up(argv);
        first.stop();
        drop(first);
        let _ = std::fs::remove_file(room_socket());
        let again = room().expect("the room server again");
        let mut h = w.head(SESSION, "tui");
        w.a_turn(&mut h);
        again.stop();
        same()
    });
}

/// A child stands where its parent does, and is reopened there with it.
#[test]
fn over_a_childs_reopen() {
    row("a child of the session, across a restart", |w, argv| {
        let child = format!("{SESSION}-sub-1");
        let open = |w: &World| {
            let wiring = w.registry.wiring(SESSION);
            w.registry
                .create_under(&child, "", wiring, Some(SESSION.into()))
                .expect("the child registers");
            w.published(&child);
        };
        open(w);
        assert_eq!(w.mode(&child), w.mode(SESSION), "the child's first open");
        w.down();
        w.up(argv);
        open(w);
        child.clone()
    });
}

/// The person moves the PROJECT from another session of the folder. That is where later sessions
/// open; this one was put somewhere by name.
#[test]
fn over_a_project_mode_change() {
    row("project-mode change, then a restart", |w, argv| {
        w.sibling();
        let other = if argv.name == Mode::ALLOW_ALL.name {
            Mode::ALLOW_ALL
        } else {
            Mode::READ_ONLY
        };
        w.type_mode(SIBLING, other);
        assert!(
            wait_until(PATIENCE, || w.project_mode() == other.name),
            "the project never moved: {}",
            w.project_mode()
        );
        w.down();
        w.up(argv);
        same()
    });
}

/// `/fork`, and the limit hook's `new_session`: the conversation goes on under a new id.
#[test]
fn over_a_fork() {
    row("fork into a new session", |w, argv| {
        let mut h = w.head(SESSION, "tui");
        w.a_turn(&mut h);
        h.client.slash(0, "fork 1").expect("the fork");
        // The fork is the session `/fork` named, and no other way of pointing at it will do:
        // the store holds every session of this folder, and the daemon's review queue opens
        // one of its own there (`is_gatekeeper_session`). "The first id that isn't mine" finds
        // THAT session whenever its row lands first, and it has no point of its own: it opens
        // at the flag's, which is the `writes allowed` this row is here to refuse.
        assert!(
            wait_until(PATIENCE, || w.fork_said().is_some()),
            "`/fork` never named the session it made"
        );
        let id = w.fork_said().expect("the fork");
        w.down();
        w.up(argv);
        let wiring = w.registry.wiring(SESSION);
        w.registry
            .create(&id, "", wiring)
            .expect("the fork reopens");
        id
    });
}

/// A program's mode frame - a package started in the person's folder - moves its own session and
/// not the folder every later session opens in.
#[test]
fn a_programs_mode_frame_leaves_the_project_alone() {
    let mut w = World::started(Start::PersonSlash, "deepseek", &[]);
    assert!(
        wait_until(PATIENCE, || w.project_mode() == Mode::ALLOW_ALL.name),
        "`/mode` records it: {}",
        w.project_mode()
    );
    w.sibling();
    let mut h = w.head(SIBLING, "remote");
    h.client.set_mode(0, "writes-allowed", false).expect("sent");
    w.reaches(SIBLING, Mode::WRITES_ALLOWED);
    assert!(wait_until(PATIENCE, || recorded(&w.db(), SIBLING)));
    // The project's row is written after the session's, so read it once the daemon has closed.
    w.down();
    assert_eq!(
        w.project_mode(),
        Mode::ALLOW_ALL.name,
        "a program narrowed the person's project"
    );
}

fn recorded(db: &Path, session: &str) -> bool {
    ModeStore::load(db).session(session).is_some()
}

/// A program asks for the `allow-all` a session already stands at: there is nothing to consent to,
/// so nobody is shown a card.
#[test]
fn asking_for_the_mode_in_force_shows_no_card() {
    for start in STARTS {
        let w = World::started(start, "deepseek", &[]);
        let _person = w.head(SESSION, "tui");
        let mut asker = w.head(SESSION, "remote");
        asker
            .client
            .mode_confirm(0, "allow-all", "box/cc-another")
            .expect("the ask");
        // A later frame on the same connection is answered after the ask was handled.
        asker.client.prompt(0, "say hello").expect("a prompt");
        assert!(
            wait_until(PATIENCE, || w.answers(SESSION) > 0),
            "{start:?}: the turn never answered"
        );
        assert_eq!(
            w.cards.load(Ordering::SeqCst),
            0,
            "{start:?}: a card was shown"
        );
        assert!(at(&w.mode(SESSION), Mode::ALLOW_ALL));
    }
}
