//! A command on a remote host, inside a boundary: the local suite's properties one machine over,
//! against a fake `ssh` that runs locally. The fake remote gets a `bwrap` shim, so the probe's answer
//! is a fact of the test, not the kernel.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_tools::backend::{Command, ExecBackend};
use letibot_tools::exec::boundary::{HostGrant, Origin};
use letibot_tools::exec::{Egress, JobId, JobState, ScopeKind, SpawnRequest};
use letibot_tools::remote::{Host, Paths, SshBackend, SshSpec};

/// The short id this suite's session gets: the last eight of `s-01abcdef`.
const SHORT: &str = "01abcdef";

/// The readback a real helper would produce, from a fake that is not a namespace at all: every inode
/// differs from the outer one, which is what makes this a test of the plumbing and not of the kernel.
const FAKE_READBACK: &str = "\
printf 'ns user user:[4026535001]\\n'
printf 'ns mnt mnt:[4026535002]\\n'
printf 'ns pid pid:[4026535003]\\n'
printf 'ns net net:[4026535004]\\n'
printf 'ns ipc ipc:[4026535005]\\n'
printf 'ns uts uts:[4026535006]\\n'
printf 'ns cgroup cgroup:[4026535007]\\n'
printf 'seal nested held\\n'
printf 'seal nnp 1\\n'";

/// One fake remote: a home standing in for that machine's, a repository to send, an `ssh` that
/// runs a command against the first, and a `bwrap` that answers the probe.
struct Rig {
    dir: PathBuf,
    /// The fake remote's `$HOME`, where the toolchain grants are found.
    home: PathBuf,
    /// Where the checkout lands, on the "remote".
    worktree: PathBuf,
    /// The jobs' own directory, on the "remote".
    jobs: PathBuf,
    repo: PathBuf,
    ssh: PathBuf,
    /// What the fake `ssh` was handed, one line per call: the command line, whole.
    ssh_log: PathBuf,
    /// What the fake `bwrap` was handed, one line per call.
    bwrap_log: PathBuf,
    paths: Paths,
    host: Host,
}

impl Rig {
    /// `readback` is the shell fragment the fake helper prints when asked to measure the boundary;
    /// `with_bwrap` is whether it pretends to be a helper at all.
    fn new(tag: &str, readback: &str, with_bwrap: bool) -> Rig {
        let dir = std::env::temp_dir().join(format!(
            "letibot-confine-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let bin = dir.join("bin");
        let home = dir.join("home");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::create_dir_all(&home).expect("home");

        // A `setsid` for the boxes that have none: a job has to lead its own process group, or
        // `job_kill`'s group signal is not the thing under test.
        if !on_path("setsid") {
            write_executable(
                &bin.join("setsid"),
                "#!/usr/bin/env perl\nuse POSIX ();\nPOSIX::setsid();\nexec { $ARGV[0] } @ARGV;\n",
            );
        }

        let bwrap_log = dir.join("bwrap.log");
        if with_bwrap {
            write_executable(&bin.join("bwrap"), &bwrap_shim(&bwrap_log, readback));
        }

        // The toolchain the view is expected to hold, and the one config file a commit needs: the
        // probe reports what exists, so these have to exist for the grants to appear.
        std::fs::create_dir_all(home.join(".cargo")).expect("a cargo home");
        std::fs::create_dir_all(home.join(".rustup")).expect("a rustup home");
        std::fs::write(home.join(".gitconfig"), b"[user]\n\tname = a test\n").expect("a gitconfig");

        let ssh = bin.join("ssh");
        // Its argv is written down, because what this suite is about is what a command line carries:
        // a secret on one is readable by every user on both machines with `ps`.
        let ssh_log = dir.join("ssh.log");
        write_executable(
            &ssh,
            &format!(
                "#!/bin/bash\n\
                 printf 'ARGV %s\\n' \"$*\" >> '{log}'\n\
                 export PATH='{bin}':$PATH\n\
                 export HOME='{home}'\n\
                 for last; do :; done\n\
                 exec bash -lc \"$last\"\n",
                log = ssh_log.display(),
                bin = bin.display(),
                home = home.display()
            ),
        );
        let paths = Paths::in_home(dir.join("letibot-home"));
        // A host of this rig's own: the probe's answer is cached per host name for the life of
        // the process, so two rigs sharing a name would share one answer, and a test about a host
        // with no helper would read what another rig got.
        let name = format!("conf-{tag}");
        let hostname = format!("{name}.invalid");
        std::fs::create_dir_all(paths.keys()).expect("the keys directory");
        std::fs::write(paths.default_key(&name), b"a dedicated key").expect("the key");
        std::fs::write(
            paths.known_hosts(),
            format!("{hostname} ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n"),
        )
        .expect("the host key");

        let repo = dir.join("the-repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        letibot_tools::testing::repo_config(&repo);
        std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "-q", "-m", "the first commit"]);

        let worktree = home.join("letibot-remote").join("the-repo").join(SHORT);
        let jobs = home
            .join("letibot-remote")
            .join(".letibot-jobs")
            .join(SHORT);
        let host = Host {
            name,
            hostname,
            user: Some("tester".into()),
            key: None,
            path: Vec::new(),
            root: "~/letibot-remote".into(),
            mise: Some(letibot_tools::remote::Mise::Off),
            ..Host::default()
        };
        Rig {
            dir,
            home,
            worktree,
            jobs,
            repo,
            ssh,
            ssh_log,
            bwrap_log,
            paths,
            host,
        }
    }

    fn spec(&self, egress: Egress) -> SshSpec {
        SshSpec {
            host: self.host.clone(),
            // This placement's own id, never the suite's: the fake remote is this box, and a close
            // refuses to sweep while any process here carries the mark.
            name: letibot_tools::testing::session_id(),
            source: self.repo.clone(),
            writable: true,
            exec: true,
            ssh: Some(self.ssh.clone()),
            paths: Some(self.paths.clone()),
            bound: Some(Duration::from_secs(10)),
            place_bound: None,
            egress,
            // Asked, which is production's own value: `None`. The fake remote answers with its
            // `bwrap`, and a rig built without one answers that it has none.
            confine: None,
            vm: false,
            env: Vec::new(),
            env_secrets: Vec::new(),
            grants: Vec::new(),
            dotenv: letibot_tools::dotenv::Settings::default(),
            askpass: None,
        }
    }

    fn place(&mut self, egress: Egress) -> SshBackend {
        self.place_with(egress, Vec::new(), Vec::new(), Vec::new())
    }

    /// [`Rig::place`] with the session perimeter's own pairs and paths, as `place_the_tools` hands
    /// them over.
    fn place_with(
        &mut self,
        egress: Egress,
        env: Vec<(String, String)>,
        env_secrets: Vec<(String, String)>,
        grants: Vec<HostGrant>,
    ) -> SshBackend {
        let mut spec = self.spec(egress);
        spec.env = env;
        spec.env_secrets = env_secrets;
        spec.grants = grants;
        let b =
            SshBackend::place(&spec).unwrap_or_else(|e| panic!("the placement is arranged: {e}"));
        self.worktree = PathBuf::from(b.worktree_path());
        self.jobs = self
            .worktree
            .parent()
            .and_then(|root| root.parent())
            .expect("the placement's root")
            .join(".letibot-jobs")
            .join(SHORT);
        b
    }

    /// What the helper was handed, one line per invocation.
    fn bwrap_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.bwrap_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .filter(|l| l.starts_with("ARGV "))
            .collect()
    }

