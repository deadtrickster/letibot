//! In automode, the package's own read-only and test commands are the session's work.
//!
//! The operator's complaint was a card for every ordinary call a package session makes: a loop that
//! runs the test binary once per name in a file it wrote itself, the repository's own `sh
//! scripts/<x>.sh`, `comm` on two temp files, `df` and `nproc` to see whether the disk is full. All
//! of it lands inside what the session owns, and none of it was the widening a card is for.
//!
//! What still asks here is the other half of the same shapes: the loop that writes to
//! `/home/dead/out.log`, the loop whose list comes from the operator's home, a delete whose target is
//! a line of a file, and a read of the host. Those are not made cheaper by anything in this file.

use super::*;

/// `Ok(the row's word)` when the gate admitted, `Err` when it put the call to somebody. With no
/// adjudicator and no head attached an ask comes back a refusal whose outcome is `NotRun` - nobody
/// decided - which is the ask, and the assertion below reads it as one.
fn automode(command: &str) -> Result<String, String> {
    at(command, crate::mode::Mode::AUTO)
}

/// The same call at another coordinate, for the tests whose subject is that nothing else changed.
fn at(command: &str, mode: crate::mode::Mode) -> Result<String, String> {
    let args = json!({ "command": command });
    let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_surroundings(pinned())
        .with_mode(mode);
    match g.admit(&bash(&args)) {
        GateDecision::Admit => Ok(g.log[0].ownership.clone().unwrap_or_default()),
        GateDecision::Refuse { outcome, tell } => Err(format!("{outcome:?} {tell}")),
    }
}

/// Item 1: the read-only filters, and the box facts. `comm` was the one this table had never heard
/// of, so its card said "a program in it is not classified"; `df`/`nproc`/`uptime` ask nothing of any
/// file the session does not own, because their operands name filesystems, not contents.
#[test]
fn the_packages_own_read_only_commands_are_the_sessions() {
    for command in [
        "comm -12 /tmp/a.txt /tmp/b.txt",
        "join /tmp/a.txt /tmp/b.txt",
        "sort /tmp/a.txt | wc -l",
        "paste /tmp/a.txt /tmp/b.txt",
        "numfmt --to=iec 1500",
        "tsort /tmp/deps.txt",
        // A database the invocation cannot write is a read of the file it names, and nothing else.
        "sqlite3 -readonly /tmp/a.db \"select 1\"",
        "df -h /build /data; nproc; uptime",
        "free -m; uname -a; whoami",
        "cargo test -p letibot-tools --lib",
        "for c in tools harnessd; do sed -n '1,20p' crates/$c/Cargo.toml; done",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
}

/// Item 3: the package's own scripts, run from the session's own worktree - with and without the
/// names of the files this change touched, which is how the operator's session spelled it.
#[test]
fn the_packages_own_scripts_are_the_sessions() {
    for command in [
        "sh scripts/check-test-attrs.sh",
        "sh scripts/check-fmt.sh origin/main",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
    // The same call with the file list from its own `git diff`: still the session's work, and the row
    // says the unresolved part was judged rather than waved through.
    let command = "sh scripts/check-test-attrs.sh $(git diff --name-only origin/main)";
    assert_eq!(
        automode(command).unwrap_or_else(|why| panic!("{command}: {why}")),
        "in_scope_unresolved"
    );
}

/// Item 2: an unresolved part that is only a loop variable, or the output of a command in the same
/// line, does not widen the call. The loop reads its names out of a file in `/tmp` that the session
/// wrote, and the stages say what runs: `cargo test` with a name as its filter, `cat` of a path,
/// `echo` of the captured output.
#[test]
fn a_loop_of_the_commands_own_variables_is_the_sessions() {
    for command in [
        "while read -r t; do out=$(cargo test -p x -- \"$t\"); echo \"$out\"; done < /tmp/tests.txt",
        "while read -r t; do cargo test -p x -- \"$t\"; done < /tmp/tests.txt",
        "while read -r t; do cat \"$t\"; done < /tmp/a.txt",
        "while read -r t; do wc -l \"$t\"; done < /tmp/a.txt",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "in_scope_unresolved", "{command}");
    }
}

/// Item 5, and the half that keeps the last three tests honest: the same shapes ask when the
/// unresolved part decides where bytes go, when the file it touches is not the session's, or when an
/// unknown word could aim a delete.
#[test]
fn the_same_shapes_outside_the_scope_still_ask() {
    for command in [
        // The destination is the unknown word, so the write could land anywhere.
        "while read -r t; do echo hi > \"$t\"; done < /tmp/a.txt",
        "while read -r t; do cp /tmp/a \"$t\"; done < /tmp/a.txt",
        // The same loop, writing the operator's home.
        "while read -r t; do cargo test -p x -- \"$t\" > /home/dead/out.log; done < /tmp/a.txt",
        // The same loop, reading its list out of the operator's home.
        "while read -r t; do cat \"$t\"; done < /home/dead/list.txt",
        // A delete whose target is a line of a file could name anything, `/` included.
        "while read -r t; do rm -rf \"$t\"; done < /tmp/a.txt",
        // A value from outside the command: not a loop variable, and nothing binds it here.
        "cat $FILE",
        "cp \"$SRC\" /tmp/out.txt",
        // A script nobody can name, run by a shell.
        "sh \"$SRC\" foo",
        "python \"$SCRIPT\"",
        // `git` writes exactly where its operands point.
        "while read -r t; do git rm \"$t\"; done < /tmp/a.txt",
        // `sqlite3` without the read-only flag can write the database named on its own line, and a
        // read-only one whose dot-command opens a file writes that file whatever the mode says.
        "sqlite3 /tmp/a.db \"update t set x=1\"",
        "sqlite3 -readonly /tmp/a.db \".output /tmp/x\" \".dump\"",
        // A read of a database that is not the session's, even with the flag.
        "sqlite3 -readonly /home/dead/other/x.db \"select 1\"",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is not the session's own work: {:#?}",
            automode(command)
        );
    }
}

