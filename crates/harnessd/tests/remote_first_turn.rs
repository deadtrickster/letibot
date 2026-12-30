//! A package's brief is queued while its checkout is still being made: the daemon binds its socket
//! before it opens the session, and opening it is the placement. A fake host holds that step, which
//! pins that nothing runs until the checkout exists - and what a refused one tells the head.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame};

mod support;

use support::stub::{answer_probe, is_probe, read_request};
use support::wait::PATIENCE;

/// This run's own session id, whose last eight characters name the checkout, the branch and the
/// ledger. The fake host is this box, so a shared id would have a close read another run's
/// still-marked process as this session's and refuse to sweep - and this suite holds a marked step
/// on the box for seconds at a time.
static SESSION: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(letibot_tools::testing::session_id);
const SHORT: &str = "01abcdef";

/// The arranging step the fake host can hold: the checkout, after which nothing is arranged and
/// before the first command.
const CHECKOUT: &str = "git worktree add";

/// What the fake host says when it is told to refuse the checkout.
const NO_ROOM: &str = "fatal: the fake host has no room for a checkout";

/// How long the held step may be held: the step runs under the call bound (`STEP_BOUND`, 20 s),
/// and a hold past it is a timeout this test did not mean.
const HOLD: Duration = Duration::from_secs(10);

#[test]
fn a_brief_queued_while_the_checkout_is_made_runs_only_once_it_exists_and_in_it() {
    let fake = Fake::serve();
    let mut rig = Rig::new(&fake.url);
    let _daemon = rig.start();
    let socket = rig.socket.clone();

    // The daemon has bound its socket and is inside the placement, held AT the checkout: the socket
    // answers, the checkout is not there, and the session has no worker yet.
    let held_since = rig.wait_for_the_hold();
    assert!(
        !rig.worktree().exists(),
        "the hold is before the checkout, so there is none yet: {}",
        rig.worktree().display()
    );

    // What `leticode_start` does the moment the socket is up: it attaches and queues the brief.
    let (mut head, hello, reader) =
        HeadClient::attach(&socket, SESSION.as_str(), 0, "mcp", "cc@fixture", caps())
            .expect("attach");
    assert!(
        matches!(&hello, ServerFrame::Hello { session_id, .. } if session_id == SESSION.as_str()),
        "the head lands on the package's session: {hello:?}"
    );
    let _ended = drain(reader);
    head.prompt(0, "zz-marker-brief: say where you are")
        .expect("the brief is queued");

    // Nothing of the session has run: the model was not asked, no command reached the host, and the
    // checkout still is not there. The pause is what gives a turn that started too early somewhere
    // to show; the facts are the three reads.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        fake.rounds(),
        0,
        "the model was asked before the checkout existed"
    );
    assert!(
        rig.launchers().is_empty(),
        "a command of the session started before the checkout existed: {:?}",
        rig.launchers()
    );
    assert!(
        !rig.ssh_calls().iter().any(|c| c.contains("setsid bash")),
        "a command of the session reached the host before the checkout existed: {:?}",
        rig.ssh_calls()
    );
    assert!(!rig.worktree().exists(), "still held: no checkout yet");

    // The host finishes the checkout, and only then does the turn run.
    rig.release(held_since);
    wait_until("the model's two rounds", || fake.rounds() >= 2);
    wait_until("the command's exit status", || {
        rig.launchers()
            .iter()
            .any(|sh| sh.with_extension("exit").is_file() && sh.with_extension("out").is_file())
    });

    // The one line of the prompt that says where the session works names the checkout on the host,
    // as its own tools spell it - not the worktree of the box that placed it.
    let asked = fake.body(0).expect("the first round");
    assert!(
        asked.contains(&format!("works in `{}`", rig.worktree().display())),
        "the model is told the tree its tools read: …{}…",
        &asked[asked
            .find("works in")
            .map(|a| a.saturating_sub(40))
            .unwrap_or(0)
            ..(asked
                .find("works in")
                .map(|a| a + 160)
                .unwrap_or(asked.len().min(200)))]
    );
    assert!(
        !asked.contains(&format!("works in `{}`", rig.repo.display())),
        "the placing box's path is not where the tools read"
    );

    // And the command ran THERE, in the checkout: its launcher `cd`s to it, and `pwd` printed it.
    // The path is quoted only where the shell needs it to be, so both spellings are the same line.
    let text = std::fs::read_to_string(&rig.launchers()[0]).expect("the launcher");
    let bare = format!("cd {} || exit 97", rig.worktree().display());
    let quoted = format!("cd '{}' || exit 97", rig.worktree().display());
    assert!(
        text.lines().any(|l| l.trim() == bare || l.trim() == quoted),
        "the launcher starts in the checkout: {text}"
    );
    let said =
        std::fs::read_to_string(rig.launchers()[0].with_extension("out")).expect("the output");
    assert_eq!(
        Path::new(said.trim()),
        rig.worktree(),
        "`pwd` in the session's first command is the checkout"
    );
    head.stop(0, "the test").expect("the stop is sent");
}

