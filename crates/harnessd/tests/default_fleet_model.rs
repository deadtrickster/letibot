//! A daemon whose `[default]` names a fleet entry starts on it, and so does every child a session
//! of it spawns without a `model:`; a `[default]` naming nothing refuses the daemon, and nothing
//! starts in its place.

mod support;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use letibot_harnessd::cli::apply_default_choice;
use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::harness::Harness;
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tokencore::Vocab;
use letibot_tokencore::apparatus;
use letibot_tokencore::store::{SessionRecord, Store};
use letibot_transcript::TranscriptItem;

use support::canned::Frame;
use support::qwen::{IM_END, THINK_CLOSE, spoken};
use support::stub::{read_request, write_frames};
use support::wait::PATIENCE;

/// The child's brief: a few words, since no model ever reads them here.
const BRIEF: &str = "count the files and report";

/// How long the daemon may take to say what it decided.
const DAEMON_PATIENCE: Duration = Duration::from_secs(90);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            {
                static N: AtomicUsize = AtomicUsize::new(0);
                N.fetch_add(1, Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the temp dir");
        Self { path }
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

// ---------------------------------------------------------------------------
// The fleet entry
// ---------------------------------------------------------------------------

/// A model this fleet declares, on a loopback socket: `/props` names the GGUF it serves and qwen's
/// own template, so a daemon with no vocabulary of its own takes those weights; a turn is HELD at a
/// gate until released, which is what lets a test read the child's row while the child is open.
struct Fleet {
    port: u16,
    gate: Arc<(Mutex<bool>, Condvar)>,
    held: Arc<AtomicUsize>,
    props: Arc<AtomicUsize>,
    /// The vocabulary the answer is tokenized with, set once the harness has loaded it.
    vocab: Arc<Mutex<Option<Arc<Vocab>>>>,
}

impl Fleet {
    /// The entry, holding every turn until [`Fleet::release`].
    fn held(gguf: &Path) -> Fleet {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let template = Dialect::Qwen.wiring(None).spec().template.clone();
        let props = format!(
            r#"{{"modalities":{{"vision":false}},"default_generation_settings":{{"n_ctx":57344}},\
               "model_path":{},"chat_template":{}}}"#,
            serde_json::to_string(&gguf.display().to_string()).expect("a path serialises"),
            serde_json::to_string(&template).expect("a template serialises"),
        );
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let held = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(AtomicUsize::new(0));
        let vocab: Arc<Mutex<Option<Arc<Vocab>>>> = Arc::new(Mutex::new(None));
        let (their_gate, their_held, their_seen, their_vocab) =
            (gate.clone(), held.clone(), seen.clone(), vocab.clone());
        std::thread::spawn(move || {
            loop {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let (gate, held, seen, vocab, props) = (
                    their_gate.clone(),
                    their_held.clone(),
                    their_seen.clone(),
                    their_vocab.clone(),
                    props.clone(),
                );
                // One thread per connection: the held turn must not hold the socket a `/props`
                // probe needs.
                std::thread::spawn(move || {
                    let (line, _body) = read_request(stream.try_clone().expect("clone the socket"));
                    if line.starts_with("GET ") {
                        seen.fetch_add(1, Ordering::SeqCst);
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                             Connection: close\r\n\r\n{props}",
                            props.len()
                        );
                        let _ = stream.flush();
                        return;
                    }
                    let (lock, cv) = &*gate;
                    let mut open = lock.lock().expect("the gate");
                    while !*open {
                        held.fetch_add(1, Ordering::SeqCst);
                        open = cv.wait(open).expect("the gate");
                    }
                    let vocab = vocab
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .expect("the harness loaded the vocabulary before any turn");
                    let _ = write_frames(stream, &a_plain_answer(&vocab, "the count is forty-two"));
                });
            }
        });
        Fleet {
            port,
            gate,
            held,
            props: seen,
            vocab,
        }
    }

    /// Answer turns with frames tokenized by `vocab`.
    fn answer_with(&self, vocab: &Arc<Vocab>) {
        *self.vocab.lock().unwrap_or_else(|e| e.into_inner()) = Some(vocab.clone());
    }

    /// The entry's address, as a `[model."…"]` block writes it.
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Wait until a turn is parked at the gate.
    fn wait_until_held(&self) -> bool {
        let began = Instant::now();
        while began.elapsed() < PATIENCE {
            if self.held.load(Ordering::SeqCst) > 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn release(&self) {
        let (lock, cv) = &*self.gate;
        *lock.lock().expect("the gate") = true;
        cv.notify_all();
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        // A test that failed early must not leave a thread parked here for the rest of the suite.
        self.release();
    }
}

/// One turn that thinks, answers in plain text and ends.
fn a_plain_answer(vocab: &Vocab, answer: &str) -> Vec<Frame> {
    let thought = vocab.tokenize_text("thinking").expect("tokenizes");
    let answer_ids = vocab.tokenize_text(answer).expect("tokenizes");
    let mut frames = vec![Frame::Progress {
        total: 30,
        processed: 30,
    }];
    frames.extend(spoken(vocab, &thought));
    frames.extend(spoken(vocab, &[THINK_CLOSE]));
    frames.extend(spoken(vocab, &answer_ids));
    frames.extend(spoken(vocab, &[IM_END]));
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (thought.len() + answer_ids.len() + 2) as u64,
        n_prompt: 30,
        cache_n: 0,
    });
    frames
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

