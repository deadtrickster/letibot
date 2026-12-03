//! A `providers.toml` edited while sessions are open reaches the picker without a restart: the
//! operator appended a `[provider.darwin]` block, `/models darwin/darwin-180b` worked, and the card
//! said "nothing here matches 'darw'" until the daemon restarted. A head's `Settings` now follows.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::daemon::Daemon;
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Dialect, Parts, Sessions};
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame, SettingRow};
use letibot_sessionlog::registry::Registry;
use letibot_tools::mode::Mode;

/// How long a frame on its way may take. Generous: nothing here runs a turn, so the frames are a
/// condvar wake and a socket write, and this only has to outlast a loaded box.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long a head listens for a push it is owed no more of. Nothing can make a push late here -
/// an unchanged file publishes nothing, ever - so this only has to outlast the frames in flight.
const QUIET: Duration = Duration::from_millis(750);

const GOOD: &str = "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n";
const ADDED: &str = "\n[provider.x]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
                     key = \"none\"\nmodel = \"x-model\"\n";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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

/// A session with a provider that is never called and no GGUF: nothing here runs a turn, so no
/// key and no server are needed. Its doors are the file's, which is the subject.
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
/// head's thread, because the thread that panics is exactly the one that must still stop it.
struct EndsTheDaemon(Arc<Registry>);

impl Drop for EndsTheDaemon {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The `model` row's choices: what the picker draws.
fn models(rows: &[SettingRow]) -> Vec<String> {
    rows.iter()
        .find(|r| r.key == "model")
        .map(|r| r.choices.clone())
        .unwrap_or_default()
}

/// The next `Settings` frame whose rows `want`, and how many `Settings` frames were passed to it.
fn settings_where(
    rx: &std::sync::mpsc::Receiver<ServerFrame>,
    want: impl Fn(&[SettingRow]) -> bool,
) -> (Vec<SettingRow>, usize) {
    let began = Instant::now();
    let mut passed = 0;
    while let Some(left) = PATIENCE.checked_sub(began.elapsed()) {
        match rx.recv_timeout(left) {
            Ok(ServerFrame::Settings { rows }) => {
                if want(&rows) {
                    return (rows, passed);
                }
                passed += 1;
            }
            Ok(_) => {}
            Err(e) => panic!("no such settings frame arrived in {PATIENCE:?}: {e}"),
        }
    }
    panic!("no such settings frame arrived in {PATIENCE:?}");
}

/// No `Settings` frame arrives in the window: a head is owed nothing, and a push it was not owed
/// is the defect. Everything else on the stream is not this test's subject.
fn no_settings_comes(rx: &std::sync::mpsc::Receiver<ServerFrame>) {
    let began = Instant::now();
    while let Some(left) = QUIET.checked_sub(began.elapsed()) {
        match rx.recv_timeout(left) {
            Ok(ServerFrame::Settings { rows }) => {
                panic!("the file did not move and the head was pushed {rows:?}")
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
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

/// The picker opened three times: before the edit, after it, and once more with nothing moved.
/// The `model` row's choices as the third opening drew them.
fn the_picker_after_an_edit(socket: &Path, session: &str, providers: &Path) -> Vec<String> {
    let (mut head, _hello, mut r) =
        HeadClient::attach(socket, session, 0, "tui", "picker", Caps::default())
            .expect("the head attaches");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(frame) = r.read() {
            if tx.send(frame).is_err() {
                return;
            }
        }
    });

    // Before the edit: the row is the file's as the session opened on it.
    head.settings().expect("the settings request goes out");
    let (rows, _) = settings_where(&rx, |rows| models(rows).iter().any(|m| m == "local"));
    assert!(
        !models(&rows).iter().any(|m| m.starts_with("x/")),
        "the premise: {:?}",
        models(&rows)
    );
    no_settings_comes(&rx);

    // The operator's edit, under the running daemon.
    std::fs::write(providers, format!("{GOOD}{ADDED}")).expect("the door is appended");
    touch_later(providers);

    // The picker opens: the answer is what was published, and the follow's push follows it - or,
    // on a box where the session's thread won the race to the socket, the other way round, and
    // then the answer carries the new rows too. Two frames either way, and no more.
    head.settings().expect("the settings request goes out");
    let (_, passed) = settings_where(&rx, |rows| models(rows).iter().any(|m| m == "x/x-model"));
    assert!(
        passed <= 1,
        "more than an answer and a push: {passed} passed"
    );
    if passed == 0 {
        let (rows, _) = settings_where(&rx, |_| true);
        assert!(
            models(&rows).iter().any(|m| m == "x/x-model"),
            "the answer behind the push: {:?}",
            models(&rows)
        );
    }
    no_settings_comes(&rx);

    // Nothing moved: the next opening is answered, and nothing is pushed.
    head.settings().expect("the settings request goes out");
    let (rows, _) = settings_where(&rx, |rows| models(rows).iter().any(|m| m == "x/x-model"));
    let choices = models(&rows);
    no_settings_comes(&rx);
    choices
}

#[test]
fn a_providers_file_edited_under_a_running_daemon_reaches_the_picker() {
    let dir = TempDir::new("settings-follow");
    let store = dir.path().join("sessions.db");
    let workspace = dir.path().join("ws");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, GOOD).expect("the providers file");
    let session = "s-settings-follow";
    let cfg = config(&store, session, &workspace, &providers);
    // The session's own row decides where it opens: `read-only` needs nothing from the box, and it
    // is not the point this test moves.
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

    let driver = {
        let socket = socket.clone();
        std::thread::spawn(move || {
            // Bound before the work: closing the registry is what ends `Daemon::run` however the
            // head work ends, so a panic here is a failing assertion rather than a hung test.
            let _ends = EndsTheDaemon(registry.clone());
            the_picker_after_an_edit(&socket, session, &providers)
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let choices = match driver.join() {
        Ok(choices) => choices,
        Err(payload) => std::panic::resume_unwind(payload),
    };

    assert!(
        choices.iter().any(|m| m == "x/x-model"),
        "the picker still draws the rows it read at open: {choices:?}"
    );
}
