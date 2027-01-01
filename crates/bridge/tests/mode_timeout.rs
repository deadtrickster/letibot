//! `leticode_mode allow-all` on a session whose person does not answer, twice, over a real
//! daemon and a real seat.
//!
//! `allow-all` without a boundary is a person's answer, so the tool asks, and the ask is a wait: when
//! nobody answers within the patience the call is REFUSED - nothing was confirmed, so nothing may
//! apply. The refusal is the daemon's too: the asker takes its question back when it stops waiting,
//! so the card comes down, a late answer on it settles nothing, and the next call asks afresh with
//! nothing to supersede. Before it, the first ask stayed open and the retry settled it itself with
//! `answer: nobody`, which is what the seat read back as applied. The one thing that applies the
//! point is the operator's own answer on a card that is open.
//!
//! One test per binary: the fixture sets process-global variables before the daemon exists.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use serde_json::json;

/// What a session opens at, and what it must still be at after two unanswered asks.
const OPENING_MODE: &str = "writes allowed";
/// The consented spelling the daemon puts a bare host at when a person says yes.
const CONSENTED: &str = "allow-all (this box, consented)";

/// Generous on purpose: every wait here is for something a correct build produces in
/// milliseconds, and the assertion is what happened, not how fast.
const PATIENCE: Duration = Duration::from_secs(60);
/// The tool's own 120 s, shortened: the two asks this file is about must run out of patience,
/// and what they leave behind does not depend on how long they waited.
const ASK_PATIENCE: Duration = Duration::from_secs(2);
/// How the word an ask ends with is waited for. Short on purpose: a settle that a wrong build
/// never sends should fail this file in seconds, not in a patience a correct build never uses.
const SETTLE_PATIENCE: Duration = Duration::from_secs(10);

/// A directory that removes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The daemon, and the worktree it serves.
struct World {
    dir: TempDir,
    worktree: PathBuf,
    socket: PathBuf,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl World {
    /// A daemon with no model and no fake provider, deliberately: every fact this file is
    /// about is the gate's, and a session whose turns go nowhere still has a point. `bridge.start`
    /// sends a brief, so the first turn fails with *this session has no model*.
    fn start() -> World {
        let dir = TempDir::new("mode-timeout");
        let root = dir.path();
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        // SAFETY: this test binary runs one test, and the variables are set before the
        // daemon, any thread that reads config, or the bridge exists.
        unsafe {
            std::env::set_var("HOME", root);
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var(
                "LETIBOT_ROOM_SHORT_DIR",
                letibot_sessionlog::testing::room_short_root(&root),
            );
            std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
            std::env::remove_var("DEEPSEEK_API_KEY");
            std::env::remove_var("GLM_API_KEY");
            std::env::remove_var("LETIBOT_MODE");
            std::env::remove_var("LETIBOT_SOCKET");
        }
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        // An empty catalogue: the models table is the host's cache unless it is a fixture, and
        // an empty one says *nothing here is priced* on every machine.
        std::fs::create_dir_all(root.join("cache/letibot")).expect("cache dir");
        std::fs::write(root.join("cache/letibot/models.json"), "{}").expect("models.json");
        // An empty providers file: nothing of the operator's may decide what answers.
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            "# Written by crates/bridge/tests/mode_timeout.rs — no providers.\n",
        )
        .expect("providers.toml");
        std::fs::write(
            root.join("config/letibot/hosts.toml"),
            "# Written by crates/bridge/tests/mode_timeout.rs — no hosts.\n",
        )
        .expect("hosts.toml");
        unsafe { std::env::set_var("LETIBOT_HOSTS", root.join("config/letibot/hosts.toml")) };

        let socket = root.join("daemon.sock");
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };

        let mut cfg = Config::for_this_box(&worktree);
        cfg.dialect = Dialect::Qwen;
        // `leticode` is the unconfined seat, which is the whole premise: an unconfined
        // session is one where `allow-all` requires a confinement it has not got, so the point
        // stands on a person's answer or not at all.
        cfg.seat = Seat::Leticode;
        // No exec backend: a delegated cgroup is apparatus this box may not have, and
        // nothing in this file runs a command. The writable backend is enough for a turn that
        // only talks and for a session that only needs a point.
        cfg.allow_bash = false;
        // The byte vocabulary and no provider: this session never takes a turn, and it does not
        // need one to have an approval point.
        cfg.vocab_gguf = None;
        cfg.provider = None;
        cfg.web_search = None;
        cfg.permission = Vec::new();
        cfg.http_retries = 0;
        // A window the prompt fits inside. The byte vocabulary counts every byte of the system
        // prompt and the tool schemas as a token, so message zero is ~54k by that measure; a 32k
        // window made the harness try to compact before every turn, which is a failure per turn.
        cfg.context_window = Some(200_000);
        cfg.store = Some(root.join("sessions.db"));
        cfg.socket = socket.clone();
        cfg.session_id = "mode-daemon-session".into();

