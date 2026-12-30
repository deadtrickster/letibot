//! `leticode_stop` of a placed session waits for the daemon's own settle and reports it: the
//! branch's home, what the sweep freed, and no pid of the settle's own marked ssh step named as a
//! process of the session still running there. One test: the hosts file, the ssh program and the
//! directory the branch comes home to are process facts, set before the bridge exists.
//!
//! The daemon's half is played by a worker thread that settles the placement it opened, and holds
//! its own marked process on the host while the stop asks - the state a real close is in for the
//! seconds between its ack and its last step on that machine.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};
use letibot_sessionlog::server::serve_registry;
use letibot_tools::ExecBackend;
use letibot_tools::builtins::task::Placement;
use letibot_tools::exec::Egress;
use letibot_tools::remote::{Host, Mise, Paths, SshBackend, SshSpec};
use serde_json::json;

/// This run's session id, whose last eight characters name the checkout and the branch, and that
/// short id. Both belong to this process: the host is this machine, and its liveness check reads
/// every `/proc/*/environ` for `LETIBOT_SESSION=<this id>`, so a fixture id shared with another run
/// going on at the same time names that run's marked command as this session's and holds the sweep.
fn session_ids() -> (String, String) {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tail = format!("{:x}{:x}", std::process::id(), n);
    let short: String = tail
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (format!("s-{tail}"), short)
}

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

