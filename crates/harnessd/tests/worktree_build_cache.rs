//! A `task_start` worktree is handed over exactly as its branch is, and the build cache is
//! shared through the child's environment. The bug this pins

use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::harness::worktree_build_env;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tools::NullToolSink;
use letibot_tools::builtins::task::{WorktreePlacement, worktree_branch, worktree_path};
use letibot_transcript::ToolCall;
use letibot_turn::Endpoint;

mod support;

const PARENT: &str = "s-build-cache-parent";
/// A repository's own build config, as a project that tracks one would have it.
const TRACKED: &str = "[build]\nrustflags = [\"-Dwarnings\"]\ntarget-dir = \"own-target\"\n";

fn config(repo: &Path, session: &str) -> Config {
    let mut cfg = Config::for_this_box(repo);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    // Nothing answers here: the child's first turn fails, which is after its worktree exists.
    cfg.endpoint = Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.context_window = Some(32_768);
    cfg.store = None;
    cfg.session_id = session.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

fn parts_for(cfg: &Config) -> Parts {
    let p = Parts::load(cfg).expect("the vocabulary must load");
    *p.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    p
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A scratch repository with one commit; with `tracked`, that commit holds a `.cargo/config.toml` of
/// the repository's own.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str, tracked: bool) -> Scratch {
        let root = letibot_sessionlog::testing::scratch(tag);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        letibot_tools::testing::repo_config(&repo);
        // The worktrees live under the repository (`worktree_path`); the main tree ignores them
        // the way a project using `task_start` does.
        std::fs::write(repo.join(".gitignore"), ".claude/\ntarget/\n").unwrap();
        if tracked {
            std::fs::create_dir_all(repo.join(".cargo")).unwrap();
            std::fs::write(repo.join(".cargo/config.toml"), TRACKED).unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        Scratch { root }
    }
    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = letibot_tools::testing::git(&self.repo())
            .args(["worktree", "prune"])
            .status();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn call(h: &Harness, name: &str, args: serde_json::Value) -> letibot_tools::ToolResult {
    let call = ToolCall {
        id: format!("call_{name}"),
        name: name.to_string(),
        arguments: args.to_string(),
    };
    h.runtime_handle().invoke("t1", &call, &mut NullToolSink)
}

/// `task_start` in `repo`, from a parent seated there; the worktree's path once it exists.
fn start_a_child(parts: &Parts, cfg: &Config, slug: &str) -> (Harness, String) {
    let registry = Registry::new();
    let hub = registry.new_hub(PARENT.to_string());
    registry
        .adopt(
            hub.clone(),
            PARENT.to_string(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the parent is in the registry");
    let parent = Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry)
        .expect("the parent opens");
    let started = call(
        &parent,
        "task_start",
        serde_json::json!({"prompt": "build the thing", "slug": slug}),
    );
    assert!(
        matches!(
            started.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "task_start did not start a child: {:?} {}",
        started.outcome,
        started.payload
    );
    let path = worktree_path(&cfg.workspace.display().to_string(), slug);
    assert!(Path::new(&path).is_dir(), "{path}");
    (parent, path)
}

fn porcelain(dir: &Path) -> String {
    git(dir, &["status", "--porcelain"])
}

/// `task_start` in `repo` with a `base` argument; the worktree's path.
fn start_a_child_at(parts: &Parts, cfg: &Config, slug: &str, base: &str) -> (Harness, String) {
    let registry = Registry::new();
    let hub = registry.new_hub(PARENT.to_string());
    registry
        .adopt(
            hub.clone(),
            PARENT.to_string(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the parent is in the registry");
    let parent = Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry)
        .expect("the parent opens");
    let started = call(
        &parent,
        "task_start",
        serde_json::json!({"prompt": "build the thing", "slug": slug, "base": base}),
    );
    assert!(
        matches!(
            started.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "task_start did not start a child: {:?} {}",
        started.outcome,
        started.payload
    );
    let path = worktree_path(&cfg.workspace.display().to_string(), slug);
    (parent, path)
}

/// A `task_start` child of a checkout whose HEAD is on a side branch is cut from the repository's
/// queue target; `base: head` is the opt-in that follows that checkout.
#[test]
fn a_task_start_child_is_cut_from_the_target_not_a_side_branch() {
    let dir = Scratch::new("task-target", false);
    let repo = dir.repo();
    let main_sha = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git(&repo, &["checkout", "-q", "-b", "side"]);
    std::fs::write(repo.join("side.txt"), "side\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "side"]);
    let side_sha = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(main_sha, side_sha, "the checkout's HEAD is a side branch");
    let cfg = config(&repo, PARENT);
    let parts = parts_for(&cfg);
    let (parent, path) = start_a_child(&parts, &cfg, "from-target");
    assert_eq!(
        git(Path::new(&path), &["rev-parse", "HEAD"]).trim(),
        main_sha,
        "the child's branch starts at the target, not the side branch"
    );
    let _ = parent.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(parent.wait_for_children(std::time::Duration::from_secs(30)));

    let (parent, path) = start_a_child_at(&parts, &cfg, "from-head", "head");
    assert_eq!(
        git(Path::new(&path), &["rev-parse", "HEAD"]).trim(),
        side_sha,
        "base: head follows the checkout's HEAD"
    );
    let _ = parent.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(parent.wait_for_children(std::time::Duration::from_secs(30)));
}

/// A parent session seated in `cfg.workspace`, with the session registry its children land in.
fn parent_harness(parts: &Parts, cfg: &Config) -> Harness {
    let registry = Registry::new();
    let hub = registry.new_hub(PARENT.to_string());
    registry
        .adopt(
            hub.clone(),
            PARENT.to_string(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the parent is in the registry");
    Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry)
        .expect("the parent opens")
}

/// A parent whose WORK is in another repository starts the child in that repository's tree: a
/// `task` with `worktree` cuts the tree from `repository` on `branch`, so the child's own project is
/// that tree and not the parent's. A child born in the parent's project saw none of its own files.
#[test]
fn a_task_whose_work_is_in_another_repository_places_the_child_there() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        // Said out loud, so a green run does not read as one that measured this.
        letibot_tokencore::apparatus::absent(
            "a vocabulary GGUF (`LETIBOT_VOCAB_GGUF`, or `$HOME/models/…`)",
        );
        return;
    };
    let dir = Scratch::new("other-repository", false);
    let cfg = config(&dir.repo(), PARENT);
    let parts = parts_for(&cfg);
    // A second repository beside the parent's, which the parent is not in.
    let other = dir.root.join("pg-fuzz");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&other);
    std::fs::write(other.join("lib.rs"), "fn f() {}\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "base"]);
    let at = dir.root.join("leakidx-wt");

    let parent = parent_harness(&parts, &cfg);
    let started = call(
        &parent,
        "task",
        serde_json::json!({
            "prompt": "fix the fuzzer",
            "worktree": at.display().to_string(),
            "repository": other.display().to_string(),
            "branch": "fuzz-fix",
        }),
    );
    assert!(
        matches!(
            started.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { .. }
        ),
        "the child was not placed: {:?} {}",
        started.outcome,
        started.payload
    );
    assert!(at.is_dir(), "the tree was not created at the named path");
    assert!(
        git(&other, &["worktree", "list"]).contains("leakidx-wt"),
        "the tree is a worktree of the repository the caller named"
    );
    assert_eq!(
        git(&at, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "fuzz-fix",
        "the branch the caller named"
    );
    // The parent's own repository gained nothing: the child is not in the parent's tree.
    assert!(
        !git(&dir.repo(), &["worktree", "list"]).contains("leakidx-wt"),
        "the tree was cut from the parent's repository"
    );
    assert!(
        started.payload.contains(&at.display().to_string()) && started.payload.contains("fuzz-fix"),
        "the answer says where the child works: {}",
        started.payload
    );
    let _ = parent.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(parent.wait_for_children(std::time::Duration::from_secs(30)));
}

/// The worktree is the branch and nothing else: clean, no `.cargo/` written - and the child's
/// build-cache pair points at the main tree's `target/`.
#[test]
fn a_task_start_worktree_is_clean_and_has_no_cargo_dir_written() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = Scratch::new("build-cache-clean", false);
    let cfg = config(&dir.repo(), PARENT);
    let parts = parts_for(&cfg);
    let (parent, path) = start_a_child(&parts, &cfg, "clean-tree");
    let wt = Path::new(&path);
    assert_eq!(porcelain(wt), "", "the child is handed a dirty tree");
    assert!(
        !wt.join(".cargo").exists(),
        "a `.cargo/` was written into the worktree"
    );
    assert_eq!(porcelain(&dir.repo()), "", "the main tree is untouched");

    let (k, v) = worktree_build_env(&WorktreePlacement {
        path: path.clone(),
        branch: worktree_branch("clean-tree"),
        base_sha: String::new(),
        main_tree: false,
    })
    .expect("a worktree has a main tree to share the cache of");
    assert_eq!(k, "CARGO_TARGET_DIR");
    let v = Path::new(&v);
    assert_eq!(
        v.file_name().and_then(|n| n.to_str()),
        Some("target"),
        "{v:?}"
    );
    assert_eq!(
        v.parent().unwrap().canonicalize().unwrap(),
        dir.repo().canonicalize().unwrap(),
        "CARGO_TARGET_DIR is the MAIN tree's target/, not the worktree's: {v:?}"
    );
    // The main-tree exception IS the main tree: nothing to point anywhere.
    assert_eq!(
        worktree_build_env(&WorktreePlacement {
            path: dir.repo().display().to_string(),
            branch: "main".into(),
            base_sha: String::new(),
            main_tree: true,
        }),
        None
    );
    let _ = parent.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(parent.wait_for_children(std::time::Duration::from_secs(30)));
}

/// A repository that tracks its own `.cargo/config.toml` keeps it - byte for byte in the child's
/// tree and in the main tree, and neither status moves.
#[test]
fn a_tracked_cargo_config_is_left_as_the_repository_has_it() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = Scratch::new("build-cache-tracked", true);
    let cfg = config(&dir.repo(), PARENT);
    let parts = parts_for(&cfg);
    let (parent, path) = start_a_child(&parts, &cfg, "tracked-config");
    let wt = Path::new(&path);
    assert_eq!(
        std::fs::read_to_string(wt.join(".cargo/config.toml")).unwrap(),
        TRACKED,
        "the child's copy of the repository's own config was rewritten"
    );
    assert_eq!(porcelain(wt), "", "the child is handed a dirty tree");
    assert_eq!(
        std::fs::read_to_string(dir.repo().join(".cargo/config.toml")).unwrap(),
        TRACKED
    );
    assert_eq!(porcelain(&dir.repo()), "");
    let _ = parent.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(parent.wait_for_children(std::time::Duration::from_secs(30)));
}

/// The pair reaches the commands the session runs: a harness opened with `build_env` (what the
/// spawn gives a worktree child) runs `bash` with `CARGO_TARGET_DIR` set, although the exec host
/// clears its environment before every command.
#[test]
fn the_childs_commands_carry_cargo_target_dir() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = Scratch::new("build-cache-env", false);
    let mut cfg = config(&dir.repo(), "s-build-cache-child");
    let want = dir.repo().join("target").display().to_string();
    cfg.build_env = vec![("CARGO_TARGET_DIR".into(), want.clone())];
    let parts = parts_for(&cfg);
    let registry: Arc<Registry> = Registry::new();
    let hub = registry.new_hub(cfg.session_id.clone());
    let h = match Harness::open_with_registry(&parts, cfg.clone(), hub, None, None, registry) {
        Ok(h) => h,
        Err(e) => {
            return letibot_tokencore::apparatus::absent(&format!(
                "an exec host (build-cache-env): {e}"
            ));
        }
    };
    let r = call(
        &h,
        "bash",
        serde_json::json!({"command": "printf 'target=[%s]' \"$CARGO_TARGET_DIR\""}),
    );
    let text = r.render();
    assert!(
        text.contains(&format!("target=[{want}]")),
        "the command did not carry CARGO_TARGET_DIR: {text}"
    );
}
