//! `/remote-control` typed in a head against a real daemon: the head sends the verb to the daemon
//! (the head keeps no list of the daemon's verbs), the daemon's answer is the verb's own, and the
//! `remote_control` settings row it publishes draws the mark on the head's status row.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, OutcomeSaid, Parts, Sessions};
use letibot_sessionlog::hub::CommandKind;
use letibot_sessionlog::registry::Registry;

use letibot_tui::app::{App, Key};
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

fn scratch(tag: &str) -> PathBuf {
    let mut p = letibot_sessionlog::testing::scratch_root();
    p.push(format!("letibot-rc-tui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("a scratch dir");
    p
}

const W: usize = 200;

fn app() -> App {
    App::new(RenderConfig {
        width: W,
        color: false,
        ..RenderConfig::default()
    })
}

fn step(link: &mut Link, a: &mut App, keys: &[Key]) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (W, 30), keys, &[], &mut sink);
}

/// Tick once on the daemon's next frame. `false` is the link closed, which must fail a wait
/// instead of letting it block on traffic that is never coming.
fn tick_on_a_frame(link: &mut Link, a: &mut App) -> bool {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick_when_the_daemon_speaks(a, (W, 30), &[], &[], &mut sink)
}

/// Tick on the daemon's own frames until `poll` answers. The wait is the reader's channel and
/// the verdict is what the head applied: no wall clock decides it, and a link that closes is a
/// failure rather than a hang.
fn until<T>(
    link: &mut Link,
    a: &mut App,
    what: &str,
    mut poll: impl FnMut(&mut App) -> Option<T>,
) -> T {
    loop {
        if let Some(got) = poll(a) {
            return got;
        }
        assert!(
            tick_on_a_frame(link, a),
            "the link closed while waiting for {what}:\n{}",
            screen(a)
        );
    }
}

/// Type one slash line and read its answer: the daemon's court reports when it has finished the
/// verb (its answer is published under the hub's head at that moment), and the head ticks on the
/// daemon's frames until it has read up to that seq. Event-driven on both sides: a link that
/// closes fails, and a reply the head dropped is already applied, so the screen says so.
fn ask(world: &Daemon1, link: &mut Link, a: &mut App, line: &str) -> String {
    step(link, a, &typed(line));
    let at = world
        .said
        .recv()
        .expect("the daemon's court finished the verb and is still running");
    while a.seq < at {
        assert!(
            tick_on_a_frame(link, a),
            "the link closed before the head read the answer to `{line}` (seq {at}):\n{}",
            screen(a)
        );
    }
    screen(a)
}

/// The keys of one typed line and its Enter, as the driver hands them to `App::key`.
fn typed(line: &str) -> Vec<Key> {
    line.chars()
        .map(Key::Char)
        .chain(std::iter::once(Key::Enter))
        .collect()
}

fn screen(a: &mut App) -> String {
    a.screen(W, 30).join("\n")
}

/// The composer box's bottom edge: the chips a persistent mark rides.
fn bottom_edge(screen: &str) -> &str {
    screen
        .lines()
        .rfind(|l| l.trim_start().starts_with('╰'))
        .expect("the composer's box is on the screen")
}

/// Whether the edge carries the `remote-control on` chip (and not the verb's answer sentence,
/// which names the same words with a colon).
fn has_mark(screen: &str) -> bool {
    bottom_edge(screen).contains("remote-control on")
}

fn world_cfg(worktree: &Path, socket: &Path, store: &Path, session: &str) -> Config {
    let mut cfg = Config::for_this_box(worktree);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.context_window = Some(200_000);
    cfg.store = Some(store.to_path_buf());
    cfg.socket = socket.to_path_buf();
    cfg.session_id = session.to_string();
    cfg
}

