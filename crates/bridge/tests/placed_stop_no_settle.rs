//! A daemon that never settles its placement: `leticode_stop` still fetches the branch and sweeps
//! the checkout itself, after waiting its bound for the settle that never comes. The daemon here is
//! the registry alone - the close is acked and rung, and no worker is there to serve it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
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
fn a_stop_of_a_placement_no_daemon_settled_still_collects_the_branch() {
    let (session, short) = session_ids();
    let dir = TempDir::new("placed-no-settle");
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("bin")).expect("bin");
    std::fs::create_dir_all(root.join("home")).expect("home");
    std::fs::create_dir_all(root.join("remote-home")).expect("the fake host's home");
    let root = root.canonicalize().unwrap_or(root);

    let repo = root.join("the-repo");
    std::fs::create_dir_all(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "a test"]);
    std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "the first commit"]);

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
        "# Written by crates/bridge/tests/placed_stop_no_settle.rs — a host whose ssh is this \
         test's stub.\n\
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
    // bridge reads them.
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

    // A daemon with a registry and no worker: the close is acked and rung, and nothing serves it,
    // so the placement is never settled and no settle record is ever left.
    let registry = Registry::new();
    registry
        .create(&session, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    letibot_sessionlog::placement::write(&socket, "host:fake").expect("the placement record");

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
        host,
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
    // The placement is arranged and then simply let go: the daemon that would have settled it is
    // gone with its worker.
    let backend = SshBackend::place(&spec).expect("the placement is arranged");
    let worktree = remote_home.join("letibot-remote/the-repo").join(&short);
    assert!(worktree.is_dir(), "the checkout is on the host");
    drop(backend);

    let bridge = Bridge::new().with_settle_wait(Duration::from_millis(200));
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

    let stopped = tools::call(
        &bridge,
        "leticode_stop",
        &json!({ "session": session.as_str() }),
    )
    .expect("the stop");
    assert_eq!(stopped["stopped"], json!(true), "{stopped}");
    assert_eq!(
        stopped["daemon_settled"],
        json!(false),
        "no settle was left for the stop to report: {stopped}"
    );
    assert_eq!(
        stopped["branch_home"],
        json!(true),
        "the stop's own collect brought the branch home: {stopped}"
    );
    assert_eq!(
        stopped["branch"],
        json!(format!("remote/fake/{short}")),
        "{stopped}"
    );
    let said = stopped["branch_said"].as_str().unwrap_or_default();
    assert!(
        said.contains("collected") || said.contains("came back"),
        "the answer is the collect's own sentence: {said}"
    );
    assert!(
        !said.contains("still runs there"),
        "nothing of the session was left running on the host: {said}"
    );
    assert_eq!(
        git(&repo, &["rev-parse", &format!("remote/fake/{short}")]).trim(),
        git(&repo, &["rev-parse", "main"]).trim(),
        "the branch is in the local repository at the placement's commit: {said}"
    );
    assert!(
        !worktree.is_dir(),
        "the checkout was swept once the branch was home: {said}"
    );
    drop(bridge);
}
