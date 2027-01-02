//! The harness's tests, one file per theme, and the fixtures they share. Each theme file reaches the
//! fixtures, the harness and the imports below through `use super::*`.

use letibot_tools::builtins::intent::{Question, QuestionAnswer};

fn a_question() -> Question {
    Question {
        text: "which database should the migration target?".into(),
        options: vec!["postgres".into(), "sqlite".into()],
        because: "the two need different migration files".into(),
        ..Default::default()
    }
}

fn asked(answer: QuestionAnswer) -> crate::answers::Asked {
    crate::answers::Asked {
        question: a_question(),
        answer,
        by: "dead".into(),
    }
}

use super::*;

use letibot_tools::authorise::TrailProvenance;

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        // Named, not defaulted: this fixture is the person typing, and an unlabelled row reads as
        // the session's own.
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// The point a fixture opens at when the test is not about the point. A project nobody configured
/// is `automode`, which needs an authorisation oracle; these tests are about something else.
fn at_always_ask(cfg: &mut Config) {
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
}

/// The fixture's own `providers.toml`: an empty file in its scratch directory, named on the
/// config. A session with no file named resolves the OPERATOR's through `$HOME`, and a test that
/// owns a box of its own writes `HOME` for the whole process - which moves that path under a
/// session opened elsewhere, and its door follow then reads a file this fixture never wrote
///.
fn fixture_providers(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).expect("the fixture's directory");
    let file = dir.join("providers.toml");
    if !file.exists() {
        std::fs::write(&file, "").expect("the fixture's own providers.toml");
    }
    file
}

/// A test's own box: its own HOME, XDG dirs, providers file and notes root, with the environment
/// held under the one lock so a parallel test cannot move them. Every path the daemon resolves
/// through `$HOME`, the XDG dirs or a live daemon's doors (providers, leticode, modes, roles, the
/// store, the runtime scratch) is read from here, so the operator's box is out of reach.
struct OwnBox {
    /// `None` only inside `drop`: the env goes back before the tree it named is removed.
    _env: Option<HeldEnv>,
    root: std::path::PathBuf,
    providers: std::path::PathBuf,
    notes: std::path::PathBuf,
}

/// Which side of the binary's one env lock a box holds. A box that SETS `HOME`/the XDG dirs is a
/// writer and excludes every other test; a box whose config names its own paths only needs the
/// environment held still, so it takes the shared side and overlaps the other readers. The lib
/// suite's wall time is the serial sum of the writers, so a test that needs no env of its own
/// belongs here.
enum HeldEnv {
    Write(letibot_testenv::EnvGuard),
    /// Held, not read: the guard IS the shared side of the lock, dropped when the box drops.
    #[allow(dead_code)]
    Read(letibot_testenv::EnvRead),
}

impl OwnBox {
    fn new(tag: &str, providers_body: &str) -> OwnBox {
        let env = letibot_testenv::EnvGuard::lock();
        let (root, providers, notes) = box_dirs(tag, providers_body);
        let mut env = env;
        // No door of a live daemon reaches into this test, and every path the config resolves is
        // the fixture's own.
        for door in letibot_testenv::doors() {
            env.remove(&door);
        }
        let home = root.join("home");
        let config = root.join("config");
        env.set("HOME", &home);
        env.set("XDG_CONFIG_HOME", &config);
        env.set("XDG_DATA_HOME", root.join("data"));
        env.set("XDG_STATE_HOME", root.join("state"));
        env.set("XDG_CACHE_HOME", root.join("cache"));
        env.set("XDG_RUNTIME_DIR", root.join("runtime"));
        OwnBox {
            _env: Some(HeldEnv::Write(env)),
            root,
            providers,
            notes,
        }
    }

    /// A box whose config names its own paths and which reads nothing of the operator's: the
    /// binary's shared scratch (`isolate`) is the XDG base, and only the shared side of the env
    /// lock is held, so it overlaps every other reader instead of serialising the suite.
    fn reading(tag: &str, providers_body: &str) -> OwnBox {
        letibot_testenv::isolate();
        let env = letibot_testenv::EnvGuard::read();
        let (root, providers, notes) = box_dirs(tag, providers_body);
        OwnBox {
            _env: Some(HeldEnv::Read(env)),
            root,
            providers,
            notes,
        }
    }

    /// The fixture's env, to set one more variable under its lock.
    fn env(&mut self) -> &mut letibot_testenv::EnvGuard {
        match self._env.as_mut().expect("the env is held until drop") {
            HeldEnv::Write(env) => env,
            HeldEnv::Read(_) => panic!("a reading box writes no environment variable"),
        }
    }

    /// The workspace the session opens in, inside the fixture's own tree.
    fn workspace(&self) -> &std::path::Path {
        &self.root
    }

    fn providers(&self) -> &std::path::Path {
        &self.providers
    }

    fn notes(&self) -> &std::path::Path {
        &self.notes
    }
}

/// The box's own tree, its providers file and its notes root, made under the process's scratch.
fn box_dirs(
    tag: &str,
    providers_body: &str,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-own-box-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let config = root.join("config");
    let notes = root.join("notes");
    for dir in [
        home,
        config.join("letibot"),
        root.join("data"),
        root.join("state"),
        root.join("cache"),
        root.join("runtime"),
        notes.clone(),
    ] {
        std::fs::create_dir_all(&dir).expect("the fixture's own directory");
    }
    let providers = config.join("letibot").join("providers.toml");
    std::fs::write(&providers, providers_body).expect("the fixture's providers");
    (root, providers, notes)
}

