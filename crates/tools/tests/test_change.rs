//! The changed-test detector over scratch repositories: what a branch does to a test that
//! already EXISTED — deletes it, renames it, rewrites it — is flagged, and what it only ADDS, or
//! merely reformats, is not. This is the list the merge reviewer is handed with the diff and the hand
//! gate refuses a landing over, so it is measured here on real git objects rather than on strings:
//! `git diff`, `git cat-file` and `git show` are what the detector reads.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use letibot_tools::gatekeeper::{ReviewRequest, TestChanges, review_prompt};
use letibot_tools::testchange::{self, TestChangeKind};

/// A repository of its own, so one test's flags cannot answer another's.
fn scratch(tag: &str) -> PathBuf {
    let d = letibot_testenv::temp_dir().join(format!("test-change-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        // The box's own config is held out: a global `commit.gpgsign` needs a key no seat has.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository with `files` committed, and the sha of that commit.
fn a_repo(tag: &str, files: &[(&str, &str)]) -> (PathBuf, String) {
    let dir = scratch(tag);
    for (rel, body) in files {
        write(&dir, rel, body);
    }
    git(&dir, &["init", "-q", "-b", "main"]);
    let base = commit(&dir, "base");
    (dir, base)
}

/// The flags of `base..head`, as `(kind, path, name)`, so a failure prints what was flagged.
fn flags(dir: &Path, base: &str, head: &str) -> Vec<(String, String, String)> {
    let found = testchange::detect(dir, base, head).expect("the detector can read the fixture");
    found
        .changes
        .iter()
        .map(|c| (c.kind.as_str().to_string(), c.path.clone(), c.name.clone()))
        .collect()
}

/// One test, whole: the text the cases below cut out of [`AT_BASE`] must match it exactly.
const KEEPS_LAST: &str = concat!(
    "    #[test]\n",
    "    fn keeps_the_last_record() {\n",
    "        let mut r = Reader::new();\n",
    "        r.push(1);\n",
    "        r.push(2);\n",
    "        assert_eq!(r.last(), Some(2));\n",
    "    }\n",
    "\n",
);

/// Another test, whole: the one the rename and the move cases relocate.
const READS_EMPTY: &str = concat!(
    "    #[test]\n",
    "    fn the_read_is_empty() {\n",
    "        let s = read_it(\"nowhere\");\n",
    "        assert!(s.is_empty());\n",
    "    }\n",
);

/// The test the reformat case re-indents: the one whose assertion is the behaviour it pins.
const READS_BACK: &str = concat!(
    "    #[tokio::test]\n",
    "    async fn reads_it_back() {\n",
    "        // The promise: what was written is what comes back.\n",
    "        let s = read_it(\"a/path\");\n",
    "        assert_eq!(s, \"written\");\n",
    "    }\n",
);

/// The Rust source every case starts from: one test per behaviour, and a helper that is not one.
/// Assembled at runtime, because every case below cuts one of these tests out of it by exact text and
/// `concat!` will not take a constant.
fn at_base() -> String {
    let mut s = String::from(concat!(
        "fn read_it(path: &str) -> String {\n",
        "    std::fs::read_to_string(path).unwrap_or_default()\n",
        "}\n",
        "\n",
        "#[cfg(test)]\n",
        "mod tests {\n",
        "    use super::*;\n",
        "\n",
    ));
    s.push_str(KEEPS_LAST);
    s.push('\n');
    s.push_str(READS_BACK);
    s.push('\n');
    s.push_str(READS_EMPTY);
    s.push_str("}\n");
    s
}

/// A change that only ADDS a test is the common case and costs nothing: no flag, no question.
#[test]
fn a_change_that_only_adds_a_test_is_not_flagged() {
    let (dir, base) = a_repo("added", &[("src/lib.rs", at_base().as_str())]);
    let added = concat!(
        "    #[test]\n",
        "    fn a_brand_new_one() {\n",
        "        assert_eq!(read_it(\"x\"), \"\");\n",
        "    }\n",
        "\n",
    );
    let head_src = at_base().replace(READS_EMPTY, &format!("{added}{READS_EMPTY}"));
    assert_ne!(head_src, at_base(), "the fixture must really add a test");
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "add a test");
    assert_eq!(flags(&dir, &base, &head), Vec::<_>::new());
}

/// A test that is gone, with its body nowhere in the change, is DELETED.
#[test]
fn a_deleted_test_is_flagged_as_deleted() {
    let (dir, base) = a_repo("deleted", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base().replace(KEEPS_LAST, "");
    assert_ne!(
        head_src,
        at_base(),
        "the fixture must really remove the test"
    );
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "remove a test");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "deleted".to_string(),
            "src/lib.rs".to_string(),
            "keeps_the_last_record".to_string()
        )],
        "the test that vanished is the one flagged"
    );
}