/// A read of the host is still not the session's own work, whatever the file is about: this is the
/// screen that once admitted `cat /etc/hostname`, `nmcli` and `ip` because a read "changes nothing".
#[test]
fn a_read_of_the_host_or_an_unknown_program_still_asks() {
    for command in [
        "cat /etc/hostname",
        "cat /home/dead/.bashrc",
        "nmcli -t dev status",
        "sh /home/dead/other/x.sh",
        "python -m pytest /home/dead/other/tests -q",
        "while read -r t; do cat /home/dead/.bashrc; done < /tmp/a.txt",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is a read of the host"
        );
    }
    // And a secret is refused outright, not merely asked.
    assert!(automode("cat ~/.ssh/id_ed25519").is_err());
}

/// The key store spelled relative is placed in the worktree by layer A, so its own substitution
/// must not carry it in as the session's work.
#[test]
fn the_key_store_is_never_the_sessions() {
    for command in [
        "cat .config/letibot/keys/anthropic.key $(date)",
        "while read -r t; do cat .config/letibot/keys/$t; done < /tmp/a.txt",
    ] {
        assert!(automode(command).is_err(), "{command} reads the key store");
    }
}

/// Item 4: running the project's own tests in its own scope, in a venv or out of one, is the
/// session's work. The same command aimed at another tree is not.
#[test]
fn the_projects_own_tests_are_the_sessions() {
    for command in [
        "python3 -m pytest tests/ -q",
        "/build/tmp/cachetier/venv/bin/python -m pytest tests/test_tier.py -q",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
    assert!(automode("python -m pytest /home/dead/other/tests -q").is_err());
}

/// Every other coordinate is untouched: the automode ownership screen (rung 4b, the only place this
/// file's rules are reached) needs the mode's decider to be the model, so at `writes-allowed` and at
/// `always-ask` none of these is admitted as the session's own work. `df -h /build /data` does admit
/// at `writes-allowed`, and did before this change - a line that only inspects is read, and a mode
/// that seats a read admits it. That is the point of asserting on the ground, not on the outcome.
#[test]
fn another_mode_is_unchanged() {
    for command in [
        "comm -12 /tmp/a.txt /tmp/b.txt",
        "while read -r t; do cargo test -p x -- \"$t\"; done < /tmp/tests.txt",
        "sh scripts/check-test-attrs.sh $(git diff --name-only origin/main)",
        "df -h /build /data; nproc; uptime",
    ] {
        for mode in [
            crate::mode::Mode::WRITES_ALLOWED,
            crate::mode::Mode::ALWAYS_ASK,
        ] {
            // Admitted, but not as something the session owns: the mode itself is what answered.
            if let Ok(landed) = at(command, mode) {
                assert!(
                    landed.is_empty(),
                    "{command} at {mode:?} admitted as `{landed}`, which is the automode screen"
                );
            }
        }
    }
    // Automode, the same calls, all admitted by the screen. The pair of assertions is what makes
    // "nothing else changed" mean something: the ground differs, not just the verdict.
    for command in [
        "comm -12 /tmp/a.txt /tmp/b.txt",
        "df -h /build /data; nproc; uptime",
    ] {
        assert!(!automode(command).unwrap().is_empty(), "{command}");
    }
}

/// A package that prefixes every call with `cd "$(git rev-parse --show-toplevel)" &&` is
/// working in its own worktree, and the prefix is not a widening. `2>&1` and a pipe into a read-only
/// filter are not either, before or after it - the row's second half, measured as already true and
/// pinned here so the fix below cannot quietly break it.
#[test]
fn a_cd_into_the_sessions_own_worktree_does_not_widen_the_call() {
    for command in [
        "cd \"$(git rev-parse --show-toplevel)\" && wc -l crates/tools/src/lib.rs",
        "cd \"$(git rev-parse --show-toplevel)\" && grep -n fn crates/tools/src/lib.rs | head -3",
        "cd \"$(git rev-parse --show-toplevel)\" && sh scripts/check-test-attrs.sh 2>&1 | tail -5",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "in_scope_unresolved", "{command}");
    }
    // The same three the operator's session ran, unprefixed: the redirect and the pipe answer the
    // same as the bare call.
    for command in [
        "wc -l crates/tools/src/lib.rs",
        "sh scripts/check-test-attrs.sh 2>&1",
        "sh scripts/check-test-attrs.sh | tail -5",
        "sh scripts/check-test-attrs.sh 2>&1 | head -20",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
    // Where the `cd` goes is still judged, on the substitution's own operands: one that reads the
    // operator's home asks whatever the rest of the line is.
    assert!(automode("cd \"$(cat /home/dead/dir)\" && wc -l crates/tools/src/lib.rs").is_err());
}

/// The other shape from the same session: a `for` over line numbers whose body takes a range out of
/// shell arithmetic. `$((l+10))` is the shell computing from numbers in this line, and the program
/// taking it only prints - `sed -i` is the write, and keeps the widening.
#[test]
fn a_range_computed_in_the_command_is_the_sessions() {
    for command in [
        "for l in 6272 6330 6467; do sed -n \"${l},$((l+10))p\" crates/harnessd/src/harness/turns.rs; done",
        "for l in 6272; do sed -n \"$((l+10))p\" crates/harnessd/src/harness/turns.rs; done",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "in_scope_unresolved", "{command}");
    }
    // The same word into a `sed` that rewrites the file named.
    for command in [
        "while read -r t; do sed -i \"s/x/y/\" \"$t\"; done < /tmp/a.txt",
        "while read -r t; do sed --in-place \"s/x/y/\" \"$t\"; done < /tmp/a.txt",
        // And the file the range names is still placed: the operator's home is not the session's.
        "for l in 1 2; do sed -n \"${l},$((l+10))p\" /home/dead/notes.md; done",
        // A command substitution nested inside the arithmetic is a stage of its own, and it is what
        // asks: the word widens on nothing, the read of the host does.
        "echo $(( $(cat /home/dead/n) ))",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is not the session's own work"
        );
    }
}