impl Drop for OwnBox {
    fn drop(&mut self) {
        // A test that reads `HOME` without the lock must never be handed a removed tree.
        drop(self._env.take());
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// An ending the store has recorded and never marked delivered: the row a daemon that stopped
/// leaves, the row a watcher's own settle writes, and the row a fork's re-arm reads.
fn ended_in_the_store(h: &Harness, db: &std::path::Path, sid: &str, handle: &str, slug: &str) {
    let store = Store::open(db).expect("a store of its own");
    store
        .put_job(
            sid,
            &JobRecord {
                handle: handle.into(),
                command: format!("make {slug}"),
                how: String::new(),
                state: "exited 0".into(),
                produced: 3,
                elapsed_ms: 2_000,
                redirect: None,
            },
        )
        .expect("the job row");
    store
        .put_job_context(
            sid,
            &letibot_tokencore::store::JobContext {
                handle: handle.into(),
                slug: Some(slug.into()),
                cwd: db.parent().unwrap_or(db).display().to_string(),
                // This daemon, so the settlement is one this session owes and not a relic.
                instance: h.session_registry.instance().to_string(),
                started_ms: 1,
            },
        )
        .expect("the context row");
}

/// The settlement for [`ended_in_the_store`]'s row, in a watcher's own words.
fn done_job(sid: &str, handle: &str, slug: &str) -> JobCompletion {
    JobCompletion {
        memory: None,
        kind: BackgroundKind::Job,
        owner: sid.into(),
        job: handle.into(),
        command: format!("make {slug}"),
        slug: Some(slug.into()),
        state: "exited 0".into(),
        produced: 3,
        elapsed_ms: 2_000,
        detail: String::new(),
        answer: String::new(),
        arrived: std::time::SystemTime::now(),
        later: false,
    }
}

mod auto_reseat;
mod billing_door;
mod card_fixtures;
mod cheap_wake;
mod child_mode;
mod child_model_switch;
mod child_shadow;
mod childcap;
mod children;
mod children_announced;
mod citations;
mod claude_asks;
mod claude_children;
mod claude_continue;
mod claude_gaps;
mod claude_switch_history;
mod claude_tasks;
mod claude_view;
mod clear;
mod cloud_sampling;
mod codex_import;
mod codex_turn;
mod compaction_cancel;
mod context;
mod delivery;
mod fallback;
mod firings;
// A fold that cuts a turn is followed by the round that goes on with it.
mod fold_continues;
// The two classes of pre-wall fold that failed on lab2x1 (2026-12): an oversized ledger after a
// switch, and a summary turn that ended without a record.
mod fold_failures;
mod fold_hold;
// The late tier rides in the first user turn, which nothing rewrites once it is sent.
mod first_turn_frozen;
// A fold request keeps the late tier where the cached turn had it.
mod fold_keeps_late_tier;
// One byte-stable prompt head per letibot version.
mod fold_window;
mod follow_providers;
mod fork_carry;
// A giant tool result (16 MB measured) neither walls the session nor makes a fold refuse.
mod giant_tool_result;
mod head_stable;
mod import_rows;
mod intent;
mod item_pairing;
mod jobs;
mod keep_warm;
mod kept_jobs;
mod late_notice;
mod limit_child;
mod lost_job_waits;
mod marks;
mod misc;
mod model_switch_cancel;
mod model_switch_seat;
mod models_between_turns;
mod monitor_once;
mod note_accept;
mod note_rides;
mod notice_door;
mod offer_row;
mod operator_ask;
mod own_tmux;
mod package_shadow;
mod parallel_reads;
mod parentage;
mod pending_switch;
mod point_on_open;
mod prefill_steer;
mod prefix_on_open;
mod prefix_pin;
mod price_notice;
mod prompt_lanes;
mod prompt_rides_reingest;
mod prune;
mod questions;
mod recall;
// `/login chat` and `/logout chat` against a stub head API: the operator's link and revoke.
mod login_chat;
// `/remote-control` while a turn runs: the busy-slash gate answers it instead of dropping it.
mod remote_control;
mod restart_jobs;
mod restart_notice;
mod restart_reseat;
mod reviewer_guard;
mod reviewer_mode;
mod roles;
mod seam_store;
mod seat_inherits;
// A door that states `max_concurrent` is not entered while its server says every seat works.
mod seat_limit;
mod seat_waits;
// A daemon leaving for its scope's age: its turns end at their own round boundary, under no bound.
mod scope_age_break;
mod server_restart;
// A server-rendered chat template keeps the late tier after the tools.
mod server_template_preamble;
mod shadow_during;
// Rolling compaction L1: chunk records in pauses, a wall composed from them.
mod rolling;
mod shadow_turn_end;
// The shown-lines gate across a fold and a reopen.
mod shown_lines;
// A door whose window cannot hold the conversation: the move folds first.
mod smaller_window;
mod spawn_model_words;
mod stable_prefix_order;
mod status_model;
mod steer_door;
mod switch_to_a_smaller_window;
// A closed session lets go of its store: the descriptors, and the gate the hub's door held.
mod store_release;
mod store_writes;
// `/subagents` at the session's door: the row, the refusal, the cap that comes back on a restart.
mod subagent_cap;
// The file's `subagent_model` answers at the spawn, not at the daemon's start.
mod subagent_model_live;
mod switch_cost;
// `providers.toml` model names are operator data; the clause-6 lint must not refuse them.
mod task_config_models;
mod title;
mod unbounded;
mod usage_notice;
mod waiting;
mod warm_after_switch;
mod watch_waits;
mod window_full;
// The worker's half of the door census: a parked child's later turn is run here, not on a thread.
mod worker_door;
mod workspace;
