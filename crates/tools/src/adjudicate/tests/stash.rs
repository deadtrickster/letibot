//! R475: one `git stash` list, shared by every worktree of one repository.
//!
//! Git files no owner on a stash entry, and `refs/stash` lives in the repository's COMMON git
//! directory, so two package sessions of one repository take from the same stack: on 2026-12-09
//! one session's `git stash pop` took and dropped an entry another session had pushed in its own
//! worktree, and the work survived only because a patch copy of it existed. The rule is a stamp
//! (`git stash push -m "<session id>: …"`) and a refusal of any op that would take, or clear, an
//! entry stamped as somebody else's - while `list` and `show` stay free.
//!
//! The whole rule is tested here, one theme: the reading of the reflog, the reading of a
//! command's words, and the ladder rung that turns those two into a refusal. A fixture repository
//! is built with git itself in a temp directory, so nothing here touches a real repository's
//! stash.

use super::*;

use std::path::{Path, PathBuf};

use crate::stash::{self, Effect, Message, Repo, Which};

// ------------------------------------------------------------------ fixtures

/// The git of a fixture: isolated from whoever's global config and identity this test runs under.
fn git(dir: &Path, args: &[&str]) {
    let out = crate::testing::git(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// One repository and two package worktrees of it, in the shape
/// [`crate::lifecycle::is_package_worktree`] recognises: `<base>/repo`, and
/// `<base>/gc/<box>/s-<owner>/wt/<package>` - so the trees are two sessions' (`s-aaa` and
/// `s-bbb`) and every one of them shares one `refs/stash`.
struct Pair {
    /// The main checkout: the same repository, and not a package worktree.
    repo: PathBuf,
    /// Session `s-aaa`'s tree - the workspace of the gate under test.
    a: PathBuf,
    /// Session `s-bbb`'s tree.
    b: PathBuf,
}

impl Pair {
    fn new(name: &str) -> Pair {
        let base =
            std::env::temp_dir().join(format!("letibot-stash-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        // Canonical, because a Mac's temp dir is a symlink and the refusal quotes paths back.
        let base = base.canonicalize().unwrap_or(base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "one\n").expect("write a.txt");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "first"]);
        let a = base.join("gc/lab2x1/s-aaa/wt/alpha");
        let b = base.join("gc/lab2x1/s-bbb/wt/beta");
        for (dir, branch) in [(&a, "pk-aaa"), (&b, "pk-bbb")] {
            std::fs::create_dir_all(dir.parent().expect("wt parent")).expect("mkdir wt");
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    &dir.to_string_lossy(),
                ],
            );
        }
        Pair { repo, a, b }
    }

    /// An entry `s-bbb` pushed from its own tree, stamped the way the rule asks for. A tracked
    /// file must be modified for git to leave an entry at all.
    fn b_pushes(&self, message: &str) {
        std::fs::write(self.b.join("a.txt"), "bbb's work\n").expect("write b");
        git(&self.b, &["stash", "push", "-m", message]);
    }

    /// An entry `s-aaa` pushed from its own tree.
    fn a_pushes(&self, message: &str) {
        std::fs::write(self.a.join("a.txt"), "aaa's work\n").expect("write a");
        git(&self.a, &["stash", "push", "-m", message]);
    }
}

/// The gate for a package session: `s-aaa`, seated in `pair.a`.
fn gate_at(workspace: &Path, session: &str, mode: crate::mode::Mode) -> AdjudicatedGate {
    let mut env = pinned();
    env.workspace = Some(workspace.to_string_lossy().into_owned());
    AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_identity(session, "agent")
        .with_surroundings(env)
        .with_mode(mode)
}

/// A `bash` call run from `workspace`, as the tool hands it to the gate: the arguments are the
/// tool's own, and the gate reads only `command` out of them.
fn bash_in<'a>(workspace: &'a Path, args: &'a Value) -> GateCall<'a> {
    GateCall {
        workspace: workspace.to_str().expect("utf-8 workspace"),
        ..bash(args)
    }
}

