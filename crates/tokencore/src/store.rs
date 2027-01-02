//! The SQLite store for the transcript and its ledger rows. Tokens are stored as ids, per item,
//! so a restart replays spans and an append is one insert. Triggers enforce append-only. The
//! prefix is addressed on the dialect too. WAL with `synchronous = FULL`: this is the only copy.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// A session's context row as [`Store::set_context`] takes it: `(session id, tokens, cached, ledger)`.
pub type ContextRow<'a> = (&'a str, Option<u64>, Option<u64>, Option<u64>);

/// What a batch of rows lands beside its text: the session's context row when the batch is the
/// turn's, the pending intents it delivers (`intents::Marks`), and the clock each row was announced
/// at. Everything here is optional and defaults to nothing, which is the plain append.
#[derive(Default)]
pub struct Landing<'a> {
    /// The session's context row, when this batch closes the turn: see [`ContextRow`].
    pub context: Option<ContextRow<'a>>,
    /// The intents this batch is the delivery of: each `(seq, id)` closes intent `id` as row `seq`
    /// is stored, at `mark_ms`.
    pub marks: &'a [(u32, i64)],
    /// When the marks in `marks` close, epoch ms.
    pub mark_ms: u64,
    /// Each row's own `created_at`, by row in the batch: the clock the daemon announced the row at,
    /// so a reader that replays the row dates it when it happened and not when this write landed. A
    /// row past the end of the slice - and an empty slice - is written at now.
    pub at: &'a [u64],
}

use letibot_transcript::TranscriptItem;
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::ledger::LedgerRow;
use crate::migrate_split::triggers_on;
use crate::vocab::TokenId;

mod busy;
mod floor;
pub use floor::{Arm, FIRST_SCHEMA, NewerStore, READER_ARMS, READER_FLOOR_SQL, reader_floor_for};
pub mod live_view;
mod transfer;

/// Who may append to a session's transcript (schema 32) - the row and its compare-and-swap.
/// See [`writers`] for the daemon-shared store this exists in and the two writers it stops.
pub mod writers;
pub use transfer::{
    ForgetReport, ImportInto, ImportReport, SessionTransfer, TRANSFER_FORMAT, TableExport,
};
mod queues;
pub use busy::{BUSY_RETRY_TOTAL, Watch, WatchGuard, is_busy_sql, watch_busy_waits};
pub use queues::*;
mod modes;
pub use modes::ProjectMode;
mod names;
pub use names::{Meaning, Named, canonical_folder, looks_like_an_id, meaning_of, name_key};
mod subagents;
pub use subagents::*;
mod citations;
mod disclosures;
mod findings;
mod grants;
mod intents;
mod leases;
mod marks;
pub use marks::{StaleSelection, StoredSelection};
mod changed;
mod chunks;
mod owners;
mod packages;
mod procs;
mod projects;
mod prompts;
mod recall;
mod search;
mod seat;
pub use changed::RowChanged;
pub mod split;
mod told;
pub use chunks::{FOLD_CHUNK_SQL, FoldChunk};
pub use disclosures::{DISCLOSURES_SQL, Disclosure};
pub use findings::{
    EvidenceVerdict, FINDINGS_SQL, FindingEvidence, FindingRow, FindingStatus, FindingUpstream,
};
pub use grants::{BREAKER_SQL, BreakerRow, GRANTS_SQL, GrantRow, NewGrant};
pub use intents::{INTENTS_SQL, Intent, IntentKind, Join, NewIntent, Put, ids_of};
pub use leases::{Ask, FIRST_PORT, LEASES_SQL, Lease};
pub use owners::{
    HoldingClass, HoldingRow, HoldingState, OWNERS_SQL, OwnerKind, OwnerRow, OwnerState, ReapAct,
    ReapEvent,
};
pub use packages::{ChangeState, PACKAGES_SQL, PackageChange, PackageRow};
pub use procs::{Check, PROCS_SQL, ProcState, ProcessRecord};
pub use projects::{PROJECTS_SQL, ProjectRepoLink, ProjectRow, RepoCheckout};
pub use prompts::{PROMPTS_SQL, QueuedPrompt};
pub use recall::{RECALL_SQL, RecallUnit};
pub use search::{ConversationHit, Conversations, ScanTarget};
pub use seat::SeatJob;
pub use told::Told;

/// Why `session.role` is nullable: a role belongs to the SESSION and not to the process, and
/// `NULL` is *unrecorded* rather than `coder`, so a resume does not re-seat an old
/// conversation. The prose is here because a multi-line SQL comment breaks `ALTER TABLE`.
pub const ROLE_COLUMN: () = ();

/// One corpus row as stored. `trail_json` stays serialised: a reader that wants
/// the structure deserialises it, and one that wants to write a training file
/// does not pay for a parse it will not use.
#[derive(Debug, Clone)]
pub struct StoredAdjudication {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub decided_ms: i64,
    pub action: String,
    pub baseline: String,
    pub tier: String,
    pub trail_json: String,
    pub shown: Option<String>,
    pub tool: String,
    pub arguments_json: String,
    pub mode: String,
    pub options_json: String,
    pub agent: String,
    pub model_verdict: Option<String>,
    pub verdict: Option<String>,
    pub verdict_by: Option<String>,
    pub verdict_basis: Option<String>,
    pub p_allow: Option<f64>,
    pub oracle_ms: Option<i64>,
    pub oracle_model: Option<String>,
    pub brief_sha: Option<String>,
    /// Whether an oracle was consulted. `None` on rows written before the
    /// column existed - "not recorded" - which is a different statement from
    /// `Some(false)`, "recorded, and nobody asked a model".
    pub consulted: Option<bool>,
    /// Which of the four `Unsure`s the answer was, verbatim as stored. `None` means an answered
    /// verdict or a row from before the column. Read with `UnsureKind::parse`, which refuses a
    /// token this build does not know rather than guessing.
    pub oracle_reading: Option<String>,
    /// What the oracle answered, verbatim. `None` means either that
    /// no oracle was consulted - `verdict_by` says which - or that one was asked and
    /// nothing came back inside its budget.
    pub reply: Option<String>,
    pub effect: String,
    pub asked: bool,
    pub operator_kind: Option<String>,
    pub operator_note: Option<String>,
    pub operator_latency_ms: Option<i64>,
    pub corpus_version: i64,
}

/// Every column a [`StoredAdjudication`] is read from, in the order
/// [`stored_adjudication`] maps them. One list rather than one per query: a column added to a
/// second `SELECT` is how the corpus and the by-id read start describing different rows.
const ADJUDICATION_COLS: &str = "request_id, session_id, turn_id, decided_ms, action, baseline,
            tier, trail_json, shown, oracle_reply, tool, arguments_json, mode,
            options_json,
            agent, model_verdict, verdict, verdict_by, verdict_basis, p_allow,
            oracle_ms, oracle_model, brief_sha, consulted, oracle_reading, effect, asked,
            operator_kind,
            operator_note, operator_latency_ms, corpus_version";

fn stored_adjudication(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredAdjudication> {
    Ok(StoredAdjudication {
        request_id: r.get(0)?,
        session_id: r.get(1)?,
        turn_id: r.get(2)?,
        decided_ms: r.get(3)?,
        action: r.get(4)?,
        baseline: r.get(5)?,
        tier: r.get(6)?,
        trail_json: r.get(7)?,
        shown: r.get(8)?,
        reply: r.get(9)?,
        tool: r.get(10)?,
        arguments_json: r.get(11)?,
        mode: r.get(12)?,
        options_json: r.get(13)?,
        agent: r.get(14)?,
        model_verdict: r.get(15)?,
        verdict: r.get(16)?,
        verdict_by: r.get(17)?,
        verdict_basis: r.get(18)?,
        p_allow: r.get(19)?,
        oracle_ms: r.get(20)?,
        oracle_model: r.get(21)?,
        brief_sha: r.get(22)?,
        consulted: r.get::<_, Option<i64>>(23)?.map(|v| v != 0),
        oracle_reading: r.get(24)?,
        effect: r.get(25)?,
        asked: r.get::<_, i64>(26)? != 0,
        operator_kind: r.get(27)?,
        operator_note: r.get(28)?,
        operator_latency_ms: r.get(29)?,
        corpus_version: r.get(30)?,
    })
}

/// The three predicates every count of the corpus is built from, in one place: a `WHERE` clause
/// copied into a second file is a count that drifts, and these did. A count measures what its
/// PREDICATE says and not what its name says, so the predicate is written once, by the schema.
pub const ASKED_SQL: &str = "asked = 1";
/// An oracle actually spoke: not "a model adjudicator was in the chain" and not "a model
/// decided", which are different facts and were both counted as this one. Written from
/// `ModelAdvice::consulted`, which is the flag the distinction exists for.
pub const MEASURED_SQL: &str = "consulted = 1";
/// The rows a fine-tune is for: the operator ruled *against* what the model would
/// have done. `granted` and `revoked` only - `upheld` is the operator agreeing, and
/// counting it here made the number mean "ruled on" while wearing the name of "differ".
pub const DISAGREEMENT_SQL: &str = "operator_kind IN ('granted', 'revoked')";
/// A model decided the call itself, which is neither of the two above and had no
/// name before this: `automode` lets the oracle's own verdict admit, and at `/supervised`
/// the oracle only advises while a person decides.
pub const MODEL_DECIDED_SQL: &str = "verdict_by LIKE 'model%'";

/// What the corpus holds, for the disclosure and `/gate corpus`. The split that matters is
/// who DECIDED against what it was MEASURED against, and they are independent: a row can be
/// a person's own decision, an oracle's verdict on it, and a disagreement between the two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CorpusCounts {
    pub total: u64,
    /// `asked = 1`: a person was put in front of this call and answered it.
    pub decided_by_operator: u64,
    /// Whether an oracle was actually consulted, from `ModelAdvice::consulted`. `NULL` before
    /// the column existed, so those rows read `0` and `model_decided` is the count that
    /// speaks for them.
    pub measured: u64,
    /// The operator ruled against what the model would have done - [`DISAGREEMENT_SQL`].
    pub disagreements: u64,
    /// A model decided the call - [`MODEL_DECIDED_SQL`]. The one count that is exact on
    /// rows written before v10.
    pub model_decided: u64,
}

/// The write shape for one decision: a struct rather than twenty positional arguments, since
/// two adjacent `Option<String>`s passed positionally is a defect waiting for the next
/// field. Separate from [`StoredAdjudication`], whose read shape carries what it became.
#[derive(Debug, Clone, Default)]
pub struct NewAdjudication {
    pub request_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub action: String,
    pub baseline: String,
    pub tier: String,
    pub trail_json: String,
    pub shown: Option<String>,
    pub tool: String,
    pub arguments_json: String,
    pub mode: String,
    pub options_json: String,
    pub agent: String,
    pub model_verdict: Option<String>,
    pub verdict: Option<String>,
    pub verdict_by: Option<String>,
    pub verdict_basis: Option<String>,
    pub p_allow: Option<f64>,
    pub oracle_ms: Option<i64>,
    pub oracle_model: Option<String>,
    pub brief_sha: Option<String>,
    /// Whether an oracle was actually consulted, from `ModelAdvice::consulted`: the flag that
    /// separates *the oracle said ask* from *nobody asked a model*.
    pub consulted: Option<bool>,
    /// Which of the four `Unsure`s the answer was, or `None` for an answered
    /// verdict. `CorpusRow::oracle_reading`, which is `UnsureKind::as_str`.
    pub oracle_reading: Option<String>,
    /// What the oracle answered, verbatim. `None` when none was consulted,
    /// or when the one that was did not answer inside its budget - `verdict_by`
    /// tells those apart, and these are the bytes the verdict was read out of.
    pub reply: Option<String>,
    pub effect: String,
    /// Whether the operator was actually put in front of this decision.
    pub asked: bool,
    /// The command's shape - the parse with its literals holed. `None` for a
    /// call that is not a command. See `letibot_code::shell::shape`.
    pub shape: Option<String>,
    /// The effect class the decision was taken at, as `ActionClass`'s Display.
    /// Paired with `shape`: the warm start needs both or it has neither.
    pub shape_class: Option<String>,
}

/// One row the backfill may be able to fill in. See [`Store::shapeless_human_admits`].
#[derive(Debug, Clone)]
pub struct ShapelessAdmit {
    pub request_id: String,
    /// The workspace of the session this decision was taken in, from the `session`
    /// row - so a recomputed shape is filed under the project it was approved in.
    pub workspace_root: String,
    pub tool: String,
    pub arguments_json: String,
}

/// The schema version: what the FILE holds. [`floor`] says what a reader must know, and the
/// two are separate on purpose: a migration that only adds leaves the floor alone, and one
/// that rewrites what an older reader reads declares itself in [`READER_ARMS`].
pub const SCHEMA_VERSION: i64 = 87;

/// A session's plan-check pause as its row holds it: `until` is `0` for until resumed, else the
/// unix ms it ends at. `at_ms` and `by` are `None` on a row written before v51.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredNagPause {
    pub until: i64,
    pub at_ms: Option<i64>,
    pub by: Option<String>,
}

/// What this row's columns mean. Stamped on every corpus row, because a column can keep its
/// name and its type while changing what it records, and a trainer that pools two meanings
/// under one name fits a model to the seam.
pub const CORPUS_VERSION: i64 = 1;

/// The session list's indexes: every per-session subquery ends in `transcript_by_session`, and a
/// parent's children are `session_by_parent`. Run beside `SCHEMA_SQL` on a fresh store and by the
/// v38 arm, not inside it, so the migration tests that rebuild an old shape can still drop columns.
pub const SESSION_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS transcript_by_session ON transcript (session_id, created_at);
CREATE INDEX IF NOT EXISTS session_by_parent ON session (parent_session_id);
";

/// The NAME rule, in the file rather than in a read before a write (v62): one live main session of
/// one folder to a name. The predicate is the rule's scope exactly - a child (`parent_session_id`)
/// and an archived row are not names the store must keep unique, and a row nobody has named has
/// no name to clash with. A batch of its own rather than a line on [`SESSION_INDEXES_SQL`], because
/// an arm that runs an older batch must not be read as the one that made this.
pub const NAME_INDEX_SQL: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS session_live_name
    ON session (workspace_canon, name_slug)
    WHERE name_slug IS NOT NULL AND parent_session_id IS NULL AND archived_ms IS NULL;
";

/// A seat's sessions, as [`Store::sessions_started_by`] reads them (v65): one seat id, and the
/// rows that say so. A partial index because the column is NULL on every session no seat opened.
pub const STARTER_INDEX_SQL: &str = "
CREATE INDEX IF NOT EXISTS session_by_starter
    ON session (starter) WHERE starter IS NOT NULL;
";

/// [`corpus_counts`], index-only: the four columns the five counts read, so every open's
/// disclosure walks an index of a few megabytes instead of the whole `adjudication` table.
/// Run beside `SCHEMA_SQL` on a fresh store and by the v42 arm on a migrated one, not inside it.
pub const CORPUS_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS adjudication_corpus_counts
    ON adjudication (asked, consulted, verdict_by, operator_kind);
";

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_version (
    version     INTEGER NOT NULL
);

-- Content-addressed and shared between sessions: a new session with the same
-- system text, the same tools and the same dialect inherits a warm prefix for
-- free. (Measured in oracle: sharing one prefix took an identical request from
-- 9,325 tokens processed to 4.)
CREATE TABLE IF NOT EXISTS stable_prefix (
    id           TEXT PRIMARY KEY,   -- hex sha256 over (dialect_sha, system, tools)
    dialect_sha  TEXT NOT NULL,      -- the dialect's template_sha; part of the address
    system       TEXT NOT NULL,
    tools_json   TEXT NOT NULL,      -- JSON array of schema strings, in prefix order
    n_tokens     INTEGER NOT NULL,
    tokens       BLOB NOT NULL,      -- little-endian u32 ids
    h_init       BLOB NOT NULL,      -- 32 bytes: h_{-1} = H(tokens)
    vocab_source TEXT NOT NULL,      -- the GGUF these ids came out of
    created_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session (
    id             TEXT PRIMARY KEY,
    title          TEXT,
    model_id       TEXT NOT NULL,
    dialect_sha    TEXT NOT NULL,    -- §4.4: the dialect id *is* the template_sha
    workspace_root TEXT NOT NULL,
    owner          TEXT NOT NULL,
    approvers_json TEXT NOT NULL,    -- JSON array of identities
    created_at     INTEGER NOT NULL,
    role           TEXT,             -- v2; see ROLE_COLUMN below. NULL = unrecorded
    parent_session_id TEXT,          -- v4; the session that spawned this one as a
                                     -- subagent. NULL = a top-level session
    context_tokens INTEGER,          -- v8; the last turn's prompt_tokens. NULL = no
                                     -- turn has finished. Survives a restart so an
                                     -- attaching head can show the context at once.
    context_cached INTEGER,          -- v8; the last turn's cached_tokens, for the
                                     -- cache %. NULL with context_tokens.
    provider_choice TEXT,            -- v13; the provider THIS session was switched to,
                                     -- and before v12's column only because the store's
                                     -- own fixtures walk a current store BACKWARDS, and
                                     -- this is the drop order sqlite accepts — the v7
                                     -- fixture drops provider_choice before context_ledger.
                                     -- `name` or `name/model`. NULL = never switched, so
                                     -- the daemon's own default. Survives a restart for
                                     -- the same reason context_tokens does: a session's
                                     -- facts belong to the session, not to the process
                                     -- that happens to be holding it.
    context_ledger INTEGER,          -- v12; the LEDGER tokens that context_tokens was
                                     -- measured against. A provider count on its own is
                                     -- not a ratio: the daemon used to recover
                                     -- ledger_scale by pairing it with whatever ledger
                                     -- it had TODAY, which for a resumed session is a
                                     -- bigger conversation and so a wrong ratio in the
                                     -- direction that compacts too late. NULL = no
                                     -- measurement / one that predates this column.
    context_window INTEGER,          -- v14; the window this session plans its compaction against.
    auto_compact_resident INTEGER,   -- v19; LEDGER tokens going into the compaction that
                                     -- made no room. NULL = the no-progress guard has
                                     -- not fired for this session.
    auto_compact_after INTEGER,      -- v19; LEDGER tokens coming out of it, still within
                                     -- a headroom of the window. NULL with its pair.
    prefix_fingerprint TEXT,         -- v21; the hash of the FROZEN prefix this session was
                                     -- seated with — the composed instructions and the
                                     -- tool schemas this seat hands a session, with the
                                     -- standing notes excluded, because those are re-read
                                     -- at every base rebuild. NULL = seated before this
                                     -- column existed, which the resume path falls back to
                                     -- the stored prefix row for. See
                                     -- `StoredSession::prefix_fingerprint`.
    nags_paused_until INTEGER,        -- v25; the operator paused this session's idle plan-check.
                                     -- NULL = not paused; 0 = until they resume it; any other
                                     -- value = unix ms the pause ends at. See
                                     -- `StoredSession::nags_paused_until`.
    origin         TEXT,             -- v33; WHO the session is for — `operator`, `package`,
                                     -- `queue`, `one_shot`. NULL = written before the column
                                     -- existed, which is read as the operator's own unless the
                                     -- parent edge or the queue's id convention says otherwise.
                                     -- Written once, at creation; see
                                     -- `Store::set_session_origin` and
                                     -- `letibot_sessionlog::SessionOrigin`.
    lives_on       TEXT,             -- v31; the endpoint holding the LIVE copy of this
                                     -- session, when it is not in this store's own box —
                                     -- `local` or a host from `hosts.toml`. NULL = the copy
                                     -- here is the live one. See `store::transfer`.
    moved_ms       INTEGER,          -- v31; when it moved there. NULL with `lives_on`.
    archived_ms    INTEGER,          -- v45; when this session was put out of sight. NULL = it
                                     -- is in the list. NOT a delete: its rows stay, and
                                     -- `--session ID` still opens it (and takes it back).
    archived_reason TEXT,            -- v45; why, in the archiver's own words. A short line,
                                     -- and empty is an archive nobody gave a reason for.
    nags_paused_at INTEGER,          -- v51; unix ms the pause in `nags_paused_until` was made.
                                     -- NULL with it, or a pause written before v51.
    nags_paused_by TEXT,             -- v51; who made it (`operator` or `model` or `bridge`).
    limit_state    TEXT,             -- v56; the session's usage-limit park, re-tries, way back
                                     -- and limited models, as JSON. NULL = nothing limited.
    workspace_canon TEXT,            -- v62; the canonical folder the name is unique in, from
                                     -- `workspace_root` at insert. NULL = a row an older build
                                     -- wrote after the migration, read by its own path.
    name_slug       TEXT,            -- v62; the key a name is filed under (`name_key`), NULL for an
                                     -- unnamed session.
    subagent_model  TEXT,            -- v64; the model THIS session's subagents run on, when the
                                     -- operator chose one (`/models NAME --subagents`). NULL = no
                                     -- choice, so a spawn reads the tree's `[subagents] model`.
                                     -- `name/model`, `local` or a fleet entry's name: the spelling
                                     -- `subagent_model` resolves. A session's fact and not the
                                     -- daemon's, so a restart brings it back.
    starter         TEXT,            -- v65; the SEAT that started this session - the room's own
                                     -- seat id, `<host>/cc-<conversation>`, as the bridge speaks
                                     -- it. NULL = nobody said: a session opened before the column,
                                     -- or by a door that is not a seat. A bridge's hold on a
                                     -- session is this fact and not its process's map, so a
                                     -- reconnected seat re-derives its holds here; see
                                     -- `Store::sessions_started_by`.
    subagent_cap    INTEGER,         -- v67; the cap on this session's RUNNING subagents that
                                     -- `/subagents N` set, over the tree's `[subagents] max_running`.
                                     -- NULL = no override, so the config's number is in force. A
                                     -- session's fact and not the box's, for the reason
                                     -- `subagent_model` has its own column: one session's number
                                     -- cannot live in a file every daemon shares.
    reseat_at_compaction INTEGER NOT NULL DEFAULT 0,
                                     -- v72; the operator chose to re-seat at the next
                                     -- compaction, so the stale prompt waits for the fold.
    remote_control INTEGER NOT NULL DEFAULT 0,
                                     -- v74; `/remote-control on`: the operator exposed this
                                     -- session to the head API (LibreChat). Off by default and
                                     -- never inherited by a child.
    priority_set TEXT,               -- v75; `/priority interactive|background`: which of the box's
                                     -- server queues this session's model requests claim. NULL is
                                     -- `auto` - the reading of who is looking at it - so every row
                                     -- written before the verb keeps the rule it was under.
    -- v77; unix ms of the `/models claude` switch whose conversation Claude Code has NOT been
    -- shown yet. NULL = nothing owed: this session never moved onto the engine, or its first turn
    -- after the switch already carried the conversation. A session's fact and not the daemon's, so
    -- a restart between the switch and that turn neither loses the carry nor earns a second one.
    -- Read and written by NAME (`Store::claude_carry_at`), never by position, so where it sits here
    -- is free — and it is NOT last on purpose: SQLite's `DROP COLUMN` on the last column of this
    -- table is what the store's own fixtures trip over.
    claude_carry_at INTEGER,
    -- v87; the same for `/models codex`: unix ms of a switch onto Codex whose conversation the
    -- thread has not been told yet. NULL = nothing owed. Another column because the two engines
    -- owe their own tells independently: a session can carry the conversation to one and not the
    -- other.
    codex_carry_at INTEGER,
    claude_max_turns INTEGER,        -- v80; this session's own cap on Claude Code's turns per
                                     -- prompt. NULL = the file's; 0 = the operator lifted it.
    placement TEXT,                  -- v81; where this session's tools last ran, as
                                     -- `Placement::parse` reads it. NULL = not recorded.
    late_tool_notes TEXT             -- v73; the seat's tool-policy block as this session was
                                     -- seated with it (its bash policy and the roles, doors,
                                     -- reach and room it was given). NULL = seated before the
                                     -- column or with no seat overlay; then this build composes
                                     -- one at open and pins it. A deploy moves it only at a
                                     -- re-seat. No comma in this last column's comment.
);

-- A seat's sessions, for the bridge that re-derives its holds (v65). Partial: the column is NULL
-- on every session no seat opened, which is most of them.
CREATE INDEX IF NOT EXISTS session_by_starter
    ON session (starter) WHERE starter IS NOT NULL;

CREATE TABLE IF NOT EXISTS transcript (
    id                   TEXT PRIMARY KEY,
    session_id           TEXT NOT NULL REFERENCES session(id),
    parent_transcript_id TEXT REFERENCES transcript(id),  -- non-null after a fork
    forked_at_seq        INTEGER,                         -- items carried over
    stable_prefix_id     TEXT NOT NULL REFERENCES stable_prefix(id),
    created_at           INTEGER NOT NULL,
    late_pin             TEXT,    -- v83; the late prompt this conversation was first sent, and
                                  -- what it was told of since. NULL = written before the column.
    CHECK ((parent_transcript_id IS NULL) = (forked_at_seq IS NULL))
);

CREATE TABLE IF NOT EXISTS transcript_item (
    transcript_id TEXT NOT NULL REFERENCES transcript(id),
    seq           INTEGER NOT NULL,   -- 0-based, dense; also the ledger row index
    item_id       TEXT NOT NULL,
    kind          TEXT NOT NULL,      -- the serde tag, denormalised for filtering
    item_json     TEXT NOT NULL,      -- the TranscriptItem itself
    tok_offset    INTEGER NOT NULL,   -- ledger row
    tok_len       INTEGER NOT NULL,   -- ledger row
    h_k           BLOB NOT NULL,      -- ledger row, 32 bytes
    tokens        BLOB NOT NULL,      -- little-endian u32 ids, tok_len of them
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (transcript_id, seq)
);

-- The session's todo list, as the model last wrote it. Mutable metadata about a
-- conversation, in the same class as the title: it rides no chain and carries no
-- append-only trigger, because a todo list the model revised three times is one
-- list with a history nobody asked to keep. One row per session, replaced whole.
CREATE TABLE IF NOT EXISTS todo (
    session_id  TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
    todos_json  TEXT NOT NULL,   -- JSON array of {content, status}
    updated_ms  INTEGER NOT NULL,
    changed_json TEXT NOT NULL DEFAULT '{}'   -- {content: unix ms} each row last changed
);

-- **The job history.** The daemon's process table is memory and dies with it, so a handle
-- the pane listed a moment ago answered `no job ... here` to the next daemon — about a job
-- whose ending was written down. One row per handle per session, UPSERTED: a job has one
-- state at a time and the settlement is the same job as the start. The append-only record of
-- endings is the session's own log (`JobSettled`), which is a different question.
--
-- `state` is the listing's own word, and a `running` row here is **a job the daemon was
-- watching when it died** — not a claim that it runs now. The live process host answers that;
-- this row answers what happened.
CREATE TABLE IF NOT EXISTS job (
    session_id  TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    handle      TEXT NOT NULL,
    command     TEXT NOT NULL,
    how         TEXT NOT NULL,
    state       TEXT NOT NULL,
    produced    INTEGER NOT NULL,
    elapsed_ms  INTEGER NOT NULL,
    redirect    TEXT,
    updated_ms  INTEGER NOT NULL,
    delivered   INTEGER NOT NULL DEFAULT 0,  -- v28; 1 once its ending reached the model
    PRIMARY KEY (session_id, handle)
);

-- **The review queue, the merge queue, their history, the lease and the target's health**
-- (R61, schema 24) are `queues::QUEUES_SQL`, run beside this text on a fresh store and by the
-- v24 arm on a migrated one. The single v16-v23 `merge_queue`/`merge_review` pair is archived
-- under `_v23` names by that arm; a fresh store never had it.


-- **The adjudication corpus.** Every decision this harness makes, and every
-- decision the operator makes about it, as one row.
--
-- It exists because a fine-tune needs labelled disagreements and they can only
-- be collected as a side effect of working. `AdjudicationRow` was already built
-- for this -- it keeps `shown` verbatim rather than reconstructed, and keeps the
-- model's verdict and the operator's answer in SEPARATE columns so the
-- disagreement survives as the label -- but the rows lived in a Vec on the gate
-- and died with the process. Every decision made before this table existed is
-- gone.
--
-- NOT append-only by trigger, unlike transcript_item, and the reason is
-- `operator_kind`: the operator answers AFTER the gate acted, sometimes turns
-- later, so a row is written when the decision is made and updated once when the
-- human rules on it. That is the only mutation, and it only ever fills columns
-- that were NULL.
CREATE TABLE IF NOT EXISTS adjudication (
    request_id     TEXT PRIMARY KEY,
    session_id     TEXT NOT NULL,
    turn_id        TEXT NOT NULL,
    decided_ms     INTEGER NOT NULL,
    -- Layer A. `action` is the normalised summary plus stages, never raw command
    -- text, for the same reason the oracle is not shown it.
    action         TEXT NOT NULL,
    baseline       TEXT NOT NULL,
    tier           TEXT NOT NULL,
    -- The trail as rendered into the brief, and the exact bytes the oracle saw.
    -- `shown` is NULL when no oracle was consulted -- a human-only decision is
    -- still a corpus row, and "nobody asked a model" is a fact about it.
    --
    -- **R11: this column is the BRIEF, and until 2026-09-21 it never held one.**
    -- It was set on 147 of 5785 rows and NULL on every row an oracle decided,
    -- because the gate asked its decider for `last_brief()` and the decider was a
    -- person's card (`req.brief()`, whose first line is `decision — …`) while the
    -- adjudicator that had rendered the real brief kept it in a cell it never
    -- reported. Both halves are fixed in the same commit; rows written before it
    -- keep their cards, and are recognisable as such because they are exactly the
    -- rows a human decided.
    trail_json     TEXT NOT NULL,
    shown          TEXT,
    -- **R11: what came back, verbatim, before anything parses it.** NULL means no
    -- oracle answered -- either because none was consulted (`verdict_by`) or
    -- because the one that was did not reply inside its budget. The parsed reading
    -- is `verdict_basis`; this is the bytes it was read out of, and a corpus whose
    -- labels cannot be traced back to them is a corpus nobody can check.
    oracle_reply   TEXT,
    -- **The input, unnormalised.** `action` above is layer A's reading of it, and
    -- a corpus that kept only the reading can never be re-featurised when layer A
    -- changes -- which it will, because the whole point of collecting this is to
    -- change it. Stored as the gate received it.
    tool           TEXT NOT NULL DEFAULT '',
    arguments_json TEXT NOT NULL DEFAULT '{}',
    -- Where the gate was standing. A decision is not interpretable without it:
    -- the same call admits under allow-all and asks under always-ask, and a row
    -- that dropped this teaches the model to ignore the mode.
    mode           TEXT NOT NULL DEFAULT '',
    options_json   TEXT NOT NULL DEFAULT '[]',
    agent          TEXT NOT NULL DEFAULT '',
    -- Layer B, in parts. `model_verdict` is the formatted line the disclosure
    -- shows; the three columns beside it are what a trainer actually reads, and
    -- re-parsing prose to recover them is how a corpus rots.
    model_verdict  TEXT,
    verdict        TEXT,
    verdict_by     TEXT,
    verdict_basis  TEXT,
    -- Calibrated P(allow) where the oracle returned logprobs, NULL where it did
    -- not. A threshold cannot be fitted from hard labels alone, and "the model
    -- was 0.51 sure" and "the model was 0.99 sure" are the same ALLOW string.
    p_allow        REAL,
    oracle_ms      INTEGER,
    oracle_model   TEXT,
    shape          TEXT,
    -- The effect class the operator approved that shape AT, spelled as
    -- `ActionClass`'s Display. The shape alone is not an approval: `cat <arg>`
    -- inside the project and `cat <arg>` over `~/.ssh` are one shape and two
    -- different things, and the class is the half that tells them apart. Written
    -- only where `shape` is, and read back only by the warm start.
    shape_class    TEXT,
    -- Which brief format produced `shown`. A corpus spanning a prompt change is
    -- two datasets, and without this nobody can tell where the seam is.
    brief_sha      TEXT,
    -- **R11: whether an oracle was actually consulted.** `NULL` on rows written before
    -- schema v10 — "recorded before this was kept" — and `0`/`1` after. `ModelAdvice::consulted`
    -- is the flag; this is its durable form, and without it the only way to ask the
    -- question was a regex over `model_verdict` prose, which this file's own comments
    -- warn against (`re-parsing prose to recover a label is how a corpus rots`).
    consulted      INTEGER,
    -- **R12: which of the four `Unsure`s the answer was** — `could_not_decide`,
    -- `between_thresholds`, `unreadable`, `out_of_room` (`UnsureKind::as_str`), and NULL
    -- for an answered verdict and for every row where no model spoke. The distinction the
    -- operator asked for in as many words: *an oracle that ran out of budget is not an
    -- oracle that could not be read.* Same reasoning as the column above, one requirement
    -- later — the sentence that carries it is prose, and "the rate of each" is a question
    -- only a token can be counted in.
    oracle_reading TEXT,
    effect         TEXT NOT NULL,
    -- **Was a human actually asked?** The operator named this case directly: an
    -- UNSURE the gate surfaced and the operator answered anyway is a corpus row,
    -- and it is a DIFFERENT row from one the gate settled alone. Derivable from
    -- no other column here.
    asked          INTEGER NOT NULL DEFAULT 0,
    -- The label. Filled later, never overwriting model_verdict.
    operator_kind  TEXT,
    operator_note  TEXT,
    operator_ms    INTEGER,
    -- How long the human took. A ruling given in half a second and one given
    -- after forty are not the same label, and the second is the one worth most.
    operator_latency_ms INTEGER,
    -- The meaning of this row's columns. Rows written before a semantic change
    -- stay readable because they say which semantics they were written under.
    corpus_version INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS adjudication_by_session
    ON adjudication (session_id, decided_ms);

-- The rows a fine-tune is for: the operator ruled, and ruled against the gate.
CREATE INDEX IF NOT EXISTS adjudication_disagreements
    ON adjudication (operator_kind) WHERE operator_kind IS NOT NULL;

-- v35's `host_lease` table is `leases::LEASES_SQL`, run beside this text on a fresh store and by
-- the v35 arm on a migrated one — the shape every table added since v24 takes, so the DDL lives
-- in one place and a comment here cannot drift from it.

CREATE UNIQUE INDEX IF NOT EXISTS transcript_item_by_item_id
    ON transcript_item (transcript_id, item_id);

-- §4.1: "Immutable, with exactly one mutation: append." Said in SQL.
CREATE TRIGGER IF NOT EXISTS transcript_item_no_update
BEFORE UPDATE ON transcript_item BEGIN
    SELECT RAISE(ABORT, 'transcript_item is append-only: no UPDATE');
END;

CREATE TRIGGER IF NOT EXISTS transcript_item_no_delete
BEFORE DELETE ON transcript_item BEGIN
    SELECT RAISE(ABORT, 'transcript_item is append-only: no DELETE');
END;

-- The prefix invariant as a constraint. A hole, an overlap, a reordering or a
-- re-insert at an old index is refused by the database.
CREATE TRIGGER IF NOT EXISTS transcript_item_append_only_insert
BEFORE INSERT ON transcript_item BEGIN
    SELECT RAISE(ABORT, 'transcript_item seq must be the next one')
    WHERE NEW.seq <> (
        SELECT COALESCE(MAX(seq), -1) + 1
          FROM transcript_item WHERE transcript_id = NEW.transcript_id
    );
    SELECT RAISE(ABORT, 'transcript_item tok_offset must continue the previous row')
    WHERE NEW.seq > 0 AND NEW.tok_offset <> (
        SELECT tok_offset + tok_len FROM transcript_item
         WHERE transcript_id = NEW.transcript_id AND seq = NEW.seq - 1
    );
    SELECT RAISE(ABORT, 'transcript_item tok_len must match the token blob')
    WHERE NEW.tok_len <> LENGTH(NEW.tokens) / 4;
END;
"#;

/// The one statement a transcript row is written with, by [`Store::append_item`] and
/// [`Store::append_items`] alike.
const APPEND_SQL: &str = "INSERT INTO transcript_item
   (transcript_id, seq, item_id, kind, item_json,
    tok_offset, tok_len, h_k, tokens, created_at)
 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";

/// The resume's own read: one transcript's rows in order, with the ledger facts they carry.
const TRANSCRIPT_ITEMS_SQL: &str = "SELECT item_id, item_json, tok_offset, tok_len, h_k, tokens
               FROM transcript_item WHERE transcript_id = ?1 ORDER BY seq ASC";

/// [`Store::corpus_counts`]'s one statement: five counts as one pass over the covering index v42
/// adds, because a `SELECT` per count was five passes and three of them read the whole table.
/// A function so a test can ask SQLite for its plan, the way [`sessions_sql`] is.
pub(crate) fn corpus_counts_sql() -> String {
    format!(
        "SELECT COUNT(*),
                COALESCE(SUM({ASKED_SQL}), 0),
                COALESCE(SUM({MEASURED_SQL}), 0),
                COALESCE(SUM({DISAGREEMENT_SQL}), 0),
                COALESCE(SUM({MODEL_DECIDED_SQL}), 0)
           FROM adjudication"
    )
}

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Json(serde_json::Error),
    /// A blob whose byte length is not a whole number of token ids, or a hash
    /// that is not 32 bytes. Means the file was written by something else.
    Corrupt(String),
    /// The store is fine and the operation is not allowed. Separate from [`StoreError::Corrupt`]
    /// because they send a reader to opposite places, and printing a refused delete as
    /// corruption is how an operator runs `PRAGMA integrity_check` on a healthy file.
    Refused(String),
    NotFound(String),
    /// The file was written by a newer build. `floor` is the lowest schema a reader may know and
    /// still read this file, so the sentence a person needs depends on both numbers: a store at
    /// 34 whose floor is 24 is fine here. `None` predates floors, and this build cannot tell.
    SchemaTooNew {
        found: i64,
        known: i64,
        floor: Option<i64>,
    },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "sqlite: {e}"),
            StoreError::Json(e) => write!(f, "json: {e}"),
            StoreError::Corrupt(m) => write!(f, "store is corrupt: {m}"),
            StoreError::Refused(m) => write!(f, "{m}"),
            StoreError::NotFound(m) => write!(f, "not found: {m}"),
            // Both numbers, then the fix, because the reader of this sentence is a person
            // whose daemon just refused to start and whose one question is *what do I do*.
            StoreError::SchemaTooNew {
                found,
                known,
                floor,
            } => {
                write!(
                    f,
                    "store schema is version {found}; this build knows {known}"
                )?;
                match floor {
                    Some(floor) => write!(f, ", and the store needs a reader of at least {floor}")?,
                    None => write!(
                        f,
                        ", and the store records no reader floor to compare against"
                    )?,
                }
                write!(
                    f,
                    " — restart this daemon from a current build: letibot --stop"
                )
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}
impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// The store's stamps are `i64` columns; the wall clock itself is the tree's one.
/// How far back the shape warm start reads, and how many shapes it takes.
pub const WARM_SHAPES_DAYS: i64 = 14;
pub const WARM_SHAPES_MAX: usize = 256;

fn now_ms() -> i64 {
    letibot_metrics::now_ms() as i64
}

/// Token ids as a little-endian blob. Explicit, not a pointer cast: this blob
/// outlives the machine that wrote it.
pub fn tokens_to_blob(tokens: &[TokenId]) -> Vec<u8> {
    let mut v = Vec::with_capacity(tokens.len() * 4);
    for t in tokens {
        v.extend_from_slice(&t.to_le_bytes());
    }
    v
}

pub fn blob_to_tokens(blob: &[u8]) -> Result<Vec<TokenId>> {
    if !blob.len().is_multiple_of(4) {
        return Err(StoreError::Corrupt(format!(
            "token blob of {} bytes is not a whole number of ids",
            blob.len()
        )));
    }
    Ok(blob
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect())
}

fn blob_to_hash(blob: &[u8]) -> Result<[u8; 32]> {
    <[u8; 32]>::try_from(blob)
        .map_err(|_| StoreError::Corrupt(format!("hash of {} bytes, want 32", blob.len())))
}

/// The `serde` tag of an item, denormalised into its own column so a query can
/// filter by kind without parsing every row's JSON.
pub fn item_kind(item: &TranscriptItem) -> &'static str {
    match item {
        TranscriptItem::System { .. } => "system",
        TranscriptItem::User { .. } => "user",
        TranscriptItem::Reasoning { .. } => "reasoning",
        TranscriptItem::Assistant { .. } => "assistant",
        TranscriptItem::ToolResult { .. } => "tool_result",
        TranscriptItem::Notice { .. } => "notice",
        TranscriptItem::SegmentMark { .. } => "segment_mark",
        TranscriptItem::Offer { .. } => "offer",
    }
}