        let parts: &'static Parts = Box::leak(Box::new(
            Parts::load(&cfg).expect("a session with a byte vocabulary and no model"),
        ));
        // The store over THIS test's own fresh db, so it starts empty and still writes: the
        // session's row is what a resume reads back, so it is what "unchanged" is read from too.
        *parts.mode_store.write().unwrap() =
            letibot_harnessd::modes::ModeStore::load(&root.join("sessions.db"));

        let session = cfg.session_id.clone();
        let registry = Registry::new();
        registry
            .create(session, "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        letibot_sessionlog::placement::write(&socket, "host").expect("the record");
        let worker_registry = registry.clone();
        let worker = std::thread::spawn(move || {
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens its first session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });

        World {
            dir,
            worktree,
            socket,
            registry,
            worker: Some(worker),
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let _ = &self.dir;
    }
}

// ---------------------------------------------------------------------------
// A head that behaves like a person's terminal
// ---------------------------------------------------------------------------

/// How one confirmation ended, as the daemon told every head.
#[derive(Debug)]
struct Settled {
    applied: bool,
    answer: String,
    said: String,
}

/// A person at the session: a real head on the real socket, watching the frames the daemon
/// sends it. Not a mock - this is the *tui* kind, with `can_decide: true`, which is what makes
/// the daemon willing to put the card in front of it. Attached, and answering only when asked.
struct Person {
    client: Arc<Mutex<HeadClient>>,
    frames: mpsc::Receiver<Inbound>,
    /// Every confirmation card this head has been shown, oldest first: `(req_id, name)`.
    shown: Vec<(String, String)>,
    /// Settles read off the stream and not yet asked about. Every reader here drains ONE stream,
    /// and a settle one of them threw away is the frame the assertion after it waits for.
    settled: Vec<(String, Settled)>,
}

impl Person {
    fn attach(socket: &Path, session: &str) -> Person {
        let (client, hello, reader) =
            HeadClient::attach(socket, session, 0, "tui", "dead@lab2x1", Caps::default())
                .expect("a person's head attaches");
        assert!(
            matches!(hello, ServerFrame::Hello { .. }),
            "the daemon greets a head: {hello:?}"
        );
        let (tx, frames) = mpsc::channel();
        std::thread::spawn(move || pump(reader, tx));
        Person {
            client: Arc::new(Mutex::new(client)),
            frames,
            shown: Vec::new(),
            settled: Vec::new(),
        }
    }

    /// File a frame the stream handed over: a card and a settle go where an assertion looks for
    /// them, once each, and anything else is dropped.
    fn absorb(&mut self, inbound: Inbound) {
        match inbound {
            Inbound::Frame(ServerFrame::ModeConfirm { req_id, name, .. }) => {
                if !self.shown.iter().any(|(seen, _)| seen == &req_id) {
                    self.shown.push((req_id, name));
                }
            }
            Inbound::Frame(ServerFrame::ModeSettled {
                req_id,
                applied,
                answer,
                said,
                ..
            }) => self.settled.push((
                req_id,
                Settled {
                    applied,
                    answer,
                    said,
                },
            )),
            _ => {}
        }
    }

    /// Take the cards that arrived by now and answer none of them, the way a person who walked
    /// away does. What else arrived is FILED, not dropped: the settle of the ask being taken back
    /// is written at the moment this drain runs, and it is the next assertion's whole fact.
    fn leave_unanswered(&mut self) {
        while let Ok(inbound) = self.frames.try_recv() {
            self.absorb(inbound);
        }
    }

    /// Every settle this head has read and not yet been asked about, as `(req_id, answer)`.
    fn settles_unread(&mut self) -> Vec<(String, String)> {
        while let Ok(inbound) = self.frames.try_recv() {
            self.absorb(inbound);
        }
        std::mem::take(&mut self.settled)
            .into_iter()
            .map(|(req_id, settled)| (req_id, settled.answer))
            .collect()
    }