// ------------------------------------------------------- the list, as git leaves it

/// The reflog file holds EXACTLY the live entries, oldest first, so the last line is
/// `stash@{0}` - and a `drop` DELETES a line rather than appending one. Both facts are what the
/// rule reads the list from a file for, and both are measured here rather than assumed.
#[test]
fn the_reflog_holds_the_live_list_with_stash_zero_last_written() {
    let pair = Pair::new("reflog");
    assert_eq!(
        stash::entries(&pair.a).expect("no entries yet"),
        Vec::<String>::new()
    );

    pair.a_pushes("s-aaa: one");
    pair.a_pushes("s-aaa: two");
    pair.b_pushes("s-bbb: three");
    let list = stash::entries(&pair.a).expect("read the list");
    assert_eq!(
        list.iter().map(|m| stash::owner(m)).collect::<Vec<_>>(),
        vec![Some("s-bbb"), Some("s-aaa"), Some("s-aaa")],
        "`stash@{{0}}` is the newest: {list:?}"
    );

    // Drop the middle entry the way its owner would; the survivors keep their relative order.
    git(&pair.b, &["stash", "drop", "stash@{0}"]);
    let after = stash::entries(&pair.a).expect("re-read");
    assert_eq!(after.len(), 2, "{after:?}");
    assert_eq!(stash::owner(&after[0]), Some("s-aaa"));
    assert_eq!(stash::owner(&after[1]), Some("s-aaa"));
}

/// The stash of a worktree IS the repository's: an entry pushed in one tree is on the other's
/// list, and both trees resolve to one shared git directory. This is the whole hazard.
#[test]
fn an_entry_pushed_in_one_worktree_is_on_the_other_list() {
    let pair = Pair::new("shared");
    pair.b_pushes("s-bbb: wip");
    let from_a = stash::entries(&pair.a).expect("read from aaa's tree");
    assert_eq!(from_a.len(), 1, "the list is shared: {from_a:?}");
    assert_eq!(stash::owner(&from_a[0]), Some("s-bbb"));
    assert_eq!(
        stash::entries(&pair.repo).expect("read from the main checkout"),
        from_a
    );
}

/// git files `git stash push -m "X"` in the reflog as `On <branch>: X` and an unstamped push as
/// `WIP on <branch>: <sha> <subject>`; a ref name cannot hold a `:`, so the first `": "` is
/// exactly the seam. Past it, an owner is one token: an id, or nobody.
#[test]
fn an_owner_is_the_id_git_left_after_its_own_part() {
    assert_eq!(stash::owner("On master: s-1796: wip").unwrap(), "s-1796");
    assert_eq!(
        stash::owner("On pk/1/thing: s-1796: wip").unwrap(),
        "s-1796"
    );
    // No stamp: git's own words, and a plain message, name nobody.
    assert_eq!(stash::owner("WIP on main: 1a2b3c4 the subject"), None);
    assert_eq!(stash::owner("On master: reformat the parser"), None);
    assert_eq!(
        stash::owner("On master: s"),
        None,
        "one letter is not an id"
    );
    // A message that names a session that is not the pusher is still that session's stamp: the
    // rule's refusal for this is the push, not the take.
    assert_eq!(stash::owner("On master: s-bbb: borrowed").unwrap(), "s-bbb");
}

/// A stamp counts for the session it names and for nobody else - and a prefix of an id is not
/// that id.
#[test]
fn a_stamp_counts_only_for_the_session_it_names() {
    assert!(stash::stamped_by("s-aaa: wip", "s-aaa"));
    assert!(
        !stash::stamped_by("s-aaa-b: wip", "s-aaa"),
        "a different id"
    );
    assert!(!stash::stamped_by("s-aa: wip", "s-aaa"), "a shorter one");
    assert!(
        !stash::stamped_by("s-aaa:wip", "s-aaa"),
        "no space is not the seam the rule reads"
    );
    assert!(!stash::stamped_by("wip", "s-aaa"));
    assert!(!stash::stamped_by("s-aaa: wip", ""), "no id, no stamp");
}