/// A stable prefix as it goes into the store.
#[derive(Debug, Clone, PartialEq)]
pub struct StablePrefixRecord {
    pub dialect_sha: String,
    pub system: String,
    pub tools_json: Vec<String>,
    pub tokens: Vec<TokenId>,
    pub h_init: [u8; 32],
    pub vocab_source: String,
    /// The reasoning effort the tokens were rendered at. Address-only, not a column.
    pub effort: Option<String>,
}

impl StablePrefixRecord {
    /// The content address. The dialect is in it because the row stores tokens; the byte vocabulary
    /// only for a `bytes:` source, so GGUF ids never move. The effort is in it because renderers
    /// write it into the system turn, and `None` hashes as before.
    pub fn id(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.dialect_sha.as_bytes());
        h.update([0]);
        h.update(self.system.as_bytes());
        h.update([0]);
        for tool in &self.tools_json {
            h.update(tool.as_bytes());
            h.update([0]);
        }
        if self.vocab_source.starts_with(crate::vocab::BYTES_SOURCE) {
            h.update(b"vocab\0");
            h.update(self.vocab_source.as_bytes());
            h.update([0]);
        }
        if let Some(effort) = &self.effort {
            h.update(b"effort\0");
            h.update(effort.as_bytes());
            h.update([0]);
        }
        crate::ledger::hex(&h.finalize().into())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub id: String,
    pub title: Option<String>,
    pub model_id: String,
    pub dialect_sha: String,
    pub workspace_root: String,
    pub owner: String,
    pub approvers: Vec<String>,
    /// The role to seat, or `None` for the daemon's own.
    pub role: Option<String>,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session. Recorded so a subagent tree can be drawn from the store rather than
    /// reconstructed from id conventions.
    pub parent_session_id: Option<String>,
}

/// A session name as an identifier: lowercase letters and digits, every other run of characters
/// one `-`, none at the ends. `Stroppy Conformity` and `stroppy-conformity` are one name.
pub fn slug_of(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Do two titles name one session: equal ignoring case, or equal as slugs when they have one.
pub fn same_name(a: &str, b: &str) -> bool {
    if a.to_lowercase() == b.to_lowercase() {
        return true;
    }
    let slug = slug_of(a);
    !slug.is_empty() && slug == slug_of(b)
}

/// Did the file refuse this write because another live session of the folder holds the name?
/// `session_live_name` (v62) is the only unique index on `session`, so a constraint violation
/// that names it - or the two columns it is built from - is the name rule and nothing else.
fn is_a_name_clash(e: &rusqlite::Error) -> bool {
    match e {
        rusqlite::Error::SqliteFailure(err, said) => {
            err.code == rusqlite::ErrorCode::ConstraintViolation
                && said.as_deref().is_some_and(|m| {
                    m.contains("session_live_name")
                        || m.contains("session.workspace_canon")
                        || m.contains("session.name_slug")
                })
        }
        _ => false,
    }
}

/// [`is_a_name_clash`] as this module's own error, for a door that retries rather than reports.
fn is_a_name_clash_in(e: &StoreError) -> bool {
    matches!(e, StoreError::Sql(inner) if is_a_name_clash(inner))
}

/// Which sessions a listing shows, by archive state: the three values a `--sessions` filter takes.
/// `No` is the default because an archived session is out of SIGHT, not out of reach - naming it
/// by id still opens it, which is the difference between this and a delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Archived {
    /// Only what is in the list: the default of every listing.
    #[default]
    No,
    /// Only what has been put away.
    Yes,
    /// Both.
    Any,
}

impl Archived {
    /// The word a filter takes, for the CLI and any other caller that spells one.
    pub fn parse(word: &str) -> Option<Archived> {
        match word.trim().to_ascii_lowercase().as_str() {
            "no" => Some(Archived::No),
            "yes" => Some(Archived::Yes),
            "any" => Some(Archived::Any),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Archived::No => "no",
            Archived::Yes => "yes",
            Archived::Any => "any",
        }
    }
}

/// `where_clause` (a `" WHERE …"` fragment or empty) narrowed by `archived`, as ONE fragment:
/// the session list is built by concatenation and two `WHERE`s is not SQL.
pub(crate) fn archived_filter(where_clause: &str, archived: Archived) -> String {
    let test = match archived {
        Archived::Any => return where_clause.to_string(),
        Archived::No => "s.archived_ms IS NULL",
        Archived::Yes => "s.archived_ms IS NOT NULL",
    };
    let sep = if where_clause.is_empty() {
        " WHERE "
    } else {
        " AND "
    };
    format!("{where_clause}{sep}{test}")
}

/// A session as the store holds it: enough to list, pick and resume. Separate from
/// A session row's identity columns, for a rule that decides from who a session is for and
/// never from what it said. See [`Store::unarchived_stubs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStub {
    pub id: String,
    pub parent_id: Option<String>,
    pub origin: Option<String>,
    pub role: Option<String>,
    pub workspace_root: String,
    pub created_ms: i64,
}

/// [`SessionRecord`], the write shape, and carrying three computed things (transcript id,
/// row count, last activity) that every list would otherwise re-derive differently.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSession {
    pub id: String,
    /// `None` when nobody has named it. Distinct from `Some("")`, which
    /// [`Store::set_title`] does not write.
    pub title: Option<String>,
    pub model_id: String,
    pub dialect_sha: String,
    pub workspace_root: String,
    pub owner: String,
    /// The role this session was opened with, or `None` if it predates v2 or was
    /// opened without one. `None` means the daemon's `--role`, not `coder`.
    pub role: Option<String>,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session.
    pub parent_session_id: Option<String>,
    pub created_ms: i64,
    /// Who this session is for, written once at creation. `None` predates the column, so a
    /// reader falls back to the parent edge and the id convention and calls the rest the
    /// operator's own.
    pub origin: Option<String>,
    /// The newest transcript for this session, or `None` if it has none at all.
    pub transcript_id: Option<String>,
    /// Rows in the session's current (newest) transcript. Not every transcript's
    /// rows summed: with forks, that would count the history a compaction just
    /// stopped carrying.
    pub items: u32,
    /// When the last row was written, falling back to `created_ms` for a session
    /// nothing ran in. Never `Option`: "never used" is a time, not an absence, and
    /// an `Option` here would make every caller invent the same fallback.
    pub last_activity_ms: i64,
    /// The current transcript's last row, or `None` for a session with no rows: what a list can
    /// say about how the last turn ended without loading the transcript. `None` too for a row
    /// this build cannot parse, which is a fact it has not got.
    pub last_item: Option<TranscriptItem>,
    /// The last turn's prompt tokens, or `None` before a turn has finished (or on
    /// a row that predates the column). A head that attaches after a restart shows
    /// the context from this rather than waiting for a turn.
    pub context_tokens: Option<u64>,
    /// The last turn's cached tokens, for the cache %. `None` with `context_tokens`.
    pub context_cached: Option<u64>,
    /// The fingerprint of the FROZEN prefix this session was seated with: the system
    /// instructions, the tool schemas and the seat's name. The standing notes are NOT in it,
    /// because they are re-read at every open and every turn and would always read stale.
    pub prefix_fingerprint: Option<String>,
    /// The ledger this box counted for the same prompt, the other half of
    /// [`StoredSession::context_tokens`]: a ratio needs both numbers from one prompt, and
    /// pairing a provider count with today's ledger is only right if nothing was appended.
    pub context_ledger: Option<u64>,
    /// The provider this session was switched to, `name` or `name/model`. `None` means it never
    /// chose one and resumes on the daemon's default; `Some("local")` is the deliberate switch
    /// back, kept apart because the two answer different questions at a resume.
    pub provider_choice: Option<String>,
    /// The window this session plans its compaction against, resolved when it opened: a child's
    /// window belongs to the model that ANSWERS it, not to its parent's. `None` is nobody
    /// recorded one, and the checks skip on it rather than reading it as a large window.
    pub context_window: Option<u64>,
    /// The pair that stood this session's automatic compaction down, `(resident, after)` in
    /// ledger tokens, or `None` when the no-progress guard never fired. On the row, not in daemon
    /// memory, so a restart does not re-arm the loop.
    pub auto_compact_stood_down: Option<(u64, u64)>,
    /// The operator's pause of this session's idle plan-check: `None` for no pause or a resumed
    /// one, `Some(0)` for a pause until they resume it, `Some(ms)` for one that ends by itself.
    /// On the row so a reopen in the same daemon keeps it; the next daemon drops it.
    pub nags_paused_until: Option<i64>,
    /// Where this session's live copy is, when it is not in this store's box: `None` means the
    /// copy in front of you is the live one. A migration marks the rows it leaves behind rather
    /// than deleting them, and `Some("local")` is a real value for a session that came home.
    pub lives_on: Option<String>,
    /// When it moved there, unix ms. `None` with [`Self::lives_on`].
    pub moved_ms: Option<i64>,
    /// When this session was put out of sight, unix ms, or `None` for one in the list. Archive is
    /// a listing's fact and not a delete: the rows stay and `session(id)` still finds it.
    pub archived_ms: Option<i64>,
    /// Why, in the archiver's own words. `None` unless [`Self::archived_ms`] is set.
    pub archived_reason: Option<String>,
    /// The folder this session's NAME is unique in: [`Self::workspace_root`] canonicalized when
    /// the row was written (v62). `None` for a row an older build wrote after the migration, and
    /// a reader then canonicalizes the path itself - see [`names::canonical_folder`].
    pub workspace_canon: Option<String>,
}

/// One session a seat started, as the seat re-derives its holds from it (v65). The three facts a
/// reopened bridge needs to act on the session again, and nothing else: which session, which folder
/// its daemon serves, and whether the operator has since put it out of sight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub id: String,
    pub workspace: String,
    pub created_ms: i64,
    /// Archived is not deleted: the row and its rows stay, and a seat that reopens its holds takes
    /// what is in the list. A hold on a session put out of sight would be a hold on nothing a
    /// person can see.
    pub archived: bool,
}

/// What a job's row reads when a daemon stopped under it: its process died with the daemon, so no
/// state word of its own is ever coming. A fact, not an absence - the row is the whole of what is
/// known, and what it says is that this job will never report.
pub const LOST_AT_RESTART: &str = "lost at restart";

/// One job's row as the store keeps it: the durable half of the process table, which dies with
/// the daemon. A job is on disk from the moment it is backgrounded and its settlement updates
/// that one row, so `running` means the daemon was watching when it died, not that it runs now.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobRecord {
    /// The handle `bash background: true` handed back, and the one `job_list` prints.
    pub handle: String,
    /// What was run, verbatim - the row the model asked for and the operator reads.
    pub command: String,
    /// Who backgrounded it, in the listing's own phrase. Empty means not recorded here, which is
    /// why a write that does not know it does not overwrite it: see [`Store::put_job`].
    pub how: String,
    /// The listing's own word for how it ended, or `running` while it has not.
    pub state: String,
    /// Bytes produced, all streams together.
    pub produced: u64,
    /// Wall time from spawn to settlement.
    pub elapsed_ms: u64,
    /// Where its output went, when that was not this daemon's window.
    pub redirect: Option<String>,
}

/// What kind of merge an entry is, out of a closed set: the queue's priority. A closed set and
/// not a free integer, because `3`, `high` and `urgent` are three populations that each look
/// like an answer. Two rungs; an urgent entry jumps subagent work, and ties break by age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergePriority {
    /// The operator's entry. It jumps every subagent entry, whatever the age.
    Urgent,
    /// A subagent's entry. It waits behind an operator's urgent entry and ahead of
    /// nothing else; inside the rung it is oldest-first.
    Subagent,
}

impl MergePriority {
    /// Every priority, in the order the queue climbs: the one list, the one answer. `ALL[0]` is
    /// the highest and the queue sorts by position in it, so a rung outside this list is
    /// reachable by none.
    pub const ALL: [MergePriority; 2] = [MergePriority::Urgent, MergePriority::Subagent];

    /// The queue's rank: lower is taken first. A priority nobody recorded reads as the
    /// lowest rung rather than the highest, because a row that jumps the queue on the
    /// strength of a missing field is a row the queue cannot vouch for.
    pub fn rank(self) -> usize {
        Self::ALL
            .iter()
            .position(|p| *p == self)
            .unwrap_or(Self::ALL.len())
    }

    /// The rung a stored word names, if it names one.
    pub fn parse(stored: &str) -> Option<MergePriority> {
        Self::ALL.into_iter().find(|p| p.as_str() == stored)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MergePriority::Urgent => "urgent",
            MergePriority::Subagent => "subagent",
        }
    }
}

/// One step of the gate, as the landing ran it: one row per command `main`'s `AGENTS.md`
/// declared. A landing that records only `failed` can only ever draw `failed`, and the drawing
/// is the point. The rows live on the merge row and on the target's health row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MergeGateStep {
    /// The command as `main`'s `AGENTS.md` spells it: the step's identity, and the string a person
    /// would paste into a shell to reproduce the row. Empty for exactly one row, the `NoGate`
    /// one, where there was no command to run.
    pub command: String,
    /// What became of it, out of [`MergeGateOutcome`]'s closed set.
    pub outcome: MergeGateOutcome,
    /// What the step wrote, bounded by the gate's excerpt: the failing target first, then its
    /// first failing test and panic, then as much of the end as the cap allows. Empty on a step
    /// that never ran, which `not_run` says rather than an empty output.
    pub output: String,
    /// When the step started, Unix ms. `0` on a step that never ran.
    pub started_ms: u64,
    /// How long it took, ms. `0` on a step that never ran, and a real `0` for a command that
    /// took under a millisecond - the outcome is what tells the two apart, not this number.
    pub elapsed_ms: u64,
}

/// What became of one gate step, as a closed set: ran green, ran red, never reached because an
/// earlier step was red, or the one row a repository with no gate records. The last is a
/// variant because an empty checklist reads as *all steps passed*, which is the lie here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeGateOutcome {
    /// It ran, and it was green.
    Passed,
    /// It ran, and it was red. Its `output` is the tail that says why.
    Failed,
    /// An earlier step was red, so the gate stopped before this one. Not `passed`: a step
    /// that did not run is not a step that was green, and drawing the two the same way is how a
    /// gate that stopped at the first failure comes to look like a gate that ran everything.
    NotRun,
    /// The repository's `main` declares no gate at all: one row, an empty `command` and the
    /// queue's own sentence in `output`. A row and not an empty list, because the empty list is
    /// the row's word for *the gate has not run on this entry*.
    NoGate,
    /// It was still running at the gate's deadline and was killed with its whole process
    /// group (thirty minutes, then `timed out` - an outcome of its own).
    TimedOut,
    /// It was killed before it finished, because the daemon was stopping or lost the lease, or
    /// because the kernel killed it at the gate's memory cap (its `output` ends saying so, with
    /// the peak). It judged nothing.
    Killed,
}

/// What one row's words may cost, in bytes: a guard for the store's `todos_json` blob, which every
/// write rewrites whole, and for the rendered list that rides each `todo_write` answer. Not a UI
/// rule - the pane cuts a row at the terminal's width - and a row under it is stored as written.
pub const TODO_ROW_MAX_BYTES: usize = 4 * 1024;

/// The other half of the pair above: a board is a plan, and more rows than this is a runaway
/// write rather than a plan anybody reads. Bounds the OPEN rows - pending and in_progress - a
/// board holds; completed rows never leave the board, so a cap over every row would wedge a
/// busy session out with no move that clears it.
pub const TODO_ROWS_MAX: usize = 256;

/// The separator between a row's title and its detail. The board has no second field and needs
/// none: `content` is the row's one key, since a need names a row by its exact text, so the
/// detail rides after this separator and the pane draws it after the title.
pub const TODO_DETAIL_SEP: &str = " — ";

/// A row's TITLE: the words before [`TODO_DETAIL_SEP`], or the whole row. One function rather than a
/// rule each reader spells, because every reader must split the row in the same place. A newline is
/// NOT a separator: the pane flattens it, so a second line is not a body the row has.
pub fn todo_title(content: &str) -> &str {
    content
        .split_once(TODO_DETAIL_SEP)
        .map(|(title, _)| title)
        .unwrap_or(content)
        .trim()
}

/// The rows that wait on the OPERATOR right now: every open row with a [`TodoNeed::Operator`]
/// edge and the question it asks, in board order. One reading for every door that has to be
/// loud about it, so a row cannot wait on one screen and not another.
pub fn operator_asks(todos: &[TodoItem]) -> Vec<(&TodoItem, &str, &[String])> {
    let mut out = Vec::new();
    for row in todos {
        if matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled) {
            continue;
        }
        for need in &row.needs {
            if let TodoNeed::Operator { question, options } = need {
                out.push((row, question.as_str(), options.as_slice()));
            }
        }
    }
    out
}

/// One line of a session's todo list, as the model wrote it: mutable session metadata, the
/// `set_title` class rather than append-only. The whole list is sent on every write and it is
/// an UPSERT, and a row left out is NOT removed: only the operator deletes rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    /// Who put it on the board. There is ONE list and the two authors share it, so this field is
    /// the whole of the difference between them. `serde(default)` and `Model`, so every list
    /// already in a store reads back as the model's, which is what it was.
    #[serde(default)]
    pub by: TodoBy,
    /// What this row is WAITING FOR: the condition that makes it due, EVALUATED and not observed
    /// so a firing survives a restart. An unresolvable condition must never read as met. `None`
    /// is the ordinary row, a thing to do rather than a thing to do when.
    #[serde(default)]
    pub when: Option<TodoCondition>,
    /// The rows this one waits for: the plan's edges, and why the idle check asks for a READY
    /// SET rather than the head of the list. A need that resolves to nothing, or to two, leaves
    /// the row BLOCKED and is SAID to be, because a silent edge makes the graph a lie.
    #[serde(default)]
    pub needs: Vec<TodoNeed>,
    /// How much the row matters: [`TODO_PRIORITY_URGENT`] is the top, [`TODO_PRIORITY_LOW`] the
    /// bottom, and `None` is the ordinary row. `serde(default)` for the same reason `by` is: the
    /// list is one JSON blob per board, so a row written before this key exists needs no migration.
    /// It reads back as the plain row it always was, and a board written by a build that knows the
    /// key survives a downgrade with the word kept in the blob and unread. Unset is skipped on the
    /// way out, so a board of ordinary rows is the same blob, byte for byte, as the one every build
    /// before this wrote and read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// The SEAT that raised this row on a board which is not its own (`cc@rano`). `by` says
    /// operator, model, queue or a peer, which on a shared seat board does not say WHICH seat
    /// asked for the work; this is that word, and `None` - left out of the blob - is the board's
    /// own author.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
}

/// The top of the priority scale, and the wire's copy in `sessionlog::event`: the two crates keep
/// one each for the reason `TODO_ROW_MAX_BYTES` does, and a row must read the same on both sides.
pub const TODO_PRIORITY_URGENT: u8 = 0;

/// The bottom of the scale. The bound a value is refused at is the `todo` tool's to say; the store
/// keeps what it was given, so a newer writer's number is not a reason to drop the row.
pub const TODO_PRIORITY_LOW: u8 = 3;

/// What a row waits on: one entry of [`TodoItem::needs`], one edge of the plan's DAG. A tagged
/// kind like [`TodoCondition`], for its reason: an edge nobody can evaluate must never read as
/// met, and a kind can be added without a new field on every row. The name is the row's WORDS.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoNeed {
    /// Another row on this board, named by its own exact `content`, the way
    /// `set_operator_states` quotes one back. A name matching none or two is unresolvable: the
    /// row is blocked and the check names the need it could not place, rather than a guess.
    Row { content: String },
    /// A CHILD session, by its session id: a row that is a dispatch waits on a session's
    /// completion, which makes a parent's row silent because it is not ready. The id is the
    /// handle `task` handed back, in full; whether it runs is the daemon's fact, handed in.
    Child { id: String },
    /// A background JOB, by the handle `bash background: true` prints: the row cannot start until
    /// that job ends, and while it runs the check is silent. The distinction from a `when` is
    /// the whole of why this exists: the two read one handle and mean opposite things.
    Job { handle: String },
    /// A PROCESS on this host, by pid AND the start time `/proc/<pid>/stat` gave it: a row that
    /// waits on a command started outside the job bookkeeping - a gate somebody ran by hand. The
    /// start time is what makes it exact: a number alone would be a different process after reuse.
    Pid {
        #[serde(default)]
        pid: u32,
        #[serde(default)]
        start: u64,
    },
    /// A MONITOR, by the name it was armed under: the row cannot start until it ends, fires,
    /// expires or is retired. While it watches the check is silent, because its firing wakes the
    /// session by itself. A name that is not watching is a monitor that ended.
    Monitor { name: String },
    /// A ROOM ITEM the holder has on its board, so the reminder arrives through the idle check and
    /// needs no model call. `working` is the whole of quiet-or-loud and it is on the ROW, because
    /// the daemon that wrote it is the one that asked the room. The number is the item's id.
    Room { item: u64, working: bool },
    /// The OPERATOR, asked a question: the row cannot start until a person answers it. An edge and
    /// not words appended to the row, because the answer has to arrive as the reply the row
    /// carries and unblock it.
    Operator {
        question: String,
        options: Vec<String>,
    },
    /// Something outside this machine's bookkeeping (a forge review, a deploy) that no snapshot can
    /// watch. The check is quiet for a bounded time from `since_ms`, wall-clock so a restart keeps the
    /// window; a wait without one is past its window.
    External {
        #[serde(default)]
        what: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_ms: Option<u64>,
    },
    /// Another BOARD's row: an external seat's (`cc@<folder>`) or another session's of this project,
    /// by that board's name and the row's exact words. The wait sweep frees it the moment the row is
    /// completed, and also when it is struck off or no longer on that board - a board is replaced
    /// whole, so a row that is gone is a row somebody dropped.
    Todo { seat: String, content: String },
    /// A row of the MERGE QUEUE, by the id `queue enqueue` answered (`m-…`): this row cannot start
    /// until that branch has landed. Landed - including a landing found on origin after a failed
    /// push - COMPLETES this todo and says so once; a row that ended without landing (failed,
    /// timed out, conflict, withdrawn) frees the wait and leaves the todo open, with the reason.
    Queue { id: String },
    /// An [`TodoNeed::Operator`] edge that was answered: always met, the reply kept on the row.
    /// `ask` is the room's id when a peer replied, which a settle matches on; `default` so edges
    /// written before asks existed still read back.
    Answered {
        question: String,
        reply: String,
        #[serde(default)]
        ask: Option<u64>,
    },
    /// A question to another session, carried by the room as ask `ask`: the edge is A's side of
    /// an ask, and only the room settles it. `of` is the target's handle and `room` the room it
    /// was asked in, so the row says who is being waited on without asking the room again.
    Ask {
        ask: u64,
        of: String,
        room: String,
        question: String,
    },
    /// The other side: the ask `ask` somebody made of THIS session, waiting for its answer. Met,
    /// always - the asker waits, not this board - and it is the room pass's key for its own row,
    /// the way [`TodoNeed::Room`] keys a reminder row.
    Owed { ask: u64 },
    /// A START queued at the box's placement service, by its hold (`p-…`). Only the bridge writes
    /// it; the wait comes off when the hold is placed or ends, saying which.
    Placement {
        id: String,
        #[serde(default)]
        door: String,
        #[serde(default)]
        host: String,
        #[serde(default)]
        position: usize,
    },
    /// A kind this build does not know: a need written by a newer build. It is a variant because
    /// the alternative is worse - a resumed session's board would lose the row - and a need
    /// nobody can evaluate must never read as met.
    #[serde(other)]
    Unknown,
}

