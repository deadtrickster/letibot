//! `check` against a stand-in script: what crosses the boundary, what the script is given, and what
//! settles into the session. No network and no ssh: the script is a local file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_tools::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use letibot_tools::builtins::check::Check;
use letibot_tools::exec::{HostProcesses, JobId, JobState, NoScopes, ProcessHost};
use letibot_tools::runtime::Invocation;
use letibot_transcript::ToolOutcome;
use serde_json::json;

/// The longest a stand-in may take before it is the thing that failed.
const CEILING: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output()
        .expect("git");
    assert!(
        o.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn write_program(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).expect("the script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("its mode");
}

/// A session: its tree, its job table, and where its commands may write.
struct Seat {
    tree: PathBuf,
    host: Arc<HostProcesses>,
    writable: Vec<PathBuf>,
}

impl ExecBackend for Seat {
    fn run(&self, cmd: &Command) -> Result<Output, BackendError> {
        let o = std::process::Command::new(&cmd.argv[0])
            .args(&cmd.argv[1..])
            .current_dir(self.tree.join(&cmd.cwd))
            .output()
            .map_err(|e| BackendError::Io(e.to_string()))?;
        Ok(Output {
            stdout: o.stdout,
            stderr: o.stderr,
            exit: o.status.code().unwrap_or(-1),
        })
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        std::fs::read(self.tree.join(path)).map_err(|_| BackendError::NotFound(path.into()))
    }
    fn write(&self, _: &str, _: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("write"))
    }
    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        Some(self.host.clone())
    }
    fn writable_places(&self) -> Vec<PathBuf> {
        self.writable.clone()
    }
    fn list(&self, _: &str) -> Result<Vec<DirEntry>, BackendError> {
        Ok(Vec::new())
    }
    fn stat(&self, _: &str) -> Option<DirEntry> {
        None
    }
    fn describe(&self) -> String {
        "a session in a fixture".into()
    }
}