// -------------------------------------------------- a command's words, as the rule reads them

/// What each spelling of a `git stash` command does, and which tree it runs in. The op shapes are
/// what every refusal below is built from.
#[test]
fn the_words_say_what_the_op_does_and_where_it_runs() {
    let pair = Pair::new("words");
    let at = |cmd: &str, ws: &Path| stash::ops(cmd, ws.to_str().unwrap(), None);

    let one = at("git stash pop", &pair.a);
    assert_eq!(one.len(), 1, "{one:?}");
    assert_eq!(one[0].effect, Effect::Take(Which::Newest));
    assert_eq!(one[0].repo, Repo::At(pair.a.clone()));

    assert_eq!(
        at("git stash", &pair.a)[0].effect,
        Effect::Push(Message::Absent)
    );
    assert_eq!(
        at("git stash -u", &pair.a)[0].effect,
        Effect::Push(Message::Absent),
        "a flag first is still the bare push everybody types"
    );
    assert_eq!(
        at("git stash push -m \"s-aaa: wip\"", &pair.a)[0].effect,
        Effect::Push(Message::Literal("s-aaa: wip".into()))
    );
    assert_eq!(
        at("git stash push --message=\"s-aaa: wip\"", &pair.a)[0].effect,
        Effect::Push(Message::Literal("s-aaa: wip".into()))
    );
    assert_eq!(
        at("git stash save \"s-aaa: wip\"", &pair.a)[0].effect,
        Effect::Push(Message::Literal("s-aaa: wip".into())),
        "`save` names its message positionally"
    );
    assert_eq!(
        at("git stash push -m \"$MSG\"", &pair.a)[0].effect,
        Effect::Push(Message::Unreadable)
    );
    assert_eq!(at("git stash clear", &pair.a)[0].effect, Effect::Clear);
    assert_eq!(
        at("git stash drop 'stash@{1}'", &pair.a)[0].effect,
        Effect::Take(Which::At(1))
    );
    assert_eq!(
        at("git stash apply @{2}", &pair.a)[0].effect,
        Effect::Take(Which::At(2))
    );
    assert_eq!(
        at("git stash branch wip stash@{1}", &pair.a)[0].effect,
        Effect::Take(Which::At(1)),
        "`branch` names the NEW branch first and the entry it would drop second"
    );
    assert_eq!(
        at("git stash branch wip", &pair.a)[0].effect,
        Effect::Take(Which::Newest),
        "no entry named is git's own `stash@{{0}}`"
    );
    assert_eq!(
        at("git stash pop stash@{yesterday}", &pair.a)[0].effect,
        Effect::Take(Which::Unreadable),
        "a date is not an index this can check"
    );
    assert_eq!(
        at("git stash pop \"$ENTRY\"", &pair.a)[0].effect,
        Effect::Take(Which::Unreadable)
    );

    // Reading is not taking.
    for cmd in [
        "git stash list",
        "git stash show -p stash@{0}",
        "git stash list && git stash show stash@{1}",
    ] {
        assert!(
            at(cmd, &pair.a).iter().all(|op| op.effect == Effect::Read),
            "{cmd} reads: {:?}",
            at(cmd, &pair.a)
        );
    }

    // A stage of a command runs where the stages before it left it, and `git -C` runs there for
    // one stage only: the two trees are not one repository's rules.
    let line = at(
        &format!(
            "cd {} && git stash drop 'stash@{1}' && cd {} && git stash pop",
            pair.b.to_string_lossy(),
            pair.a.to_string_lossy()
        ),
        &pair.repo,
    );
    assert_eq!(line.len(), 2, "{line:?}");
    assert_eq!(line[0].repo, Repo::At(pair.b.clone()), "{line:?}");
    assert_eq!(line[1].repo, Repo::At(pair.a.clone()), "{line:?}");
    assert_eq!(
        at(
            &format!("git -C {} stash clear", pair.b.to_string_lossy()),
            &pair.a
        )[0]
        .repo,
        Repo::At(pair.b.clone())
    );
    assert_eq!(
        at(
            &format!("cd {} && git status", pair.a.to_string_lossy()),
            &pair.a
        )
        .len(),
        0,
        "not a stash op at all"
    );

    // A directory this cannot read is not the session's own directory assumed.
    assert_eq!(
        at("cd \"$D\" && git stash pop", &pair.a)[0].repo,
        Repo::Unreadable
    );
    assert_eq!(
        at("git -C \"$D\" stash clear", &pair.a)[0].repo,
        Repo::Unreadable
    );
    // A `cd` out of any repository: git has nothing to stash, and there is nothing to judge.
    assert_eq!(at("cd /tmp && git stash pop", &pair.a)[0].repo, Repo::None);
}