#[test]
fn a_checkout_that_cannot_be_made_is_said_to_the_head_that_queued_the_brief() {
    let fake = Fake::serve();
    let mut rig = Rig::new(&fake.url);
    let _daemon = rig.start();
    let held_since = rig.wait_for_the_hold();

    let (mut head, hello, reader) = HeadClient::attach(
        &rig.socket,
        SESSION.as_str(),
        0,
        "mcp",
        "cc@fixture",
        caps(),
    )
    .expect("attach");
    assert!(matches!(hello, ServerFrame::Hello { .. }));
    let frames = drain(reader);
    head.prompt(0, "zz-marker-brief: never run")
        .expect("the brief is queued");

    // The host refuses the checkout, and the daemon - which has a head on its socket and a brief in
    // the hub - owes that head the reason rather than "shutting down".
    std::fs::write(rig.dir.join("fail"), NO_ROOM).expect("the refusal");
    rig.release(held_since);
    let bye = frames
        .wait_for_bye(Duration::from_secs(60))
        .unwrap_or_else(|| {
            panic!(
                "the head was never told the daemon was leaving: {}",
                rig.log()
            )
        });

    assert!(
        bye.contains("placing this session on fake"),
        "the reason names the placement: {bye}"
    );
    assert!(
        bye.contains("checking the branch out") && bye.contains(NO_ROOM),
        "and the step that failed, in the host's own words: {bye}"
    );
    assert!(
        !bye.contains("shutting down"),
        "a close with no reason is the one thing a caller cannot act on: {bye}"
    );

    // And the brief never became a turn: the model was not asked, no command was started.
    assert_eq!(
        fake.rounds(),
        0,
        "the model was asked for a session that never opened"
    );
    assert!(rig.launchers().is_empty(), "{:?}", rig.launchers());
    assert!(
        !rig.worktree().exists(),
        "a refused checkout is not half a checkout"
    );
}

/// The bridge's attach and `letibot --continue` start a stopped folder's daemon on the session id
/// alone, so where its tools run is the session's own fact.
#[test]
fn a_session_placed_on_a_host_is_reopened_on_that_host() {
    let fake = Fake::serve();
    let mut rig = Rig::new(&fake.url);
    std::fs::write(rig.dir.join("release"), b"go").expect("nothing is held here");
    rig.start();
    assert_eq!(rig.placement(), "host:fake", "the start named the host");
    rig.a_turn(&fake, "zz-marker-brief: say where you are");
    rig.stop();

    let before = rig.ssh_calls().len();
    rig.start_with(&[]);
    assert_eq!(
        rig.placement(),
        "host:fake",
        "a reopen that names no placement keeps the session's: {}",
        rig.log()
    );
    rig.a_turn(&fake, "zz-marker-again");
    assert!(
        rig.ssh_calls().len() > before,
        "and its tools were placed on the host again: {}",
        rig.log()
    );
    rig.stop();

    // A placement the line names wins, and is what the next reopen keeps.
    rig.start_with(&["--where", "host"]);
    assert_eq!(rig.placement(), "host", "{}", rig.log());
    rig.a_turn(&fake, "zz-marker-here");
    rig.stop();
    rig.start_with(&[]);
    assert_eq!(rig.placement(), "host", "{}", rig.log());
}

