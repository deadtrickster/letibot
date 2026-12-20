//! `/remote-control` typed in a head against a real daemon: the head sends the verb to the daemon
//! (the head keeps no list of the daemon's verbs), the daemon's answer is the verb's own, and the
//! `remote_control` settings row it publishes draws the mark on the head's status row.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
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

/// Tick until `poll` answers, or fail: the head drains the daemon's frames in a `tick`.
fn until<T>(
    link: &mut Link,
    a: &mut App,
    what: &str,
    mut poll: impl FnMut(&mut App) -> Option<T>,
) -> T {
    letibot_sessionlog::testing::wait_for(what, || {
        step(link, a, &[]);
        poll(a)
    })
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

/// The line directly above the composer's box: the status row a persistent mark rides.
fn status_row(screen: &str) -> &str {
    let lines: Vec<&str> = screen.lines().collect();
    let top = lines
        .iter()
        .position(|l| l.trim_start().starts_with('╭'))
        .expect("the composer's box is on the screen");
    lines[top - 1]
}

/// Whether the status row carries the `remote-control on` mark as its own entry (and not the
/// verb's answer sentence, which names the same words with a colon).
fn has_mark(screen: &str) -> bool {
    status_row(screen).split(" · ").any(|entry| {
        entry
            .trim()
            .trim_start_matches('·')
            .trim()
            .starts_with("remote-control on")
    })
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
        let cfg = world_cfg(&worktree, &socket, &store, &session);
        let worker = std::thread::spawn(move || {
            let parts: &'static Parts = Box::leak(Box::new(
                Parts::load(&cfg).expect("a session opens on the byte vocabulary"),
            ));
            *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens a session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });
        Daemon1 {
            dir,
            socket,
            store,
            session,
            registry,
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

    step(&mut link, &mut a, &typed("/remote-control on"));
    let during = until(&mut link, &mut a, "the verb's answer", |a| {
        let s = screen(a);
        (s.contains("remote-control: on") && s.contains("exposed to the head API")).then_some(s)
    });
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
    step(&mut link, &mut a, &typed("/remote-control status"));
    let status = until(&mut link, &mut a, "the status answer", |a| {
        let s = screen(a);
        s.contains("remote-control: on — the head API lists this session")
            .then_some(s)
    });
    assert!(has_mark(&status), "status moved nothing:\n{status}");

    // `off` clears the row, the mark and says so.
    step(&mut link, &mut a, &typed("/remote-control off"));
    let off = until(&mut link, &mut a, "the off answer", |a| {
        let s = screen(a);
        s.contains("remote-control: off").then_some(s)
    });
    assert!(off.contains("hidden from the head API"), "{off}");
    assert!(!has_mark(&off), "the mark goes with the row:\n{off}");
    assert!(
        !store.remote_control(&world.session).unwrap_or(false),
        "the row is off again"
    );

    // Bare `/remote-control` toggles: back on, and the mark rides with the row.
    step(&mut link, &mut a, &typed("/remote-control"));
    let on = until(&mut link, &mut a, "the toggle answer", |a| {
        let s = screen(a);
        (s.contains("remote-control: on") && s.contains("exposed to the head API")).then_some(s)
    });
    assert!(has_mark(&on), "the bare toggle drew no mark:\n{on}");
    assert!(
        store.remote_control(&world.session).unwrap_or(false),
        "bare `/remote-control` toggled the row on"
    );
}