// --------------------------------------------------------------- the rule itself

/// THE INCIDENT. `s-bbb` pushed an entry in its own worktree; `s-aaa`'s plain `git stash pop`
/// would take it and drop it. Refused, and the refusal names the owner and why.
#[test]
fn a_pop_of_another_sessions_entry_names_its_owner() {
    let pair = Pair::new("incident");
    pair.b_pushes("s-bbb: the parser rewrite, do not lose");
    let why = stash::refusal("git stash pop", pair.a.to_str().unwrap(), "s-aaa", None)
        .expect("another session's entry is not this one's to take");
    assert!(why.contains("s-bbb"), "{why}");
    assert!(
        why.contains("the parser rewrite, do not lose"),
        "the entry itself is quoted back: {why}"
    );
    assert!(why.contains("shared"), "{why}");
    assert!(why.contains("stash@{"), "the way out is named: {why}");
}

/// The same pop, one stage later, is the same refusal: `git stash list && git stash pop` takes
/// the entry the list showed, and the list is the other session's.
#[test]
fn a_pop_after_a_list_is_still_a_pop() {
    let pair = Pair::new("chained");
    pair.b_pushes("s-bbb: wip");
    assert!(
        stash::refusal(
            "git stash list && git stash pop",
            pair.a.to_str().unwrap(),
            "s-aaa",
            None
        )
        .is_some()
    );
}

/// The same command, with the entry it names being this session's own, is the session's work: no
/// refusal, and no card.
#[test]
fn a_session_takes_its_own_entry() {
    let pair = Pair::new("own");
    pair.a_pushes("s-aaa: half-finished gate");
    assert_eq!(
        stash::owner(&stash::entries(&pair.a).expect("list")[0]),
        Some("s-aaa")
    );
    for cmd in [
        "git stash pop",
        "git stash pop stash@{0}",
        "git stash apply stash@{0}",
        "git stash drop stash@{0}",
        "git stash branch wip stash@{0}",
    ] {
        assert_eq!(
            stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None),
            None,
            "{cmd} takes this session's own entry"
        );
    }
}

/// Reading the list is free even when another session's entry is on it - a session that cannot
/// see the list cannot find its own entry, and reading destroys nothing.
#[test]
fn reading_the_list_is_free() {
    let pair = Pair::new("read");
    pair.b_pushes("s-bbb: wip");
    for cmd in [
        "git stash list",
        "git stash list --all",
        "git stash show -p stash@{0}",
        "git stash show --stat",
        "git stash list | cat",
    ] {
        assert_eq!(
            stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None),
            None,
            "{cmd} reads only"
        );
    }
}

