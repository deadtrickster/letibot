//! A fixture that moves `$XDG_DATA_HOME` and reaches the room names a short room directory of its own.
//!
//! `letibot_room::room_dir` keeps a room's socket, lease and chat state in `$XDG_DATA_HOME/letibot`
//! while `room-<host key>.sock` fits `sun_path` (108 bytes on Linux, the NUL included) and falls back
//! to `$LETIBOT_ROOM_SHORT_DIR` - `/tmp/letibot-<uid>` when the door is unset - when it does not. A
//! fixture's scratch is exactly that deep case once the box's host name is long: one of them measured
//! 114 bytes on lab1x1 against the 107 a socket path is allowed. The fallback is a directory SHARED
//! with the box, outside the scratch, so the `Drop` that removes the scratch never reaps it: a box
//! that had run the suite a few times held 88 of them, each with a socket and a lease a later run
//! reads as a live room, and each with a coordinator process that outlived its own test.
//!
//! Two things make the room directory: the coordinator (`harnessd/src/room/coordinator.rs`, reached
//! from `letibot --room`, which `letibot_bridge::daemon`'s `ensure_host_room` starts from
//! `ensure_with` and `ensure_as`) and the room client resolving the same path
//! (`letibot_bridge::rooms::socket_path`). A fixture that does neither cannot leave a directory
//! behind, and is not asked for the door: which is why `crates/harnessd`'s own room fixtures, which
//! name the socket with `LETIBOT_ROOM_SOCKET` and never derive it from a data dir, stay out.
//!
//! The rule enforced here: a file under `crates/*/tests/` that assigns `XDG_DATA_HOME` and either
//! names `letibot_bridge` or spawns the daemon binary (`CARGO_BIN_EXE_letibot-mcp`) must also assign
//! `LETIBOT_ROOM_SHORT_DIR` - `letibot_sessionlog::testing::room_short_root(scratch)` hands out one
//! whose files stay inside the scratch - or `LETIBOT_ROOM_SUPERVISOR`, which replaces the launcher so
//! no real coordinator starts at all. A file under a `tests/support/` directory is held to the rule
//! of the crate it serves: it is the fixture the tests calling it set their env through, and it
//! names no `letibot_bridge` path of its own.
//!
//! Both sides are read as ASSIGNMENTS (`set_var("X"`, `.env("X"`, `.set("X"`), so a comment naming
//! the door satisfies nothing.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The path under the workspace root, with `/` separators, or `None` for a file outside it.
fn rel_path(p: &Path) -> Option<String> {
    p.strip_prefix(root())
        .ok()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
}

/// Is this `crates/<crate>/tests/…` - an integration-test file of some crate?
fn under_tests(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    parts.len() >= 4 && parts[0] == "crates" && parts[2] == "tests"
}

/// The crate a `crates/<crate>/tests/…` path belongs to.
fn crate_of(rel: &str) -> Option<&str> {
    rel.split('/').nth(1)
}

/// A fixture module the tests include rather than a test binary of its own.
fn is_support_module(rel: &str) -> bool {
    rel.contains("/tests/support/") || rel.ends_with("/tests/support.rs")
}

/// The line that assigns `var`, through the three spellings a fixture uses: `std::env::set_var`,
/// `Command::env` and `EnvGuard::set`. The name may sit on the lines below the open paren, which is
/// what the formatter does to a call whose value is itself a call. `env_remove` and a bare mention
/// are not assignments: neither puts a `(` against the name.
fn assigns(src: &str, var: &str) -> Option<usize> {
    let quoted = format!("\"{var}\"");
    let mut found: Option<usize> = None;
    let mut from = 0;
    while let Some(p) = src[from..].find(&quoted) {
        let at = from + p;
        from = at + quoted.len();
        let before = src[..at].trim_end();
        if !["set_var(", "env(", "set("]
            .iter()
            .any(|call| before.ends_with(call))
        {
            continue;
        }
        let line = src[..at].matches('\n').count() + 1;
        if found.is_none_or(|best| line < best) {
            found = Some(line);
        }
    }
    found
}

/// Whether this file reaches the room's directory: through `letibot_bridge`, which owns both the
/// client's path (`rooms::socket_path`) and the coordinator's start (`daemon::ensure_*`), or by
/// spawning the daemon binary that does the same in another process.
fn reaches_the_room(src: &str) -> bool {
    src.contains("letibot_bridge") || src.contains("CARGO_BIN_EXE_letibot-mcp")
}

