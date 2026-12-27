//! The file tools obey the perimeter the shell's view draws: a denied path is refused to `read`,
//! `write`, `edit`, `grep` and `glob` in the boundary's words, naming the `[boundary]` key, and a
//! session reaches only its own `sessions/<id>/` in the store. Homes are temp dirs, secrets fake.

use std::path::{Path, PathBuf};

use letibot_tools::backend::HostBackend;
use letibot_tools::exec::boundary::{self, BoundaryConfig, Entry, Origin};
use letibot_tools::exec::confine::{HomeView, ViewSpec};
use letibot_tools::exec::fence::FileFence;
use letibot_tools::exec::seat::{self, Level};
use letibot_tools::mode::Mode;
use letibot_tools::testing::{Harness, harness_over};
use letibot_transcript::ToolOutcome;

/// A fake operator home with the real store's shape: `sessions.db` at the top, one folder per
/// session, a fake key, and a project beside it.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let root = letibot_testenv::temp_dir()
            .join(format!("letibot-filefence-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let f = Fixture { root };
        let store = f.store();
        std::fs::create_dir_all(store.join("sessions/s-1/plugins")).expect("own session");
        std::fs::create_dir_all(store.join("sessions/s-2/plugins")).expect("another session");
        std::fs::write(store.join("sessions.db"), "not a real store\n").expect("the store file");
        std::fs::create_dir_all(store.join("logs")).expect("logs");
        std::fs::write(store.join("logs/a.jsonl"), "a log line\n").expect("a log");
        std::fs::write(store.join("room-h.token"), "secret\n").expect("a token");
        std::fs::write(store.join("sessions/s-1/plugins/x.toml"), "own plugin\n").expect("plugin");
        std::fs::write(
            store.join("sessions/s-2/plugins/other.toml"),
            "another session's plugin\n",
        )
        .expect("plugin");
        std::fs::create_dir_all(f.home().join(".ssh")).expect("a fake store");
        std::fs::write(f.home().join(".ssh/id_rsa"), "fake-key\n").expect("a fake key");
        std::fs::create_dir_all(f.project()).expect("a project");
        std::fs::write(f.project().join("main.rs"), "fn main() {}\n").expect("a source file");
        f
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn home(&self) -> PathBuf {
        self.root.join("operator")
    }

    /// `$XDG_DATA_HOME`-shaped: the box's store under the fixture home, so the seat's own masked
    /// list and this fence name the same directory.
    fn store(&self) -> PathBuf {
        self.home().join(".local/share/letibot")
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    /// The view a wide seat measures: the machine at its own paths, the stores masked.
    fn view(&self) -> ViewSpec {
        ViewSpec::project_only(self.project())
            .with_home(HomeView::Dir(self.home()))
            .wide()
    }

    fn seat(&self) -> seat::SeatView {
        seat::seat_for_level(
            Level::Wide,
            &Mode::WRITES_ALLOWED,
            "this machine",
            &[] as &[&str],
            &self.home(),
            None,
        )
    }

    /// A session over a backend rooted at `/` like a `leticode` seat's, fenced with its own seat.
    fn harness(&self) -> Harness {
        let backend = HostBackend::writable("/")
            .expect("a whole-host backend")
            .with_cwd(self.project())
            .expect("the workspace")
            .with_home(self.home())
            .with_file_fence(
                FileFence::of(&self.seat(), &self.view()).owning(&self.store(), "s-1"),
            );
        harness_over(Box::new(backend), self.project(), self.root.join("notes"))
    }
}

fn refused(r: &letibot_tools::result::ToolResult) -> String {
    match &r.outcome {
        ToolOutcome::Failed { reason } => reason.clone(),
        other => panic!("expected a failure, got {other:?}\n{}", r.render()),
    }
}

/// The central case: the store is the daemon's and every session's, so a file tool
/// reaches `sessions/<id>/` and nothing else of it - by the same words a command gets.
#[test]
fn read_write_edit_grep_and_glob_refuse_the_store_outside_the_sessions_own_folder() {
    let f = Fixture::new("store");
    let mut h = f.harness();

    let store = f.store();
    let for_other = store.join("sessions/s-2/plugins/other.toml");
    let db = store.join("sessions.db");
    let token = store.join("room-h.token");

    // The store's data reads and never writes; a token does neither.
    for data in [&db, &store.join("logs/a.jsonl")] {
        let r = h.call("read", &format!(r#"{{"path":"{}"}}"#, data.display()));
        assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    }
    let r = h.call(
        "grep",
        &format!(
            r#"{{"pattern":"log line","path":"{}"}}"#,
            store.join("logs").display()
        ),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let why = refused(&h.call(
        "write",
        &format!(r#"{{"path":"{}","content":"x"}}"#, db.display()),
    ));
    assert!(why.contains("the letibot store"), "{why}");

    for tool in [
        format!(r#"{{"path":"{}"}}"#, token.display()),
        format!(r#"{{"path":"{}"}}"#, for_other.display()),
    ] {
        let why = refused(&h.call("read", &tool));
        assert!(why.contains("the letibot store"), "{why}");
        assert!(
            why.contains(&format!("{}", store.join("sessions/s-1").display())),
            "the refusal names the folder the session does have: {why}"
        );
        assert!(why.contains("never-grant"), "and no key grants it: {why}");
    }
    let why = refused(&h.call(
        "write",
        &format!(
            r#"{{"path":"{}","content":"x"}}"#,
            store.join("sessions/s-2/plugins/mine.toml").display()
        ),
    ));
    assert!(why.contains("the letibot store"), "{why}");
    let why = refused(&h.call(
        "edit",
        &format!(
            r#"{{"path":"{}","old_string":"another","new_string":"x"}}"#,
            for_other.display()
        ),
    ));
    assert!(why.contains("the letibot store"), "{why}");
    let why = refused(&h.call(
        "grep",
        &format!(r#"{{"pattern":"plugin","path":"{}"}}"#, store.display()),
    ));
    assert!(why.contains("the letibot store"), "{why}");
    assert!(
        !why.contains("no directory"),
        "a fenced path is denied, never reported absent: {why}"
    );
    let why = refused(&h.call(
        "glob",
        &format!(r#"{{"pattern":"**/*.toml","path":"{}"}}"#, store.display()),
    ));
    assert!(why.contains("the letibot store"), "{why}");

    // And the session's own folder in it is reachable, read and written: that is where its
    // plugins live, and the writer of a session's own layer is the session.
    let own = store.join("sessions/s-1/plugins");
    let r = h.call(
        "read",
        &format!(r#"{{"path":"{}"}}"#, own.join("x.toml").display()),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(r.render().contains("own plugin"), "{}", r.render());
    let r = h.call(
        "write",
        &format!(
            r#"{{"path":"{}","content":"a layer\n"}}"#,
            own.join("new.toml").display()
        ),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert_eq!(
        std::fs::read_to_string(own.join("new.toml")).unwrap_or_default(),
        "a layer\n",
        "the write landed, read off the disk rather than off the tool's opinion"
    );

    // The workspace is untouched by the fence: a file tool's ordinary work is not a refusal.
    let r = h.call("read", r#"{"path":"main.rs"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let _ = std::fs::remove_dir_all(f.root());
}

/// Item 4's second half: a tool's refusal names the key that would change it - `[boundary] hide`
/// with the file and line that wrote it, or the fact that no key reaches a credential store.
#[test]
fn a_tool_refusal_names_its_boundary_key() {
    let f = Fixture::new("key");
    let dir = f.root().join("cfg");
    std::fs::create_dir_all(&dir).expect("a config dir");
    let file = dir.join("leticode.toml");
    std::fs::write(
        &file,
        "# the operator's\n[boundary]\nhide = [\"/opt/tools\"]\n",
    )
    .expect("a config");
    let cfg = BoundaryConfig {
        hide: vec![Entry {
            value: "/opt/tools".into(),
            from: Origin {
                file: file.clone(),
                line: 3,
                user: true,
            },
        }],
        ..Default::default()
    };
    let resolved = boundary::resolve(&cfg, &f.home()).expect("resolves");
    let seat = boundary::apply(f.seat(), &resolved);
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(f.project())
        .expect("the workspace")
        .with_home(f.home())
        .with_file_fence(FileFence::of(&seat, &f.view()));
    let mut h = harness_over(Box::new(backend), f.project(), f.root().join("notes"));

    let why = refused(&h.call("read", r#"{"path":"/opt/tools/run.sh"}"#));
    assert!(
        why.contains("`[boundary] hide`") && why.contains(&format!("{}:3", file.display())),
        "a hidden path names the key and where it was written: {why}"
    );

    // A credential store is the other answer, and it is an answer: no key grants it.
    let key = f.home().join(".ssh/id_rsa");
    let why = refused(&h.call("read", &format!(r#"{{"path":"{}"}}"#, key.display())));
    assert!(why.contains("`~/.ssh` is never granted"), "{why}");
    assert!(!why.contains("grants_ro"), "no key is offered: {why}");
    let _ = std::fs::remove_dir_all(f.root());
}

/// A tight seat's file tools are its view: a path outside it is refused naming `grants_ro`, and a
/// write under a read-only grant names `grants_rw` — the operator's keys, by name.
#[test]
fn a_tight_seat_refuses_outside_its_view_naming_the_key() {
    let f = Fixture::new("tight");
    let grant = letibot_tools::exec::confine::Grant::ReadOnly {
        path: f.home().join(".cargo"),
        why: "the toolchain".into(),
    };
    std::fs::create_dir_all(f.home().join(".cargo/registry")).expect("a toolchain");
    let view = ViewSpec::project_only(f.project())
        .granting(grant.clone())
        .with_home(HomeView::Dir(f.root().join("throwaway")));
    let seat = seat::seat_view(
        &Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &f.home(),
    );
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(f.project())
        .expect("the workspace")
        .with_home(f.home())
        .with_file_fence(FileFence::of(&seat, &view));
    let mut h = harness_over(Box::new(backend), f.project(), f.root().join("notes"));

    let why = refused(&h.call(
        "read",
        &format!(r#"{{"path":"{}"}}"#, f.home().join("note.txt").display()),
    ));
    assert!(why.contains("`[boundary] grants_ro"), "{why}");
    let why = refused(&h.call(
        "glob",
        &format!(r#"{{"pattern":"**/*","path":"{}"}}"#, f.home().display()),
    ));
    assert!(why.contains("`[boundary] grants_ro"), "{why}");
    // Inside the view, and inside a grant, nothing is refused: a file under the read-only
    // toolchain grant reads like any other file the session may see.
    let r = h.call("read", r#"{"path":"main.rs"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    std::fs::write(f.home().join(".cargo/registry/a.txt"), "toolchain\n").expect("a file");
    let r = h.call(
        "read",
        &format!(
            r#"{{"path":"{}"}}"#,
            f.home().join(".cargo/registry/a.txt").display()
        ),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let why = refused(&h.call(
        "write",
        &format!(
            r#"{{"path":"{}","content":"x"}}"#,
            f.home().join(".cargo/registry/x").display()
        ),
    ));
    assert!(why.contains("`[boundary] grants_rw"), "{why}");
    let _ = std::fs::remove_dir_all(f.root());
}

/// A seat with no shell has no measured view, so its perimeter's own words are the view - and
/// the five file tools obey it through the same `FileFence::of` the measured arm uses. Nothing here
/// runs a command, so nothing needs a cgroup: the fence is the whole proof.
#[test]
fn a_seat_with_no_measured_view_is_fenced_from_its_own_perimeter() {
    let f = Fixture::new("noshell");
    let open = |s: seat::SeatView| {
        let view = ViewSpec::of_seat(f.project(), &s);
        let backend = HostBackend::writable("/")
            .expect("a whole-host backend")
            .with_cwd(f.project())
            .expect("the workspace")
            .with_home(f.home())
            .with_file_fence(FileFence::of(&s, &view).owning(&f.store(), "s-1"));
        harness_over(Box::new(backend), f.project(), f.root().join("notes"))
    };
    let mut wide = open(f.seat());

    // A credential store and letibot's own store are refused, in a command's own words.
    let why = refused(&wide.call(
        "read",
        &format!(r#"{{"path":"{}"}}"#, f.home().join(".ssh/id_rsa").display()),
    ));
    assert!(why.contains("`~/.ssh` is never granted"), "{why}");
    let why = refused(&wide.call(
        "grep",
        &format!(r#"{{"pattern":"plugin","path":"{}"}}"#, f.store().display()),
    ));
    assert!(why.contains("the letibot store"), "{why}");
    assert!(
        !why.contains("no directory"),
        "a fenced path is denied, never reported absent: {why}"
    );
    // And the machine the wide level does reach is untouched.
    let r = wide.call("read", r#"{"path":"main.rs"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let note = f.project().join("mine.txt");
    let r = wide.call(
        "write",
        &format!(r#"{{"path":"{}","content":"x"}}"#, note.display()),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());

    // The same seat at the child level: its perimeter is the project and the toolchain, so what the
    // wide one read is refused here and the workspace is not.
    let tight = seat::seat_view(
        &Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &f.home(),
    );
    let mut tight = open(tight);
    let why = refused(&tight.call(
        "glob",
        &format!(r#"{{"pattern":"**/*","path":"{}"}}"#, f.home().display()),
    ));
    assert!(why.contains("`[boundary] grants_ro"), "{why}");
    let r = tight.call("read", r#"{"path":"main.rs"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let _ = std::fs::remove_dir_all(f.root());
}

/// What the flow rule calls a secret, a wide seat's file tools refuse to read: `cat` of the same
/// path is asked, and `read` has no card to show, so the fence is its only check.
#[test]
fn a_wide_seat_file_read_refuses_flow_rule_secrets() {
    let f = Fixture::new("flowsecret");
    let flowy = f.home().join(".config/flowy/token");
    let pem = f.project().join("deploy.pem");
    let stray = f.project().join("old/id_rsa");
    let claude = f.home().join(".claude/.credentials.json");
    // Masked in a child's view only, and still a secret to every seat's file tools.
    let rclone = f.home().join(".config/rclone/rclone.conf");
    for p in [&flowy, &pem, &stray, &claude, &rclone] {
        std::fs::create_dir_all(p.parent().expect("a parent")).expect("a dir");
        std::fs::write(p, "fake-secret\n").expect("a fake secret");
    }
    let fence = FileFence::of(&f.seat(), &f.view()).owning(&f.store(), "s-1");
    let mut h = f.harness();
    for p in [&flowy, &pem, &stray, &claude, &rclone] {
        assert!(
            fence.refusal(p, false).is_some(),
            "{} is a secret",
            p.display()
        );
        let r = h.call("read", &format!(r#"{{"path":"{}"}}"#, p.display()));
        assert!(
            !r.render().contains("fake-secret"),
            "{} was read: {}",
            p.display(),
            r.render()
        );
        refused(&r);
    }
    let why = refused(&h.call(
        "grep",
        &format!(
            r#"{{"pattern":"fake","path":"{}"}}"#,
            f.home().join(".config/flowy").display()
        ),
    ));
    assert!(why.contains("secret"), "{why}");
    // An ordinary file beside them still reads.
    let r = h.call("read", r#"{"path":"main.rs"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let _ = std::fs::remove_dir_all(f.root());
}

/// A card answered on a `bash` call widens the shell's view in that step, and the file tools' fence
/// is the same step: `read` of the tree `bash` was just let into must not be refused with the
/// boundary's own sentence. The fence is shared by every clone of a backend, which is what makes
/// one call on the backend's fence reach the harness's `read`.
#[test]
fn a_grant_answered_after_the_view_was_measured_widens_the_file_tools_in_the_same_step() {
    let f = Fixture::new("latergrant");
    let outside = f.root().join("leakidx-wt");
    std::fs::create_dir_all(outside.join("scripts")).expect("a tree the view does not hold");
    let script = outside.join("scripts/cert-archive.py");
    std::fs::write(&script, "print(1)\n").expect("a file in it");
    let outside = outside.canonicalize().expect("a real directory");
    let script = outside.join("scripts/cert-archive.py");

    let seat = seat::seat_view(
        &Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &f.home(),
    );
    let view = ViewSpec::of_seat(f.project(), &seat);
    let fence = FileFence::of(&seat, &view).owning(&f.store(), "s-1");
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(f.project())
        .expect("the workspace")
        .with_home(f.home())
        .with_file_fence(fence.clone());
    let mut h = harness_over(Box::new(backend), f.project(), f.root().join("notes"));

    // The tree is outside the view, so the file tools refuse it - the state before the card.
    let why = refused(&h.call("read", &format!(r#"{{"path":"{}"}}"#, script.display())));
    assert!(
        why.contains("not in this session's filesystem view"),
        "{why}"
    );

    // What `HostBackend::grant_into_view` does when the card is answered: the one call, in the
    // same step as the shell's own widening.
    fence.granting(&outside, true);

    let r = h.call("read", &format!(r#"{{"path":"{}"}}"#, script.display()));
    assert_eq!(
        r.outcome,
        ToolOutcome::Ok,
        "`read` of what `bash` was just granted is still outside the view: {}",
        r.render()
    );
    let made = outside.join("scripts/next.py");
    let r = h.call(
        "write",
        &format!(r#"{{"path":"{}","content":"x"}}"#, made.display()),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());

    // A read-only grant covers a read and refuses a write, and the masks have not moved.
    let ro = f.root().join("readonly-tree");
    std::fs::create_dir_all(&ro).expect("a tree");
    let ro = ro.canonicalize().expect("a real directory");
    std::fs::write(ro.join("x.txt"), "x\n").expect("a file");
    fence.granting(&ro, false);
    assert_eq!(fence.refusal(&ro.join("x.txt"), false), None);
    assert!(fence.refusal(&ro.join("x.txt"), true).is_some());
    assert!(
        fence
            .refusal(&f.home().join(".ssh/id_rsa"), false)
            .is_some(),
        "a mask is still a mask after a grant"
    );
    let _ = std::fs::remove_dir_all(f.root());
}

/// A tight seat's commands never mount the store, so its file tools may not read the store's data
/// either: only the session's own folder, or a store path a view root holds.
#[test]
fn tight_view_file_tools_must_not_read_store_data() {
    let f = Fixture::new("tightstore");
    std::fs::create_dir_all(f.store().join("panes")).expect("panes");
    std::fs::write(f.store().join("panes/p.log"), "a token in a pane\n").expect("a pane");
    let view =
        ViewSpec::project_only(f.project()).with_home(HomeView::Dir(f.root().join("throwaway")));
    let seat = seat::seat_view(
        &Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &f.home(),
    );
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(f.project())
        .expect("the workspace")
        .with_home(f.home())
        .with_file_fence(FileFence::of(&seat, &view).owning(&f.store(), "s-1"));
    let mut h = harness_over(Box::new(backend), f.project(), f.root().join("notes"));

    for data in [
        f.store().join("sessions.db"),
        f.store().join("logs/a.jsonl"),
    ] {
        refused(&h.call("read", &format!(r#"{{"path":"{}"}}"#, data.display())));
    }
    let r = h.call(
        "grep",
        &format!(
            r#"{{"pattern":"token","path":"{}"}}"#,
            f.store().join("panes").display()
        ),
    );
    assert!(!r.render().contains("a token in a pane"), "{}", r.render());
    refused(&r);
    // Its own folder is still its own.
    let r = h.call(
        "read",
        &format!(
            r#"{{"path":"{}"}}"#,
            f.store().join("sessions/s-1/plugins/x.toml").display()
        ),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let _ = std::fs::remove_dir_all(f.root());
}

/// Refused by the gate or by the fence: either way nothing ran.
fn stopped(r: &letibot_tools::result::ToolResult) {
    assert!(
        matches!(
            r.outcome,
            ToolOutcome::Failed { .. } | ToolOutcome::Denied { .. }
        ),
        "{}",
        r.render()
    );
}

fn git(dir: &Path, args: &[&str]) {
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
    assert!(o.status.success(), "{args:?}: {o:?}");
}

/// The shell view binds a worktree's hooks, config and other refs read-only inside the common dir
/// it grants read-write; the file tools hold the same line, through a symlink too. The wide seat's
/// `~/.gitconfig` is read-only the same way.
#[test]
fn write_cannot_reach_protected_git_paths() {
    let f = Fixture::new("gitprot");
    let repo = f.root().join("repo");
    let wt = f.root().join("wt");
    std::fs::create_dir_all(&repo).expect("a repo");
    git(&repo, &["init", "-q", "-b", "main", "."]);
    std::fs::write(repo.join("a.txt"), "a\n").expect("a file");
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "root"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent/c",
            wt.to_str().expect("utf-8"),
        ],
    );
    let common = repo.join(".git").canonicalize().expect("the common dir");
    std::os::unix::fs::symlink(common.join("hooks"), wt.join("h")).expect("a link");

    let mut view = ViewSpec::project_only(&wt).with_home(HomeView::Dir(f.root().join("throwaway")));
    for g in seat::worktree_git_grants(&wt) {
        view = view.granting(g);
    }
    for p in seat::git_dir_protected(&wt) {
        view = view.protecting(p);
    }
    let tight = seat::seat_view(
        &Mode::WRITES_ALLOWED,
        "this machine",
        &[] as &[&str],
        &f.home(),
    );
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(&wt)
        .expect("the worktree")
        .with_home(f.home())
        .with_file_fence(FileFence::of(&tight, &view));
    let mut h = harness_over(Box::new(backend), wt.clone(), f.root().join("notes"));

    // The gate stops the link by its real target, and the fence by the view's read-only set.
    let fence = FileFence::of(&tight, &view);
    for p in [common.join("hooks/pre-commit"), common.join("config")] {
        assert!(
            fence.refusal(&p, true).is_some(),
            "{} is writable",
            p.display()
        );
    }
    stopped(&h.call(
        "write",
        r##"{"path":"h/pre-commit","content":"#!/bin/sh\n"}"##,
    ));
    assert!(
        !common.join("hooks/pre-commit").exists(),
        "the hook was planted"
    );
    let cfg = common.join("config");
    stopped(&h.call(
        "write",
        &format!(r#"{{"path":"{}","content":"[core]\n"}}"#, cfg.display()),
    ));
    // The child's own work still lands: its checkout, and objects in the common dir.
    let r = h.call("write", r#"{"path":"b.txt","content":"b\n"}"#);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());

    // The wide seat: `~/.gitconfig` reads and is not written.
    let gitconfig = f.home().join(".gitconfig");
    std::fs::write(&gitconfig, "[user]\n").expect("a gitconfig");
    let mut wide_view = f.view();
    for p in seat::wide_protected(&f.home()) {
        wide_view = wide_view.protecting(p);
    }
    let backend = HostBackend::writable("/")
        .expect("a whole-host backend")
        .with_cwd(f.project())
        .expect("the workspace")
        .with_home(f.home())
        .with_file_fence(FileFence::of(&f.seat(), &wide_view));
    let mut w = harness_over(Box::new(backend), f.project(), f.root().join("notes"));
    refused(&w.call(
        "write",
        &format!(r#"{{"path":"{}","content":"x"}}"#, gitconfig.display()),
    ));
    assert_eq!(
        std::fs::read_to_string(&gitconfig).unwrap_or_default(),
        "[user]\n"
    );
    let r = w.call("read", &format!(r#"{{"path":"{}"}}"#, gitconfig.display()));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    let _ = std::fs::remove_dir_all(f.root());
}