/// A push with no stamp would leave an entry nobody can claim - which is how the incident's work
/// would be lost in the other direction. So the stamp is required, with the spelling to type.
#[test]
fn a_push_with_no_stamp_would_leave_an_entry_nobody_owns() {
    let pair = Pair::new("nostamp");
    for cmd in [
        "git stash",
        "git stash push",
        "git stash push -u",
        "git stash save \"half a gate\"",
        "git stash push -m \"$MSG\"",
    ] {
        let why = stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None)
            .expect("{cmd} would leave an entry nobody can claim");
        assert!(why.contains("s-aaa: "), "the spelling to type: {why}");
    }
    // Stamped, in either spelling, is this session's own entry: free.
    for cmd in [
        "git stash push -m \"s-aaa: half a gate\"",
        "git stash push -m\"s-aaa: half a gate\"",
        "git stash push --message=\"s-aaa: half a gate\"",
        "git stash save \"s-aaa: half a gate\"",
        "git stash -u push -m \"s-aaa: half a gate\"",
    ] {
        assert_eq!(
            stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None),
            None,
            "{cmd}"
        );
    }
}

/// Stamping an entry as ANOTHER session is not a stamp: it plants a claim on somebody else's
/// work, and the next session's `pop` of it would look authorised.
#[test]
fn a_push_stamped_as_another_session_is_not_a_stamp() {
    let pair = Pair::new("borrowed");
    let why = stash::refusal(
        "git stash push -m \"s-bbb: borrowed\"",
        pair.a.to_str().unwrap(),
        "s-aaa",
        None,
    )
    .expect("only the pusher may stamp an entry");
    assert!(why.contains("s-bbb"), "{why}");
    assert!(why.contains("s-aaa: "), "{why}");
}

/// `clear` drops every entry on the shared list, so it is judged by the worst thing on it: one
/// entry that is not this session's is enough to refuse it, and the refusal says whose.
#[test]
fn clear_would_drop_another_sessions_entry() {
    let pair = Pair::new("clear");
    pair.a_pushes("s-aaa: mine");
    pair.b_pushes("s-bbb: theirs");
    let why = stash::refusal("git stash clear", pair.a.to_str().unwrap(), "s-aaa", None)
        .expect("one foreign entry is enough");
    assert!(why.contains("s-bbb"), "{why}");
    // Only this session's own entries: its own list to clear.
    git(&pair.b, &["stash", "drop", "stash@{0}"]);
    assert_eq!(
        stash::refusal("git stash clear", pair.a.to_str().unwrap(), "s-aaa", None),
        None
    );
    // An empty list has nothing of anybody's.
    git(&pair.a, &["stash", "clear"]);
    assert_eq!(
        stash::refusal("git stash clear", pair.a.to_str().unwrap(), "s-aaa", None),
        None
    );
}

/// An index past the end of the list touches nothing - git's own refusal, not this rule's.
#[test]
fn an_index_past_the_end_takes_nobody() {
    let pair = Pair::new("past");
    assert_eq!(
        stash::refusal(
            "git stash pop stash@{7}",
            pair.a.to_str().unwrap(),
            "s-aaa",
            None
        ),
        None,
        "an empty list has no owner to violate"
    );
    pair.b_pushes("s-bbb: wip");
    assert_eq!(
        stash::refusal(
            "git stash drop stash@{7}",
            pair.a.to_str().unwrap(),
            "s-aaa",
            None
        ),
        None
    );
}

/// An entry the grammar cannot name is not assumed to be this session's: the refusal says how to
/// spell it. The same for a tree the grammar cannot name - the list is per repository, so the
/// repository is what makes the judgement possible.
#[test]
fn an_unreadable_entry_or_tree_is_not_assumed() {
    let pair = Pair::new("unreadable");
    pair.b_pushes("s-bbb: wip");
    for cmd in [
        "git stash pop \"$ENTRY\"",
        "git stash pop stash@{yesterday}",
        "git stash pop $(git stash list | head -1 | cut -d: -f1)",
    ] {
        let why = stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None)
            .expect("{cmd} names an entry nobody can check");
        assert!(why.contains("stash@{"), "the way out is the index: {why}");
    }
    for cmd in [
        "cd \"$D\" && git stash pop",
        "git -C \"$D\" stash clear",
        "git --git-dir \"$GD\" stash pop",
    ] {
        let why = stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None)
            .expect("{cmd} runs in a tree nobody can name");
        assert!(why.contains("directory"), "{why}");
    }
}

