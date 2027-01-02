//! `scripts/gate-at.sh`, the lead's gate for a stack, run on a scratch repository whose
//! `## Merge gate` is a handful of stand-in steps and whose `cargo` is a script on `PATH`. The
//! verdict is the steps' exit status and the scratch's leak check, never a count of `ok` lines.

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-at-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_exe(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    letibot_tools::testing::write_exec(path, body.as_bytes());
}

fn git(dir: &Path, args: &[&str]) {
    // The box's own config is held out of the fixture's git: a global `commit.gpgsign` needs a
    // key no seat has, and these fixtures commit.
    let st = letibot_tools::testing::git(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

struct Run {
    code: Option<i32>,
    out: String,
    dir: PathBuf,
}

/// A repository whose AGENTS.md declares `steps`, with `cargo` on `PATH` running `cargo_body`, and
/// `gate-at.sh` run on it against `the-base`.
fn gate(tag: &str, steps: &[&str], cargo_body: &str) -> Run {
    gate_with_path(tag, steps, cargo_body, None)
}

/// The same, with the test's own `PATH` replaced outright: the one case that needs it is a box
/// where `cargo-nextest` cannot be found, which the real `PATH` always fails to be.
fn gate_with_path(tag: &str, steps: &[&str], cargo_body: &str, path: Option<&str>) -> Run {
    gate_with(tag, steps, cargo_body, path, &[], None, None)
}

/// The same, with the three things a changed-test case needs: extra environment for the gate,
/// a commit of its own on top of `the-base` (path, contents) so there is a diff to read, and a stub
/// `letibot-test-changes` to point the check at. The stub is written INSIDE the scratch the gate runs
/// on, which `scratch` would otherwise have just wiped.
fn gate_with(
    tag: &str,
    steps: &[&str],
    cargo_body: &str,
    path: Option<&str>,
    env: &[(&str, &str)],
    head: Option<(&str, &str)>,
    detector: Option<&str>,
) -> Run {
    let dir = scratch(tag);
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("scripts")).unwrap();
    // The scripts gate-at.sh calls by name: the env builder, the step reader, the changed-test
    // front that judges the landing after the steps, and the room resolver that front calls.
    for s in [
        "gate-env.sh",
        "gate-steps.sh",
        "check-test-changes.sh",
        "room-approval.py",
    ] {
        let from = root().join("scripts").join(s);
        if from.is_file() {
            std::fs::copy(&from, repo.join("scripts").join(s)).unwrap();
        }
    }
    write_exe(
        &repo.join("scripts/check-fmt.sh"),
        &format!(
            "#!/bin/sh\necho \"$@\" > {}\n",
            dir.join("fmt-args").display()
        ),
    );
    std::fs::write(
        repo.join("AGENTS.md"),
        format!("## Merge gate\n\n```sh\n{}\n```\n", steps.join("\n")),
    )
    .unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["branch", "the-base"]);
    if let Some((rel, body)) = head {
        let p = repo.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "the branch's own work"]);
    }
    let bin = dir.join("bin");
    write_exe(&bin.join("cargo"), &format!("#!/bin/sh\n{cargo_body}\n"));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let path = match path {
        Some(own) => format!("{}:{own}", bin.display()),
        None => format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    };
    let mut cmd = Command::new("sh");
    cmd.arg(root().join("scripts/gate-at.sh"))
        .arg(&repo)
        .arg(dir.join("target"))
        .arg("the-base")
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("TMPDIR", &dir)
        .env("LETIBOT_GATE_LOCK", dir.join("gate.lock"))
        .env("LETIBOT_GATE_LOGS", dir.join("logs"));
    if let Some(body) = detector {
        let stub = dir.join("detector");
        write_exe(&stub, body);
        cmd.env("LETIBOT_TEST_CHANGES_BIN", &stub);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    Run {
        code: out.status.code(),
        out: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        dir,
    }
}

const SUITES_THEN_KILLED: &str = "i=0\nwhile [ $i -lt 150 ]; do echo 'test result: ok. 1 passed; 0 failed'; i=$((i+1)); done\nkill -KILL $$";

/// A nextest step on a box without cargo-nextest is refused by name, with the command that
/// installs it - not left for `cargo` to answer `no such command`, which reads as the branch's
/// fault. The step is never run.
#[test]
fn a_nextest_step_without_nextest_is_refused_by_name() {
    let r = gate_with_path(
        "no-nextest",
        &[
            "sh scripts/check-fmt.sh main",
            "cargo nextest run --workspace --profile gate",
        ],
        "echo ran >> \"$TMPDIR/ran\"",
        Some("/usr/bin:/bin"),
    );
    assert!(!r.out.contains("GREEN"), "{}", r.out);
    assert_eq!(r.code, Some(2), "{}", r.out);
    assert!(
        r.out.contains("cargo install cargo-nextest --locked"),
        "the refusal names what installs it: {}",
        r.out
    );
    // The refusal is before the steps: nothing ran, not even the format check.
    let ran = std::fs::read_to_string(r.dir.join("ran")).unwrap_or_default();
    assert!(ran.is_empty(), "a step ran anyway: {ran:?}");
}

