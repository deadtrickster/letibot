//! `letibot --where` is the bridge's own answer, and `--ensure` starts the daemon it names.
//!
//! Drives `scripts/letibot` against a fake `harnessd` and compares what it printed with
//! `bridge::daemon::resolve`, so an outside program never re-derives the socket path.

use std::path::{Path, PathBuf};

use letibot_bridge::daemon;

/// A temp directory of this test's own.
fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-where-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// A `harnessd` that binds the socket it is given and then waits: the whole of what
/// `daemon::ensure` asks of a daemon (*is anything accepting?*). The wait is
/// [`letibot_tools::testing::write_fake_harnessd`]'s, so a case that panics or is killed leaves
/// no daemon behind.
fn fake_daemon(path: &Path) {
    letibot_tools::testing::write_fake_harnessd(path);
}

/// Is `program` on this box's `PATH`?
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// The launcher's own answer for one invocation, run from the worktree with nothing of the
/// operator's environment and `$LETIBOT_BIN` naming the fixture's binaries.
fn run(
    worktree: &Path,
    bin: &Path,
    home: &Path,
    rundir: &Path,
    args: &[&str],
) -> (bool, String, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/letibot")
        .canonicalize()
        .expect("the launcher script is in this repository");
    let out = letibot_testenv::command("bash")
        .arg(&script)
        .args(args)
        .current_dir(worktree)
        .env_clear()
        // `git` (the workspace's own resolution) and `python3` (the fake daemon) live in /usr/bin.
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", rundir)
        .env("LETIBOT_BIN", bin)
        .env("LETIBOT_ROOM_SUPERVISOR", bin.join("room"))
        // The fixture's own way out: the launcher detaches the daemon, so the parent it is
        // started under is gone by design and this test's pid is what says the run is over.
        .env("LBT_OWNER", std::process::id().to_string())
        .output()
        .expect("the launcher runs");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn where_prints_the_bridges_socket_and_ensure_starts_that_daemon() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "python3, which the fake daemon binds its socket with",
        on_path("python3"),
    ) else {
        return;
    };
    let dir = scratch("socket");
    let home = dir.join("home");
    let rundir = dir.join("rundir");
    let bin = dir.join("bin");
    let worktree = dir.join("worktree");
    for d in [&home, &rundir, &bin, &worktree] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    fake_daemon(&bin.join("harnessd"));
    // `ensure` runs `letibot --room` first. Unstubbed, that is a real coordinator nothing here
    // stops, so the fixture answers it and does nothing.
    letibot_tools::testing::write_stub(&bin.join("room"), "#!/bin/sh\nexit 0\n");
    // The launcher runs `$BIN/letibot-multi where`, so the binary under test is placed where the
    // launcher looks for it. COPIED, not linked: `current_exe()` resolves the link, and the
    // daemon binary is looked for beside it — which would be another `harnessd` than the stub.
    let me = bin.join("letibot-multi");
    std::fs::copy(env!("CARGO_BIN_EXE_letibot-multi"), &me).expect("the binary is copied");
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&me, mode).expect("the copy is executable");

    // SAFETY (Rust 2024's `unsafe` on `set_var`): this binary holds one test and no thread that
    // reads the environment has started. Every value is a path in the fixture — `$HOME`
    // included — so nothing here can reach the operator's own store, log or runtime directory.
    unsafe {
        std::env::set_var("HOME", &home);
        // Read before `$HOME/.config`, so an outer one would hide the fixture's.
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("XDG_RUNTIME_DIR", &rundir);
        std::env::remove_var("LETIBOT_SOCKET");
        std::env::remove_var("LETIBOT_LOG");
        std::env::remove_var("LETIBOT_STORE");
    }
    let d = daemon::resolve(&worktree).expect("the folder's daemon resolves");

    // 1. Nothing is listening: `--where --json` says where, and that it is down.
    let (ok, out, err) = run(&worktree, &bin, &home, &rundir, &["--where", "--json"]);
    assert!(
        ok,
        "`letibot --where --json` exited non-zero. stderr:\n{err}"
    );
    let v: serde_json::Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("stdout is one JSON object ({e}):\n{out}"));
    assert_eq!(
        v["socket"].as_str(),
        Some(d.socket.display().to_string().as_str()),
        "the socket must be what `bridge::daemon::resolve` computes — anything else is a second \
         spelling of which folder a session belongs to, and it names a socket no daemon binds. \
         It said:\n{out}"
    );
    assert_eq!(v["live"].as_bool(), Some(false), "{out}");
    assert_eq!(v["project"].as_str(), Some(d.key.as_str()), "{out}");
    assert_eq!(
        v["folder"].as_str(),
        Some(d.workspace.display().to_string().as_str()),
        "{out}"
    );

    // 2. The plain form is the path a script can take, and the state on its own line.
    let (ok, out, err) = run(&worktree, &bin, &home, &rundir, &["--where"]);
    assert!(ok, "`letibot --where` exited non-zero. stderr:\n{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some(d.socket.display().to_string().as_str()),
        "the first line is the path and nothing else:\n{out}"
    );
    assert_eq!(lines.get(1).copied(), Some("down"), "{out}");

    // 3. `--ensure` starts one, and the answer says so.
    let (ok, out, err) = run(
        &worktree,
        &bin,
        &home,
        &rundir,
        &["--where", "--ensure", "--json"],
    );
    assert!(
        ok,
        "`letibot --where --ensure --json` exited non-zero. stderr:\n{err}"
    );
    let v: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("one object ({e}):\n{out}"));
    assert_eq!(
        v["socket"].as_str(),
        Some(d.socket.display().to_string().as_str()),
        "--ensure answers about the same socket, or the panel attaches somewhere else:\n{out}"
    );
    assert_eq!(
        v["live"].as_bool(),
        Some(true),
        "the daemon was started:\n{out}\nstderr:\n{err}"
    );
    // And the two numbers a caller compares to decide whether it can attach at all: this build's,
    // and the daemon's own as it recorded it beside the socket. A daemon that wrote no record is
    // null, which is *unknown* and never this build's number by default.
    assert_eq!(
        v["this_build"].as_u64(),
        Some(u64::from(letibot_sessionlog::PROTOCOL_VERSION)),
        "the answer names the build that asked:\n{out}"
    );
    assert_eq!(
        v["protocol"],
        serde_json::Value::Null,
        "the stub daemon writes no placement record, so what it speaks is unknown:\n{out}"
    );
    assert!(
        daemon::is_up(&d.socket),
        "nothing is accepting on {} after --ensure",
        d.socket.display()
    );

    // 3b. `--ensure` against a live daemon is a READ. A panel asks every time it opens, and
    // starting a second daemon over a conversation somebody is in would end it.
    let (ok, out, err) = run(
        &worktree,
        &bin,
        &home,
        &rundir,
        &["--where", "--ensure", "--json"],
    );
    assert!(ok, "the second `--ensure` exited non-zero. stderr:\n{err}");
    let again: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("one object ({e}):\n{out}"));
    assert_eq!(again["live"].as_bool(), Some(true), "{out}");
    assert!(
        !err.contains("started a daemon"),
        "a daemon that is already live is left alone, and this call started one:\n{err}"
    );

    // 4. The record a live daemon leaves is the launcher's own, because
    // `--ls` and `--stop` read it: a daemon started here must not be invisible to them.
    let record = d.socket.with_extension("json");
    let text = std::fs::read_to_string(&record).unwrap_or_else(|e| {
        panic!(
            "no record at {} after --ensure ({e}): `letibot --ls` would not list it",
            record.display()
        )
    });
    let rec: serde_json::Value = serde_json::from_str(&text).expect("the record is JSON");
    let pid = rec["pid"].as_u64().expect("pid is a number") as i32;
    assert!(pid > 0, "{text}");

    // The fixture's daemon goes with the fixture.
    // SAFETY: signal 0 and SIGTERM to a pid this test started.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The launcher's socket for a folder is `letibot-multi where`'s, not a hash of its own: a