/// The same test, saying something different: CHANGED. An assertion is the behaviour it pins.
#[test]
fn a_rewritten_assertion_is_flagged_as_changed() {
    let (dir, base) = a_repo("changed", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base().replace(
        "        assert_eq!(s, \"written\");",
        "        assert!(s.contains(\"w\"));",
    );
    assert_ne!(
        head_src,
        at_base(),
        "the fixture must really rewrite the assertion"
    );
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "weaken an assertion");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "changed".to_string(),
            "src/lib.rs".to_string(),
            "reads_it_back".to_string()
        )]
    );
}

/// A dropped attribute is a test that stopped being one, and the flattest possible rewrite.
#[test]
fn an_attribute_being_taken_off_is_a_change() {
    let (dir, base) = a_repo("attr", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base().replace("#[tokio::test]", "#[allow(dead_code)]\n    #[test]");
    assert_ne!(head_src, at_base());
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "swap the attribute");
    let got = flags(&dir, &base, &head);
    assert_eq!(
        got.len(),
        1,
        "the test whose attribute changed is flagged: {got:?}"
    );
    assert_eq!(got[0].0, "changed");
}

/// A reformat is not a behaviour change: indentation, line breaks and comments are not promises.
/// This is the rule that keeps the detector from flagging `cargo fmt` in every branch.
#[test]
fn a_reformat_and_a_dropped_comment_are_not_flagged() {
    let (dir, base) = a_repo("reformat", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base()
        .replace(
            "        // The promise: what was written is what comes back.\n",
            "",
        )
        .replace(
            concat!(
                "        let s = read_it(\"a/path\");\n",
                "        assert_eq!(s, \"written\");"
            ),
            concat!(
                "let s =\n",
                "    read_it(\"a/path\");\n",
                "assert_eq!(\n    s,\n    \"written\"\n);"
            ),
        );
    assert_ne!(
        head_src,
        at_base(),
        "the fixture must really reformat the body"
    );
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "reformat");
    assert_eq!(flags(&dir, &base, &head), Vec::<_>::new());
}

/// The same body under another name is a RENAME, and the brief must show where it went: a reviewer
/// asked "was this test deleted?" would answer yes to a test that is still there.
#[test]
fn a_test_renamed_in_place_is_flagged_as_renamed() {
    let (dir, base) = a_repo("renamed", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base().replace("fn the_read_is_empty()", "fn a_missing_file_reads_empty()");
    assert_ne!(head_src, at_base());
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "rename a test");
    let found = testchange::detect(&dir, &base, &head).unwrap();
    assert_eq!(found.changes.len(), 1, "{:?}", found.changes);
    let c = &found.changes[0];
    assert_eq!(c.kind, TestChangeKind::Renamed);
    assert_eq!(c.name, "the_read_is_empty");
    assert_eq!(
        c.moved_to, "src/lib.rs#a_missing_file_reads_empty",
        "the rename says where the test went"
    );
    assert!(
        !c.new.contains("the_read_is_empty"),
        "the `now` text is the test as it is now: {}",
        c.new
    );
}

