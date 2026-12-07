//! R437: a session opened on a plain worktree owns that worktree exactly as a package owns its
//! worktree, and an ordinary build or test line inside it is its own work.
//!
//! The report (`cc@dead`, dm #4128) said a `leticode_start` session on a worktree with no `package`
//! had `cmake`, `python3`, `mkdir`, `flock` and `git commit` refused *inside its own worktree*, and
//! guessed that the worktree was never registered as an owned root. That is not what the tree does:
//! [`crate::ownership::Owned`] is built in one place, from the session's own workspace, with no
//! package arm - so the first test below is the guard that it stays that way, not a fix.
//!
//! What the screen does refuse, and what the second half of this file fixes, is a command with one
//! word layer A has no entry for: `Unknown` is a whole-call verdict, so `cmake --build build &&
//! ctest` was unplaceable and went to the guard model, which had nothing in the trail to answer
//! with. The fix is to name the program (R436's idiom for `flock`), never to widen the screen.

use super::*;

/// `Ok(the row's word)` when the gate admitted, `Err(why)` when it put the call to somebody. With
/// no adjudicator attached an ask comes back a refusal whose outcome is `NotRun` - nobody decided -
/// which is the ask, and these assertions read it as one.
fn landed(command: &str, mode: crate::mode::Mode) -> Result<String, String> {
    let args = json!({ "command": command });
    let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode);
    match g.admit(&bash(&args)) {
        GateDecision::Admit => {
            assert_eq!(g.log[0].decision.by, "gate:owned", "{command}");
            Ok(g.log[0].ownership.clone().unwrap_or_default())
        }
        GateDecision::Refuse { tell, .. } => Err(tell
            .lines()
            .find(|l| l.starts_with("reading:"))
            .unwrap_or("asked")
            .to_string()),
    }
}

/// The five programs the report named, in the shapes a build session actually spells them, at both
/// model-decided points. A worktree opened without a `package` is not a narrower session: every one
/// of these lands in the tree it was opened in, and none of them asks.
#[test]
fn a_plain_worktree_owns_its_worktree_as_a_package_does() {
    for command in [
        "mkdir -p build",
        "mkdir -p /w/build/out",
        "cmake -B build",
        "cmake --build build -j8",
        "cmake -S . -B /w/build-cuda",
        "python3 -m pytest tools/server/tests -q",
        "python3 -m pytest -q 2>&1 | tee pytest.log",
        "flock -n /w/.lock -c 'git commit -am x'",
        "git commit -m x",
        "cd build-cuda && cmake --build . -j 8",
    ] {
        for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::AUTO_EDITS] {
            let at = landed(command, mode)
                .unwrap_or_else(|why| panic!("{command} at `{mode:?}`: {why}"));
            assert_eq!(at, "worktree", "{command}");
        }
    }
}

/// The half that keeps the last test honest: nothing in the worktree's ownership reaches past the
/// worktree. A write aimed at a sibling of the tree, at the operator's home or at a scratch
/// directory that is not this session's is still a widening.
#[test]
fn a_write_outside_the_worktree_still_asks() {
    for command in [
        "mkdir -p ../sibling",
        "cmake -B ../build-other",
        "mkdir -p /home/dead/out",
        "mkdir -p /build/tmp/scratch/x",
        "python3 -m pytest /home/dead/other/tests -q",
        "flock -n /home/dead/.lock -c 'git commit -m x'",
    ] {
        for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::AUTO_EDITS] {
            assert!(
                landed(command, mode).is_err(),
                "{command} at `{mode:?}` is not the session's own work: {:?}",
                landed(command, mode)
            );
        }
    }
}

/// R437's fix: the build-and-test drivers that were `Intent::Unknown`. One unnamed word made the
/// whole call unplaceable, so `cmake --build build && ctest` - nothing but the session's own tree -
/// became a guard-model question that the trail could not answer.
#[test]
fn the_build_and_test_cohort_is_the_sessions_own_work() {
    for command in [
        "ctest",
        "ctest --output-on-failure",
        "cmake --build build && ctest",
        "cpack -G TGZ",
        "meson setup build",
        "meson test -C build",
        "doctest",
        "nextest run",
        "gcov main.gcda",
        "lcov --capture --directory build --output-file coverage.info",
        "cppcheck src/",
        "clang-tidy src/main.cpp",
        "autoconf",
        "automake --add-missing",
        "autoreconf -i",
        "libtool --mode=compile gcc -c main.c",
        "mypy src/",
        "flake8 src/",
        "pylint src/",
    ] {
        let at = landed(command, crate::mode::Mode::AUTO)
            .unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(at, "worktree", "{command}");
    }
}

/// And naming them did not make them readers of anything they are handed. Each of these takes a
/// path, the path is still placed as a read, and a path on the host is not the session's.
#[test]
fn a_named_runner_aimed_outside_the_worktree_still_asks() {
    for command in [
        "mypy /home/dead/other/pkg",
        "pylint /home/dead/other/pkg",
        "flake8 /home/dead/other/pkg",
        "clang-tidy /home/dead/other/main.cpp",
        "cppcheck /home/dead/other/src",
        "gcov /home/dead/other/main.gcda",
        "ctest --test-dir /home/dead/other/build",
    ] {
        assert!(
            landed(command, crate::mode::Mode::AUTO).is_err(),
            "{command} reads the host: {:?}",
            landed(command, crate::mode::Mode::AUTO)
        );
    }
}

/// `conda` is `pip` in a scientific-python tree: a package change that reaches the network. It was
/// `Unknown`, which is neither of those and asked the guard model about a `conda list`.
#[test]
fn conda_is_a_package_change_and_not_an_unknown() {
    for command in ["conda list", "conda install numpy"] {
        let args = json!({ "command": command });
        let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
            .with_surroundings(pinned())
            .with_mode(crate::mode::Mode::AUTO);
        let d = g.admit(&bash(&args));
        // Not admitted as the session's own work - a package change reaches the network, which no
        // session owns - and not read as `unknown`, which is what made it a trail question.
        let GateDecision::Refuse { tell, .. } = d else {
            panic!("{command} admitted: {d:?}");
        };
        let reading = tell
            .lines()
            .find(|l| l.starts_with("reading:"))
            .unwrap_or("");
        assert!(
            reading.contains("package_change") && reading.contains("network"),
            "{command} read as `{reading}`"
        );
        assert!(
            !reading.contains("unknown"),
            "{command} is still `unknown` to layer A: {reading}"
        );
    }
}