/// A session whose own tree is NOT a package worktree is outside the rule: a person's own
/// checkout, or a plain clone, has one `git stash` and it is theirs. The incident's command is
/// admitted there, and so is one whose directory the grammar cannot read - the rule has no claim
/// to make a refusal from.
#[test]
fn a_session_outside_a_package_worktree_is_unruled() {
    let pair = Pair::new("unruled");
    pair.b_pushes("s-bbb: wip");
    for cmd in [
        "git stash pop",
        "git stash",
        "git stash clear",
        "cd \"$D\" && git stash pop",
    ] {
        assert_eq!(
            stash::refusal(cmd, pair.repo.to_str().unwrap(), "s-aaa", None),
            None,
            "{cmd} in the main checkout is the session's own business"
        );
    }
    // And a directory that is no repository at all.
    assert_eq!(stash::refusal("git stash pop", "/tmp", "s-aaa", None), None);
}

/// The rule follows the STASH, not the directory: a package session that reaches its own
/// repository from the main checkout, or from a sibling tree, is reaching the same shared list -
/// which is exactly how the incident's entry could be taken from anywhere in the repository.
#[test]
fn the_same_repository_from_another_tree_is_the_same_list() {
    let pair = Pair::new("same-repo");
    pair.b_pushes("s-bbb: wip");
    for cmd in [
        &format!("cd {} && git stash pop", pair.repo.to_string_lossy()),
        &format!("git -C {} stash pop", pair.b.to_string_lossy()),
    ] {
        let why = stash::refusal(cmd, pair.a.to_str().unwrap(), "s-aaa", None)
            .expect("the same shared list, reached from another directory");
        assert!(why.contains("s-bbb"), "{why}");
    }
    // Another repository is not this rule's: a different shared list, a different set of sessions.
    let other =
        std::env::temp_dir().join(format!("letibot-stash-{}-other-repo", std::process::id()));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).expect("mkdir other");
    git(&other, &["init", "-q"]);
    std::fs::write(other.join("a.txt"), "one\n").expect("write");
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "first"]);
    std::fs::write(other.join("a.txt"), "two\n").expect("write");
    git(
        &other,
        &["stash", "push", "-m", "s-bbb: another repository"],
    );
    assert_eq!(
        stash::refusal(
            &format!("cd {} && git stash pop", other.to_string_lossy()),
            pair.a.to_str().unwrap(),
            "s-aaa",
            None
        ),
        None,
        "not the repository this session is a package of"
    );
}

// ------------------------------------------------------------------- the ladder

/// The refusal is the LADDER's, not a suggestion: `boundary:stash`, before the mode has a say, so
/// a point that admits everything still refuses - and no adjudicator is consulted, because no
/// answer about this session's permissions reaches another session's work.
#[test]
fn the_ladder_refuses_a_pop_of_another_sessions_entry_even_at_allow_all() {
    let pair = Pair::new("ladder-foreign");
    pair.b_pushes("s-bbb: wip");
    let mut g = gate_at(&pair.a, "s-aaa", crate::mode::Mode::ALLOW_ALL);
    let d = g.admit(&bash_in(&pair.a, &json!({"command": "git stash pop"})));
    assert!(!matches!(d, GateDecision::Admit), "{d:?}");
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("boundary:stash"),
        "{:?}",
        g.log.last().map(|r| r.decision.by.clone())
    );
    assert!(
        g.log.last().unwrap().decision.basis.contains("s-bbb"),
        "the owner is named to the model: {:?}",
        g.log.last().unwrap().decision.basis
    );
}

/// The same rule at the everyday mode: a package session's `git stash pop` of another session's
/// entry is refused the same way, and no model is asked.
#[test]
fn the_ladder_refuses_it_at_automode_too() {
    let pair = Pair::new("ladder-auto");
    pair.b_pushes("s-bbb: wip");
    let mut g = gate_at(&pair.a, "s-aaa", crate::mode::Mode::AUTO);
    let d = g.admit(&bash_in(&pair.a, &json!({"command": "git stash pop"})));
    assert!(!matches!(d, GateDecision::Admit), "{d:?}");
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("boundary:stash"),
        "the base decides this call `gate:owned` - it runs inside the session's own tree, and the \
         entry it takes belongs to a tree that is not"
    );
}

