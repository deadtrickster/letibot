//! `letibot workflow` whole: the example guest compiled to wasm, run by the real binary with its
//! steps in processes of their own, and read back from the journal, the listing and the board.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use letibot_testenv::TempDir;
use letibot_tokencore::store::{Store, TodoStatus};

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/repo-facts")
}

/// The example's module, built once per test binary the way `crates/builtins` builds a guest.
fn module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("repo-facts");
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(example())
            .args(["build", "--offline", "--locked", "--release"])
            .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
            .arg(&target)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "the example did not build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        target.join("wasm32-unknown-unknown/release/repo_facts.wasm")
    })
}

struct Box_ {
    home: TempDir,
}

impl Box_ {
    fn new(tag: &str) -> Box_ {
        let b = Box_ {
            home: TempDir::new(tag),
        };
        std::fs::create_dir_all(b.store()).unwrap();
        std::fs::create_dir_all(b.repo()).unwrap();
        b
    }
    /// Not the data directory: a store that was moved is where the runs and their board go.
    fn store(&self) -> PathBuf {
        self.home.path().join("store")
    }
    fn repo(&self) -> PathBuf {
        self.home.path().join("repo")
    }
    fn command(&self, program: &str) -> Command {
        let mut c = letibot_testenv::command(program);
        c.current_dir(self.repo())
            .env("HOME", self.home.path())
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("XDG_CONFIG_HOME", self.home.path().join("config"))
            .env("LETIBOT_STORE", self.store())
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (k, v) in [("NAME", "t"), ("EMAIL", "t@example.invalid")] {
            c.env(format!("GIT_AUTHOR_{k}"), v)
                .env(format!("GIT_COMMITTER_{k}"), v);
        }
        c
    }
    fn git(&self, args: &[&str]) -> String {
        let out = self.command("git").args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    fn workflow(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_letibot-multi"))
            .arg("workflow")
            .args(args)
            .output()
            .expect("the multicall runs")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn the_example_workflow_runs_from_wasm_to_a_result_a_journal_and_a_board() {
    let b = Box_::new("wf-e2e");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    let store = Store::open_set(&b.store(), "000000000000").unwrap();
    let wasm = module().display().to_string();
    let manifest = example().join("workflow.toml").display().to_string();

    let out = b.workflow(&["run", "--manifest", &manifest, &wasm]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a JSON result");
    assert_eq!(
        facts,
        serde_json::json!({"head": b.git(&["rev-parse", "HEAD"]), "commits": 2, "clean": true})
    );

    let listed = b.workflow(&["ls", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("a listing");
    let run = &listed["runs"][0];
    assert_eq!(
        (&run["state"], &run["steps"], &run["steps_ended"]),
        (&"done".into(), &3.into(), &3.into()),
        "{listed}"
    );

    let boards = store.seat_boards().unwrap();
    let (_, rows) = boards
        .iter()
        .find(|(seat, _)| seat.ends_with("/workflows"))
        .expect("the workflows' board");
    assert_eq!(rows.len(), 4, "the run and its three steps: {rows:?}");
    assert!(rows.iter().all(|r| r.status == TodoStatus::Completed));
    let edges = |key: &str| {
        rows.iter()
            .find(|r| r.content.contains(&format!(" / {key}")))
            .map(|r| r.needs.len())
    };
    assert_eq!(
        (edges("head"), edges("commits"), edges("changes")),
        (Some(0), Some(1), Some(1))
    );

    // Taken up again, an ended run answers from its journal.
    let id = run["run"].as_str().unwrap();
    let again = b.workflow(&["resume", id]);
    assert_eq!(text(&again.stdout), text(&out.stdout));
}

#[test]
fn a_failing_step_fails_the_run_and_a_run_without_a_manifest_does_not_start() {
    let b = Box_::new("wf-e2e-red");
    let wasm = module().display().to_string();
    let bare = b.workflow(&["run", &wasm]);
    assert_eq!(bare.status.code(), Some(2), "{}", text(&bare.stderr));
    assert!(
        text(&bare.stderr).contains("workflow.toml"),
        "{}",
        text(&bare.stderr)
    );

    // No repository in the folder: git's own words reach the person.
    let manifest = example().join("workflow.toml").display().to_string();
    let red = b.workflow(&["run", "--manifest", &manifest, &wasm]);
    assert_eq!(red.status.code(), Some(1), "{}", text(&red.stderr));
    assert!(red.stdout.is_empty());
    assert!(
        text(&red.stderr).contains("`head` exited 128"),
        "{}",
        text(&red.stderr)
    );
}

/// A workflow named rather than pointed at: `install` puts the module and its manifest in the box's
/// library, and `run NAME` finds them with no path in sight.
#[test]
fn a_workflow_is_installed_once_and_then_runs_by_its_name() {
    let b = Box_::new("wf-e2e-name");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    // What a person with a toolchain leaves behind: the built module, and the manifest that names it.
    let src = b.home.path().join("built");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::copy(module(), src.join("repo-facts.wasm")).unwrap();
    std::fs::copy(example().join("workflow.toml"), src.join("workflow.toml")).unwrap();

    let in_ = b
        .store()
        .join("workflows/library/repo-facts/repo-facts.wasm");
    let out = b.workflow(&["install", &src.display().to_string()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(in_.is_file(), "{}", text(&out.stdout));
    assert!(
        b.store()
            .join("workflows/library/repo-facts/workflow.toml")
            .is_file(),
        "the grant travels with the module"
    );

    let by_name = b.workflow(&["run", "repo-facts"]);
    assert!(by_name.status.success(), "{}", text(&by_name.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&by_name.stdout).expect("a JSON result");
    assert_eq!(facts["commits"], serde_json::json!(1));

    // A name nothing holds is refused as a name, with the places it looked.
    let none = b.workflow(&["run", "no-such-workflow"]);
    assert_eq!(none.status.code(), Some(2), "{}", text(&none.stderr));
    assert!(
        text(&none.stderr).contains("no workflow `no-such-workflow`"),
        "{}",
        text(&none.stderr)
    );

    // A folder with a manifest and no built module says which is missing, rather than running.
    let unbuilt = b.home.path().join("workflows").join("unbuilt");
    std::fs::create_dir_all(&unbuilt).unwrap();
    std::fs::write(
        unbuilt.join("workflow.toml"),
        "name = \"unbuilt\"\n[grant]\nexec = []\n",
    )
    .unwrap();
    let missing = b
        .command(env!("CARGO_BIN_EXE_letibot-multi"))
        .arg("workflow")
        .args(["run", "unbuilt"])
        .env("LETIBOT_WORKFLOWS", unbuilt.parent().unwrap())
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing.stderr));
    assert!(
        text(&missing.stderr).contains("no built module"),
        "{}",
        text(&missing.stderr)
    );
}

/// The driver killed with a step running: the step finishes on its own, and `resume` reads its
/// result instead of running it again.
#[test]
fn a_killed_driver_loses_no_step_and_repeats_none() {
    let b = Box_::new("wf-e2e-kill");
    let bin = b.home.path().join("bin");
    let calls = b.home.path().join("calls");
    std::fs::create_dir_all(&bin).unwrap();
    // `git` that writes down each call and is slow at the one the driver is killed under.
    let fake = bin.join("git");
    let script = format!(
        "#!/bin/sh\necho \"$1\" >> '{}'\ncase $1 in\nrev-parse) echo abc ;;\n\
         rev-list) sleep 2; echo 7 ;;\nesac\n",
        calls.display()
    );
    // Written by a process of its own: a child another test forks would hold this one's write
    // descriptor, and the exec would answer `ETXTBSY`.
    let wrote = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(&script)
        .arg(&fake)
        .status()
        .unwrap();
    assert!(wrote.success());
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let workflow = |args: &[&str]| {
        let mut c = b.command(env!("CARGO_BIN_EXE_letibot-multi"));
        c.env("PATH", &path).arg("workflow").args(args);
        c
    };
    let called = |what: &str| {
        let all = std::fs::read_to_string(&calls).unwrap_or_default();
        all.lines().filter(|l| *l == what).count()
    };
    let wasm = module().display().to_string();
    let manifest = example().join("workflow.toml").display().to_string();

    let mut driver = workflow(&["run", "--manifest", &manifest, &wasm])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let asked = std::time::Instant::now();
    while called("rev-list") == 0 {
        assert!(asked.elapsed().as_secs() < 60, "the slow step never began");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    driver.kill().unwrap();
    driver.wait().unwrap();

    let listed = workflow(&["ls", "--json"]).output().unwrap();
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["runs"][0]["state"], "interrupted", "{listed}");
    let id = listed["runs"][0]["run"].as_str().unwrap();
    let out = workflow(&["resume", id]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        facts,
        serde_json::json!({"head": "abc", "commits": 7, "clean": true})
    );
    for step in ["rev-parse", "rev-list", "status"] {
        assert_eq!(called(step), 1, "`{step}` ran once");
    }
}

/// The workflow that ships is not the example, and nothing else builds it: this is where it is
/// checked that its source compiles for the module's target. Its `Cargo.lock` is not committed, so
/// the resolution happens offline against this box's cache.
#[test]
fn the_shipped_workflow_builds_for_the_modules_target() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/workflows/branch-triage");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("branch-triage");
    let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(&dir)
        .args([
            "build",
            "--offline",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("MAKEFLAGS")
        .env_remove("CARGO_MAKEFLAGS")
        .output()
        .expect("cargo runs");
    assert!(
        out.status.success(),
        "{} did not build: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        target
            .join("wasm32-unknown-unknown/release/branch_triage.wasm")
            .is_file(),
        "the module the name `branch-triage` finds"
    );
}