/// A real daemon over a real store, on a socket, with one session open.
struct Daemon1 {
    dir: PathBuf,
    socket: PathBuf,
    store: PathBuf,
    session: String,
    registry: Arc<Registry>,
    /// One `u64` per `/remote-control` verb the court finished: the log's head at that moment.
    /// The answer is already published under it, so the test waits on the daemon's own word and
    /// on the head's frames instead of on a clock - a reply that is lost fails, never hangs.
    said: std::sync::mpsc::Receiver<u64>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Daemon1 {
    fn start(tag: &str) -> Daemon1 {
        let dir = scratch(tag);
        let root = dir.clone();
        for sub in ["config/letibot", "run/letibot", "worktree"] {
            std::fs::create_dir_all(root.join(sub)).expect("a scratch subdir");
        }
        // SAFETY: this integration test binary is single-test and sets these before any thread
        // reads them; the daemon's own doors resolve their paths through them.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var("XDG_RUNTIME_DIR", root.join("run"));
            std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
            std::env::remove_var("DEEPSEEK_API_KEY");
            std::env::remove_var("GLM_API_KEY");
            std::env::remove_var("LETIBOT_MODE");
        }
        let worktree = root.join("worktree");
        let socket = root.join("run/letibot/d.sock");
        let store = root.join("sessions.db");
        let session = format!("s-rc-{tag}");
        let registry = Registry::new();
        registry
            .create(
                session.clone(),
                "",
                Sessions::wiring(&world_cfg(&worktree, &socket, &store, &session)),
            )
            .expect("a fresh registry takes the session");
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        let worker_registry = registry.clone();
        let said_registry = registry.clone();
        let said_session = session.clone();
        let (said_tx, said) = std::sync::mpsc::channel();
        let said_tx = std::sync::Mutex::new(said_tx);
        let cfg = world_cfg(&worktree, &socket, &store, &session);
        let worker = std::thread::spawn(move || {
            let parts: &'static Parts = Box::leak(Box::new(
                Parts::load(&cfg).expect("a session opens on the byte vocabulary"),
            ));
            *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens a session");
            daemon.run(&mut sessions, move |who, outcome| {
                let OutcomeSaid::Command(cmd, _) = outcome else {
                    return;
                };
                // Our own verbs only: the daemon submits none of its own into this session.
                if who != said_session
                    || !matches!(&cmd.kind, CommandKind::Slash { line } if line.starts_with("remote-control"))
                {
                    return;
                }
                if let Some(hub) = said_registry.get(&said_session)
                    && let Ok(tx) = said_tx.lock()
                {
                    let _ = tx.send(hub.head_seq());
                }
            });
            daemon.shutdown();
        });
        Daemon1 {
            dir,
            socket,
            store,
            session,
            registry,
            said,
            worker: Some(worker),
        }
    }
}

impl Drop for Daemon1 {
    fn drop(&mut self) {
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `/remote-control` from a head: the daemon answers with the verb's own sentence, turns the
/// session's row on, and the head draws the status mark from the row the daemon published.
/// Then `/remote-control status` reports it, and `/remote-control off` clears both.
#[test]
fn remote_control_from_a_head_answers_and_draws_the_mark() {
    let world = Daemon1::start("e2e");
    let mut link = Link::open(&world.socket, "", 0, "tui", "dead").expect("attach");
    let mut a = app();
    until(&mut link, &mut a, "the first Hello", |a| {
        (!a.session_id().is_empty()).then_some(())
    });
    assert_eq!(
        a.session_id(),
        world.session,
        "seated in the daemon's session"
    );
    let before = screen(&mut a);
    assert!(
        !before.contains("remote-control"),
        "not exposed, no mark and no line:\n{before}"
    );

    let during = ask(&world, &mut link, &mut a, "/remote-control on");
    assert!(
        during.contains("remote-control: on") && during.contains("exposed to the head API"),
        "the verb's answer is on the screen:\n{during}"
    );
    assert!(
        !during.contains("unknown command"),
        "the head had no verb of its own to refuse:\n{during}"
    );
    assert!(
        has_mark(&during),
        "the status mark is drawn from the published row:\n{during}"
    );
    let store = letibot_tokencore::store::Store::open(&world.store).expect("the store");
    assert!(
        store.remote_control(&world.session).unwrap_or(false),
        "the exposure is the session's row"
    );

    // `status` reports the state without moving it.
    let status = ask(&world, &mut link, &mut a, "/remote-control status");
    assert!(
        status.contains("remote-control: on — the head API lists this session"),
        "the status answer is on the screen:\n{status}"
    );
    assert!(has_mark(&status), "status moved nothing:\n{status}");

    // `off` clears the row, the mark and says so.
    let off = ask(&world, &mut link, &mut a, "/remote-control off");
    assert!(
        off.contains("remote-control: off"),
        "the off answer is on the screen:\n{off}"
    );
    assert!(off.contains("hidden from the head API"), "{off}");
    assert!(!has_mark(&off), "the mark goes with the row:\n{off}");
    assert!(
        !store.remote_control(&world.session).unwrap_or(false),
        "the row is off again"
    );

    // Bare `/remote-control` toggles: back on, and the mark rides with the row.
    let on = ask(&world, &mut link, &mut a, "/remote-control");
    assert!(
        on.contains("remote-control: on") && on.contains("exposed to the head API"),
        "the toggle answer is on the screen:\n{on}"
    );
    assert!(has_mark(&on), "the bare toggle drew no mark:\n{on}");
    assert!(
        store.remote_control(&world.session).unwrap_or(false),
        "bare `/remote-control` toggled the row on"
    );
}
