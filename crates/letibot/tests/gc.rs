//! `letibot gc` prints the plan, and the store and the disk are byte-identical afterwards.
//!
//! The verb is driven as a person runs it - the real binary, its own `$HOME`, store, gc root and
//! cache in a fixture - because the claim is about what the process does to the box.

use std::path::{Path, PathBuf};

use letibot_tokencore::store::{HoldingClass, HoldingRow, OwnerKind, OwnerRow, OwnerState, Store};

/// A temp directory of this test's own.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-gc-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// Every file under `root`, with its length: what "the disk is the same" is checked as.
fn snapshot(root: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
                out.push((entry.path().display().to_string(), 0));
            } else {
                out.push((entry.path().display().to_string(), meta.len()));
            }
        }
    }
    out.sort();
    out
}

/// A box in a directory: the store, the owner root, the cache, the runtime dir.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        Fixture { root: scratch(tag) }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// A closed package owner with a big cache directory and a worktree carved to look like
    /// letibot's: a stamped root with a `target/` in it, and one holding row each.
    fn box_with_a_closed_owner(&self) -> (PathBuf, PathBuf) {
        let data = self.at("data");
        // The box id is the running host's: a root under any other name is another machine's and
        // the walk says so, which is the behaviour and not what this fixture is about.
        let body = letibot_tools::lifecycle::box_id();
        let gc = self.at("gc").join(&body).join("s-1794509750373521593");
        let store = Store::open_set(&data, "0123456789ab").expect("a split store");
        let now = letibot_metrics::now_ms() as i64;
        let owner = OwnerRow {
            state: OwnerState::Closed,
            closed_ms: Some(now - 26 * 60 * 60 * 1000),
            closed_why: Some("idle 30m".into()),
            ..OwnerRow::live(
                "s-1794509750373521593",
                OwnerKind::Package,
                Some("/w/big".into()),
                now - 30 * 60 * 60 * 1000,
            )
        };
        store.put_owner(&owner).expect("the owner");
        // Its root, with the stamp and a target inside it - a cache, which a closed owner loses.
        std::fs::create_dir_all(gc.join("target/debug")).expect("the target");
        std::fs::write(gc.join("target/debug/obj"), vec![b'x'; 4096]).expect("some output");
        std::fs::write(
            gc.join("owner.json"),
            format!(
                r#"{{"owner":"s-1794509750373521593","box_id":"{body}","kind":"package","repo":"/w/big","created_ms":1,"lease_ms":1}}"#
            ),
        )
        .expect("the stamp");
        store
            .put_holding(
                &HoldingRow::new(
                    "s-1794509750373521593",
                    "target",
                    HoldingClass::Cache,
                    gc.join("target").display().to_string(),
                    "owner.json",
                    now,
                )
                .measured(Some(4096)),
            )
            .expect("the holding");
        drop(store);
        (data, gc)
    }

    /// The verb, run the way a person's shell runs it: a clean environment that names only this
    /// fixture, so nothing here can reach the operator's own store, cache or runtime directory.
    fn run(&self, args: &[&str]) -> (bool, String, String) {
        let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_DATA_HOME", self.at("home/.local/share"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("XDG_RUNTIME_DIR", self.at("run"))
            .env("LETIBOT_STORE", self.at("data"))
            .env("LETIBOT_GC_ROOT", self.at("gc"))
            .output()
            .expect("the verb runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `letibot gc` on a store with a closed owner prints a plan and the store and the
/// disk are byte-identical afterwards.
#[test]
fn a_plan_on_a_store_with_a_closed_owner_changes_neither_the_store_nor_the_disk() {
    let f = Fixture::new("plan");
    let (data, gc_root) = f.box_with_a_closed_owner();
    let shared = data.join("shared.db");
    let store_before = std::fs::read(&shared).expect("the shared file");
    let disk_before = snapshot(&gc_root);

    let (ok, out, err) = f.run(&["gc"]);
    assert!(ok, "`letibot gc` failed. stderr:\n{err}");
    assert!(
        out.contains("package s-1794509750373521593 (closed)"),
        "the plan names the owner and its state:\n{out}"
    );
    assert!(
        out.contains("reap now") && out.contains("target"),
        "a closed owner's cache is reaped now, and the plan says so:\n{out}"
    );
    assert!(
        out.contains("this is a plan: nothing was removed"),
        "the plan says what it is:\n{out}"
    );
    assert!(
        out.contains("would be reaped"),
        "and totals what it would free:\n{out}"
    );

    assert_eq!(
        std::fs::read(&shared).expect("the shared file"),
        store_before,
        "the store changed under a plan"
    );
    assert_eq!(
        snapshot(&gc_root),
        disk_before,
        "the disk changed under a plan"
    );

    // The journal is empty, and the verb says that rather than printing nothing.
    let (ok, log, err) = f.run(&["gc", "--log"]);
    assert!(ok, "`letibot gc --log` failed. stderr:\n{err}");
    assert!(log.contains("no journal lines"), "{log}");
}

/// `letibot holds` answers the same owner in a person's words and as JSON, and removes nothing.
#[test]
fn holds_answers_what_the_owner_holds() {
    let f = Fixture::new("holds");
    let (data, gc_root) = f.box_with_a_closed_owner();
    let store_before = std::fs::read(data.join("shared.db")).expect("the shared file");
    let disk_before = snapshot(&gc_root);

    let (ok, out, err) = f.run(&["holds"]);
    assert!(ok, "`letibot holds` failed. stderr:\n{err}");
    assert!(out.contains("holds:"), "{out}");
    assert!(out.contains("s-1794509750373521593"), "{out}");
    assert!(
        out.contains("target 4.0 KiB") || out.contains("target 4 KiB"),
        "the size is there, in the plan's own spelling:\n{out}"
    );

    let (ok, json, err) = f.run(&["holds", "--json"]);
    assert!(ok, "`letibot holds --json` failed. stderr:\n{err}");
    let v: serde_json::Value = serde_json::from_str(&json).expect("one object");
    assert_eq!(v["owners"][0]["owner"], "s-1794509750373521593");
    assert_eq!(v["owners"][0]["state"], "closed");
    assert!(
        v["owners"][0]["holds_line"]
            .as_str()
            .unwrap_or_default()
            .starts_with("holds:"),
        "{json}"
    );

    assert_eq!(
        std::fs::read(data.join("shared.db")).expect("the shared file"),
        store_before,
        "holds changed the store"
    );
    assert_eq!(snapshot(&gc_root), disk_before, "holds changed the disk");
}

/// `letibot holds` lists what an owner holds on another host, per host, with the measured size.
#[test]
fn holds_lists_remote_holdings_per_host() {
    let f = Fixture::new("holds-remote");
    let (data, _gc_root) = f.box_with_a_closed_owner();
    let store = Store::open_set(&data, "0123456789ab").expect("a split store");
    store
        .put_holding(
            &HoldingRow::new(
                "s-1794509750373521593",
                "fanout",
                HoldingClass::Cache,
                "/r/fanout-call_1",
                "a fanout call of this session made it",
                letibot_metrics::now_ms() as i64,
            )
            .on_host(Some("lubuntu9".into()))
            .measured(Some(8192)),
        )
        .expect("the remote holding");
    drop(store);

    let (ok, out, err) = f.run(&["holds"]);
    assert!(ok, "`letibot holds` failed. stderr:\n{err}");
    assert!(out.contains("remote hosts:"), "{out}");
    assert!(out.contains("lubuntu9: 1 holding(s), 8"), "{out}");
    assert!(out.contains("fanout /r/fanout-call_1"), "{out}");

    let (ok, json, err) = f.run(&["holds", "--json"]);
    assert!(ok, "`letibot holds --json` failed. stderr:\n{err}");
    let v: serde_json::Value = serde_json::from_str(&json).expect("one object");
    assert_eq!(v["remote"]["lubuntu9"][0]["bytes"], 8192, "{json}");
}

/// `holds --top` orders the box's owners by the memory their cgroups hold and says what the box
/// itself has left: the view where the question is who is holding this machine. It removes
/// nothing, and an owner whose cgroup the walk could not read is a zero it earned.
#[test]
fn holds_top_orders_owners_by_memory_and_names_the_boxs_own_answer() {
    let f = Fixture::new("holds-top");
    let (_data, gc_root) = f.box_with_a_closed_owner();
    let disk_before = snapshot(&gc_root);
    let (ok, out, err) = f.run(&["holds", "--top"]);
    assert!(ok, "`letibot holds --top` failed. stderr:\n{err}");
    assert!(
        out.contains("s-1794509750373521593"),
        "the owner is named even with no cgroup to measure: {out}"
    );
    assert!(
        out.contains("now") && out.contains("peak"),
        "both kernel numbers are said per owner: {out}"
    );
    assert!(
        out.contains("box:") && (out.contains("available") || out.contains("unknown")),
        "the box's own answer is printed, or said to be unknown: {out}"
    );
    assert_eq!(
        snapshot(&gc_root),
        disk_before,
        "holds --top changed the disk"
    );
}

/// A box with no store says so by path instead of printing an empty plan.
#[test]
fn a_box_with_no_store_is_refused_by_name() {
    let f = Fixture::new("nostore");
    let (ok, out, err) = f.run(&["gc"]);
    assert!(!ok, "a missing store must not answer as success:\n{out}");
    assert!(err.contains("no store"), "{err}");
}

/// One `git -C dir …`, asserted to succeed.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `letibot gc --adopt 'wt-pk-*'` on a repository with several worktrees lists them under an
/// owner `legacy-<date>`, the plan gives each of them a verdict, and nothing is removed without
/// `--now`. Proved against a throwaway repository.
#[test]
fn adopting_worktrees_nothing_recorded_plans_them_and_removes_nothing() {
    let f = Fixture::new("adopt");
    let repo = f.at("proj");
    std::fs::create_dir_all(&repo).expect("the fixture's repository directory");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("one"), "one\n").expect("a file");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let mut made: Vec<PathBuf> = Vec::new();
    for name in ["wt-pk-one", "wt-pk-two"] {
        let wt = repo.join("worktrees").join(name);
        std::fs::create_dir_all(wt.parent().expect("a parent")).expect("the worktrees dir");
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, &wt.to_string_lossy()],
        );
        made.push(wt);
    }
    // A store of its own, as a file: `--adopt` records an owner, so the verb opens for writing, and
    // a store file has to exist for it to open ("nothing has been recorded to hold anything" is
    // the family's refusal for a box with no store at all).
    let store = f.root.join("data.db");
    drop(Store::open(&store).expect("a store"));
    let run = |args: &[&str]| -> (bool, String, String) {
        let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
            .args(args)
            .current_dir(&f.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", f.at("home"))
            .env("XDG_DATA_HOME", f.at("home/.local/share"))
            .env("XDG_CACHE_HOME", f.at("cache"))
            .env("XDG_RUNTIME_DIR", f.at("run"))
            .env("LETIBOT_STORE", &store)
            .env("LETIBOT_GC_ROOT", f.at("gc"))
            .output()
            .expect("the verb runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let folder = repo.display().to_string();
    let (ok, out, err) = run(&["gc", "--adopt", "wt-pk-*", "--folder", &folder]);
    assert!(ok, "`gc --adopt` failed. stderr:\n{err}");
    assert!(
        out.contains("legacy-"),
        "the owner it made is named:\n{out}"
    );
    for wt in &made {
        assert!(
            out.contains(&wt.display().to_string()),
            "{} was adopted:\n{out}",
            wt.display()
        );
        assert!(wt.exists(), "adoption removes nothing");
        // The stamp is the whole difference between *looks like ours* and *ours*.
        let admin = std::process::Command::new("git")
            .arg("-C")
            .arg(wt)
            .args(["rev-parse", "--path-format=absolute", "--git-dir"])
            .output()
            .expect("git runs");
        let admin = PathBuf::from(String::from_utf8_lossy(&admin.stdout).trim());
        let stamp = std::fs::read_to_string(admin.join("letibot-owner")).unwrap_or_default();
        assert!(
            stamp.contains("legacy-"),
            "{} carries the stamp: `{stamp}`",
            admin.join("letibot-owner").display()
        );
    }

    // And the plan, which is what a person reads before `--now`.
    let (ok, plan, err) = run(&["gc", "--folder", &folder]);
    assert!(ok, "`gc --folder` failed. stderr:\n{err}");
    assert!(
        plan.contains("legacy-"),
        "the plan knows the owner:\n{plan}"
    );
    assert!(
        plan.contains("reap at") || plan.contains("reap now"),
        "every adopted worktree has a verdict:\n{plan}"
    );
    for wt in &made {
        assert!(
            plan.contains(&wt.display().to_string()),
            "{} is in the plan:\n{plan}",
            wt.display()
        );
        assert!(wt.exists(), "planning removes nothing");
    }
    let owner: String = plan
        .lines()
        .find_map(|l| {
            l.find("legacy-")
                .map(|at| l[at..].chars().take(17).collect())
        })
        .unwrap_or_default();
    assert!(
        !owner.is_empty(),
        "the plan names the adopted owner:\n{plan}"
    );

    // Settling them: `--now` alone waits out the design's grace (an adopted owner is `closed` and
    // unlanded, so 24 h), and `--settle` is the door that skips it. Both end in the archive, and
    // the target branch is not touched.
    let (ok, out, err) = run(&["gc", "--settle", &owner]);
    assert!(
        out.contains("refs/letibot/archive/"),
        "the pass says where the work went:\n{out}"
    );
    assert!(ok, "`gc --settle {owner}` failed. stderr:\n{err}");
    let ns = format!("refs/letibot/archive/{owner}/wt");
    let refs = git(&repo, &["for-each-ref", "--format=%(refname)", &ns]);
    for wt in &made {
        assert!(!wt.exists(), "settled: {} is gone", wt.display());
        let branch = wt
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        assert!(
            refs.contains(&format!("{ns}/heads/{branch}")),
            "the branch `{branch}` is in {ns}:\n{refs}"
        );
        assert!(
            !git(&repo, &["branch", "--list", &branch]).contains(&branch),
            "the branch `{branch}` is gone from the branch list"
        );
    }
    assert!(
        git(&repo, &["rev-parse", "--verify", "refs/heads/main"]).len() > 8,
        "the target branch is not touched"
    );
}

/// `--archive-settled` lists what it would archive and writes nothing; with
/// `--now` it archives those and keeps the operator's own session in the list.
#[test]
fn archive_settled_lists_first_and_archives_only_with_now() {
    let f = Fixture::new("archive-settled");
    let data = f.at("data");
    let store = Store::open_set(&data, "0123456789ab").expect("a split store");
    for id in ["s-oneshot", "s-mine"] {
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: id.into(),
                title: None,
                model_id: "qwen".into(),
                dialect_sha: "d".into(),
                workspace_root: "/w".into(),
                owner: "dead".into(),
                role: None,
                approvers: vec![],
                parent_session_id: None,
            })
            .expect("a session row");
    }
    store.set_session_origin("s-oneshot", "one_shot").unwrap();
    store.set_session_origin("s-mine", "operator").unwrap();
    drop(store);
    let archived = |id: &str| {
        Store::open_set(&data, "0123456789ab")
            .unwrap()
            .session(id)
            .unwrap()
            .unwrap()
            .archived_reason
    };

    let (ok, out, err) = f.run(&["gc", "--archive-settled"]);
    assert!(ok, "stderr:\n{err}");
    assert!(
        out.contains("s-oneshot  would archive: one-shot ended"),
        "{out}"
    );
    assert!(!out.contains("s-mine"), "{out}");
    assert_eq!(archived("s-oneshot"), None, "a dry run wrote");

    let (ok, out, err) = f.run(&["gc", "--archive-settled", "--now"]);
    assert!(ok, "stderr:\n{err}");
    assert!(out.contains("1 archived"), "{out}");
    assert_eq!(archived("s-oneshot").as_deref(), Some("one-shot ended"));
    assert_eq!(archived("s-mine"), None);
}