    /// How the card `req_id` ended, from the frame that takes it down. `None` when the daemon
    /// said nothing about it within `within`: a card left up is a question still open.
    fn settled_of(&mut self, req_id: &str, within: Duration) -> Option<Settled> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(at) = self.settled.iter().position(|(of, _)| of == req_id) {
                return Some(self.settled.remove(at).1);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let got = self.frames.recv_timeout(left);
            match got {
                Ok(inbound) => self.absorb(inbound),
                // The patience ran out: no settle came, which is the answer `None` spells.
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(e) => panic!("the person's head heard nothing more: {e}"),
            }
        }
    }

    /// Answer the card `req_id` from this head and wait for the daemon to say what became of
    /// the answer: the refusal, when the answer settled nothing. A settle that APPLIED the point
    /// is the failure this waits to catch, so it is named rather than skipped.
    fn answer_expecting_refusal(&mut self, req_id: &str, yes: bool, within: Duration) -> String {
        {
            let mut c = self.client.lock().unwrap_or_else(|e| e.into_inner());
            c.mode_consent(0, req_id, yes)
                .expect("the answer goes out on this head's own socket");
        }
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "the daemon said nothing about the answer to `{req_id}` within {within:?}"
            );
            let got = self.frames.recv_timeout(left);
            match got {
                Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => return reason,
                Ok(Inbound::Frame(ServerFrame::ModeSettled {
                    req_id: of,
                    applied: true,
                    ..
                })) if of == req_id => {
                    panic!("an answer to `{req_id}` APPLIED the point: the ask was still open")
                }
                Ok(other) => self.absorb(other),
                Err(e) => panic!("the person's head heard nothing more: {e}"),
            }
        }
    }

    /// Wait for a confirmation card this head has not seen yet and answer it. Everything else the
    /// daemon sends is skipped: the head is attached to a live session, so a reader that took an
    /// event for the answer would be wrong.
    fn answer_the_next_card(&mut self, yes: bool, within: Duration) -> (String, String) {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "no new confirmation card arrived within {within:?}"
            );
            let got = self.frames.recv_timeout(left);
            match got {
                Ok(Inbound::Frame(ServerFrame::ModeConfirm { req_id, name, .. }))
                    if !self.shown.iter().any(|(seen, _)| seen == &req_id) =>
                {
                    self.shown.push((req_id.clone(), name.clone()));
                    let mut c = self.client.lock().unwrap_or_else(|e| e.into_inner());
                    c.mode_consent(0, &req_id, yes)
                        .expect("the answer goes out on this head's own socket");
                    return (req_id, name);
                }
                Ok(other) => self.absorb(other),
                Err(e) => panic!("the person's head heard nothing more: {e}"),
            }
        }
    }
}

/// What the daemon says this session's point is, read through a watching head.
/// `can_decide: false` on purpose: a probe that could decide would BE the human head this file
/// is about.
fn mode_of(socket: &Path, session: &str) -> String {
    let (mut client, _hello, reader) = HeadClient::attach(
        socket,
        session,
        0,
        "probe",
        "settings-probe",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .expect("a watching head attaches");
    let (tx, frames) = mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));
    let deadline = Instant::now() + PATIENCE;
    let mode = loop {
        client.settings().expect("the settings are asked for");
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "the daemon never answered `Settings` with a `mode` row"
        );
        match frames.recv_timeout(left) {
            // Retried, because a session is REGISTERED before it is open. The settings are
            // published when the worker opens the harness, so a probe that asked in the window
            // before that gets an honest empty list; asking again is what a person's pane does.
            Ok(Inbound::Frame(ServerFrame::Settings { rows, .. })) => {
                if let Some(row) = rows.into_iter().find(|r| r.key == "mode") {
                    break row.value;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(_) => continue,
            Err(e) => panic!("the probe heard nothing more: {e}"),
        }
    };
    let _ = client.detach();
    mode
}

