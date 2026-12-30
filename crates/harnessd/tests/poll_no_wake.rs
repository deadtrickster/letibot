//! A head asking a question about an idle session must not open a turn on it.
//!
//! The pane publisher (`bridge::panes::serve`, one round every `PUBLISH_MS` = 5 s) asks for the
//! status of every session a seat holds, and the `idle_exit` field of that answer makes the daemon
//! re-read `providers.toml` - a job for the thread that owns the harness, asked through
//! `Registry::follow_settings`. It was rung as a WAKE, so every idle session walked the turn door
//! about 17k times a day and each one was metered as `wake|none`: a delivery with nothing to
//! deliver. The job is still asked, still answered, and the wake door is not touched.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::daemon::Daemon;
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Dialect, OutcomeSaid, Parts, Sessions};
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame, SettingRow};
use letibot_sessionlog::registry::Registry;
use letibot_tools::mode::Mode;

/// How long a frame, a job or a wake on its way may take. Generous: this only has to outlast a
/// loaded box, and a thread that is never told would wait for ever.
const PATIENCE: Duration = Duration::from_secs(30);
/// Rounds of the ringer's question with nothing moved, and the gap between them: long enough that
/// the session's thread had every chance to walk the wake door, short enough to run under load.
const ROUNDS: usize = 6;
const BETWEEN: Duration = Duration::from_millis(200);

const GOOD: &str = "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n";
const ADDED: &str = "\n[provider.x]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
                     key = \"none\"\nmodel = \"x-model\"\n";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}-{n}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("ws")).expect("a workspace");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A session with a provider that is never called and no GGUF: the question is answered without a
/// turn, which is the state this test is about.
fn config(store: &Path, session: &str, workspace: &Path, providers: &Path) -> Config {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = Dialect::Qwen;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session.to_string();
    cfg.vocab_gguf = None;
    cfg.providers_file = Some(providers.to_path_buf());
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: None,
        api_key: Some("k".into()),
        thinking: false,
    });
    cfg.socket = store.with_extension("sock");
    cfg
}

/// Closing the registry is what ends `Daemon::run`. A guard rather than a call at the end of the
/// driver, because the thread that panics is exactly the one that must still stop the daemon.
struct EndsTheDaemon(Arc<Registry>);

impl Drop for EndsTheDaemon {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The `model` row's choices: what the picker draws, and the proof the follow job ran.
fn models(rows: &[SettingRow]) -> Vec<String> {
    rows.iter()
        .find(|r| r.key == "model")
        .map(|r| r.choices.clone())
        .unwrap_or_default()
}

/// The next `Settings` frame whose rows `want`. Anything that is not settings is passed over: a
/// second head, a wake, the log's own rows are not this test's subject.
fn settings_where(
    rx: &std::sync::mpsc::Receiver<ServerFrame>,
    want: impl Fn(&[SettingRow]) -> bool,
    why: &str,
) {
    let began = Instant::now();
    while let Some(left) = PATIENCE.checked_sub(began.elapsed()) {
        match rx.recv_timeout(left) {
            Ok(ServerFrame::Settings { rows }) if want(&rows) => return,
            Ok(_) => {}
            Err(e) => panic!("no such settings frame arrived in {PATIENCE:?} ({why}): {e}"),
        }
    }
    panic!("no such settings frame arrived in {PATIENCE:?} ({why})");
}

/// The mtime a second edit leaves, whatever the clock's resolution.
fn touch_later(file: &Path) {
    let later = std::fs::metadata(file).unwrap().modified().unwrap() + Duration::from_secs(2);
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(later))
        .unwrap();
}

