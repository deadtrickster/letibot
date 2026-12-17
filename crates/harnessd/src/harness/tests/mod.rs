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
/// is `automode` since 2026-11-18, and opening a session there needs an authorisation oracle:
/// each test below is about something else, so it stands where it always did.
fn at_always_ask(cfg: &mut Config) {
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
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
mod clear;
mod cloud_sampling;
mod context;
mod delivery;
mod fallback;
mod firings;
mod fold_hold;
// R585: a fold request keeps the late tier where the cached turn had it.
mod fold_keeps_late_tier;
mod fold_window;
mod follow_providers;
mod fork_carry;
mod import_rows;
mod intent;
mod item_pairing;
mod jobs;
mod kept_jobs;
mod late_notice;
mod limit_child;
mod lost_job_waits;
mod marks;
mod misc;
mod model_switch_cancel;
mod models_between_turns;
mod monitor_once;
mod note_accept;
mod notice_door;
mod offer_row;
mod operator_ask;
mod own_tmux;
mod package_shadow;
mod parallel_reads;
mod parentage;
mod pending_switch;
mod point_on_open;
mod prefix_on_open;
mod prefix_pin;
mod price_notice;
mod prompt_lanes;
mod prompt_rides_reingest;
mod prune;
mod questions;
mod recall;
mod restart_jobs;
mod restart_notice;
mod restart_reseat;
mod reviewer_guard;
mod reviewer_mode;
mod roles;
mod seam_store;
mod seat_inherits;
mod seat_waits;
mod shadow_during;
mod shadow_turn_end;
// The shown-lines gate across a fold and a reopen (R529).
mod shown_lines;
mod spawn_model_words;
mod stable_prefix_order;
mod status_model;
mod steer_door;
mod store_writes;
// `/subagents` at the session's door: the row, the refusal, the cap that comes back on a restart.
mod subagent_cap;
// The file's `subagent_model` answers at the spawn, not at the daemon's start (R559).
mod subagent_model_live;
mod switch_cost;
// `providers.toml` model names are operator data; the clause-6 lint must not refuse them.
mod task_config_models;
mod unbounded;
mod usage_notice;
mod waiting;
mod warm_after_switch;
mod watch_waits;
// The worker's half of the door census: a parked child's later turn is run here, not on a thread.
mod worker_door;
mod workspace;