fn seed_session(store: &Path, id: &str, workspace: &Path) {
    let s = Store::open(store).expect("seeding the store");
    s.put_session(&SessionRecord {
        id: id.to_string(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: workspace.display().to_string(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .expect("the session row");
}

/// A root session's config, with the operator's files out of the way and no vocabulary of its own:
/// a daemon started for a byte vocabulary, which is what makes the entry's reported weights the
/// daemon's.
fn config(session_id: &str, store: &Path, workspace: &Path) -> Config {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = Dialect::Qwen;
    // `leticode`: unconfined, and it names `task`/`task_result`/`task_message`.
    cfg.seat = Seat::Leticode;
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = None;
    cfg
}

fn parts_for(cfg: &Config) -> Parts {
    let p = Parts::load(cfg).expect("the vocabulary must load");
    *p.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    p
}

/// The session's hub adopted into a registry the way a daemon's is, its row saying where its turns
/// go - which is the fact under test, so it is read off the config and not written by hand.
fn adopted(parts: &Parts, cfg: &Config) -> (Harness, Arc<Registry>) {
    let registry = Registry::new();
    let hub = registry.new_hub(cfg.session_id.clone());
    registry
        .adopt(
            hub.clone(),
            cfg.session_id.clone(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: cfg.dialect.family().to_string(),
                endpoint: cfg.endpoint.authority(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the session is in the registry");
    let h = Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry.clone())
        .expect("the session opens");
    (h, registry)
}

/// Wait until the child is in the registry, or say what the registry holds.
fn child_hub(registry: &Registry, mine: &str) -> Arc<letibot_sessionlog::hub::Hub> {
    let began = Instant::now();
    loop {
        if let Some(hub) = registry
            .ids()
            .into_iter()
            .find(|id| id != mine)
            .and_then(|id| registry.get(&id))
        {
            return hub;
        }
        assert!(
            began.elapsed() < PATIENCE,
            "no child ever entered the registry: {:?}",
            registry.ids()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The assistant rows a session's own log holds: what a child's turn actually said, read off the
/// session it ran in rather than off the parent's copy of it. A `task` child's answer reaches its
/// parent's transcript at the parent's next turn, and this fixture never runs one.
fn answers(hub: &letibot_sessionlog::hub::Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::SessionEvent::TranscriptContent { item, .. }
            | letibot_sessionlog::SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// A daemon whose `[default]` names a fleet entry is seated on it - address, alias, the weights the
/// entry reports - so its first session opens there, and a `task` the operator runs with no `model:`
/// opens a child whose row names the same entry.
#[test]
fn a_daemon_on_a_fleet_default_starts_on_it_and_so_do_its_children() {
    let Some(_) = apparatus::present(
        "the qwen vocabulary GGUF, which the entry serves and the harness tokenizes with",
        support::vocab::gguf().is_some_and(|g| g.is_file()),
    ) else {
        return;
    };
    let gguf = support::vocab::gguf().expect("present above");
    let dir = TempDir::new("fleet-default");
    let store = dir.path().join("sessions.db");
    let session_id = "s-fleet-default".to_string();
    seed_session(&store, &session_id, dir.path());

    let fleet = Fleet::held(&gguf);
    let providers = dir.path().join("providers.toml");
    std::fs::write(
        &providers,
        format!(
            "[model.\"local.qwe\"]\nurl = \"{}\"\nmodel = \"qwe-alias\"\nwindow = 32768\n\n\
             [default]\nprovider = \"local.qwe\"\n",
            fleet.url()
        ),
    )
    .expect("the fixture providers file");

    // The start's own door, with no `--vocab` and no `--provider`: what the file says is what answers.
    let mut cfg = config(&session_id, &store, dir.path());
    apply_default_choice(&mut cfg, Some(&providers)).expect("the entry resolves");
    assert_eq!(
        cfg.endpoint.authority(),
        format!("127.0.0.1:{}", fleet.port),
        "the daemon's address is the entry's"
    );
    assert_eq!(cfg.model, "qwe-alias");
    assert_eq!(
        cfg.vocab_gguf.as_deref(),
        Some(gguf.as_path()),
        "the weights the entry reported are the daemon's"
    );
    assert_eq!(cfg.dialect, Dialect::Qwen, "from the template it serves");
    assert!(cfg.provider.is_none(), "no door answers these turns");
    assert!(
        fleet.props.load(Ordering::SeqCst) >= 1,
        "the decision probed the entry"
    );

    let parts = parts_for(&cfg);
    fleet.answer_with(&parts.vocab);
    let (mut h, registry) = adopted(&parts, &cfg);
    assert_eq!(
        h.provider_line(),
        format!("local — qwe-alias at 127.0.0.1:{}", fleet.port),
        "the session opened on the entry"
    );

    // A `task` with no `model:` - the operator's own door, which is the round's path too.
    h.run_operator_call(
        "op-1",
        "task",
        &serde_json::json!({ "prompt": BRIEF }).to_string(),
        "dead",
    )
    .expect("the operator's call ran");
    assert!(
        fleet.wait_until_held(),
        "the child's turn never reached the entry: {:?}",
        registry.ids()
    );
    let child = child_hub(&registry, &session_id);
    let child_id = child.session_id().to_string();
    let row = registry.wiring(&child_id);
    // The row's `model` is the spawn's label - `local`, the daemon's own server - and its endpoint
    // is the fact: for this daemon, the own server IS the entry the standing choice named.
    assert_eq!(
        (row.model.as_str(), row.endpoint.as_str()),
        ("local", format!("127.0.0.1:{}", fleet.port).as_str()),
        "THE DEFECT: a child spawned without a `model:` from a session whose default is the entry \
         started on the daemon's own server instead"
    );
    fleet.release();
    // The child's own answer is what proves its turn ran on the entry: a child that was only ROUTED
    // there would never have said anything.
    let began = Instant::now();
    while answers(&child).is_empty() {
        assert!(
            began.elapsed() < PATIENCE,
            "the child never answered: {:?}",
            child
                .retained()
                .iter()
                .map(|e| &e.event)
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // A child that has answered is parked for the next message rather than ended, so the harness is
    // asked to stop it; `wait_for_children` is what proves the thread really went.
    let _ = h.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(
        h.wait_for_children(PATIENCE),
        "the child's thread did not end"
    );
    let _ = registry.remove(&session_id);
    registry.close();
}

// ---------------------------------------------------------------------------
// The daemon itself
// ---------------------------------------------------------------------------

/// A daemon started the way a person starts one - no `--provider`, no `--model` - against a
/// providers.toml of the caller's, with nothing of the operator's box reaching it. Its log is read
/// on a thread of its own, so a test can wait for one line or for the end.
struct Daemon {
    child: Child,
    socket: PathBuf,
    said: Arc<Mutex<Vec<String>>>,
    /// Set once the log's reader reached the pipe's end, so a test that waited for the process
    /// to exit reads everything it said.
    drained: Arc<std::sync::atomic::AtomicBool>,
    /// The daemon's whole world, removed once the process is gone and not before: the config it
    /// reads and the workspace it opens are in here, and it reads them seconds after the spawn.
    _dir: TempDir,
}

impl Daemon {
    /// Whether the log holds a line `held` accepts, waiting for it as long as [`DAEMON_PATIENCE`].
    fn says(&mut self, held: impl Fn(&str) -> bool) -> Option<String> {
        let began = Instant::now();
        loop {
            if let Some(line) = self
                .said
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|l| held(l))
            {
                return Some(line.clone());
            }
            if began.elapsed() >= DAEMON_PATIENCE || !self.alive() {
                return self
                    .said
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|l| held(l))
                    .cloned();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn log(&self) -> String {
        self.said
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .join("\n")
    }

    /// The process's end, waited for within [`DAEMON_PATIENCE`] and then for the last of its log;
    /// `None` if it is still running.
    fn ended(&mut self) -> Option<std::process::ExitStatus> {
        let began = Instant::now();
        let status = loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                break Some(status);
            }
            if began.elapsed() >= DAEMON_PATIENCE {
                break None;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        while !self.drained.load(Ordering::SeqCst) && began.elapsed() < DAEMON_PATIENCE {
            std::thread::sleep(Duration::from_millis(20));
        }
        status
    }

    /// SIGTERM, the orderly stop every daemon takes.
    fn terminate(&mut self) {
        // SAFETY: `kill` with a child pid this test owns and a valid signal number.
        let rc = unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(rc, 0, "kill -TERM");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(tag: &str, providers: &str) -> Daemon {
    let dir = TempDir::new(tag);
    let home = dir.path().join("home");
    let config = dir.path().join("config/letibot");
    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::create_dir_all(home.join("logs")).expect("logs dir");
    std::fs::write(config.join("providers.toml"), providers).expect("providers.toml");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    // The daemon binds a second socket beside this one, `<stem>-peer.sock`, so the name has to leave
    // five bytes inside SUN_LEN. A name carrying the pid did not on a host of seven-digit pids
    // (lab2x1), and the daemon died at its bind; the directory is unique already, so the name needs nothing.
    let socket = dir.path().join("harnessd.sock");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root");
    let mut child = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"))
        .arg("--socket")
        .arg(&socket)
        .arg("--store")
        .arg(dir.path().join("sessions.db"))
        .arg("--workspace")
        .arg(&workspace)
        .arg("--session")
        .arg(format!("s-{tag}"))
        .arg("--role")
        .arg("leticode")
        .current_dir(repo)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_RUNTIME_DIR", dir.path())
        .env("LETIBOT_LANDING_ROOT", home.join("landing"))
        .env("LETIBOT_NOTES_REPO", home.join("notes"))
        .env("LETIBOT_LOGS_ROOT", home.join("logs"))
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("GLM_API_KEY")
        .env_remove("LETIBOT_PERMISSION")
        .env_remove("LETIBOT_MODE")
        .env_remove("LETIBOT_MODEL")
        .env_remove("LETIBOT_VOCAB")
        .env_remove("LETIBOT_VOCAB_GGUF")
        .env_remove("LETIBOT_ENDPOINT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("harnessd starts");
    let stderr = child.stderr.take().expect("the stderr pipe");
    let said = Arc::new(Mutex::new(Vec::new()));
    let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (mine, done) = (said.clone(), drained.clone());
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            mine.lock().unwrap_or_else(|e| e.into_inner()).push(line);
        }
        done.store(true, Ordering::SeqCst);
    });
    Daemon {
        child,
        socket,
        said,
        drained,
        _dir: dir,
    }
}

/// `[default] provider = "<a name nothing answers to>"`: the daemon refuses at its start, with the
/// sentence `/models` gives, and never comes up on a built-in door in its place.
#[test]
fn a_daemon_whose_default_names_nothing_does_not_start() {
    let mut d = start(
        "fleet-default-refused",
        "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\n\n[default]\nprovider = \"no-such-entry\"\n",
    );
    let status = d.ended().expect("the daemon exits");
    let log = d.log();
    assert_eq!(status.code(), Some(1), "a refused start exits 1: {status}");
    assert!(
        log.contains("`no-such-entry` is not a provider this box knows")
            && log.contains("this fleet declares: dense78"),
        "the refusal names the word and what this fleet has:\n{log}"
    );
    assert!(
        !log.contains("harnessd: session ") && !log.contains("takes prompts now"),
        "THE DEFECT: a daemon whose standing choice resolves to nothing came up on a door of its own:\n{log}"
    );
}

/// `[default]` names a fleet entry: the daemon comes up ON it - its banner names the entry's address
/// under the standing choice, and its session is served from there. Both spellings of the block are
/// the entry: the name on `provider`, and the name on `model` under `provider = "local"`.
#[test]
fn a_daemon_on_a_fleet_default_comes_up_on_the_entry() {
    let Some(_) = apparatus::present(
        "the qwen vocabulary GGUF, which the entry serves and the daemon tokenizes with",
        support::vocab::gguf().is_some_and(|g| g.is_file()),
    ) else {
        return;
    };
    let gguf = support::vocab::gguf().expect("present above");
    for (tag, block) in [
        (
            "fleet-default-served",
            "[default]\nprovider = \"local.qwe\"\n",
        ),
        (
            "fleet-default-by-model",
            "[default]\nprovider = \"local\"\nmodel = \"local.qwe\"\n",
        ),
    ] {
        let fleet = Fleet::held(&gguf);
        let mut d = start(
            tag,
            &format!(
                "[model.\"local.qwe\"]\nurl = \"{}\"\nmodel = \"qwe-alias\"\nwindow = 32768\n\n{block}",
                fleet.url()
            ),
        );
        let line = d
            .says(|l| l.contains("  model    qwe-alias via "))
            .unwrap_or_else(|| {
                panic!(
                    "{tag}: the daemon never said what answers its turns:\n{}",
                    d.log()
                )
            });
        assert!(
            line.contains(&format!("via 127.0.0.1:{} ", fleet.port))
                && line.contains("providers.toml"),
            "{tag}: THE DEFECT: the daemon did not come up on the entry its standing choice names: {line}"
        );
        assert!(
            d.socket.exists(),
            "{tag}: the daemon is serving, its socket bound:\n{}",
            d.log()
        );
        d.terminate();
        let status = d.ended().expect("SIGTERM ends the daemon");
        assert!(
            status.success(),
            "{tag}: the orderly stop's status: {status}\n{}",
            d.log()
        );
    }
}