/// `sed -n '/PAT/,+25p' FILE` — a regex address with a line OFFSET, GNU sed's `addr,+N`
/// for "the match and the next 25 lines" — was not in the print-only script's address grammar,
/// so the seed's `sed -n*` row refused it and the ownership screen asked about a read: the
/// script word, starting with `/`, was placed as the path `/PAT/,+25p` and the call read as a
/// read of the host. The plain line range already read and is pinned beside it, so the
/// widening cannot quietly move it; every writing sibling of the offset form still asks.
#[test]
fn a_printed_range_with_an_offset_address_is_the_sessions() {
    for command in [
        "sed -n '/PAT/,+25p' crates/tools/src/lib.rs",
        "sed -n '10,+30p' crates/tools/src/lib.rs",
        "sed -n '10,40p' crates/tools/src/lib.rs",
    ] {
        assert!(
            automode(command).is_ok(),
            "{command} only prints: {:#?}",
            automode(command)
        );
    }
    for command in [
        // The read of a file that is not the session's asks whatever the script says.
        "sed -n '/PAT/,+25p' /home/dead/notes.md",
        // `W` writes a file: the offset range changes the ADDRESSES, not the command.
        "sed '/PAT/,+25W /tmp/out' crates/tools/src/lib.rs",
        "sed -n '/PAT/,+25p; w /tmp/out' crates/tools/src/lib.rs",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is not the session's own work"
        );
    }
}