/// What a row waits on: see [`TodoItem::when`] for what evaluating one means. Internally tagged,
/// so the wire is self-describing, a new kind is a variant rather than a new field, and a reader
/// can tell *a condition I do not know* from *no condition at all*.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoCondition {
    /// Due when this job is no longer running: the handle `bash background: true` and `task` hand
    /// back. Absence is the condition, which is what survives a restart: a handle this session
    /// knows nothing about reads as gone, not as not yet.
    Job { handle: String },
}

/// Who authored a todo. Three authors, and the third is a STRING (`Parent <session-id>`), which is
/// how a parent writes on a child's board without a second kind of author.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TodoBy {
    /// The model wrote it with the `todo` tool.
    #[default]
    Model,
    /// The operator wrote it in the pane. It is the same list, the same statuses and the same
    /// tool - the model can mark the operator's item done, and the nag in `harness.rs` picks it up
    /// like any other, because it reads the board and the board no longer cares who wrote a row.
    Operator,
    /// A PARENT session wrote it on a CHILD's board: the author is `Parent <full parent session
    /// id>`, built by [`TodoBy::parent_of`] and never taken from a tool call, because the daemon
    /// knows which session is calling.
    Parent(String),
    /// The merge queue wrote it on the GATEKEEPER SESSION's board: the fourth author, and not a
    /// session at all. Its rows on a session's board are the operator's queue seen as work, so one
    /// queue is not a second board.
    Queue,
    /// An agent head driving the session wrote it: the bare handle (`cc@rano`), stored on the wire
    /// as `Peer <handle>`. Never the model's plan and never the operator's words.
    Peer(String),
}

impl TodoBy {
    /// The author string for a parent's row: `Parent <session-id>`, verbatim and in full.
    pub fn parent_of(session_id: &str) -> TodoBy {
        TodoBy::Parent(format!("Parent {session_id}"))
    }
}

impl serde::Serialize for TodoBy {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            TodoBy::Model => s.serialize_str("model"),
            TodoBy::Operator => s.serialize_str("operator"),
            // The variant CARRIES the author string, so the wire form is the string itself.
            TodoBy::Parent(author) => s.serialize_str(author),
            TodoBy::Queue => s.serialize_str("queue"),
            TodoBy::Peer(handle) => s.serialize_str(&format!("Peer {handle}")),
        }
    }
}

impl<'de> serde::Deserialize<'de> for TodoBy {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<TodoBy, D::Error> {
        let word = String::deserialize(d)?;
        match word.as_str() {
            "model" => Ok(TodoBy::Model),
            "operator" => Ok(TodoBy::Operator),
            "queue" => Ok(TodoBy::Queue),
            // `Parent …` is the one open spelling, and the prefix is the author's own marker:
            // anything else is a word this reader does not know, refused by name rather than
            // read as the model's the way a catch-all would.
            other if other.starts_with("Parent ") => Ok(TodoBy::Parent(other.to_string())),
            other if other.starts_with("Peer ") => Ok(TodoBy::Peer(other["Peer ".len()..].into())),
            other => Err(serde::de::Error::custom(format!(
                "`{other}` is not a todo author: model, operator, queue, `Parent <session-id>` \
                 or `Peer <handle>`"
            ))),
        }
    }
}

/// A todo's state. Serde as the lower-case words, so a stored list reads the
/// same in `sqlite3` as it does here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    /// Set aside by the OPERATOR: the row persists and stops asking, with a counter they can see. A
    /// fourth word rather than a quieter spelling of one of the three, because the state has to be
    /// reversible: lifting it hands the same question back.
    Postponed,
    /// Struck off by the OPERATOR, and the row STAYS: only the operator deletes rows, and everything
    /// that was ever created stays in history, so a struck-off row is a word and not a removal.
    Cancelled,
}

/// What a stable prefix was rendered from and by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StablePrefixMeta {
    pub dialect_sha: String,
    pub vocab_source: String,
    pub n_tokens: u32,
}

/// Everything needed to rebuild a ledger and a transcript after a restart.
#[derive(Debug, Clone)]
pub struct LoadedTranscript {
    pub transcript_id: String,
    pub session_id: String,
    pub parent_transcript_id: Option<String>,
    pub forked_at_seq: Option<u32>,
    pub stable_prefix_id: String,
    pub prefix_tokens: Vec<TokenId>,
    pub h_init: [u8; 32],
    /// Item, its ledger row, and its tokens -- in `seq` order.
    pub items: Vec<(TranscriptItem, LedgerRow, Vec<TokenId>)>,
}

impl LoadedTranscript {
    /// The `(row, tokens)` pairs `TokenLedger::restore` wants.
    pub fn ledger_input(&self) -> Vec<(LedgerRow, Vec<TokenId>)> {
        self.items
            .iter()
            .map(|(_, row, toks)| (row.clone(), toks.clone()))
            .collect()
    }
}

/// The one connection this process holds to a store file, and everything that reaches it: a
/// `Store` is a handle onto this, and [`Store::open`] hands every caller the same one. It is a
/// `Mutex` because `Connection` is `Send` and not `Sync`, so two threads need a lock.
struct Shared {
    /// `ManuallyDrop`, so the close is OURS and its failure can be said: `rusqlite`'s own `Drop`
    /// calls `sqlite3_close` and discards the answer, and `SQLITE_BUSY` then leaves the connection
    /// and its descriptors open with nobody told.
    conn: std::sync::Mutex<std::mem::ManuallyDrop<Connection>>,
    /// Where this store lives, so a second caller can be handed this connection instead of
    /// opening a new one - see [`Store::path`]. `None` for `open_in_memory`, which is a store
    /// with no file to reach and so nothing to share.
    path: Option<std::path::PathBuf>,
    /// `(device, inode)` of the file this connection is open on. A store file removed and
    /// written again at the same path is a DIFFERENT store, and a caller that opens that path
    /// must not be handed the connection to the one that is gone.
    file: Option<(u64, u64)>,
    /// The store is written by a build newer than this one, and this build opened it
    /// anyway - see [`floor`]. A `Mutex` rather than the `Cell` this was: a `Shared` is
    /// reached from every thread in the daemon, and a `Cell` is not `Sync`.
    newer: std::sync::Mutex<Option<NewerStore>>,
}

/// One file's answer to [`Store::checkpoint_truncate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpointed {
    pub path: std::path::PathBuf,
    /// A reader held the journal, so it was not truncated.
    pub busy: bool,
    /// The journal's size after the checkpoint.
    pub wal_bytes: u64,
}

pub struct Store {
    /// `shared.db` of a split set, or the one file of a single-file store.
    shared: std::sync::Arc<Shared>,
    /// The set's second file. `None` on a single-file store, where every table resolves to
    /// `shared` and [`split::place_of`] decides nothing; `Some(None)` on a set whose project file
    /// is not there, which is the listing a renamed-away project must still answer.
    project: Option<Option<std::sync::Arc<Shared>>>,
    /// A set's project key: what a session row created through this handle records as `project`,
    /// so a reader finds the file its history is in. `None` on a single-file store.
    key: Option<String>,
}

/// The process's store lock, held: what [`Store::connection`] answers and what every method takes
/// for one statement or transaction. A newtype rather than the guard, so a caller reaches a
/// `Connection` in one `Deref` step.
pub struct Conn<'a>(std::sync::MutexGuard<'a, std::mem::ManuallyDrop<Connection>>);

impl std::ops::Deref for Conn<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0
    }
}

/// How many connections to a store file this process holds open: [`Store::live`]'s counter, and a
/// daemon's own question - does this grow with the number of sessions? Process-wide because one
/// file is one connection.
static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The connection goes with the last handle, and the close is this impl's: see the field's doc
/// for the `SQLITE_BUSY` `rusqlite` swallows. A close that fails is said on stderr, because
/// there is no caller to return it to.
impl Drop for Shared {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: the connection is initialised in `Shared::new` and nothing else takes it; this
        // is the one place it is moved out, and the struct is being dropped so it is not read
        // again. The lock is taken so a close never races a statement on another thread.
        let conn = {
            let mut held = lock_shared(&self.conn);
            unsafe { std::mem::ManuallyDrop::take(&mut *held) }
        };
        if let Err((_conn, e)) = conn.close() {
            eprintln!(
                "store: the connection to {} did not close ({e}) — a statement was still open, so \
                 its descriptors are held until this process exits",
                self.path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "an in-memory store".into())
            );
        }
    }
}

impl Shared {
    /// The connection, held for as long as the guard lives: the one place this process's access is
    /// serialised. A poisoned lock is a thread that panicked inside a statement, and SQLite's own
    /// state is fine because that statement was rolled back.
    fn conn(&self) -> std::sync::MutexGuard<'_, std::mem::ManuallyDrop<Connection>> {
        lock_shared(&self.conn)
    }

    /// Is the file this connection is open on still the file at this path? See [`Shared::file`].
    /// A path that cannot be stat'ed, or one that did not exist when the connection was made, says
    /// nothing - and refusing to share over that would open a second connection on every call.
    fn still_the_same_file(&self) -> bool {
        match (self.file, self.path.as_deref().and_then(file_id)) {
            (Some(open), Some(now)) => open == now,
            _ => true,
        }
    }
}

/// The lock, taken without minding a poison - see [`Shared::conn`] for why a poisoned lock is
/// taken back rather than propagated.
fn lock_shared(
    conn: &std::sync::Mutex<std::mem::ManuallyDrop<Connection>>,
) -> std::sync::MutexGuard<'_, std::mem::ManuallyDrop<Connection>> {
    // Timed only when the lock is taken: the uncontended path costs one `try_lock`.
    match conn.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let t = std::time::Instant::now();
            let g = conn.lock().unwrap_or_else(|e| e.into_inner());
            busy::queued(t.elapsed());
            g
        }
    }
}

/// One store file's slot in [`shared_stores`]. Its own lock is held across an open of that file,
/// so a second opener waits for the first one's connection. A `Weak`: the connection lives
/// exactly as long as something holds a `Store` for it.
type StoreSlot = std::sync::Arc<std::sync::Mutex<std::sync::Weak<Shared>>>;

