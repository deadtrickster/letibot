//! A head asking a question about an idle session must not open a turn on it.
//!
//! The pane publisher (`bridge::panes::serve`, one round every `PUBLISH_MS` = 5 s) asks for the
//! status of every session a seat holds, and the `idle_exit` field of that answer makes the daemon
//! re-read `providers.toml` - a job for the thread that owns the harness, asked through
//! `Registry::follow_settings`. It was rung as a WAKE, so every idle session walked the turn door
//! about 17k times a day and each one was metered as `wake|none`: a delivery with nothing to
//! deliver. The job is still asked, still answered, and the wake door is not touched.
//!
//! Every wait here is an arrival, and every arrival is one the round asked for by name. A round
//! appends a provider no earlier write named and waits for the `Settings` frame carrying it: only a
//! follow job that read the file after that write can put it there. The follow job runs on the
//! session's own thread, and the wake door pops before that thread reaches its job queue, so a wake
//! the door rang is in the account BEFORE the frame that proves the round. Reading the account at
//! that frame is the whole proof; no deadline decides anything.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::daemon::Daemon;
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Dialect, OutcomeSaid, Parts, Sessions};
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame, SettingRow};
use letibot_sessionlog::registry::Registry;
use letibot_tools::mode::Mode;

/// Rounds of the ringer's question, each moving the file first. The rounds are the subject.
const ROUNDS: usize = 6;

const GOOD: &str = "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n";
const ADDED: &str = "\n[provider.x]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
                     key = \"none\"\nmodel = \"x-model\"\n";

/// The provider round `n` appends, and the `model` choice that names it. Nothing published before
/// that write can carry it, which is what makes the frame the event of THIS round's follow job
/// rather than one more answer off a queue.
fn round_block(n: usize) -> String {
    format!(
        "\n[provider.r{n}]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"none\"\nmodel = \"r{n}-model\"\n"
    )
}

fn round_marker(n: usize) -> String {
    format!("r{n}/r{n}-model")
}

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

/// Every wake the daemon said, readable from the thread that runs the daemon and from the thread
/// that runs the rounds. Only one session's rows are this test's account: the same daemon rings
/// its review queue while the rounds run.
#[derive(Default)]
struct WakeAccount {
    rows: Mutex<Vec<(String, u128)>>,
    came: Condvar,
}

impl WakeAccount {
    fn say(&self, session: &str, at_ms: u128) {
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((session.to_string(), at_ms));
        self.came.notify_all();
    }

    /// This session's rows, taken out: the round's reading, and the start of the next one's.
    fn take(&self, session: &str) -> Vec<(String, u128)> {
        let mut rung = Vec::new();
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(sid, at)| {
                if sid == session {
                    rung.push((sid.clone(), *at));
                    false
                } else {
                    true
                }
            });
        rung
    }

    /// This session's rows, leaving the account as it is.
    fn of(&self, session: &str) -> Vec<(String, u128)> {
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(sid, _)| sid == session)
            .cloned()
            .collect()
    }

    /// Block until a wake names this session: the door that IS a wake, proven to reach this sink
    /// by an arrival rather than by a deadline passing.
    fn wait_for(&self, session: &str) {
        let mut g = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        while !g.iter().any(|(sid, _)| sid == session) {
            g = self.came.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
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
/// second head, a wake, the log's own rows are not this test's subject. The frame IS the wait:
/// a box that needs a minute is not a box that failed, and a stream that CLOSES without one is the
/// failure. A daemon that hangs without answering is nextest's to notice - `slow-timeout` kills a
/// hung test at 60 s x 10 - not a timer inside the test that a slow machine would trip.
fn settings_where(
    rx: &std::sync::mpsc::Receiver<ServerFrame>,
    want: impl Fn(&[SettingRow]) -> bool,
    why: &str,
) {
    loop {
        match rx.recv() {
            Ok(ServerFrame::Settings { rows }) if want(&rows) => return,
            Ok(_) => {}
            Err(e) => panic!("the head's frame stream ended before {why}: {e}"),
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

    let account = Arc::new(WakeAccount::default());
    let driver = {
        let socket = socket.clone();
        let registry = registry.clone();
        let session = session.to_string();
        let providers = providers.clone();
        let account = account.clone();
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

            // The positive control, rung before anything is denied: the door that IS a wake still
            // reaches this sink. The nudge did not become the only thing that can release a parked
            // reader, and what follows is not a test that passes because nothing is ever said.
            registry.bell().ring_wake(&session);
            account.wait_for(&session);
            let the_rings_own = account.take(&session);

            // Premise one: a head's question is answered at all.
            head.settings().expect("the request goes out");
            settings_where(&rx, |rows| !models(rows).is_empty(), "the first answer");

            // Premise two: the door is live. `x/x-model` is in no row published before this write,
            // so the frame that names it came from the follow job THIS request asked for.
            std::fs::write(&providers, format!("{GOOD}{ADDED}")).expect("the door is appended");
            touch_later(&providers);
            head.settings().expect("the request goes out");
            settings_where(
                &rx,
                |rows| models(rows).iter().any(|m| m == "x/x-model"),
                "the followed rows",
            );

            // Whatever the daemon rang on its way in is not this test's subject - an opened
            // session is put to work, and that wake is the daemon's own. It is all HERE now: the
            // ring popped at the session thread's own take, and a take is what stands between the
            // open and the follow job that just published. Dropped; the rounds start clear.
            let woke_on_the_way_in = account.take(&session);

            // The rounds. Each moves the file with a provider no earlier round wrote, so the frame
            // naming that round's marker is the event of THIS round's follow job - and at the base
            // the wake the door rang was said on that same thread BEFORE the push, not after it.
            let mut file = format!("{GOOD}{ADDED}");
            for round in 0..ROUNDS {
                file.push_str(&round_block(round));
                std::fs::write(&providers, &file).expect("the round's door is appended");
                touch_later(&providers);
                head.settings()
                    .unwrap_or_else(|e| panic!("round {round}: the request goes out: {e}"));
                let marker = round_marker(round);
                settings_where(
                    &rx,
                    move |rows| models(rows).iter().any(|m| m == &marker),
                    "this round's own rows",
                );
                let rung = account.take(&session);
                assert!(
                    rung.is_empty(),
                    "round {round} of a head's question opened {} wake(s) on an idle session \
                     (this session's rings: {rung:?}; its own control ring: {the_rings_own:?}; \
                     on its way in: {woke_on_the_way_in:?})",
                    rung.len(),
                );
            }
        })
    };
    {
        let account = account.clone();
        daemon.run(&mut sessions, move |sid, outcome| {
            if matches!(outcome, OutcomeSaid::Wake(_)) {
                account.say(sid, the_start.elapsed().as_millis());
            }
        });
    }
    // The driver is over - ended or panicked - and its guard closed the registry, so this drop
    // JOINS the session's own thread. A wake rung by a round and popped only on the way out is
    // said before that thread leaves, so what the account does not hold here was never rung. The
    // join closes the account; the last round's arrival does not, because the door pops at the
    // take after it.
    drop(sessions);
    if let Err(payload) = driver.join() {
        std::panic::resume_unwind(payload);
    }
    let rung = account.of(session);
    assert!(
        rung.is_empty(),
        "the settings-follow walked the wake door: {} wake(s) were said for the idle session by \
         the time its own thread left (rings: {rung:?})",
        rung.len(),
    );
}