/// The same body in ANOTHER file is the same event: it moved, and the flag names the new path.
#[test]
fn a_test_moved_to_another_file_is_flagged_as_renamed() {
    let (dir, base) = a_repo("moved", &[("src/lib.rs", at_base().as_str())]);
    write(&dir, "src/lib.rs", &at_base().replace(READS_EMPTY, ""));
    write(
        &dir,
        "tests/read_it.rs",
        concat!(
            "#[test]\n",
            "fn the_read_is_empty() {\n",
            "    let s = read_it(\"nowhere\");\n",
            "    assert!(s.is_empty());\n",
            "}\n"
        ),
    );
    let head = commit(&dir, "move a test to its own file");
    let found = testchange::detect(&dir, &base, &head).unwrap();
    assert_eq!(found.changes.len(), 1, "{:?}", found.changes);
    assert_eq!(found.changes[0].kind, TestChangeKind::Renamed);
    assert_eq!(found.changes[0].path, "src/lib.rs");
    assert_eq!(
        found.changes[0].moved_to,
        "tests/read_it.rs#the_read_is_empty"
    );
}

/// A shell suite's cases are tests too: `tests/launcher.sh` names each one, and that name is what an
/// operator reads in a failure line.
const SUITE_BASE: &str = concat!(
    "#!/bin/sh\n",
    "set -eu\n",
    "out=$(run_the_thing)\n",
    "expect \"the launcher keeps the last record\" \"$out\" \"^last 2$\"\n",
    "refuse \"  ...and never the first one\" \"$out\" \"^first 1$\"\n",
    "expect \"the read comes back\" \"$out\" \"^written$\"\n",
);

#[test]
fn a_shell_case_whose_assertion_changed_is_flagged() {
    let (dir, base) = a_repo("suite-changed", &[("tests/launcher.sh", SUITE_BASE)]);
    let head_suite = SUITE_BASE.replace("\"^written$\"", "\"^WRITTEN$\"");
    assert_ne!(head_suite, SUITE_BASE);
    write(&dir, "tests/launcher.sh", &head_suite);
    let head = commit(&dir, "change a case");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "changed".to_string(),
            "tests/launcher.sh".to_string(),
            "the read comes back".to_string()
        )]
    );
}

#[test]
fn a_shell_case_removed_is_flagged_as_deleted() {
    let (dir, base) = a_repo("suite-removed", &[("tests/launcher.sh", SUITE_BASE)]);
    let head_suite = SUITE_BASE.replace(
        "refuse \"  ...and never the first one\" \"$out\" \"^first 1$\"\n",
        "",
    );
    assert_ne!(head_suite, SUITE_BASE);
    write(&dir, "tests/launcher.sh", &head_suite);
    let head = commit(&dir, "drop a case");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "deleted".to_string(),
            "tests/launcher.sh".to_string(),
            "  ...and never the first one".to_string()
        )]
    );
}

/// `tests/launcher.sh` repeats a case name, so two cases of one name are told apart by which
/// occurrence they are — otherwise one change would flag both and a rename would match neither.
#[test]
fn two_cases_of_one_name_are_compared_one_to_one() {
    let twice = format!(
        "{SUITE_BASE}expect \"  ...and nothing runs\" \"$out\" \"^first$\"\nexpect \"  ...and \
         nothing runs\" \"$out\" \"^second$\"\n"
    );
    let (dir, base) = a_repo("suite-dupes", &[("tests/launcher.sh", &twice)]);
    let head_suite = twice.replace(
        "expect \"  ...and nothing runs\" \"$out\" \"^second$\"",
        "expect \"  ...and nothing runs\" \"$out\" \"^SECOND$\"",
    );
    assert_ne!(head_suite, twice);
    write(&dir, "tests/launcher.sh", &head_suite);
    let head = commit(&dir, "change the second occurrence only");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "changed".to_string(),
            "tests/launcher.sh".to_string(),
            "  ...and nothing runs".to_string()
        )],
        "one occurrence changed is ONE flag, not two"
    );
}

/// A case continued over several lines is one case: its span ends where the continuations do.
#[test]
fn a_continued_case_is_one_case_and_its_continuation_is_part_of_it() {
    let twice = format!(
        "{SUITE_BASE}expect \"a long case\" \"$out\" \\\n    \"^one$\" \\\n    \"^two$\"\n"
    );
    let (dir, base) = a_repo("suite-continued", &[("tests/launcher.sh", &twice)]);
    let head_suite = twice.replace("\"^two$\"", "\"^TWO$\"");
    assert_ne!(head_suite, twice);
    write(&dir, "tests/launcher.sh", &head_suite);
    let head = commit(&dir, "change a continued case");
    assert_eq!(
        flags(&dir, &base, &head),
        vec![(
            "changed".to_string(),
            "tests/launcher.sh".to_string(),
            "a long case".to_string()
        )],
        "the continuation line is inside the case's span"
    );
}