/// Every store file this process has opened, by canonical path. Held only to find or add a slot,
/// never across an open, so a slow open of one file does not hold up opens of the others.
fn shared_stores()
-> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, StoreSlot>> {
    static OPEN: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, StoreSlot>>,
    > = std::sync::OnceLock::new();
    OPEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// The key a store file is shared under - the path with its directory resolved, so two
/// spellings of one file (`./x/sessions.db` and `x/sessions.db`) meet. The FILE itself is not
/// canonicalised: on the first open it does not exist yet.
fn canonical_key(path: &Path) -> std::path::PathBuf {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match (std::fs::canonicalize(parent), path.file_name()) {
        (Ok(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    }
}

/// `(device, inode)` of `path`, or `None` when there is no such file to ask about.
fn file_id(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// One row of a page: its `seq`, id, kind, JSON and when it was written - the five facts a head
/// draws a paged row from. A named type so the page's shape is said once.
pub type RowJson = (u32, String, String, String, u64);

/// The session list's one SELECT, with an optional `WHERE` appended. A free function so a test
/// can ask SQLite for its plan.
pub(crate) fn sessions_sql(filter: &str) -> String {
    format!(
        "SELECT s.id, s.title, s.model_id, s.dialect_sha, s.workspace_root, s.owner,
                    s.created_at,
                    (SELECT t.id FROM transcript t
                      WHERE t.session_id = s.id
                      ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1),
                    (SELECT COALESCE(MAX(i.seq) + 1, 0) FROM transcript_item i
                      WHERE i.transcript_id = (SELECT t.id FROM transcript t
                          WHERE t.session_id = s.id
                          ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1)),
                    (SELECT MAX((SELECT i.created_at FROM transcript_item i
                                  WHERE i.transcript_id = t.id
                                  ORDER BY i.seq DESC LIMIT 1))
                       FROM transcript t WHERE t.session_id = s.id),
                    s.role,
                    s.parent_session_id,
                    s.context_tokens,
                    s.context_cached,
                    s.context_ledger,
                    s.provider_choice,
                    s.context_window,
                    s.auto_compact_resident,
                    s.auto_compact_after,
                    (SELECT i.item_json FROM transcript_item i
                      WHERE i.transcript_id = (SELECT t.id FROM transcript t
                          WHERE t.session_id = s.id
                          ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1)
                        AND i.kind <> 'offer'
                      ORDER BY i.seq DESC LIMIT 1),
                    s.prefix_fingerprint,
                    s.nags_paused_until,
                    s.lives_on,
                    s.moved_ms,
                    s.origin,
                    s.archived_ms,
                    s.archived_reason,
                    s.workspace_canon
               FROM session s{filter}"
    )
}

/// One session's four history columns - current transcript, row count, last activity and last
/// item - read from the file that holds its transcript, by the session id. A set fills them from
/// each row's OWN project file, so a resume and `--continue` see the rows the index cannot.
///
/// Written as a batch because a listing of a daemon's whole store is one call with one id per
/// session: the per-row spelling was one prepared statement and one round trip per session, all of
/// them inside one retry and holding the store's single connection - the lock every other thread in
/// the daemon queues on. [`HISTORY_BATCH`] ids per statement, and `at` is the caller's index into
/// its own rows, so nothing searches for an id afterwards.
pub(crate) fn history_batch_sql(n: usize) -> String {
    let mut values = String::new();
    for i in 0..n.max(1) {
        if i > 0 {
            values.push_str("\nUNION ALL ");
        }
        values.push_str(&format!(
            "SELECT ?{} AS at, ?{} AS id",
            2 * i + 1,
            2 * i + 2
        ));
    }
    format!(
        "SELECT q.at,
        (SELECT t.id FROM transcript t
          WHERE t.session_id = q.id
          ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1),
        (SELECT COALESCE(MAX(i.seq) + 1, 0) FROM transcript_item i
          WHERE i.transcript_id = (SELECT t.id FROM transcript t
              WHERE t.session_id = q.id
              ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1)),
        (SELECT MAX((SELECT i.created_at FROM transcript_item i
                      WHERE i.transcript_id = t.id
                      ORDER BY i.seq DESC LIMIT 1))
           FROM transcript t WHERE t.session_id = q.id),
        (SELECT i.item_json FROM transcript_item i
          WHERE i.transcript_id = (SELECT t.id FROM transcript t
              WHERE t.session_id = q.id
              ORDER BY t.created_at DESC, t.rowid DESC LIMIT 1)
            AND i.kind <> 'offer'
          ORDER BY i.seq DESC LIMIT 1)
        FROM ({values}) q"
    )
}

/// One row a batched history read answered: the caller's index, then the four columns
/// [`history_batch_sql`] names - current transcript, row count, last activity, last item.
type HistoryRead = (usize, Option<String>, i64, Option<i64>, Option<String>);

/// The most ids one [`history_batch_sql`] statement asks about. SQLite's own bound is 32,766
/// variables, and a page this size keeps the statement short enough to prepare cheaply while
/// covering a store of hundreds of sessions in a handful of statements.
pub(crate) const HISTORY_BATCH: usize = 256;

/// The session list for a split set: same columns and order, with the four transcript columns
/// `NULL`/`0` because the index cannot read a project file, and `project` last - the key of the
/// file [`history_batch_sql`] fills them from. Appended like every column before it, because the row is
/// read BY POSITION.
pub(crate) fn sessions_index_sql(filter: &str) -> String {
    format!(
        "SELECT s.id, s.title, s.model_id, s.dialect_sha, s.workspace_root, s.owner,
                    s.created_at,
                    NULL,
                    0,
                    NULL,
                    s.role,
                    s.parent_session_id,
                    s.context_tokens,
                    s.context_cached,
                    s.context_ledger,
                    s.provider_choice,
                    s.context_window,
                    s.auto_compact_resident,
                    s.auto_compact_after,
                    NULL,
                    s.prefix_fingerprint,
                    s.nags_paused_until,
                    s.lives_on,
                    s.moved_ms,
                    s.origin,
                    s.archived_ms,
                    s.archived_reason,
                    s.project,
                    s.workspace_canon
               FROM session s{filter}"
    )
}

/// One row of a listing, read BY POSITION - the one place the 27 columns are spelled, so a
/// column appended to [`sessions_sql`] or [`sessions_index_sql`] is appended here and nowhere
/// else.
fn stored_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredSession> {
    let created_ms: i64 = r.get(6)?;
    let last: Option<i64> = r.get(9)?;
    Ok(StoredSession {
        id: r.get(0)?,
        title: r.get(1)?,
        model_id: r.get(2)?,
        dialect_sha: r.get(3)?,
        workspace_root: r.get(4)?,
        owner: r.get(5)?,
        created_ms,
        transcript_id: r.get(7)?,
        items: r.get::<_, i64>(8)? as u32,
        last_activity_ms: last.unwrap_or(created_ms),
        role: r.get(10)?,
        parent_session_id: r.get(11)?,
        context_tokens: r.get::<_, Option<i64>>(12)?.map(|v| v as u64),
        context_cached: r.get::<_, Option<i64>>(13)?.map(|v| v as u64),
        context_ledger: r.get::<_, Option<i64>>(14)?.map(|v| v as u64),
        provider_choice: r.get(15)?,
        context_window: r.get::<_, Option<i64>>(16)?.map(|v| v as u64),
        auto_compact_stood_down: match (r.get::<_, Option<i64>>(17)?, r.get::<_, Option<i64>>(18)?)
        {
            // Half a pair is a store this file never wrote; reading it as
            // `Some` would invent the other number, so it reads as no pair.
            (Some(resident), Some(after)) => Some((resident as u64, after as u64)),
            _ => None,
        },
        // Index 19, after the stood-down pair at 17 and 18. This list is read BY POSITION and
        // both changes appended to it; the pair comes first because it is the older change.
        last_item: r
            .get::<_, Option<String>>(19)?
            .and_then(|j| letibot_transcript::tolerant::row_from_json(&j).ok()),
        // Index 20, appended for the same reason 19 was. The list is read BY
        // POSITION and this is the newest fact on the row; the fingerprint goes
        // last so nothing above it shifts.
        prefix_fingerprint: r.get(20)?,
        // Index 21, appended last for the reason 20 was.
        nags_paused_until: r.get(21)?,
        // Index 22 and 23, the two columns a migration writes. Appended
        // for the reason every index above was: the list is read BY POSITION.
        lives_on: r.get(22)?,
        moved_ms: r.get(23)?,
        // Index 24, appended for the reason 22 and 23 were, and read as a string because the
        // vocabulary is `letibot_sessionlog::SessionOrigin`'s and this crate does not depend
        // on it. A value this build does not know reads as unknown.
        origin: r.get(24)?,
        // Index 25 and 26, the archive. Appended for the reason every index above
        // was: the list is read BY POSITION. Index 27, the project key, is read by
        // `sessions_matching` alone - it says which file filled these four columns.
        archived_ms: r.get(25)?,
        archived_reason: r.get(26)?,
        // Read by NAME, not position: the two listings put it at different indexes (a split set's
        // row carries the project key at 27 and this at 28), and a name costs one lookup per row
        // that neither shape can get wrong.
        workspace_canon: r.get("workspace_canon")?,
    })
}

/// Fill `rows` from one project file, by [`history_batch_sql`]: a session the file has no transcript
/// for keeps what the index said. One statement per [`HISTORY_BATCH`] ids, so a listing of a whole
/// store is a handful of queries rather than one per session.
fn history_into(conn: &Connection, rows: &mut [StoredSession], idxs: &[usize]) -> Result<()> {
    busy::retry_store(|| {
        for chunk in idxs.chunks(HISTORY_BATCH) {
            let mut hist = conn.prepare_cached(&history_batch_sql(chunk.len()))?;
            // Owned first, then borrowed: the rows are written below, and a query that borrowed
            // their ids would hold the slice while it does.
            let ids: Vec<String> = chunk.iter().map(|&at| rows[at].id.clone()).collect();
            let ats: Vec<i64> = chunk.iter().map(|&at| at as i64).collect();
            let mut args: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() * 2);
            for (at, id) in ats.iter().zip(&ids) {
                args.push(at);
                args.push(id);
            }
            let mut st = hist.query(args.as_slice())?;
            // Collected before anything is written: the statement borrows the connection.
            let mut got: Vec<HistoryRead> = Vec::new();
            while let Some(r) = st.next()? {
                got.push((
                    r.get::<_, i64>(0)? as usize,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ));
            }
            drop(st);
            for (at, tid, items, last, item) in got {
                if tid.is_none() {
                    continue;
                }
                let Some(row) = rows.get_mut(at) else {
                    continue;
                };
                row.transcript_id = tid;
                row.items = items as u32;
                row.last_activity_ms = last.unwrap_or(row.created_ms);
                row.last_item =
                    item.and_then(|j| letibot_transcript::tolerant::row_from_json(&j).ok());
            }
        }
        Ok(())
    })
}

/// Does this file hold a history at all? The shared file of a finished split set holds none, and
/// only a directory mid-carve keeps the old `sessions.db`'s project tables under that name.
fn holds_history(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'transcript'",
        [],
        |r| r.get::<_, i64>(0),
    )? > 0)
}

/// The table a statement is about, from its own text: the word after `INSERT [OR x] INTO`,
/// `UPDATE` or `DELETE FROM`. `None` for a statement naming no table (`PRAGMA`, `BEGIN`), which
/// then takes the first file - a single-file store has everything there anyway.
fn table_in(sql: &str) -> Option<String> {
    let mut words = sql.split_whitespace();
    let head = words.next()?.to_ascii_uppercase();
    let rest: Vec<&str> = words.collect();
    let name = match head.as_str() {
        "INSERT" | "REPLACE" => {
            let at = rest.iter().position(|w| w.eq_ignore_ascii_case("into"))?;
            *rest.get(at + 1)?
        }
        "UPDATE" => *rest.first()?,
        "DELETE" => {
            let at = rest.iter().position(|w| w.eq_ignore_ascii_case("from"))?;
            *rest.get(at + 1)?
        }
        _ => return None,
    };
    Some(
        name.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .to_string(),
    )
}

/// The pragmas and the busy handler every connection to a store file takes: WAL so readers and the
/// writer run at once, the handler that sleeps and counts the lock wait, and `FULL` because this
/// file is the only copy of the tokens - a lost commit is a lost turn.
pub(crate) fn pragmas(conn: &Connection) -> Result<()> {
    conn.busy_handler(Some(busy::on_busy))?;
    busy::retry_sql(|| conn.pragma_update(None, "journal_mode", "WAL"))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

impl Store {
    /// `queue_mute` joined the modes batch after v27 without a version of its own, so a store past
    /// v27 may lack it. Added only where its sibling `project_mode` is: a split set's project file
    /// holds neither.
    fn repair_queue_mute(&self) -> Result<()> {
        let conn = self.conn();
        let has = |t: &str| -> Result<bool> {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [t],
                |r| r.get::<_, i64>(0),
            )? > 0)
        };
        if !has("project_mode")? || has("queue_mute")? {
            return Ok(());
        }
        for stmt in modes::MODES_SQL.split(';') {
            if stmt.contains("EXISTS queue_mute") {
                conn.execute_batch(stmt)?;
            }
        }
        Ok(())
    }

    /// The process's one connection to this store file: SQLite caches a descriptor per inode inside
    /// the process and releases it only when the last connection closes, so a connection per caller
    /// is a descriptor leak wearing a pool's clothes.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_sharing(path, true, None)
    }

    /// [`Store::open`] for ONE file of a split set, told which file it is: what a fresh file is
    /// built from and what an arm may touch both follow from it. Crate-visible, because the split
    /// is the only caller that knows, and a single file holds every table.
    pub(crate) fn open_file(path: &Path, file: split::StoreFile) -> Result<Self> {
        Self::open_sharing(path, true, Some(file))
    }

    /// A split set's one handle over `shared.db` and `projects/<key>.db` under `dir`, created if
    /// missing, routing every call by [`split::place_of`] so no caller has to know. See
    /// [`Store::write_tx_at`] for a body that writes both.
    pub fn open_set(dir: &Path, key: &str) -> Result<Self> {
        letibot_paths::refuse_the_default_store(dir);
        split::open_handle(dir, key, true)
    }

    /// [`Store::open_set`] for a caller that must not create anything: a listing, or a question
    /// about a session. A file that is not there is not opened, and a data directory with no
    /// `shared.db` is refused by [`split::refuse_unsplit`]. Not `refuse_the_default_store`: this
    /// door creates no row, and a listing of the operator's own store is a thing to ask for.
    pub fn open_set_existing(dir: &Path, key: &str) -> Result<Self> {
        split::open_handle(dir, key, false)
    }

    /// [`Store::open_set_existing`] read-only: for a reader of a store a daemon writes.
    pub fn open_set_reader(dir: &Path, key: &str) -> Result<Self> {
        split::open_reader_handle(dir, key)
    }

    /// A connection of its own to a store file, never shared - for the tests that measure two
    /// connections to one file (WAL, `BEGIN IMMEDIATE`, the busy handler). Production code wants
    /// [`Store::open`]: a second connection here is a descriptor the process cannot give back.
    pub fn open_private(path: &Path) -> Result<Self> {
        Self::open_sharing(path, false, None)
    }

    /// Another folder's project file, for the corpus sweep only (§ The corpus, `docs/store-split.md`):
    /// no write lock, no migration and no file created, so a question cannot stall the daemon that
    /// writes it. Not `open`: that door migrates, and migrating somebody else's file is a write.
    pub fn open_reader(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Not `pragmas`: `journal_mode = WAL` is not a no-op on a file this one may not write.
        conn.busy_handler(Some(busy::on_busy))?;
        let store = Store {
            shared: std::sync::Arc::new(Shared {
                conn: std::sync::Mutex::new(std::mem::ManuallyDrop::new(conn)),
                file: file_id(path),
                path: Some(path.to_path_buf()),
                newer: std::sync::Mutex::new(None),
            }),
            project: None,
            key: None,
        };
        LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(store)
    }

    fn open_sharing(path: &Path, share: bool, file: Option<split::StoreFile>) -> Result<Self> {
        letibot_paths::refuse_the_default_store(path);
        split::refuse_creating_beside_legacy(path)?;
        if !share {
            return Self::from_connection(Connection::open(path)?, Some(path.to_path_buf()), file);
        }
        let slot = shared_stores()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(canonical_key(path))
            .or_default()
            .clone();
        // The slot is held across the open so two threads cannot each create a connection to one
        // file. Nothing inside this window opens the same file, so it cannot deadlock.
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(shared) = slot.upgrade()
            && shared.still_the_same_file()
        {
            return Ok(Store {
                shared,
                project: None,
                key: None,
            });
        }
        let store = Self::from_connection(Connection::open(path)?, Some(path.to_path_buf()), file)?;
        *slot = std::sync::Arc::downgrade(&store.shared);
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?, None, None)
    }

    /// The file this store is, when it has one: a PATH because the caller that needs one is on
    /// another thread, and a `Connection` is `Send` and not `Sync`.
    pub fn path(&self) -> Option<&Path> {
        self.shared.path.as_deref()
    }

    /// `wal_checkpoint(TRUNCATE)` on every file of this handle, for a caller at a safe point (a
    /// daemon's idle exit). A file a reader still holds answers busy and keeps its journal, which
    /// is correct, so busy is reported and not an error.
    pub fn checkpoint_truncate(&self) -> Result<Vec<Checkpointed>> {
        let mut files = vec![std::sync::Arc::clone(&self.shared)];
        if let Some(Some(project)) = &self.project {
            files.push(std::sync::Arc::clone(project));
        }
        let mut out = Vec::new();
        for f in files {
            let Some(path) = f.path.clone() else {
                continue;
            };
            let conn = f.conn();
            let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            drop(conn);
            let mut wal = path.clone().into_os_string();
            wal.push("-wal");
            let wal_bytes = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
            out.push(Checkpointed {
                path,
                busy: busy != 0,
                wal_bytes,
            });
        }
        Ok(out)
    }

    /// The connection, held for the duration of one statement or one transaction - the
    /// private door every method of this type goes through. Public callers get the same thing
    /// through [`Store::connection`].
    fn conn(&self) -> Conn<'_> {
        Conn(self.shared.conn())
    }

    /// The connection that holds `table`, by [`split::place_of`]: the whole of the routing. A
    /// single-file store answers its one connection for everything, so `place_of` decides
    /// nothing there and no existing call site changes meaning.
    fn at(&self, table: &str) -> Conn<'_> {
        match (&self.project, split::place_of(table)) {
            (Some(Some(project)), Some(split::Place::Project)) => Conn(project.conn()),
            _ => Conn(self.shared.conn()),
        }
    }

    /// The project file's connection, when this handle is a set that has one.
    pub(crate) fn project_file_conn(&self) -> Option<Conn<'_>> {
        match &self.project {
            Some(Some(project)) => Some(Conn(project.conn())),
            _ => None,
        }
    }

    /// Is this handle a split set's? A set whose project file is missing is still one: its
    /// listing may not fall back to the single-file query, which reads a file it has not got.
    pub fn is_set(&self) -> bool {
        self.project.is_some()
    }

    /// The handle onto a set's two files, built by `split` - the one place a `Store` has more
    /// than one connection. Private to this module and its children, because `Shared` is.
    fn of_set(
        shared: std::sync::Arc<Shared>,
        project: Option<std::sync::Arc<Shared>>,
        key: &str,
    ) -> Self {
        Store {
            shared,
            project: Some(project),
            key: Some(key.to_string()),
        }
    }

    /// The `project` column on a set's index, added where a set was created before it was part of
    /// the schema: only the split migration added it, so a daemon's fresh `shared.db` had none.
    pub(crate) fn ensure_project_column(&self) -> Result<()> {
        let conn = self.conn();
        let has: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('session') WHERE name = 'project'",
            [],
            |r| r.get(0),
        )?;
        if has == 0 {
            conn.execute_batch("ALTER TABLE session ADD COLUMN project TEXT")?;
        }
        Ok(())
    }

    /// Give this set's key to the index rows that have none and whose history is in this set's
    /// project file: the sessions a daemon created before `put_session` recorded the key.
    pub(crate) fn claim_unkeyed_sessions(&self) -> Result<usize> {
        let (Some(Some(project)), Some(key)) = (&self.project, &self.key) else {
            return Ok(0);
        };
        let ids: Vec<String> = {
            let conn = project.conn();
            let mut st = conn.prepare("SELECT DISTINCT session_id FROM transcript")?;
            st.query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        let conn = self.conn();
        let mut st = conn.prepare(
            "UPDATE session SET project = ?1 WHERE id = ?2 AND (project IS NULL OR project = '')",
        )?;
        let mut n = 0;
        for id in &ids {
            n += st.execute(params![key, id])?;
        }
        Ok(n)
    }

    /// [`Store::at`] for a statement whose table is read off its own text - the door [`exec`]
    /// takes, so 57 call sites keep saying only what they write.
    fn at_sql(&self, sql: &str) -> Conn<'_> {
        match table_in(sql) {
            Some(table) => self.at(&table),
            None => self.conn(),
        }
    }

    /// How many connections to store files this process holds open right now: the census a test
    /// measures a session's lifetime by, because a descriptor count is a proxy and this is the
    /// thing.
    pub fn live() -> usize {
        LIVE.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How long a statement outside the busy ladder waits for the write lock before it fails busy.
    /// Five seconds, as opencode's `busy_timeout`: the handler sleeps holding this process's one
    /// connection, so every other thread waits as long. Enforced by [`busy::on_busy`].
    pub const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    /// The one place a `Shared` is built, and therefore the one place [`LIVE`] is counted:
    /// every `Store` is a handle onto a `Shared`, so this is the count of connections.
    fn from_connection(
        conn: Connection,
        path: Option<std::path::PathBuf>,
        file: Option<split::StoreFile>,
    ) -> Result<Self> {
        pragmas(&conn)?;
        let store = Store {
            shared: std::sync::Arc::new(Shared {
                conn: std::sync::Mutex::new(std::mem::ManuallyDrop::new(conn)),
                file: path.as_deref().and_then(file_id),
                path,
                newer: std::sync::Mutex::new(None),
            }),
            project: None,
            key: None,
        };
        // Taken here and not on success: `Drop` gives it back on every path, and `migrate` may
        // refuse and drop this store, so an add after the `?` would leave that drop subtracting
        // from a counter nobody added to.
        LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        store.migrate(file)?;
        Ok(store)
    }

    /// Run the migrations again on this store's own connection, for the one test that unwinds a
    /// schema and checks the migration carries it forward.
    #[cfg(test)]
    fn remigrate(self) -> Result<Self> {
        self.migrate(None)?;
        Ok(self)
    }

    /// Bring this file to this build's schema: ONE transaction around the version re-read, every
    /// arm, the queue-mute repair and a single stamp.
    fn migrate(&self, file: Option<split::StoreFile>) -> Result<()> {
        busy::retry_store(|| {
            // `IMMEDIATE` takes the write lock BEFORE the version is read, so a second opener
            // of the file waits here and finds the stamp. `Store::open` holds the file's slot
            // for the whole call, so no other thread of this process is inside it.
            self.conn().execute_batch("BEGIN IMMEDIATE")?;
            match self.migrate_under_lock(file) {
                Ok(()) => match self.conn().execute_batch("COMMIT") {
                    Ok(()) => Ok(()),
                    // A refused commit leaves its transaction open, and the next attempt must not
                    // run inside this one's.
                    Err(e) => {
                        let _ = self.conn().execute_batch("ROLLBACK");
                        Err(e.into())
                    }
                },
                Err(e) => {
                    let _ = self.conn().execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// [`Store::migrate`]'s body, inside its transaction.
    fn migrate_under_lock(&self, file: Option<split::StoreFile>) -> Result<()> {
        // Only a missing table is a fresh store. `.unwrap_or(None)` read EVERY failure as "no
        // schema yet", including `database is locked`, and then stamped the current version over
        // a store whose migrations had not run.
        let found: Option<i64> = match busy::retry_sql(|| {
            self.conn()
                .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
                .optional()
        }) {
            Ok(v) => v,
            Err(e) if e.to_string().contains("no such table") => None,
            Err(e) => return Err(e.into()),
        };
        match found {
            // A store AHEAD of this build is opened when its reader floor allows it: one nullable
            // column in a newer build must not stop every daemon on the box.
            Some(v) if v > SCHEMA_VERSION => return self.open_newer(v),
            // An older store is MIGRATED, not left alone and not rebuilt: the rows are append-only
            // and cannot be recreated, and before v2 `SCHEMA_SQL` only ran on an empty file.
            Some(v) if v < SCHEMA_VERSION => {
                self.migrate_from(v, file)?;
                self.repair_queue_mute()?;
                // ONE statement: between a DELETE and an INSERT, a reader in any process would see
                // a store with no version.
                self.conn().execute(
                    "UPDATE schema_version SET version = ?1",
                    params![SCHEMA_VERSION],
                )?;
                // The floor AFTER the version and in the same transaction: a floor above the
                // version beside it would refuse an older build a store that has not been
                // migrated, so neither of the two may be seen without the other.
                let floor = self.ensure_reader_floor(SCHEMA_VERSION)?;
                debug_assert!(
                    floor <= SCHEMA_VERSION,
                    "a floor above the version it describes"
                );
                return Ok(());
            }
            // A store this build knows records its floor too: the repair for one created before the
            // floor existed, which a newer build could not tell from a store whose schema broke it.
            Some(_) => {
                self.ensure_reader_floor(SCHEMA_VERSION)?;
                self.repair_queue_mute()?;
                self.repair_name_keys()?;
                return Ok(());
            }
            // Tables and no version row: a schema written and never stamped, which a kill between
            // the two leaves. Read as fresh, the whole DDL would go into WHICHEVER file this is, so
            // it is refused rather than guessed at.
            None if self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )? =>
            {
                return Err(StoreError::Refused(format!(
                    "{} holds tables and no schema version, so a schema was written and never \
                     stamped - an interrupted creation or migration. This build cannot tell \
                     which of it finished, and running the fresh schema over it would put tables \
                     in a file that does not hold them. Restore the file from a copy, or delete \
                     it if it holds nothing you need.",
                    self.path()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "this store".into())
                )));
            }
            None => {}
        }
        // A fresh file, from the tree's ONE list of batches: a single file holds every table, and
        // a set's file only the ones the assignment gives it.
        let ddl = match file {
            None => split::all_schema_sql(),
            Some(file) => split::schema_sql(file),
        };
        self.conn().execute_batch(&ddl)?;
        self.conn().execute("DELETE FROM schema_version", [])?;
        self.conn().execute(
            "INSERT INTO schema_version (version) VALUES (?1)",
            params![SCHEMA_VERSION],
        )?;
        // A fresh store's floor is what its migrations WOULD have raised: it was created by this
        // build, so it holds everything this build knows, and *nothing older than the newest
        // breaking migration is a reader of it* - see [`reader_floor_for`].
        self.ensure_reader_floor(SCHEMA_VERSION)?;
        Ok(())
    }

    /// A migration's probe: the answer, or the error. Read as `false`, a file this build could not
    /// ask about would skip the arm and still be stamped as if it had run.
    fn probe(&self, sql: &str) -> Result<bool> {
        self.probe_with(sql, &[])
    }

    /// [`Store::probe`] for a statement with one bound name.
    fn probe_with(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<bool> {
        Ok(self.conn().prepare(sql)?.exists(args)?)
    }

    /// Add each of `columns` - a name and its type - that `table` has not got, and say whether any
    /// was added. An arm that adds several is interrupted BETWEEN them, and a guard on one of its
    /// columns cannot tell that state from a finished arm.
    fn add_missing(&self, table: &str, columns: &[(&str, &str)]) -> Result<bool> {
        let mut added = false;
        for (column, kind) in columns {
            if !self.probe(&format!(
                "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
            ))? {
                self.conn()
                    .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
                added = true;
            }
        }
        Ok(added)
    }

    /// One arm's DDL, statement by statement, on the file that holds each statement's table: a
    /// set's `shared.db` must never gain a project table, and a project file must not gain the
    /// index's. A single file holds every table and runs the batch whole.
    fn batch_for(&self, file: Option<split::StoreFile>, ddl: &str) -> Result<()> {
        let Some(file) = file else {
            return Ok(self.conn().execute_batch(ddl)?);
        };
        for statement in split::statements(ddl) {
            let Some(table) = split::table_of(statement) else {
                return Err(StoreError::Refused(format!(
                    "a migration batch holds a statement this build cannot give a file to: {}",
                    statement.trim()
                )));
            };
            if split::holds(file, &table) {
                self.conn().execute_batch(statement)?;
            }
        }
        Ok(())
    }

    /// Apply the steps from `from` up to [`SCHEMA_VERSION`]: one arm per version, each idempotent on
    /// its own, so a store two versions behind is carried forward by running both. An arm that
    /// breaks an older READER declares itself in [`READER_ARMS`].
    fn migrate_from(&self, from: i64, file: Option<split::StoreFile>) -> Result<()> {
        if from < 2 {
            // v2: a session records its own role. `ADD COLUMN` with no default writes NULL, the
            // "unrecorded, use the daemon default" case. Guarded like every later arm: an
            // interrupted run kept the column, and a second `ADD` would refuse the migration.
            if !self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'role'")? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN role TEXT")?;
            }
        }
        if from < 3 {
            // v3: the session todo list. A migrated store never runs `SCHEMA_SQL`
            // - `migrate` returns early - so the table is created here, and
            // `IF NOT EXISTS` keeps a store that somehow already has one honest.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS todo (
                     session_id  TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE,
                     todos_json  TEXT NOT NULL,
                     updated_ms  INTEGER NOT NULL
                 );",
            )?;
        }
        if from < 4 {
            // v4: a session records the session that spawned it as a subagent, so a
            // subagent tree is a fact on disk rather than an id convention. NULL in
            // every existing row: a session that predates v4 is a top-level one.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'parent_session_id'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN parent_session_id TEXT")?;
            }
        }
        if from < 5 {
            // v5: the adjudication corpus. Created here for a migrated store,
            // which never runs SCHEMA_SQL.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS adjudication (
    request_id     TEXT PRIMARY KEY,
    session_id     TEXT NOT NULL,
    turn_id        TEXT NOT NULL,
    decided_ms     INTEGER NOT NULL,
    action         TEXT NOT NULL,
    baseline       TEXT NOT NULL,
    tier           TEXT NOT NULL,
    trail_json     TEXT NOT NULL,
    shown          TEXT,
    tool           TEXT NOT NULL DEFAULT '',
    arguments_json TEXT NOT NULL DEFAULT '{}',
    mode           TEXT NOT NULL DEFAULT '',
    options_json   TEXT NOT NULL DEFAULT '[]',
    agent          TEXT NOT NULL DEFAULT '',
    model_verdict  TEXT,
    verdict        TEXT,
    verdict_by     TEXT,
    verdict_basis  TEXT,
    p_allow        REAL,
    oracle_ms      INTEGER,
    oracle_model   TEXT,
    brief_sha      TEXT,
    effect         TEXT NOT NULL,
    asked          INTEGER NOT NULL DEFAULT 0,
    operator_kind  TEXT,
    operator_note  TEXT,
    operator_ms    INTEGER,
    operator_latency_ms INTEGER,
    corpus_version INTEGER NOT NULL DEFAULT 1
);

                 CREATE INDEX IF NOT EXISTS adjudication_by_session
                     ON adjudication (session_id, decided_ms);
                 CREATE INDEX IF NOT EXISTS adjudication_disagreements
                     ON adjudication (operator_kind) WHERE operator_kind IS NOT NULL;",
            )?;
        }
        if from < 6 {
            // v6: the SHAPE of the command a decision was about - the parse with its literals
            // replaced by holes, so two `grep`s differing only in pattern and range are one row.
            if !self
                .probe("SELECT 1 FROM pragma_table_info('adjudication') WHERE name = 'shape'")?
            {
                self.conn()
                    .execute_batch("ALTER TABLE adjudication ADD COLUMN shape TEXT")?;
            }
        }
        if from < 7 {
            // v7: the effect class a shape was approved at, so the shape cache can
            // survive a restart without widening. Same idempotence argument as v6.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('adjudication') WHERE name = 'shape_class'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE adjudication ADD COLUMN shape_class TEXT")?;
            }
        }
        if from < 8 {
            // v8: the last turn's context on the session row, so a head that attaches after a
            // restart can say how big the prompt is without waiting for a turn. One column at a
            // time, so a kill between the two cannot leave `context_cached` out for good.
            let added = self.add_missing(
                "session",
                &[("context_tokens", "INTEGER"), ("context_cached", "INTEGER")],
            )?;
            if added {
                // Backfill it for the sessions that already exist: `NULL` reads as "no turn has
                // finished", which is false for a conversation upgraded mid-life.
                self.conn().execute(
                    "UPDATE session
                     SET context_tokens = (
                         SELECT COALESCE(SUM(ti.tok_len), 0) + sp.n_tokens
                         FROM transcript t
                         JOIN stable_prefix sp ON sp.id = t.stable_prefix_id
                         LEFT JOIN transcript_item ti ON ti.transcript_id = t.id
                         WHERE t.id = (
                             SELECT t2.id FROM transcript t2
                             WHERE t2.session_id = session.id
                             ORDER BY t2.created_at DESC, t2.rowid DESC
                             LIMIT 1
                         )
                     )
                     WHERE context_tokens IS NULL
                       AND EXISTS (
                           SELECT 1 FROM transcript t3
                           WHERE t3.session_id = session.id
                       )",
                    [],
                )?;
            }
        }
        if from < 9 {
            // v9: what the oracle answered, verbatim. `shown` was meant to be the other half and
            // held the operator's card instead, so the reply needed a column of its own.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('adjudication') WHERE name = 'oracle_reply'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE adjudication ADD COLUMN oracle_reply TEXT")?;
            }
        }
        if from < 10 {
            // v10: whether an oracle was consulted, as a column rather than a reading of the
            // verdict's prose. NULL-able on purpose: "we did not keep it" must not look like
            // "nobody asked".
            if !self
                .probe("SELECT 1 FROM pragma_table_info('adjudication') WHERE name = 'consulted'")?
            {
                self.conn()
                    .execute_batch("ALTER TABLE adjudication ADD COLUMN consulted INTEGER")?;
            }
        }
        if from < 11 {
            // v11: which of the four `Unsure`s the answer was, as a token. NULL on everything before
            // it, because those rows recorded the reason in a sentence and the two are not
            // interchangeable.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('adjudication') WHERE name = 'oracle_reading'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE adjudication ADD COLUMN oracle_reading TEXT")?;
            }
        }
        if from < 12 {
            // v12: the ledger `context_tokens` was measured against, because a provider count paired
            // with today's ledger is only the same conversation if nothing was appended since.
            if !self
                .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'context_ledger'")?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN context_ledger INTEGER")?;
            }
        }
        if from < 13 {
            // v13: the provider this session was switched to. `set_provider` was in-memory and the
            // row had nowhere to record the choice, so a restart came back on the CLI default.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'provider_choice'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN provider_choice TEXT")?;
            }
        }
        if from < 14 {
            // v14: the window a session plans its compaction against. The number lived only in the
            // spawn line, and a child's window belongs to the model that answers it.
            if !self
                .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'context_window'")?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN context_window INTEGER")?;
            }
        }
        if from < 15 {
            // v15: the job history, a table because a session has many jobs and each is its own
            // row: one JSON blob per session would make a single handle's fate a whole-list read.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS job (
                     session_id  TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
                     handle      TEXT NOT NULL,
                     command     TEXT NOT NULL,
                     how         TEXT NOT NULL,
                     state       TEXT NOT NULL,
                     produced    INTEGER NOT NULL,
                     elapsed_ms  INTEGER NOT NULL,
                     redirect    TEXT,
                     updated_ms  INTEGER NOT NULL,
                     PRIMARY KEY (session_id, handle)
                 );",
            )?;
        }
        if from < 16 {
            // v16: the merge queue, a table for v15's reason: the daemon has many entries, and the
            // reader that wants one entry's fate is not reading all of them.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS merge_queue (
                     id          TEXT PRIMARY KEY,
                     session_id  TEXT NOT NULL,
                     branch      TEXT NOT NULL,
                     base_sha    TEXT NOT NULL,
                     priority    TEXT NOT NULL,
                     needs_json  TEXT NOT NULL,
                     state       TEXT NOT NULL,
                     evidence    TEXT NOT NULL,
                     created_ms  INTEGER NOT NULL,
                     updated_ms  INTEGER NOT NULL,
                     worktree    TEXT,
                     landed_sha  TEXT
                 );
                 CREATE INDEX IF NOT EXISTS merge_queue_state_idx
                     ON merge_queue (state, priority, created_ms);",
            )?;
        }
        if from < 17 {
            // v17: the ask a branch was produced under, on the entry, because the gatekeeper reviews
            // the artifact AGAINST the ask and nothing else can supply it once the child is gone.
            if !self.probe("SELECT 1 FROM pragma_table_info('merge_queue') WHERE name = 'brief'")? {
                self.conn().execute_batch(
                    "ALTER TABLE merge_queue ADD COLUMN brief TEXT NOT NULL DEFAULT ''",
                )?;
            }
        }
        if from < 18 {
            // v18: the reviewer's verdict, a table for v16's reason: the queue and the review have
            // different writers and different readers.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS merge_review (
                     entry_id       TEXT PRIMARY KEY,
                     session_id     TEXT NOT NULL,
                     branch         TEXT NOT NULL,
                     base_sha       TEXT NOT NULL,
                     asked_ms       INTEGER NOT NULL,
                     answered_ms    INTEGER,
                     decision       TEXT,
                     reasons_json   TEXT NOT NULL DEFAULT '[]',
                     files_json     TEXT NOT NULL DEFAULT '[]',
                     commands_json  TEXT NOT NULL DEFAULT '[]'
                 );",
            )?;
        }
        if from < 21 {
            // v21: the frozen prefix's fingerprint, written where a session's transcript row is
            // written, so a later build can detect a prompt it would compose differently.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'prefix_fingerprint'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN prefix_fingerprint TEXT")?;
            }
        }
        if from < 20 {
            // v20: the failed attempt, which is not a verdict. Three columns because they answer
            // three questions: may the queue ask again, when did it fail, and what did it say.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS merge_review (
                     entry_id       TEXT PRIMARY KEY,
                     session_id     TEXT NOT NULL,
                     branch         TEXT NOT NULL,
                     base_sha       TEXT NOT NULL,
                     asked_ms       INTEGER NOT NULL,
                     answered_ms    INTEGER,
                     decision       TEXT,
                     attempts       INTEGER NOT NULL DEFAULT 0,
                     failed_ms      INTEGER,
                     failure        TEXT NOT NULL DEFAULT '',
                     reasons_json   TEXT NOT NULL DEFAULT '[]',
                     files_json     TEXT NOT NULL DEFAULT '[]',
                     commands_json  TEXT NOT NULL DEFAULT '[]'
                 );",
            )?;
            // Every existing row reads as no failed attempt: a verdict is not a failure. One
            // column at a time, so a kill after `attempts` neither re-runs the batch nor refuses
            // the migration on a column that is already there.
            self.add_missing(
                "merge_review",
                &[
                    ("attempts", "INTEGER NOT NULL DEFAULT 0"),
                    ("failed_ms", "INTEGER"),
                    ("failure", "TEXT NOT NULL DEFAULT ''"),
                ],
            )?;
        }
        if from < 19 {
            // v19: the pair that stood automatic compaction down, two columns because a reader
            // compares them and should not parse a blob to do it.
            self.add_missing(
                "session",
                &[
                    ("auto_compact_resident", "INTEGER"),
                    ("auto_compact_after", "INTEGER"),
                ],
            )?;
        }
        if from < 22 {
            // v22: the landing half's own rows, so a landing can be DRAWN and not merely judged.
            // `'[]'` on every existing row is the true state of one that ran no gate.
            self.batch_for(
                file,
                "CREATE TABLE IF NOT EXISTS merge_queue (
                      id          TEXT PRIMARY KEY,
                      session_id  TEXT NOT NULL,
                      branch      TEXT NOT NULL,
                      base_sha    TEXT NOT NULL,
                      priority    TEXT NOT NULL,
                      needs_json  TEXT NOT NULL,
                      state       TEXT NOT NULL,
                      brief       TEXT NOT NULL DEFAULT '',
                      evidence    TEXT NOT NULL,
                      created_ms  INTEGER NOT NULL,
                      updated_ms  INTEGER NOT NULL,
                      worktree    TEXT,
                      landed_sha  TEXT,
                      gate_steps_json TEXT NOT NULL DEFAULT '[]'
                  );
                  CREATE INDEX IF NOT EXISTS merge_queue_state_idx
                      ON merge_queue (state, priority, created_ms);",
            )?;
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('merge_queue') WHERE name = 'gate_steps_json'",
            )? {
                self.conn().execute_batch(
                    "ALTER TABLE merge_queue ADD COLUMN gate_steps_json TEXT NOT NULL DEFAULT '[]'",
                )?;
            }
        }
        if from < 23 {
            // v23: the queue a pre-split store held is CLEARED once, on the first open by this
            // build. `from < 23` and not a pair of numbers, because v22 took that number while this
            // was in flight, and the arm must run for a store left at 21 or 22 either way.
            for table in ["merge_queue", "merge_review"] {
                let there = self.probe_with(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    &[&table],
                )?;
                if there {
                    self.conn().execute(&format!("DELETE FROM {table}"), [])?;
                }
            }
        }
        if from < 24 {
            // v24: review and merge are two queues: the v23 pair archived under `_v23` names, the
            // new tables created, and the waiting rows re-enqueued for review. Nothing is deleted.
            // Both queues belong to the index, so a set's project file is not given them.
            if split::holds_for(file, "review_queue") {
                self.migrate_queues_to_v24()?;
            }
        }
        if from < 25 {
            // v25: the operator's pause of the idle plan-check. NULL in every existing row, because
            // nobody has paused a session yet.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'nags_paused_until'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN nags_paused_until INTEGER")?;
            }
        }
        if from < 26 {
            // v26: a session's subagents as rows that outlive the daemon. A new table and an index,
            // both `IF NOT EXISTS`; nothing existing is read or rewritten.
            self.batch_for(file, subagents::SUBAGENTS_SQL)?;
        }
        if from < 27 {
            // v27: the permission modes, as rows - see [`modes`]. Two new tables, both
            // `IF NOT EXISTS`; nothing existing is read or rewritten. The rows `modes.tsv` held
            // are imported by the daemon (`harnessd::modes`), which is the one that knows the file.
            self.batch_for(file, modes::MODES_SQL)?;
        }
        if from < 28 {
            // v28: whether a job's ending reached the model. Every existing row is stamped
            // delivered, the conservative reading: this build cannot know, and a restart must not
            // re-announce every job a store ever held.
            let table =
                self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'job'")?;
            let column =
                self.probe("SELECT 1 FROM pragma_table_info('job') WHERE name = 'delivered'")?;
            if table && !column {
                // The default is the fresh schema's - a new job is not delivered - and the rows
                // that already exist are stamped delivered after.
                self.conn().execute_batch(
                    "ALTER TABLE job ADD COLUMN delivered INTEGER NOT NULL DEFAULT 0",
                )?;
                self.conn().execute("UPDATE job SET delivered = 1", [])?;
            }
        }
        if from < 29 {
            // v29: what the queues have said, as rows. One new table; a store from before it may
            // say each standing alert once more, and then never again across restarts.
            self.batch_for(file, told::TOLD_SQL)?;
        }
        if from < 30 {
            // v30: the lines a reply cited - see [`citations`]. One new table, `IF NOT
            // EXISTS`; a reply from before it has no snapshot, and one is taken the first time
            // it is shown.
            self.batch_for(file, citations::CITATIONS_SQL)?;
        }
        if from < 31 {
            // v31: a session can live somewhere else. Two additive columns, NULL in every existing
            // row, which is true: no session that predates this verb was ever migrated.
            if !self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'lives_on'")? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN lives_on TEXT")?;
            }
            if !self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'moved_ms'")? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN moved_ms INTEGER")?;
            }
        }
        if from < 32 {
            // v32: one writer per session, as a row. A migrated store never runs `SCHEMA_SQL`, so
            // the table is created here.
            self.batch_for(file, writers::WRITERS_SQL)?;
        }
        if from < 33 {
            // v33: who a session is for. `NULL` in every existing row is the honest value, and a
            // reader falls back to the parent edge and the queue's id convention.
            if !self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'origin'")? {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN origin TEXT")?;
            }
        }
        if from < 34 {
            // v34: every process the daemon supervises, as a row. One new table; a store from before
            // it has no record of a process, which is the honest state.
            self.batch_for(file, procs::PROCS_SQL)?;
        }
        if from < 35 {
            // v35: a block of a shared host's ports, held by one session. One new table; a store from
            // before it has no lease.
            self.batch_for(file, leases::LEASES_SQL)?;
        }
        if from < 36 {
            // v36: the answer of a turn the child ran AFTER the one that settled it - a settlement
            // of its own, kept beside `outcome`, which stays the first answer.
            if !self.probe(
                "SELECT 1 FROM pragma_table_info('subagent_run') WHERE name = 'later_answer'",
            )? {
                self.conn()
                    .execute_batch("ALTER TABLE subagent_run ADD COLUMN later_answer TEXT")?;
            }
        }
        if from < 37 {
            // v37: nothing in the SCHEMA changes - the new thing is a transcript row KIND (`notice`),
            // which a younger reader meets as an unknown variant and refuses by name. The floor
            // exists for exactly this, so it moves and this arm does nothing else.
        }
        if from < 38 {
            // v38: accepted prompts the hub has not started - one new table, `IF NOT EXISTS`.
            self.batch_for(file, prompts::PROMPTS_SQL)?;
        }
        if from < 39 {
            // v39: two indexes so a session's transcripts and a parent's children are lookups, not scans.
            // A store with no `transcript` table cannot be listed and has nothing to index.
            let has_transcripts: bool = self.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'transcript')",
                [],
                |r| r.get(0),
            )?;
            if has_transcripts {
                let began = std::time::Instant::now();
                self.batch_for(file, SESSION_INDEXES_SQL)?;
                // Said after the fact: the build is one pass over two small tables, and a
                // store large enough to make it noticeable should not look hung.
                if began.elapsed() > std::time::Duration::from_millis(300) {
                    eprintln!(
                        "letibot: indexed the session store for faster listing ({} ms, one time)",
                        began.elapsed().as_millis()
                    );
                }
            }
        }
        if from < 40 {
            // v40: what a session's requests have learned about pictures. One new table,
            // `IF NOT EXISTS`; a store from before it re-earns each refusal once, which is the
            // honest state of a session nobody had taught yet.
            self.batch_for(file, marks::MARKS_SQL)?;
        }
        if from < 41 {
            // v41: a Claude Code seat's todo board - `todo` keyed by the seat's handle instead of a
            // session id, because a seat is not a session and its table carries no foreign key.
            self.batch_for(file, seat::SEAT_TODO_SQL)?;
        }
        if from < 42 {
            // v42: the corpus counts are read at every open, and without this index they scan the
            // whole adjudication table. Built once, at one start.
            let has_corpus: bool = self.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'adjudication')",
                [],
                |r| r.get(0),
            )?;
            if has_corpus {
                let began = std::time::Instant::now();
                self.batch_for(file, CORPUS_INDEXES_SQL)?;
                if began.elapsed() > std::time::Duration::from_millis(300) {
                    eprintln!(
                        "letibot: indexed the decision corpus for its counts ({} ms, one time)",
                        began.elapsed().as_millis()
                    );
                }
            }
        }
        if from < 43 {
            // v43: a seat's own background jobs - `job` keyed by the seat's handle, for v41's
            // reason one table over, with the pid's start time beside it.
            self.batch_for(file, seat::SEAT_JOB_SQL)?;
        }
        if from < 44 {
            // v44: a Claude Code reviewer's conversation and its run. `QUEUES_SQL` is idempotent
            // throughout, so the one new table arrives with every other left as it was.
            self.batch_for(file, queues::QUEUES_SQL)?;
        }
        if from < 45 {
            // v45: a session can be put out of sight and kept. Two additive columns, NULL in every
            // existing row, which is true: nothing was ever archived.
            // A split store's project file holds no `session`: that file has nothing to add.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            if table
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'archived_ms'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN archived_ms INTEGER")?;
            }
            if table
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'archived_reason'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN archived_reason TEXT")?;
            }
        }
        if from < 46 {
            // v46: editor context on the prompt journal. Defaulted, so an older queued prompt reads
            // as one with no context. A split `shared.db` holds no `queued_prompt`.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'queued_prompt'",
            )?;
            if table
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('queued_prompt') WHERE name = 'context_json'",
                )?
            {
                self.conn().execute_batch(
                    "ALTER TABLE queued_prompt ADD COLUMN context_json TEXT NOT NULL DEFAULT ''",
                )?;
            }
        }
        if from < 47 {
            // v47: the recall index - a project's past conversation as units, with the tier's
            // vector for each. Additive: the table starts empty. The units are a folder's own
            // history, so a set's shared file is never given them.
            self.batch_for(file, recall::RECALL_SQL)?;
        }
        if from < 48 {
            // v48: the owner, holding and reap_event tables (`docs/lifecycle.md` d.2) - box-wide,
            // because a reaper with no daemon opens one file. A split set's project file holds no
            // `session`, so it has nothing to add and must not be given the tables.
            if split::holds_for(file, "owner")
                && self.probe(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'",
                )?
            {
                self.batch_for(file, owners::OWNERS_SQL)?;
            }
        }
        if from < 49 {
            // v49: a job kept across a daemon restart keeps its cgroup directory on its process
            // row. Additive and NULL everywhere, which is true: nothing was ever kept.
            if self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'process'")?
                && !self
                    .probe("SELECT 1 FROM pragma_table_info('process') WHERE name = 'cgroup'")?
            {
                self.conn()
                    .execute_batch("ALTER TABLE process ADD COLUMN cgroup TEXT")?;
            }
        }
        if from < 50 {
            // v50: the operator's session and queue grants, kept so a restart re-applies them.
            // Additive: a new table, empty, which is true - nothing was ever kept. A grant is a
            // session's, so a set's shared file is never given the table.
            self.batch_for(file, grants::GRANTS_SQL)?;
        }
        if from < 51 {
            // v51: when a plan-check pause was made, and by whom. NULL everywhere, which reads as
            // a pause of unknown origin.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            if table
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'nags_paused_at'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN nags_paused_at INTEGER")?;
            }
            if table
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'nags_paused_by'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN nags_paused_by TEXT")?;
            }
            // And who answered a kept grant. Empty on a row written at v50: nobody recorded it.
            if self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_grant'",
            )? && !self.probe(
                "SELECT 1 FROM pragma_table_info('session_grant') WHERE name = 'granted_by'",
            )? {
                self.conn().execute_batch(
                    "ALTER TABLE session_grant ADD COLUMN granted_by TEXT NOT NULL DEFAULT ''",
                )?;
            }
        }
        if from < 52 {
            // v52: the shadow's breaker, kept beside its grants. Additive: a new table, empty,
            // which reads as armed with no disagreement - what every earlier daemon started at.
            self.batch_for(file, grants::BREAKER_SQL)?;
        }
        if from < 53 {
            // v53: a journaled prompt's sender and lane. Defaulted, so an older row reads as the
            // operator's steer, which is what every prompt was restored as before.
            if self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'queued_prompt'",
            )? {
                for col in ["from_who", "delivery"] {
                    if !self.probe(&format!(
                        "SELECT 1 FROM pragma_table_info('queued_prompt') WHERE name = '{col}'"
                    ))? {
                        self.conn().execute_batch(&format!(
                            "ALTER TABLE queued_prompt ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"
                        ))?;
                    }
                }
            }
        }
        if from < 54 {
            // v54: an owner's last return to live, which the hard TTL runs from. NULL reads as the
            // creation, which is what every earlier build measured from.
            if self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'owner'")?
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('owner') WHERE name = 'live_since_ms'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE owner ADD COLUMN live_since_ms INTEGER")?;
            }
        }
        if from < 55 {
            // v55: a queued skill load is journaled beside the prompts. Defaulted, so an older row
            // reads as a prompt.
            if self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'queued_prompt'",
            )? && !self
                .probe("SELECT 1 FROM pragma_table_info('queued_prompt') WHERE name = 'skill'")?
            {
                self.conn().execute_batch(
                    "ALTER TABLE queued_prompt ADD COLUMN skill TEXT NOT NULL DEFAULT ''",
                )?;
            }
        }
        if from < 56 {
            // v56: a session's limit state, so a restart keeps a park. NULL reads as nothing
            // limited, which is what every earlier daemon started at.
            if self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'limit_state'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN limit_state TEXT")?;
            }
        }
        if from < 57 {
            // v57: a half-import marker (`transfer`). Additive: a new table, empty, which is true -
            // no import was ever left half-done with nothing to say so. A session's import is the
            // project file's, so a set's shared file is not given the table.
            self.batch_for(file, transfer::IMPORT_PENDING_SQL)?;
        }
        if from < 58 {
            // v58: an owner's latest close, which the work grace runs from. NULL reads as the
            // first close, which is what every earlier build measured from.
            if self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'owner'")?
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('owner') WHERE name = 'last_closed_ms'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE owner ADD COLUMN last_closed_ms INTEGER")?;
            }
        }
        if from < 59 {
            // v59: this owner's own daemon, pid and start time, so the daemon-gone trigger never
            // reads another repo's daemon as this one's. NULL = no daemon recorded itself.
            if self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'owner'")? {
                for col in ["daemon_pid", "daemon_start"] {
                    if !self.probe(&format!(
                        "SELECT 1 FROM pragma_table_info('owner') WHERE name = '{col}'"
                    ))? {
                        self.conn().execute_batch(&format!(
                            "ALTER TABLE owner ADD COLUMN {col} INTEGER"
                        ))?;
                    }
                }
            }
        }
        if from < 60 {
            // v60: warnings that carry recovery instructions, kept across a restart. Additive: a
            // new table, empty, which is true - no earlier daemon kept one.
            self.batch_for(file, disclosures::DISCLOSURES_SQL)?;
        }
        if from < 61 {
            // v61: the gate a repository is running, published where a session's own daemon reads it.
            // `QUEUES_SQL` is idempotent throughout, so `gate_live` arrives alone.
            self.batch_for(file, queues::QUEUES_SQL)?;
        }
        if from < 62 {
            // v62: a NAME is unique among the live main sessions of one folder - the canonical
            // folder this row was written in and the key its title is filed under - and the file
            // is what enforces it (`session_live_name`). Two columns the rule is keyed on, filled
            // for every row already here, then the index. A store that already held two sessions
            // of one folder under one name keeps the oldest and dashes the rest: the one that has
            // been in use longest is the one a person means.
            if self.name_rule_ready()? {
                if !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'workspace_canon'",
                )? {
                    self.conn()
                        .execute_batch("ALTER TABLE session ADD COLUMN workspace_canon TEXT")?;
                }
                if !self
                    .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'name_slug'")?
                {
                    self.conn()
                        .execute_batch("ALTER TABLE session ADD COLUMN name_slug TEXT")?;
                }
                self.fill_name_keys()?;
                self.dash_duplicate_names()?;
                self.batch_for(file, crate::store::NAME_INDEX_SQL)?;
            }
        }
        if from < 63 {
            // v63: what a person or a model asked for and the daemon has not carried out, kept
            // until the row its recipient reads is stored. Additive: a new table, empty, which is
            // true - no earlier daemon kept one.
            self.batch_for(file, intents::INTENTS_SQL)?;
        }
        if from < 64 {
            // v64: the model a session's subagents run on, when the operator chose one. Additive: a
            // NULLed column, and true - no earlier session could choose one, so every row already
            // here reads as *the tree's `[subagents] model` decides*, which is what it did.
            if self.name_rule_ready()?
                && !self.probe(
                    "SELECT 1 FROM pragma_table_info('session') WHERE name = 'subagent_model'",
                )?
            {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN subagent_model TEXT")?;
            }
        }
        if from < 65 {
            // v65: the seat that started a session. Additive: a NULLed column and its index, and
            // true - no earlier session was written by a bridge that could say whose it was, so
            // every row already here reads as *nobody said*, which is a hold no seat re-derives.
            // Guarded by the TABLE and not by the name rule: a fixture's hand-written `session`
            // table has no name columns and still takes this one, and the index must not be built
            // on a column the arm did not add.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            if table {
                if !self
                    .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'starter'")?
                {
                    self.conn()
                        .execute_batch("ALTER TABLE session ADD COLUMN starter TEXT")?;
                }
                self.batch_for(file, STARTER_INDEX_SQL)?;
            }
        }
        if from < 66 {
            // v66: the instant a PERSON confirmed `allow-all` for a session, kept when the point
            // later drops. Additive: a NULLed column, and true - no earlier row ever held a
            // confirm apart from the point in force, so every row already here reads as *no confirm
            // on record*, which is the hold it already was. Guarded by the TABLE and not by the v27
            // arm that makes it: a fixture's hand-written `session_mode` table takes this one too.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_mode'",
            )?;
            let stamped = self.probe(
                "SELECT 1 FROM pragma_table_info('session_mode') \
                 WHERE name = 'allow_all_confirmed_at'",
            )?;
            if table && !stamped {
                self.conn().execute_batch(
                    "ALTER TABLE session_mode ADD COLUMN allow_all_confirmed_at TEXT",
                )?;
            }
        }
        if from < 67 {
            // v67: the cap `/subagents N` set on this session's running subagents. Additive: a
            // NULLed column, and every row already here reads as *no override*, which is exactly
            // what every session that never set one is. Guarded by the TABLE and not by the arm
            // that makes it, because a fixture's hand-written `session` table takes this one too -
            // the same reason the v64 and v65 arms ask rather than assume.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self
                .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'subagent_cap'")?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN subagent_cap INTEGER")?;
            }
        }
        if from < 68 {
            // v68: whose the point on a session's row is - `own` for one a person or a seat chose,
            // `inherited` for a record of the point a child was handed. Additive: a NULLed column,
            // and every row already here reads as a CHOICE, which is what every row was before a
            // child could record what it ran at. Guarded by the TABLE, not by the v27 arm that
            // makes it, for the reason the v66 arm is: a fixture's hand-written `session_mode`
            // table takes this one too.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_mode'",
            )?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session_mode') WHERE name = 'point_from'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session_mode ADD COLUMN point_from TEXT")?;
            }
        }
        if from < 69 {
            // v69: WHO stopped a child, for a row whose state is `killed`. Additive: a NULLed
            // column, and every `killed` row already here reads as a person's stop, which is what
            // it was - before this column the only door that wrote `killed` was a person's or a
            // parent's `job_kill`. A stop the DAEMON made for its own reasons (the idle close, a
            // shutdown, a VM reaped) is recorded with its cause and is not final: `task_resume`
            // brings that child back. Guarded by the TABLE, as the v67 and v68 arms are, so a
            // fixture's hand-written `subagent_run` table takes this one too.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'subagent_run'",
            )?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('subagent_run') WHERE name = 'stopped_by'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE subagent_run ADD COLUMN stopped_by TEXT")?;
            }
        }
        if from < 70 {
            // v70: the merge base a verdict was ASKED to diff from. Additive: a NULLed column, and
            // every verdict already here is read as "judged the diff the row named then", which is
            // what it judged. A review row's `base_sha` is written once at enqueue and never
            // refreshed, so a branch whose target moved under it carries a base that is not its
            // own; a reviewer now names the base it was given, and the row keeps it beside the
            // verdict. Guarded by the TABLE, as the v67 to v69 arms are, so a fixture's
            // hand-written `review_queue` takes this one too.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'review_queue'",
            )?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('review_queue') WHERE name = 'reviewed_base'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE review_queue ADD COLUMN reviewed_base TEXT")?;
            }
        }
        if from < 71 {
            // v71: who published a gate_live row and which process group its running step owns.
            // Additive defaulted columns: an older reader never names them, and a row written
            // before them reads as an unrecorded owner, which the readers now treat as gone.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'gate_live'")?;
            if table {
                self.add_missing(
                    "gate_live",
                    &[
                        ("owner", "TEXT NOT NULL DEFAULT ''"),
                        ("owner_pid", "INTEGER NOT NULL DEFAULT 0"),
                        ("owner_host", "TEXT NOT NULL DEFAULT ''"),
                        ("pid", "INTEGER NOT NULL DEFAULT 0"),
                    ],
                )?;
            }
        }
        if from < 72 {
            // v72: the operator chose to re-seat at the next compaction. Additive: a defaulted
            // column an older reader never names, and every existing row reads as no choice.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'reseat_at_compaction'",
            )?;
            if table && !have {
                self.conn().execute_batch(
                    "ALTER TABLE session ADD COLUMN reseat_at_compaction INTEGER NOT NULL DEFAULT 0",
                )?;
            }
        }
        if from < 73 {
            // v73: the seat's tool-policy block the session was seated with. Additive: a NULLed
            // column an older reader never names, so every existing row reads as *no pin yet*.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'late_tool_notes'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN late_tool_notes TEXT")?;
            }
        }
        if from < 74 {
            // v74: `/remote-control` exposure. Additive: a defaulted column an older reader never
            // names, so every existing row reads as not exposed.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'remote_control'",
            )?;
            if table && !have {
                self.conn().execute_batch(
                    "ALTER TABLE session ADD COLUMN remote_control INTEGER NOT NULL DEFAULT 0",
                )?;
            }
        }
        if from < 75 {
            // v75: `/priority`, the operator's own word about which server queue this session's
            // model requests claim. Additive: a NULLed column an older reader never names, so every
            // existing row reads as `auto`, the rule it has always been under.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self
                .probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'priority_set'")?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN priority_set TEXT")?;
            }
        }
        if from < 76 {
            // v76: the selection a session's heads share. `MARKS_SQL` is idempotent, so its new
            // `session_selection` table arrives alone.
            self.batch_for(file, marks::MARKS_SQL)?;
        }
        if from < 77 {
            // v77: a switch onto Claude Code the conversation has not been carried over for.
            // Additive: a NULLed column, and every row already here reads as *nothing owed*, which is
            // what every session that never switched onto the engine is. Guarded by the TABLE, as the
            // v65 and v67 arms are, so a fixture's hand-written `session` table takes this one too.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'claude_carry_at'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN claude_carry_at INTEGER")?;
            }
        }
        if from < 78 {
            // v78: when each board row last changed. Additive: a defaulted column an older reader
            // never names, backfilled from each row's newest dated wait or its board's write time.
            self.add_row_changed()?;
        }
        if from < 79 {
            // v79: rolling compaction's chunk records. Additive: a new table, a folder's own
            // history, so a set's shared file is never given it.
            self.batch_for(file, chunks::FOLD_CHUNK_SQL)?;
        }
        if from < 80 {
            // v80: a session's own Claude Code turn cap. Additive: NULL reads as the file's.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'claude_max_turns'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN claude_max_turns INTEGER")?;
            }
        }
        if from < 81 {
            // v81: where a session's tools run. Additive: NULL reads as not recorded.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have =
                self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'placement'")?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN placement TEXT")?;
            }
        }
        if from < 82 {
            // v82: packages and their change per repo. Additive: new tables, box-wide, so the
            // v48 arm's rule keeps them out of a set's project file.
            if split::holds_for(file, "package")
                && self.probe(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'",
                )?
            {
                self.batch_for(file, packages::PACKAGES_SQL)?;
            }
        }
        if from < 83 {
            // v83: the late prompt a conversation was first sent. Additive: NULL reads as no pin.
            let table = self.probe(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'transcript'",
            )?;
            let have = self
                .probe("SELECT 1 FROM pragma_table_info('transcript') WHERE name = 'late_pin'")?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE transcript ADD COLUMN late_pin TEXT")?;
            }
        }
        if from < 84 {
            // v84: findings and their evidence: the three axes (our status, the upstream filing,
            // the run verdicts) as rows, keyed by the `docs/review` front-matter id. Additive:
            // new tables, box-wide like the v82 packages', so the v48 arm's rule keeps them out
            // of a set's project file.
            if split::holds_for(file, "finding")
                && self.probe(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'",
                )?
            {
                self.batch_for(file, findings::FINDINGS_SQL)?;
            }
        }
        if from < 85 {
            // v85: which owners the hard TTL may not close (design/gap-followups.md: a monitor
            // package must not die at 24 h). Additive: 0 is every owner exactly as it was.
            let table =
                self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'owner'")?;
            let have =
                self.probe("SELECT 1 FROM pragma_table_info('owner') WHERE name = 'standing'")?;
            if table && !have {
                self.conn().execute_batch(
                    "ALTER TABLE owner ADD COLUMN standing INTEGER NOT NULL DEFAULT 0",
                )?;
            }
        }
        if from < 86 {
            // v86: the project registry - projects, their repo links and the checkouts discovered
            // for those remotes. Additive: new shared tables, which no older reader names.
            if split::holds_for(file, "project")
                && self.probe(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'",
                )?
            {
                self.batch_for(file, projects::PROJECTS_SQL)?;
            }
        }
        if from < 87 {
            // v87: a switch onto Codex the conversation has not been carried over for. Additive:
            // a NULLed column, and every row already here reads as *nothing owed*.
            let table = self
                .probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")?;
            let have = self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'codex_carry_at'",
            )?;
            if table && !have {
                self.conn()
                    .execute_batch("ALTER TABLE session ADD COLUMN codex_carry_at INTEGER")?;
            }
        }
        Ok(())
    }

    /// Can this file hold the name rule at all: a `session` table with the four columns the key
    /// and its predicate are made of? False for a project file, and for a fixture whose `session`
    /// table was written by hand with three columns of a schema this tree never shipped.
    fn name_rule_ready(&self) -> Result<bool> {
        if !self.probe("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session'")? {
            return Ok(false);
        }
        for column in ["workspace_root", "parent_session_id", "archived_ms"] {
            if !self.probe(&format!(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = '{column}'"
            ))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Fill the two columns the name rule is keyed on, for every row that is missing one. A
    /// canonical path is a syscall per DISTINCT folder, not per row, because a store's rows are
    /// mostly one project's.
    fn fill_name_keys(&self) -> Result<()> {
        /// `(id, title, workspace_root, workspace_canon, name_slug)`, the five columns the fill
        /// reads.
        type Keyed = (
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Keyed> = {
            let conn = self.conn();
            let mut st = conn.prepare(
                "SELECT id, title, workspace_root, workspace_canon, name_slug FROM session",
            )?;
            let rows = st.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut known: BTreeMap<String, String> = BTreeMap::new();
        for (id, title, root, canon, _) in rows {
            let canon = match canon.filter(|c| !c.is_empty()) {
                Some(c) => c,
                None => known
                    .entry(root.clone())
                    .or_insert_with(|| names::canonical_folder(&root))
                    .clone(),
            };
            let title = title.filter(|t| !t.trim().is_empty());
            let key = names::name_key(title.as_deref().unwrap_or_default());
            self.exec(
                "UPDATE session SET workspace_canon = ?2, name_slug = ?3 WHERE id = ?1 \
                  AND (workspace_canon IS NOT ?2 OR name_slug IS NOT ?3)",
                params![id, canon, key],
            )?;
        }
        Ok(())
    }

    /// One name per folder: every live main row after the first that answers to a taken name gets
    /// the `-2`, `-3` counter, in age order, so the rule holds the moment the index is built.
    fn dash_duplicate_names(&self) -> Result<()> {
        let rows: Vec<(String, String, String)> = {
            let conn = self.conn();
            let mut st = conn.prepare(
                "SELECT id, workspace_canon, name_slug FROM session \
                  WHERE name_slug IS NOT NULL AND parent_session_id IS NULL \
                    AND archived_ms IS NULL ORDER BY created_at, id",
            )?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut held: std::collections::BTreeSet<(String, String)> = Default::default();
        for (id, folder, key) in rows {
            if held.insert((folder.clone(), key.clone())) {
                continue;
            }
            let base: String = self
                .conn()
                .query_row(
                    "SELECT title FROM session WHERE id = ?1",
                    params![id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .unwrap_or_default();
            let free = names::counted(&base, |candidate| {
                names::name_key(candidate).is_some_and(|k| held.contains(&(folder.clone(), k)))
            });
            if let Some(k) = names::name_key(&free) {
                held.insert((folder.clone(), k.clone()));
                self.exec(
                    "UPDATE session SET title = ?2, name_slug = ?3 WHERE id = ?1",
                    params![id, free, k],
                )?;
            }
        }
        Ok(())
    }

    /// Every live row must carry the key its name is filed under, no two live rows of one folder
    /// may carry the same one, and the file must hold the index that says so. A build older than
    /// v62 writes rows WITHOUT a key and reads a store without the index, so the migration alone
    /// cannot keep a mixed box clean - this is the same repair, cheap when the file already says
    /// what it should.
    fn repair_name_keys(&self) -> Result<()> {
        if !self.name_rule_ready()?
            || !self.probe("SELECT 1 FROM pragma_table_info('session') WHERE name = 'name_slug'")?
            || !self.probe(
                "SELECT 1 FROM pragma_table_info('session') WHERE name = 'workspace_canon'",
            )?
        {
            return Ok(());
        }
        let wanting: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM session WHERE workspace_canon IS NULL OR workspace_canon = '' \
                OR (title IS NOT NULL AND title <> '' AND (name_slug IS NULL OR name_slug = '')) \
                OR ((title IS NULL OR title = '') AND name_slug IS NOT NULL)",
            [],
            |r| r.get(0),
        )?;
        if wanting > 0 {
            self.fill_name_keys()?;
            self.dash_duplicate_names()?;
        }
        let indexed: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master \
              WHERE type = 'index' AND name = 'session_live_name')",
            [],
            |r| r.get(0),
        )?;
        if !indexed {
            self.batch_for(None, crate::store::NAME_INDEX_SQL)?;
        }
        Ok(())
    }

    /// Insert a stable prefix, or return the id of the identical one already
    /// there. Idempotent because the id is the content.
    pub fn put_stable_prefix(&self, rec: &StablePrefixRecord) -> Result<String> {
        let id = rec.id();
        self.exec(
            "INSERT OR IGNORE INTO stable_prefix
               (id, dialect_sha, system, tools_json, n_tokens, tokens, h_init, vocab_source, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                rec.dialect_sha,
                rec.system,
                serde_json::to_string(&rec.tools_json)?,
                rec.tokens.len() as i64,
                tokens_to_blob(&rec.tokens),
                rec.h_init.as_slice(),
                rec.vocab_source,
                now_ms(),
            ],
        )?;
        // A row written with no tokens is repairable, and only that row. `INSERT OR IGNORE` is
        // right for a content-addressed table: the id is the hash of the system text and the
        // tools, so a second write of it is the same prefix and not a repair.
        if !rec.tokens.is_empty() {
            self.exec(
                "UPDATE stable_prefix SET n_tokens = ?2, tokens = ?3, h_init = ?4
                   WHERE id = ?1 AND n_tokens = 0",
                params![
                    id,
                    rec.tokens.len() as i64,
                    tokens_to_blob(&rec.tokens),
                    rec.h_init.as_slice(),
                ],
            )?;
        }
        Ok(id)
    }

    pub fn get_stable_prefix(&self, id: &str) -> Result<(Vec<TokenId>, [u8; 32])> {
        Self::stable_prefix_on(&self.at("stable_prefix"), id)
    }

    /// [`Store::get_stable_prefix`] on a connection the caller already holds - see
    /// [`Store::load_transcript_on`].
    fn stable_prefix_on(conn: &Connection, id: &str) -> Result<(Vec<TokenId>, [u8; 32])> {
        let (blob, hash): (Vec<u8>, Vec<u8>) = conn
            .query_row(
                "SELECT tokens, h_init FROM stable_prefix WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("stable_prefix {id}")))?;
        Ok((blob_to_tokens(&blob)?, blob_to_hash(&hash)?))
    }

    /// The whole stable-prefix row, for a caller rebuilding the prefix a session was created with:
    /// a compaction fork keeps the session's own prefix rather than the one the running daemon
    /// would render now, the same rule a resume follows.
    pub fn stable_prefix_record(&self, id: &str) -> Result<StablePrefixRecord> {
        let (dialect_sha, system, tools_json, tokens, h_init, vocab_source): (
            String,
            String,
            String,
            Vec<u8>,
            Vec<u8>,
            String,
        ) = self
            .at("stable_prefix")
            .query_row(
                "SELECT dialect_sha, system, tools_json, tokens, h_init, vocab_source
                   FROM stable_prefix WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("stable_prefix {id}")))?;
        Ok(StablePrefixRecord {
            dialect_sha,
            system,
            tools_json: serde_json::from_str(&tools_json)?,
            tokens: blob_to_tokens(&tokens)?,
            h_init: blob_to_hash(&h_init)?,
            vocab_source,
            // Not stored, so a read-back record cannot reproduce its id. Callers have the id
            // already - it is the key the row was fetched by.
            effort: None,
        })
    }

    /// Insert a session's row. A name another live main session of the folder holds is DASHED, never
    /// refused: a package, shadow, reviewer, restore or test writes through here and none of them may
    /// fail to open. Only a person's typed name is refused (`rename_unique`, a head's NewSession, the
    /// daemon's start), and the file's index is the race guard, so the dash retries on its refusal.
    /// The title is written as given, byte for byte: the key is the slug, which trims for itself.
    pub fn put_session(&self, rec: &SessionRecord) -> Result<()> {
        let base = rec.title.as_deref().filter(|t| !t.trim().is_empty());
        let mut title = base.map(str::to_string);
        let mut n = 1u32;
        loop {
            match self.insert_session(rec, title.as_deref()) {
                Ok(()) => break,
                // The counter an auto title takes: `-2` first, so the session that had the name
                // first is never the one with a number on it.
                Err(e) if base.is_some() && is_a_name_clash_in(&e) && n < 1000 => {
                    n += 1;
                    title = Some(format!("{}-{n}", base.unwrap_or_default().trim()));
                }
                Err(e) => return Err(e),
            }
        }
        // A set records whose project file the history is in: the column is the index's, and a
        // reader with only the index finds the file by it.
        let has_column = || -> Result<bool> {
            Ok(self.conn().query_row(
                "SELECT COUNT(*) FROM pragma_table_info('session') WHERE name = 'project'",
                [],
                |r| r.get::<_, i64>(0),
            )? > 0)
        };
        if let Some(key) = &self.key
            && has_column()?
        {
            self.exec(
                "UPDATE session SET project = ?1 WHERE id = ?2",
                params![key, rec.id],
            )?;
        }
        Ok(())
    }

    /// [`Store::put_session`]'s one statement, for the title a retry settled on.
    fn insert_session(&self, rec: &SessionRecord, title: Option<&str>) -> Result<()> {
        self.exec(
            "INSERT INTO session
               (id, title, model_id, dialect_sha, workspace_root, owner, approvers_json,
                created_at, role, parent_session_id, workspace_canon, name_slug)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                rec.id,
                title,
                rec.model_id,
                rec.dialect_sha,
                rec.workspace_root,
                rec.owner,
                serde_json::to_string(&rec.approvers)?,
                now_ms(),
                rec.role,
                rec.parent_session_id,
                names::canonical_folder(&rec.workspace_root),
                title.and_then(names::name_key),
            ],
        )?;
        Ok(())
    }

    /// A fresh transcript. `parent` is `None`; use [`Store::put_fork`] otherwise.
    pub fn put_transcript(
        &self,
        transcript_id: &str,
        session_id: &str,
        stable_prefix_id: &str,
    ) -> Result<()> {
        self.insert_transcript(transcript_id, session_id, stable_prefix_id, None)
    }

    /// A transcript that came from a fork. A separate entry point rather than an `Option`
    /// argument, so recording the divergence is not something a caller can forget.
    pub fn put_fork(
        &self,
        transcript_id: &str,
        session_id: &str,
        stable_prefix_id: &str,
        parent_transcript_id: &str,
        forked_at_seq: u32,
    ) -> Result<()> {
        self.insert_transcript(
            transcript_id,
            session_id,
            stable_prefix_id,
            Some((parent_transcript_id, forked_at_seq)),
        )
    }

    /// A fork that is not the session's conversation until it is sealed: `put_fork` made it the
    /// newest transcript, which a resume opens, before its first row was written. Sealing is what
    /// says the fork is complete.
    pub fn put_fork_unsealed(
        &self,
        transcript_id: &str,
        session_id: &str,
        stable_prefix_id: &str,
        parent_transcript_id: &str,
        forked_at_seq: u32,
    ) -> Result<()> {
        self.exec(
            "INSERT INTO transcript
               (id, session_id, parent_transcript_id, forked_at_seq, stable_prefix_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
            params![
                transcript_id,
                session_id,
                parent_transcript_id,
                forked_at_seq as i64,
                stable_prefix_id,
            ],
        )?;
        Ok(())
    }

    /// The fork's rows are all stored: it is the session's conversation from now on. See
    /// [`Store::put_fork_unsealed`]. One statement, so a resume sees the parent or the whole
    /// fork and never a part of one.
    pub fn seal_transcript(&self, transcript_id: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE transcript SET created_at = ?2 WHERE id = ?1",
            params![transcript_id, now_ms()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("transcript {transcript_id}")));
        }
        Ok(())
    }

    /// A new session `new_id` whose conversation is the first `keep` rows of `source`'s current
    /// transcript, copied verbatim under the same prefix so the chain still verifies. The fork's
    /// transcript names the source's as its parent; the source is not written to.
    pub fn fork_session(&self, source: &str, new_id: &str, keep: u32) -> Result<String> {
        let from = self
            .session(source)?
            .and_then(|s| s.transcript_id)
            .ok_or_else(|| StoreError::NotFound(format!("a transcript of session {source}")))?;
        self.fork_session_at(source, &from, keep, new_id)
    }

    /// [`Store::fork_session`] over a transcript that is not the session's current one: a fork at a
    /// message from before a compaction carries those rows, not the summary that replaced them.
    pub fn fork_session_at(
        &self,
        source: &str,
        from: &str,
        keep: u32,
        new_id: &str,
    ) -> Result<String> {
        let src = self
            .session(source)?
            .ok_or_else(|| StoreError::NotFound(format!("session {source}")))?;
        if self.session(new_id)?.is_some() {
            return Err(StoreError::Refused(format!(
                "session {new_id} already exists"
            )));
        }
        let loaded = self.load_transcript(from)?;
        // The chain a resume walks stops at another session's transcript, so a fork must not carry
        // one: the caller resolves the transcript from THIS conversation's history.
        if loaded.session_id != source {
            return Err(StoreError::Refused(format!(
                "transcript {from} belongs to session {}, so it is not {source}'s history to fork",
                loaded.session_id
            )));
        }
        if keep as usize > loaded.items.len() {
            return Err(StoreError::Refused(format!(
                "transcript {from} holds {} row(s), so it cannot be forked after row {keep}",
                loaded.items.len()
            )));
        }
        self.put_session(&SessionRecord {
            id: new_id.to_string(),
            title: None,
            model_id: src.model_id.clone(),
            dialect_sha: src.dialect_sha.clone(),
            workspace_root: src.workspace_root.clone(),
            owner: src.owner.clone(),
            approvers: self.approvers_of(source)?,
            role: src.role.clone(),
            // A fork continues the conversation, so it is what the source was: a child of the same
            // parent, opening under that parent's ceiling, rather than a root at the project row.
            parent_session_id: src.parent_session_id.clone(),
        })?;
        // The origin too: a fork of a session a person opened is not a re-derivation of it.
        let origin = self
            .session_origin(source)?
            .unwrap_or_else(|| "operator".into());
        self.set_session_origin(new_id, &origin)?;
        if let Some(fp) = &src.prefix_fingerprint {
            self.set_prefix_fingerprint(new_id, fp)?;
        }
        self.set_provider_choice(new_id, src.provider_choice.as_deref())?;
        self.set_window(new_id, src.context_window)?;
        self.set_claude_max_turns(new_id, self.claude_max_turns(source)?)?;
        if let Some(at) = self.session_placement(source)? {
            self.set_session_placement(new_id, &at)?;
        }
        // A fork continues the conversation, so it continues a park too: without this it comes back
        // unlimited on the model the source is waiting for, and re-spends the refusal.
        let limit = self.limit_state(source)?;
        self.set_limit_state(new_id, limit.as_deref())?;
        let tid = format!("{new_id}#t0");
        self.put_fork(&tid, new_id, &loaded.stable_prefix_id, from, keep)?;
        self.append_items(
            &tid,
            0,
            loaded.items[..keep as usize]
                .iter()
                .map(|(item, row, toks)| (item, row, toks.as_slice())),
        )?;
        Ok(tid)
    }

    fn approvers_of(&self, session_id: &str) -> Result<Vec<String>> {
        let json: Option<String> = self
            .at("session")
            .query_row(
                "SELECT approvers_json FROM session WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match json {
            Some(j) => serde_json::from_str(&j)?,
            None => Vec::new(),
        })
    }

    /// The prefix a transcript was seated with, or `None` when the transcript is not there. The id
    /// and not the record: it is content-addressed, so two ids that differ are two different
    /// prompts, and that is the whole comparison a daemon needs.
    pub fn transcript_prefix_id(&self, transcript_id: &str) -> Result<Option<String>> {
        Ok(self
            .at("transcript")
            .query_row(
                "SELECT stable_prefix_id FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// The late prompt this conversation was first sent, as the harness serialised it. On the
    /// transcript and not the session: a fork opens with a late prompt of its own, and a fork that
    /// was never sealed leaves its parent's untouched.
    pub fn late_pin(&self, transcript_id: &str) -> Result<Option<String>> {
        Ok(self
            .at("transcript")
            .query_row(
                "SELECT late_pin FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_late_pin(&self, transcript_id: &str, pin: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE transcript SET late_pin = ?2 WHERE id = ?1",
            params![transcript_id, pin],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("transcript {transcript_id}")));
        }
        Ok(())
    }

    /// Re-seat a transcript that has no rows onto another prefix: the one prefix change that costs
    /// nothing. A session's message 0 is frozen once a row exists under it, so this refuses then.
    pub fn set_transcript_prefix(&self, transcript_id: &str, stable_prefix_id: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE transcript SET stable_prefix_id = ?2
              WHERE id = ?1
                AND NOT EXISTS (SELECT 1 FROM transcript_item WHERE transcript_id = ?1)",
            params![transcript_id, stable_prefix_id],
        )?;
        if n > 0 {
            return Ok(());
        }
        let rows: Option<i64> = self
            .at("transcript")
            .query_row(
                "SELECT (SELECT COUNT(*) FROM transcript_item WHERE transcript_id = ?1)
                   FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| r.get(0),
            )
            .optional()?;
        match rows {
            None => Err(StoreError::NotFound(format!("transcript {transcript_id}"))),
            Some(rows) => Err(StoreError::Refused(format!(
                "transcript {transcript_id} holds {rows} row(s), and its steady prefix is what \
                 those rows were tokenized against: moving it would make every one of them \
                 unreadable. Nothing was changed. A conversation that must change its prompt \
                 forked onto a new transcript (`/reseat`, `/clear`, a compaction) rather than \
                 having message 0 swapped under it."
            ))),
        }
    }

    /// Every stored prefix exactly `n_tokens` long: the candidates a transcript is checked against
    /// when its rows do not rebuild under the prefix it names. A length and not an id, because
    /// the id is content-addressed on the prompt's text.
    pub fn stable_prefix_ids_of_len(&self, n_tokens: u32) -> Result<Vec<String>> {
        let conn = self.at("stable_prefix");
        let mut stmt = conn.prepare(
            "SELECT id FROM stable_prefix WHERE LENGTH(tokens) / 4 = ?1
              ORDER BY created_at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map(params![n_tokens as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn insert_transcript(
        &self,
        transcript_id: &str,
        session_id: &str,
        stable_prefix_id: &str,
        fork: Option<(&str, u32)>,
    ) -> Result<()> {
        self.exec(
            "INSERT INTO transcript
               (id, session_id, parent_transcript_id, forked_at_seq, stable_prefix_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                transcript_id,
                session_id,
                fork.map(|(p, _)| p),
                fork.map(|(_, s)| s as i64),
                stable_prefix_id,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Where row `seq` must start, from the store's own numbers: the transcript's prefix length
    /// plus the `tok_len` of every row before it. This is the one number `restore` checks a chain
    /// against.
    fn anchored_offset(&self, transcript_id: &str, seq: u32) -> Result<u32> {
        // `LENGTH` of the blob, not `n_tokens`: the bytes are what a restore replays, and
        // the two can only differ for a prefix row somebody wrote by hand.
        let prefix_len: i64 = self
            .at("transcript")
            .query_row(
                "SELECT LENGTH(sp.tokens) / 4
                   FROM transcript t JOIN stable_prefix sp ON sp.id = t.stable_prefix_id
                  WHERE t.id = ?1",
                params![transcript_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("transcript {transcript_id}")))?;
        let before: i64 = self.at("transcript_item").query_row(
            "SELECT COALESCE(SUM(tok_len), 0) FROM transcript_item
              WHERE transcript_id = ?1 AND seq < ?2",
            params![transcript_id, seq as i64],
            |r| r.get(0),
        )?;
        Ok((prefix_len + before) as u32)
    }

    /// The append refuses a run of rows that does not start where the transcript's prefix ends: a
    /// repair for the store an older build left, where a session seated under one prefix appended
    /// rows computed under another.
    fn assert_anchored(&self, transcript_id: &str, seq: u32, tok_offset: u32) -> Result<()> {
        let expected = self.anchored_offset(transcript_id, seq)?;
        if tok_offset == expected {
            return Ok(());
        }
        Err(StoreError::Refused(format!(
            "row {seq} of {transcript_id} would start at token {tok_offset}, but this \
             transcript's rows start where its stable prefix ends: {expected}. A resume \
             rebuilds the chain from the prefix, so a row written there would be refused \
             with `row {seq} starts at {tok_offset}, should start at {expected}` and the \
             conversation could never be loaded again. Nothing was written. This is the \
             shape a daemon makes when it appends to a transcript under a prompt the \
             transcript was not seated with — see `Store::set_transcript_prefix`."
        )))
    }

    /// Append one item and its ledger row together: one statement, so the row and the tokens it
    /// describes cannot disagree, and the insert trigger refuses it if `seq` or `tok_offset` does
    /// not continue the previous row.
    pub fn append_item(
        &self,
        transcript_id: &str,
        seq: u32,
        item: &TranscriptItem,
        row: &LedgerRow,
        tokens: &[TokenId],
    ) -> Result<()> {
        self.assert_anchored(transcript_id, seq, row.tok_offset)?;
        self.exec(
            APPEND_SQL,
            params![
                transcript_id,
                seq as i64,
                row.item_id,
                item_kind(item),
                serde_json::to_string(item)?,
                row.tok_offset as i64,
                row.tok_len as i64,
                row.h_k.as_slice(),
                tokens_to_blob(tokens),
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Many rows, appended in as few commits as possible: the same rows, triggers and order
    /// [`Store::append_item`] writes, from `first_seq` on. Committed in chunks so one huge commit
    /// cannot hold the write lock for the whole batch.
    pub fn append_items<'a, I>(&self, transcript_id: &str, first_seq: u32, rows: I) -> Result<()>
    where
        I: IntoIterator<Item = (&'a TranscriptItem, &'a LedgerRow, &'a [TokenId])>,
    {
        self.append_items_with_context(transcript_id, first_seq, rows, None)
    }

    /// [`Store::append_items`] plus the session's context row when given, as [`Store::set_context`]
    /// takes it. A missing session row is not an error. On a split set these are two commits, since
    /// no transaction spans the history and the index.
    pub fn append_items_with_context<'a, I>(
        &self,
        transcript_id: &str,
        first_seq: u32,
        rows: I,
        context: Option<ContextRow<'_>>,
    ) -> Result<()>
    where
        I: IntoIterator<Item = (&'a TranscriptItem, &'a LedgerRow, &'a [TokenId])>,
    {
        self.append_items_delivering(
            transcript_id,
            first_seq,
            rows,
            Landing {
                context,
                ..Landing::default()
            },
        )
    }

    /// [`Store::append_items_with_context`], landing what rides beside the rows: the pending intents
    /// whose delivery these rows ARE - each `(seq, id)` in `marks` closes intent `id` as row `seq` is
    /// stored, at `mark_ms`, one file for both tables so there is never a row without its mark nor a
    /// mark without its row - and each row's own `created_at`. See [`Landing`].
    pub fn append_items_delivering<'a, I>(
        &self,
        transcript_id: &str,
        first_seq: u32,
        rows: I,
        landing: Landing<'_>,
    ) -> Result<()>
    where
        I: IntoIterator<Item = (&'a TranscriptItem, &'a LedgerRow, &'a [TokenId])>,
    {
        let Landing {
            context,
            marks,
            mark_ms,
            at,
        } = landing;
        let rows: Vec<_> = rows.into_iter().collect();
        // The same anchor [`Store::append_item`] checks, once for the run: the rows inside a
        // chunk continue each other by the trigger's rule, and every later chunk continues
        // the chunk before it, so the first row is the only one with nothing before it.
        if let Some((_, row, _)) = rows.first() {
            self.assert_anchored(transcript_id, first_seq, row.tok_offset)?;
        }
        // One commit for both on a single-file store, where the two tables are one connection and
        // the fsync is the turn's cost. A set keeps them in two files, so its context row is the
        // second commit - nothing else can be, since no transaction spans the two.
        let one_commit = self.project.is_none();
        let chunks = rows.chunks(Self::APPEND_CHUNK).count();
        for (c, chunk) in rows.chunks(Self::APPEND_CHUNK).enumerate() {
            let base = first_seq + (c * Self::APPEND_CHUNK) as u32;
            let last = c + 1 == chunks;
            // Serialised once, outside the retry: a busy retry re-runs only SQL.
            let mut encoded = Vec::with_capacity(chunk.len());
            for (item, row, tokens) in chunk {
                encoded.push((
                    item_kind(item),
                    serde_json::to_string(item)?,
                    *row,
                    tokens_to_blob(tokens),
                ));
            }
            self.write_tx_at("transcript_item", |tx| {
                let mut st = tx.prepare_cached(APPEND_SQL)?;
                for (i, (kind, json, row, blob)) in encoded.iter().enumerate() {
                    let seq = base + i as u32;
                    // The row's own clock when the caller has one, else this write's.
                    let written = match at.get((seq - first_seq) as usize) {
                        Some(t) if *t > 0 => *t as i64,
                        _ => now_ms(),
                    };
                    st.execute(params![
                        transcript_id,
                        seq as i64,
                        row.item_id,
                        kind,
                        json,
                        row.tok_offset as i64,
                        row.tok_len as i64,
                        row.h_k.as_slice(),
                        blob,
                        written,
                    ])
                    .map_err(|e| {
                        if is_busy_sql(&e) {
                            StoreError::Sql(e)
                        } else {
                            StoreError::Refused(format!(
                                "row {seq} of {transcript_id}: sqlite: {e}"
                            ))
                        }
                    })?;
                }
                if let (true, true, Some((id, tokens, cached, ledger))) =
                    (last, one_commit, context)
                {
                    tx.execute(
                        "UPDATE session SET context_tokens = ?2, context_cached = ?3, \
                         context_ledger = ?4 WHERE id = ?1",
                        params![
                            id,
                            tokens.map(|t| t as i64),
                            cached.map(|c| c as i64),
                            ledger.map(|l| l as i64)
                        ],
                    )?;
                }
                // The intents whose row is in this chunk: the mark rides the commit that stores it.
                Self::deliver_intents_in(tx, marks, base, base + chunk.len() as u32, mark_ms)?;
                Ok(())
            })?;
        }
        // The context row is the index's and the rows above are the history's, so on a set this is
        // a second commit - nothing else can be, since no transaction spans the two files.
        if let (false, Some((id, tokens, cached, ledger))) = (one_commit, context) {
            self.exec(
                "UPDATE session SET context_tokens = ?2, context_cached = ?3, \
                 context_ledger = ?4 WHERE id = ?1",
                params![
                    id,
                    tokens.map(|t| t as i64),
                    cached.map(|c| c as i64),
                    ledger.map(|l| l as i64)
                ],
            )?;
        }
        Ok(())
    }

    /// Rows per transaction in [`Store::append_items`]. Small enough that one chunk's commit
    /// holds the lock for one fsync and a few milliseconds of inserts, large enough that a
    /// thousand-row copy is sixteen commits rather than a thousand.
    pub const APPEND_CHUNK: usize = 64;

    /// Everything needed to rebuild the ledger. Timed like a write: a reader never waits for a
    /// writer in WAL, but it holds the snapshot that keeps a checkpoint from moving the WAL, and
    /// this is the read that stalls when the disk is saturated.
    pub fn load_transcript(&self, transcript_id: &str) -> Result<LoadedTranscript> {
        let conn = self.at("transcript");
        busy::retry_store(|| Self::load_transcript_on(&conn, transcript_id))
    }

    /// [`Store::load_transcript`] on a connection the caller already holds - the form
    /// [`live_view`] needs, because it reads one transcript out of a file it has ATTACHed and
    /// holds that connection for the whole copy.
    fn load_transcript_on(conn: &Connection, transcript_id: &str) -> Result<LoadedTranscript> {
        let (session_id, parent, forked_at, prefix_id): (
            String,
            Option<String>,
            Option<i64>,
            String,
        ) = conn
            .query_row(
                "SELECT session_id, parent_transcript_id, forked_at_seq, stable_prefix_id
                       FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("transcript {transcript_id}")))?;

        let (prefix_tokens, h_init) = Self::stable_prefix_on(conn, &prefix_id)?;

        let mut stmt = conn.prepare(TRANSCRIPT_ITEMS_SQL)?;
        let rows = stmt.query_map(params![transcript_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Vec<u8>>(4)?,
                r.get::<_, Vec<u8>>(5)?,
            ))
        })?;

        let mut items = Vec::new();
        for row in rows {
            let (item_id, item_json, tok_offset, tok_len, h_k, blob) = row?;
            let item: TranscriptItem = letibot_transcript::tolerant::row_from_json(&item_json)?;
            let ledger_row = LedgerRow {
                item_id,
                tok_offset: tok_offset as u32,
                tok_len: tok_len as u32,
                h_k: blob_to_hash(&h_k)?,
            };
            items.push((item, ledger_row, blob_to_tokens(&blob)?));
        }

        Ok(LoadedTranscript {
            transcript_id: transcript_id.to_string(),
            session_id,
            parent_transcript_id: parent,
            forked_at_seq: forked_at.map(|s| s as u32),
            stable_prefix_id: prefix_id,
            prefix_tokens,
            h_init,
            items,
        })
    }

    pub fn item_count(&self, transcript_id: &str) -> Result<u32> {
        let n: i64 = self.at("transcript_item").query_row(
            "SELECT COUNT(*) FROM transcript_item WHERE transcript_id = ?1",
            params![transcript_id],
            |r| r.get(0),
        )?;
        Ok(n as u32)
    }

    /// The transcript this one was forked from, or `None` for a session's first: one indexed lookup
    /// rather than a whole transcript load, because a resume walks the chain.
    pub fn parent_of(&self, transcript_id: &str) -> Result<Option<String>> {
        Ok(self
            .at("transcript")
            .query_row(
                "SELECT parent_transcript_id FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// The session a transcript was forked from, when that is ANOTHER session's: a compaction forks a
    /// transcript of the same session and is not a fork of a conversation. Both rows are in this
    /// table's file, so the join never crosses a split set's two files.
    pub fn forked_from(&self, transcript_id: &str) -> Result<Option<String>> {
        Ok(self
            .at("transcript")
            .query_row(
                "SELECT p.session_id FROM transcript t\n                   JOIN transcript p ON p.id = t.parent_transcript_id\n                 WHERE t.id = ?1 AND p.session_id <> t.session_id",
                params![transcript_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// A session's transcripts, oldest first: from its first one to the one it speaks now. A
    /// transcript whose parent belongs to another session ends the walk - that is a `/fork`'s
    /// source, whose conversation this session's own rows already carry up to the point.
    pub fn transcript_chain(&self, session_id: &str) -> Result<Vec<String>> {
        let Some(current) = self.session(session_id)?.and_then(|s| s.transcript_id) else {
            return Ok(Vec::new());
        };
        let mut out = vec![current.clone()];
        let mut cursor = current;
        // The cap is the check against a malformed chain that names itself: a chain deeper than
        // this is not a conversation anybody had.
        for _ in 0..1024 {
            let Some((owner, parent)) = self.transcript_link(&cursor)? else {
                break;
            };
            if owner != session_id {
                break;
            }
            let Some(parent) = parent else {
                break;
            };
            out.push(parent.clone());
            cursor = parent;
        }
        out.reverse();
        Ok(out)
    }

    /// A transcript's session and parent, or `None` when the store holds no such transcript. Both
    /// halves come from one row so a walk can tell "no parent" from "nothing there".
    fn transcript_link(&self, transcript_id: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .at("transcript")
            .query_row(
                "SELECT session_id, parent_transcript_id FROM transcript WHERE id = ?1",
                params![transcript_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// One row's JSON by ordinal, the read behind `FetchRow`: one indexed lookup on
    /// `(transcript_id, seq)`, so it is neither a scan nor a transcript load, and that is the
    /// whole point of it.
    pub fn row_json_at(&self, transcript_id: &str, seq: u32) -> Result<Option<String>> {
        Ok(self
            .at("transcript_item")
            .query_row(
                "SELECT item_json FROM transcript_item\n                   WHERE transcript_id = ?1 AND seq = ?2",
                params![transcript_id, seq as i64],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// A page of rows by ordinal, in order, as [`RowJson`]. The read behind a head scrolling above
    /// its own window, and one query because a page asked for a row at a time is a page of round
    /// trips.
    pub fn rows_json_from(
        &self,
        transcript_id: &str,
        from: u32,
        count: u32,
    ) -> Result<Vec<RowJson>> {
        let conn = self.at("transcript_item");
        let mut st = conn.prepare(
            "SELECT seq, item_id, kind, item_json, created_at FROM transcript_item\n              WHERE transcript_id = ?1 AND seq >= ?2 ORDER BY seq ASC LIMIT ?3",
        )?;
        let rows = st.query_map(params![transcript_id, from as i64, count as i64], |r| {
            Ok((
                r.get::<_, i64>(0)? as u32,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)? as u64,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// The newest `limit` rows of one `kind` whose JSON holds a code fence, newest first, as
    /// `(item_id, item_json)`: what a reader of diagram fences needs without paging every row.
    pub fn fenced_rows(
        &self,
        transcript_id: &str,
        kind: &str,
        limit: u32,
    ) -> Result<Vec<(String, String)>> {
        let conn = self.at("transcript_item");
        let mut st = conn.prepare(
            "SELECT item_id, item_json FROM transcript_item
              WHERE transcript_id = ?1 AND kind = ?2
                AND (instr(item_json, '```') > 0 OR instr(item_json, '~~~') > 0)
              ORDER BY seq DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![transcript_id, kind, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// The session's current transcript id, which is what a row ordinal is relative to: the NEWEST,
    /// because a fork replaces the conversation, so ordinal 3 after a compaction is a row of the
    /// new base.
    pub fn current_transcript_id(&self, session_id: &str) -> Result<Option<String>> {
        self.current_transcript_mark(session_id)
            .map(|found| found.map(|(id, _)| id))
    }

    /// The session's current transcript and the ordinal its rows start at: how many rows the
    /// session wrote in the transcripts this one replaces. A fork restarts `seq` at 0, so an
    /// ordinal handed to a reader that keeps it across reads — the cursor a chat replays by —
    /// falls below the whole new transcript at the next compaction and it reads nothing after
    /// that. The base is what lets such an ordinal keep growing with the session.
    pub fn current_transcript_mark(&self, session_id: &str) -> Result<Option<(String, u32)>> {
        let Some(id) = self
            .at("transcript")
            .query_row(
                "SELECT id FROM transcript
                  WHERE session_id = ?1
                  ORDER BY created_at DESC, rowid DESC LIMIT 1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        // One statement: the two tables share a file (§ Table assignment), and the same
        // `(created_at, rowid)` order decides which transcripts are before it, because a fork can
        // share its parent's millisecond.
        let before: i64 = self.at("transcript_item").query_row(
            "SELECT COUNT(*) FROM transcript_item
              WHERE transcript_id IN (SELECT t2.id FROM transcript t2
                                        JOIN transcript cur ON cur.id = ?2
                                       WHERE t2.session_id = ?1
                                         AND (t2.created_at < cur.created_at
                                              OR (t2.created_at = cur.created_at
                                                  AND t2.rowid < cur.rowid)))",
            params![session_id, id],
            |r| r.get(0),
        )?;
        Ok(Some((id, before.max(0) as u32)))
    }

    /// Every unarchived session, newest activity first. Ordered by the last row written, not
    /// `created_at`, because the question is which one I was just in.
    pub fn list_sessions(&self) -> Result<Vec<StoredSession>> {
        self.list_sessions_archived(Archived::No)
    }

    /// [`Store::list_sessions`] with the archive filter said out loud: `No` is what every listing
    /// wants by default, `Yes` is `--archived-only`, and `Any` is `--archived`.
    pub fn list_sessions_archived(&self, archived: Archived) -> Result<Vec<StoredSession>> {
        self.sessions_matching(&archived_filter("", archived), &[])
    }

    /// The one query behind both [`Store::list_sessions`] and [`Store::session`], with an optional
    /// `WHERE` appended, so the 27-column positional reader exists once: two copies read BY
    /// POSITION would drift the first time a column was added.
    fn sessions_matching(
        &self,
        filter: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<StoredSession>> {
        // `seq` is dense from 0 and written in time order, so count and last activity need no scan.
        // The current-transcript subquery breaks ties on `rowid` because a fork shares its parent's
        // millisecond. On a split set the history columns come from the project files below.
        let set = self.project.is_some();
        let sql = match set {
            true => sessions_index_sql(filter),
            false => sessions_sql(filter),
        };
        let conn = self.conn();
        let mut kept: Vec<Option<String>> = Vec::new();
        let mut out = busy::retry_store(|| {
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(args)?;
            let mut out: Vec<StoredSession> = Vec::new();
            while let Some(r) = rows.next()? {
                out.push(stored_session(r)?);
                // The file this row's history is in, from the row itself: a listing over a data
                // directory spans every project, and one handle's file is one of them.
                if set {
                    kept.push(r.get::<_, Option<String>>(27)?);
                }
            }
            Ok(out)
        })?;
        drop(conn);
        // Read after the index's lock is let go, so this call never holds two files' locks at once.
        if set {
            self.fill_history(&mut out, &kept)?;
        }
        // Newest activity first, and only once the fill is done: `kept` is in the QUERY's order,
        // so sorting before it would pair each key with another session's rows.
        out.sort_by_key(|s| std::cmp::Reverse(s.last_activity_ms));
        Ok(out)
    }

    /// Fill a set's listing from the project file each row names, one open per project. A file
    /// that is gone, or that will not open, leaves the index's empty columns: a listing over a
    /// whole data directory must not answer nothing because one project is unreadable.
    fn fill_history(&self, rows: &mut [StoredSession], keys: &[Option<String>]) -> Result<()> {
        let Some(dir) = self.shared.path.as_deref().and_then(Path::parent) else {
            return Ok(());
        };
        let mut groups: BTreeMap<Option<&str>, Vec<usize>> = BTreeMap::new();
        for (at, key) in keys.iter().enumerate() {
            let key = key.as_deref().filter(|k| !k.is_empty());
            groups.entry(key).or_default().push(at);
        }
        for (key, idxs) in groups {
            // An unkeyed row's history is in the shared file only while a directory is mid-carve,
            // where that file is the old `sessions.db`; `file_of` says which file a key is in.
            let path = match key {
                Some(k) => split::file_of(dir, k, "transcript"),
                None => split::shared_path(dir),
            };
            if self.shared.path.as_deref() == Some(path.as_path()) {
                let conn = self.conn();
                if !holds_history(&conn)? {
                    continue;
                }
                history_into(&conn, rows, &idxs)?;
            } else if let Some(open) = self.project.as_ref().and_then(|p| p.as_ref())
                && open.path.as_deref() == Some(path.as_path())
            {
                let conn = open.conn();
                history_into(&conn, rows, &idxs)?;
            } else if path.is_file() {
                // Read-only: a listing is not a writer, and another project's file is another
                // daemon's. `open_reader` cannot fail on a damaged file - sqlite reads the header
                // at the first query - so the fill is where it is caught, and its rows stay as
                // the index has them: one unreadable project must not answer nothing for the rest.
                if let Ok(reader) = Store::open_reader(&path) {
                    let _ = history_into(&reader.conn(), rows, &idxs);
                }
            }
        }
        Ok(())
    }

    /// The name on disk right now, or `None` for a session nobody has named. Read rather than
    /// remembered: a head can set a title from its own thread while a harness holds an older idea,
    /// and trusting the cached copy would overwrite it.
    pub fn title(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT title FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|t: &String| !t.is_empty()))
    }

    /// One session, or `None`, KEYED: it reads one session's rows and no others. It was
    /// `list_sessions()` and a `find`, which made every lookup of one session a walk of every
    /// session's transcripts.
    pub fn session(&self, id: &str) -> Result<Option<StoredSession>> {
        Ok(self
            .sessions_matching(" WHERE s.id = ?1", &[&id])?
            .into_iter()
            .next())
    }

    /// The sessions whose parent is `parent_id`: one indexed lookup, for the caller that needs
    /// a session's kin and not the whole store.
    pub fn children_of(&self, parent_id: &str) -> Result<Vec<StoredSession>> {
        self.sessions_matching(" WHERE s.parent_session_id = ?1", &[&parent_id])
    }

    /// A session's parent, and nothing else: `Some(None)` for a root, `None` for an id this store
    /// does not hold. For the callers that walk a parent chain, which were loading a whole
    /// `StoredSession` at every step.
    pub fn session_parent(&self, id: &str) -> Result<Option<Option<String>>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT parent_session_id FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?)
    }

    /// A session's workspace, and nothing else - `None` for an id this store does not
    /// hold. The same reasoning as [`Store::session_parent`], for the caller that only asks
    /// which folder a session belongs to.
    pub fn session_workspace(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT workspace_root FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// Which project file this session's history is in, as the INDEX records it: the id's own
    /// answer, so a caller never has to hash a folder to find one. `None` for an id this store
    /// does not hold, for a row written before the column, and for a row that names nothing -
    /// all of which a reader treats as *nothing recorded* rather than as an error.
    ///
    /// A hash of `workspace_root` is NOT this key for a session that has moved once
    /// ([`Store::import_session`] rewrites the workspace and keeps the key) or whose daemon was
    /// opened in another folder, and the file that hash names answers *no such session* rather
    /// than *wrong file*.
    pub fn session_project(&self, id: &str) -> Result<Option<String>> {
        let conn = self.conn();
        let has: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('session') WHERE name = 'project'",
            [],
            |r| r.get(0),
        )?;
        if has == 0 {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT project FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|key| !key.is_empty()))
    }

    /// Name a session, or clear its name with an empty string. `session` carries no append-only
    /// trigger and is not part of the chain: a title is metadata about a conversation, and
    /// changing it changes no prompt byte. The name's key is written in the SAME statement, so the
    /// file's unique index sees the new name at once and nothing can rename itself into a gap.
    pub fn set_title(&self, id: &str, title: &str) -> Result<()> {
        let title = title.trim();
        let named = (!title.is_empty()).then_some(title);
        let written = self.exec(
            "UPDATE session SET title = ?2, name_slug = ?3 WHERE id = ?1",
            params![id, named, named.and_then(names::name_key)],
        );
        let n = match written {
            Ok(n) => n,
            Err(e) => {
                let folder = self.session_workspace(id)?.unwrap_or_default();
                return Err(self.name_refusal(e, id, &folder, title)?);
            }
        };
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// [`Store::set_title`] for a name a person typed: refused when another live session of the
    /// same folder already answers to it, by title (case-insensitive) or by [`slug_of`], because
    /// `-r NAME` and `@NAME` must pick one. A name that reads as an id is refused too - an address
    /// and a name must not be two spellings of one answer.
    ///
    /// The refusal is the FILE's (`session_live_name`), so two renames at once cannot both win;
    /// the sentence is read back after it fires, which is why it can name the holder.
    pub fn rename_unique(&self, id: &str, title: &str) -> Result<()> {
        if title.trim().is_empty() {
            return self.set_title(id, "");
        }
        let me = self
            .session(id)?
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        // A child and an archived row are not under the rule - their names are nobody's address -
        // so only the id check applies to them, and the file has no index to refuse it.
        if me.parent_session_id.is_none() && me.archived_ms.is_none() {
            self.check_name(Some(id), &me.workspace_root, title)?;
        } else {
            names::refuse_an_id(title)?;
        }
        self.set_title(id, title)
    }

    /// Give an unnamed session `base` as its name, with `-2`, `-3`... appended until the file takes
    /// it. `None` when the session already has a name, so a default never overwrites what a person
    /// typed - including one typed between the read and the write, which is why the write itself
    /// is spelled `title IS NULL`: the loser of that race reports `None` rather than overwriting.
    pub fn name_default(&self, id: &str, base: &str) -> Result<Option<String>> {
        let base = base.trim();
        if base.is_empty() {
            return Ok(None);
        }
        let me = self
            .session(id)?
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        if me.title.as_deref().is_some_and(|t| !t.is_empty()) {
            return Ok(None);
        }
        let mut n = 1u32;
        loop {
            let name = if n == 1 {
                base.to_string()
            } else {
                format!("{base}-{n}")
            };
            let written = self.exec(
                "UPDATE session SET title = ?2, name_slug = ?3 \
                  WHERE id = ?1 AND (title IS NULL OR title = '')",
                params![id, name, names::name_key(&name)],
            );
            match written {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(name)),
                // Another session has it. The next candidate is the dash - the file said no, so
                // there is nothing to read back and nothing to guess.
                Err(e) if is_a_name_clash(&e) && n < 1000 => n += 1,
                Err(e) => return Err(self.name_refusal(e, id, &me.workspace_root, &name)?),
            }
        }
    }

    /// The conversations of `workspace` that a typed `name` means exactly: the same title
    /// (case-insensitive) or the same [`slug_of`], among the LIVE ones - an archived session is
    /// not in the list and must not answer a name a live session has taken over. Subagents are not
    /// addressed by name. [`Store::meaning`] is the whole answer, with what else a name could mean.
    pub fn named_in(&self, workspace: &str, name: &str) -> Result<Vec<StoredSession>> {
        let canon = names::canonical_folder(workspace);
        Ok(self
            .sessions_matching(
                " WHERE (s.workspace_canon = ?1 OR s.workspace_root = ?1 OR s.workspace_root = ?2) \
                  AND s.archived_ms IS NULL",
                params![canon, workspace.trim()],
            )?
            .into_iter()
            .filter(|s| {
                s.parent_session_id.is_none()
                    && s.title.as_deref().is_some_and(|t| same_name(t, name))
            })
            .collect())
    }

    /// Put a session out of sight, or bring it back - the one write [`Archived`] filters on. The
    /// row and its transcripts stay, so `session(id)` and `--session ID` still reach it; archiving
    /// twice keeps the FIRST clock, because a second archive is not a second act.
    ///
    /// Coming back is the interesting half: an archived session FREES its name, so a row that comes
    /// back to a name a live session has taken in the meantime is renamed by the counter rule, and
    /// the name it came back as is `Some`. A silent rename would be worse than the refusal, which
    /// is why this does not answer `()`.
    pub fn set_archived(
        &self,
        id: &str,
        archived: bool,
        reason: Option<&str>,
    ) -> Result<Option<String>> {
        if archived {
            let n = self.exec(
                "UPDATE session SET archived_ms = COALESCE(archived_ms, ?2), \
                 archived_reason = ?3 WHERE id = ?1",
                params![id, now_ms(), reason.unwrap_or("").trim()],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound(format!("session {id}")));
            }
            return Ok(None);
        }
        let Some(me) = self.session(id)? else {
            return Err(StoreError::NotFound(format!("session {id}")));
        };
        let name = me.title.clone().unwrap_or_default();
        let mut came_back = None;
        let mut clearing = name.clone();
        let mut n = 1u32;
        loop {
            let written = self.exec(
                "UPDATE session SET archived_ms = NULL, archived_reason = NULL, \
                 title = ?2, name_slug = ?3 WHERE id = ?1",
                params![
                    id,
                    (!clearing.is_empty()).then_some(clearing.as_str()),
                    names::name_key(&clearing)
                ],
            );
            match written {
                Ok(_) => break,
                // The same counter an auto title takes: `-2` first, so the first name in the
                // folder is never the one with a number on it.
                Err(e) if is_a_name_clash(&e) && n < 1000 => {
                    n += 1;
                    clearing = format!("{name}-{n}");
                    came_back = Some(clearing.clone());
                }
                Err(e) => return Err(self.name_refusal(e, id, &me.workspace_root, &clearing)?),
            }
        }
        Ok(came_back)
    }

    /// Turn a failed write into the sentence the name rule owes: the file refused a duplicate, so
    /// the holder is read back and named. Anything that is not a duplicate passes through.
    fn name_refusal(
        &self,
        e: rusqlite::Error,
        id: &str,
        folder: &str,
        title: &str,
    ) -> Result<StoreError> {
        if !is_a_name_clash(&e) {
            return Ok(e.into());
        }
        match self.taken_by(id, folder, title)? {
            Some(said) => Ok(StoreError::Refused(said)),
            // The holder let go between the refusal and this read. The write can be tried again,
            // and pretending a free name is taken would be a lie with a direction.
            None => Ok(StoreError::Refused(format!(
                "the name {title:?} was taken a moment ago and is free now - try it again"
            ))),
        }
    }

    /// Every session id the store knows, and whether it is out of sight: what a legacy row's
    /// parent check reads, because a parent that is archived, closed or gone is a tree whose
    /// children are over.
    pub fn session_archive_flags(&self) -> Result<HashMap<String, bool>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT id, archived_ms FROM session")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?.is_some(),
            ))
        })?;
        let mut out = HashMap::new();
        for r in rows {
            let (id, archived) = r?;
            out.insert(id, archived);
        }
        Ok(out)
    }

    /// The last activity of each named session, read from the file that holds its transcript:
    /// the last row of its newest transcript, falling back to nothing (the caller uses the
    /// session's own start). One statement per chunk, so a legacy sweep asks its candidates in
    /// one call per project file rather than one per session.
    pub fn session_last_activity_many(&self, ids: &[String]) -> Result<HashMap<String, i64>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let conn = self.at("transcript");
        for chunk in ids.chunks(400) {
            let holes = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT t.session_id, MAX((SELECT i.created_at FROM transcript_item i
                   WHERE i.transcript_id = t.id ORDER BY i.seq DESC LIMIT 1))
                   FROM transcript t WHERE t.session_id IN ({holes}) GROUP BY t.session_id"
            );
            let mut st = conn.prepare(&sql)?;
            let mut rows = st.query(rusqlite::params_from_iter(chunk.iter()))?;
            while let Some(r) = rows.next()? {
                let id: String = r.get(0)?;
                let at: Option<i64> = r.get(1)?;
                if let Some(at) = at {
                    out.insert(id, at);
                }
            }
        }
        Ok(out)
    }

    /// Every session still in the list, as the few columns an archive rule reads. No transcript
    /// is touched, so a sweep over thousands of rows costs one statement.
    pub fn unarchived_stubs(&self) -> Result<Vec<SessionStub>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, parent_session_id, origin, role, workspace_root, created_at \
               FROM session WHERE archived_ms IS NULL ORDER BY created_at, id",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(SessionStub {
                    id: r.get(0)?,
                    parent_id: r.get(1)?,
                    origin: r.get(2)?,
                    role: r.get(3)?,
                    workspace_root: r.get(4)?,
                    created_ms: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Write down who this session is for. Set once, and the `AND origin IS NULL` is the guarantee:
    /// how a session came to exist does not change.
    pub fn set_session_origin(&self, id: &str, origin: &str) -> Result<()> {
        let there: bool = self
            .conn()
            .prepare("SELECT 1 FROM session WHERE id = ?1")
            .and_then(|mut st| st.exists(params![id]))?;
        if !there {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        self.exec(
            "UPDATE session SET origin = ?2 WHERE id = ?1 AND origin IS NULL",
            params![id, origin],
        )?;
        Ok(())
    }

    /// What a session's row says its origin is, for the two readers that must not re-derive it: a
    /// fork, which inherits it, and a listing that says where a session came from.
    pub fn session_origin(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .at("session")
            .query_row(
                "SELECT origin FROM session WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Record the last turn's context on the session row, so a head that attaches after a restart
    /// can show how big the prompt is without waiting for a turn. `ledger` is the other half the
    /// ratio needs; see [`StoredSession::context_ledger`].
    pub fn set_context(
        &self,
        id: &str,
        tokens: Option<u64>,
        cached: Option<u64>,
        ledger: Option<u64>,
    ) -> Result<()> {
        // `i64` on the wire: rusqlite's `ToSql` has no `u64`, and a token count
        // that does not fit an `i64` is not a prompt this box will ever send.
        let n = self.exec(
            "UPDATE session SET context_tokens = ?2, context_cached = ?3, context_ledger = ?4 \
             WHERE id = ?1",
            params![
                id,
                tokens.map(|t| t as i64),
                cached.map(|c| c as i64),
                ledger.map(|l| l as i64)
            ],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Write the window this session plans its compaction against. A setter of its own rather than
    /// a parameter on [`Store::set_context`], because the two facts have different lifetimes.
    pub fn set_window(&self, id: &str, window: Option<u64>) -> Result<()> {
        // `i64` on the wire for the same reason `set_context` gives: rusqlite's `ToSql` has
        // no `u64`, and a window that does not fit an `i64` is not a window any server has.
        let n = self.exec(
            "UPDATE session SET context_window = ?2 WHERE id = ?1",
            params![id, window.map(|w| w as i64)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Write the fingerprint of the frozen prefix this session is seated with, where the transcript
    /// row is written and nowhere else: a later build compares it against what it would compose
    /// now.
    pub fn set_prefix_fingerprint(&self, id: &str, fingerprint: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET prefix_fingerprint = ?2 WHERE id = ?1",
            params![id, fingerprint],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Write the pair that stood automatic compaction down. A setter of its own for
    /// [`Store::set_window`]'s reason: the two facts have different lifetimes.
    pub fn set_auto_compact_stood_down(&self, id: &str, pair: Option<(u64, u64)>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET auto_compact_resident = ?2, auto_compact_after = ?3 \
             WHERE id = ?1",
            params![id, pair.map(|(r, _)| r as i64), pair.map(|(_, a)| a as i64)],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Pause this session's idle plan-check, or end the pause: `None` clears all three columns.
    pub fn set_nag_pause(&self, id: &str, pause: Option<&StoredNagPause>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET nags_paused_until = ?2, nags_paused_at = ?3, nags_paused_by = ?4
              WHERE id = ?1",
            params![
                id,
                pause.map(|p| p.until),
                pause.and_then(|p| p.at_ms),
                pause.and_then(|p| p.by.clone())
            ],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The stored plan-check pause, or `None` for none or an id this store does not hold.
    pub fn nag_pause(&self, id: &str) -> Result<Option<StoredNagPause>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT nags_paused_until, nags_paused_at, nags_paused_by FROM session
                  WHERE id = ?1",
                params![id],
                |r| {
                    let (until, at_ms, by) = (r.get::<_, Option<i64>>(0)?, r.get(1)?, r.get(2)?);
                    Ok(until.map(|until| StoredNagPause { until, at_ms, by }))
                },
            )
            .optional()?
            .flatten())
    }

    /// The session's limit state as its harness wrote it, or `None` for nothing limited.
    pub fn limit_state(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT limit_state FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Record the session's limit state, or clear it with `None`.
    pub fn set_limit_state(&self, id: &str, state: Option<&str>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET limit_state = ?2 WHERE id = ?1",
            params![id, state],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The provider this session was switched to, or `None` for one that never
    /// chose. Read rather than remembered for the reason [`Store::title`] is: another writer can
    /// change the row while a harness holds an older idea.
    pub fn provider_choice(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT provider_choice FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|s: &String| !s.is_empty()))
    }

    /// Record the provider this session was switched to, or clear it with `None`. The choice is a
    /// session's fact and not the daemon's: a switch lived in a harness, and a restart lost it.
    pub fn set_provider_choice(&self, id: &str, choice: Option<&str>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET provider_choice = ?2 WHERE id = ?1",
            params![id, choice],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The switch onto Claude Code whose conversation the engine has not been shown, as the unix ms
    /// it was made, or `None` when nothing is owed. Read rather than remembered for the reason
    /// [`Store::provider_choice`] is: it is the fact a restart must not lose, and the answer to
    /// "has Claude Code seen this conversation yet" has to come from the row.
    pub fn claude_carry_at(&self, id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT claude_carry_at FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Mark a switch owed (`Some(ms)`) or say the conversation has been carried (`None`). One column
    /// holds both states because the switch and its carry are the same fact at two moments, and the
    /// only question a reader asks is whether anything is still owed.
    pub fn set_claude_carry_at(&self, id: &str, at: Option<i64>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET claude_carry_at = ?2 WHERE id = ?1",
            params![id, at],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The switch onto Codex whose conversation its thread has not been told yet, as the unix ms
    /// it was made, or `None` when nothing is owed. The same fact as [`Store::claude_carry_at`],
    /// on its own column: the two engines owe their own carry independently.
    pub fn codex_carry_at(&self, id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT codex_carry_at FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Mark a switch onto Codex owed (`Some(ms)`) or say the conversation has been carried (`None`).
    pub fn set_codex_carry_at(&self, id: &str, at: Option<i64>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET codex_carry_at = ?2 WHERE id = ?1",
            params![id, at],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// This session's own cap on Claude Code's turns per prompt: `None` is the file's, `Some(0)` a
    /// cap the operator lifted.
    pub fn claude_max_turns(&self, id: &str) -> Result<Option<u32>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT claude_max_turns FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<u32>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_claude_max_turns(&self, id: &str, cap: Option<u32>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET claude_max_turns = ?2 WHERE id = ?1",
            params![id, cap],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Where this session's tools last ran, in `Placement::parse`'s spelling: what a reopen that
    /// names no placement starts at. `None` is not recorded, never *this box*.
    pub fn session_placement(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .at("session")
            .query_row(
                "SELECT placement FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_session_placement(&self, id: &str, placement: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET placement = ?2 WHERE id = ?1",
            params![id, placement],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Whether `/remote-control` exposed this session to the head API. Off unless turned on; a
    /// child's own row is off whatever its parent's says.
    pub fn remote_control(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT remote_control FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .is_some_and(|n| n != 0))
    }

    /// Record whether this session is exposed to the head API.
    pub fn set_remote_control(&self, id: &str, on: bool) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET remote_control = ?2 WHERE id = ?1",
            params![id, if on { 1i64 } else { 0i64 }],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// What `/priority` this session carries: the operator's own word about which of the box's
    /// server queues its model requests claim. `None` is `auto` - the reading of who is looking at
    /// it. A child's row is its own; nothing inherits a parent's word.
    pub fn priority_set(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT priority_set FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Record the operator's word. `None` writes `auto`: the row goes back to NULL rather than to
    /// a word, so a session that was never set and one that was set and cleared read the same.
    pub fn set_priority_set(&self, id: &str, set: Option<&str>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET priority_set = ?2 WHERE id = ?1",
            params![id, set],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Every session on this store with `/remote-control` on, newest activity first: what the head
    /// API lists after checking each row's daemon is up.
    pub fn remote_control_sessions(&self) -> Result<Vec<StoredSession>> {
        // A store no daemon of this build has opened yet lacks the column: nothing is exposed.
        let has_column: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM pragma_table_info('session') WHERE name = 'remote_control'",
            [],
            |r| r.get(0),
        )?;
        if has_column == 0 {
            return Ok(Vec::new());
        }
        self.sessions_matching(
            " WHERE s.remote_control != 0 AND s.archived_ms IS NULL",
            &[],
        )
    }

    /// The model this session's SUBAGENTS were told to run on, or `None` for a session that never
    /// chose - and then a spawn reads the tree's `[subagents] model`, which is what it always did.
    pub fn subagent_model(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT subagent_model FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|s: &String| !s.is_empty()))
    }

    /// The seat's tool-policy block as this session was seated with it - what the late tier
    /// carries about the tools (bash policy, roles, doors, reach, room). `None` for a session
    /// seated before the column existed or with no seat overlay: this build composes one at open.
    pub fn late_tool_notes(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT late_tool_notes FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|s: &String| !s.is_empty()))
    }

    /// Pin the seat's tool-policy block on this session, or clear it with `None`. A resumed
    /// session speaks the pinned bytes until a re-seat composes and pins the current build's.
    pub fn set_late_tool_notes(&self, id: &str, notes: Option<&str>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET late_tool_notes = ?2 WHERE id = ?1",
            params![id, notes],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Record the model this session's subagents run on, or clear it with `None`. Beside
    /// [`Store::set_provider_choice`] and for its reason: the choice belongs to the session, so a
    /// daemon that dies does not take the operator's decision with it.
    pub fn set_subagent_model(&self, id: &str, choice: Option<&str>) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET subagent_model = ?2 WHERE id = ?1",
            params![id, choice],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The cap the operator set on this session's RUNNING subagents (`/subagents N`), or `None` for
    /// a session that never set one - and then the tree's `[subagents] max_running` is in force,
    /// which is what it always was. A non-positive row reads as no override: the number can be
    /// moved but never switched off, and a hand-written 0 must not read as a cap of nothing.
    pub fn subagent_cap(&self, id: &str) -> Result<Option<usize>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT subagent_cap FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0))
    }

    /// Record the cap on this session's running subagents, or clear it with `None` - which puts the
    /// tree's `[subagents] max_running` back in force. Beside [`Store::set_subagent_model`] and for
    /// its reason: the number is the session's, so a daemon that dies does not take the operator's
    /// decision with it. Zero is refused rather than stored: the cap can be moved but not switched
    /// off, which is the config's rule for `[subagents] max_running` too.
    pub fn set_subagent_cap(&self, id: &str, cap: Option<usize>) -> Result<()> {
        let cap = match cap {
            Some(0) => {
                return Err(StoreError::Refused(
                    "a subagent cap of 0 would admit nothing; clear it instead".into(),
                ));
            }
            Some(n) => Some(i64::try_from(n).unwrap_or(i64::MAX)),
            None => None,
        };
        let n = self.exec(
            "UPDATE session SET subagent_cap = ?2 WHERE id = ?1",
            params![id, cap],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Whether the operator chose to re-seat this session at its next compaction.
    pub fn reseat_at_compaction(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT reseat_at_compaction FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .is_some_and(|n| n != 0))
    }

    /// Record or clear the operator's choice to re-seat at the next compaction.
    pub fn set_reseat_at_compaction(&self, id: &str, on: bool) -> Result<()> {
        let n = self.exec(
            "UPDATE session SET reseat_at_compaction = ?2 WHERE id = ?1",
            params![id, if on { 1i64 } else { 0i64 }],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// The SEAT that started this session, or `None` when nobody said - a row written before v65,
    /// or one opened by a door that is not a seat.
    pub fn session_starter(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT starter FROM session WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|s: &String| !s.is_empty()))
    }

    /// Every session that records a starter, as `(session, the seat that started it)`. One read,
    /// because the caller (a room's roster) asks once per rebuild and a per-row question would be
    /// one query per session on the box.
    pub fn session_starters(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, starter FROM session WHERE starter IS NOT NULL AND starter <> ''",
        )?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Say which seat started this session. Written once, by the door that opened it, and refused
    /// rather than forgotten when no such session exists: a hold silently recorded against nobody
    /// is a hold its seat never gets back.
    pub fn set_session_starter(&self, id: &str, starter: &str) -> Result<()> {
        let starter = starter.trim();
        if starter.is_empty() {
            return Err(StoreError::Refused(
                "a session's starter is the seat that opened it, and an empty one says nothing"
                    .into(),
            ));
        }
        let n = self.exec(
            "UPDATE session SET starter = ?2 WHERE id = ?1",
            params![id, starter],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// Every session this seat started, newest first: what a bridge re-derives its holds from when
    /// it starts again, so a hold is the seat's and not one process's map. A session's own row is
    /// the record - the seat is written once, at the start, by the door that opened it.
    pub fn sessions_started_by(&self, starter: &str) -> Result<Vec<Started>> {
        let starter = starter.trim();
        if starter.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.at("session");
        let mut stmt = conn.prepare(
            "SELECT id, workspace_root, created_at, archived_ms FROM session \
             WHERE starter = ?1 ORDER BY created_at DESC",
        )?;
        let mut rows = stmt.query(params![starter])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(Started {
                id: r.get(0)?,
                workspace: r.get(1)?,
                created_ms: r.get(2)?,
                archived: r.get::<_, Option<i64>>(3)?.is_some(),
            });
        }
        Ok(out)
    }

    /// The distinct providers this box's sessions were last switched to, most recently used first.
    /// A session carries only its LATEST switch, so this is what the store can honestly say about
    /// recency: the models of the sessions used most recently, then older ones, each listed once.
    pub fn recent_models(&self, limit: usize) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let filter = archived_filter(
            " WHERE s.provider_choice IS NOT NULL AND s.provider_choice <> ''",
            Archived::Any,
        );
        let mut rows = self.sessions_matching(&filter, &[])?;
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_activity_ms));
        let mut out: Vec<String> = Vec::with_capacity(limit);
        for row in rows {
            let Some(choice) = row.provider_choice.filter(|c| !c.is_empty()) else {
                continue;
            };
            if out.contains(&choice) {
                continue;
            }
            out.push(choice);
            if out.len() == limit {
                break;
            }
        }
        Ok(out)
    }

    /// The session's todo list, in the order the model last wrote it. Empty covers both "never
    /// wrote one" and "cleared it": from outside they are the same state.
    pub fn todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let json: Option<String> = self
            .at("todo")
            .query_row(
                "SELECT todos_json FROM todo WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json
            .map(|j| serde_json::from_str(&j))
            .transpose()?
            .unwrap_or_default())
    }

    /// A session by its id, or by the TITLE exactly one session has: the name a `todo` wait on
    /// another session's board carries. `None` when nothing or two sessions answer to it, because a
    /// name that fits two of them is not a board and must not be read as one.
    pub fn session_named(&self, name: &str) -> Result<Option<StoredSession>> {
        let name = name.trim();
        if self.session(name)?.is_some() {
            return self.session(name);
        }
        let mut hits: Vec<StoredSession> = self
            .list_sessions_archived(Archived::Any)?
            .into_iter()
            .filter(|s| s.title.as_deref().is_some_and(|t| t.trim() == name))
            .collect();
        match hits.len() {
            1 => Ok(hits.pop()),
            _ => Ok(None),
        }
    }

    /// Every session with a row waiting on the operator, and how many questions are open: the
    /// picker's mark, read for all sessions in one pass. Narrowed in SQL, decided in Rust.
    pub fn sessions_waiting_on_operator(&self) -> Result<BTreeMap<String, usize>> {
        let conn = self.at("todo");
        let mut st = conn.prepare(
            "SELECT session_id, todos_json FROM todo WHERE todos_json LIKE '%\"kind\":\"operator\"%'",
        )?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (id, json) = row?;
            let Ok(todos) = serde_json::from_str::<Vec<TodoItem>>(&json) else {
                continue;
            };
            let n = operator_asks(&todos).len();
            if n > 0 {
                out.insert(id, n);
            }
        }
        Ok(out)
    }

    /// Replace the session's todo list wholesale. The whole list every time  -
    /// there is no append, no reorder-by-id, no delta: the model writes what the
    /// list now is, and that is what the store holds.
    pub fn put_todos(&self, session_id: &str, todos: &[TodoItem]) -> Result<()> {
        self.put_board("todo", "session_id", session_id, todos)
    }

    /// Every job this session has recorded, ordered by when its row last moved. `handle` breaks
    /// the tie, so two jobs written in the same millisecond do not come back arbitrarily.
    pub fn jobs(&self, session_id: &str) -> Result<Vec<JobRecord>> {
        self.jobs_where(session_id, "")
    }

    /// When a job's row was last written, in wall-clock ms: for an ended job, when it ended.
    pub fn job_updated_ms(&self, session_id: &str, handle: &str) -> Result<Option<u64>> {
        let conn = self.at("job");
        let ms: Option<i64> = conn
            .query_row(
                "SELECT updated_ms FROM job WHERE session_id = ?1 AND handle = ?2",
                params![session_id, handle],
                |r| r.get(0),
            )
            .optional()?;
        Ok(ms.map(|ms| ms as u64))
    }

    /// [`Store::jobs`], narrowed by a fixed SQL condition (never a caller's text).
    fn jobs_where(&self, session_id: &str, and: &str) -> Result<Vec<JobRecord>> {
        let conn = self.at("job");
        let mut st = conn.prepare(&format!(
            "SELECT handle, command, how, state, produced, elapsed_ms, redirect
               FROM job WHERE session_id = ?1 {and} ORDER BY updated_ms, handle"
        ))?;
        let rows = st.query_map(params![session_id], |r| {
            Ok(JobRecord {
                handle: r.get(0)?,
                command: r.get(1)?,
                how: r.get(2)?,
                state: r.get(3)?,
                // `i64` out of SQLite and back into the `u64` the wire spells: rusqlite's `FromSql`
                // has no `u64`, and a byte count that does not fit an `i64` is not a job this box
                // will ever run.
                produced: r.get::<_, i64>(4)? as u64,
                elapsed_ms: r.get::<_, i64>(5)? as u64,
                redirect: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Write one job's row, replacing that handle's last one, field by field: an upsert and not an
    /// append, because the row is a job and not a log line, and a job has one state at a time.
    pub fn put_job(&self, session_id: &str, job: &JobRecord) -> Result<()> {
        self.exec(
            "INSERT INTO job
               (session_id, handle, command, how, state, produced, elapsed_ms, redirect, updated_ms,
                delivered)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)
             ON CONFLICT(session_id, handle) DO UPDATE SET
               command = CASE WHEN ?3 = '' THEN command ELSE ?3 END,
               how = CASE WHEN ?4 = '' THEN how ELSE ?4 END,
               state = ?5, produced = ?6, elapsed_ms = ?7,
               redirect = ?8, updated_ms = ?9",
            params![
                session_id,
                job.handle,
                job.command,
                job.how,
                job.state,
                job.produced as i64,
                job.elapsed_ms as i64,
                job.redirect,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// This job's ending has reached the model: set where that is true, and by a restart that said
    /// so. `put_job` never touches it.
    pub fn deliver_job(&self, session_id: &str, handle: &str) -> Result<()> {
        self.exec(
            "UPDATE job SET delivered = 1 WHERE session_id = ?1 AND handle = ?2",
            params![session_id, handle],
        )?;
        Ok(())
    }

    /// The jobs of this session that ENDED and were never delivered: what a daemon that stopped
    /// while holding a result left for the next one to say. A `running` row is not one of them.
    pub fn undelivered_jobs(&self, session_id: &str) -> Result<Vec<JobRecord>> {
        self.jobs_where(
            session_id,
            "AND state NOT IN ('running', 'detached') AND delivered = 0",
        )
    }

    /// The highest `jN` handle any job in this store was given, across every session - what a
    /// daemon seeds its handle counter above at start, so a handle is never minted twice for one
    /// session across restarts. `0` for a store with no `jN` handle.
    pub fn max_job_number(&self) -> Result<u64> {
        let conn = self.at("job");
        let mut st = conn.prepare("SELECT handle FROM job WHERE handle GLOB 'j[0-9]*'")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        let mut max = 0u64;
        for h in rows {
            if let Some(n) = h?.strip_prefix('j').and_then(|n| n.parse::<u64>().ok()) {
                max = max.max(n);
            }
        }
        Ok(max)
    }

    /// Remove a session that holds no row the MODEL was ever sent. A session with one cannot be
    /// deleted, and that is not an omission: `transcript_item` refuses a delete by trigger, so the
    /// rows this would orphan cannot go. A session holding only the operator's own offers is not
    /// one nothing may be removed from - no model ever read those - so its rows go with it.
    pub fn delete_empty_session(&self, id: &str) -> Result<()> {
        if self.session(id)?.is_none() {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        if self.model_rows_of(id)? > 0 {
            return Err(StoreError::Refused(format!(
                "session {id} holds transcript row(s) the model was sent and cannot be \
                 deleted: transcript_item carries a BEFORE DELETE trigger, because an \
                 append-only log whose history can be removed is not one. Rename it \
                 instead."
            )));
        }
        // `transcript.session_id` is a foreign key with `foreign_keys` on. One IMMEDIATE transaction
        // per file since none spans a split set: history first, so a session row never points at
        // a transcript that is gone. The rows left are the offers, and the append-only trigger is
        // dropped and put back from `sqlite_master` inside this transaction - the carve's rule: a
        // DELETE the log refuses is one that has to be made deliberately, under the write lock.
        self.write_tx_at("transcript", |tx| {
            let triggers = triggers_on(tx, &["transcript_item"])?;
            for (name, _) in &triggers {
                tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}"))?;
            }
            let gone = tx.execute(
                "DELETE FROM transcript_item WHERE transcript_id IN \
                 (SELECT id FROM transcript WHERE session_id = ?1)",
                params![id],
            );
            for (_, sql) in &triggers {
                tx.execute_batch(sql)?;
            }
            gone?;
            tx.execute("DELETE FROM transcript WHERE session_id = ?1", params![id])?;
            Ok(())
        })?;
        self.forget_session_grants(id)?;
        self.write_tx_at("session", |tx| {
            tx.execute("DELETE FROM session WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    /// How many rows of this session the model was ever sent: the count that decides whether a
    /// delete would remove history, as against the offers only a head draws.
    fn model_rows_of(&self, id: &str) -> Result<u32> {
        // The ids first, with the connection's guard released: `load_transcript` takes the same
        // connection, and one thread taking it twice is a deadlock, not a wait.
        let ids: Vec<String> = {
            let conn = self.at("transcript");
            let mut st = conn.prepare(
                "SELECT id FROM transcript WHERE session_id = ?1 ORDER BY created_at, rowid",
            )?;
            st.query_map(params![id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut n = 0u32;
        for tid in ids {
            n += self
                .load_transcript(&tid)?
                .items
                .iter()
                .filter(|(item, _, _)| item.reaches_model())
                .count() as u32;
        }
        Ok(n)
    }

    /// What a stable prefix was rendered from and by. `None` if it is not here.
    pub fn stable_prefix_meta(&self, id: &str) -> Result<Option<StablePrefixMeta>> {
        Ok(self
            .at("stable_prefix")
            .query_row(
                "SELECT dialect_sha, vocab_source, n_tokens FROM stable_prefix WHERE id = ?1",
                params![id],
                |r| {
                    Ok(StablePrefixMeta {
                        dialect_sha: r.get(0)?,
                        vocab_source: r.get(1)?,
                        n_tokens: r.get::<_, i64>(2)? as u32,
                    })
                },
            )
            .optional()?)
    }

    // Escape hatch for the tests below and for `EXPLAIN`. Read-only by convention only, which
    // is why the append-only guarantees live in triggers and not in whoever holds this.
    pub fn record_adjudication(&self, a: &NewAdjudication) -> Result<bool> {
        let changed = self.exec(
            "INSERT OR IGNORE INTO adjudication
               (request_id, session_id, turn_id, decided_ms, action, baseline, tier,
                trail_json, shown, oracle_reply, tool, arguments_json, mode, options_json, agent,
                model_verdict, verdict, verdict_by, verdict_basis, p_allow, oracle_ms,
                oracle_model, shape, shape_class, brief_sha, consulted, oracle_reading,
                effect, asked, corpus_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                     ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29,
                     ?30)",
            rusqlite::params![
                a.request_id,
                a.session_id,
                a.turn_id,
                now_ms(),
                a.action,
                a.baseline,
                a.tier,
                a.trail_json,
                a.shown,
                a.reply,
                a.tool,
                a.arguments_json,
                a.mode,
                a.options_json,
                a.agent,
                a.model_verdict,
                a.verdict,
                a.verdict_by,
                a.verdict_basis,
                a.p_allow,
                a.oracle_ms,
                a.oracle_model,
                a.shape,
                a.shape_class,
                a.brief_sha,
                a.consulted.map(|c| c as i64),
                a.oracle_reading,
                a.effect,
                a.asked as i64,
                CORPUS_VERSION,
            ],
        )?;

        Ok(changed == 1)
    }

    /// The highest decision number this session has already stored: `AdjudicatedGate` numbers
    /// requests from an in-memory counter, so a resumed session re-emits ids that are taken.
    pub fn max_adjudication_seq(&self, session_id: &str) -> Result<u64> {
        let n: Option<i64> = self.at("adjudication").query_row(
            "SELECT MAX(CAST(substr(request_id, length(?1) + 6) AS INTEGER))
               FROM adjudication WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        Ok(n.unwrap_or(0).max(0) as u64)
    }

    /// The operator's ruling on a decision already recorded. This is the LABEL and it never
    /// touches `model_verdict`: a row where the two differ is the row a fine-tune is for.
    pub fn record_operator_ruling(&self, request_id: &str, kind: &str, note: &str) -> Result<bool> {
        let now = now_ms();
        let n = self.exec(
            "UPDATE adjudication
                SET operator_kind = ?2,
                    operator_note = ?3,
                    operator_ms = ?4,
                    -- Computed from the row's own `decided_ms` rather than passed
                    -- in: the caller does not reliably know when the gate decided,
                    -- and a latency measured against the wrong zero is worse than
                    -- none.
                    operator_latency_ms = ?4 - decided_ms
              WHERE request_id = ?1 AND operator_kind IS NULL",
            rusqlite::params![request_id, kind, note, now],
        )?;

        Ok(n > 0)
    }

    /// One half of one decision's oracle exchange. `column` is matched against a closed pair
    /// rather than interpolated, so a caller cannot name an arbitrary column.
    pub fn diagnostic(&self, request_id: &str, column: &str) -> Result<Option<String>> {
        let field = match column {
            "brief" => "shown",
            "reply" => "oracle_reply",
            // `Refused`, not `Corrupt`: the store is fine and the caller named a field that
            // is not one of the two this locator answers for.
            other => {
                return Err(StoreError::Refused(format!(
                    "`{other}` is not a diagnostic field"
                )));
            }
        };
        let sql = format!("SELECT {field} FROM adjudication WHERE request_id = ?1");
        let out: Option<Option<String>> = self
            .at("adjudication")
            .query_row(&sql, rusqlite::params![request_id], |r| r.get(0))
            .optional()?;
        // Nothing flattened: a row that is not there and a column that is `NULL` are the same
        // sentence to a reader ("not recorded"), and the caller cannot act differently on them.
        Ok(out.flatten())
    }

    /// The corpus, newest first. `only_labelled` narrows to rows the operator ruled on, because
    /// "every decision" and "every decision a human checked" are different datasets.
    pub fn corpus(&self, only_labelled: bool, limit: usize) -> Result<Vec<StoredAdjudication>> {
        let cols = ADJUDICATION_COLS;
        let sql = if only_labelled {
            format!(
                "SELECT {cols} FROM adjudication WHERE operator_kind IS NOT NULL
                  ORDER BY decided_ms DESC LIMIT ?1"
            )
        } else {
            format!("SELECT {cols} FROM adjudication ORDER BY decided_ms DESC LIMIT ?1")
        };
        let conn = self.at("adjudication");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map([limit as i64], stored_adjudication)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// One decision, by the id its row carries - the read an operator's verb needs to act on what
    /// they are looking at. `None` for an id this file has no row for; the caller's own question
    /// is which file that is, and this answer is about this one.
    pub fn adjudication(&self, request_id: &str) -> Result<Option<StoredAdjudication>> {
        let sql = format!("SELECT {ADJUDICATION_COLS} FROM adjudication WHERE request_id = ?1");
        let conn = self.at("adjudication");
        let row = conn
            .query_row(&sql, rusqlite::params![request_id], stored_adjudication)
            .optional()?;
        Ok(row)
    }

    /// Shapes this operator approved for the session, under this workspace: the warm start for
    /// the shape cache. Bounded to the newest [`WARM_SHAPES_MAX`] within [`WARM_SHAPES_DAYS`], so
    /// an approval does not stand forever, and to what was approved since the project's point
    /// last moved, so the narrowing that revoked a shape revokes it across a restart too.
    pub fn approved_shapes(&self, workspace_root: &str) -> Result<Vec<(String, String)>> {
        let mut since = now_ms().saturating_sub(WARM_SHAPES_DAYS * 24 * 3600 * 1000);
        // The point's own row is where a move is written, so its instant is the last time the
        // operator said what this project is: what stood before it was approved under another
        // point. A project nobody has moved has no row and nothing to forget.
        let moved: Option<i64> = self
            .at("project_mode")
            .query_row(
                "SELECT set_at FROM project_mode WHERE root = ?1",
                [workspace_root],
                |r| r.get(0),
            )
            .optional()?;
        since = since.max(moved.unwrap_or(0));
        // The rows are the corpus's file and the workspace they belong to is the index's, so a
        // split set needs two reads instead of a JOIN: the sessions first, the rows after.
        let mine: std::collections::HashSet<String> = {
            let conn = self.conn();
            let mut st = conn.prepare("SELECT id FROM session WHERE workspace_root = ?1")?;
            let rows = st.query_map([workspace_root], |r| r.get::<_, String>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let conn = self.at("adjudication");
        let mut stmt = conn.prepare(
            "SELECT shape, shape_class, session_id
               FROM adjudication
              WHERE shape IS NOT NULL
                AND shape_class IS NOT NULL
                AND tier = 'may_approve'
                AND effect = 'admit'
                AND verdict_by LIKE 'human%'
                AND baseline NOT LIKE '%destroy%'
                AND decided_ms >= ?1
              ORDER BY decided_ms DESC",
        )?;
        let rows = stmt.query_map([since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (shape, class, session) = row?;
            if mine.contains(&session) {
                out.push((shape, class));
                if out.len() == WARM_SHAPES_MAX {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Human admits recorded before the shape column was filled in: the input to the backfill, and
    /// nothing else reads it. It carries the workspace from the session rather than assuming one.
    pub fn shapeless_human_admits(&self) -> Result<Vec<ShapelessAdmit>> {
        // [`Store::approved_shapes`]'s two reads, for its reason: the corpus and the index are one
        // file on a single-file store and two on a split set.
        let mut workspaces: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        {
            let conn = self.conn();
            let mut st = conn.prepare("SELECT id, workspace_root FROM session")?;
            let rows =
                st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, root) = row?;
                workspaces.insert(id, root);
            }
        }
        let conn = self.at("adjudication");
        let mut stmt = conn.prepare(
            "SELECT request_id, session_id, tool, arguments_json
               FROM adjudication
              WHERE shape IS NULL
                AND tier = 'may_approve'
                AND effect = 'admit'
                AND verdict_by LIKE 'human%'
              ORDER BY decided_ms ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (request_id, session_id, tool, arguments_json) = row?;
            // A row whose session the store does not hold is dropped, as a JOIN would.
            if let Some(workspace_root) = workspaces.get(&session_id) {
                out.push(ShapelessAdmit {
                    request_id,
                    workspace_root: workspace_root.clone(),
                    tool,
                    arguments_json,
                });
            }
        }
        Ok(out)
    }

    /// Write a shape onto a row that has none. `WHERE shape IS NULL` is the whole safety property:
    /// this fills a hole and never changes an answer. No class: an old row cannot say whether its
    /// answer was for the session, so the warm start must not read it.
    pub fn backfill_shape(&self, request_id: &str, shape: &str) -> Result<bool> {
        let n = self.exec(
            "UPDATE adjudication SET shape = ?2
              WHERE request_id = ?1 AND shape IS NULL",
            rusqlite::params![request_id, shape],
        )?;
        Ok(n == 1)
    }

    /// Counts for the startup disclosure: a corpus nobody can see the size of is
    /// a corpus nobody maintains.
    pub fn corpus_counts(&self) -> Result<CorpusCounts> {
        let (total, asked, measured, disagreements, model_decided) = self
            .at("adjudication")
            .query_row(&corpus_counts_sql(), [], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
        Ok(CorpusCounts {
            total: total as u64,
            decided_by_operator: asked as u64,
            // `measured` is `consulted`, not `verdict_by LIKE 'model%'`, which matches every row.
            measured: measured as u64,
            disagreements: disagreements as u64,
            model_decided: model_decided as u64,
        })
    }

    /// One autocommit write statement, taken again while the store is busy. Every write method
    /// takes this, and a retry writes once because the statement either ran or did not. The table
    /// the statement names decides the file, so no caller says it twice.
    #[track_caller]
    fn exec<P: Params + Clone>(&self, sql: &str, p: P) -> rusqlite::Result<usize> {
        busy::retry_sql(|| self.at_sql(sql).execute(sql, p.clone()))
    }

    /// `BEGIN IMMEDIATE`, the body, `COMMIT`, retried while busy. IMMEDIATE because a deferred
    /// transaction that reads first cannot upgrade its lock. Writes the index file; a body that
    /// writes a project table wants [`Store::write_tx_at`].
    #[track_caller]
    pub fn write_tx<T>(
        &self,
        body: impl FnMut(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.write_tx_at("session", body)
    }

    /// [`Store::write_tx`] on the file that holds `table`: a transaction cannot span the two files
    /// of a split set, so the caller names the one it writes - and a body that would write to both
    /// is two transactions.
    #[track_caller]
    pub fn write_tx_at<T>(
        &self,
        table: &str,
        mut body: impl FnMut(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        busy::retry_store(|| {
            let conn = self.at(table);
            let tx = rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
            let out = body(&tx)?;
            tx.commit()?;
            Ok(out)
        })
    }

    /// The connection, with the process's lock held for as long as the guard lives. A guard and
    /// not `&Connection`, because there is one connection per store file per process.
    pub fn connection(&self) -> Conn<'_> {
        self.conn()
    }

    /// [`Store::connection`] for a raw statement that names `table`: the escape hatch a caller with
    /// its own SQL needs on a split set, where the file a statement reads is not a guess.
    pub fn connection_of(&self, table: &str) -> Conn<'_> {
        self.at(table)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod split_tests;

#[cfg(test)]
mod split_coverage_tests;

#[cfg(test)]
mod corpus_tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().expect("in-memory store")
    }

    fn a_session(s: &Store) -> String {
        let id = "s-corpus-1".to_string();
        s.put_session(&SessionRecord {
            id: id.clone(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: "/tmp".into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("session");
        id
    }

    /// A resumed session must not silently drop every decision it makes: the gate numbers requests
    /// from an in-memory counter, so the store is asked for the highest id already taken.
    #[test]
    fn a_repeated_request_id_is_reported_and_the_seq_can_be_resumed_from() {
        let s = store();
        let sid = "s-42";
        assert_eq!(s.max_adjudication_seq(sid).expect("seq"), 0, "nothing yet");

        let mut a = a_decision("adj-s-42-0001", sid);
        assert!(
            s.record_adjudication(&a).expect("write"),
            "the first write lands"
        );
        // The same id again - a restarted daemon's first decision.
        a.tool = "a different call entirely".into();
        assert!(
            !s.record_adjudication(&a).expect("write"),
            "a collision must report that nothing was written"
        );

        a.request_id = "adj-s-42-0002".into();
        assert!(s.record_adjudication(&a).expect("write"));
        assert_eq!(
            s.max_adjudication_seq(sid).expect("seq"),
            2,
            "a restart seeds from here and carries on at 3"
        );
        // Another session's rows are not this one's high-water mark.
        assert_eq!(s.max_adjudication_seq("s-99").expect("seq"), 0);
    }

    fn a_decision(request_id: &str, session_id: &str) -> NewAdjudication {
        NewAdjudication {
            request_id: request_id.into(),
            session_id: session_id.into(),
            turn_id: "t-1".into(),
            action: "destroy /p/target".into(),
            baseline: "ask — destruction".into(),
            tier: "AlwaysAsk".into(),
            trail_json: "{}".into(),
            tool: "bash".into(),
            arguments_json: r#"{"command":"rm -rf /p/target"}"#.into(),
            mode: "always-ask".into(),
            options_json: "[]".into(),
            agent: "coder".into(),
            effect: "refuse".into(),
            ..Default::default()
        }
    }

    /// the exchange is on the row, and an older row says so honestly. The table already had
    /// `shown` and it held the operator's decision instead, so the reply needed its own column.
    #[test]
    fn the_oracles_brief_and_reply_round_trip_and_an_older_row_says_null() {
        let s = store();
        let session = a_session(&s);
        let mut d = a_decision("adj-r11", &session);
        d.shown = Some("brief — a file was read\ntrail: 1 operator message(s)".into());
        d.reply = Some("It follows from what was asked.\nALLOW 0".into());
        assert!(s.record_adjudication(&d).unwrap());

        let row = s.corpus(false, 10).unwrap().remove(0);
        assert!(
            row.shown.as_deref().unwrap().starts_with("brief — "),
            "{:?}",
            row.shown
        );
        assert!(
            row.reply.as_deref().unwrap().contains("ALLOW 0"),
            "{:?}",
            row.reply
        );

        // The other two facts, which are not the same as a missing column: no oracle was
        // consulted at all, and one was asked and said nothing.
        let mut quiet = a_decision("adj-quiet", &session);
        quiet.shown = None;
        quiet.reply = None;
        assert!(s.record_adjudication(&quiet).unwrap());
        let row = s
            .corpus(false, 10)
            .unwrap()
            .into_iter()
            .find(|r| r.request_id == "adj-quiet")
            .unwrap();
        assert_eq!(row.shown, None);
        assert_eq!(row.reply, None);

        // A row from an older daemon: the column is there and empty, which is why
        // `verdict_by` is what tells a reader whether anybody was asked.
        s.conn()
            .execute(
                "UPDATE adjudication SET oracle_reply = NULL WHERE request_id = 'adj-r11'",
                [],
            )
            .unwrap();
        let row = s
            .corpus(false, 10)
            .unwrap()
            .into_iter()
            .find(|r| r.request_id == "adj-r11")
            .unwrap();
        assert_eq!(row.reply, None);
        assert!(
            row.shown.is_some(),
            "the brief survives a reply that was never recorded"
        );
    }

    /// which of the four `Unsure`s it was, as a column. An oracle that ran out of budget is
    /// not one that could not be read, and a sentence could not be counted.
    #[test]
    fn the_reading_of_an_unsure_is_a_column_and_the_rate_of_each_is_a_query() {
        let s = store();
        let session = a_session(&s);
        for (i, kind) in [
            "could_not_decide",
            "between_thresholds",
            "unreadable",
            "out_of_room",
        ]
        .into_iter()
        .enumerate()
        {
            let mut d = a_decision(&format!("adj-r12-{i}"), &session);
            d.consulted = Some(true);
            d.oracle_reading = Some(kind.into());
            assert!(s.record_adjudication(&d).unwrap());
        }
        // An answered verdict: consulted, and no reading - which is what a row looks like
        // when the oracle did its job.
        let mut answered = a_decision("adj-r12-answered", &session);
        answered.consulted = Some(true);
        assert!(s.record_adjudication(&answered).unwrap());

        let rows = s.corpus(false, 20).unwrap();
        let mut seen: Vec<&str> = rows
            .iter()
            .filter(|r| r.request_id.starts_with("adj-r12-") && r.request_id != "adj-r12-answered")
            .map(|r| r.oracle_reading.as_deref().expect("a reading"))
            .collect();
        seen.sort_unstable();
        assert_eq!(
            seen,
            [
                "between_thresholds",
                "could_not_decide",
                "out_of_room",
                "unreadable"
            ]
        );
        let answered = rows
            .iter()
            .find(|r| r.request_id == "adj-r12-answered")
            .expect("the answered row");
        assert_eq!(answered.consulted, Some(true));
        assert_eq!(
            answered.oracle_reading, None,
            "an answered verdict has no reading"
        );

        // The rate of each, which is what the column exists for: one query, and the answer is a
        // count per token rather than a regex over a sentence. The guard's scope is this block.
        let counts: Vec<(String, i64)> = {
            let conn = s.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT oracle_reading, COUNT(*) FROM adjudication
                      WHERE oracle_reading IS NOT NULL GROUP BY 1 ORDER BY 1",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(
            counts,
            [
                ("between_thresholds".to_string(), 1),
                ("could_not_decide".to_string(), 1),
                ("out_of_room".to_string(), 1),
                ("unreadable".to_string(), 1),
            ]
        );

        // And a row written before the column - `NULL`, which is not any of the four. A
        // reader of the old ones goes to `model_verdict`/`verdict_basis`, and `corpus_version`
        // is what says the row is older than the question.
        s.conn()
            .execute(
                "UPDATE adjudication SET oracle_reading = NULL WHERE request_id = 'adj-r12-3'",
                [],
            )
            .unwrap();
        let row = s
            .corpus(false, 20)
            .unwrap()
            .into_iter()
            .find(|r| r.request_id == "adj-r12-3")
            .unwrap();
        assert_eq!(row.oracle_reading, None);
    }

    /// Who a session is for is written once, and a row from before the column says `NULL`, which
    /// is not "the operator's": it is nobody has said, and the reader does the falling back.
    #[test]
    fn a_sessions_origin_is_written_once_and_read_back() {
        let s = store();
        let id = a_session(&s);
        let row = |s: &Store| s.session(&id).unwrap().expect("the row");
        assert_eq!(row(&s).origin, None, "a row nobody has classified yet");

        s.set_session_origin(&id, "package").expect("the write");
        assert_eq!(row(&s).origin.as_deref(), Some("package"));
        assert_eq!(
            s.list_sessions().unwrap()[0].origin.as_deref(),
            Some("package"),
            "and the list a picker is drawn from carries it"
        );

        // Set once. How a session came to exist does not change, and a second write
        // overwriting the first would be a picker that re-groups a conversation under the person
        // using it - the row-renames-itself defect in a new column.
        s.set_session_origin(&id, "one_shot").expect("a no-op");
        assert_eq!(row(&s).origin.as_deref(), Some("package"));

        // An id this store does not hold is refused by name rather than silently written.
        assert!(s.set_session_origin("s-nobody", "operator").is_err());
    }

    /// A store from the version before gains the column and its rows read `NULL`: the migration's
    /// half of the test above, and the reason the arm is `pragma_table_info`-guarded.
    #[test]
    fn an_older_store_gains_the_origin_column_and_its_rows_say_nobody_has_said() {
        let path = std::env::temp_dir().join(format!(
            "letibot-store-v32-{}-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_file(&path);
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _clean = Clean(path.clone());

        let id;
        {
            let s = Store::open(&path).unwrap();
            id = a_session(&s);
        }
        {
            // Back to a store that predates the column, the way one on disk from an older
            // daemon is.
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute("ALTER TABLE session DROP COLUMN origin", [])
                .unwrap();
            c.execute("UPDATE schema_version SET version = 32", [])
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let v: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);

        let row = s.session(&id).unwrap().expect("the old row survived");
        assert_eq!(
            row.origin, None,
            "a row written before the column is not the operator's by fiat — it is unclassified"
        );
        // And it can be classified now, in the same store.
        s.set_session_origin(&id, "queue").expect("the write");
        assert_eq!(
            s.session(&id).unwrap().unwrap().origin.as_deref(),
            Some("queue")
        );
    }

    /// A store written before the column gains the column and says so: the v11 arm is guarded like every
    /// other one, and what is worth asserting is the reading, not that the `ALTER` ran.
    #[test]
    fn an_older_store_gains_the_reading_and_its_rows_say_null() {
        let path = std::env::temp_dir().join(format!(
            "letibot-store-v11-{}-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_file(&path);
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _clean = Clean(path.clone());

        let session;
        {
            let s = Store::open(&path).unwrap();
            session = a_session(&s);
            let mut d = a_decision("adj-before-v11", &session);
            d.consulted = Some(true);
            assert!(s.record_adjudication(&d).unwrap());
        }
        {
            // Back to a store that predates the column, the way one on disk from an older
            // daemon is.
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute("ALTER TABLE adjudication DROP COLUMN oracle_reading", [])
                .unwrap();
            c.execute("UPDATE schema_version SET version = 10", [])
                .unwrap();
        }
        let s = Store::open(&path).unwrap();
        let v: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);

        // The column is there, the old row survived, and its reading is `NULL` - which is
        // what *"this row is older than the question"* looks like. It is still readable as
        // a row; what it cannot say is which of the four it was.
        let row = s.corpus(false, 10).unwrap().remove(0);
        assert_eq!(row.request_id, "adj-before-v11");
        assert_eq!(row.consulted, Some(true));
        assert_eq!(row.oracle_reading, None);

        // And a row written now can carry one, in the same store.
        let mut d = a_decision("adj-after-v11", &session);
        d.consulted = Some(true);
        d.oracle_reading = Some("out_of_room".into());
        assert!(s.record_adjudication(&d).unwrap());
        let rows = s.corpus(false, 10).unwrap();
        let fresh = rows
            .iter()
            .find(|r| r.request_id == "adj-after-v11")
            .unwrap();
        assert_eq!(fresh.oracle_reading.as_deref(), Some("out_of_room"));
    }

    /// The warm start is exactly as wide as the session that earned it: six rows, one per bound,
    /// and only the first may come back. Each other one is a way the cache could go wrong.
    #[test]
    fn a_warm_start_carries_only_what_the_operator_themselves_approved() {
        let s = store();
        let here = a_session(&s);

        // A second project, same store - a shape approved there is not approved here.
        let elsewhere = "s-corpus-elsewhere".to_string();
        s.put_session(&SessionRecord {
            id: elsewhere.clone(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: "/other".into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("session");

        let approved = |id: &str, session: &str, shape: &str| NewAdjudication {
            tier: "may_approve".into(),
            effect: "admit".into(),
            verdict_by: Some("human:op".into()),
            baseline: "ask — intents [inspect read_file]".into(),
            shape: Some(shape.into()),
            shape_class: Some("read,host_project,reversible,free".into()),
            ..a_decision(id, session)
        };

        // The one that counts.
        s.record_adjudication(&approved("a-keep", &here, "grep -n <arg> <arg>"))
            .expect("write");
        // The guard's own admit: never learned from.
        s.record_adjudication(&NewAdjudication {
            verdict_by: Some("model oracle `qwen`".into()),
            ..approved("a-model", &here, "sed -n <arg> <arg>")
        })
        .expect("write");
        // A refusal is not an approval.
        s.record_adjudication(&NewAdjudication {
            effect: "refuse".into(),
            ..approved("a-refused", &here, "curl <arg>")
        })
        .expect("write");
        // An always-ask a human admitted was admitted for that one call.
        s.record_adjudication(&NewAdjudication {
            tier: "always_ask".into(),
            ..approved("a-alwaysask", &here, "ssh <arg>")
        })
        .expect("write");
        // A shape holes its operands, so a destructive call is never settled by one.
        s.record_adjudication(&NewAdjudication {
            baseline: "ask — intents [destroy]".into(),
            ..approved("a-destroy", &here, "rm -rf <arg>")
        })
        .expect("write");
        // Approved by the same person, in a different project.
        s.record_adjudication(&approved("a-elsewhere", &elsewhere, "cat <arg>"))
            .expect("write");

        let got = s.approved_shapes("/tmp").expect("read");
        assert_eq!(
            got,
            vec![(
                "grep -n <arg> <arg>".to_string(),
                "read,host_project,reversible,free".to_string()
            )],
            "the warm start reached past one of its bounds"
        );

        // And the other project sees its own, not this one's.
        assert_eq!(
            s.approved_shapes("/other").expect("read"),
            vec![(
                "cat <arg>".to_string(),
                "read,host_project,reversible,free".to_string()
            )]
        );
    }

    /// The warm start is bounded: an approval older than the window is not read back.
    #[test]
    fn the_warm_start_reads_only_recent_shapes() {
        let s = store();
        let here = a_session(&s);
        s.record_adjudication(&NewAdjudication {
            tier: "may_approve".into(),
            effect: "admit".into(),
            verdict_by: Some("human:op".into()),
            baseline: "ask — intents [inspect]".into(),
            shape: Some("grep -n <arg> <arg>".into()),
            shape_class: Some("read,host_project,reversible,free".into()),
            ..a_decision("a-old", &here)
        })
        .expect("write");
        assert_eq!(s.approved_shapes("/tmp").expect("read").len(), 1);
        let old = now_ms() - (WARM_SHAPES_DAYS + 1) * 24 * 3600 * 1000;
        s.exec(
            "UPDATE adjudication SET decided_ms = ?1 WHERE request_id = 'a-old'",
            rusqlite::params![old],
        )
        .expect("age the row");
        assert!(s.approved_shapes("/tmp").expect("read").is_empty());
    }

    /// A point that has moved has forgotten the shapes approved before it. The narrowing that
    /// revoked them wrote the project's own row, so a restart does not seed them again.
    #[test]
    fn a_shape_approved_before_the_point_moved_is_not_warm_started() {
        let s = store();
        let here = a_session(&s);
        let approve = |id: &str| {
            s.record_adjudication(&NewAdjudication {
                tier: "may_approve".into(),
                effect: "admit".into(),
                verdict_by: Some("human:op".into()),
                baseline: "ask — intents [inspect]".into(),
                shape: Some("grep -n <arg> <arg>".into()),
                shape_class: Some("read,host_project,reversible,free".into()),
                ..a_decision(id, &here)
            })
            .expect("write");
        };
        approve("a-before");
        // A second before the move, so this is order and not the clock's own resolution.
        s.exec(
            "UPDATE adjudication SET decided_ms = decided_ms - 1000 WHERE request_id = 'a-before'",
            [],
        )
        .expect("age the row");
        assert_eq!(s.approved_shapes("/tmp").expect("read").len(), 1);

        s.set_project_mode("/tmp", "always ask", None)
            .expect("move the point");
        assert!(
            s.approved_shapes("/tmp").expect("read").is_empty(),
            "a shape approved before the point moved was seeded again"
        );

        // A shape approved after the move stands: this is a revoke, not a blanket forget.
        approve("a-after");
        assert_eq!(s.approved_shapes("/tmp").expect("read").len(), 1);
    }

    /// A row written before the class column existed is not a usable approval: the
    /// shape alone does not say what it was approved at. Withheld rather than
    /// assumed, which costs one question and no more.
    #[test]
    fn a_shape_recorded_without_its_class_is_not_warm_started() {
        let s = store();
        let here = a_session(&s);
        s.record_adjudication(&NewAdjudication {
            tier: "may_approve".into(),
            effect: "admit".into(),
            verdict_by: Some("human:op".into()),
            baseline: "ask — intents [inspect]".into(),
            shape: Some("grep -n <arg> <arg>".into()),
            shape_class: None,
            ..a_decision("a-old", &here)
        })
        .expect("write");
        assert!(s.approved_shapes("/tmp").expect("read").is_empty());
    }

    /// The property the whole table exists for: the model's verdict and the
    /// operator's ruling are separate columns, and recording the ruling does not
    /// touch the verdict. A row where they differ is the training example.
    #[test]
    fn an_operator_ruling_never_overwrites_the_model_verdict() {
        let s = store();
        let sid = a_session(&s);

        s.record_adjudication(&NewAdjudication {
            shown: Some("<brief bytes>".into()),
            model_verdict: Some("authorised by model-oracle".into()),
            verdict: Some("allow".into()),
            verdict_by: Some("model-oracle".into()),
            p_allow: Some(0.87),
            oracle_ms: Some(310),
            asked: true,
            ..a_decision("req-1", &sid)
        })
        .expect("record");

        assert!(
            s.record_operator_ruling("req-1", "revoked", "no, not that one")
                .expect("rule")
        );

        let row = &s.corpus(false, 10).expect("corpus")[0];
        assert_eq!(
            row.model_verdict.as_deref(),
            Some("authorised by model-oracle")
        );
        assert_eq!(row.operator_kind.as_deref(), Some("revoked"));
        assert_eq!(row.operator_note.as_deref(), Some("no, not that one"));
        assert_eq!(row.shown.as_deref(), Some("<brief bytes>"));
        assert_eq!(row.p_allow, Some(0.87));
        assert!(row.asked);
        assert_eq!(row.corpus_version, CORPUS_VERSION);
        // The un-normalised input survives, so the row can be re-featurised when
        // layer A changes -- which is the reason for collecting it at all.
        assert_eq!(row.tool, "bash");
        assert!(row.arguments_json.contains("rm -rf"));
        // The latency is measured against the row's own decision time.
        assert!(row.operator_latency_ms.is_some_and(|ms| ms >= 0));
    }

    /// A decision with no oracle is still a corpus row. "Nobody asked a model"
    /// is a fact about the decision, not a reason to drop it -- those rows are
    /// what an unsure-then-human loop produces.
    #[test]
    fn a_human_only_decision_is_recorded_with_no_verdict() {
        let s = store();
        let sid = a_session(&s);

        s.record_adjudication(&NewAdjudication {
            asked: true,
            ..a_decision("req-2", &sid)
        })
        .expect("record");
        s.record_operator_ruling("req-2", "upheld", "correct to ask")
            .expect("rule");

        let row = &s.corpus(true, 10).expect("corpus")[0];
        assert!(row.shown.is_none());
        assert!(row.model_verdict.is_none());
        assert!(row.p_allow.is_none());
        assert!(row.asked);
        assert_eq!(row.operator_kind.as_deref(), Some("upheld"));
    }

    /// Writing twice for one request must not double-count, and must not erase a
    /// ruling that arrived between the two writes.
    #[test]
    fn a_repeated_write_neither_duplicates_nor_clobbers() {
        let s = store();
        let sid = a_session(&s);

        s.record_adjudication(&a_decision("req-3", &sid))
            .expect("first");
        s.record_operator_ruling("req-3", "granted", "yes")
            .expect("rule");
        s.record_adjudication(&a_decision("req-3", &sid))
            .expect("second");

        let rows = s.corpus(false, 10).expect("corpus");
        assert_eq!(rows.len(), 1, "one decision is one row");
        assert_eq!(rows[0].operator_kind.as_deref(), Some("granted"));

        // And a second ruling keeps the first: the session acted on the first.
        assert!(
            !s.record_operator_ruling("req-3", "revoked", "changed mind")
                .expect("again")
        );
        assert_eq!(
            s.corpus(false, 10).expect("corpus")[0]
                .operator_kind
                .as_deref(),
            Some("granted")
        );
    }

    /// Who decided and what it was measured against are independent counts. Reporting one number
    /// for both made a session at `always-ask` read as "412 decisions, 0 ruled on".
    #[test]
    fn counts_separate_who_decided_from_what_was_measured() {
        let s = store();
        let sid = a_session(&s);
        // `consulted` is the third axis and what `measured` reads. Here "the model said
        // something" and "an oracle was consulted" are one row shape, so the fixture sets both.
        let add = |id: &str, asked: bool, verdict: Option<&str>, rule: Option<&str>| {
            s.record_adjudication(&NewAdjudication {
                asked,
                model_verdict: verdict.map(str::to_string),
                verdict_by: verdict.map(|_| "model:test".to_string()),
                consulted: verdict.map(|_| true),
                ..a_decision(id, &sid)
            })
            .expect("record");
            if let Some(k) = rule {
                s.record_operator_ruling(id, k, "").expect("rule");
            }
        };

        // always-ask: the operator answered, no oracle existed.
        add("a1", true, None, None);
        add("a2", true, None, None);
        // automode: an oracle decided, nobody was asked.
        add("m1", false, Some("admit by model:test"), None);
        // supervised: both, and they agreed.
        add("s1", true, Some("admit by model:test"), Some("upheld"));
        // supervised: both, and they did not.
        add("s2", true, Some("admit by model:test"), Some("revoked"));
        // The row that caught the tautology: a mode admitted it, nothing was
        // asked, and `model_verdict` is still Some because `corpus()` fills it from
        // whatever decided. It must NOT count as measured.
        s.record_adjudication(&NewAdjudication {
            asked: false,
            model_verdict: Some("selected by gate:mode: the mode admits writes".into()),
            verdict_by: Some("gate:mode".into()),
            ..a_decision("m2", &sid)
        })
        .expect("record");
        // a rule settled it, nobody asked and no model was reachable.
        add("r1", false, None, None);

        let c = s.corpus_counts().expect("counts");
        assert_eq!(c.total, 7);
        assert_eq!(
            c.decided_by_operator, 4,
            "a1 a2 s1 s2 — every call a person answered"
        );
        assert_eq!(
            c.measured, 3,
            "m1 s1 s2 only — NOT m2, whose model_verdict was written by the gate"
        );
        assert_eq!(
            c.disagreements, 1,
            "s2 alone — an `upheld` is the operator AGREEING, and counting it here is the \
             defect this predicate was fixed for (R11: 1863 reported against a true 1294)"
        );
        // The count that speaks for rows written before v10. Every row here carries
        // `verdict_by: model:test`, so "a model decided" and "an oracle was consulted" agree.
        assert_eq!(c.model_decided, 3, "m1 s1 s2: a model decided these");
        // The two always-ask rows are in neither `measured` nor `disagreements` and
        // are still the primary dataset: input → the operator's decision.
        assert_eq!(
            c.total - c.decided_by_operator,
            3,
            "m1, m2 and r1: nobody was asked"
        );
    }

    /// A store written before this table existed is carried forward, not rebuilt.
    #[test]
    fn a_v4_store_migrates_and_accepts_rows() {
        let s = store();
        s.connection()
            .execute_batch("DROP TABLE adjudication; DELETE FROM schema_version;")
            .expect("unwind to v4");
        s.connection()
            .execute("INSERT INTO schema_version (version) VALUES (4)", [])
            .expect("stamp v4");
        // `None` for the path: this store was opened in memory, and what the test is
        // re-running is the MIGRATION, which does not care where the file is.
        let s = s.remigrate().expect("migrate");

        let sid = a_session(&s);
        s.record_adjudication(&a_decision("after-migration", &sid))
            .expect("record");
        assert_eq!(s.corpus_counts().expect("counts").total, 1);
    }
}

#[cfg(test)]
mod prefix_id_tests {
    use super::*;

    fn rec(vocab_source: &str) -> StablePrefixRecord {
        StablePrefixRecord {
            dialect_sha: "d".into(),
            system: "sys".into(),
            tools_json: vec!["t1".into(), "t2".into()],
            tokens: vec![1, 2, 3],
            h_init: [0; 32],
            vocab_source: vocab_source.into(),
            effort: None,
        }
    }

    /// Every id written before the byte vocabulary is the id it always was: a GGUF
    /// row hashes exactly what the old formula hashed, recomputed here by hand.
    #[test]
    fn a_gguf_rows_id_is_unchanged_and_a_byte_rows_is_its_own() {
        let mut h = Sha256::new();
        for part in ["d", "sys", "t1", "t2"] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        let old_formula = crate::ledger::hex(&h.finalize().into());
        assert_eq!(rec("/m/Qwen.gguf").id(), old_formula);
        assert_eq!(rec("").id(), old_formula);
        assert_ne!(rec("bytes:aaaaaaaaaaaa").id(), old_formula);
        assert_ne!(
            rec("bytes:aaaaaaaaaaaa").id(),
            rec("bytes:bbbbbbbbbbbb").id()
        );
    }

    /// Two efforts render two system turns, so they are two rows. `None` keeps the old id.
    #[test]
    fn two_efforts_are_two_ids() {
        let base = rec("/m/Qwen.gguf");
        let at = |e: &str| StablePrefixRecord {
            effort: Some(e.into()),
            ..base.clone()
        };
        assert_ne!(at("low").id(), at("xhigh").id());
        assert_ne!(at("low").id(), base.id());
    }
}