/// The dry run names the legacy and owner-state reasons, and writes nothing.
#[test]
fn archive_settled_dry_run_shows_legacy_and_owner_reasons() {
    let f = Fixture::new("archive-reasons");
    let data = f.at("data");
    let store = Store::open_set(&data, "0123456789ab").expect("a split store");
    let ws = f.at("gc/lab/s-1/wt/pkg-old");
    std::fs::create_dir_all(&ws).expect("the old package worktree");
    for (id, parent, workspace, role) in [
        (
            "s-legacy-old",
            None,
            ws.display().to_string(),
            Some("leticode".to_string()),
        ),
        (
            "s-child",
            Some("s-parent".to_string()),
            "/repo".to_string(),
            None,
        ),
        (
            "s-owner-closed",
            Some("s-parent".to_string()),
            "/repo".to_string(),
            None,
        ),
    ] {
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: id.into(),
                title: None,
                model_id: "qwen".into(),
                dialect_sha: "d".into(),
                workspace_root: workspace,
                owner: "dead".into(),
                role,
                approvers: vec![],
                parent_session_id: parent,
            })
            .expect("a session row");
    }
    store
        .put_session(&letibot_tokencore::store::SessionRecord {
            id: "s-parent".into(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/repo".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the parent row");
    store
        .set_archived("s-parent", true, Some("old"))
        .expect("the parent archived");
    let mut closed = OwnerRow::live(
        "s-owner-closed",
        OwnerKind::Subagent,
        Some("/repo".into()),
        1,
    );
    closed.state = OwnerState::Closed;
    closed.closed_ms = Some(2);
    store.put_owner(&closed).expect("the closed owner");
    let old = letibot_metrics::now_ms() as i64 - 8 * 24 * 60 * 60 * 1000;
    store
        .connection_of("session")
        .execute(
            "UPDATE session SET created_at = ?1 WHERE id = ?2",
            (old, "s-legacy-old"),
        )
        .expect("an old start");
    drop(store);

    let (ok, out, err) = f.run(&["gc", "--archive-settled"]);
    assert!(ok, "stderr:\n{err}");
    assert!(
        out.contains("s-legacy-old  would archive: legacy, no owner row"),
        "{out}"
    );
    assert!(
        out.contains("s-child  would archive: legacy, no owner row"),
        "{out}"
    );
    assert!(
        out.contains("s-owner-closed  would archive: owner closed"),
        "{out}"
    );
    let after = Store::open_set(&data, "0123456789ab").unwrap();
    assert_eq!(
        after
            .session("s-legacy-old")
            .unwrap()
            .unwrap()
            .archived_reason,
        None,
        "a dry run wrote"
    );
}

/// With `--now`, a stale ask in a project file is expired and surfaced, and the session archives:
/// the project file a read-only sweep opens is reopened for that one write.
#[test]
fn archive_settled_now_expires_a_stale_ask_in_a_project_file() {
    let f = Fixture::new("archive-ask");
    let data = f.at("data");
    let store = Store::open_set(&data, "0123456789ab").expect("a split store");
    store
        .put_session(&letibot_tokencore::store::SessionRecord {
            id: "s-ask".into(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/repo".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("a session row");
    store.set_session_origin("s-ask", "one_shot").unwrap();
    store
        .put_todos(
            "s-ask",
            &[letibot_tokencore::store::TodoItem {
                content: "deploy".into(),
                status: letibot_tokencore::store::TodoStatus::Pending,
                by: letibot_tokencore::store::TodoBy::Model,
                when: None,
                needs: vec![letibot_tokencore::store::TodoNeed::Operator {
                    question: "which database?".into(),
                    options: vec![],
                }],
                priority: None,
                raised_by: None,
            }],
        )
        .expect("the board");
    let old = letibot_metrics::now_ms() as i64 - 8 * 24 * 60 * 60 * 1000;
    store
        .connection_of("session")
        .execute(
            "UPDATE session SET created_at = ?1 WHERE id = ?2",
            (old, "s-ask"),
        )
        .expect("an old start");
    drop(store);

    let (ok, out, err) = f.run(&["gc", "--archive-settled", "--now"]);
    assert!(ok, "stderr:\n{err}");
    assert!(
        out.contains("s-ask  archived: one-shot ended; expired ask(s): \"which database?\""),
        "{out}"
    );
    let after = Store::open_set(&data, "0123456789ab").unwrap();
    assert_eq!(
        after
            .session("s-ask")
            .unwrap()
            .unwrap()
            .archived_reason
            .as_deref(),
        Some("one-shot ended")
    );
    let todos = after.todos("s-ask").unwrap();
    assert!(
        letibot_tokencore::store::operator_asks(&todos).is_empty(),
        "the ask is still open: {todos:?}"
    );
    assert!(
        todos.iter().flat_map(|t| &t.needs).any(|n| matches!(
            n,
            letibot_tokencore::store::TodoNeed::Answered { question, reply, .. }
                if question == "which database?" && reply.contains("expired")
        )),
        "the question is kept as an expired edge: {todos:?}"
    );
}