/// A substitution that is exactly git's "where am I" (`--show-toplevel`, `--show-prefix`,
/// `--git-dir`) resolves to the workspace, so `cd /home/dead && cd "$(git rev-parse
/// --show-toplevel)" && rm -rf crates` is placed in the worktree. Any other unresolved target
/// leaves the directory where it was.
#[test]
fn a_cd_back_to_the_tree_by_asking_git_resolves_to_the_workspace() {
    // The delete's target is placed where the `cd` left the shell: resolved to the workspace, it
    // is a delete inside the session's own tree.
    for command in [
        "cd /home/dead && cd \"$(git rev-parse --show-toplevel)\" && rm -rf crates",
        "cd /home/dead && cd \"$(git rev-parse --show-prefix)\" && rm -rf crates",
        "cd /home/dead && cd sub && cd \"$(git rev-parse --show-toplevel)\" && rm -rf crates",
    ] {
        assert!(
            automode(command).is_ok(),
            "{command} deletes inside the session's own tree: {:#?}",
            automode(command)
        );
    }
    // Still asks: a substitution that is not git's question about the tree resolves to nothing,
    // and the delete is still a path in the operator's home.
    for command in [
        "cd /home/dead && cd \"$(cat /home/dead/dir)\" && rm -rf crates",
        "cd /home/dead && cd \"$(git rev-parse --verify HEAD)\" && rm -rf crates",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is not the session's own work"
        );
    }
    // And a READ of the same line still asks, which is the screen being honest rather than the
    // fix falling short: the line did `cd` into the operator's home, and a read screen places
    // against where the shell is - the cwd the substitution resolves to is what the unit test
    // under `Baseline::of_command` pins, not what takes a host read off the ask list.
    assert!(
        automode("cd /home/dead && cd \"$(git rev-parse --show-toplevel)\" && wc -l crates/tools/src/lib.rs").is_err(),
        "the line cd'd into the operator's home"
    );
}

/// The third shape was already a read on main - the sqlite3 arm reads the `-readonly`
/// flag and a URI whose query says `mode=ro` or `immutable=1`, and takes the read back for the
/// dot-commands that write whatever the mode says - so this pins the URI spellings beside the
/// flag, and the same URIs WITHOUT the read-only query stay writes.
#[test]
fn a_database_uri_opened_read_only_is_a_read() {
    for command in [
        "sqlite3 'file:/tmp/a.db?mode=ro' \"select 1\"",
        "sqlite3 'file:crates/x.db?immutable=1' \"select 1\"",
        "sqlite3 -readonly 'file:/tmp/a.db?mode=ro' \"select 1\"",
    ] {
        assert!(
            automode(command).is_ok(),
            "{command} is a read of the file it names: {:#?}",
            automode(command)
        );
    }
    for command in [
        "sqlite3 'file:/tmp/a.db' \"select 1\"",
        "sqlite3 'file:crates/x.db' \"select 1\"",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} can write the database it names"
        );
    }
}