/// The fixtures in one file that need the door and do not set it. `crate_starts` is whether any
/// other test file of the same crate reaches the room, which is what binds a `tests/support/`
/// module to the rule.
fn missing(rel: &str, src: &str, crate_starts: bool) -> Vec<String> {
    let Some(line) = assigns(src, "XDG_DATA_HOME") else {
        return Vec::new();
    };
    let reached = reaches_the_room(src) || (is_support_module(rel) && crate_starts);
    if !reached {
        return Vec::new();
    }
    if assigns(src, "LETIBOT_ROOM_SHORT_DIR").is_some()
        || assigns(src, "LETIBOT_ROOM_SUPERVISOR").is_some()
    {
        return Vec::new();
    }
    vec![format!(
        "{rel}:{line}: moves `$XDG_DATA_HOME` into a scratch and reaches the room, but leaves the \
         room's short directory at `/tmp/letibot-<uid>`, where nothing reaps the coordinator's \
         socket, lease and token. Set the door beside it - \
         `.env(\"LETIBOT_ROOM_SHORT_DIR\", letibot_sessionlog::testing::room_short_root(root))` for \
         a command, `std::env::set_var(..)` for a daemon started in this process - or set \
         `LETIBOT_ROOM_SUPERVISOR` to replace the launcher so no real coordinator starts."
    )]
}

