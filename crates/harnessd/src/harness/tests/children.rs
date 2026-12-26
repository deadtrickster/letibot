//! Subagents: spawning, worktrees, titles, stopping, and what a child hands back.

use super::*;
use crate::harness::children::below;

/// A child that ran out of room says so, and not in token numbers: the wall's own Display is a
/// page about ledgers and compaction that the parent can neither read nor act on.
#[test]
fn a_child_that_hit_the_wall_hands_its_parent_a_move_and_not_its_numbers() {
    let wall = HarnessError::ContextWall {
        rounds: 41,
        resident: 980_112,
        window: 1_000_000,
        unit: "tokens".into(),
        ledger: (980_112, 1_000_000),
        work: super::Worktree::Clean,
    };
    let said = said_failure(&wall);
    assert_eq!(
        said, "ran out of room; resume it with task_message",
        "{said}"
    );
    assert!(!said.contains("980"), "no token number: {said}");
    assert!(
        !said.contains("context wall"),
        "and not the words the check forbids: {said}"
    );

    // Anything else is still its own sentence: the wall is the one that cannot be read.
    let refused = HarnessError::Setup("the store refused the row".into());
    assert_eq!(said_failure(&refused), "the store refused the row");
}

/// A real worktree is arranged the way `task_start` arranges it: the branch is `agent/<slug>`, cut from the base, and
/// the main tree is untouched. It drives the same `git_in` door in a throwaway repo, so the branch name and the main
/// tree's cleanliness are facts on disk rather than a claim in the answer.
#[test]
fn a_worktree_is_arranged_with_its_branch_and_the_main_tree_untouched() {
    // A throwaway repo, the same shape `detect.rs`'s tests use.
    let root = std::env::temp_dir().join(format!(
        "letibot-task-start-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        }
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let git = |args: &[&str]| {
        let out = letibot_tools::testing::git(&root)
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&root);
    std::fs::write(root.join("a.txt"), "one\ntwo\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    let base_sha =
        super::git_in(root.to_str().unwrap(), &["rev-parse", "HEAD"]).expect("the base SHA");

    // The worktree, arranged the way `start_worktree` arranges it.
    let slug = "task-start";
    let path = letibot_tools::builtins::task::worktree_path(root.to_str().unwrap(), slug);
    let branch = letibot_tools::builtins::task::worktree_branch(slug);
    super::git_in(
        root.to_str().unwrap(),
        &["worktree", "add", &path, "-b", &branch, "HEAD"],
    )
    .expect("the worktree is created");

    // The branch is `agent/<slug>`, cut from the base.
    let wt_branch = super::git_in(&path, &["rev-parse", "--abbrev-ref", "HEAD"])
        .expect("the worktree's branch");
    assert_eq!(wt_branch, branch, "the branch is agent/<slug>");
    let wt_base = super::git_in(&path, &["rev-parse", "HEAD"]).expect("the worktree's HEAD");
    assert_eq!(wt_base, base_sha, "the branch is cut from the base");

    // The main tree is untouched: its branch is still `main`, its HEAD is still
    // the base, and its status is clean - the worktree did not move the main tree.
    let main_branch = super::git_in(
        root.to_str().unwrap(),
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
    .expect("the main tree's branch");
    assert_eq!(main_branch, "main", "the main tree's branch is untouched");
    let main_head = super::git_in(root.to_str().unwrap(), &["rev-parse", "HEAD"])
        .expect("the main tree's HEAD");
    assert_eq!(main_head, base_sha, "the main tree's HEAD is untouched");
    // The `.claude/` directory is where the worktree lives, and it is untracked in
    // the main tree - that is expected, it is the worktree's home. The main tree's
    // *tracked* files are what must be untouched, so the status excludes it.
    let status = super::git_in(
        root.to_str().unwrap(),
        &["status", "--porcelain", "--", ".", ":(exclude).claude"],
    )
    .expect("the main tree's status");
    assert!(
        status.is_empty(),
        "the main tree's tracked files are untouched: {status}"
    );

    // And the worktree is a fact on disk: `git worktree list` shows it.
    let list =
        super::git_in(root.to_str().unwrap(), &["worktree", "list"]).expect("the worktree list");
    assert!(list.contains(&path), "the worktree is listed: {list}");

    // Clean up: remove the worktree and the repo.
    let _ = super::git_in(
        root.to_str().unwrap(),
        &["worktree", "remove", "--force", &path],
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The subagent's title is not the session's name, and the two have different bounds: a session name is an ADDRESS
/// somebody types, held to five words and 48 characters, while a subagent's title is a ROW whose cap is the UI's.
/// Reusing the address rule cut every subagent line to a name's length, so both are pinned here.
#[test]
fn a_subagent_title_is_a_row_and_a_session_name_is_an_address() {
    let long = "audit the session store and say which rows are never read by anything at \
                    all in the whole tree, and then propose a fix for each";
    // The ADDRESS rule: five words as a slug, 48 characters at the outside.
    assert_eq!(
        super::derive_title(long),
        "audit-the-session-store-and",
        "a name is five words, so it stays a name somebody can type"
    );
    assert_eq!(
        super::derive_title("  \n Fix: the parser, now!\nmore"),
        "fix-the-parser-now"
    );
    assert_eq!(super::derive_title("... ---"), "");
    let one_word = "x".repeat(200);
    assert_eq!(super::derive_title(&one_word).chars().count(), 48);
    // The DISPLAY rule: the whole first line, and the six-word rule does not apply.
    let title = super::subagent_title(long);
    assert_eq!(
        title, long,
        "a title long enough to matter must survive whole"
    );
    assert!(
        title.split_whitespace().count() > 6,
        "the naming rule must not reach a title: {title}"
    );
    // Only the first line - a row is one line - and only past the generous bound.
    assert_eq!(
        super::subagent_title("audit the store\nand the reader"),
        "audit the store"
    );
    let huge = "x".repeat(400);
    let cut = super::subagent_title(&huge);
    assert_eq!(cut.chars().count(), super::SUBAGENT_TITLE_MAX);
    assert!(cut.ends_with('…'), "{cut}");
}

/// The child's row says where its point came from, and says when it was clamped: the vocabulary the settings table
/// already uses, asserted rather than trusted, and the clamp's sentence asserted to survive INTO the row. What it does
/// not test is that the spawn reads the parent's live point, which needs a session with a model behind it.
#[test]
fn a_childs_row_says_where_its_point_came_from() {
    let inherited = super::child_mode_source(None);
    assert_eq!(inherited, "inherited from the parent session");

    let clamped = letibot_tools::mode::Mode::ALLOW_ALL.inherited_by(
        &[letibot_tools::mode::Prereq::ReachableAdjudicator],
        letibot_tools::mode::Seats {
            write: false,
            exec: true,
            network: false,
        },
        "runner",
    );
    let why = clamped.why().expect("a confinement is missing here");
    let said = super::child_mode_source(Some(why));
    assert!(said.starts_with(&inherited), "{said}");
    assert!(said.contains("clamped"), "{said}");
    assert!(said.contains("`runner`"), "the seat is named: {said}");
    assert!(said.contains("confinement"), "what was missing: {said}");
    assert!(said.contains("`writes allowed`"), "where it landed: {said}");
}

/// A child whose tools run in a VM is told, in its brief, that cargo is the guest's: the rounds
/// this saves are the ones a child spent probing `firecode` from inside the guest and
/// backgrounding a host job. A child on this box is told nothing about it.
#[test]
fn a_vm_childs_brief_says_how_to_build_inside_its_vm() {
    use crate::harness::children::{VM_BUILD_BRIEF, brief_rows, vm_build_note};
    use crate::harness::deliverable::Deliverable;
    use letibot_tools::builtins::task::Placement;
    let cfg = |placement: Placement, vm_attach: Option<PathBuf>| {
        let mut c = Config::for_this_box(std::path::Path::new("/w"));
        c.placement = placement;
        c.vm_attach = vm_attach;
        c
    };
    let guest = cfg(Placement::Firecode, None);
    let note = vm_build_note(&guest).expect("a VM child is told how to build");
    // The fixed part, asserted whole: this is the line the row asked for.
    assert!(note.starts_with("[how to build here]"), "{note}");
    assert!(note.contains("cargo"), "{note}");
    assert!(note.contains("target directory"), "{note}");
    assert!(note.contains("cargo test -p <crate> --lib"), "{note}");
    // The three ways round a build that are not the way, each named so the child can recognise
    // the thing it was about to reach for.
    for not_the_way in ["host", "firecode", "nohup"] {
        assert!(
            note.contains(not_the_way),
            "`{not_the_way}` is not named: {note}"
        );
    }

    // It reaches the BRIEF: these rows are what the spawn hands the child's first turn, so this is
    // the assertion that goes red if the note stops being composed - not a test of a function the
    // spawn does not call.
    let d = Deliverable {
        path: "/w/wt".into(),
        branch: "agent/x".into(),
    };
    let rows = brief_rows(std::slice::from_ref(&d), None, &guest);
    assert_eq!(
        rows.len(),
        2,
        "the deliverable and the build line, and nothing else: {rows:?}"
    );
    assert!(rows[0].starts_with("[the deliverable]"), "{rows:?}");
    assert_eq!(
        rows[1], VM_BUILD_BRIEF,
        "the build line is not in the brief"
    );
    // A plain `task` in a VM has no deliverable row and still gets the line.
    assert_eq!(
        brief_rows(&[], None, &guest),
        vec![VM_BUILD_BRIEF.to_string()]
    );
    // A child on this box gets the deliverable and nothing about a machine that is not a guest.
    let host = cfg(Placement::Host, None);
    let rows = brief_rows(std::slice::from_ref(&d), None, &host);
    assert_eq!(rows.len(), 1, "a host brief gained a row: {rows:?}");
    assert!(!rows.iter().any(|r| r == VM_BUILD_BRIEF), "{rows:?}");
}

/// The note follows the ONE spelling of "is this a guest" (`Config::in_a_guest`), so a placement
/// added later gets it without a second list to remember. The match below refuses to compile until
/// such a placement is named here, and every case is compared against `in_a_guest()` rather than
/// against four hand-written answers.
#[test]
fn the_build_note_follows_the_one_spelling_of_a_guest() {
    use crate::harness::children::{VM_BUILD_BRIEF, vm_build_note};
    use letibot_tools::builtins::task::Placement;
    for p in [
        Placement::Host,
        Placement::Firecode,
        Placement::Remote("lab2x1".into()),
        Placement::RemoteVm("lab2x1".into()),
    ] {
        // Exhaustive on purpose: a new `Placement` is a compile error on this line.
        match p {
            Placement::Host
            | Placement::Firecode
            | Placement::Remote(_)
            | Placement::RemoteVm(_) => {}
        }
        for vm_attach in [None, Some(PathBuf::from("/w"))] {
            let mut cfg = Config::for_this_box(std::path::Path::new("/w"));
            cfg.placement = p.clone();
            cfg.vm_attach = vm_attach.clone();
            assert_eq!(
                vm_build_note(&cfg),
                cfg.in_a_guest().then_some(VM_BUILD_BRIEF),
                "{p:?} with vm_attach {vm_attach:?} disagrees with `in_a_guest`"
            );
        }
    }
}

/// Three children minted at one instant get three ids: the id is the handle `task_result` collects by and it finds the
/// FIRST slot, so the other replies would exist, settle and be unreachable. The defect was a millisecond clock, so this
/// drives the same instant to a nanosecond, and both halves of the guard are exercised because either alone misses it.
#[test]
fn three_children_minted_at_one_instant_get_three_ids() {
    use letibot_sessionlog::registry::{Registry, SessionWiring};

    const NS: u128 = 1_700_000_000_000_000_000;
    let r = Registry::new();
    let mut handed: Vec<String> = Vec::new();
    let mint = |handed: &Vec<String>| {
        super::mint_sub_id_at(&r, "s-parent", NS, |id| handed.iter().any(|h| h == id))
    };

    let a = mint(&handed);
    handed.push(a.clone());
    let b = mint(&handed);
    handed.push(b.clone());
    let c = mint(&handed);
    assert_eq!(
        a,
        format!("s-parent-sub-{NS}"),
        "the first keeps the plain form"
    );
    assert_eq!(b, format!("s-parent-sub-{NS}-2"));
    assert_eq!(c, format!("s-parent-sub-{NS}-3"));
    assert_ne!(
        a, b,
        "two children, one id, is two answers nobody can collect"
    );
    assert_ne!(b, c);
    assert_ne!(a, c);

    // And the registry half: an id whose child is already ADOPTED is refused too, even
    // by a caller that believes nothing has been handed out.
    let adopted = super::mint_sub_id_at(&r, "s-parent", NS, |_| false);
    r.adopt(
        r.new_hub(adopted.clone()),
        "",
        SessionWiring::default(),
        None,
    )
    .expect("the first child adopts");
    let next = super::mint_sub_id_at(&r, "s-parent", NS, |_| false);
    assert_ne!(next, adopted);
}

/// A stored pair is an anchor on ONE conversation, and what came after it is added, never divided. Measured: a store
/// count of 940,211 paired as a RATIO with a rebuilt ledger of 1,486,369 came out 0.63 where the truth was 1.016, so a
/// session 1.46M tokens deep never compacted. As an anchor it grows with the conversation, so it does.
#[test]
fn a_stored_token_pair_is_used_only_for_the_conversation_it_measured() {
    // The pair that matches: both halves of one measurement.
    assert_eq!(
        super::recovered_scale(Some(940_211), Some(940_211), 940_211),
        Some((940_211, 940_211)),
    );
    // The row: an anchor at the conversation it measured, which the roll
    // then adds the later rows to - see the restart test below for the addition.
    assert_eq!(
        super::recovered_scale(Some(940_211), Some(950_000), 1_486_369),
        Some((950_000, 940_211)),
        "the count is anchored where it was taken, not paired with today's ledger"
    );
    // A stored ledger LONGER than the conversation in hand measured something else.
    assert_eq!(
        super::recovered_scale(Some(940_211), Some(1_486_369), 950_000),
        None
    );
    // A row written before v12 has no ledger to anchor to. Unverifiable is not
    // the same as wrong, but it IS the same as unmeasured - and the unscaled
    // window is the honest answer for unmeasured.
    assert_eq!(super::recovered_scale(Some(940_211), None, 940_211), None);
    // No provider count at all: a row whose turn never finished.
    assert_eq!(super::recovered_scale(None, Some(940_211), 940_211), None);
    // Zero is not a measurement of anything, on either side.
    assert_eq!(
        super::recovered_scale(Some(0), Some(940_211), 940_211),
        None
    );
    assert_eq!(super::recovered_scale(Some(940_211), Some(0), 0), None);
}

/// A killed subagent settles as STOPPED, not as having answered: an interrupted turn still returns the text it had
/// written, so a `task_result` calling that the child's last word would hand the parent a truncated answer with nothing
/// saying it was cut off.
#[test]
fn a_killed_subagent_settles_as_stopped_rather_than_as_an_answer() {
    use letibot_tools::builtins::task::TaskStatus;

    // Unkilled: the answer is the answer. This arm is here because the kill flag must
    // not become the relabelling of every completion that happens to follow one.
    let plain = TaskSlot::new("s-parent");
    plain.settle(TaskStatus::Done {
        answer: "half a sentence".into(),
        child: None,
    });
    assert!(matches!(
        &*plain.state.lock().expect("slot"),
        TaskStatus::Done { .. }
    ));

    let killed = TaskSlot::new("s-parent");
    killed.kill(&letibot_tools::builtins::task::StopBy::Person);
    killed.settle(TaskStatus::Done {
        answer: "half a sentence".into(),
        child: None,
    });
    match &*killed.state.lock().expect("slot") {
        TaskStatus::Failed { why } => assert!(
            why.contains("job_kill"),
            "the reason names the stop, so a reader can tell it from a crash: {why}"
        ),
        other => panic!("a killed subagent settled as {other:?}"),
    }

    // A real failure is not relabelled. The flag must not overwrite the child's
    // own reason for dying, which is the more useful sentence of the two.
    let failed = TaskSlot::new("s-parent");
    failed.kill(&letibot_tools::builtins::task::StopBy::Person);
    failed.settle(TaskStatus::Failed {
        why: "the model went away".into(),
    });
    assert!(matches!(
        &*failed.state.lock().expect("slot"),
        TaskStatus::Failed { why } if why.contains("went away")
    ));
}

/// A child's later answer is written where a restart reads it. The slot holds the newest one, and
/// the daemon that heard it is not the one that answers `task_result` afterwards; the row already said
/// what the first turn said, so the later answer goes beside it rather than over it.
#[test]
fn a_later_turns_answer_is_written_beside_the_first_one() {
    use crate::subagent_record::{RunStore, SubagentRecord};
    use letibot_tokencore::store::{Store, SubagentRun};
    use letibot_tools::builtins::task::TaskStatus;

    let dir = std::env::temp_dir().join(format!(
        "letibot-later-answer-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("sessions.db");
    let store = Store::open(&path).expect("the store");
    store
        .put_subagent_run(&SubagentRun {
            child_id: "s-1-sub-1".into(),
            parent_id: "s-1".into(),
            state: "running".into(),
            prompt: "do the thing".into(),
            spec_json: "{}".into(),
            instance: "i-1".into(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 1,
        })
        .expect("the child's row");

    let record = SubagentRecord {
        store: RunStore {
            at: path.clone().into(),
            cell: Default::default(),
        },
        child: "s-1-sub-1".into(),
        registry: letibot_sessionlog::registry::Registry::new(),
        pending: None,
    };
    let slot = TaskSlot::recorded("s-1", Some(record));
    slot.settle(TaskStatus::Done {
        answer: "the first answer".into(),
        child: None,
    });
    store.deliver_subagent_run("s-1-sub-1").expect("told");
    slot.spoke_again("the second answer");

    let row = store
        .subagent_run("s-1-sub-1")
        .expect("the read")
        .expect("the child's row");
    assert_eq!(
        row.later_answer.as_deref(),
        Some("the second answer"),
        "the answer of a turn after the settled one is the parent's last news of it, and it has to \
         outlive the daemon that heard it"
    );
    assert_eq!(
        row.outcome.as_deref(),
        Some("the first answer"),
        "the first answer stays where it was"
    );
    assert!(
        !row.delivered,
        "nobody has been handed this one: it is a settlement of its own"
    );
    assert_eq!(
        slot.newest_again().as_deref(),
        Some("the second answer"),
        "and this daemon still answers from the slot"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child nobody gave a model runs on its parent's - *"so if no local config, and no
/// model - default to the same"*. `local` only for a parent that is itself local.
#[test]
fn a_child_with_no_model_named_runs_on_its_parents_model() {
    let on = |name: &str, model: Option<&str>| {
        Some(crate::config::ProviderConfig {
            name: name.into(),
            model: model.map(str::to_string),
            api_key: None,
            thinking: false,
        })
    };
    // The parent's configuration as it is - its key with it, which no file holds here.
    let mut parent = on("deepseek", Some("deepseek-chat"));
    parent.as_mut().unwrap().api_key = Some("sk-only-in-memory".into());
    let m = inherited_spawn_model_in(None, &parent, Some(None))
        .expect("the parent's own model needs no lookup");
    let pc = m.provider.as_ref().expect("a provider child");
    assert_eq!(pc.name, "deepseek");
    assert_eq!(pc.model.as_deref(), Some("deepseek-chat"));
    assert_eq!(pc.api_key.as_deref(), Some("sk-only-in-memory"));
    assert_eq!(m.label, "deepseek/deepseek-chat");
    assert!(m.local.is_none(), "{}", m.label);

    // A parent on its own server gives `local` - the same model, which is the point.
    let l = inherited_spawn_model_in(None, &None, Some(Some(32768))).expect("local");
    assert_eq!(l.label, "local");
    assert_eq!(l.window, Some(32768));
    assert!(l.provider.is_none());
}

/// A child with no model named runs on the model its parent is RUNNING on, not the one the parent
/// opened on. The runner's `base` is a clone taken at open, so after a fallback moved the parent off
/// a dead account, every child it spawned still inherited the dead account and failed on its first
/// call - the first child dispatched for this very fix. The live model is a slot the harness writes
/// where the fact changes (`Harness::set_provider_now`), and the spawn reads it before `base`.
#[test]
fn a_child_inherits_the_model_its_parent_is_running_on_not_the_one_it_opened_on() {
    use crate::harness::children::HarnessTaskRunner;
    let on = |name: &str, model: &str| {
        Some(crate::config::ProviderConfig {
            name: name.into(),
            model: Some(model.into()),
            api_key: Some("sk-only-in-memory".into()),
            thinking: false,
        })
    };
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("child-live-model-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-live-model".into();
    base.provider = on("deepseek", "deepseek-flash");
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    // Opened on deepseek: that is what a child gets while nothing has moved the parent.
    let m = inherited_spawn_model_in(None, &runner.the_parents_model(), Some(None))
        .expect("the parent's own model needs no lookup");
    assert_eq!(m.label, "deepseek/deepseek-flash");
    // The parent's 402 moved it to glm-coding: `set_provider_now` writes the slot, and the
    // child follows the parent there rather than back onto the dead account.
    *runner.live_model.lock().unwrap_or_else(|e| e.into_inner()) = on("glm-coding", "glm-5.4");
    let m = inherited_spawn_model_in(None, &runner.the_parents_model(), Some(None))
        .expect("still its parent's own");
    assert_eq!(
        m.label, "glm-coding/glm-5.4",
        "THE DEFECT: a child inherited the model the parent OPENED on, not the one it runs on"
    );
    let pc = m.provider.as_ref().expect("a provider child");
    assert_eq!(
        pc.api_key.as_deref(),
        Some("sk-only-in-memory"),
        "key and all"
    );
    // And `/models local` after that: the slot's `None` IS the server, never `base`'s opening
    // cloud door - which is the model this session left twice over now.
    *runner.live_model.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let m = inherited_spawn_model_in(None, &runner.the_parents_model(), Some(Some(32768)))
        .expect("local needs no key");
    assert_eq!(
        m.label, "local",
        "THE DEFECT, the other way: a child fell back to the model the parent OPENED on"
    );
    assert!(m.provider.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other half: the harness writes that slot where the fact changes. A `/models` switch - which
/// is what a fallback's move goes through, once the turn ends - puts the new choice in the slot
/// before it says so, and `/models local` clears it; a child spawned after either reads the new
/// answer, not the opening one. The provider is built here and never called.
#[test]
fn a_switch_writes_the_slot_a_child_reads() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("live-model-write-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm-coding]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.session_id = "s-live-model-write".into();
    cfg.providers_file = Some(file);
    let on = |name: &str, model: &str| crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: Some("sk-only-in-memory".into()),
        thinking: false,
    };
    // Opened on local, so the slot starts empty, and every write below is the switch's own.
    cfg.provider = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h =
        Harness::open(&parts, cfg, Hub::new("s-live-model-write")).expect("the session opens");
    assert!(
        h.live_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "opened on the server: nothing to inherit but `local`"
    );
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the switch");
    assert_eq!(
        h.live_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|p| p.name.as_str()),
        Some("deepseek"),
        "THE DEFECT: a switch that never reached the slot leaves every later child on the model the \
                 session opened on"
    );
    h.set_provider(Some(on("glm-coding", "glm-5.4")))
        .expect("the fallback's move");
    let live = h
        .live_model
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        live.as_ref().map(|p| (p.name.as_str(), p.model.as_deref())),
        Some(("glm-coding", Some("glm-5.4"))),
        "the slot follows the move, model and all"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child whose thread ends in failure leaves its worktree reaped: the one exit every refused,
/// failed and killed child takes is `finish_child_thread`, and nothing else removed the trees those
/// children left. The branch keeps its commits, and a tree with uncommitted work is kept.
#[test]
fn a_failed_child_leaves_no_worktree_and_keeps_its_branch() {
    let root = std::env::temp_dir().join(format!("letibot-reap-{}-{}", std::process::id(), {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let git = |args: &[&str]| {
        let out = letibot_tools::testing::git(&root)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    // Beside the repository rather than where `worktree_path` would put them: the layout rule keeps
    // the trees of a repository under its PARENT, which for a temp repository is shared by every run.
    let slug = "reap-me";
    let path = root.join(format!("wt-{slug}"));
    let path = path.to_str().expect("utf-8 path").to_string();
    let branch = letibot_tools::builtins::task::worktree_branch(slug);
    super::git_in(
        root.to_str().unwrap(),
        &["worktree", "add", "-q", &path, "-b", &branch, "HEAD"],
    )
    .expect("the worktree is created");
    let placement = letibot_tools::builtins::task::WorktreePlacement {
        path: path.clone(),
        branch: branch.clone(),
        base_sha: super::git_in(root.to_str().unwrap(), &["rev-parse", "HEAD"]).expect("base"),
        main_tree: false,
    };

    // A failure: the tree goes and the branch stays, at the commit the child made.
    std::fs::write(std::path::Path::new(&path).join("a.txt"), "two\n").expect("write");
    // Through the fixture's own git, which carries an identity and no signing: a commit made with
    // the box's own config depends on what the operator's `~/.gitconfig` says.
    let made = letibot_tools::testing::git(std::path::Path::new(&path))
        .args(["-c", "commit.gpgsign=false", "commit", "-qam", "the work"])
        .output()
        .expect("git");
    assert!(
        made.status.success(),
        "the child's commit: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let head = super::git_in(&path, &["rev-parse", "HEAD"]).expect("its head");
    // A daemon that is not stopping: this child's failure is its own, so its tree is debris.
    let registry = letibot_sessionlog::registry::Registry::new();
    let slot = TaskSlot::new("s-parent");
    slot.set_deliverable(deliverable::Deliverable::of(&placement));
    finish_child_thread(
        &slot,
        Err("the provider refused the request".into()),
        &registry,
    );
    assert!(
        matches!(
            slot.status(),
            letibot_tools::builtins::task::TaskStatus::Failed { .. }
        ),
        "the child failed: {:?}",
        slot.status()
    );
    assert!(
        !std::path::Path::new(&path).exists(),
        "the worktree a failed child left is debris and is reaped"
    );
    assert_eq!(
        super::git_in(root.to_str().unwrap(), &["rev-parse", &branch]).expect("the branch"),
        head,
        "the branch keeps what the child committed"
    );

    // And a tree that still holds uncommitted work is kept: that is what makes reaping safe.
    let path2 = root.join("wt-keep-me");
    let path2 = path2.to_str().expect("utf-8 path").to_string();
    let branch2 = letibot_tools::builtins::task::worktree_branch("keep-me");
    super::git_in(
        root.to_str().unwrap(),
        &["worktree", "add", "-q", &path2, "-b", &branch2, "HEAD"],
    )
    .expect("a second worktree");
    std::fs::write(std::path::Path::new(&path2).join("a.txt"), "three\n").expect("write");
    let kept = TaskSlot::new("s-parent");
    kept.set_deliverable(deliverable::Deliverable::of(
        &letibot_tools::builtins::task::WorktreePlacement {
            path: path2.clone(),
            branch: branch2.clone(),
            base_sha: String::new(),
            main_tree: false,
        },
    ));
    finish_child_thread(&kept, Err("a turn that blew up".into()), &registry);
    assert!(
        std::path::Path::new(&path2).exists(),
        "a tree with uncommitted work is not reaped"
    );

    // A child that ANSWERED and then parked keeps its tree, whatever its last turn did: the
    // parent was told the branch is at this path, and `later_turn` settles the same slot when a
    // `task_message` turn fails. That is not the turn the child was started for.
    let path3 = root.join("wt-answered");
    let path3 = path3.to_str().expect("utf-8 path").to_string();
    let branch3 = letibot_tools::builtins::task::worktree_branch("answered");
    super::git_in(
        root.to_str().unwrap(),
        &["worktree", "add", "-q", &path3, "-b", &branch3, "HEAD"],
    )
    .expect("a third worktree");
    let parked = TaskSlot::new("s-parent");
    parked.set_deliverable(deliverable::Deliverable::of(
        &letibot_tools::builtins::task::WorktreePlacement {
            path: path3.clone(),
            branch: branch3.clone(),
            base_sha: String::new(),
            main_tree: false,
        },
    ));
    parked.settle(letibot_tools::builtins::task::TaskStatus::Done {
        answer: "the branch is here".into(),
        child: None,
    });
    parked.settle(letibot_tools::builtins::task::TaskStatus::Failed {
        why: "the provider refused the request".into(),
    });
    finish_child_thread(&parked, Ok("the branch is here".into()), &registry);
    assert!(
        std::path::Path::new(&path3).exists(),
        "a parked child whose last turn failed still has the tree its answer named"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A child the daemon's orderly stop ended keeps its tree. The stop is the daemon's ending and
/// not the child's: its row stays `running`, and the next daemon resumes it into this worktree, so a
/// reap here would resume a child into a directory that is gone.
#[test]
fn a_child_the_orderly_stop_ended_keeps_its_worktree() {
    let root = std::env::temp_dir().join(format!("letibot-keep-{}-{}", std::process::id(), {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let git = |args: &[&str]| {
        let out = letibot_tools::testing::git(&root)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "one\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    let path = root.join("wt-stopped");
    let path = path.to_str().expect("utf-8 path").to_string();
    let branch = letibot_tools::builtins::task::worktree_branch("stopped");
    super::git_in(
        root.to_str().unwrap(),
        &["worktree", "add", "-q", &path, "-b", &branch, "HEAD"],
    )
    .expect("the worktree is created");
    let placement = letibot_tools::builtins::task::WorktreePlacement {
        path: path.clone(),
        branch,
        base_sha: super::git_in(root.to_str().unwrap(), &["rev-parse", "HEAD"]).expect("base"),
        main_tree: false,
    };

    let slot = TaskSlot::new("s-parent");
    slot.set_deliverable(deliverable::Deliverable::of(&placement));
    let registry = letibot_sessionlog::registry::Registry::new();
    // The orderly stop, before the child's turn winds down: the same order `Registry::close` keeps
    // and the one the record's own `settled` reads.
    registry.close();
    finish_child_thread(&slot, Err("the daemon is stopping".into()), &registry);
    assert!(
        matches!(
            slot.status(),
            letibot_tools::builtins::task::TaskStatus::Failed { .. }
        ),
        "the turn was ended by the stop, so the slot is not an answer: {:?}",
        slot.status()
    );
    assert!(
        std::path::Path::new(&path).exists(),
        "a child the next daemon resumes keeps the tree it is resumed into"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A child refused before it opened is a failure `task_result` can read, at once: the refusal returned before
/// `AnswerOnce` existed, the thread dropped the sentence, and the slot read `Running` with nothing behind it. The
/// operator's report of that: it hanged on task_result.
#[test]
fn a_child_refused_before_it_opened_settles_its_slot_with_the_reason() {
    use letibot_tools::builtins::task::TaskStatus;
    let refused = TaskSlot::new("s-parent");
    let registry = letibot_sessionlog::registry::Registry::new();
    finish_child_thread(
        &refused,
        Err("model `nope` is not one this daemon can run".into()),
        &registry,
    );
    match refused.status() {
        TaskStatus::Failed { why } => assert!(why.contains("nope"), "{why}"),
        other => panic!("a refused child still reads {other:?} — task_result would wait"),
    }

    // A slot the child's own path settled keeps that, answer or failure: the thread's
    // fallback is for the case nothing spoke, not a second opinion.
    let answered = TaskSlot::new("s-parent");
    answered.settle(TaskStatus::Done {
        answer: "the child's own answer".into(),
        child: None,
    });
    finish_child_thread(&answered, Err("a later error".into()), &registry);
    assert!(
        matches!(answered.status(), TaskStatus::Done { ref answer, .. } if answer == "the child's own answer"),
        "{:?}",
        answered.status()
    );

    // And an Ok return changes nothing: `AnswerOnce` already said it.
    let ok = TaskSlot::new("s-parent");
    ok.settle(TaskStatus::Failed {
        why: "the child's own failure".into(),
    });
    finish_child_thread(&ok, Ok(String::new()), &registry);
    assert!(
        matches!(ok.status(), TaskStatus::Failed { ref why } if why == "the child's own failure"),
        "{:?}",
        ok.status()
    );
}

use crate::harness::children::HarnessTaskRunner;
use letibot_tools::builtins::task::{Placement, TaskSpec};

/// A runner over the byte vocabulary whose parent has a hub in the registry - the shape a spawn
/// publishes its row on. A child that never opens a session tokenizes nothing, so no GGUF is
/// apparatus here; and with no store, nothing is recorded.
fn a_parent_with_a_hub(tag: &str) -> (HarnessTaskRunner, Arc<letibot_sessionlog::Hub>, PathBuf) {
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry
        .create_under("s-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    // The daemon's server window as a session that measured it knows it: with nobody's number,
    // a child inheriting `local` is refused before its turn for having no window to plan against.
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    (runner, hub, dir)
}

/// A spawn that asks for this box in so many words, so `[seat] default` has no say in where it goes.
fn a_host_spec() -> TaskSpec {
    TaskSpec {
        placement: Placement::Host,
        placement_asked: true,
        ..TaskSpec::default()
    }
}

/// The slot a handle knocks on, as the runner's own list holds it.
fn the_slot(runner: &HarnessTaskRunner, handle: &str) -> Arc<TaskSlot> {
    runner
        .slots
        .lock()
        .expect("task slots")
        .iter()
        .find(|(h, _)| h == handle)
        .map(|(_, s)| s.clone())
        .expect("the handle's slot")
}

/// The child's rows as the parent's hub holds them, oldest first: the state word and the words.
fn the_childs_rows(hub: &letibot_sessionlog::Hub, handle: &str) -> Vec<(String, String)> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match e.event {
            letibot_sessionlog::SessionEvent::Subagent {
                subagent_id,
                state,
                prompt,
                ..
            } if subagent_id == handle => Some((state, prompt)),
            _ => None,
        })
        .collect()
}

/// The tree's running places, as the caps count them: running children and waiters.
fn places(runner: &HarnessTaskRunner) -> (usize, usize) {
    let (running, _, waiting) = runner
        .trees
        .admission
        .snapshot(crate::harness::admission::tree_key(&runner.slots));
    (running, waiting)
}

/// A child of this session that PARKED: store-only, no hub, and its slot still in the tree's list.
/// A message to it starts a turn, which is why it takes a running place.
fn a_parked_child(runner: &HarnessTaskRunner, handle: &str) -> Arc<TaskSlot> {
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("parked-one"));
    slot.mark_parked();
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    slot
}

/// R533 (from R497): a message takes a running place BEFORE the child is reopened and before
/// anything is queued, and every failure after that used to leave the permit on the slot for the
/// daemon's life - a place held by a turn that never started. `max_running` such failures and the
/// tree had no free place and nothing running, and every later spawn waited in `admit_or_wait` for
/// ever. The place is a guard's now, and a delivery that fails gives it back.
#[test]
fn a_message_that_cannot_reopen_its_child_gives_the_place_back() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (mut runner, _hub, dir) = a_parent_with_a_hub("place-reopen-fails");
    runner.base.leticode.subagents.max_running = Some(1);
    let handle = "s-parent-sub-parked";
    // A parked child this fixture's registry holds no resumable row for, which is the first
    // failure arm: the place is taken, and then `reopen_parked` finds nothing to reopen.
    a_parked_child(&runner, handle);
    assert_eq!(places(&runner), (0, 0), "nothing is running yet");

    let said = runner
        .send(handle, "carry on with the second half")
        .expect_err("a child the store cannot reopen takes no message");
    assert!(
        said.contains("the store has no row for it now"),
        "the refusal is the reopen's own: {said}"
    );
    assert_eq!(
        places(&runner),
        (0, 0),
        "the place the message took went back with it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second arm of the same guard: the place is taken, the child's queue takes the message, and
/// the wake finds the hub closed - no turn will be started, so the place is not the child's either.
#[test]
fn a_message_whose_wake_finds_the_hub_closed_gives_the_place_back() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (mut runner, _hub, dir) = a_parent_with_a_hub("place-wake-closed");
    runner.base.leticode.subagents.max_running = Some(1);
    let handle = "s-parent-sub-idle";
    // An idle child: live in the registry with no turn in flight and no place of its own, which is
    // exactly the child a message starts a turn of. Its hub then closes under the message.
    let hub = runner
        .registry
        .create_under(handle, "the idle child", Default::default(), None)
        .expect("the child's hub");
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), Arc::new(TaskSlot::new("s-parent"))));
    hub.close();

    let said = runner
        .send(handle, "carry on with the second half")
        .expect_err("a closed hub takes no turn");
    assert!(said.contains("its session went away"), "{said}");
    assert_eq!(
        places(&runner),
        (0, 0),
        "the place the message took went back with it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The queued door's half of the same defect: `when_full = queue` writes the intent, waits for a
/// place, and only THEN tries to reopen the child. A delivery that fails at that point left the
/// place the waiter had just won on the slot, and the tree one place shorter for the daemon's life.
#[test]
fn a_waiting_message_whose_delivery_fails_gives_its_place_back() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (mut runner, _hub, dir) = a_parent_with_a_hub("place-queued-fails");
    runner.base.leticode.subagents.max_running = Some(1);
    runner.base.leticode.subagents.when_full = Some(crate::leticode_config::WhenFull::Queue);
    let handle = "s-parent-sub-parked";
    a_parked_child(&runner, handle);

    // The tree's one place, taken by something else, so the message has to queue behind it.
    let holder = runner
        .trees
        .admission
        .try_admit(
            crate::harness::admission::tree_key(&runner.slots),
            runner.base.leticode.child_limits(),
        )
        .expect("the tree has one place");
    let said = runner
        .send(handle, "carry on with the second half")
        .expect("a message that waits for a place is an answer");
    assert!(said.contains("running place"), "{said}");
    assert!(
        crate::testing::wait_until(std::time::Duration::from_secs(20), || places(&runner).1
            == 1),
        "the message waits for a place: {:?}",
        places(&runner)
    );

    // The place frees: the waiter takes it, and then cannot reopen the child it was for.
    drop(holder);
    assert!(
        crate::testing::wait_until(std::time::Duration::from_secs(20), || places(&runner).1
            == 0),
        "the waiter took the place it waited for: {:?}",
        places(&runner)
    );
    assert!(
        crate::testing::wait_until(std::time::Duration::from_secs(20), || places(&runner).0
            == 0),
        "the place the failed delivery took went back with it: {:?}",
        places(&runner)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child of this session the runner holds NO slot for - its thread and its row are gone and the
/// store's row is all that is left - still needs an owner for the place a message takes, so the
/// runner mints one. A delivery that then fails has to take it out again: nothing else would ever
/// settle it, and the tree's listing would keep a child nothing is running.
#[test]
fn a_minted_slot_for_a_message_that_never_arrived_is_taken_out_again() {
    use letibot_sessionlog::registry::{SessionSource, StoredBrief};
    use letibot_tools::builtins::task::TaskRunner as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A store that has the child's row when the message is judged and has lost it by the reopen -
    /// which is what an archive between the two reads looks like.
    struct TwiceRead(AtomicUsize);
    impl SessionSource for TwiceRead {
        fn list(&self) -> Vec<StoredBrief> {
            Vec::new()
        }
        fn lookup(&self, id: &str) -> Option<StoredBrief> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Some(StoredBrief {
                    session_id: id.to_string(),
                    title: "the parked child".into(),
                    items: 4,
                    last_activity_ms: 0,
                    wiring: Default::default(),
                    parent_session_id: Some("s-parent".into()),
                    context_tokens: None,
                    context_cached: None,
                    stored_end: None,
                    nags_paused: None,
                    waits_on_operator: 0,
                    pending: Vec::new(),
                    slug: "parked-one".into(),
                    origin: letibot_sessionlog::SessionOrigin::Operator,
                    role: String::new(),
                    forked_from: None,
                }),
                _ => None,
            }
        }
    }

    let (mut runner, _hub, dir) = a_parent_with_a_hub("place-minted-slot");
    runner.base.leticode.subagents.max_running = Some(1);
    runner
        .registry
        .set_source(Arc::new(TwiceRead(AtomicUsize::new(0))));
    let handle = "s-parent-sub-recorded";
    assert!(
        !runner
            .slots
            .lock()
            .expect("task slots")
            .iter()
            .any(|(h, _)| h == handle),
        "this child has no slot to start with"
    );

    let said = runner
        .send(handle, "carry on with the second half")
        .expect_err("a child the store lost takes no message");
    assert!(
        said.contains("the store has no row for it now"),
        "the refusal is the reopen's own: {said}"
    );
    assert_eq!(
        places(&runner),
        (0, 0),
        "the place the message took went back with it"
    );
    assert!(
        !runner
            .slots
            .lock()
            .expect("task slots")
            .iter()
            .any(|(h, _)| h == handle),
        "and the slot minted to hold that place came out of the tree's table with it"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R533 (from b273c8beb): the `stopping` row is answered by the child's thread as it leaves, and the
/// one interleaving that was left open is the narrow one - the thread said its terminal word (which
/// clears the bit the row was spoken for with), the exit door asked and found nothing, and `mark_exited`
/// has not happened yet. A `stopping` published in THAT window was a word nothing answered, and `job_kill`
/// spent the bit saying it, so the row hung on `stopping` for ever. The door that says the row answers
/// its own when the exit is behind it.
#[test]
fn a_stopping_row_said_after_the_exit_door_is_answered_by_its_own_door() {
    let (runner, hub, dir) = a_parent_with_a_hub("stopping-after-exit");
    let handle = "s-parent-sub-stopped";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("night-lubuntu1"));
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    runner.registry.announce_spawn(handle);
    // The child's own terminal word, which is what clears the `stopping` bit, and then its exit
    // door - the ask that finds nothing to answer and the note that it will never ask again.
    hub.publish(letibot_sessionlog::SessionEvent::Subagent {
        subagent_id: handle.to_string(),
        state: "failed".to_string(),
        prompt: "the turn failed".to_string(),
        role: String::new(),
        task: String::new(),
        model: String::new(),
        answer: None,
        slug: "night-lubuntu1".to_string(),
    });
    slot.an_ending_has_been_said();
    runner.end_the_childs_thread(handle, &slot, Err("the turn failed".to_string()));
    // The window: the thread's exit door is behind it and `mark_exited` has not landed.
    assert!(
        !slot.has_exited(),
        "the fixture stands in the narrow window this test is about"
    );

    runner.publish_stopping(handle, &slot);

    let states: Vec<String> = the_childs_rows(&hub, handle)
        .into_iter()
        .map(|(state, _)| state)
        .collect();
    assert_eq!(
        states.last().map(String::as_str),
        Some("failed"),
        "a killed child's row does not hang on `stopping`: {states:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child refused in setup never opens a session, so no turn ever published its ending: the pane
/// had no row for it (or `queued` for ever) while `task_result` already said why. The thread's exit
/// publishes the ending the slot settles with - once, and carrying the refusal's own words.
///
/// The inducement is a perimeter table nobody declared, and not a model word: since R511 a name no
/// door answers is refused by `start`, BEFORE the thread exists, so it would say nothing about a
/// thread's exit. The perimeter is composed on the thread, which is what this pins.
#[test]
fn a_child_refused_in_setup_publishes_its_failure_on_the_parents_hub() {
    use letibot_tools::builtins::task::{TaskRunner as _, TaskStatus};
    let (runner, hub, dir) = a_parent_with_a_hub("child-refused-in-setup");
    let spec = TaskSpec {
        perimeter: Some("no-such-table".into()),
        ..a_host_spec()
    };
    let handle = runner
        .start("count the files", &spec)
        .expect("the spawn is admitted; the perimeter is the thread's refusal");
    let slot = the_slot(&runner, &handle);
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    let rows = the_childs_rows(&hub, &handle);
    let failed: Vec<&(String, String)> = rows.iter().filter(|(s, _)| s == "failed").collect();
    assert_eq!(failed.len(), 1, "one row, and it is the ending: {rows:?}");
    assert!(
        failed[0].1.contains("no `[perimeter.no-such-table]` table"),
        "the row carries the refusal's words: {rows:?}"
    );
    assert!(
        matches!(slot.status(), TaskStatus::Failed { ref why } if *why == failed[0].1),
        "the row says what the slot settled with: {:?}",
        slot.status()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R511, the mirror half of this file's oldest model fixture: a model word no door answers is
/// refused by `start` ITSELF, before a handle is minted, and the sentence names the doors there are.
#[test]
fn a_model_word_no_door_answers_is_refused_before_a_child_exists() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, hub, dir) = a_parent_with_a_hub("child-refused-at-the-call");
    let spec = TaskSpec {
        model: Some("no-such-model".into()),
        ..a_host_spec()
    };
    let why = runner
        .start("count the files", &spec)
        .expect_err("no door answers `no-such-model`");
    assert!(
        why.contains("nothing was spawned on `no-such-model`"),
        "the refusal is `/models`' own, fix line included: {why}"
    );
    assert!(
        why.contains("The doors this box can answer on"),
        "and it names the doors that exist: {why}"
    );
    assert!(
        runner.slots.lock().expect("task slots").is_empty(),
        "nothing was minted, so there is no handle and no row"
    );
    assert!(
        hub.retained().is_empty(),
        "and nothing on the parent's pane"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R484, the mirror half of the mix-up: a MACHINE typed where a provider belongs. `model:
/// lab2x1/gpt` is refused as no such provider, which is true and no use — the word is in
/// hosts.toml, and what the caller needs is the argument it belongs in.
#[test]
fn a_model_that_names_a_host_says_where_that_word_lives() {
    let hosts = vec!["lab2x1".to_string()];
    let said = super::super::children::host_instead("lab2x1/gpt-5", &hosts)
        .expect("a host the operator declared");
    assert!(said.contains("is a host"), "{said}");
    assert!(said.contains("hosts.toml"), "{said}");
    assert!(said.contains("where: host:lab2x1"), "{said}");
    // The word before the `/` is the one that counts, and a host's name matches however typed.
    assert!(super::super::children::host_instead("LAB2X1", &hosts).is_some());
    // A word no host answers to gains nothing: the old refusal stands on its own.
    assert!(
        super::super::children::host_instead("deepseek/deepseek-flash", &hosts).is_none(),
        "a provider's name is not a host"
    );
}

/// A child the cap parked and a kill then took never ran `run_to_completion`, so nothing said how
/// it ended and its row read `queued, not started` for ever. The exit publishes the ending the slot
/// settles with, once, after the spawn's own `queued`.
#[test]
fn a_child_stopped_while_queued_publishes_its_ending_once() {
    use crate::harness::children::{QUEUED_NOTE, QUEUED_STATE, QUEUED_STOP};
    use crate::leticode_config::WhenFull;
    use letibot_tools::builtins::task::{TaskRunner as _, TaskStatus};
    let (mut runner, hub, dir) = a_parent_with_a_hub("child-stopped-while-queued");
    // One place per tree, and a running child holds it: the next spawn queues behind it.
    runner.base.leticode.subagents.max_running = Some(1);
    runner.base.leticode.subagents.when_full = Some(WhenFull::Queue);
    let limits = runner.base.leticode.child_limits();
    let tree = crate::harness::admission::tree_key(&runner.slots);
    let _running = runner
        .trees
        .admission
        .try_admit(tree, limits)
        .expect("the one place");
    let handle = runner
        .start("count the files", &a_host_spec())
        .expect("the spawn queues rather than refusing");
    let slot = the_slot(&runner, &handle);
    assert_eq!(
        the_childs_rows(&hub, &handle),
        vec![(QUEUED_STATE.to_string(), QUEUED_NOTE.to_string())],
        "the spawn said `queued`"
    );
    runner.kill(&handle).expect("a queued child can be stopped");
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    let rows = the_childs_rows(&hub, &handle);
    assert_eq!(rows.len(), 2, "`queued`, then the ending: {rows:?}");
    assert_eq!(
        rows[1],
        ("failed".to_string(), QUEUED_STOP.to_string()),
        "THE DEFECT: the row still says queued after the child was stopped while queued"
    );
    assert!(
        matches!(slot.status(), TaskStatus::Failed { ref why } if why == QUEUED_STOP),
        "{:?}",
        slot.status()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A parent with a store under it and one place per tree, so the next spawn queues: a queued child
/// is stopped with no turn, no hub and no model in flight, which is the one shape in which a stop's
/// CAUSE can be read with nothing else deciding the row. Returns the parent's runner, the child's
/// handle and slot, and a second reader of the same store.
fn a_parent_with_a_queued_child(
    tag: &str,
) -> (HarnessTaskRunner, String, Arc<TaskSlot>, Store, PathBuf) {
    let (runner, handle, slot, store, dir, place) = a_queued_child(tag);
    // The place goes back as the fixture returns, which is what the tests below expect: the child is
    // queued NOW, and whether it starts later is not their subject.
    drop(place);
    (runner, handle, slot, store, dir)
}

/// The same parent and child, with the ONE place still in the caller's hand: while the permit lives
/// the child cannot start, which is what a test that opens a session before its kill needs.
fn a_queued_child(
    tag: &str,
) -> (
    HarnessTaskRunner,
    String,
    Arc<TaskSlot>,
    Store,
    PathBuf,
    crate::harness::admission::Permit,
) {
    use crate::leticode_config::WhenFull;
    use letibot_tools::builtins::task::TaskRunner as _;
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    // The record lives in a store before the runner is built: the child's own record is made from
    // this config, and a stop has to land in the same file the parent's door reads.
    base.store = Some(dir.join("sessions.db"));
    base.leticode.subagents.max_running = Some(1);
    base.leticode.subagents.when_full = Some(WhenFull::Queue);
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create_under("s-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    let limits = runner.base.leticode.child_limits();
    let tree = crate::harness::admission::tree_key(&runner.slots);
    let place = runner
        .trees
        .admission
        .try_admit(tree, limits)
        .expect("the one place");
    let handle = runner
        .start("count the files", &a_host_spec())
        .expect("the spawn queues rather than refusing");
    let slot = the_slot(&runner, &handle);
    let store = Store::open(&dir.join("sessions.db")).expect("the store");
    (runner, handle, slot, store, dir, place)
}

/// The row as the store holds it, ready to assert on: the state word and the cause beside it.
fn the_rows_cause(store: &Store, handle: &str) -> (String, Option<String>) {
    let run = store
        .subagent_run(handle)
        .expect("the row reads")
        .expect("a spawn writes its row");
    (run.state, run.stopped_by)
}

/// `job_kill` from the parent is the one stop that ends the child for good, and the row says whose
/// it was: the state word alone could not tell this apart from the daemon closing the session.
#[test]
fn a_child_its_parent_job_killed_refuses_and_names_the_parent() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, handle, slot, store, dir) = a_parent_with_a_queued_child("stop-cause-parent-kill");
    runner.kill(&handle).expect("a queued child can be stopped");
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        ("killed".to_string(), Some("parent".to_string())),
        "the row says whose stop this was"
    );
    let why = runner
        .resume(&handle)
        .expect_err("a parent's own kill is final");
    assert!(why.contains("stopped by its parent"), "{why}");
    assert!(
        why.contains("s-parent"),
        "the refusal names the parent: {why}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The word `person` is written by a door, not by a fixture. The door a person reaches is a head's
/// stop of the session: the interrupt that head's connection submits carries `StopCause::Person`
/// (decided at ATTACH from the role), and the court's arm hands it to `stop_children`. This is that
/// cause, over the runner that owns the queued child, so the row is written the way the daemon
/// writes it. A parent asking for that child back is refused the same way, and the sentence says a
/// person stopped it.
#[test]
fn a_child_a_person_job_killed_refuses_and_says_a_person() {
    use letibot_sessionlog::peer::Role;
    use letibot_sessionlog::stop::StopCause;
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, handle, slot, store, dir) = a_parent_with_a_queued_child("stop-cause-person-kill");
    // The cause the court's arm makes from the interrupt a person's own head submitted.
    let by = crate::stop_cause::into_stop_by(StopCause::at_a_head(Role::Operator, "tui"));
    assert_eq!(
        by,
        letibot_tools::builtins::task::StopBy::Person,
        "a person's connection is a person's stop"
    );
    let stopped = runner.stop_all(by);
    assert_eq!(stopped.len(), 1, "the runner stops the child it owns");
    assert!(
        stopped[0].1.is_ok(),
        "the stop went through: {:?}",
        stopped[0].1
    );
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        ("killed".to_string(), Some("person".to_string())),
        "a head's stop of the session is a person's act on its child, and the row keeps the word"
    );
    let why = runner
        .resume(&handle)
        .expect_err("a person's kill is final");
    assert!(why.contains("stopped by a person"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session ABOVE the parent stopped the child: a grandparent's `job_kill` reaching a grandchild.
/// The runner that answers is the ACTOR's - it is not the child's parent, and it can see the slot
/// only because the tree shares one place. The row names the actor, and the refusal says whose stop
/// it was. The chain is a real one: the child's slot names its parent, and the parent's slot names
/// the grandparent, which is the fact that makes `ancestor` true rather than assumed.
#[test]
fn a_grandparents_stop_names_the_actor_and_not_a_person() {
    use letibot_tools::builtins::task::{StopBy, TaskRunner as _};
    let (runner, handle, slot, store, dir) =
        a_parent_with_a_queued_child("stop-cause-ancestor-kill");
    // The chain: the parent is itself a child of the session that will act.
    runner
        .slots
        .lock()
        .expect("task slots")
        .push(("s-parent".into(), Arc::new(TaskSlot::new("s-grandparent"))));
    // The actor's own runner: the same store and the same tree's slots, a different session behind
    // the door. This is what `job_kill` reaches when a session above the parent asks for a child
    // below its line.
    let mut above = Config::for_this_box(&dir);
    at_always_ask(&mut above);
    above.session_id = "s-grandparent".into();
    above.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&above).expect("the byte vocabulary needs no file");
    let mut stranger =
        HarnessTaskRunner::for_enqueue(&parts, above, runner.registry.clone(), Vec::new());
    stranger.slots = runner.slots.clone();
    stranger
        .kill(&handle)
        .expect("a session above the parent can stop the child");
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        (
            "killed".to_string(),
            Some("ancestor:s-grandparent".to_string())
        ),
        "the row names the session that acted, and the parent is not it"
    );
    assert_eq!(
        slot.stop_cause(),
        StopBy::Ancestor("s-grandparent".to_string()),
        "the slot holds the cause the row does, so a settlement cannot rewrite it to anything else"
    );
    // The parent is the one that asks for the child back, and what it is told names the actor.
    let why = runner
        .resume(&handle)
        .expect_err("an ancestor's stop is final, like a parent's");
    assert!(
        why.contains("s-grandparent"),
        "the refusal names the session that stopped it: {why}"
    );
    assert!(
        !why.contains("by a person"),
        "and it does not claim a person did the thing: {why}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stop by a session that is NOT above the child is refused, and nothing is written. The slot list
/// is the whole tree's, so a child can name its own parent and a sibling can name a sibling; filing
/// either as an ancestor was a false sentence ("a session above its parent", which it was not) and a
/// FINAL one, so the child's row said somebody above it had ended it when nobody had.
#[test]
fn a_session_that_is_not_above_the_child_stops_nothing() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, handle, slot, store, dir) = a_parent_with_a_queued_child("stop-cause-sibling");
    // The shape: two children of one parent, and the caller is the other one. Its own slot names the
    // parent, so the walk goes child B -> parent, which is not the caller.
    runner.slots.lock().expect("task slots").push((
        "s-parent-sub-sibling".into(),
        Arc::new(TaskSlot::new("s-parent")),
    ));
    let mut meta = Config::for_this_box(&dir);
    at_always_ask(&mut meta);
    meta.session_id = "s-parent-sub-sibling".into();
    meta.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&meta).expect("the byte vocabulary needs no file");
    let mut sibling =
        HarnessTaskRunner::for_enqueue(&parts, meta, runner.registry.clone(), Vec::new());
    sibling.slots = runner.slots.clone();
    let why = sibling
        .kill(&handle)
        .expect_err("a sibling is not above its brother");
    assert!(why.contains("not below"), "{why}");
    assert!(why.contains("Nothing was stopped"), "{why}");
    assert!(
        !slot.was_killed(),
        "a refusal that marked the slot would be the same false act, one field over"
    );
    assert_eq!(
        the_rows_cause(&store, &handle).1,
        None,
        "and no cause was written for a stop that did not happen"
    );
    // The caller's own parent is the other direction, and it is just as false.
    runner
        .slots
        .lock()
        .expect("task slots")
        .push(("s-parent".into(), Arc::new(TaskSlot::new("s-parent"))));
    let mut child = Config::for_this_box(&dir);
    at_always_ask(&mut child);
    child.session_id = handle.clone();
    let parts = Parts::load(&child).expect("the byte vocabulary needs no file");
    let mut upward =
        HarnessTaskRunner::for_enqueue(&parts, child, runner.registry.clone(), Vec::new());
    upward.slots = runner.slots.clone();
    let why = upward
        .kill("s-parent")
        .expect_err("a child does not stop its parent");
    assert!(why.contains("not below"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The walk itself, as a value: a grandchild is below its grandparent through the parent's own
/// row, a sibling is nobody's ancestor, and a session the list has never heard of is above nothing.
#[test]
fn the_ownership_walk_answers_who_is_above_whom() {
    let slots = vec![
        // `s-mid` is a child of `s-root`, and `s-mid-sub-1` a child of `s-mid`.
        ("s-mid".to_string(), Arc::new(TaskSlot::new("s-root"))),
        ("s-mid-sub-1".to_string(), Arc::new(TaskSlot::new("s-mid"))),
        (
            "s-root-sub-2".to_string(),
            Arc::new(TaskSlot::new("s-root")),
        ),
    ];
    assert!(
        below(&slots, "s-mid", "s-root"),
        "a child is below its parent"
    );
    assert!(
        below(&slots, "s-mid-sub-1", "s-root"),
        "a grandchild is below its grandparent, through the parent's row"
    );
    assert!(
        !below(&slots, "s-root-sub-2", "s-mid"),
        "a sibling is not below its brother"
    );
    assert!(
        !below(&slots, "s-mid", "s-mid-sub-1"),
        "a parent is not below its child"
    );
    assert!(
        !below(&slots, "s-mid", "s-stranger"),
        "a stranger is above nothing"
    );
    assert!(
        !below(&slots, "s-nobody", "s-root"),
        "an unknown handle is above nothing"
    );
    // An ordinary top of a tree: the walk reaches a session the list has no entry for and stops.
    assert!(!below(&slots, "s-mid", "s-nothing-above"));
}

/// A handle with no slot of its own is ANSWERED, not hung on. `kill` chooses the cause under the
/// slot table's lock and `kill_by` takes that same table; a `std::sync::Mutex` is not reentrant, so
/// holding it across the call was a deadlock on exactly the child that has no slot - one whose
/// record was never written, which is a child a parent still asks `job_kill` about (measured:
/// `restart_restore::a_child_whose_record_was_never_written_is_still_listed_and_readable` sat in
/// `Mutex::lock_contended` under `--features local`).
#[test]
fn a_handle_with_no_slot_is_answered_and_not_hung_on() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, _hub, dir) = a_parent_with_a_hub("stop-cause-no-slot");
    let why = runner
        .kill("s-parent-sub-never-written")
        .expect_err("a handle nothing is running is refused");
    assert!(
        why.contains("no subagent") || why.contains("nothing is running"),
        "the refusal names the handle and says nothing is running: {why}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A person's `job_kill` and then the daemon's own sweep over the parent's children. The last
/// writer used to win, which left the row `daemon:close` - a word that is NOT final - so a child
/// somebody stopped came back on a resume. A cause already final is not replaced; a daemon's word
/// still gives way to an act, which is the other half of the same rule.
#[test]
fn a_persons_stop_is_not_downgraded_by_the_daemons_sweep_after_it() {
    use letibot_tools::builtins::task::StopBy;
    let slot = TaskSlot::new("s-parent");
    slot.kill(&StopBy::Person);
    slot.kill(&StopBy::DaemonClose);
    assert_eq!(
        slot.stop_cause(),
        StopBy::Person,
        "the person's cause stands, whichever door came last"
    );
    let open = TaskSlot::new("s-parent");
    open.kill(&StopBy::DaemonStop);
    open.kill(&StopBy::Parent);
    assert_eq!(
        open.stop_cause(),
        StopBy::Parent,
        "a daemon's word is no reason to refuse a later act"
    );
    // An ancestor's cause is final too, so a sweep after it cannot make the child resumable.
    let below = TaskSlot::new("s-parent");
    below.kill(&StopBy::Ancestor("s-grandparent".to_string()));
    below.kill(&StopBy::DaemonClose);
    assert_eq!(
        below.stop_cause(),
        StopBy::Ancestor("s-grandparent".to_string()),
        "the named actor survives the sweep"
    );
}

/// A row written before the cause existed has no word beside `killed`, and the reading is the
/// final one: a stop nobody can show the daemon made is treated as somebody's, which is the way
/// wrong that costs a resume rather than one that resurrects a child a person ended.
#[test]
fn a_row_written_before_the_cause_existed_still_reads_as_a_persons_stop() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, handle, slot, store, dir) = a_parent_with_a_queued_child("stop-cause-no-column");
    runner.kill(&handle).expect("a queued child can be stopped");
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    // The write the OLD door made over that stop: the state word and the outcome, and no cause
    // beside them - which is every row a store written before this column carries.
    store
        .settle_subagent_run(&handle, "killed", Some("stopped"))
        .expect("the stop is written the way it was written before the column");
    assert_eq!(
        the_rows_cause(&store, &handle),
        ("killed".to_string(), None),
        "the old write leaves no cause"
    );
    let why = runner
        .resume(&handle)
        .expect_err("an unknown cause reads as the final one");
    assert!(why.contains("stopped by a person"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The two ungated doors over one child: `invoke_operator` (the daemon's own entry) says nobody
/// stood at it and stops nothing, `run_operator_call` is the person's console and writes the word.
/// A guessed `person` is FINAL, so the first refusal is the direction that cannot cost a resume.
#[test]
fn the_two_ungated_doors_leave_different_rows_on_one_child() {
    let Some(_env) = a_scope_tree() else {
        return;
    };
    use letibot_tools::builtins::task::TaskRunner as _;
    use letibot_transcript::{ToolCall, ToolOutcome};
    let (runner, handle, slot, store, dir, place) = a_queued_child("actor-two-ungated-doors");
    // A session of the same tree, sharing the runner's slots, so `job_kill` reaches the child the
    // fixture queued. Only the door differs between the two calls below.
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    // The seat that holds `job_kill`: the door is the thing under test, and the default seat
    // (`orchestrator`) is not given the job verbs at all.
    base.seat = Seat::Leticode;
    base.allow_bash = true;
    base.session_id = "s-parent".into();
    base.store = Some(dir.join("sessions.db"));
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    parts.tree_slots = Some(runner.slots.clone());
    let mut h = Harness::open_with_registry(
        &parts,
        base,
        Hub::new("s-parent"),
        None,
        None,
        runner.registry.clone(),
    )
    .expect("the session opens");
    let before = the_rows_cause(&store, &handle);
    let args = format!(r#"{{"job":"{handle}"}}"#);

    // The daemon's own entry: no actor, so no stop, and the refusal says what is missing.
    let call = ToolCall {
        id: "kill-unsaid".into(),
        name: "job_kill".into(),
        arguments: args.clone(),
    };
    let r = h
        .runtime
        .invoke_operator("", &call, &mut letibot_tools::NullToolSink);
    assert!(
        matches!(&r.outcome, ToolOutcome::Failed { .. }),
        "a door that says nobody stops nothing: {r:?}"
    );
    assert!(
        r.payload.contains("did not say"),
        "the refusal names the missing fact: {}",
        r.payload
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        before,
        "and the child's row is untouched"
    );

    // And the head door CARRYING that same word - what a program's head's line gives it (R535): the
    // actor is the door's fact, so nothing of this child's is filed as a person's either.
    h.run_operator_call_by(
        "kill-unsaid-head",
        "job_kill",
        &args,
        letibot_sessionlog::BROWSER_IDENTITY,
        letibot_tools::Actor::Unsaid,
    )
    .expect("the door's call runs");
    assert_eq!(
        the_rows_cause(&store, &handle),
        before,
        "a head that says nobody stops nothing either"
    );

    // The person's own door, on the same child: the row carries the word, and the stop is final.
    // The place is still held, so the child is still in the queue and nothing of it has run.
    h.run_operator_call("kill-person", "job_kill", &args, "dead")
        .expect("the door's call runs");
    drop(place);
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        ("killed".to_string(), Some("person".to_string())),
        "the console's stop is a person's"
    );
    let why = runner
        .resume(&handle)
        .expect_err("a person's stop is final");
    assert!(why.contains("stopped by a person"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child whose turn published its own ending gets no second one from the thread's exit. A child
/// refused AFTER it began opening - here by a perimeter table nobody declared - is `failed` on the
/// hub exactly once, from `run_to_completion`, as before.
#[test]
fn a_child_whose_turn_said_its_ending_is_not_said_again_by_the_exit() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, hub, dir) = a_parent_with_a_hub("child-ending-said-once");
    let spec = TaskSpec {
        perimeter: Some("no-such-table".into()),
        ..a_host_spec()
    };
    let handle = runner
        .start("count the files", &spec)
        .expect("the spawn is admitted; the perimeter is the thread's refusal");
    let slot = the_slot(&runner, &handle);
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    let rows = the_childs_rows(&hub, &handle);
    let states: Vec<&str> = rows.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        states,
        ["opening", "failed"],
        "one ending for one child: {rows:?}"
    );
    assert!(
        rows[1].1.contains("no `[perimeter.no-such-table]` table"),
        "the ending is the turn's own refusal: {rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `job_kill` owes the subagents pane. The row a stop leaves says `stopping`, and the head's own
/// rule is that only a finished state moves a row out of the running set - so a child whose thread
/// ended without a terminal word sat under `running` for the rest of the daemon's life. The child
/// here is the one the operator met: it had ANSWERED (its `done` was said, and `claim_ending` spent),
/// and the stop came after. Every other door is shut behind that claim; the child's thread is the
/// last thing that knows it, so its exit says the ending.
#[test]
fn a_child_stopped_after_its_answer_gets_its_ending_at_the_threads_exit() {
    use crate::harness::children::{STOPPED_NOT_AN_ANSWER, STOPPING_STATE};
    use letibot_tools::builtins::task::{TaskRunner as _, TaskStatus};

    let (runner, hub, dir) = a_parent_with_a_hub("child-stopped-after-answering");
    let handle = "s-parent-sub-wind-down";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("wind-down"));
    // It answered, and its turn said so. The claim is what shuts every other ending door: the
    // thread's exit used to be silent, and `stopping` was the last word the daemon ever said.
    slot.claim_ending();
    slot.settle(TaskStatus::Done {
        answer: "the branch is here".into(),
        child: None,
    });
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    // Its session is still open - the thread serving it has not ended - which is the only state
    // `job_kill` can reach at all.
    runner
        .registry
        .create_under(
            handle,
            "wind down",
            Default::default(),
            Some("s-parent".into()),
        )
        .expect("the child's session, to stop it");

    runner
        .kill(handle)
        .expect("job_kill reaches a child whose session is open");
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows.last().map(|(state, _)| state.as_str()),
        Some(STOPPING_STATE),
        "the stop says one word, and it is `stopping`: {rows:?}"
    );

    // The thread ends: the stop reached its queue, the serve loop left, and nothing else was said
    // for it. That exit is the last place an ending can come from.
    runner.end_the_childs_thread(handle, &slot, Ok("the branch is here".into()));
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows.last(),
        Some(&("failed".to_string(), STOPPED_NOT_AN_ANSWER.to_string())),
        "THE DEFECT: a stopped child's row ends on `stopping`, a state no reader counts as \
         finished, so its row never leaves the running set: {rows:?}"
    );

    // Once. Whatever reaches the same exit again says nothing more - one `stopping` row, one ending.
    runner.end_the_childs_thread(handle, &slot, Ok("the branch is here".into()));
    assert_eq!(
        the_childs_rows(&hub, handle),
        rows,
        "a second ending for one child"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The shape the operator met, as near as a fixture gets: a child that had answered and PARKED - its
/// thread ended, its session still open - and `job_kill` reached it there. Nothing about that child
/// was going to end again, so a `stopping` row was a row nobody would ever answer, and the top edge
/// read `1 subagent running` for the rest of the daemon's life. The kill itself owes the ending.
#[test]
fn a_child_stopped_after_it_parked_gets_its_ending_from_the_kill_itself() {
    use crate::harness::children::{STOPPED_NOT_AN_ANSWER, STOPPING_STATE};
    use letibot_tools::builtins::task::{TaskRunner as _, TaskStatus};

    let (runner, hub, dir) = a_parent_with_a_hub("child-stopped-while-parked");
    let handle = "s-parent-sub-parked";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("parked"));
    slot.claim_ending();
    slot.settle(TaskStatus::Done {
        answer: "shut down".into(),
        child: None,
    });
    // The thread's last two acts, in the order the thread does them.
    slot.mark_parked();
    slot.mark_exited();
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    runner
        .registry
        .create_under(handle, "park", Default::default(), Some("s-parent".into()))
        .expect("the child's session, to stop it");

    runner
        .kill(handle)
        .expect("job_kill reaches a parked child's session");
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows.last(),
        Some(&("failed".to_string(), STOPPED_NOT_AN_ANSWER.to_string())),
        "THE DEFECT: a parked child's row is left on `{}`, which no thread can ever answer: {rows:?}",
        STOPPING_STATE
    );
    assert!(
        !rows.iter().any(|(s, _)| s == STOPPING_STATE),
        "a wait no thread will ever end was said anyway: {rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The guard's other side: an ending is owed by a stop, not by an exit. A child that answered and
/// ended normally passes through the same door, and must add nothing there - or every finished
/// child would gain a `failed` row beside its `done`.
#[test]
fn a_child_that_was_never_stopped_says_nothing_at_its_threads_exit() {
    use letibot_tools::builtins::task::TaskStatus;

    let (runner, hub, dir) = a_parent_with_a_hub("child-never-stopped");
    let handle = "s-parent-sub-ordinary";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("ordinary"));
    slot.claim_ending();
    slot.settle(TaskStatus::Done {
        answer: "done here".into(),
        child: None,
    });
    runner.end_the_childs_thread(handle, &slot, Ok("done here".into()));
    runner.end_the_childs_thread(handle, &slot, Ok("done here".into()));
    assert!(
        the_childs_rows(&hub, handle).is_empty(),
        "an unstopped child invented an ending at its exit: {:?}",
        the_childs_rows(&hub, handle)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other silent arm: a child `job_kill` reached while it WAITED on a job it started. That arm
/// settles the slot and publishes nothing, so `stopping` again stood as the last word; the ending it
/// is owed carries the WAIT's sentence, not the generic one, because that is what the slot holds.
#[test]
fn a_child_stopped_while_it_waited_says_the_waits_own_words_at_the_exit() {
    use crate::harness::children::{STOPPING_STATE, WAITING_WHEN_STOPPED};
    use letibot_tools::builtins::task::{TaskRunner as _, TaskStatus};

    let (runner, hub, dir) = a_parent_with_a_hub("child-stopped-while-waiting");
    let handle = "s-parent-sub-held";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("hold-the-build"));
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    runner
        .registry
        .create_under(
            handle,
            "hold the build",
            Default::default(),
            Some("s-parent".into()),
        )
        .expect("the child's session, to stop it");
    runner
        .kill(handle)
        .expect("job_kill reaches a child whose session is open");

    // What the waiting arm does and no more: settle, publish nothing.
    slot.settle(TaskStatus::Failed {
        why: WAITING_WHEN_STOPPED.into(),
    });
    runner.end_the_childs_thread(handle, &slot, Ok(String::new()));
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows,
        vec![
            (STOPPING_STATE.to_string(), String::new()),
            ("failed".to_string(), WAITING_WHEN_STOPPED.to_string()),
        ],
        "the wait's own sentence is the ending the row is owed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stop takes THIS session's children and nobody else's, and not the ones that are gone. The list is the TREE's, so
/// stopping needs the owner back: a root stopping every slot it could see would stop its grandchildren in one go, and a
/// child its siblings' work. And a child that has ANSWERED is still alive, so `exited` is the fact that decides.
#[test]
fn a_stop_takes_this_sessions_children_and_not_the_ones_that_are_gone() {
    // The tree's one list, with four entries: three of mine - one still computing, one
    // parked with an answer, one whose thread has ended - and one of my PARENT's, which is
    // a sibling of mine and must not be in my answer.
    let mine_running = Arc::new(TaskSlot::new("s-child"));
    let mine_answered = Arc::new(TaskSlot::new("s-child"));
    mine_answered.settle(letibot_tools::builtins::task::TaskStatus::Done {
        answer: "done, and still here".into(),
        child: None,
    });
    let mine_and_gone = Arc::new(TaskSlot::new("s-child"));
    mine_and_gone.mark_exited();
    // A slot's handle follows its OWNER (`<owner>-sub-N`), so a parent's child cannot be called `s-child-sub-*`: a name
    // saying `s-child` on a slot the root started is the confusion this test is about, and the owner field settles it.
    let my_parents = Arc::new(TaskSlot::new("s-root"));
    let slots = vec![
        ("s-child-sub-1".to_string(), mine_running),
        ("s-child-sub-2".to_string(), mine_answered),
        ("s-child-sub-3".to_string(), mine_and_gone),
        ("s-root-sub-1".to_string(), my_parents),
    ];

    let stop = stoppable_children(&slots, "s-child");
    assert_eq!(
        stop,
        vec!["s-child-sub-1".to_string(), "s-child-sub-2".to_string()],
        "my own children — the running one AND the one that has answered and is still \
             parked — and no sibling's, no parent's, and none that has left"
    );
    // And from the other seat in the same tree: the root stops ITS children, not this
    // session's. Same list, different answer - which is the whole reason the owner is on
    // the slot.
    assert_eq!(
        stoppable_children(&slots, "s-root"),
        vec!["s-root-sub-1".to_string()],
        "a parent's stop is its own children, not its grandchildren's"
    );
    assert!(
        stoppable_children(&slots, "s-nobody").is_empty(),
        "a session with no children of its own in this tree stops nothing"
    );
}

/// The wait for a child's thread is a wait and not a hope: `wait_until_exited` is what a caller about to let the
/// process exit uses to know no child is inside `libllama` when `exit()` finalizes it. It must not answer gone on a
/// live thread, and it must return as soon as the thread leaves rather than at the deadline.
#[test]
fn the_wait_for_a_childs_thread_ends_when_the_thread_does() {
    let slot = Arc::new(TaskSlot::new("s-parent"));

    // Still running: the wait honours its deadline and says so rather than answering
    // "gone" about a thread that is right there.
    let began = std::time::Instant::now();
    assert!(
        !slot.wait_until_exited(std::time::Duration::from_millis(60)),
        "a wait that returns true on a live child would hide the crash instead of fixing it"
    );
    assert!(
        began.elapsed() >= std::time::Duration::from_millis(50),
        "it must actually wait: it returned in {:?}",
        began.elapsed()
    );

    // The child's thread leaves 50 ms from now, and the waiter must wake on that rather
    // than on its own deadline.
    let leaving = slot.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        leaving.mark_exited();
    });
    let began = std::time::Instant::now();
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(30)),
        "the child's own `mark_exited` must be what ends the wait"
    );
    assert!(
        began.elapsed() < std::time::Duration::from_secs(5),
        "the wait ended {:?} after the child left, which is a deadline and not a wakeup",
        began.elapsed()
    );
}

/// The sentence a stopped session leaves names what it stopped and what it could not: a count that swallowed a refusal
/// would be the claim-versus-fact defect this tree keeps paying for, with a reader told stopped two while one is still
/// computing.
#[test]
fn a_stop_says_what_it_stopped_and_what_it_could_not() {
    // No children: no sentence at all, which is the ordinary case - a session with nothing
    // running says nothing on the way out.
    assert_eq!(children_stopped_notice(&[]), None);

    let stopped = children_stopped_notice(&[(
        "s-child-sub-1".into(),
        Ok("the daemon accepted the interrupt".into()),
    )]);
    let said = stopped.expect("one child stopped is one sentence");
    assert!(said.contains("s-child-sub-1"), "{said}");
    assert!(
        said.contains("before stopping itself"),
        "the order is the point of it — children first, then this session: {said}"
    );

    // A refusal is NAMED, with the daemon's own reason, and the sentence does not claim a
    // stop it did not get.
    let mixed = children_stopped_notice(&[
        ("s-a".into(), Ok("accepted".into())),
        (
            "s-b".into(),
            Err("`s-b` has already settled, or its session is gone".into()),
        ),
    ])
    .expect("a partial stop is still a sentence");
    assert!(mixed.contains("s-a"), "{mixed}");
    assert!(mixed.contains("s-b"), "{mixed}");
    assert!(
        mixed.contains("could NOT be stopped") && mixed.contains("already settled"),
        "the refusal is on the record, in the daemon's own words: {mixed}"
    );
}

/// A stop delivered to a running turn takes the session's CHILDREN with it first: the door an interrupt actually
/// reaches a turn through. The instrument is a fake runner, since the claim is about who is told and when, and two
/// levels, because each session's arm stops ITS OWN runner and the walk down is one level per session.
#[test]
fn a_stop_takes_the_sessions_children_before_it_takes_the_session() {
    /// Records that it was asked to stop, and what it was asked for after each stop.
    struct Recording {
        me: String,
        stops: Arc<Mutex<Vec<String>>>,
    }

    impl letibot_tools::builtins::task::TaskRunner for Recording {
        fn start(
            &self,
            _prompt: &str,
            _spec: &letibot_tools::builtins::task::TaskSpec,
        ) -> Result<String, String> {
            Err("this runner starts nothing".into())
        }
        fn collect(
            &self,
            _handle: &str,
            _timeout: std::time::Duration,
        ) -> letibot_tools::builtins::task::TaskStatus {
            letibot_tools::builtins::task::TaskStatus::Unknown
        }
        fn stop_all(
            &self,
            _by: letibot_tools::builtins::task::StopBy,
        ) -> Vec<(String, Result<String, String>)> {
            self.stops.lock().expect("stops").push(self.me.clone());
            vec![(
                format!("{}-sub-1", self.me),
                Ok("the daemon accepted the interrupt".into()),
            )]
        }
    }

    // Two levels of the same door: a parent's steering source and a child's, each with its
    // OWN runner - which is what "one level per session" means in code.
    let stops = Arc::new(Mutex::new(Vec::new()));
    let parent_hub = Hub::new("s-root");
    let mut parent = HubSteering {
        hub: parent_hub.clone(),
        // No host: these fixtures are about the message's scoping, not about a layer's words.
        host: None,
        trail: None,
        injected: Arc::new(Mutex::new(VecDeque::new())),
        monitors: None,
        monitor_cursor: Arc::new(AtomicUsize::new(0)),
        deliveries: None,
        subagents: Some(Arc::new(Recording {
            me: "s-root".into(),
            stops: stops.clone(),
        })),
        held: Default::default(),
        claims: Default::default(),
        stopped: Default::default(),
        stalled: Default::default(),
        on_foreign_weights: false,
        unsaved: Default::default(),
        todos: None,
        // No parent: these fixtures are about the message's scoping, and the sentence
        // falls back to `message from session `<id>`` - see `message_from_a_session`.
        parent: None,
        at_boundary: false,
        cheap: false,
        switch_ask: None,
        blobs: None,
    };
    let child_hub = Hub::new("s-child");
    let mut child = HubSteering {
        hub: child_hub.clone(),
        host: None,
        trail: None,
        injected: Arc::new(Mutex::new(VecDeque::new())),
        monitors: None,
        monitor_cursor: Arc::new(AtomicUsize::new(0)),
        deliveries: None,
        subagents: Some(Arc::new(Recording {
            me: "s-child".into(),
            stops: stops.clone(),
        })),
        held: Default::default(),
        claims: Default::default(),
        stopped: Default::default(),
        stalled: Default::default(),
        on_foreign_weights: false,
        unsaved: Default::default(),
        todos: None,
        // No parent: these fixtures are about the message's scoping, and the sentence
        // falls back to `message from session `<id>`` - see `message_from_a_session`.
        parent: None,
        at_boundary: false,
        cheap: false,
        switch_ask: None,
        blobs: None,
    };

    // Nothing has been stopped to begin with, and a prompt is not a stop: it is a turn.
    assert!(stops.lock().expect("stops").is_empty());
    let head = parent_hub.attach(
        "tui",
        "dead@lab2x1",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    parent_hub.submit(
        &head.head_id,
        "c1",
        0,
        letibot_sessionlog::CommandKind::Prompt {
            text: "carry on".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    );
    assert!(
        matches!(parent.try_next(), Some(m) if !m.urgent),
        "a prompt is ordinary steering"
    );
    assert!(
        stops.lock().expect("stops").is_empty(),
        "and it stops nothing: children are taken by a STOP, not by every message"
    );

    // The stop, on both sessions.
    for (hub, steering) in [(&parent_hub, &mut parent), (&child_hub, &mut child)] {
        let f = hub.submit(
            letibot_sessionlog::hub::DAEMON_SUBMITTER,
            "job_kill-1",
            0,
            letibot_sessionlog::CommandKind::Interrupt {
                reason: "`job_kill` stopped this subagent".into(),
                by: letibot_sessionlog::stop::StopCause::Parent,
            },
        );
        assert!(
            matches!(f, letibot_sessionlog::ServerFrame::Accepted { .. }),
            "the hub refused the interrupt: {f:?}"
        );
        let got = steering.try_next();
        assert!(
            matches!(&got, Some(m) if m.urgent),
            "the interrupt is handed to the engine as urgent, which is what stops the \
                 turn: {got:?}"
        );
    }
    assert_eq!(
        *stops.lock().expect("stops"),
        vec!["s-root".to_string(), "s-child".to_string()],
        "each session's own arm stopped its own children, in that order"
    );

    // The ordering, which is the requirement and not tidiness: the arm stops the children on the way IN, before the
    // urgent message it returns can stop the session, and the notice is on the stopping session's own log.
    let said = |hub: &Arc<Hub>| {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                letibot_sessionlog::SessionEvent::Warning { code, detail, .. }
                    if code == "subagents_stopped" =>
                {
                    Some(detail.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let root_said = said(&parent_hub);
    assert_eq!(root_said.len(), 1, "one sentence per stop: {root_said:?}");
    assert!(
        root_said[0].contains("s-root-sub-1") && root_said[0].contains("before stopping itself"),
        "{}",
        root_said[0]
    );
    let child_said = said(&child_hub);
    assert!(
        child_said[0].contains("s-child-sub-1"),
        "and the child's own log names the child's own child — one level, each session \
             answerable for its own: {child_said:?}"
    );
}

/// R7's tool-side half: the sentence says the result comes to you. The text is the deliverable, since it taught the
/// model that waiting was the only way to learn a result, so two things are asserted in it: the job's own identity and
/// the promise that there is nothing to wait for.
#[test]
fn a_completion_notice_names_the_job_and_says_do_not_wait() {
    let text = completion_notice(
        &[JobCompletion {
            arrived: std::time::SystemTime::UNIX_EPOCH,
            later: false,
            kind: BackgroundKind::Job,
            owner: "s-me".into(),
            job: "j7".into(),
            command: "cargo build --release".into(),
            // Nobody named this one; the named case is its own test below.
            slug: None,
            state: "exited 0".into(),
            produced: 4096,
            elapsed_ms: 4_400,
            detail: String::new(),
            answer: String::new(),
            memory: None,
        }],
        true,
    );
    assert!(text.starts_with("[job]"), "labelled like a monitor: {text}");
    assert!(text.contains("`j7`"), "{text}");
    assert!(text.contains("exited 0"), "{text}");
    assert!(text.contains("4.4s"), "how long it ran: {text}");
    // no byte count, and the model's own command is not echoed back.
    assert!(!text.contains("cargo build --release"), "{text}");
    assert!(!text.contains("4096"), "{text}");
    // the closing names the door with the real handle - not `job_wait`, not `job="…"`.
    assert!(text.ends_with("Output: `job_output` job=\"j7\"."), "{text}");
    assert!(!text.contains("job_wait") && !text.contains('…'), "{text}");
}

/// A prompt is answered, a parent's message is HEARD, a stop is a STOP for the whole subtree, and everything else a child
/// inherits is left and named. The interrupt arm does not say nothing is running to
/// interrupt about a session whose subtree is, and the message arm starts a turn of its own.
#[test]
fn a_child_answers_a_prompt_and_leaves_the_machinery_its_parent_owns() {
    use letibot_sessionlog::CommandKind as K;
    let person = crate::harness::Voice::Operator(None);
    assert_eq!(
        child_command(
            &K::Prompt {
                text: "do this next".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
            &person
        ),
        ChildCommand::Answer,
        "the operator asking a child something is a turn, not a no-op"
    );
    assert_eq!(
        child_command(
            &K::Message {
                from: "s-parent".into(),
                text: "change of plan".into(),
                intent: None,
            },
            &person
        ),
        ChildCommand::Hear,
        "a parent's message is heard: the child's own turn reads it"
    );
    assert_eq!(
        child_command(
            &K::Interrupt {
                reason: "esc".into(),
                by: letibot_sessionlog::stop::StopCause::Person,
            },
            &person
        ),
        ChildCommand::Stop,
        "an interrupt IS this child's stop between turns — its children go first, then it does"
    );
    for kind in [
        K::Compact,
        K::Mode {
            name: "allow-all".into(),
            consented: true,
        },
    ] {
        assert_eq!(
            child_command(&kind, &person),
            ChildCommand::Leave("a door a child does not own"),
            "{kind:?}"
        );
    }
}

/// A child owns its OWN approval point, so the ask a seat's `leticode_mode` makes is answered on
/// the child's thread. It was not: the ask was left as its parent's machinery, no `ModeSettled`
/// ever came, and the seat answered "nobody answered within 120 seconds" — the R402 report read
/// that as a confirmation raised for a narrowing, which is the one move that asks nobody.
/// A point a client claims CONSENT for stays its parent's: a child may not widen itself, and a
/// consent claimed in another session's name is not this one's.
#[test]
fn a_child_answers_the_ask_for_its_own_approval_point() {
    use letibot_sessionlog::CommandKind as K;
    let person = crate::harness::Voice::Operator(None);
    assert_eq!(
        child_command(
            &K::ModeConfirm {
                name: "read-only".into(),
                seat: String::new(),
            },
            &person
        ),
        ChildCommand::ModeAsk,
        "the ask a seat makes for THIS child is answered on its own thread"
    );
    // And its take-back (R405): a seat that stopped waiting for that card closes the question
    // on the same thread that opened it.
    assert_eq!(
        child_command(&K::ModeWithdraw { ask: "h3-1".into() }, &person),
        ChildCommand::ModeWithdraw,
        "the asker taking its question back is the child's own door too"
    );
    assert_eq!(
        child_command(
            &K::Mode {
                name: "read-only".into(),
                consented: false,
            },
            &person
        ),
        ChildCommand::ModeSet,
        "a head typing `/mode read-only` on the child's own tab moves that child"
    );
    assert_eq!(
        child_command(
            &K::Mode {
                name: "allow-all".into(),
                consented: true,
            },
            &person
        ),
        ChildCommand::Leave("a door a child does not own"),
        "a claimed consent is the parent's to apply, never the child's"
    );
}

/// The one word of that door a program may not speak: its OWN consent. `Harness::answer_mode_confirm`
/// guards the request id and which heads were asked and never asks WHOSE identity answered, so the test
/// belongs at the door. Being sent elsewhere for a card on the operator's screen is the failure here.
#[test]
fn a_program_cannot_answer_a_childs_mode_consent_for_itself() {
    use crate::harness::Voice;
    use letibot_sessionlog::CommandKind as K;
    let consent = K::ModeConsent {
        req_id: "h3-1".into(),
        yes: true,
    };
    // A person's answer is the child's own door to walk.
    assert_eq!(
        child_command(&consent, &Voice::Operator(None)),
        ChildCommand::ModeConsent
    );
    // Every program's identity is refused at the door: the bridge's seat, another agent, the harness.
    for voice in [
        Voice::Peer("letibot-mcp".into()),
        Voice::Peer("agent:s-parent".into()),
        Voice::Agent,
    ] {
        let ChildCommand::Leave(why) = child_command(&consent, &voice) else {
            panic!("a program's consent ({voice:?}) must not reach a child's mode door");
        };
        let said = child_leave_said("s-1-sub-2", &consent, why);
        assert!(
            said.contains("a person") && said.contains("program"),
            "{said}"
        );
        assert!(!said.contains("parent session"), "{said}");
    }
    // The door's other three words are the child's whatever the sender is: the ask, its withdraw and
    // an unconsented point each move or close the CHILD's own state, and a program the operator
    // pointed at this child is speaking for them.
    for kind in [
        K::ModeConfirm {
            name: "allow-all".into(),
            seat: String::new(),
        },
        K::ModeWithdraw { ask: "h3-1".into() },
        K::Mode {
            name: "read-only".into(),
            consented: false,
        },
    ] {
        assert!(
            !matches!(
                child_command(&kind, &Voice::Peer("letibot-mcp".into())),
                ChildCommand::Leave(_)
            ),
            "{kind:?} is the child's own door for a program's voice too"
        );
    }
}

/// A program's HEAD is not a person. `Voice::is_operator` was true for every head kind that is not
/// an agent identity, so a `remote` or `editor` head - a seat's own program, the browser bridge that
/// decides nothing - could answer a parked child's `allow-all` card and widen it with no person
/// involved. Only a person's own head consents (R486's rule, `waiting::a_persons_head`).
#[test]
fn a_programs_head_cannot_answer_a_childs_mode_consent() {
    use crate::harness::Voice;
    use letibot_sessionlog::CommandKind as K;
    let consent = K::ModeConsent {
        req_id: "h3-1".into(),
        yes: true,
    };
    for kind in ["remote", "editor", "browser", "flowy", "probe"] {
        let voice = Voice::Operator(Some(kind.into()));
        let ChildCommand::Leave(why) = child_command(&consent, &voice) else {
            panic!("a program's head (`{kind}`) must not reach a child's mode door");
        };
        let said = child_leave_said("s-1-sub-2", &consent, why);
        assert!(said.contains("a person"), "{kind}: {said}");
    }
    // A person's own two heads: their terminal, and their editor's agent.
    for kind in ["tui", "acp"] {
        assert_eq!(
            child_command(&consent, &Voice::Operator(Some(kind.into()))),
            ChildCommand::ModeConsent,
            "{kind}"
        );
    }
}

/// The identity a head attaches under is a second door onto that same question, so it must give the
/// same answer. A program's head declares its OWN caps - `can_decide` is a field on the attach frame,
/// not a fact the daemon checked - so the card can be in front of it; the browser bridge attaches as
/// an ordinary head, under `letibot-browser`, which `/subagents` already refuses as a program. Read
/// off a real hub, so this is the route the daemon takes and not a hand-built `Voice`.
#[test]
fn the_browser_bridge_is_a_program_at_the_childs_mode_door() {
    use crate::harness::Voice;
    use letibot_sessionlog::{CommandKind as K, hub::Hub, protocol::Caps};
    let hub = Hub::new("s-1");
    let consent = |req: &str| K::ModeConsent {
        req_id: req.into(),
        yes: true,
    };
    // Every head a program opens may say it decides: the consent door is the one that must not
    // believe it.
    let deciding = Caps {
        can_decide: true,
        ..Caps::default()
    };
    // A browser page's prompt is the person's question, and the program that carries it decides
    // nothing - so the voice is the operator's, and not a person's.
    let browser = hub
        .attach(
            "remote",
            letibot_sessionlog::BROWSER_IDENTITY,
            deciding.clone(),
            0,
        )
        .head_id;
    hub.submit(&browser, "req-1", 0, consent("h3-1"));
    let cmd = hub.try_command().expect("the consent waits on the queue");
    let voice = Voice::of_command(&cmd, Some(&hub));
    assert_eq!(
        voice,
        Voice::Operator(Some("remote".into())),
        "the premise: the socket hands a bridge the operator's signature"
    );
    assert!(
        !voice.a_person_typed(),
        "a program's head is nobody's person"
    );
    let ChildCommand::Leave(why) = child_command(&cmd.kind, &voice) else {
        panic!("the browser bridge must not answer a child's mode consent");
    };
    assert!(child_leave_said("s-1-sub-2", &cmd.kind, why).contains("a person"));

    // The control on the same hub: the person's own terminal head walks the door.
    let tui = hub.attach("tui", "dead@lab2x1", deciding, 0).head_id;
    hub.submit(&tui, "req-2", 0, consent("h3-2"));
    let cmd = hub.try_command().expect("the consent waits on the queue");
    assert_eq!(
        child_command(&cmd.kind, &Voice::of_command(&cmd, Some(&hub))),
        ChildCommand::ModeConsent
    );
}

/// `/models` is a door a child DOES own: a child is a session with a model of its own, so the line
/// the operator types while looking at it is about that conversation (or that child's own
/// subagents) and nobody else's. Left as its parent's machinery, `/models` where the operator was
/// standing was a verb that could not be used.
#[test]
fn a_child_answers_models_itself_for_its_own_conversation_and_its_own_children() {
    use letibot_sessionlog::CommandKind as K;
    let person = crate::harness::Voice::Operator(None);
    for line in [
        "models",
        "models list",
        "models deepseek/deepseek-flash",
        "models deepseek/deepseek-flash when",
        "models dense78 --subagents",
        "models inherit --subagents now",
    ] {
        assert_eq!(
            child_command(&K::Slash { line: line.into() }, &person),
            ChildCommand::Models,
            "{line}"
        );
    }
    // And the verbs that are NOT the child's stay left: the rule narrowed, it did not open.
    for line in ["reseat", "compact", "mode allow-all", "permissions"] {
        assert_eq!(
            child_command(&K::Slash { line: line.into() }, &person),
            ChildCommand::Leave("a door a child does not own"),
            "{line}"
        );
    }
}

/// What the head attached to a subagent is told about a command the child leaves: the line it typed, named back, and where to send it instead.
#[test]
fn a_command_a_child_leaves_is_named_back_to_its_head() {
    use letibot_sessionlog::CommandKind as K;
    let said = child_leave_said(
        "s-1-sub-2",
        &K::OperatorShell {
            line: "! ls".into(),
            who: "dead".into(),
        },
        "a door a child does not own",
    );
    assert!(said.contains("`! ls`"), "{said}");
    assert!(said.contains("s-1-sub-2"), "{said}");
    assert!(said.contains("parent"), "{said}");
    let said = child_leave_said("s-1-sub-2", &K::Compact, "a door a child does not own");
    assert!(said.contains("`compact`"), "{said}");
}

/// A progress bar is ONE line, and the window must show its last state: `cargo`, `docker` and `npm` redraw a row with
/// `\r` and no newline, so splitting on `\n` alone put every update on one row, which is what the operator was reading.
#[test]
fn a_progress_bar_is_one_line_and_not_every_update_concatenated() {
    // The ordinary case: each redraw is longer, so the last one stands alone.
    assert_eq!(
        progress_lines("  2%\r 23%\r 47%\r100%"),
        vec!["100%"],
        "the row is what a terminal would end up showing"
    );
    // A SHORTER final segment leaves the tail of the longer one standing - that is
    // what the screen showed, and dropping the tail would be inventing a different one.
    // (The naive `after the last \r` rule gets this wrong.)
    assert_eq!(progress_lines("abcdefgh\rXY"), vec!["XYcdefgh"]);
    // Newlines still split; a carriage return at the end of a line ends it rather than
    // being kept as a byte nobody can see.
    assert_eq!(progress_lines("a\nb\rc\nd\r"), vec!["a", "c", "d"]);
    // And it is not a rewrite of ordinary output: no CR, no change.
    assert_eq!(
        progress_lines("$ cargo test\nrunning 3 tests"),
        vec!["$ cargo test", "running 3 tests"]
    );
}

/// A parent's correction reaches a running child as steering, and NOT as the operator's words: the runner submits
/// under the daemon's name, the kind carries the parent's identity, and the child's poll takes it at its next round. It
/// is not `from_operator`, so it cannot authorise, and not `urgent`, so the child finishes the call it is in.
#[test]
fn a_parents_message_is_the_childs_steering_and_not_the_operators_words() {
    let hub = Hub::new("s-child");
    let mut steering = HubSteering {
        hub: hub.clone(),
        // No trail: what is asserted is the message the child reads and how it is
        // scoped, and a trail would only add a second place for the same words.
        host: None,
        trail: None,
        injected: Arc::new(Mutex::new(VecDeque::new())),
        monitors: None,
        monitor_cursor: Arc::new(AtomicUsize::new(0)),
        deliveries: None,
        // No children either: what is asserted here is the message's scoping.
        subagents: None,
        held: Default::default(),
        claims: Default::default(),
        stopped: Default::default(),
        stalled: Default::default(),
        on_foreign_weights: false,
        unsaved: Default::default(),
        todos: None,
        // No parent: these fixtures are about the message's scoping, and the sentence
        // falls back to `message from session `<id>`` - see `message_from_a_session`.
        parent: None,
        at_boundary: false,
        cheap: false,
        switch_ask: None,
        blobs: None,
    };

    // What `HarnessTaskRunner::send` does, exactly: the daemon's own name at the
    // door, the parent's id in the kind.
    let f = hub.submit(
        letibot_sessionlog::hub::DAEMON_SUBMITTER,
        "task_message-1",
        0,
        letibot_sessionlog::CommandKind::Message {
            from: "s-parent".into(),
            text: "stop and report what you have".into(),
            intent: None,
        },
    );
    assert!(
        matches!(f, letibot_sessionlog::ServerFrame::Accepted { .. }),
        "the child's hub refused the daemon's relay: {f:?}"
    );

    let got = steering
        .try_next()
        .expect("the child's next round boundary takes it");
    assert!(
        !got.from_operator,
        "a parent's correction was recorded as the operator's own words: {got:?}"
    );
    assert!(
        !got.urgent,
        "a correction is context for the next round, not an interrupt: {got:?}"
    );
    assert!(
        got.text.contains("s-parent") && got.text.contains("stop and report what you have"),
        "the child cannot tell which parent spoke, or what it said: {}",
        got.text
    );
    // Taken, not peeked: a correction delivered twice is a child told the same thing
    // at two round boundaries, which reads as insistence.
    assert!(
        steering.try_next().is_none(),
        "the same message was handed over twice"
    );
}

/// A failed turn's words come back out of the hub's steering, still the operator's, and not twice: a message is out of
/// the queue the moment `try_next` dequeues it, and a turn that fails commits nothing, so the words go back to the
/// source rather than being appended, with the flags they had when taken.
#[test]
fn a_handed_back_message_comes_out_of_the_next_poll_still_the_operators() {
    let hub = Hub::new("s-steer");
    let mut steering = HubSteering {
        hub: hub.clone(),
        host: None,
        trail: None,
        injected: Arc::new(Mutex::new(VecDeque::new())),
        monitors: None,
        monitor_cursor: Arc::new(AtomicUsize::new(0)),
        deliveries: None,
        subagents: None,
        held: Default::default(),
        claims: Default::default(),
        stopped: Default::default(),
        stalled: Default::default(),
        on_foreign_weights: false,
        unsaved: Default::default(),
        todos: None,
        // No parent: these fixtures are about the message's scoping, and the sentence
        // falls back to `message from session `<id>`` - see `message_from_a_session`.
        parent: None,
        at_boundary: false,
        cheap: false,
        switch_ask: None,
        blobs: None,
    };

    // An interrupt queued behind the failed turn: it must come out AFTER the handed-back words, which were taken before
    // it. The daemon may submit an interrupt and nothing else that speaks as a person, so this is the door the test uses.
    let f = hub.submit(
        letibot_sessionlog::hub::DAEMON_SUBMITTER,
        "interrupt-1",
        0,
        letibot_sessionlog::CommandKind::Interrupt {
            reason: "ABORT".into(),
            by: letibot_sessionlog::stop::StopCause::Person,
        },
    );
    assert!(
        matches!(f, letibot_sessionlog::ServerFrame::Accepted { .. }),
        "the hub refused the interrupt: {f:?}"
    );

    // The failed turn hands the operator's words back.
    steering.give_back(vec![SteeringMessage::operator(
        "use web_search and fetch to lookup git commands meaning",
    )]);

    // The next poll takes the handed-back words first, still the operator's.
    let back = steering
        .try_next()
        .expect("the handed-back words come out of the next poll");
    assert_eq!(
        back.text,
        "use web_search and fetch to lookup git commands meaning"
    );
    assert!(
        back.from_operator,
        "the words came out as somebody else's: {back:?}"
    );

    // Not handed over twice: the next poll takes the queued interrupt, then nothing.
    let next = steering
        .try_next()
        .expect("the queued interrupt still comes out");
    assert!(
        next.urgent,
        "the interrupt came out as something else: {next:?}"
    );
    assert!(
        steering.try_next().is_none(),
        "a message was handed over twice"
    );
}

#[test]
fn flowy_is_a_door_for_every_root_session_and_for_no_subagent() {
    let mut cfg = Config::for_this_box(std::env::temp_dir());
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    // Seat or no seat: the door is there, so `/flowy login` can fill it.
    let without = role_for(&cfg);
    assert!(without.tools.iter().any(|t| t == "flowy"));

    cfg.flowy = Some(crate::config::FlowyConfig::default());
    let root = role_for(&cfg);
    assert!(root.tools.iter().any(|t| t == "flowy"));
    // And the person can be asked: the seat carries it whether or
    // not a room is attached, because asking is not a room's business.
    assert!(
        root.tools.iter().any(|t| t == "ask_user_question"),
        "the leticode seat cannot ask the person a question: {:?}",
        root.tools
    );
    // The whole opencode union plus the room fits the ceiling, which moved to twenty-four when `task_message` joined the
    // delegation trio. A tool added after this takes a seat from something or declares its own number where somebody
    // deciding can read it.
    assert!(
        root.tools.len() <= root.max_tools,
        "{} > {}",
        root.tools.len(),
        root.max_tools
    );

    // A subagent hears through its parent.
    cfg.parent_session_id = Some("parent".into());
    assert!(!role_for(&cfg).tools.iter().any(|t| t == "flowy"));

    // The runner has no spare seat, and the disclosure says NOT SEATED.
    cfg.parent_session_id = None;
    cfg.seat = Seat::Runner;
    let runner = role_for(&cfg);
    assert!(!runner.tools.iter().any(|t| t == "flowy"));
    assert!(runner.tools.len() <= runner.max_tools);
}

/// A child that ends while its own children are still on their task stops them, the edge a hold does not cover: a
/// child whose first turn failed on a store error left them to boot two VM grandchildren, whose VMs held two of four
/// slots for a day. A child with nothing unsettled stops nothing and says nothing.
#[test]
fn a_child_that_ends_with_children_on_their_task_stops_them() {
    struct Children {
        unsettled: usize,
        stops: Arc<Mutex<usize>>,
    }
    impl letibot_tools::builtins::task::TaskRunner for Children {
        fn start(
            &self,
            _prompt: &str,
            _spec: &letibot_tools::builtins::task::TaskSpec,
        ) -> Result<String, String> {
            Err("this runner starts nothing".into())
        }
        fn collect(
            &self,
            _handle: &str,
            _timeout: std::time::Duration,
        ) -> letibot_tools::builtins::task::TaskStatus {
            letibot_tools::builtins::task::TaskStatus::Unknown
        }
        fn unsettled_children(&self) -> usize {
            self.unsettled
        }
        fn stop_all(
            &self,
            _by: letibot_tools::builtins::task::StopBy,
        ) -> Vec<(String, Result<String, String>)> {
            *self.stops.lock().expect("stops") += 1;
            vec![(
                "s-c-sub-1".into(),
                Ok("the daemon accepted the interrupt".into()),
            )]
        }
    }
    let stops = Arc::new(Mutex::new(0));
    let hub = Hub::new("s-c");
    let working: Arc<dyn letibot_tools::builtins::task::TaskRunner> = Arc::new(Children {
        unsettled: 2,
        stops: stops.clone(),
    });
    let said = a_child_that_ends_stops_its_own(Some(&working), &hub)
        .expect("children on their task are stopped, and it is said");
    assert!(said.contains("s-c-sub-1"), "{said}");
    assert_eq!(*stops.lock().expect("stops"), 1);

    let idle: Arc<dyn letibot_tools::builtins::task::TaskRunner> = Arc::new(Children {
        unsettled: 0,
        stops: stops.clone(),
    });
    assert_eq!(a_child_that_ends_stops_its_own(Some(&idle), &hub), None);
    assert_eq!(a_child_that_ends_stops_its_own(None, &hub), None);
    assert_eq!(
        *stops.lock().expect("stops"),
        1,
        "nothing unsettled, nothing stopped"
    );
}

/// An answer is kept only while it is owed to somebody. What a reader has been handed is in the
/// child's own session, so the slot drops the body: how many bodies the tree still owes must not
/// grow with the children it has run.
#[test]
fn a_delivered_answer_is_not_kept_for_the_daemons_life() {
    use letibot_tools::builtins::task::TaskStatus;
    let body = "one line of a child's answer, and then another\n".repeat(200);
    let mut slots: Vec<(String, Arc<TaskSlot>)> = Vec::new();
    for i in 0..200 {
        let slot = Arc::new(TaskSlot::new("s-parent"));
        slot.settle(TaskStatus::Done {
            answer: body.clone(),
            child: None,
        });
        let handle = format!("s-parent-sub-{i}");
        slots.push((handle.clone(), slot));
        // Undelivered, the body is whole and owed: a reader may still be handed it.
        assert_eq!(
            owed_answers(&slots),
            1,
            "child {i}'s answer is owed until somebody reads it"
        );
        release_delivered(&slots, &handle);
        assert_eq!(
            owed_answers(&slots),
            0,
            "child {i}'s answer was read, so the tree keeps none of it"
        );
    }
    // The state survives the body, and what a recordless child's reader gets in its place is the
    // sentence naming the session that does hold the text.
    let held = slots[123].1.status();
    assert!(
        matches!(&held, TaskStatus::Done { answer, .. } if answer.contains("transcript")),
        "{held:?}"
    );
    // And a child that answers AGAIN is owed again: the debt is per answer, not per child.
    let again = &slots[123].1;
    again.settle(TaskStatus::Done {
        answer: body.clone(),
        child: None,
    });
    assert_eq!(owed_answers(&slots), 1, "a fresh answer is a fresh debt");
    again.hand_over_answer();
    assert_eq!(owed_answers(&slots), 0);
}

/// A later answer is let go when a reader has it and the record keeps it, and never before. The
/// slot holds one only while it is owed; a child whose row never landed has no other copy, so that
/// answer stays where it is.
#[test]
fn a_later_answer_the_record_keeps_is_not_kept_twice() {
    let later = "what the child said when it was asked again\n".repeat(400);
    let slots = recorded_slots("a-later-answer", 20, &later);
    let held = |slots: &[(String, Arc<TaskSlot>)]| -> usize {
        slots.iter().map(|(_, s)| s.body_bytes()).sum()
    };
    assert!(
        held(&slots) >= slots.len() * later.len(),
        "a later answer is owed to whoever asks for it, so every child's is here"
    );
    for (handle, _) in &slots {
        release_delivered(&slots, handle);
    }
    assert_eq!(owed_answers(&slots), 0);
    // What is left is the sentence saying where the text is, not the text: a fixed handful of bytes
    // a child however much it said.
    assert!(
        held(&slots) <= slots.len() * 512,
        "the tree holds {} byte(s) of the later answers it has handed over",
        held(&slots)
    );
    // And the ROW is what a tree keeps per child once the body is gone: a few hundred bytes, so a
    // field that makes a slot thousands is the retention coming back. This is a census and not a
    // budget - each number measured with `size_of` on the field's own type - because a cap nobody
    // re-derives trips every few months on some unrelated field and gets raised by guesswork:
    //
    //   record 328 · state 112 · deliverable 64 · again 40 · waiting 40 · spawn_note 40
    //   permit 32 · processes 32 · owner 24 · slug 24 · objective 24 · settled 16
    //   stop_cause 24 (macOS) · flags 1
    //
    // The one worth watching is `record`: 328 of the 816 is one child's stored row held inline, so
    // boxing it is how this cap comes DOWN. `stopped_by` arrived here as 24 bytes of that row (an
    // `Option<String>`) and took the cap from 768 to 800: who stopped a child is one column of the
    // row every slot already carries. It came back as a WORD rather than a byte, because an
    // ancestor's cause carries the handle of the session that acted and the settlement rewrites the
    // row from the slot. That is a lock plus a box: 24 bytes on this Mac, where `Mutex` is an
    // `os_unfair_lock` (8) and the boxed word is 16. Measured here at 816. On the gate's Linux box
    // the same field is `pthread_mutex_t` (40) plus the box, which is 56, so the slot is near 848
    // THERE and this is the number that can trip - the cap is that shape with room, not this one's.
    assert!(
        std::mem::size_of::<TaskSlot>() <= 856,
        "one slot is {} bytes before its strings",
        std::mem::size_of::<TaskSlot>()
    );
    let _ = std::fs::remove_dir_all(recorded_store_dir("a-later-answer"));
}

/// The slot is the only copy for a child whose row never landed, so a reader being handed the
/// text does not take it away: the answer a restart would have read is here or nowhere.
#[test]
fn a_later_answer_no_record_kept_stays_the_slots_own() {
    use letibot_tools::builtins::task::TaskStatus;
    let later = "what the child said when it was asked again\n".repeat(400);
    let slot = TaskSlot::new("s-parent");
    slot.settle(TaskStatus::Done {
        answer: "done".into(),
        child: None,
    });
    slot.spoke_again(&later);
    slot.hand_over_answer();
    assert_eq!(
        slot.newest_again().as_deref(),
        Some(later.as_str()),
        "nothing else holds this child's last words, so the slot must"
    );
    assert!(slot.body_bytes() >= later.len());
}

/// `count` slots of a session that ANSWERS, each with a record in a store of its own: the shape a
/// child the daemon wrote down has, and the one whose answer a second reader must still be given.
fn recorded_slots(tag: &str, count: usize, later: &str) -> Vec<(String, Arc<TaskSlot>)> {
    use crate::subagent_record::{RunStore, SubagentRecord};
    use letibot_tokencore::store::SubagentRun;
    use letibot_tools::builtins::task::TaskStatus;
    let dir = recorded_store_dir(tag);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("sessions.db");
    let store = Store::open(&path).expect("the store");
    (0..count)
        .map(|i| {
            let child = format!("s-parent-sub-{i}");
            store
                .put_subagent_run(&SubagentRun {
                    child_id: child.clone(),
                    parent_id: "s-parent".into(),
                    state: "running".into(),
                    prompt: "do the thing".into(),
                    spec_json: "{}".into(),
                    instance: "i-1".into(),
                    resumes: 0,
                    outcome: None,
                    later_answer: None,
                    delivered: false,
                    stopped_by: None,
                    started_ms: 1,
                    updated_ms: 1,
                })
                .expect("the child's row");
            let record = SubagentRecord {
                store: RunStore {
                    at: path.clone().into(),
                    cell: Default::default(),
                },
                child: child.clone(),
                registry: letibot_sessionlog::registry::Registry::new(),
                pending: None,
            };
            let slot = Arc::new(TaskSlot::recorded("s-parent", Some(record)));
            slot.settle(TaskStatus::Done {
                answer: "done".into(),
                child: None,
            });
            slot.spoke_again(later);
            (child, slot)
        })
        .collect()
}

fn recorded_store_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{tag}-{}", std::process::id()))
}

fn reply(text: &str) -> Reply {
    Reply {
        text: text.into(),
        metrics: Vec::new(),
        rounds: 1,
        tool_calls: 0,
        truncated: false,
    }
}

/// A `[meanwhile]` turn is somebody's word: the door a child's held result wakes it
/// through is the door a prompt or a message comes in by, so its answer reaches its parent - while
/// the plan-check and the census are the harness talking to itself, and are not news.
#[test]
fn a_childs_wake_turn_is_news_and_its_own_clock_is_not() {
    use crate::harness::children::somebody_spoke;
    use crate::turn_tail::Door;
    for door in [Door::Prompt, Door::Message, Door::Wake] {
        assert!(
            somebody_spoke(&door),
            "{door:?} is somebody's word, so the turn's answer reaches the parent"
        );
    }
    for door in [
        Door::Nag(None),
        Door::Census,
        Door::OperatorShell,
        Door::Reseat,
        Door::Fallback,
    ] {
        assert!(
            !somebody_spoke(&door),
            "{door:?} is the harness's own clock, and its turn is not a settlement"
        );
    }
}

/// A turn the child runs inside its hold ends before the slot has settled: it is part of the
/// answer the hold ends with, and a failure of it must not settle the slot as failed (the tree
/// the answer names would be reaped).
#[test]
fn a_failing_turn_of_the_hold_does_not_settle_the_slot() {
    let out = Some(Err(HarnessError::Setup("provider refused".into())));
    assert!(
        crate::harness::children::later_news(true, false, &out).is_none(),
        "a hold turn's failure settled a Running slot"
    );
    assert!(
        crate::harness::children::later_news(true, true, &out).is_some(),
        "a later turn's failure after the answer is still news"
    );
}

/// A child that ends its turn over a job it started has not finished. The read is
/// [`Harness::open_processes`] - the store's rows, which is the query a restart's supervisor reads,
/// unioned with the live host - so a job either witness knows keeps its parent from reading *done*
/// over work that is still running.
#[test]
fn a_child_that_still_holds_an_open_process_is_waiting_and_not_done() {
    use letibot_tokencore::store::{Check, ProcState, ProcessRecord, Store};
    use letibot_tools::builtins::task::TaskStatus;

    let dir = std::env::temp_dir().join(format!(
        "letibot-child-wait-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = "s-child".into();
    // The byte vocabulary: this test is about a process row, not a model file.
    cfg.vocab_gguf = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap_or_else(|e| e.into_inner()) =
        crate::modes::ModeStore::default();
    let h = Harness::open(&parts, cfg, Hub::new("s-child")).expect("the child opens");

    // A child that started nothing holds nothing, and its turn ends with its answer.
    assert_eq!(h.open_processes(), Vec::<String>::new(), "nothing started");
    assert_eq!(
        waiting_on_jobs(&h.open_processes()),
        None,
        "nothing open is no wait - the ending turn settles `Done` with its answer"
    );

    // The job it backgrounded, as the store records it while the job exists - `record_start` writes
    // the row as the tool's call finishes, so it is there before the turn ends.
    let store = Store::open(&path).expect("the store");
    store
        .put_process(&ProcessRecord {
            state: ProcState::Running,
            ..ProcessRecord::starting("s-child", "j41", None, 1)
        })
        .expect("the job's row");
    // Another session's job is not this child's: the wait is per session.
    store
        .put_process(&ProcessRecord::starting("s-elsewhere", "j7", None, 2))
        .expect("the other session's row");

    let open = h.open_processes();
    assert_eq!(
        open,
        vec!["j41".to_string()],
        "the child holds the job it started"
    );
    let wait = waiting_on_jobs(&open).expect("a held job is a wait");
    match &wait {
        TaskStatus::Running {
            note: Some(note), ..
        } => {
            assert!(note.starts_with("waiting on 1 job(s)"), "{note}");
            assert!(note.contains("`j41`"), "the wait names the job: {note}");
        }
        other => panic!("a child that holds a job is not {other:?}"),
    }
    assert!(
        waiting_said(&open).is_some_and(|said| said.contains("`j41`")),
        "and the row a head draws says the same thing"
    );

    // The job ends: the child holds nothing again, and its next ending is its answer.
    store
        .check_process(
            "s-child",
            "j41",
            &Check::new(ProcState::Done, 2, 1, "probe").with_exit(0),
        )
        .expect("the job's end");
    assert_eq!(h.open_processes(), Vec::<String>::new(), "the job ended");
    assert_eq!(waiting_on_jobs(&h.open_processes()), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The wait's whole life on one slot: it is set by an ending that left a job open, the turn the
/// job's ending wakes is where `Done` is said - with the last word the child gave over the job when
/// that turn says nothing - and it is said ONCE, so a parent is not handed a second *answered again*
/// for work it has already been told about.
#[test]
fn a_waiting_childs_woken_turn_says_done_once() {
    use letibot_tools::builtins::task::TaskStatus;

    let said = "All done. Here is the handoff.";
    let slot = TaskSlot::new("s-parent");
    {
        let answer = AnswerOnce::new(&slot);
        answer.say_waiting(&["j41".to_string()], said);
        // A second path out of the same call cannot overwrite the wait with an ending.
        answer.say(TaskStatus::Done {
            answer: "not this".into(),
            child: None,
        });
    }
    assert!(
        matches!(slot.status(), TaskStatus::Running { note: Some(ref n), .. } if n.contains("`j41`")),
        "{:?}",
        slot.status()
    );
    assert!(slot.waiting_on_a_job());
    assert!(!slot.has_settled(), "the turn ended; nothing was answered");
    assert!(
        slot.news_is_a_later_turn(),
        "the turn a job's ending wakes is news, or the slot would say `waiting` for ever"
    );
    assert_eq!(slot.waiting_answer().as_deref(), Some(said));

    // The woken turn says NOTHING: on its own that is not news, and the wait's own last word is the
    // answer the parent is owed.
    let silent: Option<Result<Reply, HarnessError>> = None;
    let news = crate::harness::children::later_news(true, slot.news_is_a_later_turn(), &silent);
    assert!(news.is_none(), "a silent turn is not news by itself");
    let done = turn_end_news(news, true, &[], slot.waiting_answer().as_deref())
        .expect("the job ended and the child answered, in the word it had");
    assert_eq!(
        done,
        TaskStatus::Done {
            answer: said.into(),
            child: None
        }
    );
    slot.settle_later(done);
    assert!(!slot.waiting_on_a_job(), "the wait is over");

    // NOT a second delivery for the same work: with the slot answered, the same quiet turn is not
    // news, so nothing new reaches the parent's watcher.
    let second = turn_end_news(
        crate::harness::children::later_news(true, slot.news_is_a_later_turn(), &silent),
        true,
        &[],
        slot.waiting_answer().as_deref(),
    );
    assert!(
        second.is_none(),
        "a second settlement of one answer: {second:?}"
    );

    // And a turn that DOES speak is the child's last word, exactly as before this change.
    let spoke = Some(Ok(reply("the tests passed")));
    let again = turn_end_news(
        crate::harness::children::later_news(true, slot.news_is_a_later_turn(), &spoke),
        true,
        &[],
        slot.waiting_answer().as_deref(),
    )
    .expect("a later turn's words are news");
    assert_eq!(
        again,
        TaskStatus::Done {
            answer: "the tests passed".into(),
            child: None
        }
    );
}

/// The leak mac1 #4522 reported, as the shape it was: a child woken by job A's end ends its turn
/// with words while job B is still open, and its answer reaches the parent.
///
/// The woken turn's own news is `Done` - it spoke - so the hold cannot rest on the turn's silence.
/// It rests on `open`, read AFTER the turn: with `jB` still there the ending is the WAIT again, the
/// slot keeps the child's newest words, and `has_settled()` stays false, which is the whole of what
/// the parent's `task_result` can read. Measured on this tree it HOLDS (the first arm of
/// [`turn_end_news`] returns [`waiting_on_jobs`] before `news` is looked at), so this is a guard
/// against the leak coming back rather than a fix; the Dec 9 daemon that leaked is not what the
/// tree does today.
#[test]
fn a_turn_woken_by_one_job_does_not_settle_while_another_runs() {
    use letibot_tools::builtins::task::TaskStatus;

    let first = "both started; waiting on them";
    let slot = TaskSlot::new("s-parent");
    {
        let answer = AnswerOnce::new(&slot);
        answer.say_waiting(&["jA".to_string(), "jB".to_string()], first);
    }
    assert!(slot.waiting_on_a_job());
    assert!(!slot.has_settled(), "nobody has been told anything yet");

    // Job A ends, and the turn it wakes SPEAKS - the case that has news of its own.
    let spoke = Some(Ok(reply("A is done: it passed. B is still building.")));
    let news = crate::harness::children::later_news(true, slot.news_is_a_later_turn(), &spoke);
    assert!(
        matches!(news, Some(TaskStatus::Done { .. })),
        "the woken turn said something: {news:?}"
    );
    // `open` is read AFTER the turn: B is still running.
    let status = turn_end_news(
        news,
        true,
        &["jB".to_string()],
        slot.waiting_answer().as_deref(),
    )
    .expect("a held job is a status");
    match &status {
        TaskStatus::Running {
            note: Some(note), ..
        } => assert!(note.contains("`jB`"), "the wait names what is left: {note}"),
        other => panic!("a child whose second job still runs has not answered: {other:?}"),
    }
    // What `later_turn` and `a_child_turn_ended` do with it.
    if let TaskStatus::Running { note, .. } = &status {
        slot.wait_again(
            note.clone().unwrap_or_default(),
            Some("A is done: it passed. B is still building.".to_string()),
        );
    }
    assert!(
        !slot.has_settled(),
        "the parent is owed no answer while job B runs: {} ",
        "`task_result` would hand it this one"
    );
    assert_eq!(
        slot.waiting_answer().as_deref(),
        Some("A is done: it passed. B is still building."),
        "the child's newest word is kept for the turn that ends the wait"
    );

    // And when B ends too, the answer goes up - the wait was never an answer.
    let done = turn_end_news(
        crate::harness::children::later_news(true, slot.news_is_a_later_turn(), &None),
        true,
        &[],
        slot.waiting_answer().as_deref(),
    )
    .expect("nothing left to hold, so this turn ends the wait");
    assert!(
        matches!(done, TaskStatus::Done { .. }),
        "with nothing open the wait settles: {done:?}"
    );
}

/// A turn that ends over ANOTHER job is a wait again, never a `Done`: the child's answer is still
/// owed, and the parent is told the ending once, when there is one.
#[test]
fn a_turn_that_ends_over_a_new_job_is_a_wait_again() {
    use letibot_tools::builtins::task::TaskStatus;

    let held = turn_end_news(
        Some(TaskStatus::Done {
            answer: "done, I think".into(),
            child: None,
        }),
        true,
        &["j42".to_string()],
        None,
    )
    .expect("a held job is a status");
    match &held {
        TaskStatus::Running {
            note: Some(note), ..
        } => assert!(note.contains("`j42`"), "{note}"),
        other => panic!("a turn ending over a job is not {other:?}"),
    }
    // The same shape for a child that was already waiting and started a second job.
    let again = turn_end_news(None, true, &["j42".to_string()], Some("the first answer"));
    assert!(
        matches!(again, Some(TaskStatus::Running { .. })),
        "{again:?}"
    );
    // Nor is the harness's own clock a settlement of the wait: a plan-check runs no answer.
    let nag = turn_end_news(None, false, &[], Some("the first answer"));
    assert!(
        nag.is_none(),
        "the plan-check answered for the child: {nag:?}"
    );
}

/// The wait in words: every job by handle, four of them and then a count, because a child can
/// background a hundred and a status line is one line.
#[test]
fn the_wait_names_the_jobs_and_never_the_whole_list() {
    assert_eq!(
        waiting_where(&["j41".to_string()]),
        "waiting on 1 job(s) it started: `j41`"
    );
    assert_eq!(waiting_said(&[]), None, "nothing open is no row");
    let many: Vec<String> = (1..=100).map(|n| format!("j{n}")).collect();
    let line = waiting_where(&many);
    assert_eq!(
        line, "waiting on 100 job(s) it started: `j1`, `j2`, `j3`, `j4`, and 96 more",
        "the line stays one line"
    );
}

/// The same hold turn answering is not the child finishing: the parent would be told
/// an intermediate answer was the task's.
#[test]
fn an_answering_turn_of_the_hold_is_not_handed_up_as_the_child_finishing() {
    let out = Some(Ok(reply("waiting on two more files")));
    assert!(
        crate::harness::children::later_news(true, false, &out).is_none(),
        "a hold turn's answer was handed up"
    );
    assert!(crate::harness::children::later_news(true, true, &out).is_some());
}

/// A later turn that fails does not rewrite the record: the child answered, and a restart must
/// still hand its parent that answer and not the later turn's error.
#[test]
fn a_later_turn_that_fails_leaves_the_first_outcome_in_the_record() {
    use crate::subagent_record::{RunStore, SubagentRecord};
    use letibot_tokencore::store::{Store, SubagentRun};
    use letibot_tools::builtins::task::TaskStatus;

    let dir = std::env::temp_dir().join(format!(
        "letibot-later-fails-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("sessions.db");
    let store = Store::open(&path).expect("the store");
    store
        .put_subagent_run(&SubagentRun {
            child_id: "s-1-sub-1".into(),
            parent_id: "s-1".into(),
            state: "running".into(),
            prompt: "do the thing".into(),
            spec_json: "{}".into(),
            instance: "i-1".into(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 1,
        })
        .expect("the child's row");
    let record = SubagentRecord {
        store: RunStore {
            at: path.clone().into(),
            cell: Default::default(),
        },
        child: "s-1-sub-1".into(),
        registry: letibot_sessionlog::registry::Registry::new(),
        pending: None,
    };
    let slot = TaskSlot::recorded("s-1", Some(record));
    slot.settle(TaskStatus::Done {
        answer: "the first answer".into(),
        child: None,
    });
    slot.spoke_again("the second answer");
    slot.settle_later(TaskStatus::Failed {
        why: "provider refused".into(),
    });

    let row = store
        .subagent_run("s-1-sub-1")
        .expect("the read")
        .expect("the child's row");
    assert_eq!(
        row.state, "done",
        "a later failure became the child's verdict"
    );
    assert_eq!(row.outcome.as_deref(), Some("the first answer"));
    assert_eq!(
        row.later_answer.as_deref(),
        Some("the second answer"),
        "the later answer was cleared"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Only the newest later answer is ever read, so only it is kept.
#[test]
fn a_slot_keeps_the_newest_later_answer_and_not_every_one() {
    let slot = TaskSlot::recorded("s-1", None);
    slot.spoke_again("two");
    slot.spoke_again("three");
    assert_eq!(slot.newest_again().as_deref(), Some("three"));
    assert_eq!(slot.answers_kept(), 1);
}

/// A failed child's tree is removed before its survivors are handed to the parent. A handed-over
/// process keeps the directory it stands in, so the reverse order leaves it writing into a path
/// nothing owns - and the reap is the caller's, which is why the order is a function and not a habit.
#[test]
fn a_failed_childs_tree_goes_before_its_survivors_are_handed_over() {
    let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let said = crate::harness::children::a_failed_childs_ending(
        || {
            order.lock().unwrap().push("the tree is removed");
            Ok(())
        },
        || {
            order.lock().unwrap().push("the survivors are handed over");
            None
        },
    );
    let order = order.lock().unwrap().clone();
    assert_eq!(
        order,
        vec!["the tree is removed", "the survivors are handed over"],
        "the survivors were handed into a tree that was about to go"
    );
    assert!(said.is_none(), "a child with nothing left says nothing");
}

/// `/models NAME --subagents` is the operator's choice for this session's CHILDREN, and it is three
/// facts at once: the session's row (so a restart brings it back), the slot every spawn reads (so a
/// child spawned later STARTS there), and a line in every running child's own queue (so a running
/// one moves at its own boundary). This session's own model does not move, and `inherit` puts
/// everything back the way the tree's `[subagents] model` had it.
#[test]
fn the_sessions_subagent_choice_is_recorded_and_every_running_child_is_told() {
    use crate::harness::children::TaskSlot;
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("subagent-choice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    base.store = Some(db.clone());
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    // This session's tree, as the daemon hands it over: one child that has not finished.
    let slots: crate::harness::children::TaskSlots = Default::default();
    parts.tree_slots = Some(slots.clone());
    let registry = letibot_sessionlog::registry::Registry::new();
    // A child the daemon HOLDS: registered under this session, as `task`'s spawn registers one -
    // `new_hub` alone makes a hub nothing can find.
    let child = registry
        .create_under(
            "s-child",
            "the child",
            Default::default(),
            Some("s-parent".into()),
        )
        .expect("the child's hub");
    child.owned_by_its_own_thread();
    slots.lock().unwrap().push((
        "s-child".into(),
        std::sync::Arc::new(TaskSlot::new("s-parent")),
    ));
    // And a child whose thread HAS ended: it is told nothing, and the reply does not count it.
    slots.lock().unwrap().push((
        "s-gone".into(),
        std::sync::Arc::new(TaskSlot::recorded("s-parent", None)),
    ));
    slots
        .lock()
        .unwrap()
        .last()
        .expect("the second slot")
        .1
        .mark_exited();

    // `open_with_registry`, because `Harness::open` builds a FRESH EMPTY registry: the children a
    // spawn would register in are this daemon's own, and the fixture has to hand over the same one.
    let mut h = Harness::open_with_registry(
        &parts,
        base,
        Hub::new("s-parent"),
        None,
        None,
        registry.clone(),
    )
    .expect("the session opens");
    assert_eq!(h.subagents_model(), None, "nothing chosen yet");
    assert!(
        h.subagents_model_line().contains("inherit"),
        "the listing says where an unchosen session's subagents go: {}",
        h.subagents_model_line()
    );

    let reply = h.apply_subagents_model_choice(
        Some("glm-coding/glm-5.4".into()),
        Some(crate::harness::models::SwitchWhen::NextRound),
        Vec::new(),
    );
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(said.contains("glm-coding/glm-5.4"), "{said}");
    assert!(
        said.contains("1 running subagent was told"),
        "the running child is counted and the ended one is not: {said}"
    );
    assert!(
        said.contains("model:` still wins"),
        "the one thing that beats the choice is named: {said}"
    );
    // The row, which is what a restart reads.
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert_eq!(
        store.subagent_model("s-parent").unwrap().as_deref(),
        Some("glm-coding/glm-5.4")
    );
    // The slot every spawn reads, with the moment's word forwarded - the child answers it itself.
    assert_eq!(
        h.subagents_model().as_deref(),
        Some("glm-coding/glm-5.4"),
        "the spawn slot"
    );
    // The child's own reader takes it, which is the queue its thread reads: an owned hub has no
    // worker to hand the command to.
    let queued = match child.take_own_work() {
        letibot_sessionlog::hub::OwnWork::Command(c) => c,
        other => panic!("the child's own queue holds the line: {other:?}"),
    };
    assert_eq!(
        queued.kind,
        letibot_sessionlog::CommandKind::Slash {
            line: "models glm-coding/glm-5.4 next-round".into()
        },
        "the moment rides into the child's own line, so the child applies it at ITS boundary"
    );
    assert_eq!(
        queued.identity, "agent:s-parent",
        "and the child's queue says who moved it"
    );
    // This session's own turns did not move: the choice was never about them.
    assert_eq!(h.model_name(), "local");

    // The DEFAULTED moment - a card nobody answered falls to `turn-end` - is a word the child's own
    // parser must know, or the line arrives as a plain switch and *after each child's current turn*
    // becomes *at its next round*. `SwitchWhen::word()` spells it `turn-end`, and
    // `a_forwarded_turn_end_line_waits_for_the_childs_turn_to_end` proves the child reads it.
    let reply = h.apply_subagents_model_choice(
        Some("glm-coding/glm-5.4".into()),
        Some(crate::harness::models::SwitchWhen::TurnEnd),
        Vec::new(),
    );
    assert!(reply.ok, "{:?}", reply.lines);
    let queued = match child.take_own_work() {
        letibot_sessionlog::hub::OwnWork::Command(c) => c,
        other => panic!("the child's own queue holds the line: {other:?}"),
    };
    assert_eq!(
        queued.kind,
        letibot_sessionlog::CommandKind::Slash {
            line: "models glm-coding/glm-5.4 turn-end".into()
        }
    );

    // `inherit` puts the tree's word back for the children SPAWNED FROM NOW ON, and tells the
    // running ones nothing - because there is nothing honest to tell them: `models inherit` at a
    // child would be a conversation switch to a provider of that name, which no box has, and the
    // reply must not claim a child was told.
    let reply = h.apply_subagents_model_choice(None, None, Vec::new());
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.subagents_model(), None);
    assert_eq!(store.subagent_model("s-parent").unwrap(), None);
    let said = reply.lines.join(" ");
    assert!(
        said.contains("spawns from now on") && said.contains("running ones stay"),
        "the reply says what did and did not move: {said}"
    );
    // Nothing was queued at the child: its own reader finds the queue empty, which is what a
    // deadline of *now* answers.
    assert!(
        matches!(
            child.take_own_work_until(Some(std::time::Instant::now())),
            letibot_sessionlog::hub::OwnWork::TimedOut
        ),
        "THE DEFECT: a `models inherit` line queued at a child, which the child refuses"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A restart brings the operator's choice back with the session: the row is the whole record, and a
/// daemon that resumes the session seeds the slot every spawn reads from it. Written the way a
/// previous daemon would have left it - the row exists, the choice is on it - and read by an open
/// that has never heard of the choice.
#[test]
fn a_restart_brings_back_the_sessions_subagent_choice() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("subagent-choice-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    {
        let store = letibot_tokencore::store::Store::open(&db).expect("the store");
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: "s-restarted".into(),
                title: None,
                model_id: "qwen".into(),
                dialect_sha: "00".repeat(32),
                workspace_root: dir.display().to_string(),
                owner: "test".into(),
                role: None,
                approvers: vec![],
                parent_session_id: None,
            })
            .expect("the session row");
        store
            .set_subagent_model("s-restarted", Some("local"))
            .expect("the choice");
    }
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-restarted".into();
    base.store = Some(db.clone());
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let h = Harness::open(&parts, base, Hub::new("s-restarted")).expect("the session opens");
    assert_eq!(
        h.subagents_model().as_deref(),
        Some("local"),
        "THE DEFECT: a restart forgets the model the operator chose for this session's subagents"
    );
    // And a spawn that names none reads THAT, before the tree's `[subagents] model`.
    assert_eq!(
        crate::harness::children::spawn_model_named(None, h.subagents_model().as_deref(), None),
        Some("local")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first scope: `/models` typed while looking at a SUBAGENT is about that child's own
/// conversation - and about that child's own subagents when the line says `--subagents` - and the
/// two rows it writes are the child's. It reached the child as a door it did not own, so the verb
/// could not be used where the operator was standing.
#[test]
fn a_childs_models_line_moves_that_child_and_no_other_session() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("child-models-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let file = dir.join("providers.toml");
    // The file names the doors' keys AND the default model, because the line below names only the
    // door: what a bare door's default is must be this fixture's answer, not the machine's.
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm-coding]\nkey = \"k\"\nmodel = \"glm-5.4\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("the fixture's providers");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.session_id = "s-child-of-s-one".into();
    cfg.parent_session_id = Some("s-one".into());
    cfg.store = Some(db.clone());
    cfg.providers_file = Some(file);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    // The parent's hub, where the pane's row for this child lives: a child reports its own model
    // moves there, and a fresh registry would have nobody to tell.
    let registry = letibot_sessionlog::registry::Registry::new();
    let parent = registry
        .create("s-one", "the parent", Default::default())
        .expect("the parent's hub");
    let mut h = Harness::open_with_registry(
        &parts,
        cfg,
        Hub::new("s-child-of-s-one"),
        None,
        None,
        registry,
    )
    .expect("the child opens");
    assert_eq!(h.model_name(), "local", "the daemon's own server to start");
    // The spawn's own row, as the pane first sees it.
    parent.publish(letibot_sessionlog::event::SessionEvent::Subagent {
        subagent_id: "s-child-of-s-one".into(),
        state: "running".into(),
        prompt: "port the widgets".into(),
        role: "coder".into(),
        task: "port the widgets".into(),
        model: "local".into(),
        answer: None,
        slug: "port".into(),
    });

    // `/models deepseek` ON THE CHILD: the child's conversation moves, and its own row says so.
    let reply = h.apply_a_models_line("models deepseek/deepseek-flash");
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.model_name(), "deepseek/deepseek-flash");
    // And the pane is told: THE DEFECT was that the `Subagent` event was published once, at the
    // spawn, so the one place the operator looks to see a child's model named the one it STARTED
    // on. Nothing else in the event is said by the child - its prompt and state are the parent's.
    let said: Vec<(String, String, String)> = parent
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::event::SessionEvent::Subagent {
                subagent_id,
                state,
                prompt,
                model,
                ..
            } if subagent_id == "s-child-of-s-one" => {
                Some((state.clone(), prompt.clone(), model.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        said.last().map(|(_, _, m)| m.as_str()),
        Some("deepseek/deepseek-flash"),
        "the child's own switch is on the parent's hub: {said:?}"
    );
    assert_eq!(
        said.last().map(|(s, p, _)| (s.as_str(), p.as_str())),
        Some(("", "")),
        "and it says nothing it cannot answer for: {said:?}"
    );
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert_eq!(
        store
            .provider_choice("s-child-of-s-one")
            .unwrap()
            .as_deref(),
        Some("deepseek/deepseek-flash"),
        "the CHILD's row, which is where a head switching to it reads what it is on"
    );
    assert_eq!(
        store.provider_choice("s-one").unwrap(),
        None,
        "and nothing was written for its parent"
    );

    // `/models NAME --subagents` ON THE CHILD: the child's own subagents, on the child's row - the
    // scope is per session, so a child that spawns children can name theirs without touching its
    // parent's.
    let reply = h.apply_a_models_line("models glm-coding --subagents");
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.subagents_model().as_deref(), Some("glm-coding/glm-5.4"));
    assert_eq!(
        store.subagent_model("s-child-of-s-one").unwrap().as_deref(),
        Some("glm-coding/glm-5.4")
    );
    assert_eq!(store.subagent_model("s-one").unwrap(), None);
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "and the child's own turns were not moved by the children's scope"
    );

    // The listing a head in the child draws says both facts, and where the unchosen one comes from.
    let listing = h.models_listing_reply();
    let text = listing.lines.join("\n");
    assert!(
        text.contains("now answering: deepseek/deepseek-flash"),
        "{text}"
    );
    assert!(text.contains("subagents: glm-coding/glm-5.4"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `turn-end` is a word the daemon sends and the daemon must parse. A session's choice for its
/// subagents is forwarded to each child as `/models NAME <moment>`, and
/// `SwitchWhen::word()` spells the third moment `turn-end` - which `ModelsWhen::of_word` did not
/// know, so the line arrived as a PLAIN switch and *after each child's current turn* was silently
/// degraded to *at its next round*. The moment an operator answers a card for, and the one a card
/// nobody answers defaults to, were both this word.
///
/// Driven through the door a child's turn actually uses: the line is queued at it, and a round
/// boundary reads it.
#[test]
fn a_forwarded_turn_end_line_waits_for_the_childs_turn_to_end() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("turn-end-word-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("the fixture's providers");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    // A child, opened on its own hub: the line reaches it through the same queue a forward uses.
    cfg.session_id = "s-child".into();
    cfg.parent_session_id = Some("s-parent".into());
    cfg.providers_file = Some(file);
    let hub = Hub::new("s-child");
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("the child opens");
    h.prompt_in_flight
        .store(true, std::sync::atomic::Ordering::SeqCst);

    hub.submit_daemon(
        "agent:s-parent",
        "subagents-model",
        letibot_sessionlog::CommandKind::Slash {
            line: "models deepseek/deepseek-flash turn-end".into(),
        },
    );
    h.apply_queued_model();
    assert_eq!(
        h.model_name(),
        "local",
        "THE DEFECT: a `turn-end` line read as a plain switch, which moves at once"
    );
    assert_eq!(
        h.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::models::SwitchWhen::TurnEnd),
        "the moment the operator chose is the one recorded"
    );
    // And the turn's end is where it stands - the door `end_turn_clock` uses.
    h.apply_pending_switch();
    assert_eq!(h.model_name(), "deepseek/deepseek-flash");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A box whose `providers.toml` is the test's own, and the guard that keeps the pointer held for
/// the whole test. The `/models` act resolves through the SESSION's file when it names one and
/// through the box's file otherwise, so for a session with no `providers_file` the pointer is the
/// hermetic way in - and it is held under `EnvGuard` because a parallel test that moves
/// `$XDG_CONFIG_HOME` or `$HOME` takes this file away mid-run. Here `deepseek` has a key and
/// `glm-coding` has none, which is the whole difference between the switch that lands and the one
/// that comes back with `/models glm-coding --key PASTE`; on a machine with no keys at all, these
/// tests say the same thing, which the standing harnessd reds on this box's own file are what
/// this avoids.
fn a_box_with_its_own_providers(tag: &str) -> (letibot_testenv::EnvGuard, PathBuf) {
    let mut env = letibot_testenv::EnvGuard::lock();
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config").join("letibot");
    std::fs::create_dir_all(&config).expect("the scratch config directory");
    std::fs::write(
        config.join("providers.toml"),
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("the fixture's providers");
    env.set("XDG_CONFIG_HOME", dir.join("config"));
    (env, dir)
}

/// A parent with a runner, and the one child it started: a hub in the parent's registry, a slot
/// owned by the parent, and a harness over that hub - the three pieces the daemon keeps on three
/// threads and a test has to hold in one. The child answers on `local`, which is what makes
/// `deepseek/deepseek-flash` a move rather than a no-op.
struct ParentAndChild {
    /// Held, not used: the pointer to this test's own `providers.toml` is what both doors read, and
    /// the guard puts the box's back when the test ends.
    _env: letibot_testenv::EnvGuard,
    dir: PathBuf,
    /// The parent's own hub, where a child's row is published.
    parent_hub: Arc<letibot_sessionlog::Hub>,
    /// The child's hub: the queue the parent's line lands on, and the reader of it between turns.
    child_hub: Arc<letibot_sessionlog::Hub>,
    /// The shared tree slot list, which is what makes one child's handle knock on the same slot for
    /// its parent's runner and for a second runner over the same parts.
    slots: crate::harness::children::TaskSlots,
    parts: Parts,
    runner: HarnessTaskRunner,
    child: Harness,
}

const A_CHILD_OF_S_PARENT: &str = "s-parent-sub-1";

fn a_parent_and_the_child_it_started(tag: &str) -> ParentAndChild {
    use crate::harness::children::TaskSlot;
    let (env, dir) = a_box_with_its_own_providers(tag);
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    // The tree's slot list, shared: the one the daemon hands every runner of one tree, which is
    // why a handle that is not this session's child has to be refused by name rather than missed.
    let slots: crate::harness::children::TaskSlots = Default::default();
    parts.tree_slots = Some(slots.clone());
    let registry = letibot_sessionlog::registry::Registry::new();
    let parent_hub = registry
        .create_under("s-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let child_hub = registry
        .create_under(
            A_CHILD_OF_S_PARENT,
            "the child",
            Default::default(),
            Some("s-parent".into()),
        )
        .expect("the child's hub");
    // A child's hub is read by its own thread, and `take_own_work_until` is that thread's door: the
    // one that reads a queued line between turns. Without this the hub has the daemon's worker.
    child_hub.owned_by_its_own_thread();
    let runner = HarnessTaskRunner::for_enqueue(&parts, base.clone(), registry.clone(), Vec::new());
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    slots.lock().expect("task slots").push((
        A_CHILD_OF_S_PARENT.into(),
        Arc::new(TaskSlot::new("s-parent")),
    ));
    let mut child_cfg = base;
    child_cfg.session_id = A_CHILD_OF_S_PARENT.into();
    child_cfg.parent_session_id = Some("s-parent".into());
    let child = Harness::open_with_registry(
        &parts,
        child_cfg,
        child_hub.clone(),
        None,
        None,
        registry.clone(),
    )
    .expect("the child opens");
    assert_eq!(child.model_name(), "local");
    ParentAndChild {
        _env: env,
        dir,
        parent_hub,
        child_hub,
        slots,
        parts,
        runner,
        child,
    }
}

/// R482, the parent's door. `task_model` moves the child a session started: the parent never
/// touches the engine under a child it does not own a thread of - it queues the same line a head
/// types at that child - and the child answers it as itself, so the model the child's NEXT turn
/// answers on is the one the parent named. The defect this pins is the shape of the door: a tool
/// that reported a move it had not made, or made one by writing a row no session was reading.
#[test]
fn a_parents_task_model_moves_the_child_it_started_and_its_next_turn_answers_on_it() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let mut world = a_parent_and_the_child_it_started("parent-task-model");

    let said = world
        .runner
        .set_model(
            A_CHILD_OF_S_PARENT,
            "deepseek/deepseek-flash",
            ModelWhen::default(),
        )
        .expect("the child is live, the name is the box's, so the line is queued");
    assert!(said.contains("deepseek/deepseek-flash"), "{said}");
    // The parent's call moved nothing by itself. It has no hand in the child's engine: the child
    // answers on what its own thread put in place, and that thread has not read the queue yet.
    assert_eq!(
        world.child.model_name(),
        "local",
        "THE DEFECT this shape removes: a parent's tool re-seating a child under its own thread"
    );

    // The child's between-turns door takes it - `serve_child_with`'s `take_own_work_until` - and
    // reads it as the verb it is.
    let work = world.child_hub.take_own_work_until(None);
    let letibot_sessionlog::hub::OwnWork::Command(cmd) = work else {
        panic!("the child's queue held no command: {work:?}");
    };
    assert_eq!(
        crate::harness::children::child_command(
            &cmd.kind,
            // The line came from the parent's tool, not from a person at a head.
            &crate::harness::Voice::Peer("s-parent".into()),
        ),
        crate::harness::children::ChildCommand::Models,
        "a parent's model line is the child's own `/models`, answered by the child"
    );
    let letibot_sessionlog::CommandKind::Slash { line } = &cmd.kind else {
        unreachable!("`child_command` answers `/models` and nothing else");
    };
    // The default moment is spelled, not left off: a bare line is the one a stalled round cuts for
    // (R421), and this child was told the turn's end. `apply_a_models_line` below is a door with no
    // call in flight, where every moment but the fold's means now, so the switch still lands.
    assert_eq!(line, "models deepseek/deepseek-flash turn-end", "{line}");
    let reply = world.child.apply_a_models_line(line);
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(
        world.child.model_name(),
        "deepseek/deepseek-flash",
        "the child's next turn answers on the model the parent named: {:?}",
        reply.lines
    );
    // And the pane is told. The child publishes its own model move to its parent's hub, so the row
    // the operator looks at says the model the PARENT chose: a tool that moved a child and left its
    // row naming the old one would be a switch the dashboard contradicts.
    let on_the_row: Vec<String> = world
        .parent_hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::SessionEvent::Subagent {
                subagent_id, model, ..
            } if subagent_id == A_CHILD_OF_S_PARENT => Some(model.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        on_the_row.last().map(String::as_str),
        Some("deepseek/deepseek-flash"),
        "the child's own row never learned what the parent moved it to: {on_the_row:?}"
    );
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// An unknown name and a door with no key behind it are refused at the parent, with the fix
/// `/models` gives - not a paraphrase of it, the SAME lines. The comparison is the test: the
/// parent resolves through the same function the child's door resolves through, so the two
/// refusals cannot drift, and nothing was queued at the child either way.
#[test]
fn a_parents_task_model_refuses_a_name_the_box_cannot_answer_to_with_the_same_fix() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let mut world = a_parent_and_the_child_it_started("parent-task-model-refused");

    for want in ["no-such-door-at-all", "glm-coding"] {
        let refused = world
            .runner
            .set_model(A_CHILD_OF_S_PARENT, want, ModelWhen::default())
            .expect_err("{want} is not a model this box answers on");
        // The child's own door, asked the same word in its own file: one implementation, so the
        // parent's refusal is `/models`'s refusal, fix line and all.
        let at_the_child = world.child.apply_a_models_line(&format!("models {want}"));
        assert!(!at_the_child.ok, "{want} resolved where it should not have");
        assert_eq!(
            refused,
            at_the_child.lines.join("\n"),
            "the parent's refusal is not the one `/models` gives for `{want}`"
        );
        // The shape of the fix, whatever the word: a key can be pasted at the door.
        if want == "glm-coding" {
            assert!(
                refused.contains("/models glm-coding --key PASTE"),
                "the missing-key refusal lost its fix: {refused}"
            );
        }
        // Nothing reached the child: no line on its queue, no model moved.
        assert!(
            !world.child_hub.work_pending(),
            "a refused name was still queued at `{A_CHILD_OF_S_PARENT}`"
        );
        assert_eq!(world.child.model_name(), "local", "{want}");
    }
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// The switch lands between turns, not mid-call. A parent's line is a queued command, so a child
/// with a turn in flight is not re-seated under it: with `turn-end` named, the running turn reads
/// the line and RECORDS the switch rather than making it, and the model moves where the turn ends.
/// A word the parent can name because the line it sends is `/models`' line, moment words included.
#[test]
fn a_parents_model_line_waits_for_the_childs_turn_to_end() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let mut world = a_parent_and_the_child_it_started("parent-task-model-turn-end");
    // A turn in flight, told the way the daemon tells it: the flag the round sets and the queue
    // reads. A fixture's provider answers in a millisecond, so this is the fact, not a race.
    world
        .child
        .prompt_in_flight
        .store(true, std::sync::atomic::Ordering::SeqCst);

    world
        .runner
        .set_model(
            A_CHILD_OF_S_PARENT,
            "deepseek/deepseek-flash",
            ModelWhen::TurnEnd,
        )
        .expect("the child is live and the word is one `/models` takes");
    // The running turn's own door reads the line - the only one that could move it mid-turn. The
    // spelled word takes the when-word arm of it, which RECORDS the switch and answers `true`: that
    // word's meaning here is "a moment was read, check the new window's wall before the next
    // attempt" (R500, `apply_queued_model`'s `made`), and the door the line used before the word
    // rode it answers `false` for the same recorded pend. So the word is not asserted here - the
    // model is.
    assert!(
        world.child.apply_queued_model(),
        "a spelled `turn-end` was not read as the when-word it is"
    );
    assert_eq!(
        world.child.model_name(),
        "local",
        "THE DEFECT: a parent's switch arriving under a call in flight moved the model"
    );
    assert_eq!(
        world.child.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::models::SwitchWhen::TurnEnd),
        "the moment the parent named is the one recorded"
    );
    // The turn's end is where it stands.
    world.child.apply_pending_switch();
    assert_eq!(
        world.child.model_name(),
        "deepseek/deepseek-flash",
        "and it did not wait past the turn it was told to wait out"
    );
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// The four moments a parent can name are `/models`' own four, and the answer says which one the
/// call took. THE DEFECT: one hedged sentence for all four, so a parent that said `now` and a parent
/// that said nothing were told the same thing, and could not tell a cancelled round from a waited
/// one. The WORD rides the child's line too - all four of them, the turn's end included, so the
/// sentence a parent is answered with and the line the child reads name the same moment.
#[test]
fn a_parents_task_model_says_which_moment_it_took() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    for (when, word, in_the_answer) in [
        (
            ModelWhen::TurnEnd,
            " turn-end",
            "at the END of the turn it is in",
        ),
        (
            ModelWhen::NextRound,
            " next-round",
            "at its next round boundary",
        ),
        (ModelWhen::Now, " now", "the call in flight is cancelled"),
        (
            ModelWhen::OnCompaction,
            " on-compaction",
            "when its NEXT FOLD lands",
        ),
    ] {
        let world = a_parent_and_the_child_it_started("parent-task-model-moment");
        // A turn in flight, told the way the parent's door reads it: `Hub::turn_in_flight` is the
        // hub's turn view, not the harness's round flag. The moment is a real choice only then, and
        // it is the one shape where the four sentences differ from each other.
        world
            .child_hub
            .publish(letibot_sessionlog::SessionEvent::TurnStarted {
                turn_id: "t-the-moment".into(),
                model: String::new(),
                ledger_head: String::new(),
                began_ms: Some(letibot_sessionlog::registry::now_ms()),
            });
        let said = world
            .runner
            .set_model(A_CHILD_OF_S_PARENT, "deepseek/deepseek-flash", when)
            .expect("the child is live and the moment is one the card offers");
        assert!(said.contains(in_the_answer), "{when:?} was said as: {said}");
        let letibot_sessionlog::hub::OwnWork::Command(cmd) =
            world.child_hub.take_own_work_until(None)
        else {
            panic!("the child's queue held no command for {when:?}");
        };
        assert_eq!(
            cmd.kind,
            letibot_sessionlog::CommandKind::Slash {
                line: format!("models deepseek/deepseek-flash{word}")
            },
            "the moment the parent named rides into the child's own line"
        );
        let _ = std::fs::remove_dir_all(&world.dir);
    }
}

/// What the child's row in `task_result` reads: the model it answers on, the moment the switch that
/// put it there was taken at, and what it has been told and has not taken. All three are the CHILD's
/// facts - a parent's `task_model` answer can only say *queued*, and this is the next look.
#[test]
fn a_running_childs_model_fact_says_what_landed_and_what_waits() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let mut world = a_parent_and_the_child_it_started("child-model-fact");
    let plain = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child's session is open, so its wiring row is there");
    assert!(
        !plain.model.is_empty(),
        "the row always names what the child answers on: {plain:?}"
    );
    assert!(
        plain.taken.is_none(),
        "nothing has landed: {:?}",
        plain.taken
    );
    assert!(plain.waiting.is_none(), "and nothing waits");
    // A switch told to wait for a fold is RECORDED, and said as waiting with its moment.
    world
        .child
        .prompt_in_flight
        .store(true, std::sync::atomic::Ordering::SeqCst);
    world
        .runner
        .set_model(
            A_CHILD_OF_S_PARENT,
            "deepseek/deepseek-flash",
            ModelWhen::OnCompaction,
        )
        .expect("the child is live");
    assert!(world.child.apply_queued_model(), "the child read its line");
    let waiting = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child's session is open");
    assert_eq!(
        waiting
            .waiting
            .as_ref()
            .map(|w| (w.model.as_str(), w.when.as_str())),
        Some(("deepseek/deepseek-flash", "on-compaction")),
        "the row says what is pending and at which moment"
    );
    assert_ne!(
        waiting.model, "deepseek/deepseek-flash",
        "and it has not landed yet"
    );
    // A turn's end is not a fold, so the switch stands; the fold's own door takes it, and there the
    // moment it was taken at goes on the record.
    world.child.apply_pending_switch();
    assert_ne!(
        world
            .runner
            .child_model(A_CHILD_OF_S_PARENT)
            .expect("the child is open")
            .model,
        "deepseek/deepseek-flash",
        "a turn's end is not a fold"
    );
    world.child.apply_a_switch_the_fold_brought();
    let landed = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child is open");
    assert_eq!(landed.model, "deepseek/deepseek-flash");
    assert_eq!(
        landed.taken.as_ref().map(|t| t.when.as_str()),
        Some("on-compaction"),
        "the row names the moment the switch was taken at"
    );
    assert!(landed.waiting.is_none(), "and nothing is left pending");
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// The fold's own half of the door a PARKED child reads. `child_command`'s `Models` arm answers a
/// queued `/models` line through `apply_a_models_line`, which had thrown the moment away: a parent's
/// `task_model NAME on-compaction` reaching a child between turns moved it AT ONCE, so the model that
/// was supposed to write the next summary was already gone and the switch the caller asked to wait
/// for had nothing left to wait for. A turn's end is not a fold, and the fold's door is the only
/// thing that takes it.
#[test]
fn a_fold_lands_the_switch_a_parents_line_pended_at_the_child() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let mut world = a_parent_and_the_child_it_started("child-models-on-compaction-fold");
    // The line `HarnessTaskRunner::set_model` queues for `task_model NAME on-compaction`, as the
    // child's own door reads it.
    let reply = world
        .child
        .apply_a_models_line("models deepseek/deepseek-flash on-compaction");
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(
        world.child.model_name(),
        "local",
        "no fold has come, so the child still answers on the model it was on: {:?}",
        reply.lines
    );
    // The wait is a fact another session can read: the pending row, with its moment.
    let waiting = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child's session is open");
    assert_eq!(
        waiting
            .waiting
            .as_ref()
            .map(|w| (w.model.as_str(), w.when.as_str())),
        Some(("deepseek/deepseek-flash", "on-compaction")),
        "the child's row says what waits and at which moment: {waiting:?}"
    );
    // A turn's end is not a fold: the switch stands, said once when it was chosen.
    world.child.apply_pending_switch();
    assert_eq!(
        world.child.model_name(),
        "local",
        "a turn's end took a switch that waits for a fold"
    );
    // The fold lands: the model the child was on wrote the summary, and the round after it is the
    // new model's first.
    world.child.apply_a_switch_the_fold_brought();
    assert_eq!(
        world.child.model_name(),
        "deepseek/deepseek-flash",
        "the fold's door did not take the switch it is the door for"
    );
    assert!(
        world
            .runner
            .child_model(A_CHILD_OF_S_PARENT)
            .expect("the child is open")
            .waiting
            .is_none(),
        "a switch the fold took is still said as waiting"
    );
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// THE WAIT a pended switch never covered: the door that takes a `next-round` or `now` line up is the
/// steering poll, which has no way back to the harness, so the row is said from the ask itself. THE
/// DEFECT: a parent that told its working child `next-round` and then looked saw `· on <the model it
/// is on>` and nothing about the switch, because `waiting` was read only off a pended switch - and
/// those two moments are never pended.
#[test]
fn a_line_taken_up_mid_turn_is_said_as_waiting_before_it_lands() {
    use crate::harness::models::SwitchWhen;
    use letibot_tools::builtins::task::TaskRunner as _;
    let world = a_parent_and_the_child_it_started("child-model-stashed-line");
    let before = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child's session is open");
    assert!(before.waiting.is_none(), "nothing waits yet: {before:?}");
    // The steering poll's own act, in a lib test: the line is taken up mid-turn and left for the
    // round boundary, which is the whole window a parent can look inside.
    world.child.switch_ask.stash_line(
        "models deepseek/deepseek-flash next-round".into(),
        SwitchWhen::NextRound,
    );
    let waiting = world
        .runner
        .child_model(A_CHILD_OF_S_PARENT)
        .expect("the child's session is open");
    assert_eq!(
        waiting
            .waiting
            .as_ref()
            .map(|w| (w.model.as_str(), w.when.as_str())),
        Some(("deepseek/deepseek-flash", "next-round")),
        "the row says the switch the boundary will take, and at which moment"
    );
    assert_ne!(
        waiting.model, "deepseek/deepseek-flash",
        "and it is not the model the child answers on yet"
    );
    // The boundary reads the cell: the row goes with it, so a wait that has ended is not still said.
    assert!(
        world.child.switch_ask.resolve().is_some(),
        "the line was there to be read"
    );
    assert!(
        world
            .runner
            .child_model(A_CHILD_OF_S_PARENT)
            .expect("the child's session is open")
            .waiting
            .is_none(),
        "a line the turn has taken up is no longer a wait"
    );
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// Three spellings of one thing: the word a parent names in a tool call, the word the settings row
/// carries, and the word `/models` parses out of the line the child reads. A word that drifted between
/// them would make a parent's `now` the child's turn's end, and nothing else in the tree would say so.
#[test]
fn the_parents_moment_words_are_the_childs_moment_words() {
    use crate::harness::models::SwitchWhen;
    use letibot_tools::builtins::task::ModelWhen;
    for (parent, child) in [
        (ModelWhen::TurnEnd, SwitchWhen::TurnEnd),
        (ModelWhen::NextRound, SwitchWhen::NextRound),
        (ModelWhen::Now, SwitchWhen::Now),
        (ModelWhen::OnCompaction, SwitchWhen::OnCompaction),
    ] {
        assert_eq!(parent.word(), child.word(), "one moment, one word");
        // The spelling that bites: a word the slash parser does not know is read as a MODEL NAME and
        // not as a moment at all. So the ask is not the bare word but the LINE the parent's door
        // writes, read back: a moment that does not survive `Slash::parse` is a moment the child
        // never gets, whatever the tool was handed. That is how a `turn-end` arrived as an unnamed
        // line, and an unnamed line is what a stalled round cuts for (R421).
        assert_eq!(
            crate::slash::ModelsWhen::of_word(parent.word()).and_then(SwitchWhen::of_line),
            Some(child),
            "the word the parent's door writes is a moment the slash parser reads"
        );
        let line = format!("models deepseek/deepseek-flash {}", parent.word());
        let parsed = match crate::slash::Slash::parse(&line) {
            crate::slash::Slash::ModelsSet { when, .. } => when,
            other => panic!("`{line}` is not a model switch: {other:?}"),
        };
        assert_eq!(
            SwitchWhen::of_line(parsed),
            Some(child),
            "THE MIRROR: the line a parent leaves in its child's queue reads back as the moment it \
             named - {parent:?} through {line:?}"
        );
    }
}

/// A parent moves ITS children, and nobody else's. `task_result` reads the whole tree on purpose -
/// an ancestor collects what a grandchild answered - but a model is the other direction: the
/// session that started a child chose what it answers on, and only that session can change it.
#[test]
fn a_parent_cannot_move_a_child_it_did_not_start() {
    use crate::harness::children::TaskSlot;
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let world = a_parent_and_the_child_it_started("parent-task-model-not-mine");
    // A second runner over the SAME parts, standing for another session of the same tree: the slot
    // list is shared down the tree, so its handle is on the list, and only the owner is not this.
    let mut other_cfg = world.runner.base.clone();
    other_cfg.session_id = "s-a-nobody".into();
    let other = HarnessTaskRunner::for_enqueue(
        &world.parts,
        other_cfg,
        world.runner.registry.clone(),
        Vec::new(),
    );
    let refused = other
        .set_model(
            A_CHILD_OF_S_PARENT,
            "deepseek/deepseek-flash",
            ModelWhen::default(),
        )
        .expect_err("a child of another session is not this one's to move");
    assert!(refused.contains("s-parent"), "{refused}");
    assert!(
        !world.child_hub.work_pending(),
        "the refusal still queued a line at the child"
    );
    // And the same runner, asked about a slot its OWN session never started: the arm is the
    // owner's name and not a missing handle, which is what makes it say who does hold it.
    world.slots.lock().expect("task slots").push((
        "s-a-nobody-sub-1".into(),
        Arc::new(TaskSlot::new("s-a-nobody")),
    ));
    let refused = world
        .runner
        .set_model(
            "s-a-nobody-sub-1",
            "deepseek/deepseek-flash",
            ModelWhen::default(),
        )
        .expect_err("the slot is on the shared list and is not this session's");
    assert!(refused.contains("s-a-nobody"), "{refused}");
    assert!(
        !world.child_hub.work_pending(),
        "a child of another session was still told"
    );
    let _ = std::fs::remove_dir_all(&world.dir);
}

/// The "when" card answered for a scope of CHILDREN: the choice and the moment go to the running
/// children, and this session's own model does not move - which is the one thing a shared `Asked`
/// cell could get wrong, since every other answer in it is a switch of this conversation.
#[test]
fn a_when_answer_about_the_children_moves_the_children_and_not_the_session() {
    use crate::harness::models::SwitchWhen;
    use crate::harness::switch_ask::{Asked, ReadAs};
    use letibot_tokencore::store::Store;
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("children-when-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-asked".into();
    base.parent_session_id = None;
    base.store = Some(db.clone());
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let slots: crate::harness::children::TaskSlots = Default::default();
    parts.tree_slots = Some(slots.clone());
    let registry = letibot_sessionlog::registry::Registry::new();
    let child = registry
        .create_under(
            "s-asked-child",
            "the child",
            Default::default(),
            Some("s-asked".into()),
        )
        .expect("the child's hub");
    child.owned_by_its_own_thread();
    slots.lock().unwrap().push((
        "s-asked-child".into(),
        std::sync::Arc::new(crate::harness::children::TaskSlot::new("s-asked")),
    ));
    let mut h =
        Harness::open_with_registry(&parts, base, Hub::new("s-asked"), None, None, registry)
            .expect("the session opens");

    // The card answered "now, in every child".
    *h.switch_ask.cell.lock().unwrap() = Some(Asked::Answered {
        choice: None,
        target: "glm-coding/glm-5.4".into(),
        when: SwitchWhen::Now,
        by: "dead".into(),
        subagents: true,
    });
    assert!(
        h.read_the_asked_switch(ReadAs::Boundary).expect("read"),
        "the turn acts on the answer"
    );
    assert_eq!(
        h.model_name(),
        "local",
        "THE DEFECT: an answer about the children switching THIS conversation"
    );
    assert!(
        h.pending_switch.is_none(),
        "and nothing is left waiting for this session's turns to end"
    );
    assert_eq!(h.subagents_model().as_deref(), Some("glm-coding/glm-5.4"));
    let store = Store::open(&db).expect("the store");
    assert_eq!(
        store.subagent_model("s-asked").unwrap().as_deref(),
        Some("glm-coding/glm-5.4")
    );
    let queued = match child.take_own_work() {
        letibot_sessionlog::hub::OwnWork::Command(c) => c,
        other => panic!("the child's queue: {other:?}"),
    };
    assert_eq!(
        queued.kind,
        letibot_sessionlog::CommandKind::Slash {
            line: "models glm-coding/glm-5.4 now".into()
        },
        "the moment the operator chose rides into each child's own line"
    );

    // And a SHORTCUT line (not the card) is read the same way: the scope is resolved from the line.
    *h.switch_ask.cell.lock().unwrap() = Some(Asked::Line {
        line: "models inherit --subagents next-round".into(),
        when: SwitchWhen::NextRound,
    });
    assert!(h.read_the_asked_switch(ReadAs::Boundary).expect("read"));
    assert_eq!(
        h.subagents_model(),
        None,
        "inherit put the tree's word back"
    );
    assert_eq!(store.subagent_model("s-asked").unwrap(), None);
    assert!(
        matches!(
            child.take_own_work_until(Some(std::time::Instant::now())),
            letibot_sessionlog::hub::OwnWork::TimedOut
        ),
        "inherit tells the running children nothing: `models inherit` is not a word a child answers"
    );
    assert_eq!(h.model_name(), "local", "still this session's own model");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `task_result`'s children come from two reads: the slots this session started, and the store's
/// children of it that have no `subagent_run` record. Nobody spawned a shadow, so it has no record
/// and hangs off the session it watches - it was listed as a child whose record was lost. It is one
/// of the harness's own agents, which is the test the subagents pane refuses it by as well.
#[test]
fn a_store_child_with_no_record_is_listed_only_when_it_is_one() {
    use letibot_tokencore::store::{NoRecord, UnrecordedChild};
    let row = |id: &str, role: Option<&str>, title: &str| UnrecordedChild {
        id: id.into(),
        title: Some(title.into()),
        role: role.map(str::to_string),
        workspace_root: "/w".into(),
        created_ms: 0,
        why: NoRecord::Due,
        last_item: None,
    };
    assert!(
        crate::harness::children::is_a_daemon_helper(&row(
            "s-habr-shadow",
            Some(letibot_sessionlog::SHADOW_SEAT),
            "shadow · turn_end on"
        )),
        "so `task_result` does not list it as a child whose record was lost"
    );
    // The seat is the mark the STORE always writes for a shadow (`shadow::record`'s
    // `put_session`), and it is the only one this read can see: `UnrecordedChild` carries no
    // origin, and the id's `-shadow` suffix is a name, not a mark.
    assert!(
        crate::harness::children::is_a_daemon_helper(&row(
            "s-gk-0",
            Some(letibot_sessionlog::GATEKEEPER_SEAT),
            "a review"
        )),
        "nor a review started for this session"
    );
    // A real child of the same store read: whatever seat its spawn chose, and whatever brief it was
    // handed, it is a child.
    for role in [None, Some("explore"), Some("coder"), Some("reviewer")] {
        assert!(
            !crate::harness::children::is_a_daemon_helper(&row("s-sub-1", role, "read the repo")),
            "{role:?} is a child's own seat"
        );
    }
}

/// The daemon's half of a parent reading its children's work: the runner hands up the process
/// table of every RUNNING child of this session, and of nobody else's. A child that has exited
/// drops out with its backend, and a slot whose child never opened has nothing to read - both are
/// skipped rather than drawn as a child holding nothing, which is what would make an idle parent
/// look like it was hiding rows.
#[test]
fn a_running_child_hands_its_table_up_and_no_other_childs_is_read() {
    use crate::testing::{ChildTable, a_running_job};
    use letibot_tools::builtins::task::TaskRunner as _;
    use letibot_tools::exec::{Monitors, PortState, ScopeId, ScopeKind, Watch};

    let (runner, _hub, _dir) = a_parent_with_a_hub("r490-child-hosts");
    let live = Arc::new(TaskSlot::new("s-parent"));
    // One watch on the child's own table, so the test pins that the handle the parent is handed
    // carries the watchers as well as the jobs - the monitor listing reads them off this same one.
    let watches = {
        let m = Arc::new(Monitors::new());
        m.declare(
            "api-up",
            ScopeId {
                kind: ScopeKind::Session,
                name: "s-parent-sub-1".into(),
                path: "/sys/fs/cgroup/letibot-unused".into(),
            },
            Watch::Port {
                port: 8080,
                want: PortState::Listening,
            },
            None,
            "",
            std::time::Duration::from_secs(600),
            false,
        )
        .expect("a port watch is declarable");
        m
    };
    live.set_processes(Some(ChildTable::watching(
        vec![a_running_job("j8935"), a_running_job("j8936")],
        watches,
    )));
    let finished = Arc::new(TaskSlot::new("s-parent"));
    finished.set_processes(Some(ChildTable::holding(vec![a_running_job("j-gone")])));
    finished.mark_exited();
    let still_opening = Arc::new(TaskSlot::new("s-parent"));
    let anothers = Arc::new(TaskSlot::new("s-somebody-else"));
    anothers.set_processes(Some(ChildTable::holding(vec![a_running_job(
        "j-not-yours",
    )])));
    {
        let mut slots = runner.slots.lock().expect("task slots");
        slots.push(("s-parent-sub-1".into(), live));
        slots.push(("s-parent-sub-2".into(), finished));
        slots.push(("s-parent-sub-3".into(), still_opening));
        slots.push(("s-other-sub-1".into(), anothers));
    }

    let hosts = runner.child_hosts();
    assert_eq!(
        hosts
            .iter()
            .map(|h| (h.label.as_str(), h.host.jobs().len()))
            .collect::<Vec<_>>(),
        vec![("s-parent-sub-1", 2)],
        "one RUNNING child of this session, with the two jobs it holds"
    );
    let watches = hosts[0]
        .host
        .monitors()
        .expect("the handle the parent is handed carries the child's watchers too");
    assert_eq!(
        watches.list().len(),
        1,
        "so `monitor_entries` has the child's watch to read"
    );
}

/// A child's rows in the parent's job table take the state its RECORD ended with: a child that
/// finished before a restart is not running anything, whatever its job table still says, and a row
/// reading `running` under a `done` child is the defect a restart used to leave on the pane.
#[test]
fn a_finished_childs_jobs_read_its_recorded_end_not_running() {
    use crate::testing::{ChildTable, a_running_job};
    use letibot_tools::builtins::task::TaskRunner as _;

    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("r506-child-end-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-parent".into();
    // The record lives in a store: this is the row a restart reads a child's end from.
    base.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let runner = HarnessTaskRunner::for_enqueue(&parts, base, registry, Vec::new());
    let child = "s-parent-sub-1";
    let store = Store::open(&dir.join("sessions.db")).expect("the store");
    store
        .put_subagent_run(&letibot_tokencore::store::SubagentRun {
            child_id: child.into(),
            parent_id: "s-parent".into(),
            state: "done".into(),
            prompt: "count the rows".into(),
            spec_json: String::new(),
            instance: "d-the-earlier-one".into(),
            resumes: 0,
            outcome: Some("counted".into()),
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 2,
        })
        .expect("the child's record");
    let slot = Arc::new(TaskSlot::new("s-parent"));
    // Its table still says one job is running: the row a daemon that stopped before the settle
    // left behind.
    slot.set_processes(Some(ChildTable::holding(vec![a_running_job("j-run")])));
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((child.into(), slot));

    let hosts = runner.child_hosts();
    assert_eq!(
        hosts.first().and_then(|h| h.ended.as_deref()),
        Some("done"),
        "the child's record is what its table is read against"
    );
    let mut rows = Vec::new();
    crate::harness::jobs::append_child_jobs(&mut rows, &runner);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].state.as_str(), rows[0].running),
        ("done", false),
        "a finished child's job still reads running: {rows:?}"
    );
}

/// A `providers.toml` a SESSION names (`Config::providers_file`), carrying one door the operator
/// runs. Nothing here is in the box's own file: the door, its window and its `hosting = "self"`
/// are reachable only through the file the session handed the resolver, which is what makes a
/// reader that passes `None` answer about a door this box has never heard of.
fn a_self_hosted_door(tag: &str) -> (PathBuf, PathBuf) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("child-door-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[provider.fleet]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"fleet-180b\"\nwindow = 32768\nhosting = \"self\"\n",
    )
    .expect("the fixture's providers");
    (dir, file)
}

/// The child's config as the spawn builds it: its own model on `provider`, every other door fact
/// inherited from the parent through `..base.clone()`, and the session's providers file with them.
fn a_childs_config(parent: &Config, file: &std::path::Path, m: SubagentModel) -> Config {
    Config {
        session_id: "s-parent-sub-door".into(),
        parent_session_id: Some(parent.session_id.clone()),
        provider: m.provider,
        providers_file: Some(file.to_path_buf()),
        ..parent.clone()
    }
}

/// A door given to a spawn by NAME (`model: fleet`) keeps the entry's facts: the window it plans
/// against, and the `hosting = "self"` that decides three things at once - a fold's tail is the
/// self-hosted 40 per mille, `build_provider` turns the door's `with_self_hosted(true)` on (which
/// is what puts `X-Llama-Priority` on its requests), and no key is asked for.
///
/// THE DEFECT: `provider_model` resolved the name it was handed against the PROCESS-GLOBAL
/// providers file instead of the session's, so a door the session names was a door this build did
/// not know and the spawn refused - a child could not be given a model its parent was running on.
#[test]
fn a_child_given_a_self_hosted_door_by_name_keeps_its_hosting() {
    let (dir, file) = a_self_hosted_door("named");
    let mut parent = Config::for_this_box(&dir);
    at_always_ask(&mut parent);
    parent.session_id = "s-parent".into();
    parent.providers_file = Some(file.clone());

    let m = subagent_model_in(Some(&file), "fleet", Some(None))
        .expect("`model: fleet` names a door the session's own file carries");
    let pc = m.provider.clone().expect("a provider child");
    assert_eq!(pc.name, "fleet");
    assert_eq!(m.label, "fleet/fleet-180b");
    assert_eq!(
        m.window,
        Some(32_768),
        "the entry's own window, which is the one the child plans a fold against"
    );
    assert!(
        pc.self_hosted(Some(&file)),
        "the flag `build_provider` turns into `with_self_hosted` - X-Llama-Priority and the \
         cache key both hang off it"
    );

    let child = a_childs_config(&parent, &file, m);
    assert!(
        child.own_server(),
        "THE DEFECT: a child on a `hosting = \"self\"` door read as a door somebody else runs"
    );
    assert_eq!(
        child.tail_share_per_mille(),
        40,
        "a fold's verbatim tail on a door the operator runs is 40 per mille, not the local 150 - \
         the base is prefilled cold on their hardware"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child that names NO model runs on its parent's door, and the door it inherits is the parent's
/// NAME plus the session's providers file. THE DEFECT: the inheriting path resolved the parent's
/// door against the process-global file, so a session with its own `providers.toml` could not
/// spawn a child at all - and, on a box where the two files disagree about `hosting`, the child
/// would have read the other file's answer for the same name.
#[test]
fn a_child_inherits_the_self_hosted_door_its_parent_is_on() {
    let (dir, file) = a_self_hosted_door("inherit");
    let mut parent = Config::for_this_box(&dir);
    at_always_ask(&mut parent);
    parent.session_id = "s-parent".into();
    parent.providers_file = Some(file.clone());
    let door = crate::config::door_named("fleet", Some("fleet-180b"), Some(&file))
        .expect("the door the session's file carries");

    let m = inherited_spawn_model_in(Some(&file), &Some(door.clone()), Some(None))
        .expect("a child with no model named runs on its parent's");
    let pc = m.provider.clone().expect("a provider child");
    assert_eq!(pc.name, "fleet");
    assert_eq!(pc.model.as_deref(), Some("fleet-180b"));
    assert_eq!(
        m.window,
        Some(32_768),
        "the entry's window, read off the file the session names"
    );
    let child = a_childs_config(&parent, &file, m);
    assert!(
        child.own_server(),
        "THE DEFECT: the child inherited a door it read as one somebody else runs"
    );
    assert_eq!(child.tail_share_per_mille(), 40);
    assert!(
        pc.self_hosted(child.providers_file.as_deref()),
        "and `hosting = \"self\"` is the one predicate the tail share, the cache key and \
         X-Llama-Priority all hang off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `task_model` moves a live child, and the line the parent queues is the child's own `/models`:
/// both doors must resolve the name against the SESSION's providers file, or the parent refuses a
/// name the child would have taken. THE DEFECT: the parent's half passed `None` for that file,
/// while the comment above it said it used "the box's providers file - the file the child's
/// answer will read".
#[test]
fn a_task_model_switch_to_a_self_hosted_door_keeps_its_hosting() {
    use letibot_tools::builtins::task::{ModelWhen, TaskRunner as _};
    let (dir, file) = a_self_hosted_door("task-model");
    let mut base = Config::for_this_box(&dir);
    at_always_ask(&mut base);
    base.session_id = "s-door-parent".into();
    base.providers_file = Some(file.clone());
    let mut parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let slots: crate::harness::children::TaskSlots = Default::default();
    parts.tree_slots = Some(slots.clone());
    let registry = letibot_sessionlog::registry::Registry::new();
    let _parent_hub = registry
        .create_under("s-door-parent", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let child_id = "s-door-parent-sub-1";
    let child_hub = registry
        .create_under(
            child_id,
            "the child",
            Default::default(),
            Some("s-door-parent".into()),
        )
        .expect("the child's hub");
    child_hub.owned_by_its_own_thread();
    let runner = HarnessTaskRunner::for_enqueue(&parts, base.clone(), registry.clone(), vec![]);
    *runner
        .local_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Some(32_768));
    slots.lock().expect("task slots").push((
        child_id.into(),
        Arc::new(crate::harness::children::TaskSlot::new("s-door-parent")),
    ));
    let mut child_cfg = base.clone();
    child_cfg.session_id = child_id.into();
    child_cfg.parent_session_id = Some("s-door-parent".into());
    let mut child = Harness::open_with_registry(
        &parts,
        child_cfg,
        child_hub.clone(),
        None,
        None,
        registry.clone(),
    )
    .expect("the child opens");

    let said = runner
        .set_model(child_id, "fleet", ModelWhen::default())
        .expect("the child is live and the name is the session's own door");
    assert!(said.contains("fleet"), "{said}");
    // The child answers the queued line itself, which is the door its next turn answers on.
    let work = child_hub.take_own_work_until(None);
    let letibot_sessionlog::hub::OwnWork::Command(cmd) = work else {
        panic!("the child's queue held no command: {work:?}");
    };
    let letibot_sessionlog::CommandKind::Slash { line } = &cmd.kind else {
        unreachable!("a parent's model line is the child's own `/models`");
    };
    let reply = child.apply_a_models_line(line);
    assert!(reply.ok, "{:?}", reply.lines);
    let cfg = child.config();
    assert_eq!(
        cfg.tail_share_per_mille(),
        40,
        "THE DEFECT: the child moved onto a door it then read as one somebody else runs, so its \
         folds paid the local 150 per mille of tail"
    );
    assert!(
        cfg.provider
            .as_ref()
            .is_some_and(|p| p.self_hosted(cfg.providers_file.as_deref())),
        "and the door's `hosting = \"self\"` is the flag X-Llama-Priority hangs off"
    );
}

/// A child's door lives nowhere but its row, and the row said only `model_id`.
///
/// mac1 #4508's shape, exactly: the daemon is started `--model qwen-3.8-flash-next` with NO `--url`
/// (so `provider: None`, the daemon's own server), `providers.toml`'s `[default]` never applies
/// because the flag level won, and the session's `subagent_model` names a `hosting = "self"` door.
/// Every darwin child's row reads `model_id darwin-lab2x1/darwin-180b` with `provider_choice NULL`.
/// Then a session the daemon's worker reopens for that child (`Sessions::open`) had nothing to
/// restore, kept the daemon's `provider: None`, and its folds paid the in-process 150 per mille -
/// while the child's turns were meant for the door.
///
/// Both halves are asserted: the child's open writes the door down, and a row that has only
/// `model_id` comes back on it.
#[test]
fn a_child_on_a_self_hosted_subagent_choice_keeps_its_door_across_a_reopen() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("child-door-model-id-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let db = dir.join("sessions.db");
    let (_, file) = a_self_hosted_door("model-id");
    let parent = Config::for_this_box(&dir);
    let parts = Parts::load(&parent).expect("the byte vocabulary needs no file");

    // ── the spawn half: the session's `subagent_model` is a self-hosted door, and the child's own
    // config is on it (the daemon's `provider: None` is what the parent's config carries).
    let mut parent_cfg = parent.clone();
    at_always_ask(&mut parent_cfg);
    parent_cfg.session_id = "s-door-parent".into();
    parent_cfg.providers_file = Some(file.clone());
    parent_cfg.model = "qwen-3.8-flash-next".into();
    assert!(parent_cfg.provider.is_none(), "`--model X`, no `--url`");
    let named = crate::harness::children::spawn_model_named(None, Some("fleet/fleet-180b"), None)
        .expect("the session's choice for its subagents");
    let m = subagent_model_in(Some(&file), named, Some(None)).expect("a door the file carries");
    let child_cfg = a_childs_config(&parent_cfg, &file, m);
    assert_eq!(
        child_cfg.tail_share_per_mille(),
        40,
        "a child spawned on the session's self-hosted choice plans its folds at 40 per mille"
    );

    // ── the reopen half: the row says which door the child was on and nothing more.
    let child_id = "s-door-parent-sub-1";
    let mut first = child_cfg.clone();
    first.session_id = child_id.into();
    first.parent_session_id = Some("s-door-parent".into());
    first.store = Some(db.clone());
    let door = first.provider.clone().expect("the door");
    let child = Harness::open(&parts, first.clone(), Hub::new(child_id)).expect("the child opens");
    // The child's open writes it down, beside `model_id` and not instead of it.
    child.keep_the_door_it_runs_on();
    let store = letibot_tokencore::store::Store::open(&db).expect("the store");
    assert_eq!(
        store.provider_choice(child_id).unwrap().as_deref(),
        Some("fleet/fleet-180b"),
        "THE DEFECT: a child's own door was never written, so only `model_id` named it"
    );
    drop(child);
    // A row as mac1 #4508 found it: `model_id` names the door, `provider_choice` is NULL.
    store
        .set_provider_choice(child_id, None)
        .expect("the row goes back to NULL");
    assert_eq!(
        store.session(child_id).unwrap().unwrap().model_id,
        "fleet/fleet-180b"
    );
    // The daemon's worker reopens it: the Config is the DAEMON's (`provider: None`, its own model).
    let mut reopened = parent_cfg;
    reopened.session_id = child_id.into();
    reopened.parent_session_id = Some("s-door-parent".into());
    reopened.store = Some(db.clone());
    assert!(reopened.provider.is_none());
    assert_eq!(
        reopened.tail_share_per_mille(),
        150,
        "the daemon's own server is what a session with nothing recorded would keep"
    );
    let mut h = Harness::open(&parts, reopened, Hub::new(child_id)).expect("the session reopens");
    let said = h.restore_provider_choice();
    assert!(said.is_some(), "the row's `model_id` is read at the open");
    assert_eq!(
        h.config().provider.as_ref().map(|p| p.name.as_str()),
        Some(door.name.as_str()),
        "THE DEFECT: the session kept the daemon's own model while its row named a door"
    );
    assert_eq!(
        h.config().tail_share_per_mille(),
        40,
        "and its folds were paying the in-process 150 for a door the operator runs"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R519. A `task` that names a child still RUNNING is the same child, not a label to reuse: before
/// this it silently became `<slug>-2`, a second agent on one job, and no answer said so.
#[test]
fn a_name_a_running_child_answers_to_is_refused_before_anything_spawns() {
    use letibot_tools::builtins::task::{TaskRunner as _, TaskSpec};
    let (runner, hub, dir) = a_parent_with_a_hub("slug-in-use");
    // The state the report's call found: this session's child, RUNNING under a name.
    let held = Arc::new(TaskSlot::new("s-parent").with_slug("night-lubuntu1"));
    runner
        .slots
        .lock()
        .expect("task slots")
        .push(("s-parent-sub-night".into(), held));
    let before = runner.slots.lock().expect("task slots").len();

    let spec = TaskSpec {
        slug: Some("night-lubuntu1".into()),
        ..a_host_spec()
    };
    let e = runner
        .start("carry on with the nightly", &spec)
        .expect_err("a name a running child answers to is not a second child");
    assert_eq!(
        e,
        "`night-lubuntu1` is running; `task_message` reaches it; another slug starts a new child"
    );
    assert_eq!(
        runner.slots.lock().expect("task slots").len(),
        before,
        "a child was added for a spawn that was refused"
    );
    assert!(
        the_childs_rows(&hub, "s-parent-sub-night").is_empty(),
        "nothing was said about the child that is running"
    );
    // The refusal is about a RUNNING child and not about a name ever used: a child that has
    // ANSWERED leaves its name free, which is what keeps a nightly re-spawn possible.
    let done = Arc::new(TaskSlot::new("s-parent").with_slug("yesterday"));
    done.settle(letibot_tools::builtins::task::TaskStatus::Done {
        answer: "its answer".into(),
        child: None,
    });
    runner
        .slots
        .lock()
        .expect("task slots")
        .push(("s-parent-sub-old".into(), done));
    assert_eq!(
        runner.running_named("night-lubuntu1").as_deref(),
        Some("s-parent-sub-night")
    );
    assert_eq!(runner.running_named("yesterday"), None);
    assert_eq!(runner.running_named("nobody"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A parked child's turn ends with the park's word on its parent's row, and a STOP that ends the
/// park has to say that ending itself: a park runs no turn and settles nothing, so no
/// `a_child_turn_ended` ever reaches this child. Left to the park's own word, the row a head counts
/// by keeps `running` (or the `stopping` a `job_kill` published over it) for the rest of the
/// daemon's life - and the parent's top edge counts a child that has not existed for hours.
#[test]
fn a_parked_childs_stop_says_the_ending_its_park_never_would() {
    let (runner, hub, dir) = a_parent_with_a_hub("parked-child-stopped");
    let handle = "s-parent-sub-parked";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("parked"));
    // The park's own row, as the spawn's later turn left it: `running`, and the clause saying why.
    slot.settle(letibot_tools::builtins::task::TaskStatus::Done {
        answer: "before the park".into(),
        child: None,
    });
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    runner.trees.register(
        "s-parent",
        crate::harness::trees::Tree {
            watch: crate::jobwatch::JobWatchers::watching_tasks(&hub, None),
            slots: runner.slots.clone(),
            point: runner.point.clone(),
        },
    );
    crate::harness::say_a_childs_turn(
        &runner.registry,
        "s-parent",
        handle,
        crate::harness::children::LIMIT_PARK_STATE,
        "parked on a provider limit, resumes on its own: the reset is at 21:02",
        None,
    );
    let parked = the_childs_rows(&hub, handle);
    assert_eq!(
        parked.last().map(|(s, _)| s.as_str()),
        Some(crate::harness::children::LIMIT_PARK_STATE),
        "the premise: a park leaves the row as work still running: {parked:?}"
    );

    // The stop: the worker's interrupt arm has the park's sentence and nothing else.
    let said = "the turn was interrupted while it was parked on the model's usage limit (reset \
                21:02). The turn ends here and nothing more was sent; what it did is kept.";
    crate::harness::a_parked_childs_turn_ended(
        &runner.registry,
        &runner.trees,
        "s-parent",
        handle,
        said,
    );
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows.last(),
        Some(&("failed".to_string(), said.to_string())),
        "the row a head counts by says the stop, in the stop's own words: {rows:?}"
    );
    assert!(
        slot.has_settled() || !slot.stopping(),
        "a row settled by a stop still reads as a child that is stopping: {:?}",
        slot.status()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R519. A child stopped while it was opening says `stopping` to every reader, and it is not a
/// running subagent any more. The opening is aborted rather than waited out: the slot's flag is the
/// question every placement step asks, which is the whole of what this side has to get right.
#[test]
fn a_child_stopped_while_opening_says_stopping_and_never_runs_a_turn() {
    use letibot_tools::builtins::task::{Stop, TaskRunner as _, TaskSpec, TaskStatus};
    let (runner, hub, dir) = a_parent_with_a_hub("stopping");
    let handle = "s-parent-sub-opening".to_string();
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("night-lubuntu1"));
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.clone(), slot.clone()));
    runner.registry.announce_spawn(&handle);
    // The wiring the placement asks through: the child's config carries a `Stop` that reads THIS
    // slot's flag, and nothing else decides it.
    let stop = Stop::asked({
        let slot = slot.clone();
        move || slot.was_killed()
    });
    assert!(!stop.hit(), "nothing has been stopped yet");

    let said = runner
        .kill(&handle)
        .expect("a child still opening can be stopped");
    assert!(said.contains("stopped now"), "{said}");
    assert!(
        !said.contains("ends as soon as its session opens"),
        "the old sentence, which read as \"wait for it\": {said}"
    );
    assert!(said.contains("Nothing is copied back"), "{said}");
    assert!(stop.hit(), "the placement's question is the slot's flag");

    // The pane's row, from the parent's hub: one word, and it is `stopping`.
    let states: Vec<String> = the_childs_rows(&hub, &handle)
        .into_iter()
        .map(|(state, _)| state)
        .collect();
    assert_eq!(states, ["stopping"], "the row a head draws");

    // And the two readings `task_result` is built from.
    assert!(runner.stopping(&handle), "`task_result` says stopping");
    assert!(matches!(
        runner.look(&handle, std::time::Duration::ZERO),
        TaskStatus::Running { .. }
    ));

    // The opening is abandoned where it stands: no turn is run for it.
    let ran = runner.run_to_completion(
        &handle,
        "carry on with the nightly",
        &TaskSpec {
            slug: Some("night-lubuntu1".into()),
            ..a_host_spec()
        },
        &slot,
        &mut |_| {},
        None,
    );
    assert_eq!(
        ran,
        Err(crate::harness::children::STOPPED_BEFORE_ITS_TURN.to_string())
    );
    assert!(
        runner.registry.get(&handle).is_none(),
        "a session opened for a child that had been stopped"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A later turn that ends by PARKING on a provider limit settles nothing. The worker's door says the
/// turn's ending and then settles the slot from it, so a re-park reached the parent as a failure over
/// the answer it already held - while the harness's own clock is still going to run that turn again
/// at the reset. The park is the harness's `HarnessError::LimitParked`, the same ending the spawn's
/// first turn reads as "parked on a provider limit, resumes on its own".
#[test]
fn a_later_turn_that_parks_on_a_provider_limit_settles_nothing() {
    use crate::harness::children::a_child_turn_ended;
    use letibot_tools::builtins::task::TaskStatus;

    let (runner, hub, dir) = a_parent_with_a_hub("limit-park-not-a-failure");
    let handle = "s-parent-sub-limit-park";
    let slot = Arc::new(TaskSlot::new("s-parent").with_slug("limit-park"));
    // The child answered once, so the door believes this turn is news.
    slot.settle(TaskStatus::Done {
        answer: "the work is committed".into(),
        child: None,
    });
    runner
        .slots
        .lock()
        .expect("task slots")
        .push((handle.to_string(), slot.clone()));
    runner.trees.register(
        "s-parent",
        crate::harness::trees::Tree {
            watch: crate::jobwatch::JobWatchers::watching_tasks(&hub, None),
            slots: runner.slots.clone(),
            point: runner.point.clone(),
        },
    );
    let said = "http 429: usage limit reached, resets at 2026-11-07 21:02:27".to_string();
    a_child_turn_ended(
        &runner.registry,
        &runner.trees,
        "s-parent",
        handle,
        true,
        true,
        &[],
        &Some(Err(HarnessError::LimitParked { said: said.clone() })),
    );
    assert_eq!(
        slot.settled_status(),
        Some(TaskStatus::Done {
            answer: "the work is committed".into(),
            child: None,
        }),
        "a park is not a failure, and it is not news: the slot keeps the child's answer"
    );
    let rows = the_childs_rows(&hub, handle);
    assert_eq!(
        rows.last(),
        Some(&(
            "running".to_string(),
            format!("parked on a provider limit, resumes on its own: {said}")
        )),
        "the parent's row says the park, in the spawn's own words: {rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stop nobody owned is written as itself and read back as itself: `unsaid` is a cause this build
/// WRITES, so it must not come back as a person's on the way out of the row. The row is what a
/// restart and the resume door read, and the sentence says nobody rather than naming a hand that
/// was not there.
#[test]
fn an_unsaid_stop_survives_the_row_and_refuses_a_resume() {
    use letibot_tools::builtins::task::TaskRunner as _;
    let (runner, handle, slot, store, dir) = a_parent_with_a_queued_child("stop-cause-unsaid");
    let stopped = runner.stop_all(crate::stop_cause::into_stop_by(
        letibot_sessionlog::stop::StopCause::Unsaid,
    ));
    assert!(
        stopped[0].1.is_ok(),
        "the stop went through: {:?}",
        stopped[0].1
    );
    assert!(
        slot.wait_until_exited(std::time::Duration::from_secs(20)),
        "the child's thread ended"
    );
    assert_eq!(
        the_rows_cause(&store, &handle),
        ("killed".to_string(), Some("unsaid".to_string())),
        "an unsaid stop is written as itself, not as a person's"
    );
    let why = runner
        .resume(&handle)
        .expect_err("an unsaid stop is final too");
    assert!(why.contains("did not say who"), "{why}");
    assert!(!why.contains("a person"), "no person stood there: {why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A box that cannot make a command a cgroup of its own seats no `bash` and refuses a confined
/// seat, so a test that runs a command or opens one needs the tree. Held with the environment
/// still: the boundary binds paths under `$HOME`, which another test may move and delete meanwhile.
fn a_scope_tree() -> Option<letibot_testenv::EnvGuard> {
    let env = letibot_testenv::EnvGuard::lock();
    letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().map(|t| t.prune()).is_ok(),
    )
    .map(|()| env)
}