/// A package that serialises its own calls with `flock` was asked about every one of them,
/// because `flock` was a program the table had never heard of - so no `allow_session` could cover
/// it and the card said "a program in it is not classified". `flock` is a wrapper: the lock file is
/// the write it holds, and the command under the lock is judged on its own words. A read-only one
/// is the session's own work exactly as the same command without the lock is.
#[test]
fn a_flock_around_the_packages_own_read_is_the_sessions() {
    for command in [
        "flock /tmp/card.lock head -1 /tmp/a.txt",
        "flock -n /tmp/card.lock head -1 /tmp/a.txt",
        "flock -w 5 /tmp/card.lock -c 'head -1 /tmp/a.txt'",
        "flock /tmp/card.lock cargo test -p letibot-tools --lib",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert!(!landed.is_empty(), "{command} admitted by nothing");
    }
    // The pair that makes it a claim: the same command without the lock lands the same way.
    assert_eq!(
        automode("flock /tmp/card.lock head -1 /tmp/a.txt").unwrap(),
        automode("head -1 /tmp/a.txt").unwrap()
    );
}

/// And the lock is not a licence: a delete under it is a delete, aimed wherever the command aims it.
#[test]
fn a_destructive_command_under_a_lock_still_asks() {
    for command in [
        "flock /tmp/card.lock rm -rf /home/dead/out",
        "flock -n /tmp/card.lock rm -rf /home/dead/out",
        "flock /tmp/card.lock -c 'rm -rf /home/dead/out'",
        // The lock file itself outside what the session owns is a write outside its scope.
        "flock /home/dead/card.lock head -1 /tmp/a.txt",
    ] {
        assert!(
            automode(command).is_err(),
            "{command} is not the session's own work"
        );
    }
}