/// A non-test edit in a file full of tests is not a changed test. This is the case a path-only rule
/// would get wrong, and the reason the comparison is per test rather than per file.
#[test]
fn a_non_test_edit_in_a_test_file_is_not_flagged() {
    let (dir, base) = a_repo("nontest", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base().replace(
        "    std::fs::read_to_string(path).unwrap_or_default()",
        "    std::fs::read_to_string(path).unwrap_or_else(|_| String::from(\"\"))",
    );
    assert_ne!(head_src, at_base());
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "touch the helper, not the tests");
    assert_eq!(flags(&dir, &base, &head), Vec::<_>::new());
}

/// A whole test FILE removed is every test in it, each named — the reviewer is not asked to guess how
/// many promises went with the file.
#[test]
fn a_file_removed_is_every_test_it_held() {
    let base_src = at_base();
    let (dir, base) = a_repo("file-gone", &[("tests/one.rs", base_src.as_str())]);
    std::fs::remove_file(dir.join("tests/one.rs")).unwrap();
    let head = commit(&dir, "remove the file");
    let got = flags(&dir, &base, &head);
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.iter().all(|(k, _, _)| k == "deleted"), "{got:?}");
    assert!(
        got.iter().any(|(_, _, n)| n == "keeps_the_last_record"),
        "{got:?}"
    );
}

