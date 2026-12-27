//! `letibot-multi --verbs` is the one list of what `letibot <word>` answers, and the launcher reads
//! it: every word on it reaches the multicall, and a word the launcher has no arm for is refused by
//! name rather than sent as a prompt.

use std::path::{Path, PathBuf};

fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-launcher-verbs-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// What the multicall itself says its verbs are: the list the launcher and this test both read.
fn the_real_list() -> Vec<String> {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
        .arg("--verbs")
        .output()
        .expect("the multicall runs");
    assert!(out.status.success(), "`--verbs` exited {:?}", out.status);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// A launcher fixture: a `letibot-multi` that answers `--verbs` from `list` and `--check-word` from
/// the real binary, a `harnessd` that records its argv, and the directories the launcher insists on.
/// The list is the fixture's because the drift this file exists for is a verb the multicall grew and
/// the launcher has no arm for; the door is the real one because the rule it answers is the rule
/// that ships, and a stub would test the stub.
struct Fixture {
    dir: PathBuf,
    calls: PathBuf,
}

impl Fixture {
    fn new(tag: &str, list: &[String]) -> Fixture {
        let dir = scratch(tag);
        let bin = dir.join("bin");
        for d in [&bin, &dir.join("home"), &dir.join("run"), &dir.join("ws")] {
            std::fs::create_dir_all(d).expect("a fixture directory");
        }
        std::fs::write(dir.join("verbs"), list.join("\n") + "\n").expect("the list");
        let multi = bin.join("letibot-multi");
        std::fs::write(
            &multi,
            format!(
                "#!/bin/sh\n\
                 if [ \"${{1:-}}\" = --verbs ]; then exec cat '{}'; fi\n\
                 if [ \"${{1:-}}\" = --check-word ]; then exec '{}' --check-word \"${{2:-}}\"; fi\n\
                 if [ \"${{1:-}}\" = where ] && [ \"${{3:-}}\" = --json ]; then\n\
                 \x20 printf '%s\\n' '{{\"folder\":\"/x\",\"live\":false,\"project\":\"x\",\"protocol\":null,\"socket\":\"/x/x.sock\",\"this_build\":1}}'\n\
                 \x20 exit 0\n\
                 fi\n\
                 printf 'letibot-multi'; printf ' %s' \"$@\"; printf '\\n'\n",
                dir.join("verbs").display(),
                env!("CARGO_BIN_EXE_letibot-multi"),
            ),
        )
        .expect("the multicall stub");
        let calls = dir.join("calls");
        std::fs::write(
            bin.join("harnessd"),
            format!(
                "#!/bin/sh\nprintf 'harnessd %s\\n' \"$*\" >> '{}'\nprintf 'harnessd'; printf ' %s' \"$@\"; printf '\\n'\n",
                calls.display()
            ),
        )
        .expect("the daemon stub");
        for f in ["letibot-multi", "harnessd"] {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(bin.join(f), std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        Fixture { dir, calls }
    }

    fn run(&self, args: &[&str]) -> String {
        self.run_status(args).1
    }

    /// The launcher's exit code with its output: a mistake has to exit non-zero, and a prompt has to
    /// not. `run` alone cannot tell the two apart.
    fn run_status(&self, args: &[&str]) -> (Option<i32>, String) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/letibot")
            .canonicalize()
            .expect("the launcher script is in this repository");
        let mut cmd = letibot_testenv::command("bash");
        cmd.arg(&script)
            .args(args)
            .current_dir(self.dir.join("ws"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.join("home"))
            .env("XDG_RUNTIME_DIR", self.dir.join("run"))
            .env("LETIBOT_BIN", self.dir.join("bin"))
            .env("LETIBOT_ENDPOINT", "")
            .env("LETIBOT_ROOM_SOCKET", self.dir.join("room/room.sock"));
        let out = cmd.output().expect("the launcher runs");
        (
            out.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    /// What the daemon stub was run with, if anything.
    fn daemon_calls(&self) -> String {
        std::fs::read_to_string(&self.calls).unwrap_or_default()
    }
}

#[test]
fn every_verb_the_multicall_names_is_routed_and_never_a_prompt() {
    let list = the_real_list();
    assert!(list.contains(&"hold".to_string()), "{list:?}");
    assert!(list.contains(&"where".to_string()), "{list:?}");
    let f = Fixture::new("verbs", &list);
    for word in &list {
        let out = f.run(&[word.as_str()]);
        assert!(
            !out.contains("--prompt"),
            "`{word}` was sent as a prompt: {out}"
        );
        assert!(
            !out.contains("no such role"),
            "`{word}` is a verb of the multicall and the launcher does not route it: {out}"
        );
    }
    // The words whose arm is a straight pass-through reach the multicall with their own word;
    // the rest are the launcher's own checks, which refuse a missing argument by name.
    for word in [
        "hold", "holds", "gc", "release", "stats", "usage", "boundary", "fb", "where", "schedule",
    ] {
        let out = f.run(&[word, "s-1"]);
        assert!(
            out.contains(&format!("letibot-multi {word}")),
            "`{word}` did not reach the multicall: {out}"
        );
    }
    assert!(
        !f.daemon_calls().contains("--prompt"),
        "a verb became a turn: {}",
        f.daemon_calls()
    );
}

/// The drift this list exists for: a verb the multicall grew and the launcher has no arm for. It is
/// refused by name, because a prompt is billed and the model would be asked to run it.
#[test]
fn a_verb_the_launcher_has_no_arm_for_is_refused_not_sent_as_a_prompt() {
    let mut list = the_real_list();
    list.push("frobnicate".into());
    let f = Fixture::new("no-arm", &list);
    let out = f.run(&["frobnicate"]);
    assert!(
        out.contains("has no arm for it"),
        "the refusal does not name the gap: {out}"
    );
    assert!(!out.contains("--prompt"), "{out}");
    assert_eq!(f.daemon_calls(), "", "nothing was run: {out}");
}

/// A word that is not a verb stays what it was: a prompt to the folder's daemon.
#[test]
fn a_word_that_is_not_a_verb_is_still_a_prompt() {
    let list = the_real_list();
    let f = Fixture::new("prompt", &list);
    f.run(&["fix the failing test"]);
    assert!(
        f.daemon_calls().contains("--prompt"),
        "the one-shot is not a prompt any more: {}",
        f.daemon_calls()
    );
}

/// As the operator met it: `letibot whereis` is not a command, and it printed the daemon's
/// start-up lines and opened a session on the word. A first argument shaped like a command and
/// answered by nothing is a typo, and a typo is refused with the list and the nearest verb — with
/// nothing started, because a started session is a billed turn the model is asked to make sense of.
#[test]
fn an_unknown_word_is_refused_and_nothing_starts() {
    let f = Fixture::new("unknown-word", &the_real_list());
    let (code, out) = f.run_status(&["whereis"]);
    assert_ne!(code, Some(0), "an unknown word was not a mistake: {out}");
    assert!(
        out.contains("`whereis` is not a command"),
        "the refusal does not name the word: {out}"
    );
    assert!(
        out.contains("did you mean `where`?"),
        "the refusal does not name the nearest verb: {out}"
    );
    assert!(
        out.contains("the commands are:") && out.contains("session"),
        "the refusal does not list what there is to run: {out}"
    );
    assert!(
        !out.contains("--prompt"),
        "it was billed as a prompt anyway: {out}"
    );
    assert_eq!(
        f.daemon_calls(),
        "",
        "an unknown word started something: {out}"
    );
}

/// A role word is the same mistake with a different answer: `letibot-multi` runs it, this launcher
/// runs none, and today `letibot tui` reached a head as a prompt for the word `tui`.
#[test]
fn a_role_word_is_refused_rather_than_billed() {
    let f = Fixture::new("role-word", &the_real_list());
    let (code, out) = f.run_status(&["tui"]);
    assert_ne!(code, Some(0), "a role word was billed as a turn: {out}");
    assert!(
        out.contains("`tui` is a role"),
        "the refusal does not say what `tui` is: {out}"
    );
    assert!(!out.contains("--prompt"), "{out}");
    assert_eq!(f.daemon_calls(), "", "nothing was run: {out}");
}

/// A prompt is still a prompt: one argument with spaces in it, quoted by the shell, is prose and is
/// run. This is the form the usage names, and the one every caller of the launcher uses.
#[test]
fn a_quoted_multi_word_prompt_still_starts() {
    let f = Fixture::new("quoted-prompt", &the_real_list());
    let (code, out) = f.run_status(&["fix the failing test"]);
    assert_eq!(code, Some(0), "a prompt was refused: {out}");
    assert!(
        f.daemon_calls().contains("--prompt fix the failing test"),
        "the prompt did not reach the daemon: {}",
        f.daemon_calls()
    );
}

/// `--` is the way to mean the word anyway: after it the flags and the verbs are over, so a prompt
/// may begin with a word that looks exactly like a command — one word or several.
#[test]
fn text_after_double_dash_is_the_prompt_whatever_it_looks_like() {
    let f = Fixture::new("dashdash", &the_real_list());
    let (code, out) = f.run_status(&["--", "whereis", "the", "daemon"]);
    assert_eq!(code, Some(0), "text after `--` was refused: {out}");
    assert!(
        !out.contains("is not a command"),
        "a word after `--` was read as a command: {out}"
    );
    assert!(
        f.daemon_calls().contains("--prompt whereis the daemon"),
        "the words after `--` did not reach the daemon: {}",
        f.daemon_calls()
    );

    // One word, shaped exactly like the command it is not, and still a prompt.
    let (code, out) = f.run_status(&["--", "whereis"]);
    assert_eq!(code, Some(0), "one word after `--` was refused: {out}");
    assert!(
        f.daemon_calls().contains("--prompt whereis"),
        "it did not reach the daemon: {}",
        f.daemon_calls()
    );

    // And `--` with nothing after it asks for a prompt and starts nothing.
    let (code, out) = f.run_status(&["--"]);
    assert_ne!(code, Some(0), "an empty prompt was taken as a start: {out}");
    assert!(
        out.contains("asks for a prompt"),
        "the refusal does not say what was missing: {out}"
    );
}

/// A flag before the prompt is still parsed and the words after it are still the prompt — the rule
/// is about the first word of the prompt, not of the command line.
#[test]
fn a_flag_before_the_prompt_leaves_the_prompt_alone() {
    let f = Fixture::new("flag-then-prompt", &the_real_list());
    let (code, out) = f.run_status(&["-v", "whereis the daemon"]);
    assert_eq!(code, Some(0), "a prompt after a flag was refused: {out}");
    assert!(
        f.daemon_calls().contains("--prompt whereis the daemon"),
        "the prompt did not reach the daemon: {}",
        f.daemon_calls()
    );
}