/// A recorded host this box no longer declares refuses the reopen: running the tools here instead
/// would work in another tree.
#[test]
fn a_session_whose_host_is_no_longer_declared_is_not_reopened_here() {
    let fake = Fake::serve();
    let mut rig = Rig::new(&fake.url);
    std::fs::write(rig.dir.join("release"), b"go").expect("nothing is held here");
    rig.start();
    rig.a_turn(&fake, "zz-marker-brief: say where you are");
    rig.stop();

    std::fs::write(rig.home.join(".config/letibot/hosts.toml"), "").expect("no hosts");
    rig.start_with(&[]);
    let mut child = rig.child.take().expect("the daemon");
    let ended = support::wait::wait_until(PATIENCE, || matches!(child.try_wait(), Ok(Some(_))));
    if !ended {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(ended, "it came up without its host: {}", rig.log());
    let log = rig.log();
    assert!(
        log.contains("fake") && log.contains("--where host"),
        "the refusal names the host and the way to run here: {log}"
    );
}

// ---------------------------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------------------------

/// Wait for `what`, or fail saying what never happened.
fn wait_until(what: &str, cond: impl Fn() -> bool) {
    if !support::wait::wait_until(PATIENCE, cond) {
        panic!("waited {PATIENCE:?} for {what}");
    }
}

fn caps() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// Read the head's socket on its own thread, keeping the last `Bye`: a socket nobody reads fills,
/// and the daemon's goodbye is the frame this test is about.
struct Frames {
    bye: Mutex<Option<String>>,
}

impl Frames {
    fn wait_for_bye(&self, within: Duration) -> Option<String> {
        let began = Instant::now();
        while began.elapsed() < within {
            if let Some(why) = self.bye.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Some(why);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

fn drain(
    mut reader: letibot_sessionlog::wire::FrameReader<std::os::unix::net::UnixStream>,
) -> Arc<Frames> {
    let frames = Arc::new(Frames {
        bye: Mutex::new(None),
    });
    let kept = frames.clone();
    std::thread::spawn(move || {
        loop {
            match reader.read::<ServerFrame>() {
                Ok(ServerFrame::Bye { reason }) => {
                    *kept.bye.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    });
    frames
}

/// The fake host and the placing box: a temporary home the `ssh` runs commands against, a
/// repository to send, the ssh material, and the switches that hold or refuse the checkout.
struct Rig {
    dir: PathBuf,
    /// The daemon's `HOME`: its ssh material, its config and its store.
    home: PathBuf,
    /// The fake host's `HOME`, so `root = "~/letibot-remote"` is expanded there.
    host: PathBuf,
    /// The session's workspace on the placing box, which is what gets bundled.
    repo: PathBuf,
    socket: PathBuf,
    ssh_log: PathBuf,
    daemon_log: PathBuf,
    child: Option<Child>,
}

impl Rig {
    fn new(model: &str) -> Rig {
        let scratch = letibot_sessionlog::testing::scratch("remote-first-turn");
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).expect("the scratch dir");
        // Resolved, because the fake host resolves its root with `pwd -P`.
        let dir = scratch.canonicalize().unwrap_or(scratch);
        let bin = dir.join("bin");
        let home = dir.join("home");
        let host = dir.join("host");
        let config = home.join(".config/letibot");
        for d in [
            bin.clone(),
            home.clone(),
            config.clone(),
            home.join("data"),
            home.join("logs"),
            host.clone(),
        ] {
            std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display()));
        }
        // The runtime dir is this user's alone, or ssh will not put a control socket in it.
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(home.join("run"))
                .expect("the runtime dir");
        }

        // The fake ssh: every flag ignored, the last argument run locally with `HOME` on the "host".
        // It records each call, HOLDS the one that makes the checkout until released, and refuses
        // it instead when told to - which is what makes the ordering and the failure deterministic.
        let ssh = bin.join("ssh");
        let ssh_log = dir.join("ssh.log");
        letibot_tools::testing::write_stub(
            &ssh,
            &format!(
                "#!/bin/bash\n\
                 [ $# -eq 0 ] && exit 0\n\
                 printf 'ARGV %s\\n' \"$*\" >> '{log}'\n\
                 export PATH='{bin}':$PATH\n\
                 export HOME='{host}'\n\
                 for last; do :; done\n\
                 case \"$last\" in *'{checkout}'*)\n\
                 \x20 : > '{entered}'\n\
                 \x20 n=0\n\
                 \x20 while [ ! -f '{release}' ]; do n=$((n+1)); [ $n -gt 400 ] && break; sleep 0.05; done\n\
                 \x20 if [ -f '{fail}' ]; then echo '{no_room}' >&2; exit 128; fi ;;\n\
                 esac\n\
                 exec bash -lc \"$last\"\n",
                log = ssh_log.display(),
                bin = bin.display(),
                host = host.display(),
                checkout = CHECKOUT,
                entered = dir.join("hold.entered").display(),
                release = dir.join("release").display(),
                fail = dir.join("fail").display(),
                no_room = NO_ROOM,
            ),
        );

        let repo = dir.join("the-repo");
        std::fs::create_dir_all(&repo).expect("the repository");
        git(&repo, &["init", "-q", "-b", "main"]);
        letibot_tools::testing::repo_config(&repo);
        std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "-q", "-m", "the first commit"]);

        // The model on loopback, and the one command this test's turn runs admitted without a head
        // to ask: a package has nobody at a terminal.
        std::fs::write(
            config.join("providers.toml"),
            format!(
                "# crates/harnessd/tests/remote_first_turn.rs — a fake on loopback.\n\
                 [deepseek]\nkey = \"sk-not-used\"\nurl = \"{model}\"\n"
            ),
        )
        .expect("providers.toml");
        std::fs::write(
            config.join("permission.json"),
            "{\"bash\": {\"pwd*\": \"allow\"}}\n",
        )
        .expect("permission.json");
        // `mise = false`: this host is a directory on the box running the test, and a mise probe
        // would wrap every command in this box's own.
        let hosts = config.join("hosts.toml");
        std::fs::write(
            &hosts,
            "[host.fake]\nhostname = \"fake.invalid\"\nuser = \"tester\"\nroot = \"~/letibot-remote\"\n\
             mise = false\n",
        )
        .expect("hosts.toml");
        // letibot's own ssh material: the dedicated key and the host key already accepted, without
        // both of which `Ssh::connect` refuses the placement.
        let paths = letibot_tools::remote::Paths::in_home(&home);
        std::fs::create_dir_all(paths.keys()).expect("the keys directory");
        std::fs::write(paths.default_key("fake"), b"a dedicated key").expect("the key");
        std::fs::write(
            paths.known_hosts(),
            "fake.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
        )
        .expect("the host key");

        let socket = dir.join("harnessd.sock");
        let daemon_log = dir.join("daemon.log");
        Rig {
            socket,
            dir,
            home,
            host,
            repo,
            ssh_log,
            daemon_log,
            child: None,
        }
    }

    /// The daemon exactly as the bridge starts a package's: `--host`, the session id it was told,
    /// a leticode seat with a shell and no queue.
    fn start(&mut self) -> &mut Self {
        self.start_with(&["--host", "fake"])
    }

    /// The same daemon with `placed` as everything the line says about where its tools run.
    fn start_with(&mut self, placed: &[&str]) -> &mut Self {
        let out = std::fs::File::create(&self.daemon_log).expect("the daemon's log");
        let err = out.try_clone().expect("a second handle on the log");
        let mut cmd = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"));
        cmd.arg("--socket")
            .arg(&self.socket)
            .arg("--store")
            .arg(self.home.join("store"))
            .arg("--workspace")
            .arg(&self.repo)
            .arg("--session")
            .arg(SESSION.as_str())
            .arg("--role")
            .arg("leticode")
            .arg("--bash")
            .arg("--no-queue")
            .arg("--provider")
            .arg("deepseek")
            .args(placed)
            .current_dir(&self.dir)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_RUNTIME_DIR", self.home.join("run"))
            .env(
                "LETIBOT_HOSTS",
                self.home.join(".config/letibot/hosts.toml"),
            )
            .env("LETIBOT_SSH", self.dir.join("bin/ssh"))
            .env("LETIBOT_LANDING_ROOT", self.home.join("landing"))
            .env("LETIBOT_NOTES_REPO", self.home.join("notes"))
            .env("LETIBOT_LOGS_ROOT", self.home.join("logs"))
            .env_remove("DEEPSEEK_API_KEY")
            .env_remove("GLM_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        self.child = Some(cmd.spawn().expect("harnessd starts"));
        self
    }

    /// Stop the daemon as `letibot --stop` does, and wait until it is gone.
    fn stop(&mut self) {
        let mut child = self.child.take().expect("a daemon to stop");
        // SAFETY: the pid is this test's own unreaped child.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        wait_until("the daemon to stop", || {
            std::os::unix::net::UnixStream::connect(&self.socket).is_err()
        });
        child.wait().expect("the daemon is reaped");
    }

    /// Where the daemon now on the socket says its tools run.
    fn placement(&self) -> String {
        wait_until("the daemon to record its placement", || {
            letibot_sessionlog::placement::read(&self.socket).is_some()
        });
        letibot_sessionlog::placement::read(&self.socket).expect("read a moment ago")
    }

    /// One turn, so the session is open and stored.
    fn a_turn(&self, fake: &Fake, text: &str) {
        wait_until("the daemon to bind its socket", || {
            std::os::unix::net::UnixStream::connect(&self.socket).is_ok()
        });
        let before = fake.rounds();
        let (mut head, _, reader) = HeadClient::attach(
            &self.socket,
            SESSION.as_str(),
            0,
            "mcp",
            "cc@fixture",
            caps(),
        )
        .expect("attach");
        let _frames = drain(reader);
        head.prompt(0, text).expect("the prompt is queued");
        wait_until("the model to be asked", || fake.rounds() > before);
    }

    /// Where the checkout lands on the fake host.
    fn worktree(&self) -> PathBuf {
        self.host
            .join("letibot-remote")
            .join("the-repo")
            .join(SHORT)
    }

    /// The launchers the session's commands left: one `<n>.sh` per command, in its ledger there.
    fn launchers(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = std::fs::read_dir(
            self.host
                .join("letibot-remote")
                .join(".letibot-jobs")
                .join(SHORT),
        )
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| x == "sh")
                        && !p.to_string_lossy().ends_with(".deadline.sh")
                })
                .collect()
        })
        .unwrap_or_default();
        out.sort();
        out
    }

    /// Every call the fake `ssh` was handed, in order: what reached the host.
    fn ssh_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.ssh_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("ARGV ").map(str::to_string))
            .collect()
    }

    /// Until the daemon is inside the placement and held at the checkout: its socket accepts (it
    /// bound before it opened the session) and the fake host has entered the held step. When that
    /// was seen, so the release can be checked against the step's own bound.
    fn wait_for_the_hold(&self) -> Instant {
        wait_until("the daemon to bind its socket", || {
            std::os::unix::net::UnixStream::connect(&self.socket).is_ok()
        });
        wait_until("the placement to reach the checkout", || {
            self.dir.join("hold.entered").exists()
        });
        Instant::now()
    }

    /// Let the held step go, and say so if it was held past its bound: the step then timed out,
    /// and a failure after that would be about the timeout and not about this test's subject.
    fn release(&self, held_since: Instant) {
        assert!(
            held_since.elapsed() < HOLD,
            "held for {:#?}, past the step's own bound",
            held_since.elapsed()
        );
        std::fs::write(self.dir.join("release"), b"go").expect("the release");
    }

    /// What the daemon said, for a refusal that has to name where to look.
    fn log(&self) -> String {
        std::fs::read_to_string(&self.daemon_log).unwrap_or_default()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = letibot_tools::testing::git(repo)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A provider on loopback: round one calls `bash pwd`, every later round answers, and every body
/// is kept - the prompt is what this test reads.
struct Fake {
    url: String,
    rounds: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn serve() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let rounds = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let (seen, kept) = (rounds.clone(), bodies.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (seen, kept) = (seen.clone(), kept.clone());
                std::thread::spawn(move || {
                    let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                    // The daemon's probe of the door is no round: answered, and never counted.
                    if is_probe(&line, &body) {
                        let _ = answer_probe(conn);
                        return;
                    }
                    if !line.starts_with("POST") {
                        return;
                    }
                    let n = seen.fetch_add(1, Ordering::SeqCst);
                    kept.lock().unwrap_or_else(|e| e.into_inner()).push(body);
                    let _ = write_sse(conn, n);
                });
            }
        });
        Fake {
            url,
            rounds,
            bodies,
        }
    }

    fn rounds(&self) -> usize {
        self.rounds.load(Ordering::SeqCst)
    }

    fn body(&self, round: usize) -> Option<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(round)
            .cloned()
    }
}

/// One round as SSE - the frames `letibot-provider` parses, in the shape
/// `crates/harnessd/tests/command_turn.rs` serves: round 0 is a `bash` call, the rest are an answer.
fn write_sse(mut stream: std::net::TcpStream, round: usize) -> std::io::Result<()> {
    let frame = |v: serde_json::Value| format!("data: {v}\n\n");
    let mut body = String::new();
    if round == 0 {
        let arguments = serde_json::json!({ "command": "pwd" }).to_string();
        body.push_str(&frame(
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_remote_first_turn_1",
                "function": { "name": "bash", "arguments": arguments },
            }]}}]}),
        ));
        body.push_str(&frame(
            serde_json::json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ));
    } else {
        body.push_str(&frame(
            serde_json::json!({"choices":[{"delta":{"content":"zz-marker-done"}}]}),
        ));
        body.push_str(&frame(
            serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ));
    }
    body.push_str(&frame(serde_json::json!({"choices":[],"usage":{
        "prompt_tokens": 50,
        "completion_tokens": 9,
    }})));
    body.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}