/// `command -v X` is the shell answering where a name resolves, and `git --version` prints a
/// version. Neither reaches anything, so neither is a reason to ask - and neither was a reason a
/// grant could be taken on, which is what the report hit: the card for
/// `command -v filterdiff awk python3; git --version` read `[execute_code unknown]` and named
/// `filterdiff` and `git` as programs that are not classified, because `Unknown` is the one intent no
/// grant can be taken on and the one intent this screen refuses to place. `type`, `which` and `hash`
/// already read as reads; they are in this list so the family cannot drift apart again.
#[test]
fn a_name_lookup_and_a_version_print_are_reads_of_the_shell() {
    for command in [
        // The operator's line, and each half of it on its own.
        "command -v filterdiff awk python3; git --version",
        "command -v filterdiff awk python3",
        "command -v git",
        "command -V git",
        "command -pv filterdiff",
        "command -v command",
        // A lookup of a destructive name is still a lookup: nothing was run.
        "command -v rm",
        "type git",
        "which filterdiff",
        "hash git",
        "git --version",
        "git version",
        "git help",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
}

/// The other half of the same words, which the lookup must not swallow: `command` without `-v` runs
/// its operand, and a read joined to something that reaches is judged on the half that reaches.
#[test]
fn a_lookup_does_not_cover_the_run_beside_it() {
    for command in [
        "command rm -rf /",
        "command rm -rf /tmp/x",
        "git --version && git push origin main",
    ] {
        assert!(
            automode(command).is_err(),
            "{command}: {:?}",
            automode(command)
        );
    }
}

/// A compiler cache has two acts. Its own verbs (`--show-stats`, `--zero-stats`, the session's own
/// server start and stop) name no program and are the session's work. In front of a compiler it is
/// that compiler, judged on its own words.
#[test]
fn the_compilers_cache_is_the_sessions_own_work() {
    for command in [
        "sccache --show-stats",
        "sccache -s",
        "sccache --show-adv-stats",
        "sccache --zero-stats",
        "sccache -z",
        "sccache --start-server",
        "sccache --stop-server",
        "sccache gcc -c main.c",
        "sccache rustc --edition 2024 src/main.rs",
        "sccache --show-stats && sccache --zero-stats",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
}

/// Why `sccache` is in `WRAPPERS` and not `BUILD_RUNNERS`: a runner entry would admit the first
/// line as a runner writing its own tree. A path handed to a named runner is still placed.
#[test]
fn a_destructive_or_outside_command_under_sccache_still_asks() {
    for command in [
        "sccache rm -rf /x",
        "sccache rm -rf /home/dead/other",
        "sccache gcc -o /home/dead/other/out main.c",
    ] {
        assert!(
            automode(command).is_err(),
            "{command}: {:?}",
            automode(command)
        );
    }
}

/// Which cores a build runs on adds no reach: `nice -n 19 taskset -c 24-31 cargo test …` lands
/// where the bare build lands, in every spelling and three deep under a deadline.
#[test]
fn a_build_wrapped_in_a_priority_and_a_cpu_mask_is_the_sessions() {
    let bare = automode("cargo test -p letibot-tools --lib")
        .unwrap_or_else(|why| panic!("the bare build, which is the whole point: {why}"));
    for command in [
        "nice -n 19 taskset -c 24-31 cargo test -p letibot-tools --lib",
        "nice -19 taskset f cargo test -p letibot-tools --lib",
        "taskset -c 24-31 nice -n 19 cargo test -p letibot-tools --lib",
        "timeout 900 nice -n 19 taskset --cpu-list 24-31 cargo test -p letibot-tools --lib",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, bare, "{command}");
    }
}

/// The residual, pinned as the pair: layer A reads `taskset -p` as `kill`'s reach, so no grant
/// over a build reaches it. The automode screen asks about effects that LAND somewhere and a
/// signal lands nowhere, so it is admitted there, as `kill 1234` is. Refusing
/// `Intent::ProcessControl` would also refuse the shell's own job control.
#[test]
fn a_signal_to_a_process_outside_the_call_is_admitted_by_the_screen_too() {
    for command in ["taskset -p 0f 1234", "taskset --pid 0x1f 1234", "kill 1234"] {
        assert!(
            automode(command).is_ok(),
            "{command}: this is the residual; if the screen has learned to ask about a signal, \
             change this test and the comment above it together"
        );
    }
}

/// The status report a session writes for itself: its own reflog, its worktrees, its remotes and
/// its log, chained and piped. Every line of it reads the repository, and the whole of it asked -
/// the card the deslop run of 2026-12-28 died on, which sat 300 s with no head attached while the
/// scheduler's run had already failed. `git remote -v` was the blocker: it reads `.git/config`, and
/// read as `Network` it is the one intent that ends `ownership::admits`, so the screen refused the
/// line and a guard model was asked about a `git log`.
#[test]
fn a_read_only_git_status_report_is_the_sessions() {
    let command = "git reflog -20 --date=iso && echo --- && git worktree list | head -20 \
                   && echo --- && git remote -v && echo --- && git log --oneline -1 origin/main 2>&1 \
                   && git log --oneline -3 main 2>&1";
    assert_eq!(
        automode(command).unwrap_or_else(|why| panic!("{command}: {why}")),
        "worktree"
    );
    // And each line on its own: the compound asks only because one stage does.
    for command in [
        "git reflog -20 --date=iso",
        "git worktree list",
        "git remote -v",
        "git log --oneline -1 origin/main",
    ] {
        let landed = automode(command).unwrap_or_else(|why| panic!("{command}: {why}"));
        assert_eq!(landed, "worktree", "{command}");
    }
}

/// The pair that keeps the last test honest, at the one point where the difference shows. A read is
/// admitted at `always-ask` by the point itself, so a WRITE that reads as a read is admitted there
/// too — no adjudicator, no card. That is what `git reflog expire` was. The write forms still
/// reach somebody.
#[test]
fn the_write_form_of_a_read_only_git_verb_asks_where_the_read_does_not() {
    for command in ["git reflog -20 --date=iso", "git worktree list"] {
        assert!(
            at(command, crate::mode::Mode::ALWAYS_ASK).is_ok(),
            "{command} is a read, and `{}` admits a read: {:?}",
            crate::mode::Mode::ALWAYS_ASK.name,
            at(command, crate::mode::Mode::ALWAYS_ASK)
        );
    }
    for command in [
        "git reflog expire --expire=now --all",
        "git reflog delete 'HEAD@{0}'",
        "git worktree remove /build/other/wt",
        "git branch --list -D foo",
    ] {
        assert!(
            at(command, crate::mode::Mode::ALWAYS_ASK).is_err(),
            "{command} throws something away and was admitted with nobody asked: {:?}",
            at(command, crate::mode::Mode::ALWAYS_ASK)
        );
    }
}

/// The 02:00 deslop run (`letibot.deslop-1798506003052`) was asked about its status report: a `cd`
/// into its own worktree, a git read, `echo`, an `&&`-`||` subshell, `which`. Every one of those
/// reads, alone and chained, so none of them is what asked — the chain is the session's own work.
#[test]
fn a_read_only_status_chain_is_the_sessions_even_with_a_subshell() {
    let sha = "e15c21433f04562c864e3f2624df3811ce7ac819";
    let head = format!("cd /w && git log --oneline -1 {sha}");
    let report = format!(
        "cd /w && git log --oneline -1 {sha} && echo \"is-ancestor:\" \
         && (git merge-base --is-ancestor {sha} HEAD && echo yes || echo no) \
         && echo \"--- branches ---\" && git branch --show-current && git rev-parse HEAD \
         && echo \"--- same-code now ---\" && which same-code; echo \"exit=$?\""
    );
    for command in [
        head.as_str(),
        "cd /w && git branch --show-current && git rev-parse HEAD",
        // The lookup of a name nothing can place is still a lookup: nothing runs.
        "which same-code",
        report.as_str(),
    ] {
        assert!(
            automode(command).is_ok(),
            "{command}: {:?}",
            automode(command)
        );
    }
}

/// The half of that same line that asks, and why it stays asked: `same-code` is a program layer A
/// has never heard of, and `Unknown` is the one intent the owned rung refuses and the one no grant
/// can be taken on ([`crate::grant::NotCovered::Unknown`]) — which is why that run's card withheld
/// `allow_always` too. A wrapper does not hide it and a chain of reads beside it does not cover it.
#[test]
fn an_unclassified_program_in_a_chain_of_reads_still_asks() {
    let sha = "e15c21433f04562c864e3f2624df3811ce7ac819";
    for command in [
        format!("same-code . {sha}"),
        format!("time same-code . {sha}"),
        format!("cd /w && git rev-parse HEAD && time same-code . {sha}"),
    ] {
        assert!(
            automode(&command).is_err(),
            "{command} runs a program nothing can place and was admitted"
        );
    }
}

/// A read carried over `ssh` to a machine the operator declared in `hosts.toml` is the session's
/// own work in automode: the `host` door put a card up for four of these on 2027-01-01. Two rules
/// put it there - `credential_use`, because `ssh` uses the operator's key, and the ownership
/// screen's refusal of every `network` intent. A declared machine with a literal read behind it is
/// what the operator meant both of them for.
#[test]
fn a_read_over_ssh_to_a_declared_host_is_the_sessions() {
    let fleet = |command: &str| -> Result<String, String> {
        let mut env = pinned();
        env.fleet_hosts.insert("lab1x1".to_string());
        let args = json!({ "command": command });
        let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
            .with_surroundings(env)
            .with_mode(crate::mode::Mode::AUTO);
        match g.admit(&bash(&args)) {
            GateDecision::Admit => Ok(g.log[0].ownership.clone().unwrap_or_default()),
            GateDecision::Refuse { outcome, tell } => Err(format!("{outcome:?} {tell}")),
        }
    };
    for command in [
        "ssh lab1x1 'grep -n x /tmp/svc.log'",
        "ssh lab1x1 'sed -n \"232,330p\" /build/tmp/shutdown-hang-lu1.log'",
    ] {
        // Admitted with NO ADJUDICATOR attached, so this proves both halves: no card, and no
        // oracle call. The ownership screen owns the hop because the operator declared the host
        // and the words behind it are a read.
        let landed =
            fleet(command).unwrap_or_else(|why| panic!("{command} still puts a card up: {why}"));
        assert!(!landed.is_empty(), "{command} landed nowhere");
    }
    // The declaration is what the exemption stands on: a machine nobody declared, and a delete on
    // the far side, still ask on the floor whatever the oracle would have said.
    for command in [
        "ssh evil.example.com 'uptime'",
        "ssh lab1x1 'rm -rf /tmp/x'",
    ] {
        let why = fleet(command).expect_err("a hop that should still ask was admitted");
        assert!(why.contains("ALWAYS ASK"), "{command} kept no ask: {why}");
    }
}