/// Every fixture that gives the daemon a scratch data directory names a short room directory of its
/// own. See the module docs for the mechanism and the cap.
#[test]
fn every_fixture_that_reaches_the_room_names_its_own_room_directory() {
    let mut files = Vec::new();
    collect(&root().join("crates"), &mut files);
    files.sort();
    assert!(
        files.len() > 200,
        "the walk found the fixtures: {}",
        files.len()
    );

    // Read once, then judge: a `tests/support/` module is held to the rule of the crate its tests
    // are in, so which crates reach the room has to be known before any file is judged.
    let read: Vec<(String, String)> = files
        .iter()
        .map(|f| {
            let rel = rel_path(f).unwrap_or_else(|| f.display().to_string());
            (rel, std::fs::read_to_string(f).unwrap())
        })
        .collect();
    let mut reaching: Vec<&str> = Vec::new();
    for (rel, src) in &read {
        if reaches_the_room(src)
            && let Some(c) = crate_of(rel)
            && !reaching.contains(&c)
        {
            reaching.push(c);
        }
    }

    let mut bad = Vec::new();
    for (rel, src) in &read {
        let crate_starts = crate_of(rel).is_some_and(|c| reaching.contains(&c));
        bad.extend(missing(rel, src, crate_starts));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            collect(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs")
            && rel_path(&p).is_some_and(|r| under_tests(&r))
        {
            out.push(p);
        }
    }
}

/// The lint sees the missing door, honours both exemptions, reads a support module by its crate's
/// rule, and is not satisfied by a mention in a comment.
#[test]
fn the_lint_sees_a_missing_door_and_both_exemptions() {
    let fixture = "// a fixture\nfn go(root: &Path) {\n    \
                   cmd.env(\"XDG_DATA_HOME\", root.join(\"data\"));\n}\nuse \
                   letibot_bridge::tools;\n";
    let bad = missing("crates/demo/tests/x.rs", fixture, true);
    assert_eq!(bad.len(), 1, "a fixture without the door is named: {bad:?}");
    assert!(bad[0].contains(":3:"), "named at its own line: {}", bad[0]);

    let door = "// a fixture\nfn go(root: &Path) {\n    \
                let short = letibot_sessionlog::testing::room_short_root(root);\n    \
                cmd.env(\"XDG_DATA_HOME\", root.join(\"data\"))\n        \
                .env(\"LETIBOT_ROOM_SHORT_DIR\", &short);\n}\nuse letibot_bridge::tools;\n";
    assert!(
        missing("crates/demo/tests/x.rs", door, true).is_empty(),
        "the door beside the data dir is the rule kept"
    );

    let supervisor = "fn go() {\n    \
                      std::env::set_var(\"XDG_DATA_HOME\", \"/tmp/scratch/data\");\n    \
                      std::env::set_var(\"LETIBOT_ROOM_SUPERVISOR\", fake);\n}\nlet _ = \
                      letibot_bridge::daemon::ensure(&wt, None, \"m\", &Placement::Host);\n";
    assert!(
        missing("crates/demo/tests/x.rs", supervisor, true).is_empty(),
        "a fixture that replaces the launcher starts no real coordinator"
    );

    // The shape most of the tree has now: the door is its own statement after the data directory,
    // and the shape the formatter makes of a call whose value is a call.
    let after = "fn go(root: &Path) {\n    \
                 std::env::set_var(\"XDG_DATA_HOME\", root.join(\"data\"));\n    \
                 std::env::set_var(\"LETIBOT_ROOM_SHORT_DIR\", room_short_root(root));\n}\nuse \
                 letibot_bridge::tools;\n";
    assert!(
        missing("crates/demo/tests/x.rs", after, true).is_empty(),
        "a door after the data directory is the rule kept: {after:?}"
    );

    let wrapped = "fn go(root: &Path) {\n    \
                   cmd.env(\"XDG_DATA_HOME\", root.join(\"data\"))\n        \
                   .set(\n            \"LETIBOT_ROOM_SHORT_DIR\",\n            \
                   letibot_sessionlog::testing::room_short_root(root),\n        );\n}\nuse \
                   letibot_bridge::tools;\n";
    assert!(
        missing("crates/demo/tests/x.rs", wrapped, true).is_empty(),
        "a door the formatter wrapped below its open paren is still the door: {wrapped:?}"
    );

    let in_process = "fn go() {\n    env.set(\"XDG_DATA_HOME\", &data);\n}\nuse \
                      letibot_bridge::rooms;\n";
    assert_eq!(
        missing("crates/demo/tests/x.rs", in_process, true).len(),
        1,
        "`EnvGuard::set` is an assignment, and the room client resolves the same path"
    );

    let spawned = "fn go() {\n    \
                   let mut cmd = letibot_testenv::command(env!(\"CARGO_BIN_EXE_letibot-mcp\"));\n    \
                   cmd.env(\"XDG_DATA_HOME\", data);\n}\n";
    assert_eq!(
        missing("crates/demo/tests/x.rs", spawned, true).len(),
        1,
        "the daemon binary is the same daemon with no `letibot_bridge` in sight"
    );

    // A support module is judged by its crate: with the room in reach it owes the door, and without
    // it - a crate that never touches the room - it does not.
    let support = "fn world(root: &Path) {\n    std::env::set_var(\"XDG_DATA_HOME\", \
                   root.join(\"data\"));\n}\n";
    assert_eq!(
        missing("crates/demo/tests/support/world.rs", support, true).len(),
        1,
        "the fixture a crate's tests set their env through"
    );
    assert!(
        missing("crates/demo/tests/support/world.rs", support, false).is_empty(),
        "a crate that never reaches the room is not asked"
    );
    // A test FILE of such a crate that never reaches the room is not asked either.
    assert!(
        missing("crates/harnessd/tests/room_chat.rs", support, false).is_empty(),
        "a fixture that starts no session daemon leaves no room directory"
    );

    // A comment naming the door is not an assignment.
    let comment_only = "//! Use `LETIBOT_ROOM_SHORT_DIR` here.\nfn go() {\n    \
                        std::env::set_var(\"XDG_DATA_HOME\", d);\n}\nlet _ = letibot_bridge::x();\n";
    assert_eq!(
        missing("crates/demo/tests/x.rs", comment_only, true).len(),
        1,
        "a door named only in a comment is not set"
    );

    // The walk itself: `crates/<crate>/tests/…` and nothing else.
    assert!(under_tests("crates/bridge/tests/support/world.rs"));
    assert!(under_tests("crates/bridge/tests/x.rs"));
    assert!(!under_tests("crates/letibot/src/migrate.rs"));
    assert!(
        under_tests("crates/testenv/tests/x.rs"),
        "the lint reads its own crate as it reads any other"
    );
    assert_eq!(crate_of("crates/bridge/tests/x.rs"), Some("bridge"));
    assert!(is_support_module("crates/bridge/tests/support/world.rs"));
    assert!(!is_support_module("crates/bridge/tests/world.rs"));
}