/// `LETIBOT_WORKSPACE` inside a checkout is that checkout's daemon, as the resolver says.
#[test]
fn the_launcher_socket_equals_where_json() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "python3, which the fake daemon binds its socket with",
        on_path("python3"),
    ) else {
        return;
    };
    // A short root: the socket path must fit `sun_path`.
    let dir = PathBuf::from(format!("/tmp/lbwj-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, rundir, bin, repo) = (
        dir.join("home"),
        dir.join("run"),
        dir.join("bin"),
        dir.join("repo"),
    );
    let sub = repo.join("sub");
    for d in [&home, &rundir, &bin, &sub] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(&repo)
        .status()
        .expect("git runs");
    assert!(git.success());
    fake_daemon(&bin.join("harnessd"));
    letibot_tools::testing::write_stub(&bin.join("room"), "#!/bin/sh\nexit 0\n");
    letibot_tools::testing::write_stub(&bin.join("head-stub"), "#!/bin/sh\necho head \"$@\"\n");
    let me = bin.join("letibot-multi");
    std::fs::copy(env!("CARGO_BIN_EXE_letibot-multi"), &me).expect("the binary is copied");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&me, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let room = dir.join("room.sock");
    let _room = std::os::unix::net::UnixListener::bind(&room).expect("bind the room");

    let env = |c: &mut std::process::Command| {
        c.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &rundir)
            .env("LETIBOT_BIN", &bin)
            .env("LETIBOT_ROOM_SOCKET", &room)
            .env("LETIBOT_ROOM_SUPERVISOR", bin.join("room"))
            .env("LBT_OWNER", std::process::id().to_string());
    };
    let mut asked = std::process::Command::new(&me);
    asked.args(["where"]).arg(&sub).arg("--json");
    env(&mut asked);
    // The copy is `ETXTBSY` while a child another test thread forked still holds its write fd.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let asked = loop {
        match asked.output() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            r => break r.expect("where runs"),
        }
    };
    let v: serde_json::Value =
        serde_json::from_slice(&asked.stdout).expect("where --json is one object");
    let socket = v["socket"].as_str().expect("a socket").to_string();

    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/letibot")
        .canonicalize()
        .unwrap();
    let mut launch = std::process::Command::new("bash");
    launch.arg(&script).arg("--new").current_dir(&sub);
    env(&mut launch);
    launch
        .env("LETIBOT_WORKSPACE", &sub)
        .env("LETIBOT_HEAD", bin.join("head-stub"))
        .stdin(std::process::Stdio::null());
    let out = launch.output().expect("the launcher runs");
    let said = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    let record = Path::new(&socket).with_extension("json");
    let pid = std::fs::read_to_string(&record)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|r| r["pid"].as_i64());
    // SAFETY: SIGTERM to the fixture daemon this test started.
    if let Some(pid) = pid {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
    assert!(out.status.success(), "the launcher refused:\n{err}");
    assert_eq!(
        said.trim(),
        format!("head --socket {socket}"),
        "the head attaches where `letibot-multi where` says:\n{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