#[test]
fn a_head_asking_a_question_runs_its_job_and_rings_no_wake() {
    let the_start = Instant::now();
    let dir = TempDir::new("poll-no-wake");
    let store = dir.path().join("sessions.db");
    let workspace = dir.path().join("ws");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, GOOD).expect("the providers file");
    let session = "s-poll-no-wake";
    let cfg = config(&store, session, &workspace, &providers);
    let modes = ModeStore::load(&store);
    modes
        .set_session(session, Mode::READ_ONLY, None)
        .expect("a session row");
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let registry = Registry::new();
    registry
        .create(session.to_string(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let socket = cfg.socket.clone();
    let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
    let mut sessions = Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("opens");

    // The wake door, counted where a wake is said: the session's own thread says every wake it
    // took through this sink. Only THIS session's are counted: the same daemon opens its
    // review-queue session while the rounds run and puts it to work, and every wake is logged so
    // a red names whose it was.
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    let wake_log = Arc::new(std::sync::Mutex::new(Vec::<(String, u128)>::new()));
    let driver = {
        let socket = socket.clone();
        let registry = registry.clone();
        let session = session.to_string();
        let providers = providers.clone();
        let counted = wakes.clone();
        let logged = wake_log.clone();
        std::thread::spawn(move || {
            let _ends = EndsTheDaemon(registry.clone());
            let (mut head, _hello, mut r) =
                HeadClient::attach(&socket, &session, 0, "tui", "panes", Caps::default())
                    .expect("the head attaches");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                while let Ok(frame) = r.read() {
                    if tx.send(frame).is_err() {
                        return;
                    }
                }
            });

            // The premise: the rows are the file's as the session opened on it, and no `x/` door
            // is in them yet.
            head.settings().expect("the request goes out");
            settings_where(&rx, |rows| !models(rows).is_empty(), "the first answer");

            // The file moves under the running session. The next question brings the answer that
            // the follow job republished, so the DOOR is proven live before the wake is denied:
            // this is not a test that passes because nothing reached the session at all.
            std::fs::write(&providers, format!("{GOOD}{ADDED}")).expect("the door is appended");
            touch_later(&providers);
            head.settings().expect("the request goes out");
            settings_where(
                &rx,
                |rows| models(rows).iter().any(|m| m == "x/x-model"),
                "the followed rows",
            );

            // Whatever the daemon rang on its way in is not this test's subject - an opened
            // session is put to work, and that wake is the daemon's own - so the measurement
            // starts from a count that has settled.
            std::thread::sleep(BETWEEN);
            let began_wakes = counted.load(Ordering::SeqCst);

            // The ringer's rounds, with nothing moved: each is answered, and none of them is a
            // wake. At the base every one of these rang the session's own reader, and each ring
            // was said here and metered as a delivery that delivered nothing.
            for round in 0..ROUNDS {
                head.settings()
                    .unwrap_or_else(|e| panic!("round {round}: the request goes out: {e}"));
                settings_where(&rx, |rows| !models(rows).is_empty(), "an answer to a round");
                std::thread::sleep(BETWEEN);
            }
            let opened = counted.load(Ordering::SeqCst) - began_wakes;
            let every_wake = logged.lock().unwrap().clone();
            assert_eq!(
                opened, 0,
                "six rounds of a head's question opened {opened} wake(s) on an idle session \
                 (every wake this daemon said since it opened, at ms: {every_wake:?})"
            );

            // And the door that IS a wake still reaches the same thread, at once: the nudge did
            // not become the only thing that can release a parked reader.
            registry.bell().ring_wake(&session);
            let began = Instant::now();
            while counted.load(Ordering::SeqCst) == began_wakes && began.elapsed() < PATIENCE {
                std::thread::sleep(Duration::from_millis(20));
            }
            let woke = counted.load(Ordering::SeqCst) - began_wakes;
            assert!(
                woke >= 1,
                "a real ring did not reach the session's own thread within {PATIENCE:?}"
            );
        })
    };
    daemon.run(&mut sessions, move |sid, outcome| {
        if matches!(outcome, OutcomeSaid::Wake(_)) {
            let at = the_start.elapsed().as_millis();
            wake_log.lock().unwrap().push((sid.to_string(), at));
            if sid == session {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    if let Err(payload) = driver.join() {
        std::panic::resume_unwind(payload);
    }
}