/// The mode once it has settled on `want`, or the last reading when the patience runs out.
/// Asking again cannot hide a wrong move: it never becomes `want`.
fn mode_reaches(socket: &Path, session: &str, want: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let now = mode_of(socket, session);
        if now == want || Instant::now() >= deadline {
            return now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_timed_out_allow_all_ask_is_refused_and_a_retry_asks_again() {
    let world = World::start();
    let bridge = Bridge::new();
    let worktree = world.worktree.display().to_string();
    let session = bridge
        .start(
            &worktree,
            "mode-marker: nobody answers this one",
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect("the bridge starts a session")["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    assert_eq!(
        mode_reaches(&world.socket, &session, OPENING_MODE),
        OPENING_MODE,
        "a session opens at the point it was started with"
    );
    let db = world.dir.path().join("sessions.db");
    let row_of = |db: &Path| {
        ModeStore::load(db)
            .session(&session)
            .map(|(m, consented)| (m.name.to_string(), consented))
    };
    let row_before = row_of(&db);

    // A person is at the session - so there IS a head to put the card in front of, and the
    // ask is a wait rather than a refusal at once - and answers nothing.
    let mut person = Person::attach(&world.socket, &session);

    // --- the first ask runs out of patience: refused, and nothing changed ---------------
    let first = bridge
        .set_mode_within(&session, "allow-all", ASK_PATIENCE)
        .expect_err("nobody answered, so the first ask is refused");
    assert!(
        first.contains("nobody answered within"),
        "the refusal says what happened: {first}"
    );
    person.leave_unanswered();
    assert_eq!(
        person.shown.len(),
        1,
        "the ask was a card in front of the person, once: {:?}",
        person.shown
    );
    let (card, asked) = person.shown[0].clone();
    assert_eq!(asked, "allow-all", "and named the point it was about");
    // The refusal is the daemon's too. The asker stopped waiting, so it took the question
    // back: the card is down, and how it ended says so - not `nobody`, the word a settle that
    // the NEXT call writes carried before.
    let settled = person
        .settled_of(&card, SETTLE_PATIENCE)
        .unwrap_or_else(|| {
            panic!("the ask nobody answered is still open on the daemon: the card never came down")
        });
    assert!(!settled.applied, "nothing was confirmed: {settled:?}");
    assert_eq!(
        settled.answer, "withdrawn",
        "an ask taken back is not an answer: {settled:?}"
    );
    assert!(
        settled.said.contains("took the question back"),
        "and the settle says who closed it: {settled:?}"
    );
    // And a late answer on it settles nothing - not the person's own yes, because the question
    // is closed: a consent to a question the asker no longer asks is input arriving from nowhere.
    let refused = person.answer_expecting_refusal(&card, true, SETTLE_PATIENCE);
    assert!(
        refused.contains("no mode confirmation is open"),
        "the late yes is refused by name: {refused}"
    );
    assert_eq!(
        mode_reaches(&world.socket, &session, OPENING_MODE),
        OPENING_MODE,
        "an ask nobody answered moved nothing, late answer or not"
    );

    // --- the same call again: asks again, is refused again, and nothing changed ---------
    let second = bridge
        .set_mode_within(&session, "allow-all", ASK_PATIENCE)
        .expect_err("a retry asks again; nobody answered twice, so nothing applies");
    assert!(
        second.contains("nobody answered within"),
        "the retry is a second ask that ran out of patience, not an answer: {second}"
    );
    person.leave_unanswered();
    assert_eq!(
        person.shown.len(),
        2,
        "two asks were two cards in front of the person, neither answered: {:?}",
        person.shown
    );
    assert_ne!(
        person.shown[1].0, card,
        "the retry is a NEW question, with its own id: {:?}",
        person.shown
    );
    let second_card = person.shown[1].0.clone();
    let again = person
        .settled_of(&second_card, SETTLE_PATIENCE)
        .expect("the second ask was taken back too, once the asker stopped waiting");
    assert_eq!(again.answer, "withdrawn", "{again:?}");
    // And nothing else was said about either ask: in particular no `nobody` over the first ask
    // when the retry settles it as superseded.
    let mut other = person.settles_unread();
    other.push((card.clone(), settled.answer.clone()));
    other.push((second_card.clone(), again.answer.clone()));
    assert!(
        other.iter().all(|(_, answer)| answer != "nobody"),
        "a settle that says `nobody` was written over an ask nobody answered: {other:?}"
    );
    assert_eq!(
        mode_reaches(&world.socket, &session, OPENING_MODE),
        OPENING_MODE,
        "two unanswered asks left the point where it was: {second}"
    );
    assert_eq!(
        row_of(&db),
        row_before,
        "and the row a resume reads back says the same"
    );

    // --- the operator's own answer on the ask is what applies it ----------------------
    // The ask BLOCKS until the answer settles it, so the person answers from another thread -
    // the one head that was asked all along, answering the THIRD card: the two it let pass are
    // known by id and skipped, so this is a yes on an open ask and not on a dead one.
    let answering = std::thread::spawn(move || {
        let seen = person.shown.len();
        let (req_id, asked) = person.answer_the_next_card(true, PATIENCE);
        // Answered, and still attached: the daemon reads whose hand answered off the LIVE
        // connection, so the head goes back to the test rather than dropping here.
        (person, req_id, asked, seen)
    });
    let yes = bridge
        .set_mode_within(&session, "allow-all", PATIENCE)
        .expect("a person confirmed it");
    let (_person, req_id, asked, seen) = answering.join().expect("the person's thread");
    assert_eq!(
        seen, 2,
        "the two unanswered cards were left behind, not answered late"
    );
    assert!(!req_id.is_empty(), "the card carried a request id");
    assert_eq!(asked, "allow-all", "and named the point it was about");
    assert_eq!(yes["applied"], json!(true), "{yes}");
    assert_eq!(yes["answer"], json!("yes"), "{yes}");
    assert_eq!(
        yes["mode"],
        json!(CONSENTED),
        "the point in force is the CONSENTED one, not the name that was asked for: {yes}"
    );
    assert_eq!(
        mode_reaches(&world.socket, &session, CONSENTED),
        CONSENTED,
        "the daemon's row agrees with the answer: {yes}"
    );
}
