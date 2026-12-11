//! `scripts/quick-tests.sh` maps the paths a gate run changed to the crates they are in, and runs
//! nextest over those crates and what depends on them. The mapping is the whole of the step's
//! judgement, so it is held here: a path in a crate selects that crate, a change that can reach
//! everything selects everything, and prose selects nothing.
//!
//! The command LINE is held here too, because what a step builds decides which tests can run at
//! all: R520 found thirteen `letibot-harnessd` reds that had sat on main unseen behind a build with
//! no `local` feature, where every vocabulary test skips and a skip counts as a pass.

use std::path::{Path, PathBuf};

/// The repository this test was built in.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// What the script would run for these changed paths - as it prints it, `--print`.
fn planned(tag: &str, paths: &[&str]) -> String {
    let dir =
        std::env::temp_dir().join(format!("letibot-quick-tests-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let changed = dir.join("changed.txt");
    let mut text = String::new();
    for p in paths {
        text.push_str(p);
        text.push('\n');
    }
    std::fs::write(&changed, text).unwrap();
    let out = std::process::Command::new("sh")
        .arg(root().join("scripts/quick-tests.sh"))
        .arg("--print")
        .current_dir(root())
        .env("LETIBOT_GATE_CHANGED", &changed)
        .output()
        .expect("sh runs");
    let _ = std::fs::remove_dir_all(&dir);
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        if out.status.success() {
            String::new()
        } else {
            format!(" (exit {:?})", out.status.code())
        }
    )
}

/// A change inside a crate is that crate, and everything that depends on it, through nextest's own
/// `rdeps` - not a hard-coded list of dependents, which would drift the first time a crate was
/// added.
#[test]
fn a_path_in_a_crate_selects_that_crate_and_its_dependents() {
    assert_eq!(
        planned("one", &["crates/tools/src/builtins/grep.rs"]),
        "rdeps(letibot-tools)"
    );
    // The package name comes from the crate's own manifest, not from the directory: these two are
    // not the same word.
    assert_eq!(
        planned("harnessd", &["crates/harnessd/src/mergequeue/serve.rs"]),
        "rdeps(letibot-harnessd)"
    );
    // Two crates are two, in the order they were first named, and one crate named twice is one.
    assert_eq!(
        planned(
            "two",
            &[
                "crates/harnessd/src/lib.rs",
                "crates/tools/src/lib.rs",
                "crates/harnessd/src/gate.rs",
            ]
        ),
        "rdeps(letibot-harnessd) + rdeps(letibot-tools)"
    );
    // The shell suites are a crate's tests: `scripts/` and the root `tests/` are carried by
    // `crates/tools/tests/shell_suites.rs`.
    assert_eq!(
        planned("scripts", &["scripts/letibot"]),
        "rdeps(letibot-tools)"
    );
    assert_eq!(
        planned("tests", &["tests/launcher.sh"]),
        "rdeps(letibot-tools)"
    );
    // The built-in guests are compiled by the harnessd build script, so they are harnessd's.
    assert_eq!(
        planned("guests", &["plugins/builtin/queue/src/lib.rs"]),
        "rdeps(letibot-harnessd)"
    );
}

/// A change that can reach every crate runs every crate's tests; a change that cannot reach any
/// crate runs none, and says so rather than pretending the gate passed something.
#[test]
fn a_manifest_runs_everything_and_prose_runs_nothing() {
    assert_eq!(planned("lock", &["Cargo.lock"]), "all()");
    assert_eq!(
        planned("nextest", &[".config/nextest.toml"]),
        "all()",
        "the profile is the tests' own shape"
    );
    assert_eq!(
        planned("both", &["crates/tools/src/lib.rs", "Cargo.toml"]),
        "all()",
        "a manifest change is everything, whatever else changed with it"
    );
    assert_eq!(
        planned("prose", &["docs/gate.md", "AGENTS.md"]),
        "quick-tests: nothing in this change is Rust (docs, workflows, prose); nothing to run"
    );
}

/// A run whose changed-path list is missing or empty is refused: *nothing changed* is a fact, and
/// a step that cannot read the list has no fact at all.
#[test]
fn a_run_with_no_list_is_refused() {
    let dir = std::env::temp_dir().join(format!("letibot-quick-nolist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let empty = dir.join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    for (what, path) in [("missing", dir.join("nothing-here.txt")), ("empty", empty)] {
        let out = std::process::Command::new("sh")
            .arg(root().join("scripts/quick-tests.sh"))
            .arg("--print")
            .current_dir(root())
            .env("LETIBOT_GATE_CHANGED", &path)
            .output()
            .expect("sh runs");
        assert!(
            !out.status.success(),
            "a {what} list is not a pass: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(
            out.status.code(),
            Some(2),
            "the refusal is its own exit, not a step's: {what}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The command line the step would run, as `--print-command` prints it: one word per line, the
/// environment assignments first. `env` decides the two facts the step reads - where the box's
/// vocabulary is, and whether the run already demands its apparatus - so a case answers for itself
/// and not for the box it happens to run on.
fn printed_command(
    tag: &str,
    paths: &[&str],
    env: &[(&str, Option<&str>)],
) -> (Vec<String>, String) {
    let dir = std::env::temp_dir().join(format!("letibot-quick-cmd-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let changed = dir.join("changed.txt");
    let mut text = String::new();
    for p in paths {
        text.push_str(p);
        text.push('\n');
    }
    std::fs::write(&changed, text).unwrap();
    let mut cmd = std::process::Command::new("sh");
    cmd.arg(root().join("scripts/quick-tests.sh"))
        .arg("--print-command")
        .current_dir(root())
        .env("LETIBOT_GATE_CHANGED", &changed)
        .env_remove("LETIBOT_REQUIRE_APPARATUS")
        .env_remove("LETIBOT_VOCAB_GGUF");
    for (name, value) in env {
        match value {
            Some(v) => cmd.env(name, v),
            None => cmd.env_remove(name),
        };
    }
    let out = cmd.output().expect("sh runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "--print-command runs nothing and must exit 0: {:?}",
        out
    );
    let words = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    (words, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// `--features local` is the whole point of the step's command line: without it every vocabulary
/// test answers `None` and returns, and a skip counts as a pass - which is how thirteen reds sat on
/// main unseen. The gate profile is the other half: it is what kills a test that hangs.
#[test]
fn the_command_carries_the_feature_set_and_the_profile_that_bounds_it() {
    let gguf = std::env::temp_dir().join(format!("letibot-quick-gguf-{}", std::process::id()));
    std::fs::write(&gguf, "").unwrap();
    let (words, said) = printed_command(
        "features",
        &["crates/harnessd/src/lib.rs"],
        &[("LETIBOT_VOCAB_GGUF", gguf.to_str())],
    );
    let _ = std::fs::remove_file(&gguf);

    let pair = |a: &str, b: &str| words.windows(2).any(|w| w == [a, b]);
    assert!(
        pair("--features", "local"),
        "the step must build the feature set its vocabulary tests are gated on; it ran {words:?}"
    );
    assert!(
        pair("--profile", "gate"),
        "the profile is what bounds a test, and `default` is not the gate's: {words:?}"
    );
    assert!(
        words.iter().any(|w| w == "rdeps(letibot-harnessd)"),
        "the aim is unchanged: {words:?}"
    );
    assert!(
        words.iter().any(|w| w == "LETIBOT_REQUIRE_APPARATUS=1"),
        "on a box with the vocabulary, a skip must be a failure: {words:?}"
    );
    assert!(
        !said.contains("NO APPARATUS SWITCH"),
        "the switch was taken, so nothing is missing to report: {said}"
    );
}

/// The `gate` profile's own bound, read from the file nextest reads: a test still going after ten
/// 60-second periods is killed. R516's outage-ladder hang ran for nearly two hours, and a step with
/// no bound of its own is a gate that can wedge - which is what the full gate did for three weeks.
#[test]
fn the_gate_profile_kills_a_test_that_hangs() {
    let table = std::fs::read_to_string(root().join(".config/nextest.toml")).unwrap();
    let gate = table
        .split("\n[profile.")
        .find(|section| section.starts_with("gate]"))
        .expect("the gate profile exists: the step names it");
    // The profile's own table, up to its first override: `slow-timeout` is declared there.
    let gate = gate.split("\n[").next().unwrap_or(gate);
    assert!(
        gate.contains("terminate-after"),
        "the gate profile must kill a test that outlives its periods, or a hang wedges the gate"
    );
    assert!(
        gate.contains("slow-timeout"),
        "a terminate-after is only read through a slow-timeout: {gate}"
    );
}

/// A box without the vocabulary cannot demand it - that would redden every branch for a fact no
/// branch controls - so the step says which apparatus is missing, in its own output, instead of
/// passing quietly.
#[test]
fn a_box_without_the_vocabulary_says_what_is_missing_and_demands_nothing() {
    let empty_home =
        std::env::temp_dir().join(format!("letibot-quick-home-{}", std::process::id()));
    std::fs::create_dir_all(&empty_home).unwrap();
    let (words, said) = printed_command(
        "noapparatus",
        &["crates/harnessd/src/lib.rs"],
        &[("HOME", empty_home.to_str()), ("LETIBOT_VOCAB_GGUF", None)],
    );
    let _ = std::fs::remove_dir_all(&empty_home);
    assert!(
        !words
            .iter()
            .any(|w| w.starts_with("LETIBOT_REQUIRE_APPARATUS=")),
        "nothing was demanded, so nothing may be exported: {words:?}"
    );
    assert!(
        said.contains("NO APPARATUS SWITCH"),
        "a silent skip is the defect; the run must say so: {said}"
    );
    assert!(
        said.contains("qwen3.8-flash-next"),
        "and name the file it could not find: {said}"
    );
}

/// A caller that already demands the apparatus keeps it, with or without the box's vocabulary: the
/// full gate's own spelling, which is the meaning R520's row had no way to reach.
#[test]
fn a_run_that_already_demands_the_apparatus_is_left_alone() {
    let empty_home =
        std::env::temp_dir().join(format!("letibot-quick-home2-{}", std::process::id()));
    std::fs::create_dir_all(&empty_home).unwrap();
    let (words, said) = printed_command(
        "demanded",
        &["crates/harnessd/src/lib.rs"],
        &[
            ("HOME", empty_home.to_str()),
            ("LETIBOT_VOCAB_GGUF", None),
            ("LETIBOT_REQUIRE_APPARATUS", Some("1")),
        ],
    );
    let _ = std::fs::remove_dir_all(&empty_home);
    assert!(
        words.iter().any(|w| w == "LETIBOT_REQUIRE_APPARATUS=1"),
        "the run's own demand must ride through: {words:?}"
    );
    assert!(
        !said.contains("NO APPARATUS SWITCH"),
        "the run demanded it, so that is not a warning to print: {said}"
    );
}

/// A flag the step does not take is refused by name: `--prnt` typo'd would otherwise run the whole
/// aimed set for real, which is the one thing a preview must never do.
#[test]
fn a_flag_the_step_does_not_take_is_refused() {
    let dir = std::env::temp_dir().join(format!("letibot-quick-flag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let changed = dir.join("changed.txt");
    std::fs::write(&changed, "crates/harnessd/src/lib.rs\n").unwrap();
    let out = std::process::Command::new("sh")
        .arg(root().join("scripts/quick-tests.sh"))
        .arg("--prnt")
        .current_dir(root())
        .env("LETIBOT_GATE_CHANGED", &changed)
        .output()
        .expect("sh runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        out.status.code(),
        Some(2),
        "an unknown flag is refused before anything runs: {:?}",
        out
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--prnt"),
        "the refusal names the word it refused"
    );
    assert!(
        out.stdout.is_empty(),
        "nothing was printed as if it were the plan: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}