/// The binary is what the hand gate calls, and its exit code is the gate's verdict: 0 nothing
/// flagged, 3 flagged, 2 the diff cannot be read.
#[test]
fn the_binaries_exit_code_is_the_gates_verdict() {
    let bin = env!("CARGO_BIN_EXE_letibot-test-changes");
    let (dir, base) = a_repo("bin", &[("src/lib.rs", at_base().as_str())]);

    // Nothing changed since the base: 0, and it says so in a line.
    let out = letibot_testenv::command(bin)
        .args(["--repo", &dir.display().to_string(), &base, "HEAD"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");

    // A test deleted: 3, and the name is in what it printed.
    write(&dir, "src/lib.rs", &at_base().replace(KEEPS_LAST, ""));
    let head = commit(&dir, "remove a test");
    let out = letibot_testenv::command(bin)
        .args(["--repo", &dir.display().to_string(), &base, &head])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(3), "{text}");
    assert!(text.contains("keeps_the_last_record"), "{text}");

    // The same, as JSON: one object per flag, with the fields the gate and a person both read.
    let out = letibot_testenv::command(bin)
        .args(["--json", "--repo", &dir.display().to_string(), &base, &head])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap()
        .to_string();
    let v: serde_json::Value = serde_json::from_str(&line).expect("one JSON object per line");
    assert_eq!(v["kind"], "deleted");
    assert_eq!(v["path"], "src/lib.rs");
    assert_eq!(v["name"], "keeps_the_last_record");
    assert_eq!(v["id"], "src/lib.rs#keeps_the_last_record");

    // A rev that is not a commit: 2 — cannot tell, which is not the same as nothing flagged.
    let out = letibot_testenv::command(bin)
        .args(["--repo", &dir.display().to_string(), "no-such-rev", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no-such-rev"),
        "the refusal names the rev it could not read"
    );
}

/// The request is what a reviewer is asked with, so the list and the demand are IN it: the ids
/// exactly as the reviewer must key them, and both words it may answer with.
#[test]
fn the_brief_lists_every_flagged_test_and_asks_for_an_answer_on_each() {
    let (dir, base) = a_repo("brief", &[("src/lib.rs", at_base().as_str())]);
    let head_src = at_base()
        .replace("fn the_read_is_empty()", "fn a_missing_file_reads_empty()")
        .replace(
            "        assert_eq!(s, \"written\");",
            "        assert!(s.contains(\"w\"));",
        );
    write(&dir, "src/lib.rs", &head_src);
    let head = commit(&dir, "rename one, rewrite the other");
    let found = testchange::detect(&dir, &base, &head).unwrap();
    assert_eq!(found.changes.len(), 2, "{:?}", found.changes);
    let req = ReviewRequest {
        brief: "make the reader kinder".into(),
        branch: "agent/kinder".into(),
        base_sha: base.clone(),
        cut_from: base,
        head_sha: head.clone(),
        cwd: dir.display().to_string(),
        test_changes: TestChanges::from_found(found),
    };
    let prompt = review_prompt(&req);
    for asked in [
        "src/lib.rs#reads_it_back",
        "src/lib.rs#the_read_is_empty",
        "renamed",
        "changed",
        "src/lib.rs#a_missing_file_reads_empty",
        "test_changes",
        "keep_change",
        "restore",
        // Both texts the reviewer is asked to compare, as they stand in the file.
        "assert_eq!(s, \"written\");",
        "assert!(s.contains(\"w\"));",
    ] {
        assert!(
            prompt.contains(asked),
            "`{asked}` is missing from:\n{prompt}"
        );
    }
    assert!(
        prompt.contains("Answer EVERY one"),
        "the demand is not a suggestion:\n{prompt}"
    );
}

/// A change that flags nothing is briefed exactly as it was before this existed: no section, and no
/// question the reviewer has to notice the absence of.
#[test]
fn a_change_with_nothing_flagged_is_briefed_as_it_was() {
    let req = ReviewRequest {
        brief: "add a reader".into(),
        branch: "agent/reader".into(),
        base_sha: "abc123".into(),
        cut_from: String::new(),
        head_sha: "def456".into(),
        cwd: String::new(),
        test_changes: TestChanges::default(),
    };
    let prompt = review_prompt(&req);
    assert!(
        !prompt.contains("DELETES, RENAMES or REWRITES"),
        "an empty list adds nothing:\n{prompt}"
    );
}

/// An empty list read from a diff git would not show is NOT "nothing changed", and the reviewer is
/// told which of the two it is looking at.
#[test]
fn an_unreadable_file_is_said_as_an_incomplete_list() {
    let req = ReviewRequest {
        brief: "add a reader".into(),
        branch: "agent/reader".into(),
        base_sha: "abc123".into(),
        cut_from: String::new(),
        head_sha: "def456".into(),
        cwd: String::new(),
        test_changes: TestChanges {
            changes: Vec::new(),
            unreadable: vec!["src/lib.rs".to_string()],
        },
    };
    let prompt = review_prompt(&req);
    assert!(prompt.contains("INCOMPLETE"), "{prompt}");
    assert!(prompt.contains("src/lib.rs"), "{prompt}");
}

/// The detector reads `#[test]`, `#[tokio::test]` and `#[test_log::test]`, and NOT a `#[test_case]`
/// or a `#[rstest]`, which are parameterised attributes over a function the extractor would name
/// wrongly.
#[test]
fn only_the_test_attributes_are_tests() {
    let src = concat!(
        "#[test_case(1 => 1; \"identity\")]\n",
        "#[test_case(2 => 4; \"squared\")]\n",
        "fn cases(x: u32) -> u32 { x }\n",
        "\n",
        "#[rstest]\n",
        "fn a_fixture() {}\n",
        "\n",
        "#[test]\n",
        "fn a_real_one() {}\n",
        "\n",
        "#[tokio::test]\n",
        "async fn an_async_one() {}\n",
        "\n",
        "#[test_log::test]\n",
        "fn a_logged_one() {}\n",
    );
    let names: Vec<String> = testchange::rust_tests(src)
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, vec!["a_real_one", "an_async_one", "a_logged_one"]);
}

/// The executable bit is a mode change only: the script's contents are what is compared. (Git
/// tracks only the exec bit, so this is the mode change a landing could actually carry.)
#[test]
fn a_mode_change_is_not_a_test_change() {
    let (dir, base) = a_repo("mode", &[("tests/launcher.sh", SUITE_BASE)]);
    let p = dir.join("tests/launcher.sh");
    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(&p, perm).unwrap();
    let head = commit(&dir, "chmod");
    assert_ne!(base, head, "the mode change is its own commit");
    assert_eq!(flags(&dir, &base, &head), Vec::<_>::new());
}