/// The pop of this session's OWN entry is not this rule's business at all: the ladder goes on to
/// whatever the mode says, and at a point that admits everything it is admitted.
#[test]
fn the_ladder_admits_a_pop_of_this_sessions_own_entry() {
    let pair = Pair::new("ladder-own");
    pair.a_pushes("s-aaa: half a gate");
    let mut g = gate_at(&pair.a, "s-aaa", crate::mode::Mode::ALLOW_ALL);
    let d = g.admit(&bash_in(
        &pair.a,
        &json!({"command": "git stash pop stash@{0}"}),
    ));
    assert!(matches!(d, GateDecision::Admit), "{d:?}");
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("boundary:stash")
    );
}

/// `git stash list` is admitted at every mode, whatever is on the list.
#[test]
fn the_ladder_admits_the_list() {
    let pair = Pair::new("ladder-list");
    pair.b_pushes("s-bbb: wip");
    for mode in [crate::mode::Mode::AUTO, crate::mode::Mode::ALLOW_ALL] {
        let mut g = gate_at(&pair.a, "s-aaa", mode);
        let d = g.admit(&bash_in(&pair.a, &json!({"command": "git stash list"})));
        assert!(matches!(d, GateDecision::Admit), "{mode:?}: {d:?}");
    }
}

/// A bare `git stash` in a package worktree is refused by the ladder too - and the tell the model
/// gets carries the spelling that would be allowed.
#[test]
fn the_ladder_refuses_an_unstamped_push_and_says_how_to_spell_it() {
    let pair = Pair::new("ladder-push");
    let mut g = gate_at(&pair.a, "s-aaa", crate::mode::Mode::ALLOW_ALL);
    let d = g.admit(&bash_in(&pair.a, &json!({"command": "git stash"})));
    assert!(!matches!(d, GateDecision::Admit), "{d:?}");
    assert_eq!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("boundary:stash")
    );
    let basis = &g.log.last().unwrap().decision.basis;
    assert!(basis.contains("git stash push -m \"s-aaa: "), "{basis}");
}

/// A session whose commands run on ANOTHER machine is not judged by this box's filesystem: the
/// stash list the rule would read is not the one the command touches.
#[test]
fn a_session_placed_elsewhere_is_not_judged_by_this_box() {
    let pair = Pair::new("ladder-placed");
    pair.b_pushes("s-bbb: wip");
    let mut env = pinned();
    env.workspace = Some(pair.a.to_string_lossy().into_owned());
    let mut g = AdjudicatedGate::new(Box::new(NoAdjudicator))
        .with_identity("s-aaa", "agent")
        .with_surroundings(env)
        .with_host_label(Some("xmg over ssh".into()))
        .with_mode(crate::mode::Mode::ALLOW_ALL);
    let d = g.admit(&bash_in(&pair.a, &json!({"command": "git stash pop"})));
    assert!(matches!(d, GateDecision::Admit), "{d:?}");
    assert_ne!(
        g.log.last().map(|r| r.decision.by.as_str()),
        Some("boundary:stash"),
        "the rule read a filesystem the command will not touch"
    );
}

/// A session working in a tree that is not a package worktree is left alone by the ladder, even
/// at the strictest mode that still seats the tool.
#[test]
fn the_ladder_leaves_a_tree_that_is_not_a_package_worktree_alone() {
    let pair = Pair::new("ladder-unruled");
    pair.b_pushes("s-bbb: wip");
    let mut g = gate_at(&pair.repo, "s-aaa", crate::mode::Mode::ALLOW_ALL);
    let d = g.admit(&bash_in(&pair.repo, &json!({"command": "git stash pop"})));
    assert!(matches!(d, GateDecision::Admit), "{d:?}");
}