    /// Everything this rig's ssh was called with, whole: a command line as `ps` shows it on the
    /// machine that spawns ssh.
    fn ssh_calls(&self) -> String {
        std::fs::read_to_string(&self.ssh_log).unwrap_or_default()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // Only the pids this rig wrote down, never a pattern.
        if let Ok(entries) = std::fs::read_dir(&self.jobs) {
            for e in entries.flatten() {
                if e.path().extension().is_some_and(|x| x == "pid")
                    && let Ok(pid) = std::fs::read_to_string(e.path())
                        .unwrap_or_default()
                        .trim()
                        .parse::<u32>()
                {
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", &pid.to_string()])
                        .output();
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The fake helper: `--version`, the argv it was handed, a fabricated readback, and otherwise the
/// command after `--`, run where it was told. Binds and namespaces are asserted as argv, not
/// implemented. `--args FD` is implemented, since a secret arrives through the descriptor.
fn bwrap_shim(log: &Path, readback: &str) -> String {
    format!(
        "#!/bin/bash\n\
         [ $# -eq 0 ] && exit 0\n\
         if [ \"$1\" = \"--version\" ]; then echo 'bubblewrap 0.11.1 (fake)'; exit 0; fi\n\
         printf 'ARGV %s\\n' \"$*\" >> '{log}'\n\
         args=(); cmd=(); envp=(); fromfd=(); cleared=0; seen=0\n\
         shift 0\n\
         argv=(\"$@\"); i=0\n\
         while [ $i -lt ${{#argv[@]}} ]; do\n\
           a=\"${{argv[$i]}}\"\n\
           if [ $seen -eq 1 ]; then cmd+=(\"$a\"); i=$((i+1)); continue; fi\n\
           case \"$a\" in\n\
             --) seen=1 ;;\n\
             --chdir) i=$((i+1)); args+=(\"--chdir\" \"${{argv[$i]}}\") ;;\n\
             --clearenv) cleared=1 ;;\n\
             --setenv) i=$((i+1)); k=\"${{argv[$i]}}\"; i=$((i+1)); envp+=(\"$k=${{argv[$i]}}\") ;;\n\
             --args) i=$((i+1)); args+=(\"--args\" \"${{argv[$i]}}\")\n\
               while IFS= read -r -d '' -u \"${{argv[$i]}}\" b; do fromfd+=(\"$b\"); done ;;\n\
             *) args+=(\"$a\") ;;\n\
           esac\n\
           i=$((i+1))\n\
         done\n\
         j=0\n\
         while [ $j -lt ${{#fromfd[@]}} ]; do\n\
           case \"${{fromfd[$j]}}\" in\n\
             --setenv) envp+=(\"${{fromfd[$((j+1))]}}=${{fromfd[$((j+2))]}}\"); j=$((j+3)) ;;\n\
             *) j=$((j+1)) ;;\n\
           esac\n\
         done\n\
         case \"${{cmd[*]}}\" in\n\
           *'readlink /proc/self/ns/'*)\n\
             {readback}\n\
             exit 0 ;;\n\
         esac\n\
         cwd=. ; i=0\n\
         while [ $i -lt ${{#args[@]}} ]; do\n\
           if [ \"${{args[$i]}}\" = \"--chdir\" ]; then cwd=\"${{args[$((i+1))]}}\"; fi\n\
           i=$((i+1))\n\
         done\n\
         cd \"$cwd\" 2>/dev/null || true\n\
         if [ $cleared -eq 1 ]; then exec env -i \"${{envp[@]}}\" \"${{cmd[@]}}\"; fi\n\
         exec \"${{cmd[@]}}\"\n",
        log = log.display(),
        readback = readback
    )
}

/// The readback a helper that entered nothing produces: the caller's own inodes. That is what a
/// kernel refusing the namespaces looks like, and the probe has to refuse it rather than believe
/// it.
const SAME_INODES: &str = "\
for n in user mnt pid net ipc uts cgroup; do \
  printf 'ns %s %s\\n' \"$n\" \"$(readlink /proc/self/ns/$n)\"; done\n\
printf 'seal nested held\\n'\n\
printf 'seal nnp 1\\n'";

/// A fake program on the rig's own `PATH`, written through [`letibot_tools::testing::write_stub`],
/// which does not return until the file can be exec'd: this rig writes four of them and then runs
/// a session that forks.
fn write_executable(path: &Path, text: &str) {
    letibot_tools::testing::write_stub(path, text);
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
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

/// A command of the model's runs inside the helper, with the view the local policy builds: the checkout
/// writable, the toolchain read-only, `$HOME` a directory of letibot's own, and no `--new-session`, since
/// the remote process group is what an interrupt kills.
#[test]
fn a_confined_command_runs_inside_the_helper_with_the_local_policys_view() {
    let mut rig = Rig::new("view", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    assert!(b.is_confined(), "the fake host answered the probe");
    let described = b.describe();
    assert!(described.contains("CONFINED"), "{described}");
    assert!(!described.contains("NOT CONFINED"), "{described}");
    assert_eq!(
        b.root_path().as_deref(),
        Some(b.worktree_path()),
        "a confined session's file tools are bounded by the checkout, as a local one's are"
    );

    let out = b
        .run(&Command {
            argv: vec!["pwd".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    assert_eq!(out.exit, 0, "{:?}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(
        Path::new(String::from_utf8_lossy(&out.stdout).trim()),
        b.worktree_path(),
        "the helper was told `--chdir` the checkout, and ran the command there"
    );

    let calls = rig.bwrap_calls();
    assert_eq!(calls.len(), 2, "a probe and then the command: {calls:#?}");
    // The command's own argv, not the probe's: the probe measures the `--new-session` argv because
    // that is what a local spawn asks for, and the command must not be that one.
    let argv = calls.last().expect("the command's call");
    for want in [
        // The namespaces, and the two seals, exactly as a local spawn asks for them.
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup",
        "--unshare-net",
        "--disable-userns",
        "--assert-userns-disabled",
        "--die-with-parent",
        // The view: system roots read-only and `-try` (a merged-`/usr` host has no `/lib`).
        "--ro-bind-try /usr /usr",
        "--proc /proc",
        "--dev /dev",
        // `/tmp` is the session's own directory on that machine, not a fresh tmpfs, so a file one
        // call writes is there for the next call. It lives beside the session's `$HOME`, never at
        // the operator's `/tmp`.
        &format!(
            "--bind {0}/letibot-remote/.letibot-home/{SHORT}/tmp /tmp",
            std::fs::canonicalize(&rig.home)
                .unwrap_or_else(|_| rig.home.clone())
                .display()
        ),
        // And `/var/tmp` is still a fresh filesystem per command, as it is locally.
        "--tmpfs /var/tmp",
        // The project, read-write, at its own path.
        &format!("--bind {} {}", b.worktree_path(), b.worktree_path()),
        // The operator's toolchain, read-only, and the one file a commit needs. `-try`, because a
        // grant names a path that may not be there and one absent dotfile must not fail the argv.
        &format!(
            "--ro-bind-try {}/.cargo {}/.cargo",
            rig.home.display(),
            rig.home.display()
        ),
        &format!(
            "--ro-bind-try {}/.rustup {}/.rustup",
            rig.home.display(),
            rig.home.display()
        ),
        &format!(
            "--ro-bind-try {}/.gitconfig {}/.gitconfig",
            rig.home.display(),
            rig.home.display()
        ),
        // `$HOME` is letibot's own directory on that host, not the operator's, and the view
        // resolves it through the canonical root: on a Mac the argv carries `/private/var/...`.
        &format!(
            "--setenv HOME {}/letibot-remote/.letibot-home/{SHORT}",
            std::fs::canonicalize(&rig.home)
                .unwrap_or_else(|_| rig.home.clone())
                .display()
        ),
        // The keep-list is expanded by the FAR shell: a `$PATH` taken from this box names directories that
        // do not exist there. The mirror the checkout is a worktree of is writable, because without it `git`
        // inside the view has no repository.
        &format!(
            "--bind-try {0}/letibot-remote/the-repo.git {0}/letibot-remote/the-repo.git",
            std::fs::canonicalize(&rig.home)
                .unwrap_or_else(|_| rig.home.clone())
                .display()
        ),
        "--clearenv",
        "--setenv PATH ",
        // The command, after the `--` that stops the helper reading it as an option.
        "--",
    ] {
        assert!(
            argv.contains(want),
            "`{want}` is not in the helper's argv:\n{argv}"
        );
    }
    assert!(
        argv.contains(&format!("{}:", rig.dir.join("bin").display()))
            || argv.contains(&rig.dir.join("bin").display().to_string()),
        "the keep-list's PATH is the fake remote's own, not this box's:\n{argv}"
    );
    assert!(
        !argv.contains("--new-session"),
        "a remote command must stay in the process group an interrupt kills:\n{argv}"
    );
    assert!(
        argv.ends_with("pwd"),
        "the command's own argv is what runs, and last:\n{argv}"
    );
    // The operator's ssh directory is never bound, at any path or under any name: this is the half
    // of that rule that would make it readable to a command.
    let their_ssh = rig.paths.user_ssh().display().to_string();
    assert!(
        !argv.contains(&their_ssh) && !argv.contains(".ssh"),
        "nothing in the view names the operator's ssh directory:\n{argv}"
    );
    assert!(
        !argv.contains(&format!(
            "--bind {} {}",
            rig.home.display(),
            rig.home.display()
        )),
        "`$HOME` itself is never writable, nor bound at its own path:\n{argv}"
    );

    // `$HOME` inside is the session's own, so a command writing to `~` does not touch the
    // operator's home. The fake implements no namespace, so the environment is what is asserted.
    let round = b
        .run(&Command {
            argv: vec!["sh".into(), "-c".into(), "echo $HOME".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("it runs");
    assert_eq!(round.exit, 0);
    let home_in_view = String::from_utf8_lossy(&round.stdout).trim().to_string();
    assert!(
        home_in_view.ends_with(&format!(".letibot-home/{SHORT}")),
        "the helper's HOME is the session's own: {home_in_view}"
    );
    assert_ne!(home_in_view, rig.home.display().to_string());
}

/// The session's network rule is the boundary's, and a decision rather than a default: a session
/// that seats network calls shares the host's namespace, and one that does not gets an empty one.
#[test]
fn the_network_namespace_follows_the_sessions_rule() {
    let mut denied = Rig::new("netdenied", FAKE_READBACK, true);
    let b = denied.place(Egress::Denied);
    b.run(&Command {
        argv: vec!["true".into()],
        cwd: String::new(),
        env: Vec::new(),
    })
    .expect("it runs");
    assert!(
        denied.bwrap_calls()[0].contains("--unshare-net"),
        "no network, by the session's rule: {:#?}",
        denied.bwrap_calls()
    );

    let mut shared = Rig::new("netshared", FAKE_READBACK, true);
    let b = shared.place(Egress::Host {
        why: "the mode seats network calls".into(),
    });
    b.run(&Command {
        argv: vec!["true".into()],
        cwd: String::new(),
        env: Vec::new(),
    })
    .expect("it runs");
    assert!(
        !shared.bwrap_calls()[0].contains("--unshare-net"),
        "the host's network, because the mode seats network calls: {:#?}",
        shared.bwrap_calls()
    );
    let described = b.describe();
    assert!(described.contains("CONFINED"), "{described}");
}

/// A host with no `bwrap` at all: the probe's answer is the fact, and the refusal names what is
/// missing. No fake host can produce this, since the machine behind it has `/usr/bin/bwrap`, so the
/// answer is built the way the probe builds it.
#[test]
fn a_host_with_no_helper_is_refused_and_says_which_helper() {
    use letibot_tools::exec::confine::{measured_from_probe, read_probe};
    use letibot_tools::exec::{Egress, ViewSpec};
    let probe = read_probe("helper=\nhome=/home/someone\n");
    assert!(probe.helper.is_empty(), "the host said it has none");
    let refused = measured_from_probe(
        &probe,
        ViewSpec::project_only("/home/someone/letibot-remote/the-repo/01abcdef"),
        Egress::Denied,
    )
    .expect_err("a host with no helper confines nothing");
    let said = refused.to_string();
    assert!(said.contains("`bwrap` is not on `PATH`"), "{said}");
    assert!(said.contains("apt install bubblewrap"), "{said}");
    assert!(
        said.contains("nothing was run in a way that claimed to be"),
        "a refusal must not be mistakable for a boundary: {said}"
    );
}

/// A host that cannot confine runs as it did before the boundary existed, and says so: unconfined, every
/// call a decision, with the probe's own reason on the placement.
#[test]
fn a_host_that_cannot_confine_falls_back_and_names_the_reason() {
    let mut rig = Rig::new("nobwrap", SAME_INODES, true);
    let b = rig.place(Egress::Denied);
    assert!(
        !b.is_confined(),
        "a host that entered nothing confines nothing"
    );
    assert!(
        b.boundary_refusal()
            .is_some_and(|w| w.contains("did not enter every required namespace")),
        "the reason is the measured one: {:?}",
        b.boundary_refusal()
    );
    assert_eq!(
        b.root_path(),
        None,
        "with no view there is no boundary fact, and `root_path` must not invent one"
    );
    let described = b.describe();
    assert!(described.contains("NOT CONFINED"), "{described}");
    let notes = b.placement_notes().join("\n");
    assert!(
        notes.contains("UNCONFINED") && notes.contains("required namespace"),
        "the placement says it, in the operator's own words: {notes}"
    );

    let out = b
        .run(&Command {
            argv: vec!["pwd".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("an unconfined command still runs");
    assert_eq!(out.exit, 0);
    assert!(
        rig.bwrap_calls().len() <= 1,
        "nothing wrapped the command beyond the probe itself: {:#?}",
        rig.bwrap_calls()
    );
}

/// A helper that runs but enters nothing is refused, not believed: the readback is compared
/// against the caller's own inodes, which is the only honest test of whether the namespace took.
#[test]
fn a_probe_whose_namespaces_did_not_take_falls_back_with_that_reason() {
    let mut rig = Rig::new("samens", SAME_INODES, true);
    let b = rig.place(Egress::Denied);
    assert!(!b.is_confined());
    let why = b.boundary_refusal().unwrap_or_default();
    assert!(
        why.contains("did not enter every required namespace"),
        "the refusal is the measured one: {why}"
    );
    assert!(why.contains("user"), "{why}");
}

/// A background job runs inside the boundary too, and `job_kill` still ends its group, which is why
/// [`letibot_tools::exec::Session::Kept`] exists: `--new-session` would move the sandbox out of the group
/// the launcher recorded.
#[test]
fn a_job_runs_inside_the_boundary_and_its_group_is_killed() {
    let mut rig = Rig::new("job", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    let host = b.processes_arc().expect("this backend starts processes");
    let id: JobId = host
        .spawn(&SpawnRequest {
            command: "echo job-inside-marker; sleep 300".into(),
            slug: Some("a-confined-job".into()),
            cwd: String::new(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: vec![("A_JOB_VARIABLE".into(), "set".into())],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");

    // The launcher is a file on that machine, and it is where the argv can be read back.
    let n = id.0.trim_start_matches('j').to_string();
    let launcher = std::fs::read_to_string(rig.jobs.join(format!("{n}.sh"))).expect("the launcher");
    assert!(launcher.contains("bwrap"), "{launcher}");
    assert!(
        launcher.contains(&format!("--chdir {}", b.worktree_path()))
            || launcher.contains(&format!("--chdir '{}'", b.worktree_path())),
        "the job's cwd is the boundary's chdir: {launcher}"
    );
    assert!(
        launcher.contains("--setenv A_JOB_VARIABLE set"),
        "a job's environment reaches the inside of the boundary: {launcher}"
    );
    assert!(
        !launcher.contains("--new-session"),
        "a job must stay in the group `job_kill` signals: {launcher}"
    );

    let waited = host.wait_job(&id, Duration::from_secs(2)).expect("a wait");
    let _ = waited;
    let out = host.output(&id, 0, usize::MAX).expect("its output");
    assert!(
        out.text().contains("job-inside-marker"),
        "the job really ran: {}",
        out.text()
    );
    let view = host.job(&id).expect("known");
    assert!(view.pid > 1, "the launcher wrote its pid: {view:?}");
    let started = Instant::now();
    let reaping = host
        .kill_job_as(&id, "the test asking")
        .expect("the kill is recorded");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the group kill took {:?}",
        started.elapsed()
    );
    assert!(reaping.clean(), "nothing survived: {reaping:?}");
    assert!(matches!(
        host.job(&id).expect("known").state,
        JobState::Killed { .. }
    ));
}

/// A job's secret takes the same road, one difference: a job's stdin is `/dev/null`, because it must
/// outlive the connection. Its launcher is a FILE on that machine, so the payload rides in there and
/// reaches the helper on the descriptor — never an argv, which is what `ps` reads.
#[test]
fn a_secret_reaches_a_confined_job_without_being_on_the_helpers_argv() {
    let mut rig = Rig::new("jobsecret", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    let host = b.processes_arc().expect("this backend starts processes");
    let id: JobId = host
        .spawn(&SpawnRequest {
            command: "printf 'token=%s' \"$GH_TOKEN\"".into(),
            slug: None,
            cwd: String::new(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: false,
            env: vec![("GH_TOKEN".into(), TOKEN.into())],
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    let _ = host.wait_job(&id, Duration::from_secs(20)).expect("a wait");
    let out = host.output(&id, 0, usize::MAX).expect("its output");
    assert!(
        out.text().contains(&format!("token={TOKEN}")),
        "the job did not get the secret: {}",
        out.text()
    );
    let helper = rig.bwrap_calls().join("\n");
    assert!(
        helper.contains("--args 200"),
        "the launcher did not give the helper a descriptor to read: {helper}"
    );
    assert!(
        !helper.contains(TOKEN),
        "the secret is in the helper's argv on that machine, where `ps` reads it: {helper}"
    );
}

/// A file tool on a confined session sees what a command sees and nothing else. This is the half a path
/// refusal on this box cannot reach on a placed session, where a path on the far machine resolves to
/// nothing here and passes.
#[test]
fn the_boundary_bounds_the_file_tools_and_not_only_the_commands() {
    use letibot_tools::backend::BackendError;
    let mut rig = Rig::new("rootpath", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    assert_eq!(b.root_path().as_deref(), Some(b.worktree_path()));
    assert_eq!(b.workspace_path().as_deref(), Some(b.worktree_path()));

    // Inside the view: the checkout, which is writable.
    b.write("notes.txt", b"inside")
        .expect("the checkout is writable");
    assert_eq!(b.read("notes.txt").expect("and readable"), b"inside");
    // Inside, and granted read-only: the toolchain, at its own path on that machine.
    std::fs::write(rig.home.join(".cargo/README-of-the-grant"), b"x").expect("a file");
    let granted = format!("{}/.cargo/README-of-the-grant", rig.home.display());
    assert!(
        b.read(&granted).is_ok(),
        "a grant is in the view, so the tools see it too"
    );
    // Inside, and bound read-only as a system root: a command can read it, so the tools can.
    assert!(b.read("/etc/hostname").is_ok() || b.read("/etc/passwd").is_ok());
    // Outside the view: refused, and named as a boundary rather than as a miss. `/srv` and not something
    // under the fixture's `/tmp`, which is one of the replaced roots and so absent for another reason.
    let outside = "/srv/notes-the-view-does-not-hold".to_string();
    let refused = b
        .read(&outside)
        .expect_err("a path the view does not contain is outside, not a miss");
    assert!(
        matches!(&refused, BackendError::Outside(p) if p == &outside),
        "a location the view does not hold is a boundary answer, not `no such file`: {refused:?}"
    );
    assert!(b.list(&outside).is_err() && b.stat(&outside).is_none());
    // And the unconfined half of the same fact: no view, so no claim about the far machine's
    // filesystem.
    let mut plain = Rig::new("rootpathnone", SAME_INODES, true);
    let unbounded = plain.place(Egress::Denied);
    assert_eq!(unbounded.root_path(), None);
    let theirs = format!("{}/notes-the-view-does-not-hold", plain.home.display());
    std::fs::write(&theirs, b"the operator's own file").expect("a file outside");
    assert!(
        unbounded.read(&theirs).is_ok(),
        "with no boundary there is no view, so nothing is refused for being outside one"
    );
}

/// The card is told where the call lands, and the three answers are three different sentences: the
/// difference between them is the difference between the answer being worth less and worth more.
#[test]
fn the_gate_is_told_about_the_boundary_and_not_shown_a_fixed_sentence() {
    use letibot_tools::GateCall;
    use letibot_tools::adjudicate::AdjudicatedGate;
    use letibot_tools::schema::Access;

    let mut rig = Rig::new("gate", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    let boundary = b.boundary().expect("the fake host confines");

    let args = serde_json::json!({ "command": "echo a-value > notes.txt" });
    let call = GateCall {
        name: "bash",
        access: Access::Exec,
        args: &args,
        turn_id: "t-1",
        call_id: "c-1",
        workspace: b.worktree_path(),
        target_exists: None,
        scripts: &[],
        preview: &[],
    };

    // 1. A boundary: the card says the view, and says what it means.
    let mut gate = AdjudicatedGate::closed().with_boundary(Some(boundary), None);
    let req = gate.request_for(&call);
    let said = req.boundary_facts.join("\n");
    assert!(said.contains("INSIDE a measured boundary"), "{said}");
    assert!(
        said.contains(b.worktree_path()),
        "the card names the view's own project: {said}"
    );
    assert!(
        said.contains("ABSENT"),
        "and says what a path outside it is: absent, not denied: {said}"
    );
    assert!(
        said.contains("no network at all"),
        "and the session's egress rule: {said}"
    );

    // 2. Asked for and refused: the card carries the probe's reason.
    let mut gate = AdjudicatedGate::closed().with_boundary(
        None,
        Some("the helper ran but did not enter every required namespace".into()),
    );
    let req = gate.request_for(&call);
    let said = req.boundary_facts.join("\n");
    assert!(
        said.contains("NOT sandboxed") && said.contains("did not enter every required namespace"),
        "{said}"
    );

    // 3. No question asked: the old sentence, which is true for a session that never wanted one.
    let mut gate = AdjudicatedGate::closed();
    let req = gate.request_for(&call);
    let said = req.boundary_facts.join("\n");
    assert!(said.contains("is not sandboxed"), "{said}");
    assert!(!said.contains("INSIDE a measured boundary"), "{said}");
}

/// What a confined session is asked about and what it still is: one gate, with no confinement input, so
/// what is measured is the line confinement makes meaningful. A shell that only looks at paths layer A
/// cannot place as outside is a read; one naming a path it can call outside keeps exec access.
#[test]
fn an_inside_read_is_admitted_unasked_and_an_outside_one_still_asks() {
    use letibot_tools::adjudicate::AdjudicatedGate;
    use letibot_tools::intent::Surroundings;
    use letibot_tools::mode::Mode;
    use letibot_tools::schema::Access;
    use letibot_tools::{Gate, GateCall, GateDecision};

    let mut rig = Rig::new("clause4", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    let workspace = b.worktree_path().to_string();
    let surroundings = Surroundings::from_env(workspace.clone()).with_pinned_shell(
        "the exec backend spawns /bin/sh -c, non-interactive, with the environment cleared",
    );
    let mut gate = AdjudicatedGate::closed()
        .with_mode(Mode::WRITES_ALLOWED)
        .with_surroundings(surroundings)
        .with_boundary(b.boundary(), None);

    let decide = |gate: &mut AdjudicatedGate, command: &str| {
        let args = serde_json::json!({ "command": command });
        let call = GateCall {
            name: "bash",
            access: Access::Exec,
            args: &args,
            turn_id: "t-1",
            call_id: "c-1",
            workspace: &workspace,
            target_exists: None,
            scripts: &[],
            preview: &[],
        };
        gate.admit(&call)
    };

    // Inside the view, and only looking: admitted at writes-allowed with nobody asked.
    assert!(
        matches!(decide(&mut gate, "cat README"), GateDecision::Admit),
        "a read inside the workspace is admitted without asking at writes-allowed"
    );
    // Outside the view, and layer A can name it: still exec, so it still asks, and this gate has
    // nobody behind it, which makes the difference visible rather than a card.
    assert!(
        !matches!(decide(&mut gate, "cat ~/.bashrc"), GateDecision::Admit),
        "a read of a path the classifier can name as outside keeps exec access and asks"
    );
    assert!(
        !matches!(decide(&mut gate, "cat /etc/shadow"), GateDecision::Admit),
        "and so does a system path"
    );
}

/// The placement is where the mode's answer comes from, and a host that confines nothing must not
/// read as one: the fact `harnessd` takes as `backend_confined`.
#[test]
fn confined_is_a_fact_read_off_the_backend() {
    let mut confined = Rig::new("factyes", FAKE_READBACK, true);
    let b = confined.place(Egress::Denied);
    let boundary = b
        .boundary()
        .expect("a confined backend reports the boundary that produced its argv");
    assert!(
        boundary.mechanism.contains("bubblewrap"),
        "the mechanism is named: {}",
        boundary.mechanism
    );
    assert_eq!(
        boundary.view.project,
        PathBuf::from(b.worktree_path()),
        "the view's project is the checkout"
    );
    assert!(
        boundary.complete(),
        "the three required namespaces were measured: {}",
        boundary.describe()
    );

    let mut unconfined = Rig::new("factno", SAME_INODES, true);
    let u = unconfined.place(Egress::Denied);
    assert!(
        u.boundary().is_none(),
        "an unconfined backend has no boundary to report, whatever a caller hoped"
    );
    assert!(
        u.boundary_refusal().is_some_and(|w| !w.is_empty()),
        "and it says why, so the card can"
    );
}

/// The fixture's secret. A token-shaped value that is nobody's token, searched for verbatim on both
/// command lines: the ssh this box spawns, and the shell the far side runs.
const TOKEN: &str = "ghs_r130fixtureSECRETvalue0123456789";

/// `cargo_home` is the machine's cargo home, shared by every session placed there, so the view has to
/// hold it WRITABLE — and the ordinary spelling of it, `~/.cargo`, is a directory the toolchain grants
/// have already bound read-only. This is the one grant that upgrades what the view already has.
#[test]
fn a_shared_cargo_home_is_the_one_writable_grant_in_the_view() {
    let mut rig = Rig::new("cargohome", FAKE_READBACK, true);
    rig.host.cargo_home = Some("~/.cargo".into());
    let b = rig.place(Egress::Denied);
    assert!(b.is_confined(), "the fake host answered the probe");
    let home = std::fs::canonicalize(&rig.home).unwrap_or_else(|_| rig.home.clone());
    assert_eq!(
        b.boundary()
            .expect("a confined backend reports its boundary")
            .view
            .granted()
            .into_iter()
            .filter(|(p, _)| p.as_path() == home.join(".cargo"))
            .collect::<Vec<_>>(),
        vec![(home.join(".cargo"), true)],
        "the toolchain's read-only grant is upgraded, not bound twice"
    );

    let out = b
        .run(&Command {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf '%s' \"$CARGO_HOME\"".into(),
            ],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    assert_eq!(out.exit, 0, "{:?}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        home.join(".cargo").display().to_string(),
        "the command is told the cargo home the host resolved, not the spelling the file used"
    );

    let calls = rig.bwrap_calls();
    let argv = calls.last().expect("the command's call");
    let cargo = home.join(".cargo").display().to_string();
    assert!(
        argv.contains(&format!("--bind-try {cargo} {cargo}")),
        "a registry a fetch writes has to be writable:\n{argv}"
    );
    assert!(
        !argv.contains(&format!("--ro-bind-try {cargo} {cargo}")),
        "and not ALSO read-only, which a later bind would be:\n{argv}"
    );
    assert!(
        argv.contains(&format!("--setenv CARGO_HOME {cargo}")),
        "the view and the variable name one path:\n{argv}"
    );
}

fn token_env() -> Vec<(String, String)> {
    vec![
        ("GH_TOKEN".to_string(), TOKEN.to_string()),
        ("LETIBOT_PLAIN".to_string(), "in-the-open".to_string()),
    ]
}

/// A secret never goes on a command line, on either machine: here the ssh this box spawns carries it,
/// there the helper does, and `ps` reads both. It travels on the session's stdin instead, onto the
/// descriptor the helper reads `--args` from, and reaches the command's own environment.
#[test]
fn a_secret_crosses_to_a_remote_command_without_being_on_any_command_line() {
    let mut rig = Rig::new("secret", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    assert!(b.is_confined(), "the fake host answered the probe");
    let out = b
        .run(&Command {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf 'token=%s plain=%s' \"$GH_TOKEN\" \"$LETIBOT_PLAIN\"".to_string(),
            ],
            cwd: String::new(),
            env: token_env(),
        })
        .expect("the command runs");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.exit, 0, "{said}");
    // The far side has it: a secret that never arrives is a silent `gh` failure, not a fix.
    assert!(
        said.contains(&format!("token={TOKEN}")),
        "the secret did not reach the command's environment on that machine: {said}"
    );
    assert!(said.contains("plain=in-the-open"), "{said}");

    // And no argv on either side carries it, by value or as `NAME=value`.
    let ssh = rig.ssh_calls();
    assert!(
        !ssh.contains(TOKEN) && !ssh.contains(&format!("GH_TOKEN={TOKEN}")),
        "the secret is on the ssh command line, where `ps` reads it: {ssh}"
    );
    assert!(
        ssh.contains("--args"),
        "the helper was not asked to read the descriptor the secret comes on: {ssh}"
    );
    let helper = rig.bwrap_calls().join("\n");
    assert!(
        !helper.contains(TOKEN),
        "the secret is in the helper's argv on that machine, where `ps` reads it: {helper}"
    );
    assert!(
        helper.contains("--args 200"),
        "the helper reads the secrets from the fixed descriptor: {helper}"
    );
    // The caller's non-secret pair stays where it was: a pair that is not a secret has nothing to
    // hide, and moving it would be a second behaviour to keep.
    assert!(
        helper.contains("--setenv LETIBOT_PLAIN in-the-open"),
        "an ordinary pair still travels as it did: {helper}"
    );
}

/// The perimeter's own pairs reach a confined command too, and a value whose PROVENANCE is a secret
/// goes on the descriptor even when its name says nothing: a name-based split would have spelled it
/// on the helper's argv, which `ps` on that machine reads.
#[test]
fn a_perimeters_secret_crosses_to_a_confined_command_without_its_name_helping() {
    const GIVEN: &str = "r121fixtureCONFINEDsecret0123456789";
    let mut rig = Rig::new("perimeterenv", FAKE_READBACK, true);
    let b = rig.place_with(
        Egress::Denied,
        vec![("A_PERIMETER_PAIR".to_string(), "a value".to_string())],
        vec![("A_PLAINLY_NAMED_PAIR".to_string(), GIVEN.to_string())],
        Vec::new(),
    );
    assert!(b.is_confined(), "the fake host answered the probe");
    let out = b
        .run(&Command {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf '%s|%s' \"$A_PERIMETER_PAIR\" \"$A_PLAINLY_NAMED_PAIR\"".to_string(),
            ],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.exit, 0, "{said}");
    assert_eq!(said, format!("a value|{GIVEN}"), "{said}");

    let ssh = rig.ssh_calls();
    assert!(
        !ssh.contains(GIVEN),
        "the secret is on the ssh command line, where `ps` reads it: {ssh}"
    );
    let helper = rig.bwrap_calls().join("\n");
    assert!(
        !helper.contains(GIVEN),
        "the secret is in the helper's argv on that machine: {helper}"
    );
    assert!(
        helper.contains("--args 200"),
        "a value the caller marks a secret has to ask for the descriptor, whatever its name: \
         {helper}"
    );
    assert!(
        helper.contains("--setenv A_PERIMETER_PAIR a value"),
        "a literal is spelled as it always was: {helper}"
    );
}

/// One of the operator's grants, for a session whose config named it at line 12 of the user file.
fn granted(path: &str, write: bool) -> HostGrant {
    HostGrant {
        path: path.to_string(),
        write,
        label: "[boundary]".to_string(),
        from: Origin {
            file: PathBuf::from("/home/operator/.config/letibot/leticode.toml"),
            line: 12,
            user: true,
        },
    }
}

/// The per-command bwrap argv that bound `path`, if any: the view is the argv, since the fake helper
/// implements no mount at all.
fn the_call_binding(rig: &Rig, path: &Path) -> Option<String> {
    let bind = format!("--bind-try {} {}", path.display(), path.display());
    rig.bwrap_calls().into_iter().find(|c| c.contains(&bind))
}

/// A `grants_rw` in the operator's `[boundary]` reaches the view on ANOTHER machine: bound at the path
/// where it really is there, after the tmpfs that empties `/run`, and `~/` is that machine's home.
#[test]
fn the_operators_grants_reach_the_view_on_the_host() {
    let mut rig = Rig::new("grants", FAKE_READBACK, true);
    let there = rig.home.join("scratch-granted");
    std::fs::create_dir_all(&there).expect("a granted directory on the host");
    let there = there.canonicalize().expect("the host's own spelling");
    let b = rig.place_with(
        Egress::Denied,
        Vec::new(),
        Vec::new(),
        vec![granted("~/scratch-granted", true)],
    );
    assert!(b.is_confined(), "the fake host answered the probe");
    // A command, so the place is asked to build the argv a command runs in.
    let _ = b.run(&Command {
        argv: vec!["true".into()],
        cwd: String::new(),
        env: Vec::new(),
    });
    let call = the_call_binding(&rig, &there).unwrap_or_else(|| {
        panic!(
            "`{}` was not bound in the view there: {:#?}",
            there.display(),
            rig.bwrap_calls()
        )
    });
    let argv: Vec<&str> = call.trim_start_matches("ARGV ").split(' ').collect();
    let at = |needle: &str| argv.iter().position(|a| *a == needle);
    let tmpfs = at("/run").expect("`/run` is emptied here");
    let bound = argv
        .windows(2)
        .position(|w| w[0] == "--bind-try" && w[1] == there.display().to_string())
        .expect("the grant is bound");
    assert!(
        bound > tmpfs,
        "a grant must come after the tmpfs, or the tmpfs hides it: {call}"
    );
    assert_eq!(argv[bound + 2], there.display().to_string());
    assert!(
        !call.contains("~/scratch-granted"),
        "the config's spelling is not what a command is handed: {call}"
    );
}

/// A grant this machine has and the host does not is dropped, with a line on the placement's notes:
/// a stale line in a config must never be a placement that will not open.
#[test]
fn a_grant_the_host_does_not_have_is_dropped_with_a_line_on_the_notes() {
    let mut rig = Rig::new("grantmissing", FAKE_READBACK, true);
    let b = rig.place_with(
        Egress::Denied,
        Vec::new(),
        Vec::new(),
        vec![
            granted("~/not-on-that-machine", true),
            granted("/run/letibot-no-such-socket", false),
        ],
    );
    assert!(
        b.is_confined(),
        "a path that is not there does not fail the placement"
    );
    let notes = b.placement_notes().join("\n");
    for (path, key) in [
        ("~/not-on-that-machine", "[boundary] grants_rw"),
        ("/run/letibot-no-such-socket", "[boundary] grants_ro"),
    ] {
        assert!(
            notes.contains(path) && notes.contains(key) && notes.contains(&rig.host.name),
            "a dropped grant is said, with the key that wrote it: {notes}"
        );
    }
    let argv = rig.bwrap_calls().join("\n");
    assert!(
        !argv.contains("not-on-that-machine") && !argv.contains("letibot-no-such-socket"),
        "neither is bound: {argv}"
    );
}

/// A grant of a path that is a symlink is bound where it REALLY is, because a bind lands on the
/// target there: `/var/run/docker.sock` is `/run/docker.sock` on these hosts, and the view links the
/// two spellings so a program asking for either finds it.
#[test]
fn a_granted_symlink_is_bound_where_it_really_is() {
    let mut rig = Rig::new("grantlink", FAKE_READBACK, true);
    let real = rig.home.join("the-real-dir");
    std::fs::create_dir_all(&real).expect("the directory a link points at");
    std::fs::write(real.join("a-socket"), b"not really a socket").expect("the socket file");
    std::os::unix::fs::symlink(&real, rig.home.join("the-link")).expect("a link");
    let real = real.canonicalize().expect("the host's own spelling");
    let b = rig.place_with(
        Egress::Denied,
        Vec::new(),
        Vec::new(),
        vec![granted("~/the-link/a-socket", true)],
    );
    assert!(b.is_confined(), "the fake host answered the probe");
    let _ = b.run(&Command {
        argv: vec!["true".into()],
        cwd: String::new(),
        env: Vec::new(),
    });
    let target = real.join("a-socket");
    let call = the_call_binding(&rig, &target).unwrap_or_else(|| {
        panic!(
            "`{}` is where the program looks, so that is what is bound: {:#?}",
            target.display(),
            rig.bwrap_calls()
        )
    });
    assert!(
        !call.contains("the-link"),
        "the link is resolved on the host, not bound as written: {call}"
    );
}

/// The other half of the same rule: what the preamble takes off stdin is exactly its own bytes, so a
/// command that reads stdin reads its OWN stdin — which here is nothing, never the secret ahead of it.
#[test]
fn a_remote_command_reading_stdin_gets_its_own_and_not_the_secret() {
    let mut rig = Rig::new("stdin", FAKE_READBACK, true);
    let b = rig.place(Egress::Denied);
    let out = b
        .run(&Command {
            argv: vec!["sh".into(), "-c".into(), "cat; printf 'done'".into()],
            cwd: String::new(),
            env: token_env(),
        })
        .expect("the command runs");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.exit, 0, "{said}");
    assert_eq!(
        said, "done",
        "the command read something that was not its own stdin: {said}"
    );
    assert!(
        !said.contains(TOKEN),
        "the secret was left on the command's stdin: {said}"
    );

    // The other stdin in this file still works: a write's bytes are fed to the far side and arrive
    // whole, which is the door a preamble must not eat.
    let bytes: Vec<u8> = (0u8..=255)
        .chain(b"tail with a newline\n".to_vec())
        .collect();
    b.write("fed.bin", &bytes).expect("the write lands");
    assert_eq!(
        b.read("fed.bin").expect("it reads back"),
        bytes,
        "the bytes fed on stdin are the file's, whole"
    );
}

/// `stable_paths`: the same directory twice, under a name every session on that machine shares, so
/// two sessions hand their compiler one set of absolute paths. The real paths stay the real paths.
#[test]
fn a_stable_host_mounts_the_checkout_and_its_build_directory_at_the_fixed_names() {
    let mut rig = Rig::new("stable", FAKE_READBACK, true);
    rig.host.stable_paths = true;
    let b = rig.place(Egress::Denied);
    assert!(b.is_confined(), "the fake host answered the probe");

    let out = b
        .run(&Command {
            argv: vec!["pwd".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    assert_eq!(out.exit, 0, "{:?}", String::from_utf8_lossy(&out.stdout));
    // The fake helper is not a mount namespace, so it cannot `cd` into a name only a real view has:
    // what it can say is what it was handed, which is the argv below.

    // The real paths: what this side keeps, and what a path is where the machine has it.
    let real = rig.worktree.clone();
    assert_eq!(
        b.worktree_path(),
        real.display().to_string(),
        "the placement's own record of the checkout does not move"
    );
    let target = real
        .parent()
        .and_then(|root| root.parent())
        .expect("the placement's root")
        .join(".letibot-home")
        .join(SHORT)
        .join("target");
    assert!(target.is_dir(), "the build directory was made: {target:?}");

    let calls = rig.bwrap_calls();
    let argv = calls.last().expect("the command's call");
    for want in [
        format!("--bind-try {} /run/letibot/work", real.display()),
        format!("--bind-try {} /run/letibot/target", target.display()),
        "--setenv CARGO_TARGET_DIR /run/letibot/target".to_string(),
        "--chdir /run/letibot/work".to_string(),
        // The checkout is still where it really is as well, because `git` finds its repository
        // through the worktree's own pointer and a session may still name the real path.
        format!("--bind {} {}", real.display(), real.display()),
    ] {
        assert!(argv.contains(&want), "{want} is not in {argv}");
    }

    let notes = b.placement_notes().join("\n");
    assert!(
        notes.contains("/run/letibot/work") && notes.contains("/run/letibot/target"),
        "the placement says where the session sees its tree: {notes}"
    );
    assert_eq!(
        b.workspace_path().as_deref(),
        Some("/run/letibot/work"),
        "the session's workspace is spelled the way its own tools are"
    );
    // And the machine's own name for that same tree: the gate places a path against both, or a
    // write to the session's own checkout asks whoever spells it the other way.
    assert_eq!(
        b.workspace_aliases(),
        vec![real.display().to_string()],
        "the placement's other name for the checkout"
    );
}

/// The other half of the switch: without it nothing is mounted and no path is translated, which is
/// every host until the operator names one.
#[test]
fn without_stable_paths_the_view_keeps_the_checkouts_own_names() {
    let mut rig = Rig::new("nostable", FAKE_READBACK, true);
    assert!(!rig.host.stable_paths, "off unless the file says otherwise");
    let b = rig.place(Egress::Denied);

    let out = b
        .run(&Command {
            argv: vec!["pwd".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        b.worktree_path(),
        "a command starts at the checkout itself"
    );

    let calls = rig.bwrap_calls();
    let argv = calls
        .last()
        .expect("the command's call")
        .replace(&rig.worktree.display().to_string(), "<wt>");
    assert!(
        !argv.contains("/run/letibot/work"),
        "nothing is mounted at the fixed name: {argv}"
    );
    assert!(
        !argv.contains("CARGO_TARGET_DIR"),
        "the build directory is cargo's own, inside the checkout: {argv}"
    );
    assert_eq!(
        b.workspace_path().as_deref(),
        Some(b.worktree_path()),
        "the session's workspace is the real checkout"
    );
    assert!(
        b.workspace_aliases().is_empty(),
        "one name is not a second name: {:?}",
        b.workspace_aliases()
    );
    assert!(
        !b.placement_notes().join("\n").contains("stable_paths"),
        "there is nothing to report about a key this host does not set"
    );
}

/// The model's paths are the fixed ones and the machine's are not: a read, a write, a listing and a
/// stat all translate, and what comes back is spelled the way the model must name it next.
#[test]
fn a_fixed_path_is_read_written_and_listed_where_the_machine_has_it() {
    let mut rig = Rig::new("stabletrans", FAKE_READBACK, true);
    rig.host.stable_paths = true;
    let b = rig.place(Egress::Denied);

    // A write under the fixed name lands on the machine, at the file it names.
    b.write("/run/letibot/work/written-by-the-model", b"hello")
        .expect("the write lands");
    assert_eq!(
        std::fs::read(rig.worktree.join("written-by-the-model")).expect("the real file"),
        b"hello",
        "the write went to the checkout the placement owns, not to a `/run` on that machine"
    );
    // And it reads back under both spellings, because both name the same file.
    assert_eq!(
        b.read("/run/letibot/work/written-by-the-model")
            .expect("the fixed spelling"),
        b"hello"
    );
    assert_eq!(
        b.read(&format!("{}/written-by-the-model", b.worktree_path()))
            .expect("the real spelling"),
        b"hello"
    );

    // A listing answers in the fixed spelling, so a row the model is handed can be read back.
    let rows = b.list(".").expect("the checkout lists");
    let names: Vec<&str> = rows.iter().map(|e| e.path.as_str()).collect();
    assert!(
        names.contains(&"/run/letibot/work/README"),
        "the rows are spelled where the session is: {names:?}"
    );
    assert!(
        rows.iter()
            .any(|e| e.path.starts_with("/run/letibot/work/")),
        "every row is: {names:?}"
    );
    let stat = b
        .stat("/run/letibot/work/README")
        .expect("the file is there");
    assert_eq!(stat.path, "/run/letibot/work/README");

    // A job's cwd is the fixed name too, which is what the launcher's `cd` is built from.
    assert_eq!(b.workdir("src").expect("a cwd"), "/run/letibot/work/src");
    assert_eq!(b.workdir("").expect("the checkout"), "/run/letibot/work");
}

/// A job's launcher `cd`s to the fixed name and the helper `--chdir`s there, so a build a session
/// starts in the background compiles at the same paths as the one it runs itself.
#[test]
fn a_jobs_launcher_starts_at_the_fixed_name() {
    let mut rig = Rig::new("stablejob", FAKE_READBACK, true);
    rig.host.stable_paths = true;
    let b = rig.place(Egress::Denied);
    let host = b.processes_arc().expect("this backend starts processes");
    let id: JobId = host
        .spawn(&SpawnRequest {
            command: "sleep 60".into(),
            slug: None,
            cwd: String::new(),
            scope: ScopeKind::Session,
            scope_name: None,
            background: true,
            env: Vec::new(),
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .expect("the job starts");
    let n = id.0.trim_start_matches('j').to_string();
    let launcher = std::fs::read_to_string(rig.jobs.join(format!("{n}.sh"))).expect("the launcher");
    // The two halves name the directory differently on purpose: the `cd` is the machine's own
    // shell, and the `--chdir` is inside the view. A launcher whose `cd` named the fixed path would
    // die at `exit 97`, because no host has one.
    assert!(
        launcher.contains(&format!("cd {} || exit 97", rig.worktree.display())),
        "the launcher starts where the machine has the tree: {launcher}"
    );
    assert!(
        launcher.contains("--chdir /run/letibot/work"),
        "and the helper starts where the session does: {launcher}"
    );
    assert!(
        launcher.contains("--setenv CARGO_TARGET_DIR /run/letibot/target"),
        "a background build writes to the shared build directory: {launcher}"
    );
    let _ = host.kill_job_as(&id, "the test asking");
}

/// An unconfined placement cannot mount anything, so the operator is told once that what they asked
/// for is not in force - and the session runs exactly as it did before the key existed.
#[test]
fn a_host_that_cannot_confine_says_stable_paths_is_not_in_force() {
    // A shim that enters no namespace: a missing `bwrap` would find the machine's own on PATH.
    let mut rig = Rig::new("stableunconf", SAME_INODES, true);
    rig.host.stable_paths = true;
    let b = rig.place(Egress::Denied);
    assert!(!b.is_confined(), "nothing measured a boundary");
    let notes = b.placement_notes().join("\n");
    assert!(
        notes.contains("`stable_paths` is set for"),
        "the one note about the key: {notes}"
    );
    assert_eq!(
        notes.matches("`stable_paths` is set for").count(),
        1,
        "said once, not per call: {notes}"
    );
    assert_eq!(
        b.workspace_path().as_deref(),
        Some(b.worktree_path()),
        "the session keeps the paths the machine has"
    );
    // And a command runs where it always did, with no build directory variable in sight.
    let out = b
        .run(&Command {
            argv: vec!["pwd".into()],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("the command runs");
    assert_eq!(out.exit, 0, "{:?}", String::from_utf8_lossy(&out.stdout));
    // The probe's own refusal quotes the view it was asked to measure, so a fixed path may appear
    // in that diagnosis. What must not appear is a CLAIM: the placement says the fixed names are in
    // force only where it measured them.
    assert!(
        !notes.contains("see the checkout at"),
        "the placement does not claim a view it did not measure: {notes}"
    );
}

/// A host that mounts every session's tree at fixed names needs the cache's SERVER inside the same
/// view as the compile: the server is what writes the objects and the dep-info files, so a server
/// outside the view would write `/run/letibot/target/...` on a machine where nothing is mounted
/// there and fail the build. So the client is the sccache program itself, on a port of the
/// session's own, and the close stops that server.
#[test]
fn a_rebinding_host_runs_the_cache_server_inside_the_sessions_own_view() {
    let mut rig = Rig::new("sccache", FAKE_READBACK, true);
    rig.host.stable_paths = true;
    rig.host.rustc_wrapper = Some("~/.cargo/bin/sccache-rustc".into());
    rig.host.sccache_dir = Some("~/.cache/sccache".into());
    // The host as it is on a machine the operator set up: a wrapper beside the program it runs, and
    // a cache directory. The stub writes down what it is asked, so the close's `--stop-server` is a
    // fact and not a claim.
    let bin = rig.home.join(".cargo/bin");
    std::fs::create_dir_all(&bin).expect("a cargo bin");
    write_executable(&bin.join("sccache-rustc"), "#!/bin/sh\nexec \"$@\"\n");
    let asked = rig.dir.join("sccache-asked.txt");
    write_executable(
        &bin.join("sccache"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexit 0\n",
            asked.display()
        ),
    );

    let cache = rig.home.join(".cache/sccache");
    std::fs::create_dir_all(&cache).expect("the cache directory");

    let b = rig.place(Egress::Host {
        why: "allow-all".into(),
    });
    assert!(b.is_confined(), "the fake host answered the probe");
    let program = std::fs::canonicalize(bin.join("sccache")).expect("the program");
    let cache_real = std::fs::canonicalize(&cache).expect("the cache");
    let notes = b.placement_notes().join("\n");
    let port = notes
        .split("port ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|p| p.trim_end_matches(':').parse::<u16>().ok())
        .unwrap_or_else(|| panic!("the placement names the port: {notes}"));
    assert!((22000..26095).contains(&port), "a port of its own: {port}");

    // What the session's own commands carry: the program, not the wrapper, and the port.
    let out = b
        .run(&Command {
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf 'W=[%s] P=[%s] D=[%s]' \"$RUSTC_WRAPPER\" \"$SCCACHE_SERVER_PORT\" \
                 \"$SCCACHE_DIR\""
                    .into(),
            ],
            cwd: String::new(),
            env: Vec::new(),
        })
        .expect("a command on the fake host");
    assert_eq!(out.exit, 0, "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "W=[{}] P=[{port}] D=[{}]",
            program.display(),
            cache_real.display()
        ),
        "the client is the program, on this session's port, writing the shared cache"
    );
    // The cache is bound writable, which is what lets the server inside the view write it.
    let calls = rig.bwrap_calls();
    let argv = calls.last().expect("the command's call");
    let bound = cache_real.display().to_string();
    assert!(
        argv.contains(&format!("--bind-try {bound} {bound}")),
        "the shared cache has to be writable inside every view: {argv}"
    );

    // And the close stops the server it started: `--stop-server`, with that port on the command's
    // own environment, and the program it started it with.
    let closed = b.close().unwrap_or_default();
    assert!(
        closed.contains(&format!(
            "server this session started on port {port} was stopped"
        )),
        "the close says what it ended: {closed}"
    );
    let log = std::fs::read_to_string(&asked).unwrap_or_default();
    assert!(
        log.lines().any(|l| l.contains("--stop-server")),
        "the close asked the program to stop:\n{log}"
    );
    // The port is that server's, not the host's: `sccache --stop-server` reads the same variable.
    assert!(
        rig.ssh_calls()
            .contains(&format!("SCCACHE_SERVER_PORT={port}")),
        "the stop names the port: {}",
        rig.ssh_calls()
    );
}