/// 150 suites said ok, then the run was killed: the exit status is the verdict.
#[test]
fn a_killed_run_after_140_suites_is_not_green() {
    let r = gate(
        "killed",
        &[
            "sh scripts/check-fmt.sh main",
            "cargo test --workspace --no-fail-fast",
        ],
        SUITES_THEN_KILLED,
    );
    assert!(!r.out.contains("GREEN"), "{}", r.out);
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(
        r.out.contains("exited 137"),
        "the step and its status are named: {}",
        r.out
    );
}

/// A store under the gate's scratch is a test that wrote where the operator's store lives.
#[test]
fn a_store_left_under_the_scratch_is_red() {
    let r = gate(
        "leak",
        &[
            "sh scripts/check-fmt.sh main",
            "cargo test --workspace --no-fail-fast",
        ],
        "mkdir -p \"$XDG_DATA_HOME/letibot\" && : > \"$XDG_DATA_HOME/letibot/sessions.db\"\n\
         i=0\nwhile [ $i -lt 150 ]; do echo 'test result: ok. 1 passed; 0 failed'; i=$((i+1)); done",
    );
    assert!(!r.out.contains("GREEN"), "{}", r.out);
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(r.out.contains("LEAKED: "), "{}", r.out);
}

/// Every declared step runs, in order, but the install, and `check-fmt.sh` is handed the base.
#[test]
fn the_declared_steps_run_but_the_install() {
    let r = gate(
        "steps",
        &[
            "sh scripts/check-fmt.sh main",
            "echo one >> \"$TMPDIR/ran\"",
            "cargo test --workspace",
            "echo install >> \"$TMPDIR/ran\" # install-gate-build",
        ],
        "echo cargo >> \"$TMPDIR/ran\"",
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    let fmt = std::fs::read_to_string(r.dir.join("fmt-args")).unwrap();
    assert_eq!(fmt.trim(), "the-base", "check-fmt compares against BASE");
    let ran = std::fs::read_to_string(r.dir.join("ran")).unwrap_or_default();
    assert_eq!(ran, "one\ncargo\n", "{}", r.out);
}

/// A stub detector that flags one test, in the shape the real one prints: the gate reads its exit
/// status, so this is the whole contract between them.
const FLAGGING_DETECTOR: &str = concat!(
    "#!/bin/sh\n",
    "echo 'deleted  src/lib.rs#keeps_the_last_record'\n",
    "echo 'flagged 1 unreadable 0'\n",
    "exit 3\n",
);

/// The head commit every changed-test case needs: one `.rs` file, so the check reaches the detector.
const A_RS_FILE: (&str, &str) = ("src/lib.rs", "#[test]\nfn keeps_the_last_record() {}\n");

/// A landing the detector says deletes a test is NOT green, whatever the steps said: the exit status
/// is the gate's, the flag is printed, and the record says what the operator's word would be.
#[test]
fn a_landing_that_deletes_a_test_is_not_green() {
    let r = gate_with(
        "tc-flagged",
        &["sh scripts/check-fmt.sh main", "cargo test --workspace"],
        "echo 'test result: ok. 1 passed; 0 failed'",
        None,
        &[],
        Some(A_RS_FILE),
        Some(FLAGGING_DETECTOR),
    );
    // Not the bare word: the refusal prints "GATE NOT GREEN", which contains it. The verdict is the
    // line the script prints by itself.
    assert!(
        !r.out.lines().any(|l| l.trim() == "GREEN"),
        "a verdict line was printed: {}",
        r.out
    );
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(
        r.out.contains("keeps_the_last_record"),
        "the flag is printed, not swallowed: {}",
        r.out
    );
    assert!(
        r.out.contains("GATE NOT GREEN"),
        "the verdict is said in words: {}",
        r.out
    );
    assert!(
        r.out.contains("LETIBOT_TEST_CHANGES_OK"),
        "the record names the word that carries it: {}",
        r.out
    );
}

/// A word the author writes for their own change carries nothing: the citation of a room message
/// is the approval, and without it the flagged landing stays red with the reason said.
#[test]
fn a_word_of_the_authors_own_carries_no_flagged_test() {
    let r = gate_with(
        "tc-uncited",
        &["sh scripts/check-fmt.sh main", "cargo test --workspace"],
        "echo 'test result: ok. 1 passed; 0 failed'",
        None,
        &[(
            "LETIBOT_TEST_CHANGES_OK",
            "the operator's word: the behaviour is gone by design",
        )],
        Some(A_RS_FILE),
        Some(FLAGGING_DETECTOR),
    );
    assert_eq!(r.code, Some(3), "{}", r.out);
    assert!(
        !r.out.lines().any(|l| l.trim() == "GREEN"),
        "a verdict line was printed: {}",
        r.out
    );
    assert!(
        r.out.contains("test changes: UNAPPROVED ("),
        "the refusal says the approval did not hold: {}",
        r.out
    );
    assert!(
        r.out.contains("no room message cited"),
        "and why: nothing was cited: {}",
        r.out
    );
}

/// A cited room message carries a flagged test past the hand gate, and the record says who wrote
/// it: a green gate that quietly passed a deleted test is the thing this rule exists to stop. The
/// pair here is the shape a resolver that read the room log passes to a box that cannot.
#[test]
fn the_operators_word_carries_a_flagged_test_and_says_so() {
    let r = gate_with(
        "tc-approved",
        &["sh scripts/check-fmt.sh main", "cargo test --workspace"],
        "echo 'test result: ok. 1 passed; 0 failed'",
        None,
        &[
            (
                "LETIBOT_TEST_CHANGES_OK",
                "approved #4211: agreed in the ask",
            ),
            ("LETIBOT_TEST_CHANGES_ROOM_SEQ", "4211"),
            ("LETIBOT_TEST_CHANGES_ROOM_AUTHOR", "operator"),
            (
                "LETIBOT_TEST_CHANGES_ROOM_BRANCH",
                "pk/7/the-flagged-landing",
            ),
            (
                "LETIBOT_TEST_CHANGES_ROOM_TEXT",
                "approved: the-flagged-landing - the behaviour is gone by design",
            ),
            ("LETIBOT_TEST_CHANGES_RESOLVED_BY", "rcheck-iso@lab2x1"),
        ],
        Some(A_RS_FILE),
        Some(FLAGGING_DETECTOR),
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    assert!(
        r.out.contains("test changes: APPROVED #4211 by operator"),
        "the approval and its author are on the record: {}",
        r.out
    );
    assert!(
        r.out.contains("agreed in the ask"),
        "with the reason: {}",
        r.out
    );
    assert!(
        r.out.contains("rcheck-iso@lab2x1"),
        "and where the citation was read: {}",
        r.out
    );
}

/// A change with nothing test-shaped in it never reaches the detector: the gate stays green on a box
/// that has no binary built, which is the common case for a docs-only branch. The stub below flags
/// everything it is asked about, so a gate that called it would go red.
#[test]
fn a_change_with_nothing_test_shaped_never_reaches_the_detector() {
    let r = gate_with(
        "tc-noshape",
        &["sh scripts/check-fmt.sh main", "cargo test --workspace"],
        "echo 'test result: ok. 1 passed; 0 failed'",
        None,
        &[],
        Some(("docs/gate.md", "the hand gate now reads changed tests\n")),
        Some(FLAGGING_DETECTOR),
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    assert!(
        r.out.contains("nothing test-shaped"),
        "it says why it asked nothing: {}",
        r.out
    );
}

/// A gate whose caller named no jobs defaults the build to 8: cargo's own default is the core
/// count (32 on lab2x1), and a full-width gate took the box to load 400.
#[test]
fn the_gate_defaults_cargo_build_jobs_to_8() {
    let r = gate(
        "jobs-default",
        &[
            "sh scripts/check-fmt.sh main",
            "printf '%s' \"$CARGO_BUILD_JOBS\" > \"$TMPDIR/jobs\"",
        ],
        "echo 'test result: ok. 1 passed; 0 failed'",
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    let jobs = std::fs::read_to_string(r.dir.join("jobs")).expect("the step wrote its jobs");
    assert_eq!(
        jobs, "8",
        "a gate with no jobs named defaults to 8: {:?}",
        jobs
    );
}

/// A caller's explicit `CARGO_BUILD_JOBS` wins over the default.
#[test]
fn the_gates_caller_value_for_cargo_build_jobs_wins() {
    let r = gate_with(
        "jobs-set",
        &[
            "sh scripts/check-fmt.sh main",
            "printf '%s' \"$CARGO_BUILD_JOBS\" > \"$TMPDIR/jobs\"",
        ],
        "echo 'test result: ok. 1 passed; 0 failed'",
        None,
        &[("CARGO_BUILD_JOBS", "3")],
        None,
        None,
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    let jobs = std::fs::read_to_string(r.dir.join("jobs")).expect("the step wrote its jobs");
    assert_eq!(jobs, "3", "the caller's value is kept: {:?}", jobs);
}

/// A gate whose caller named no test threads defaults nextest and libtest to 8, and the step runs
/// at nice 19.
#[test]
fn the_gate_defaults_test_threads_to_8_and_runs_at_nice_19() {
    let r = gate(
        "threads-default",
        &[
            "sh scripts/check-fmt.sh main",
            "printf 'nextest=%s rust=%s nice=%s' \"$NEXTEST_TEST_THREADS\" \
             \"$RUST_TEST_THREADS\" \"$(ps -o ni= -p $$ | tr -d ' ')\" > \"$TMPDIR/limits\"",
        ],
        "echo 'test result: ok. 1 passed; 0 failed'",
    );
    assert_eq!(r.code, Some(0), "{}", r.out);
    assert!(r.out.contains("GREEN"), "{}", r.out);
    let limits = std::fs::read_to_string(r.dir.join("limits")).expect("the step wrote its limits");
    assert_eq!(limits, "nextest=8 rust=8 nice=19", "{limits:?}");
}