struct Rig {
    root: PathBuf,
    seat: Seat,
    head: String,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Rig {
    /// A repository with `main`, `origin/main` and one commit of the session's own on top.
    fn new(tag: &str) -> Rig {
        let root = std::env::temp_dir().join(format!("lb-check-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = root.join("tree");
        std::fs::create_dir_all(&tree).expect("the tree");
        git(&tree, &["init", "-q", "-b", "main", "."]);
        std::fs::write(tree.join("a.txt"), "one\n").expect("a file");
        git(&tree, &["add", "a.txt"]);
        git(&tree, &["commit", "-q", "-m", "base"]);
        git(&tree, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&tree, &["checkout", "-q", "-b", "work"]);
        std::fs::write(tree.join("a.txt"), "two\n").expect("a change");
        git(&tree, &["commit", "-qam", "the session's own"]);
        let head = git(&tree, &["rev-parse", "HEAD"]);
        let host = Arc::new(HostProcesses::with_tree(
            &tree,
            Box::new(NoScopes::new("the check is not this host's process")),
        ));
        Rig {
            root,
            seat: Seat {
                tree,
                host,
                writable: Vec::new(),
            },
            head,
        }
    }

    /// The settings file, naming a script with this body and two boxes.
    fn settings(&self, body: &str) -> PathBuf {
        let script = self.root.join("rcheck.sh");
        write_program(&script, &format!("#!/bin/sh\n{body}\n"));
        let file = self.root.join("leticode.toml");
        std::fs::write(
            &file,
            format!(
                "main_model = \"x/y\"\n[check]\nscript = \"{}\"\njobs = 8\nnice = 10\n\
                 [check.box.alpha]\nip = \"192.0.2.1\"\n\
                 [check.box.beta]\nip = \"192.0.2.2\"\nalias = \"beta-key\"\n",
                script.display()
            ),
        )
        .expect("the settings");
        file
    }

    fn check(&self, body: &str) -> Check {
        Check::new().with_file(self.settings(body))
    }

    fn settled(&self, answer: &Invocation) -> (JobState, String) {
        let id = JobId(handle_of(answer));
        let began = Instant::now();
        loop {
            let view = self.seat.host.job(&id).expect("a job of this session");
            if !view.state.is_running() {
                let note = self.seat.host.settlement_note(&id).unwrap_or_default();
                return (view.state, note);
            }
            assert!(began.elapsed() < CEILING, "the check never settled");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn handle_of(answer: &Invocation) -> String {
    match &answer.outcome {
        ToolOutcome::Backgrounded { handle, .. } => handle.clone(),
        other => panic!("not a job: {other:?}\n{}", answer.payload),
    }
}

/// `rcheck-iso.sh`'s own shape, for one green crate.
const GREEN: &str = "cat <<'OUT'
### box abc the session's own
### lock
ok
### fmt
check-fmt: all 1 file(s) this change touches are formatted
### clippy
      1 warning: unused dependency `letibot-llama`
### test
-- letibot-tools: passed 2100 failed 0 40 targets
-- letibot-tools: NEW failures: 0
### done (900G free)
OUT";

/// The script is handed a repository holding the session's HEAD and `origin/main`, the box's own
/// address and alias, the crates as one word, and the configured limits. The repository is not the
/// session's tree, and it is gone once the check settles.
#[test]
fn the_script_gets_the_sessions_head_and_the_boxs_address() {
    let rig = Rig::new("args");
    let seen = rig.root.join("seen");
    let tool = rig.check(&format!(
        "{{ echo \"repo=$1\"; echo \"ip=$2\"; echo \"alias=$3\"; echo \"crates=$4\"; \
         echo \"jobs=$RCHECK_JOBS nice=$RCHECK_NICE\"; \
         echo \"head=$(git -C \"$1\" rev-parse HEAD)\"; \
         echo \"main=$(git -C \"$1\" rev-parse origin/main)\"; }} > '{}'\n{GREEN}",
        seen.display()
    ));
    let answer = tool.answer(
        &json!({"crates": ["letibot-tools"], "box": "beta"}),
        &rig.seat,
    );
    let (state, note) = rig.settled(&answer);
    assert_eq!(state, JobState::Exited { code: 0 }, "{note}");
    let seen = std::fs::read_to_string(&seen).expect("the script ran");
    let said = |key: &str| {
        seen.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .unwrap_or_else(|| panic!("no {key} in {seen}"))
            .to_string()
    };
    assert_eq!(said("ip"), "192.0.2.2");
    assert_eq!(said("alias"), "beta-key");
    assert_eq!(said("crates"), "letibot-tools");
    assert_eq!(said("jobs"), "8 nice=10");
    assert_eq!(said("head"), rig.head);
    assert_eq!(
        said("main"),
        git(&rig.seat.tree, &["rev-parse", "origin/main"])
    );
    let repo = PathBuf::from(said("repo"));
    assert!(!repo.starts_with(&rig.seat.tree), "{}", repo.display());
    assert!(!repo.exists(), "{} was left behind", repo.display());
    // Nothing of the bundle stays in the session's tree either.
    assert_eq!(git(&rig.seat.tree, &["status", "--porcelain"]), "");
    assert!(note.contains("GREEN"), "{note}");
    assert!(
        note.contains("letibot-tools: 2100 passed, 0 failed"),
        "{note}"
    );
}

/// A hook the session wrote does not run in the daemon, though the script pushes.
#[test]
fn a_hook_in_the_sessions_tree_never_runs_beside_the_key() {
    let rig = Rig::new("hook");
    let ran = rig.root.join("hook-ran");
    let hooks = rig.seat.tree.join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("hooks");
    write_program(
        &hooks.join("pre-push"),
        &format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
    );
    let far = rig.root.join("far.git");
    git(&rig.root, &["init", "-q", "--bare", "far.git"]);
    let tool = rig.check(&format!(
        "git -C \"$1\" push -q '{}' HEAD:refs/heads/check || exit 9\n{GREEN}",
        far.display()
    ));
    let answer = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    let (state, note) = rig.settled(&answer);
    assert_eq!(state, JobState::Exited { code: 0 }, "{note}");
    assert_eq!(git(&far, &["rev-parse", "check"]), rig.head);
    assert!(!ran.exists(), "the session's hook ran in the daemon");
}

/// A VM's copy has local heads only, so `main` stands in for `origin/main`.
#[test]
fn a_tree_with_no_remote_refs_is_checked_against_main() {
    let rig = Rig::new("guest");
    git(
        &rig.seat.tree,
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    let tool = rig.check(&format!(
        "git -C \"$1\" rev-parse -q --verify origin/main >/dev/null || exit 9\n{GREEN}"
    ));
    let answer = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    let (state, note) = rig.settled(&answer);
    assert_eq!(state, JobState::Exited { code: 0 }, "{note}");
}

/// A red run names every NEW failure and the first panic with its message, keeps the known ones apart,
/// and exits 1 although the script exits 0.
#[test]
fn a_red_check_names_the_new_failures_and_the_first_panic() {
    let rig = Rig::new("red");
    let tool = rig.check(
        "cat <<'OUT'
### lock
ok
### fmt
check-fmt: this change touches no Rust files
### clippy
### test
-- letibot-tools: passed 2098 failed 3 40 targets
known:
exec::sandbox_holds
NEW:
builtins::check::tests::one
builtins::check::tests::two
panics:
thread 'builtins::check::tests::one' panicked at crates/tools/src/x.rs:7:5:
assertion failed: the_thing
-- letibot-tools: NEW failures: 2
### done (900G free)
OUT",
    );
    let answer = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    let (state, note) = rig.settled(&answer);
    assert_eq!(state, JobState::Exited { code: 1 }, "{note}");
    for want in [
        "RED",
        "letibot-tools: 2098 passed, 3 failed, 2 NEW",
        "builtins::check::tests::one",
        "builtins::check::tests::two",
        "crates/tools/src/x.rs:7:5",
        "assertion failed: the_thing",
    ] {
        assert!(note.contains(want), "no `{want}` in:\n{note}");
    }
    assert!(
        !note.contains("sandbox_holds"),
        "a known failure is not news:\n{note}"
    );
}

/// Every way a run can fall short of an answer is a failure: a crate nobody reported, a stop before
/// the last line, a clippy line, a stale lock, an unformatted file, no tests run.
#[test]
fn a_missing_answer_is_never_green() {
    let cases = [
        (
            "a crate with no count",
            GREEN.replace("letibot-tools", "letibot-other"),
        ),
        ("no last line", GREEN.replace("### done (900G free)\n", "")),
        (
            "a clippy line",
            GREEN.replace("### clippy\n", "### clippy\n      1 error: unused\n"),
        ),
        (
            "a stale lock",
            GREEN.replace("### lock\nok", "### lock\nSTALE Cargo.lock"),
        ),
        (
            "an unformatted file",
            GREEN.replace(
                "check-fmt: all 1 file(s) this change touches are formatted",
                "+    x",
            ),
        ),
        (
            "no tests ran",
            GREEN.replace(
                "-- letibot-tools: NEW failures: 0",
                "NO TESTS RAN for letibot-tools - last lines:\nerror: E0425\n\
                 -- letibot-tools: NEW failures: 1 (no tests ran)",
            ),
        ),
    ];
    for (n, (what, body)) in cases.iter().enumerate() {
        let rig = Rig::new(&format!("short-{n}"));
        let answer = rig
            .check(body)
            .answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
        let (state, note) = rig.settled(&answer);
        assert_eq!(state, JobState::Exited { code: 1 }, "{what}:\n{note}");
        assert!(note.contains("RED"), "{what}:\n{note}");
    }
}

/// The script's own failure keeps its exit code and its last words.
#[test]
fn a_script_that_fails_says_so_in_its_own_words() {
    let rig = Rig::new("fails");
    let tool = rig.check("echo 'ssh: connect to host 192.0.2.1: No route to host' >&2; exit 255");
    let answer = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    let (state, note) = rig.settled(&answer);
    assert_eq!(state, JobState::Exited { code: 255 }, "{note}");
    assert!(note.contains("No route to host"), "{note}");
}

/// A refused call starts nothing, and the refusal says what to change.
#[test]
fn a_call_that_cannot_be_right_starts_nothing() {
    let rig = Rig::new("refused");
    let ran = rig.root.join("ran");
    let tool = rig.check(&format!("touch '{}'", ran.display()));
    for (args, want) in [
        (json!({}), "crates"),
        (json!({"crates": []}), "crates"),
        (json!({"crates": ["a; id"]}), "package name"),
        (json!({"crates": ["--config=x"]}), "package name"),
        (json!({"crates": ["ok"], "box": "192.0.2.9"}), "alpha, beta"),
    ] {
        let answer = tool.answer(&args, &rig.seat);
        assert!(
            matches!(answer.outcome, ToolOutcome::Failed { .. }),
            "{args}: {:?}",
            answer.outcome
        );
        let said = format!("{:?} {}", answer.outcome, answer.payload);
        assert!(said.contains(want), "{args}: {said}");
    }
    assert!(!ran.exists(), "a refused call ran the script");
}

/// A script the session can write is the session's program, and the daemon does not run it.
#[test]
fn a_script_the_session_can_write_is_refused() {
    let mut rig = Rig::new("writable");
    let ran = rig.root.join("ran");
    let tool = rig.check(&format!("touch '{}'", ran.display()));
    rig.seat.writable = vec![rig.root.clone()];
    let answer = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    assert!(
        matches!(answer.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        answer.outcome
    );
    assert!(answer.payload.contains("can write"), "{}", answer.payload);
    assert!(!ran.exists());
}

/// With no `[check]` table nothing runs, and the answer names the table.
#[test]
fn an_unconfigured_box_says_which_table_is_missing() {
    let rig = Rig::new("unset");
    let file = rig.root.join("leticode.toml");
    std::fs::write(&file, "main_model = \"x/y\"\n").expect("the settings");
    let answer = Check::new()
        .with_file(file)
        .answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    assert!(
        matches!(answer.outcome, ToolOutcome::NotRun { .. }),
        "{:?}",
        answer.outcome
    );
    assert!(answer.payload.contains("[check]"), "{}", answer.payload);
}

/// Uncommitted work is not in the check, and the answer says so.
#[test]
fn uncommitted_changes_are_named_and_not_sent() {
    let rig = Rig::new("dirty");
    std::fs::write(rig.seat.tree.join("a.txt"), "three\n").expect("a change");
    let answer = rig
        .check(GREEN)
        .answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    assert!(answer.payload.contains("uncommitted"), "{}", answer.payload);
    rig.settled(&answer);
}

/// One check per session: the second is refused with the first one's handle, `job_kill` ends the first
/// with everything it started, and the seat is free again.
#[test]
fn a_second_check_waits_its_turn_and_a_kill_frees_the_seat() {
    let rig = Rig::new("one");
    let pid = rig.root.join("pid");
    let tool = rig.check(&format!(
        "echo started\nsleep 300 &\necho $! > '{}'\nwait",
        pid.display()
    ));
    let first = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    let handle = handle_of(&first);
    let began = Instant::now();
    while !std::fs::read_to_string(&pid).is_ok_and(|t| t.ends_with('\n')) {
        assert!(began.elapsed() < CEILING, "the script never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    assert!(
        matches!(second.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        second.outcome
    );
    assert!(second.payload.contains(&handle), "{}", second.payload);

    rig.seat
        .host
        .kill_job_as(&JobId(handle), "job_kill")
        .expect("a kill");
    let (state, _) = rig.settled(&first);
    assert!(matches!(state, JobState::Killed { .. }), "{state:?}");
    let grandchild = std::fs::read_to_string(&pid).expect("the pid");
    let began = Instant::now();
    while std::process::Command::new("kill")
        .args(["-0", grandchild.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        assert!(began.elapsed() < CEILING, "the script's child outlived it");
        std::thread::sleep(Duration::from_millis(20));
    }
    let third = tool.answer(&json!({"crates": ["letibot-tools"]}), &rig.seat);
    rig.seat
        .host
        .kill_job_as(&JobId(handle_of(&third)), "job_kill")
        .expect("a kill");
    rig.settled(&third);
}
