//! What a host gate can be wrong about, as values - the invocation it builds, the exit
//! status it reads, and the row it writes. Nothing here reaches a network

use super::*;
use crate::mergequeue::gate::{GateRunner, gate_host, run_gate};

/// A temporary home with the key and the host key `Ssh::connect` insists on, and a host named
/// `lab` declared in a `hosts.toml` of this rig's own.
fn rig(name: &str) -> (PathBuf, Ssh) {
    let dir = std::env::temp_dir().join(format!(
        "letibot-gate-host-unit-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a rig");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    let paths = Paths::in_home(&home);
    std::fs::create_dir_all(paths.keys()).expect("the keys directory");
    std::fs::write(paths.default_key("lab"), b"a dedicated key").expect("the key");
    std::fs::write(
        paths.known_hosts(),
        "lab.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
    )
    .expect("the host key");
    let text = "[host.lab]\nhostname = \"lab.invalid\"\nuser = \"tester\"\n\
                root = \"~/letibot-remote\"\nmise = false\n";
    let hosts = Hosts::parse(text).expect("a hosts file");
    let host = hosts.get("lab").expect("the host").clone();
    let ssh = Ssh::connect(host, Some(PathBuf::from("/usr/bin/ssh")), paths).expect("a connection");
    (dir, ssh)
}

/// The `rsync` invocation, as a value - the flags that make a copy a copy of the *tree* and not of the
/// last gate's leftovers, and the `-e` that carries the host's declared key.
#[test]
fn the_rsync_invocation_carries_the_key_the_deletes_and_the_two_exclusions() {
    let (dir, ssh) = rig("rsync");
    let argv = rsync_argv(
        &ssh,
        Path::new("/tmp/landing/letibot-abc123"),
        "/home/dead/letibot-remote/gate/letibot-abc123/tree",
    );
    assert_eq!(
        &argv[..6],
        &[
            "-a".to_string(),
            "--delete".to_string(),
            "--exclude=/.git".to_string(),
            "--exclude=/target".to_string(),
            "-e".to_string(),
            argv[5].clone(),
        ]
    );
    // The source has a trailing slash - *the contents of this directory*, not the directory.
    assert_eq!(argv[6], "/tmp/landing/letibot-abc123/");
    // The destination is the host's own root, absolute, and NOT quoted: rsync protects its remote
    // arguments itself (`protect_args`), and quoting as well measured as a literal `\'…\'` on the
    // far side.
    assert_eq!(
        argv[7],
        "tester@lab.invalid:/home/dead/letibot-remote/gate/letibot-abc123/tree"
    );
    // `-e`: this box's ssh, the declared key, and the ControlMaster the rest of the fleet path
    // multiplexes over. Every word is quoted, because rsync runs the string through a shell.
    let rsh = &argv[5];
    assert!(rsh.starts_with("'/usr/bin/ssh' "), "{rsh}");
    assert!(rsh.contains(ssh.key().to_string_lossy().as_ref()), "{rsh}");
    assert!(
        rsh.contains(ssh.control_socket().to_string_lossy().as_ref()),
        "{rsh}"
    );
    assert!(
        rsh.contains("'StrictHostKeyChecking=yes'"),
        "the host key is checked on the host gate too: {rsh}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The files one far-side step keeps, as the launcher and the poll name them, on a tick short
/// enough to watch a real one.
fn files(tick: Tick) -> Files {
    Files {
        launcher: "/h/gate/x/run/step-0.sh".to_string(),
        pid: "/h/gate/x/run/step-0.pid".to_string(),
        out: "/h/gate/x/run/step-0.out".to_string(),
        exit: "/h/gate/x/run/step-0.exit".to_string(),
        beat: "/h/gate/x/run/step-0.beat".to_string(),
        run_beat: "/h/gate/x/run/beat".to_string(),
        tick,
    }
}

/// The launcher, as a value: the step's own text lands in a file (so it needs no quoting), the subshell
/// is a subshell, and the build cache is the host's, outside the tree.
#[test]
fn the_launcher_runs_the_step_in_a_subshell_with_the_hosts_own_cache() {
    let script = launcher_script(
        "cargo test --workspace -- --nocapture",
        "/h/gate/x/tree",
        "/h/gate/x/target",
        &files(Tick::default()),
        false,
    );
    assert!(
        script.contains(
            "( cargo test --workspace -- --nocapture ) > '/h/gate/x/run/step-0.out' 2>&1"
        ),
        "{script}"
    );
    assert!(
        script.contains("export CARGO_TARGET_DIR='/h/gate/x/target'"),
        "{script}"
    );
    assert!(
        script.contains("cd '/h/gate/x/tree' || exit 97"),
        "{script}"
    );
    assert!(
        script.contains("echo $? > '/h/gate/x/run/step-0.exit'"),
        "{script}"
    );
    // A step containing a quote of its own is written verbatim: nothing is spliced or escaped.
    let quoted = launcher_script(
        "echo \"it's fine\"",
        "/t",
        "/c",
        &files(Tick::default()),
        false,
    );
    assert!(quoted.contains("( echo \"it's fine\" )"), "{quoted}");
    // And the step keeps no core dump, whatever the host's own limit is: a step the gate kills for
    // size is not a crash anybody is owed a report about.
    assert!(
        script.lines().any(|l| l.trim() == "ulimit -Sc 0"),
        "the launcher zeroes the soft core limit before the step runs, keeping the hard: {script}"
    );
}

/// A scoped step's shell moves itself into a leaf of its user scope and enables the scope's
/// controllers there, so a tree rooted beside it caps memory; and every step makes the empty
/// firecode cache the real-cache test walks.
#[test]
fn a_scoped_step_enables_its_scope_controllers_and_every_step_makes_the_firecode_cache() {
    let scoped = launcher_script("cargo test", "/t", "/c", &files(Tick::default()), true);
    assert!(scoped.contains("BASH_ENV"), "{scoped}");
    assert!(scoped.contains("cgroup.subtree_control"), "{scoped}");
    assert!(
        scoped
            .lines()
            .any(|l| l.contains("mkdir -p") && l.contains(".cache/letibot/firecode")),
        "{scoped}"
    );
    let bare = launcher_script("cargo test", "/t", "/c", &files(Tick::default()), false);
    assert!(
        bare.lines()
            .any(|l| l.contains("mkdir -p") && l.contains(".cache/letibot/firecode")),
        "{bare}"
    );
    assert!(!bare.contains("BASH_ENV"), "{bare}");
}

/// A step that must have a cgroup of its own is started in a transient delegated scope, with the
/// project's own text quoted once inside it - and the pid file, the subshell and `$?` stay where they
/// were, because `systemd-run --scope` execs the command in place.
#[test]
fn a_step_that_needs_its_own_cgroup_is_started_in_a_delegated_scope() {
    let script = launcher_script(
        "LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace",
        "/h/gate/x/tree",
        "/h/gate/x/target",
        &files(Tick::default()),
        true,
    );
    assert!(
        script.contains(
            "( exec systemd-run --user --scope -p Delegate=yes -p CPUWeight=20 -p IOWeight=20 \
             --quiet -- bash -c 'LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace' ) > \
             '/h/gate/x/run/step-0.out' 2>&1"
        ),
        "{script}"
    );
    // The pid is still the launcher's, which is still the process group's leader: the kill reaches
    // the scope's command through the group it was forked into.
    assert!(
        script.contains("echo $$ > '/h/gate/x/run/step-0.pid'"),
        "{script}"
    );
    assert!(
        script.contains("echo $? > '/h/gate/x/run/step-0.exit'"),
        "{script}"
    );
    // A quote in the step survives the extra layer: `sq` leaves and re-enters the quoting.
    let quoted = launcher_script(
        "echo \"it's fine\"",
        "/t",
        "/c",
        &files(Tick::default()),
        true,
    );
    assert!(
        quoted.contains("-- bash -c 'echo \"it'\\''s fine\"'"),
        "{quoted}"
    );
}

/// A gate yields the box to the sessions on it: the launcher is started `nice -n 10`, and a step that
/// is given a scope of its own also gives that scope a fifth of systemd's default CPU and IO weight.
/// A gate on a declared host once took a 32-core box to load 140 and starved every session there.
#[test]
fn a_step_runs_below_the_boxs_own_work() {
    assert_eq!(GATE_NICE, 10);
    assert_eq!((GATE_CPU_WEIGHT, GATE_IO_WEIGHT), (20, 20));
    // The scope keeps what it was for - `Delegate=yes`, the apparatus - and gains the weights.
    let scoped = launcher_script("cargo test", "/t", "/c", &files(Tick::default()), true);
    assert!(scoped.contains("-p CPUWeight=20"), "{scoped}");
    assert!(scoped.contains("-p IOWeight=20"), "{scoped}");
    assert!(scoped.contains("-p Delegate=yes"), "{scoped}");
    // A step with no scope of its own has no cgroup to weight, and still runs nice'd: the priority is
    // the launcher's, so the project's own step is never rewritten to carry it.
    let bare = launcher_script("cargo test", "/t", "/c", &files(Tick::default()), false);
    assert!(bare.contains("( cargo test )"), "{bare}");
    assert!(
        !bare.contains("Weight"),
        "no scope, nothing to weight: {bare}"
    );
    assert!(
        launch_script("/h/run/step-0.sh", "/h/run/step-0.exit").contains("nice -n 10"),
        "{bare}"
    );
}

/// A host step gets a runtime dir of its own with the host's user manager socket linked into it,
/// and no session bus - the shape `scripts/gate-env.sh` gives a local step, so the user manager is
/// reachable and the operator's own sockets in the real runtime dir are not.
#[cfg(unix)]
#[test]
fn a_host_step_gets_its_own_runtime_dir_with_the_manager_socket_and_no_session_bus() {
    use std::os::unix::net::UnixListener;
    let root = std::env::temp_dir().join(format!("letibot-gate-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let real_run = root.join("real-run");
    std::fs::create_dir_all(real_run.join("systemd")).expect("a real runtime dir");
    let _listener = UnixListener::bind(real_run.join("systemd/private")).expect("a manager socket");
    std::fs::write(real_run.join("room-box.sock"), "").expect("the operator's own socket");
    let tree = root.join("tree");
    let target = root.join("target");
    let run = root.join("run");
    let tmp = root.join("tmp");
    for d in [&tree, &run, &tmp] {
        std::fs::create_dir_all(d).expect("a dir");
    }
    let f = Files {
        launcher: run.join("step-0.sh").display().to_string(),
        pid: run.join("step-0.pid").display().to_string(),
        out: run.join("step-0.out").display().to_string(),
        exit: run.join("step-0.exit").display().to_string(),
        beat: run.join("step-0.beat").display().to_string(),
        run_beat: run.join("beat").display().to_string(),
        tick: Tick::new(Duration::from_millis(200), 10),
    };
    let vocab = tmp.join("vocab.gguf");
    std::fs::write(&vocab, "x").expect("a vocab file");
    let step = "printf 'xdg=%s\\ntmp=%s\\ndbus=%s\\nlink=%s\\nvocab=%s\\n' \"$XDG_RUNTIME_DIR\" \
                \"$TMPDIR\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \
                \"$([ -S \"$XDG_RUNTIME_DIR/systemd/private\" ] && echo yes || echo no)\" \
                \"${LETIBOT_VOCAB_GGUF-unset}\"";
    let script = launcher_script(
        step,
        tree.to_str().expect("utf-8"),
        target.to_str().expect("utf-8"),
        &f,
        false,
    );
    std::fs::write(&f.launcher, script).expect("the launcher");
    let out = std::process::Command::new("/bin/bash")
        .arg(&f.launcher)
        .env_remove("LETIBOT_GATE_NICED")
        .env("HOME", root.join("home"))
        .env("TMPDIR", "/home/dead/fuzz-build/a-long-host-tmp")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("XDG_RUNTIME_DIR", &real_run)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/operator/bus")
        .env("LETIBOT_VOCAB_GGUF", &vocab)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("the launcher runs");
    assert!(out.status.success(), "{out:?}");
    let said = std::fs::read_to_string(&f.out).expect("the step's output");
    let field = |k: &str| {
        said.lines()
            .find_map(|l| l.strip_prefix(k).map(str::to_string))
            .unwrap_or_default()
    };
    let xdg = field("xdg=");
    assert!(
        xdg.starts_with("/tmp/g."),
        "the step's runtime dir is its own, under /tmp: {said}"
    );
    assert_eq!(
        field("tmp="),
        "/tmp",
        "TMPDIR is short, whatever the login shell's was: {said}"
    );
    assert_eq!(
        field("link="),
        "yes",
        "the user manager's socket is reachable from the step's runtime dir: {said}"
    );
    assert_eq!(
        field("dbus="),
        "unset",
        "the session bus carries the keyring and is not the step's: {said}"
    );
    // The caller's apparatus value wins over the box's default path, as `gate-env.sh` has it.
    assert_eq!(
        field("vocab="),
        vocab.to_str().expect("utf-8"),
        "the caller's LETIBOT_VOCAB_GGUF is the one the step sees: {said}"
    );
    // The step's runtime dir is gone once it ends: no socket of a finished gate is left behind.
    assert!(
        !Path::new(&xdg).exists(),
        "the step's runtime dir {xdg} was left behind"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The prefix is the project's, it is one assignment at the head of the line, and everything after it
/// is left exactly as written.
#[test]
fn the_demand_is_read_off_the_head_of_a_step_and_nothing_else_is_touched() {
    assert_eq!(
        apparatus_prefix("LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace --no-fail-fast"),
        Some("cargo test --workspace --no-fail-fast")
    );
    // Any value that `letibot_tokencore::apparatus::required` reads as *yes* is a demand.
    assert_eq!(
        apparatus_prefix("LETIBOT_REQUIRE_APPARATUS=true make check"),
        Some("make check")
    );
    // `0` is *no*, which is how a project says *not on this step* over an inherited value.
    assert_eq!(
        apparatus_prefix("LETIBOT_REQUIRE_APPARATUS=0 make check"),
        None
    );
    // A step that makes no demand, and the three shapes that look like one.
    assert_eq!(apparatus_prefix("cargo test --workspace"), None);
    assert_eq!(apparatus_prefix("LETIBOT_REQUIRE_APPARATUS=1"), None);
    assert_eq!(
        apparatus_prefix(" env LETIBOT_REQUIRE_APPARATUS=1 make"),
        None
    );
    assert_eq!(apparatus_prefix("echo LETIBOT_REQUIRE_APPARATUS=1"), None);
    // The tail keeps its own spacing after the assignment, and nothing inside it is rewritten.
    assert_eq!(
        apparatus_prefix("LETIBOT_REQUIRE_APPARATUS=1   sh -c 'a  b'"),
        Some("sh -c 'a  b'")
    );
}

/// The three answers a machine can give, and the step that follows from each - the whole of what a host
/// gate does differently from the local one.
#[test]
fn a_step_is_met_blocked_or_wrapped_by_what_the_machine_has() {
    let step = "LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace";
    let bare = "cargo build --release --bins";
    // Everything present, no scope needed: byte for byte the project's own step.
    let fine = apparatus_from("cgroup=here\nbwrap=yes\n");
    assert_eq!(plan_step(step, &fine).command, step);
    assert!(!plan_step(step, &fine).blocked);
    assert!(!plan_step(step, &fine).own_scope);
    // No cgroup of its own, but a delegated scope gives one: the demand is MET.
    let scope = apparatus_from("cgroup=own-scope\nbwrap=yes\n");
    let p = plan_step(step, &scope);
    assert_eq!(p.command, step);
    assert!(!p.blocked);
    assert!(p.own_scope);
    // Neither: the step is blocked, never run with the demand taken off.
    let none = apparatus_from("cgroup=no\nbwrap=yes\n");
    let p = plan_step(step, &none);
    assert_eq!(p.command, step);
    assert!(p.blocked);
    assert!(!p.own_scope);
    assert_eq!(none.missing, vec![CGROUP_APPARATUS.to_string()]);
    // A machine with no boundary blocks it whatever its cgroups do - and a step that demands
    // nothing is never wrapped or blocked.
    let no_bwrap = apparatus_from("cgroup=own-scope\nbwrap=no\n");
    assert_eq!(no_bwrap.missing, vec![BWRAP_APPARATUS.to_string()]);
    assert!(plan_step(step, &no_bwrap).blocked);
    assert!(!plan_step(step, &no_bwrap).own_scope);
    assert_eq!(plan_step(bare, &scope).command, bare);
    assert!(!plan_step(bare, &scope).own_scope);
    assert!(!plan_step(bare, &none).blocked);
    // A probe that answered nothing at all is absent, not present: the safe reading.
    assert_eq!(apparatus_from("").missing.len(), 2);
}

/// The user manager is an experiment the probe asks, and a machine that answers `manager=no`
/// blocks a demanding step by name; an answer that did not name it is not known to be without one.
#[test]
fn the_probe_asks_the_user_manager_and_a_machine_without_one_blocks_the_demand() {
    let script = apparatus_probe();
    assert!(
        script.contains("systemd-run --user --scope --quiet -- true"),
        "{script}"
    );
    assert!(script.contains("manager=yes"), "{script}");
    assert!(
        script.contains("printf 'manager=%s\\nvocab=%s\\n' \"$manager\" \"$vocab\""),
        "{script}"
    );
    let step = "LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace";
    let yes = apparatus_from("cgroup=here\nbwrap=yes\nmanager=yes\n");
    assert!(yes.missing.is_empty(), "{:?}", yes.missing);
    let no = apparatus_from("cgroup=here\nbwrap=yes\nmanager=no\n");
    assert_eq!(no.missing, vec![USER_MANAGER_APPARATUS.to_string()]);
    assert!(plan_step(step, &no).blocked);
    // An answer that never named the manager is not one that said it has none.
    let unasked = apparatus_from("cgroup=here\nbwrap=yes\n");
    assert!(unasked.missing.is_empty(), "{:?}", unasked.missing);
}

/// The vocabulary is part of the demand: a split model missing its other shards blocks the step by
/// name instead of failing every test that loads it.
#[test]
fn the_probe_asks_for_a_complete_vocabulary_and_blocks_when_it_says_no() {
    let script = apparatus_probe();
    assert!(script.contains("vocab=no"), "{script}");
    assert!(script.contains("*-00001-of-?????.gguf"), "{script}");
    let step = "LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace";
    let no = apparatus_from("cgroup=here\nbwrap=yes\nmanager=yes\nvocab=no\n");
    assert_eq!(no.missing, vec![VOCABULARY_APPARATUS.to_string()]);
    assert!(plan_step(step, &no).blocked);
    let yes = apparatus_from("cgroup=here\nbwrap=yes\nmanager=yes\nvocab=yes\n");
    assert!(yes.missing.is_empty(), "{:?}", yes.missing);
}

/// `[queue] gate_env` reaches the probe and the launcher, over the box's own defaults.
#[test]
fn gate_env_is_exported_to_the_probe_and_after_the_launcher_defaults() {
    use std::collections::BTreeMap;
    let mut env = BTreeMap::new();
    env.insert(
        "LETIBOT_VOCAB_GGUF".to_string(),
        "/mnt/nvme8/m/Qwen-00001-of-00006.gguf".to_string(),
    );
    assert_eq!(
        env_prelude(&env),
        "export LETIBOT_VOCAB_GGUF='/mnt/nvme8/m/Qwen-00001-of-00006.gguf'\n"
    );
    let probe = apparatus_probe_for(&env);
    assert!(
        probe.starts_with("# letibot-apparatus-probe\nexport LETIBOT_VOCAB_GGUF='/mnt"),
        "{probe}"
    );
    assert_eq!(apparatus_probe(), apparatus_probe_for(&BTreeMap::new()));
    let f = Files {
        launcher: "/run/step-0.sh".into(),
        pid: "/run/step-0.pid".into(),
        out: "/run/step-0.out".into(),
        exit: "/run/step-0.exit".into(),
        beat: "/run/step-0.beat".into(),
        run_beat: "/run/beat".into(),
        tick: Tick::new(Duration::from_millis(200), 10),
    };
    let script = launcher_script_for_env(
        "LETIBOT_REQUIRE_APPARATUS=1 true",
        "/tree",
        "/target",
        &f,
        false,
        &crate::mergequeue::gate::GateSubject::default(),
        &env,
    );
    let at = script
        .find("export LETIBOT_VOCAB_GGUF='/mnt/nvme8/m/Qwen-00001-of-00006.gguf'")
        .unwrap_or_else(|| panic!("{script}"));
    let defaults = script
        .find("unset real a n v cur")
        .expect("the apparatus defaults block");
    assert!(
        at > defaults,
        "the project's value must come after the box's defaults: {script}"
    );
    assert!(
        launcher_script_for("true", "/tree", "/target", &f, false, &Default::default())
            .find("export LETIBOT_VOCAB_GGUF='/mnt")
            .is_none()
    );
}

/// Wrapping is said on the row, and only when it happened.
#[test]
fn the_row_says_a_step_was_wrapped_and_nothing_otherwise() {
    let scope = apparatus_from("cgroup=own-scope\nbwrap=yes\n");
    assert_eq!(scope.evidence("lab", false), None);
    let line = scope.evidence("lab", true).expect("a line");
    assert!(line.contains("delegated scope of its own"), "{line}");
    assert!(
        line.contains("systemd-run --user --scope -p Delegate=yes"),
        "{line}"
    );
    assert!(!line.contains("NOT A PASS"), "{line}");
}

/// The probe is an experiment, not an inspection - it asks whether a directory can be MADE in this
/// process's cgroup, tries a transient delegated scope before giving up, and carries the marker a
/// fixture answers on.
#[test]
fn the_probe_makes_a_directory_and_tries_a_delegated_scope_before_it_says_no() {
    let script = apparatus_probe();
    assert!(script.starts_with("# letibot-apparatus-probe"), "{script}");
    assert!(
        script.contains("mkdir -p \"$own/letibot-probe.$$\""),
        "{script}"
    );
    assert!(
        script.contains("rmdir \"$own/letibot-probe.$$\""),
        "{script}"
    );
    assert!(
        script.contains("systemd-run --user --scope -p Delegate=yes"),
        "{script}"
    );
    assert!(script.contains("cgroup=own-scope"), "{script}");
    assert!(script.contains("command -v bwrap"), "{script}");
    // One line per fact, so the reader of a host's answer is not counting positions.
    assert!(
        script
            .trim_end()
            .ends_with("printf 'cgroup=%s\\nbwrap=%s\\n' \"$cgroup\" \"$bwrap\""),
        "{script}"
    );
}

/// The tools a step names: `cargo` always, and the binary each subcommand hands its work to - once
/// each, in the order first named, however the word is spelled.
#[test]
fn the_tools_a_step_names_are_cargo_and_what_its_subcommands_run() {
    let gate = [
        "sh scripts/check-fmt.sh main",
        "# ^ also runs tests/launcher.sh, from crates/tools/tests/shell_suites.rs",
        "LETIBOT_REQUIRE_APPARATUS=1 cargo nextest run --workspace --no-fail-fast",
        "cargo test --workspace --doc --features local",
        "cargo +nightly fmt --check",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "sh -c 'cd x && ~/.cargo/bin/cargo build --release'",
        "cargo-nextest --version && rustfmt --check src/main.rs",
        "cargo nextest run",
    ]
    .map(String::from);
    assert_eq!(
        tools_of(&gate),
        ["cargo", "cargo-nextest", "rustfmt", "cargo-clippy"],
        "the second `cargo` names nothing new, and a selector is not the subcommand"
    );
    assert!(tools_of(&["echo hi".to_string()]).is_empty());
    // An option and an assignment are not the tool.
    assert!(
        tools_of(&["prog --cargo FOO=cargo".to_string()]).is_empty(),
        "{:?}",
        tools_of(&["prog --cargo FOO=cargo".to_string()])
    );
}

/// The probe asks in the tree, through the shell a step has, and answers one line per tool: a box
/// whose `PATH` has `cargo` and not `cargo-nextest` is lab1x3, and it is read as exactly that.
#[test]
fn the_tool_probe_runs_in_the_tree_and_says_which_tools_are_there() {
    let dir = std::env::temp_dir().join(format!("letibot-gate-host-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    let tree = dir.join("tree");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&tree).expect("a tree");
    letibot_tools::testing::write_stub(&bin.join("cargo"), "#!/bin/sh\nexit 0\n");
    let tools = ["cargo", "cargo-nextest"].map(String::from);
    let script = tool_probe(tree.to_str().expect("utf-8"), &tools);
    assert!(script.starts_with("# letibot-tool-probe\n"), "{script}");
    // `/bin/bash` by path: the child's `PATH` is the stub's alone, and that is what a bare name is
    // resolved against.
    let asked = std::process::Command::new("/bin/bash")
        .args(["-c", &script])
        .env("PATH", &bin)
        .output()
        .expect("/bin/bash");
    assert!(asked.status.success(), "{script}");
    let said = String::from_utf8_lossy(&asked.stdout);
    assert_eq!(
        said, "tool=cargo=yes\ntool=cargo-nextest=no\n",
        "the box's own cargo-nextest is not on this PATH"
    );
    assert_eq!(tools_missing(&said, &tools), ["cargo-nextest"]);
    // A tool the answer did not name is not known to be missing, and a login shell's chatter is
    // skipped rather than parsed.
    assert!(tools_missing("tool=cargo=yes", &tools).is_empty());
    assert!(tools_missing("motd\n  tool=cargo=yes\n  tool=cargo-nextest=yes\n", &tools).is_empty());
    // The tree is where it asks: one that is not there is not a probe that answered.
    let nowhere = tool_probe(dir.join("no-such-tree").to_str().expect("utf-8"), &tools);
    let asked = std::process::Command::new("/bin/bash")
        .args(["-c", &nowhere])
        .env("PATH", &bin)
        .output()
        .expect("/bin/bash");
    assert_eq!(asked.status.code(), Some(97));
    assert!(asked.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a box without a tool is said to be: the box, the tool, the step that runs it, and never a
/// verdict about the code - one tool reads as one clause, several as a list.
#[test]
fn a_box_without_a_tool_is_named_with_the_tool_and_the_step_that_runs_it() {
    let gate = [
        "sh scripts/check-fmt.sh main",
        "LETIBOT_REQUIRE_APPARATUS=1 cargo nextest run --workspace",
    ]
    .map(String::from);
    let one =
        crate::mergequeue::gate::tool_absent_words("lab1x3", &["cargo-nextest".into()], &gate);
    assert!(
        one.starts_with(
            "gate box `lab1x3` lacks `cargo-nextest` (run by `LETIBOT_REQUIRE_APPARATUS=1 cargo \
             nextest run --workspace`), so no step was started and nothing was judged."
        ),
        "{one}"
    );
    assert!(one.contains("UNJUDGED, not red"), "{one}");
    assert!(one.contains("the gate installs nothing"), "{one}");
    let two = crate::mergequeue::gate::tool_absent_words(
        "lab1x3",
        &["rustfmt".into(), "cargo-nextest".into()],
        &gate,
    );
    assert!(
        two.starts_with(
            "gate box `lab1x3` lacks `rustfmt` and `cargo-nextest` (run by `LETIBOT_REQUIRE_APPARATUS=1 \
             cargo nextest run --workspace`),"
        ),
        "{two}"
    );
}

/// A start is detached and a kill is a group kill with the local gate's numbers - and the launcher is
/// nice'd on the way in, so the step and everything it forks run below the box's own work.
#[test]
fn the_start_is_detached_and_the_kill_is_a_group_kill() {
    let start = launch_script("/h/run/step-0.sh", "/h/run/step-0.exit");
    assert!(
        start.contains("setsid nice -n 10 bash '/h/run/step-0.sh' </dev/null >/dev/null 2>&1 &"),
        "{start}"
    );
    assert!(
        start.contains("nohup nice -n 10 bash '/h/run/step-0.sh'"),
        "a host without setsid still outlives the call: {start}"
    );
    assert!(start.starts_with("rm -f '/h/run/step-0.exit'"), "{start}");
    let kill = kill_script("/h/run/step-0.pid");
    assert!(kill.contains("kill -TERM -\"$p\""), "{kill}");
    assert!(kill.contains("kill -KILL -\"$p\""), "{kill}");
    assert!(
        kill.contains("[ $i -lt 50 ]"),
        "five seconds of grace: {kill}"
    );
}

/// The status is read before the pid, and the marker comes first - the order
/// `a-finishing-job-and-a-killed-job-answer-the-same-poll` says is the only one that can tell a step
/// that finished from a step that was killed.
#[test]
fn the_poll_reads_the_status_before_the_pid_and_leads_with_its_marker() {
    let polled = Files {
        launcher: "/h/run/step-0.sh".to_string(),
        pid: "/h/run/step-0.pid".to_string(),
        out: "/h/run/step-0.out".to_string(),
        exit: "/h/run/step-0.exit".to_string(),
        beat: "/h/run/step-0.beat".to_string(),
        run_beat: "/h/run/beat".to_string(),
        tick: Tick::default(),
    };
    let poll = poll_script("@@letibot-gate-1-0@@", &polled, 4096);
    let exit_at = poll
        .find("if [ -f '/h/run/step-0.exit' ]")
        .expect("the status");
    let pid_at = poll.find("if [ -f '/h/run/step-0.pid' ]").expect("the pid");
    assert!(exit_at < pid_at, "the status file is read first: {poll}");
    assert!(
        poll.contains("printf '@@letibot-gate-1-0@@ %s %s\\n'"),
        "{poll}"
    );
    // The bytes come from where this side left off, so a poll never re-sends a step's output.
    assert!(poll.contains("tail -c +4097 '/h/run/step-0.out'"), "{poll}");
}

/// The worktree is reset the way the local landing tree is - three commands, and a first `worktree
/// add` when there is none yet.
#[test]
fn the_worktree_is_reset_like_the_landing_tree() {
    let script = worktree_script("/h/gate/x/src.git", "/h/gate/x/tree", "0f2d9550");
    assert!(
        script.contains("git checkout --detach --force '0f2d9550'"),
        "{script}"
    );
    assert!(script.contains("git reset --hard '0f2d9550'"), "{script}");
    assert!(script.contains("git clean -fd"), "{script}");
    assert!(
        script.contains(
            "git -C '/h/gate/x/src.git' worktree add --detach '/h/gate/x/tree' '0f2d9550'"
        ),
        "{script}"
    );
}

/// A signal read off a shell's exit status is a signal, not a code - 137 is `SIGKILL`, and a step that
/// died of one judged nothing.
#[test]
fn a_shell_status_of_128_plus_n_is_the_signal_and_not_a_red_branch() {
    assert_eq!(exit_of(0), StepExit::Code(0));
    assert_eq!(exit_of(101), StepExit::Code(101));
    assert_eq!(exit_of(137), StepExit::Signal(9));
    assert_eq!(exit_of(143), StepExit::Signal(15));
    assert_eq!(exit_of(130), StepExit::Signal(2));
    // 128 itself is not a signal's spelling (`SIGKILL` would be 137): it is a code.
    assert_eq!(exit_of(128), StepExit::Code(128));
    // And through the shared judge: a `SIGKILL` with no failing code is the gate's own verdict
    // (unjudged), and the same number read as a code would have been a red branch.
    let killed = ended(
        137,
        "warning: function `answer_frames` is never used\n".to_string(),
    );
    let judged = judge(
        "cargo test",
        killed,
        StepMemory::Elsewhere("lab".into()),
        0,
        Duration::from_secs(30 * 60),
        "",
    );
    assert_eq!(judged.outcome, MergeGateOutcome::Killed);
    assert!(
        matches!(&judged.verdict, Some(GateVerdict::Infra(w)) if w.contains("UNJUDGED, not red")),
        "{:?}",
        judged.verdict
    );
    // A code that failed is red, exactly as it is here.
    let red = ended(101, "test result: FAILED. 1 passed; 1 failed\n".to_string());
    let judged = judge(
        "cargo test",
        red,
        StepMemory::Elsewhere("lab".into()),
        0,
        Duration::from_secs(30 * 60),
        "",
    );
    assert_eq!(judged.outcome, MergeGateOutcome::Failed);
    assert!(matches!(judged.verdict, Some(GateVerdict::Failed(_))));
    // And a host step's row says its memory was not measured, and where it ran.
    assert!(
        judged
            .output
            .contains("[gate memory: not measured — the step ran on `lab`"),
        "{}",
        judged.output
    );
}

/// A host step's evidence line is dropped for the model, like any other quiet one - the
/// operator's row keeps *where it ran*, the model is not handed the plumbing.
#[test]
fn the_host_line_is_for_the_operator_and_not_the_model() {
    let judged = judge(
        "cargo clippy",
        ended(0, "ok\n".to_string()),
        StepMemory::Elsewhere("lubuntu2".into()),
        0,
        Duration::from_secs(30 * 60),
        "",
    );
    assert_eq!(judged.outcome, MergeGateOutcome::Passed);
    assert!(
        judged.output.contains("the step ran on `lubuntu2`"),
        "{}",
        judged.output
    );
    assert_eq!(
        crate::mergequeue::gate::for_the_model(&judged.output),
        "ok\n"
    );
}

/// A host name nobody declared is a verdict with a sentence, not a hang and not a red branch: the queue
/// writes `blocked`, the tip is unjudged, and the sentence names the file and the hosts it does know.
#[test]
fn an_undeclared_host_is_unjudged_with_a_sentence_that_names_the_file() {
    let wt = std::env::temp_dir().join(format!("letibot-gate-host-none-{}", std::process::id()));
    std::fs::create_dir_all(&wt).expect("a tree");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let alive = || true;
    let ctl = GateControl::new(Duration::from_secs(30), &stop, &alive);
    let steps = vec!["echo hi".to_string(), "echo there".to_string()];
    let run = run_on_host("no-such-host-anywhere", &wt, &steps, &ctl, false);
    let GateVerdict::Infra(why) = &run.verdict else {
        panic!("{run:#?}");
    };
    assert!(
        why.contains("no host `no-such-host-anywhere`") && why.contains("hosts.toml"),
        "{why}"
    );
    assert!(why.contains("UNJUDGED, not red"), "{why}");
    assert!(why.contains("`[queue] gate_host`"), "{why}");
    // Every step is `not_run`: a gate that never ran is not a gate that passed.
    assert_eq!(run.steps.len(), 2);
    assert!(
        run.steps
            .iter()
            .all(|s| s.outcome == MergeGateOutcome::NotRun)
    );
    let _ = std::fs::remove_dir_all(&wt);
}

/// The seam itself: an unset host is this machine, and a set one is not - the dispatch that makes
/// `[queue] gate_host` do anything at all.
#[test]
fn an_unset_host_runs_the_gate_here_and_a_set_one_does_not() {
    // The local gate's apparatus probe reaches the user manager through `XDG_RUNTIME_DIR`, which a
    // parallel fixture may have moved: held, the probe reads this box's own.
    let _env = letibot_testenv::EnvGuard::read();
    assert_eq!(gate_host(), None, "nothing set this process's host");
    let wt = std::env::temp_dir().join(format!("letibot-gate-host-seam-{}", std::process::id()));
    std::fs::create_dir_all(&wt).expect("a tree");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let alive = || true;
    let ctl = GateControl::new(Duration::from_secs(60), &stop, &alive);
    let steps = vec!["echo here".to_string()];
    let local = run_gate(
        None,
        &wt,
        &steps,
        &ctl,
        letibot_tools::exec::memory::Ask::Uncapped,
    );
    assert_eq!(local.verdict, GateVerdict::Passed, "{local:#?}");
    assert!(local.steps[0].output.starts_with("here\n"));
    // The same run, told to use a machine nobody declared: it does not run the step here.
    let host = run_gate(
        Some("no-such-host-anywhere"),
        &wt,
        &steps,
        &ctl,
        letibot_tools::exec::memory::Ask::Uncapped,
    );
    assert!(matches!(host.verdict, GateVerdict::Infra(_)), "{host:#?}");
    assert_eq!(host.steps[0].outcome, MergeGateOutcome::NotRun);
    // A step that DEMANDS apparatus runs here byte for byte - no prefix taken off, no scope - on a
    // machine the probe finds able to meet it, and is refused unrun on one it does not.
    let demanding = vec![format!(
        "{APPARATUS_ENV}=1 sh -c 'echo demand=[$LETIBOT_REQUIRE_APPARATUS]'"
    )];
    let local = run_gate(
        None,
        &wt,
        &demanding,
        &ctl,
        letibot_tools::exec::memory::Ask::Uncapped,
    );
    let here = std::process::Command::new("sh")
        .args(["-c", &apparatus_probe()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .expect("the probe runs");
    let here = apparatus_from(&String::from_utf8_lossy(&here.stdout));
    if here.missing.is_empty() {
        assert_eq!(local.verdict, GateVerdict::Passed, "{local:#?}");
        assert!(
            local.steps[0].output.starts_with("demand=[1]\n"),
            "the demand reaches the step as the project wrote it: {local:#?}"
        );
        assert!(!local.steps[0].output.contains("[gate on "), "{local:#?}");
    } else {
        assert!(
            matches!(&local.verdict, GateVerdict::Infra(w) if w.contains(&here.missing[0])),
            "a machine without the apparatus refuses the step by name: {local:#?}"
        );
        assert_eq!(local.steps[0].outcome, MergeGateOutcome::NotRun);
    }
    assert_eq!(local.steps[0].command, demanding[0]);
    // And the name a row carries is the host's, so the queue's green line says which machine
    // judged the target.
    let named = crate::mergequeue::gate::HostGate {
        host: "lab2x1".into(),
    };
    assert_eq!(named.name(), "lab2x1");
    assert_eq!(crate::mergequeue::gate::LocalGate.name(), "local");
    let _ = std::fs::remove_dir_all(&wt);
}

/// A host that is declared but unreachable is a sentence in seconds, not a hang - the whole point of the
/// bound. The `ssh` here is a script that answers the way a dead host's does (exit 255), so this measures
/// the mapping from *ssh said 255* to *the gate could not run* without a network.
#[test]
fn an_unreachable_host_is_a_sentence_about_the_machine() {
    let dir = std::env::temp_dir().join(format!("letibot-gate-host-down-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a rig");
    let bin = dir.join("ssh");
    letibot_tools::testing::write_stub(
        &bin,
        "#!/bin/sh\necho 'ssh: connect to host lab.invalid port 22: Connection refused' >&2\n\
         exit 255\n",
    );
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("a home");
    let paths = Paths::in_home(&home);
    std::fs::create_dir_all(paths.keys()).expect("the keys directory");
    std::fs::write(paths.default_key("lab"), b"a dedicated key").expect("the key");
    std::fs::write(
        paths.known_hosts(),
        "lab.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
    )
    .expect("the host key");
    let hosts = Hosts::parse(
        "[host.lab]\nhostname = \"lab.invalid\"\nroot = \"~/letibot-remote\"\nmise = false\n",
    )
    .expect("a hosts file");
    let ssh = Ssh::connect(
        hosts.get("lab").expect("the host").clone(),
        Some(bin.clone()),
        paths,
    )
    .expect("a connection");
    let answer = run(
        "making the gate's root",
        "lab",
        ssh.program(),
        &ssh.argv(&ssh.remote_command("mkdir -p \"$HOME\"/letibot-remote")),
        Duration::from_secs(10),
        None,
        true,
    )
    .expect("ssh answered");
    let why = answer.refusal("making the gate's root", "lab");
    assert!(why.contains("did not reach lab"), "{why}");
    assert!(why.contains("ssh exited 255"), "{why}");
    assert!(why.contains("Connection refused"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call that ran out of this box's clock is asked again; a call that never started is not - the distinction the whole host gate rests on, as a value.
#[test]
fn a_call_that_ran_out_of_the_clock_is_slow_and_one_that_never_started_is_gone() {
    let slow = run(
        "asking how `lab` is doing",
        "unit-gate-slow-clock",
        Path::new("/bin/sleep"),
        &["5".to_string()],
        Duration::from_secs(1),
        None,
        false,
    )
    .expect_err("a sleep that outlives its bound is a miss");
    assert!(!slow.unreached, "the clock, not the machine: {}", slow.why);
    assert!(
        slow.why.contains("did not answer within 1 s"),
        "{}",
        slow.why
    );
    let gone = run(
        "asking how `lab` is doing",
        "unit-gate-gone-clock",
        Path::new("/nonexistent/ssh"),
        &[],
        Duration::from_secs(1),
        None,
        false,
    )
    .expect_err("a program that is not there is a miss");
    assert!(gone.unreached, "nothing will ever answer: {}", gone.why);
}

/// The sentence a deadline carries names the bound the last poll was given - the last poll before a
/// gate's deadline is bounded by what is left of it, and a verdict that says *not answered within 30 s*
/// about a poll that was given four is a sentence about the wrong clock.
#[test]
fn the_deadline_sentence_names_the_bound_the_last_poll_was_given() {
    let quiet = said_with_misses("the tail".into(), 0, "never", POLL_BOUND);
    assert_eq!(
        quiet, "the tail",
        "a step whose polls all answered says nothing"
    );
    let said = said_with_misses(
        "the tail".into(),
        3,
        "asking how `lab` is doing did not answer within 4 s",
        Duration::from_secs(4),
    );
    assert!(said.starts_with("the tail\n\n[gate: 3 polls"), "{said}");
    assert!(said.contains("not answered within 4 s"), "{said}");
    assert!(said.contains("did not answer within 4 s"), "{said}");
}

/// The directory one repository gets on a host is the one it gets on this box.
#[test]
fn the_host_directory_is_named_like_the_landing_directory() {
    let repo = std::env::temp_dir().join(format!("letibot-gate-host-name-{}", std::process::id()));
    std::fs::create_dir_all(&repo).expect("a repo");
    let _ = letibot_tools::testing::git(&repo)
        .args(["init", "-q", "-b", "main"])
        .status();
    letibot_tools::testing::repo_config(&repo);
    let name = dir_name(&repo);
    // `<the directory's own name>-<12 hex>`, exactly as `git::landing_dir_in` builds it.
    let hex = name.rsplit_once('-').map(|(_, h)| h).unwrap_or_default();
    assert!(
        name.starts_with("letibot-gate-host-name-") && hex.len() == 12,
        "{name}"
    );
    assert!(
        hex.chars().all(|c| c.is_ascii_hexdigit()),
        "the suffix is a hash: {name}"
    );
    // The same function the local landing directory uses, so the two cannot drift.
    assert_eq!(
        crate::mergequeue::git::landing_dir_in(Path::new("."), &repo)
            .file_name()
            .unwrap(),
        std::ffi::OsStr::new(&name)
    );
    let _ = std::fs::remove_dir_all(&repo);
}

/// The wait between two polls is the project's number moved by a tenth either way, and by a
/// different amount each time - a poll that landed on the host's own periodic work must not land
/// there on the next one.
#[test]
fn the_wait_between_polls_is_the_projects_number_moved_by_a_tenth() {
    let poll = Duration::from_secs(10);
    let mut rng = letibot_http::retry::fresh_seed();
    let drawn: Vec<Duration> = (0..200).map(|_| jittered(poll, &mut rng)).collect();
    for d in &drawn {
        assert!(
            *d >= Duration::from_secs(9) && *d <= Duration::from_secs(11),
            "{d:?} is outside ±10% of {poll:?}"
        );
    }
    // Both sides of the number are used, and not always the same one: a constant wait is the thing
    // this is not, and a wait that only ever grew would still march in step.
    assert!(drawn.iter().any(|d| *d < poll), "the wait never came in");
    assert!(drawn.iter().any(|d| *d > poll), "the wait never went out");
    assert!(
        drawn.iter().any(|d| *d != drawn[0]),
        "every wait was {:?}",
        drawn[0]
    );
}

/// A step on a declared host is told what the run is compared against, by the launcher: the base is
/// exported and the changed-path list is written beside the step's own output - the same two facts a
/// local step is handed in its environment.
#[test]
fn a_host_step_is_told_the_base_and_the_changed_paths() {
    let subject = crate::mergequeue::gate::GateSubject {
        base: "abc123".to_string(),
        changed: vec![
            "crates/tools/src/lib.rs".to_string(),
            "docs/gate.md".to_string(),
        ],
    };
    let script = launcher_script_for(
        "cargo test",
        "/h/tree",
        "/h/target",
        &files(Tick::default()),
        false,
        &subject,
    );
    assert!(
        script.contains("export LETIBOT_GATE_BASE='abc123'"),
        "{script}"
    );
    assert!(
        script.contains("export LETIBOT_GATE_CHANGED='/h/gate/x/run/step-0.out.changed'"),
        "{script}"
    );
    assert!(
        script.contains("'crates/tools/src/lib.rs' 'docs/gate.md'"),
        "one path per word, written on the host: {script}"
    );
    // Nothing to say is still two facts: an empty base and an empty list, not an absent variable.
    let bare = launcher_script_for(
        "cargo test",
        "/h/tree",
        "/h/target",
        &files(Tick::default()),
        false,
        &crate::mergequeue::gate::GateSubject::default(),
    );
    assert!(bare.contains("export LETIBOT_GATE_BASE=''"), "{bare}");
    assert!(
        bare.contains("export LETIBOT_GATE_CHANGED="),
        "the file is named whether or not anything went into it: {bare}"
    );
}
