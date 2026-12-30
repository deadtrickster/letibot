//! An allow-all session placed on another host builds no bwrap view, and neither does its child.
//! Its own `bash` command runs on the machine itself, not inside a project-rooted view; the fake
//! host's `bwrap` answers the probe successfully, so a boundary built here is the bug this catches.

use std::path::{Path, PathBuf};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Harness, Parts};
use letibot_sessionlog::registry::Registry;
use letibot_tools::builtins::task::Placement;

/// This run's own session id, whose last eight characters name the checkout and the branch. The
/// fake host is this box, so a shared id would have a close read another run's still-marked
/// process as this session's and refuse to sweep.
static SESSION: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(letibot_tools::testing::session_id);

struct Rig {
    dir: PathBuf,
    home: PathBuf,
    repo: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let dir = letibot_sessionlog::testing::scratch("letibot-remote-allow-all");
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("home")).expect("home");
        // Resolved, because the remote resolves it: `pwd -P` on the far side turns `/var` into
        // `/private/var`, so comparing against the unresolved path would fail for the wrong reason.
        let dir = dir.canonicalize().unwrap_or(dir);
        let bin = dir.join("bin");
        let home = dir.join("home");
        // The fake ssh: flags ignored, the last argument is the remote command, and `HOME` is the
        // machine's - so `root = "~/letibot-remote"` is expanded *there*.
        let ssh = bin.join("ssh");
        letibot_tools::testing::write_stub(
            &ssh,
            &format!(
                "#!/bin/bash\n\
                 export PATH='{}':$PATH\n\
                 export HOME='{}'\n\
                 for last; do :; done\n\
                 exec bash -lc \"$last\"\n",
                bin.display(),
                home.display()
            ),
        );
        let repo = dir.join("the-repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        letibot_tools::testing::repo_config(&repo);
        std::fs::write(repo.join("README"), b"the first commit\n").expect("a file");
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "-q", "-m", "the first commit"]);

        // `mise = false` because this host is a directory on the box running the test: the default
        // would probe for mise and wrap every command in it.
        let hosts = dir.join("hosts.toml");
        std::fs::write(
            &hosts,
            "[host.fake]\nhostname = \"fake.invalid\"\nuser = \"tester\"\nroot = \"~/letibot-remote\"\nmise = false\n",
        )
        .expect("a hosts file");
        let paths = letibot_tools::remote::Paths::in_home(&home);
        std::fs::create_dir_all(paths.keys()).expect("the keys directory");
        std::fs::write(paths.default_key("fake"), b"a dedicated key").expect("the key");
        std::fs::write(
            paths.known_hosts(),
            "fake.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n",
        )
        .expect("the host key");
        // SAFETY: this test binary is one file and these are read by nothing else in it, before any
        // thread that would read them starts.
        unsafe {
            std::env::set_var("LETIBOT_HOSTS", &hosts);
            std::env::set_var("LETIBOT_SSH", &ssh);
            std::env::set_var("HOME", &home);
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        Rig { dir, home, repo }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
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

/// The readback a fake helper returns from the probe: every namespace entered under an inode of
/// its own, both seals held. Without it a probe would answer that the host cannot confine, and a
/// bug that builds a view for an allow-all session would pass by looking unconfined.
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

/// A `bwrap` on the fake host's PATH that answers the probe and records every call, so a test can
/// prove no boundary was built by the absence of an invocation rather than by a sentence.
fn install_fake_bwrap(bin: &Path, log: &Path) {
    let shim = format!(
        "#!/bin/bash\n\
         [ $# -eq 0 ] && exit 0\n\
         if [ \"$1\" = \"--version\" ]; then echo 'bubblewrap 0.11.1 (fake)'; exit 0; fi\n\
         printf 'ARGV %s\\n' \"$*\" >> '{log}'\n\
         args=(); cmd=(); envp=(); fromfd=(); cleared=0; seen=0\n\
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
         case \"${{cmd[*]}}\" in\n\
           *'readlink /proc/self/ns/'*)\n\
             {FAKE_READBACK}\n\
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
        log = log.display()
    );
    letibot_tools::testing::write_stub(&bin.join("bwrap"), &shim);
}

#[test]
fn an_allow_all_host_placement_and_its_child_build_no_boundary_view() {
    use letibot_tools::mode::Mode;
    let rig = Rig::new();
    let bwrap_log = rig.dir.join("bwrap.log");
    install_fake_bwrap(&rig.dir.join("bin"), &bwrap_log);

    let mut cfg = Config::for_this_box(&rig.repo);
    cfg.session_id = SESSION.clone();
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.context_window = Some(32_768);
    cfg.socket = rig.dir.join("daemon.sock");
    cfg.placement = Placement::Remote("fake".into());
    cfg.mode = Mode::ALLOW_ALL;

    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let registry = Registry::new();
    let hub = registry.new_hub(SESSION.clone());
    let mut parent = Harness::open(&parts, cfg.clone(), hub).expect("the allow-all session opens");
    assert_eq!(
        parent.config().mode,
        Mode::ALLOW_ALL_HERE,
        "the flag's allow-all is the consented point on this box"
    );
    let described = parent.wiring().backend.clone();
    assert!(
        described.contains("NOT CONFINED") && !described.contains("CONFINED, and measured"),
        "an allow-all placed session was given a boundary: {described}"
    );
    let parent_marker = rig.home.join("allow-all-parent-ran");
    parent
        .run_operator_call(
            "h-parent",
            "bash",
            &format!(
                "{{\"command\":\"echo parent > {}\"}}",
                parent_marker.display()
            ),
            "dead",
        )
        .expect("the parent's command runs");
    assert!(parent_marker.is_file(), "the parent's command did not run");
    let calls = std::fs::read_to_string(&bwrap_log).unwrap_or_default();
    assert!(
        calls.is_empty(),
        "an allow-all placed session built a bwrap view: {calls}"
    );

    let mut child_cfg = parent.config().clone();
    child_cfg.session_id = format!("{}-sub-1", SESSION.as_str());
    child_cfg.parent_session_id = Some(SESSION.clone());
    child_cfg.mode = parent.config().mode;
    let child_id = child_cfg.session_id.clone();
    let child_hub = registry.new_hub(child_id.clone());
    let mut child = Harness::open(&parts, child_cfg, child_hub).expect("the child opens");
    assert_eq!(
        child.config().mode,
        Mode::ALLOW_ALL_HERE,
        "the child of an allow-all parent is at the same point"
    );
    let described = child.wiring().backend.clone();
    assert!(
        described.contains("NOT CONFINED") && !described.contains("CONFINED, and measured"),
        "the child of an allow-all placed session was given a boundary: {described}"
    );
    let child_marker = rig.home.join("allow-all-child-ran");
    child
        .run_operator_call(
            "h-child",
            "bash",
            &format!(
                "{{\"command\":\"echo child > {}\"}}",
                child_marker.display()
            ),
            "dead",
        )
        .expect("the child's command runs");
    assert!(child_marker.is_file(), "the child's command did not run");
    let calls = std::fs::read_to_string(&bwrap_log).unwrap_or_default();
    assert!(
        calls.is_empty(),
        "an allow-all child on a placed session built a bwrap view: {calls}"
    );
    let _ = child.close_backend();
    let _ = parent.close_backend();
}