#[test]
fn a_stop_of_a_placed_session_reports_the_daemons_settle_and_no_stale_pid() {
    let (session, short) = session_ids();
    let dir = TempDir::new("placed-stop");
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("bin")).expect("bin");
    std::fs::create_dir_all(root.join("home")).expect("home");
    std::fs::create_dir_all(root.join("remote-home")).expect("the fake host's home");
    // Resolved, because the remote resolves it: `pwd -P` on the far side turns `/var` into
    // `/private/var`, and the path the sweep names would differ for a reason that is not the stop.
    let root = root.canonicalize().unwrap_or(root);

    let repo = root.join("the-repo");
    std::fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "a test"]);
    std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "the first commit"]);

    // The fake ssh: flags ignored, the last argument is the remote command, and `HOME` is the
    // machine's - so `root = "~/letibot-remote"` is expanded there, on this box.
    let ssh = root.join("bin").join("ssh");
    let remote_home = root.join("remote-home");
    letibot_tools::testing::write_stub(
        &ssh,
        &format!(
            "#!/bin/bash\n\
             [ $# -eq 0 ] && exit 0\n\
             [ -n \"${{LETIBOT_STUB_PROBE:-}}\" ] && exit 0\n\
             export PATH='{bin}':$PATH\n\
             export HOME='{home}'\n\
             for last; do :; done\n\
             exec bash -lc \"$last\"\n",
            bin = root.join("bin").display(),
            home = remote_home.display()
        ),
    );

    let hosts = root.join("hosts.toml");
    std::fs::write(
        &hosts,
        "# Written by crates/bridge/tests/placed_stop.rs — a host whose ssh is this test's stub.\n\
         [host.fake]\nhostname = \"fake.invalid\"\nuser = \"tester\"\n\
         root = \"~/letibot-remote\"\nmise = false\n",
    )
    .expect("hosts.toml");
    let config = root.join("config/letibot");
    std::fs::create_dir_all(config.join("keys")).expect("the keys directory");
    std::fs::write(config.join("keys/fake"), b"a fixture key").expect("the key");
    std::fs::write(
        config.join("known_hosts"),
        "fake.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
    )
    .expect("the host key");
    let socket = root.join("daemon.sock");

    // SAFETY: this test binary is one test, and these are set before the registry, the ssh or the
    // bridge reads them. `HOME` and the XDG directories are here so nothing of the operator's
    // decides an answer this file asserts.
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("LETIBOT_HOSTS", &hosts);
        std::env::set_var("LETIBOT_SSH", &ssh);
        std::env::set_var("LETIBOT_SOCKET", &socket);
        std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
    }

    // The daemon's registry and its socket, with the placement record a real daemon writes.
    let registry = Registry::new();
    registry
        .create(&session, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    letibot_sessionlog::placement::write(&socket, "host:fake").expect("the placement record");

    // The placement the daemon's open arranged, on the fake host.
    let host = Host {
        name: "fake".into(),
        hostname: "fake.invalid".into(),
        user: Some("tester".into()),
        key: None,
        path: Vec::new(),
        root: "~/letibot-remote".into(),
        mise: Some(Mise::Off),
        ..Host::default()
    };
    let spec = SshSpec {
        host: host.clone(),
        name: session.clone(),
        source: repo.clone(),
        writable: true,
        exec: true,
        ssh: Some(ssh.clone()),
        paths: Some(Paths::from_env()),
        bound: Some(Duration::from_secs(20)),
        place_bound: None,
        egress: Egress::Denied,
        confine: Some(false),
        vm: false,
        env: Vec::new(),
        env_secrets: Vec::new(),
        grants: Vec::new(),
        dotenv: letibot_tools::dotenv::Settings::default(),
        askpass: None,
    };
    let backend = SshBackend::place(&spec).expect("the placement is arranged");
    let worktree = remote_home.join("letibot-remote/the-repo").join(&short);
    assert!(worktree.is_dir(), "the checkout is on the host");

    // The worker: it serves the close the stop rings and settles the placement, held at its own
    // marked process for the seconds the bridge's stop is asking.
    let (under_way_tx, under_way_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let worker_registry = registry.clone();
    let worker_session = session.clone();
    let worker = std::thread::spawn(move || {
        loop {
            match worker_registry.next_work_until(Some(Instant::now() + Duration::from_millis(100)))
            {
                WorkOrIdle::Work(Work::Close(id, _)) if id == worker_session => {
                    // The settle's own ssh steps carry the session's mark on that machine. Held here
                    // until the test lets it go, a racing collect reads that pid as the session still
                    // running there - which is the report this test exists to keep out of the answer.
                    let mut marked = std::process::Command::new("sleep")
                        .arg("30")
                        .env(
                            "LETIBOT_SESSION",
                            format!("{worker_session}-{}-1", std::process::id()),
                        )
                        .spawn()
                        .expect("a process carrying the session's mark");
                    let _ = under_way_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(60));
                    let _ = marked.kill();
                    let _ = marked.wait();
                    let said = backend
                        .close()
                        .expect("the settle says where its work went");
                    eprintln!("the settle said: {said}");
                    return;
                }
                WorkOrIdle::Work(_) | WorkOrIdle::Idle => {}
                WorkOrIdle::Closed => return,
            }
        }
    });

    let bridge = Bridge::new();
    tools::call(
        &bridge,
        "leticode_attach",
        &json!({
            "worktree": repo.display().to_string(),
            "session": session.as_str(),
            "watch_only": false,
        }),
    )
    .expect("the bridge joins the session");
    // The settle is let go a moment after it is under way: the stop asks while the settle's own
    // marked process stands on the host, which is the window the answer must not read.
    std::thread::spawn(move || {
        if under_way_rx.recv_timeout(Duration::from_secs(30)).is_ok() {
            std::thread::sleep(Duration::from_millis(1200));
        }
        let _ = release_tx.send(());
    });

    let stopped = tools::call(
        &bridge,
        "leticode_stop",
        &json!({ "session": session.as_str() }),
    )
    .expect("the stop");
    let _ = worker.join();
    assert_eq!(stopped["stopped"], json!(true), "{stopped}");
    assert_eq!(stopped["closed"], json!(true), "{stopped}");
    assert_eq!(
        stopped["daemon_settled"],
        json!(true),
        "the stop reports the settle the daemon left, not a sweep of its own: {stopped}"
    );
    assert_eq!(
        stopped["branch_home"],
        json!(true),
        "the branch came home on the daemon's own settle: {stopped}"
    );
    assert_eq!(
        stopped["branch"],
        json!(format!("remote/fake/{short}")),
        "the answer names the branch the work comes home on: {stopped}"
    );
    let said = stopped["branch_said"].as_str().unwrap_or_default();
    assert!(
        said.contains("freed"),
        "the answer carries what the settle freed on the host: {said}"
    );
    assert!(
        !said.contains("still runs there"),
        "the settle's own marked step was read as a process of the session: {said}"
    );
    assert_eq!(
        git(&repo, &["rev-parse", &format!("remote/fake/{short}")]).trim(),
        git(&repo, &["rev-parse", "main"]).trim(),
        "the branch is in the local repository at the placement's commit: {said}"
    );
    assert!(
        !worktree.is_dir(),
        "the checkout the settle freed is gone from the host: {said}"
    );
    // The placement is a remote one, and the bridge never ran a collect of its own.
    assert_eq!(
        Placement::parse("host:fake").expect("the placement spelling"),
        Placement::Remote("fake".into())
    );
    drop(bridge);
}
