//! `harnessd`: the daemon that assembles the parts into a working harness.
//!
//! ```text
//!         ┌──────────────────────── harnessd ────────────────────────┐
//!         │                                                          │
//!  head ──┼─ sessionlog::serve ── Registry ─ next_command ─ worker ───┼── llama.cpp
//!         │                     Hub per session               │      │   /completion
//!         │                     LogSink            Harness per session│
//!         │                   ToolLogSink        engine · tools       │
//!         │                                       ledger · store      │
//!         └──────────────────────────────────────────────────────────┘
//! ```
//!
//! A `Hub` per session and a `Harness` per `Hub` ([`sessions`]), served over a Unix
//! socket with `letibot-sessionlog`'s protocol; the transcript, the token ledger and
//! the token blobs persist to SQLite, where append-only is a trigger rather than a
//! convention. What is off is printed at startup by `Config::disclosures`: a
//! capability that is off and silent cannot be told from one that is on and broken.

/// stderr is the daemon's log. A full disk or a closed reader must not panic the thread that
/// printed: a dead signal thread leaves a daemon no SIGTERM stops.
///
/// This is the WARN class: a line printed with it is a warning or a once-per-life fact, and it
/// prints at every log level. The lines that repeat - the idle pass's activity, memwatch's
/// periodic readings - go through [`log_info!`] and [`log_debug!`] instead, so the default
/// level prints less than it always did. See [`loglevel`] for what each level shows.
macro_rules! eprintln {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

/// A line at the `info` level: what the daemon DID while nothing was asked - the idle pass's
/// sweeps, digests and polls. Prints at `info` and `debug`, and not at the default `warn`.
macro_rules! log_info {
    ($($t:tt)*) => {{
        if crate::loglevel::at_least(crate::loglevel::Level::Info) {
            eprintln!($($t)*);
        }
    }};
}

/// A line at the `debug` level: the periodic readings - memwatch's per-minute line and its
/// growth, the large-allocation backtraces. Prints at `debug` alone. The gate is one atomic
/// load, so a call site may check it before the expensive part of the line (a backtrace, a
/// census walk) rather than formatting it and throwing it away.
macro_rules! log_debug {
    ($($t:tt)*) => {{
        if crate::loglevel::at_least(crate::loglevel::Level::Debug) {
            eprintln!($($t)*);
        }
    }};
}

pub mod account;
pub mod activity;
pub mod answers;
pub mod attachments;
pub mod backfill;
pub mod bangrun;
pub mod calibrate;
pub mod catalogue_refresh;
pub mod changelog_scope;
pub mod child_todos;
pub mod citations;
pub mod claude_engine;
pub mod cli;
pub mod close_settle;
pub mod commands;
pub mod compaction_relevance;
pub mod config;
/// The daemon's half of the `config` tool: the operator's config dir, the readers that judge a
/// proposal, and one atomic write.
pub mod config_desk;
pub mod context_claim;
pub mod corpus;
pub mod daemon;
pub mod decision_source;
pub mod delivery;
pub mod dialect;
pub mod done_offer;
pub mod editor_context;
/// The box's one embedder: `[embeddings]`, the model loaded once, and a tier per caller.
pub mod embeddings;
pub mod etalon;
pub mod etalon_map;
pub mod etalon_oracle;
pub mod exe_stamp;
pub mod facts;
mod file_stamp;
pub mod foldbench;
pub mod footprint;
pub mod github;
pub mod grants;
pub mod guard_via;
pub mod harness;
pub mod httphead;
pub mod instruments;
pub mod jobwatch;
pub mod late_scope;
pub mod leases;
// The session listing as a person reads it: tree branches, rano's roles, and the marks only a
// running daemon can answer (`cli.rs`'s `Query::List`).
pub mod listing;
/// The daemon's log level: the one filter `/log-level`, `letibot log-level` and the `Slash`
/// frame all move, per daemon, live. See the module for what each level shows.
pub mod loglevel;
// The seat's config layer, re-exported rather than re-implemented: which file a leticode
// reads is a leticode decision, and it lives in `crates/leticode-config` outside the
// daemon. This binding keeps every `crate::leticode_config::…` path below compiling.
pub use leticode_config;
pub mod kept_jobs;
pub mod m1;
pub mod mcp;
pub mod memory_high;
pub mod memwatch;
pub mod mergequeue;
pub mod model_refusals;
pub mod modes;
pub mod nag_pause;
pub mod note_accept;
pub mod notes_offer;
pub mod notes_scope;
pub mod offer_evidence;
pub mod offer_rows;
pub mod operator_ask;
pub mod oracle;
// rano's PDF renderers, registered with `letibot-transcript`: a document is bytes on a row, so
// nothing above this crate can hand a renderer a path of its own.
pub mod pdf;
pub mod perimeter;
// The placement training log — numbers only, keyed on a salted hash of the session id, one
// line per model request and one per turn outcome. Off unless the salt file exists.
pub mod placement;
pub mod placement_service;
pub mod plugins;
pub mod policy_skills;
pub mod pr_watch;
// The fleet's clock: schedules from `projects.toml`, fired by the hub's coordinator.
pub mod scheduler;
// The seam that answers whether a server still holds this conversation's prompt. Only the
// restart's re-seat asks it; the answer decides whether a cold prefill is spent or kept.
pub mod prefix_cache;
pub mod profiles;
pub mod progress;
pub mod prompt;
pub mod queue_asks;
pub mod reap_pass;
pub mod recall_index;
pub mod recall_offer;
pub mod reexec;
pub mod restart;
pub mod room;
pub mod seat_asks;
pub mod seat_boards;
pub mod seat_default;
pub mod selfverbs;
pub mod sessions;
pub mod shadow;
pub mod shell_suggest;
pub mod skills_offer;
pub mod slash;
pub mod standing_notes;
/// The daemon's own record of its start and of an early end.
pub mod start_record;
// WHO stopped a session: the hub's spelling of a cause and the runner's, converted in one place.
// See the module: the actor is stated by the door and travels as a value.
pub mod stop_cause;
pub mod store_floor;
pub mod subagent_record;
pub mod sudo;
pub mod suggest;
pub mod supervise;
pub mod tasks;
pub mod term;
#[cfg(test)]
pub(crate) mod testing;
pub mod transcript_source;
pub mod turn_tail;
pub mod vm_reap;
pub mod waiting;
pub mod waits_offer;
pub mod wall;
// One process per session's transcript: the claim in `letibot_tokencore::store::writers`
// that refuses a second daemon's open, and the sentence it is refused with.
pub mod writer;

pub use answers::{Answers, HeadAdjudicator};
pub use config::{Config, SpillPolicy, SpillStorage};
pub use daemon::Daemon;
pub use dialect::{Dialect, Wiring};
pub use harness::{Harness, HarnessError, HubSteering, Parts, Reply, Voice};
pub use modes::ModeStore;
pub use sessions::{Outcome, OutcomeSaid, Sessions};
pub use tasks::{TaskEntry, TaskJournal};
pub use term::Terminals;

/// The vocabulary GGUF this build can LOAD, for a test: `None` with the skip announced.
pub fn vocab_gguf() -> Option<std::path::PathBuf> {
    #[cfg(feature = "local")]
    {
        letibot_llama::apparatus::present_gguf()
    }
    #[cfg(not(feature = "local"))]
    {
        letibot_tokencore::apparatus::absent(NO_LLAMA);
        None
    }
}

/// [`vocab_gguf`] for a named file: it must LOAD here, not merely exist. For a test that pins its
/// own GGUF rather than the box's default one.
pub fn vocab_file(path: &std::path::Path) -> Option<()> {
    #[cfg(feature = "local")]
    {
        letibot_llama::apparatus::present_file(path)
    }
    #[cfg(not(feature = "local"))]
    {
        let _ = path;
        letibot_tokencore::apparatus::absent(NO_LLAMA);
        None
    }
}

/// What a build without `local` says about the vocabulary it cannot load.
#[cfg(not(feature = "local"))]
const NO_LLAMA: &str = "llama.cpp: this harnessd was built without the `local` feature, so a \
                       vocabulary GGUF cannot be loaded";
