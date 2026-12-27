//! What a daemon needs to know before it can open a session.
//!
//! Every field is a fact the daemon cannot invent, and there is deliberately no `Default`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_turn::Endpoint;
use serde_json::{Value, json};

use crate::dialect::Dialect;

/// Where a project's reviewers run - `[queue] reviewers` in `leticode.toml`, `--reviewers`
/// on the daemon's command line, and [`Config::reviewers`] in a session. Defined in
/// `mergequeue::settings`, because the project file is where a PROJECT says it.
pub use crate::mergequeue::settings::Reviewers;

/// The inline cap, as configuration. With no flag the generic cap is on: `[output]` in
/// `leticode.toml`, else 50 KiB / 2000 lines, so a new or plugin tool cannot flood the context.
///
/// Each cap is set by its own flag, and a cap a flag does not name is the files': `None` is "no
/// flag said anything", `Some(0)` is that cap turned off, `Some(n)` is n.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpillPolicy {
    /// `--spill-inline BYTES`. `Some(0)` takes the whole cap off - both halves, as it always has.
    pub bytes: Option<usize>,
    /// `--spill-lines LINES`, the same way, on its own cap.
    pub lines: Option<usize>,
}

impl SpillPolicy {
    /// No flag: the files, then the default. See [`Config::output_cap`].
    pub const FILES: SpillPolicy = SpillPolicy {
        bytes: None,
        lines: None,
    };

    /// `--spill-inline 0`: every payload reaches the model whole. The daemon says so at startup.
    pub const OFF: SpillPolicy = SpillPolicy {
        bytes: Some(0),
        lines: Some(0),
    };
}

/// Where a spilled payload is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpillStorage {
    /// In this process. Dies with the daemon, so `read_blob` fails across a restart; the
    /// daemon discloses that at startup. A fixture's default, so no test writes the data dir.
    Memory,
    /// Under a directory, one subdirectory per project: `<data dir>/spills` for the daemon,
    /// `--spill-dir` to move it.
    Dir(PathBuf),
}

/// The blob store for a spill root: `<data dir>/spills` gives `<data dir>/blobs`, and a
/// `--spill-dir` gets a `blobs` sibling, so a test's store never lands in the box's.
pub fn blob_dir_of(spill_root: &Path) -> PathBuf {
    spill_root
        .parent()
        .unwrap_or(spill_root)
        .join(letibot_blob::DIR)
}

/// Which role a session seats, and therefore what it can reach. Nothing widens by default
/// [`Seat::Orchestrator`] is what a `letibot` invocation already got. The role picks the tool list
/// the list's `Access` picks the backend, and that decides whether an adjudicator is required.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Seat {
    /// The `orchestrator`: `read`, `grep`, `glob`, `ask_code`, `ask_corpus`
    /// `read_spill`. Read-only backend, no gate traffic. The default.
    #[default]
    Orchestrator,
    /// The plan mode: read, search, the intent list, and the two things that make a plan a plan - `write_plan` (scoped to plan documents by taking a *name*, not a path) and `say`. Needs
    /// a writable backend and an adjudicator.
    Planner,
    /// The `researcher` with the web instead of `search_corpus`. Four of its
    /// seven seats refuse today for want of a backend; the two network ones still
    /// declare `Access::Network`, so it needs an adjudicator to be honest.
    Researcher,
    /// The `coder` without `bash`: `read`, `write`, `edit`, `grep`, `glob`
    /// `read_spill`. Writable backend.
    Coder,
    /// The only role that can run a command: the job verbs, `monitor`, and - only
    /// behind [`Config::allow_bash`] - `bash`. Confined backend, never
    /// `HostBackend::executable`.
    Runner,
    /// leticode's seat: opencode's tool union by opencode's names, `task` included, plus `bash`
    /// behind [`Config::allow_bash`]. Unconfined, on purpose - opencode has no workspace
    /// boundary, so the permission ruleset and the mode, not a jail, are the gate.
    Leticode,
    /// The merge queue's reviewer ([`letibot_tools::runtime::roles::gatekeeper`]): the read
    /// tools and, behind [`Config::allow_bash`], `bash` for `git diff`. Nothing that can author
    /// code, and never a seat a person picks - the daemon starts it (`mergequeue::GatekeeperDoor`).
    Gatekeeper,
    /// The standing notes' keeper ([`letibot_tools::runtime::roles::notes_keeper`]): the read
    /// tools and `notes`, the one writer that reaches a note. Never a seat a person picks - the
    /// daemon starts it, and the per-workspace clock that will is still deferred.
    NotesKeeper,
    /// A shadow's record ([`letibot_tools::runtime::roles::shadow`]): no tools at all. Never a seat a
    /// person picks; the daemon writes it while a shadow job judges the session it is parented to.
    Shadow,
}

/// What a session does when its seated prompt is not the one this daemon composes now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStale {
    /// Tell the head and the model; the person decides (`/reseat`).
    Ask,
    /// Carry the conversation onto the current prompt before the next turn. For seats no
    /// person answers.
    Reseat,
    /// Neither: the seat's prompt is owned elsewhere.
    Exempt,
}

impl Seat {
    /// Every seat, so a test can hold each to the properties a seat must state.
    pub const ALL: [Seat; 9] = [
        Seat::Orchestrator,
        Seat::Planner,
        Seat::Researcher,
        Seat::Coder,
        Seat::Runner,
        Seat::Leticode,
        Seat::Gatekeeper,
        Seat::NotesKeeper,
        Seat::Shadow,
    ];

    /// The seat's own answer to a stale prompt. Exhaustive on purpose: a new seat states it.
    pub fn on_stale(self) -> OnStale {
        match self {
            // The person's seats: a card they answer.
            Seat::Orchestrator
            | Seat::Planner
            | Seat::Researcher
            | Seat::Coder
            | Seat::Runner
            | Seat::Leticode => OnStale::Ask,
            // The daemon's seats: nobody reads their card.
            Seat::Gatekeeper | Seat::NotesKeeper => OnStale::Reseat,
            // A shadow's prefix is the shadow job's.
            Seat::Shadow => OnStale::Exempt,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Seat::Orchestrator => "orchestrator",
            Seat::Planner => "planner",
            Seat::Researcher => "researcher",
            Seat::Coder => "coder",
            Seat::Runner => "runner",
            Seat::Leticode => "leticode",
            Seat::Gatekeeper => letibot_sessionlog::GATEKEEPER_SEAT,
            Seat::NotesKeeper => "notes_keeper",
            Seat::Shadow => letibot_sessionlog::SHADOW_SEAT,
        }
    }

    /// Parse a `--role` value. Every unknown value names the five rather than
    /// falling back to the default: a typo that silently seated the read-only role
    /// would be an operator who thinks they have `edit` and does not.
    pub fn parse(s: &str) -> Result<Seat, String> {
        match s {
            "orchestrator" | "m1" => Ok(Seat::Orchestrator),
            "planner" | "plan" => Ok(Seat::Planner),
            "researcher" => Ok(Seat::Researcher),
            "coder" => Ok(Seat::Coder),
            "runner" => Ok(Seat::Runner),
            "leticode" | "opencode" => Ok(Seat::Leticode),
            letibot_sessionlog::GATEKEEPER_SEAT => Ok(Seat::Gatekeeper),
            "notes_keeper" | "keeper" => Ok(Seat::NotesKeeper),
            letibot_sessionlog::SHADOW_SEAT => Ok(Seat::Shadow),
            other => Err(format!(
                "unknown role `{other}`; this build has orchestrator, planner, \
                 researcher, coder, runner, leticode, gatekeeper, notes_keeper, shadow"
            )),
        }
    }

    /// Whether this seat needs a backend that can change the operator's tree. Read off the seat
    /// so the two cannot disagree; the *authoritative* answer is still the seated schemas, and
    /// this decides which constructor to call before they exist.
    pub fn needs_writable_backend(self) -> bool {
        matches!(
            self,
            // `NotesKeeper` is here for its one writer: `notes` declares `Access::Write`, and a
            // keeper that cannot repair only complains. Its SEAT keeps it from authoring code.
            Seat::Planner | Seat::Coder | Seat::Runner | Seat::Leticode | Seat::NotesKeeper
        )
    }

    /// Whether this seat needs a backend that can start processes, and therefore
    /// the boundary that goes around one.
    pub fn needs_exec_backend(self) -> bool {
        // Coder is in Runner: a role that writes code and cannot run it leaves
        // the loop open where it would have paid. `HostBackend::confined` is writable + EXEC, so this
        // adds a project-rooted boundary, not file access - and it does NOT seat `bash`.
        matches!(self, Seat::Runner | Seat::Coder | Seat::Gatekeeper)
    }

    /// The read-only grants this seat needs beyond the project. Empty here and filled from
    /// `--grant-ro`: a grant is the operator's decision, and `Grant` carries a `why` so it can be
    /// explained and revoked.
    pub fn default_grants(self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
}

/// How the daemon reaches the flowy fabric. `None` is no flowy at all - the mode
/// `docs/tool-design-brief.md` keeps - and it is the default. What is missing is looked up
/// along the usual path, and the banner says where each value came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowyConfig {
    /// The seat's name. Omitted: `$FLOWY_AGENT`, else the only seat on the box.
    pub seat: Option<String>,
    pub addr: Option<String>,
    pub token_file: Option<PathBuf>,
    /// Declare the inbox reader at the head of the log before listening. OFF by default and
    /// never implied: a reader that silently appears is a typo producing a permanently empty
    /// inbox - see `letibot_flowy::client::NodeError`.
    pub new_reader: bool,
}

/// A cloud provider for the turns - mode 3. `None` is the local server, the default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderConfig {
    /// `deepseek` | `glm` | `grok`.
    pub name: String,
    /// The model id on the wire; the preset's default when `None`.
    pub model: Option<String>,
    /// `--api-key`, for a one-off. Otherwise the environment or
    /// `~/.config/letibot/providers.toml`.
    pub api_key: Option<String>,
    /// Ask the provider to think out loud (`thinking` on GLM).
    pub thinking: bool,
}

impl ProviderConfig {
    /// A server the operator runs (`hosting = "self"` in providers.toml): a cache miss costs
    /// prefill time on their hardware, so compaction keeps the prompt warm as for the own server.
    pub fn self_hosted(&self, file: Option<&std::path::Path>) -> bool {
        letibot_provider::registry::self_hosted(&self.name, file)
    }

    /// What `providers.toml` says about a system message after the conversation's start on this
    /// door, when it says anything: `None` leaves the door's own default in force.
    pub fn mid_system(
        &self,
        file: Option<&std::path::Path>,
    ) -> Option<letibot_provider::MidSystem> {
        letibot_provider::registry::mid_system(&self.name, file)
    }

    /// Whether the file turns delta turns on for this door (`delta_turns = true`, self-hosted).
    pub fn delta_turns(&self, file: Option<&std::path::Path>) -> bool {
        letibot_provider::registry::delta_turns(&self.name, file)
    }

    /// The `X-Llama-Priority` the file pins for this door, when it pins one.
    pub fn priority(
        &self,
        file: Option<&std::path::Path>,
    ) -> Option<letibot_provider::priority::Priority> {
        letibot_provider::registry::priority(&self.name, file)
    }

    /// What this box applies to this door's prompt cache - the record transcribed from the
    /// door's page with the file's `cache_ttl_s` and `cached_price_per_mille` over it. `None` is a
    /// door with neither, which is never keep-warmed.
    pub fn cache_rule(
        &self,
        reg: &letibot_provider::registry::Registry,
    ) -> Option<letibot_provider::cache_rules::CacheRule> {
        letibot_provider::cache_rules::rule_in(&self.name, reg)
    }

    /// `keep_warm` as `providers.toml` states it for this door: `None` leaves the arithmetic to
    /// decide, `Some(false)` is the operator's word that no background request is worth it here.
    pub fn keep_warm(&self, file: Option<&std::path::Path>) -> Option<bool> {
        letibot_provider::registry::keep_warm(&self.name, file)
    }

    /// This provider's context window, from the catalogue - the same models.dev number
    /// `Harness::retune_window` moves to on `/models`, so a session that STARTS on a provider plans
    /// against the same wall. `None` when the catalogue has no number, which is honest, not large.
    /// `file` is the session's `providers.toml`: a door's own `window` is in that file, and a
    /// lookup against the box's default one answers about a door the session may not have.
    pub fn catalogue_window(
        &self,
        file: Option<&std::path::Path>,
        cat: &letibot_provider::catalogue::Catalogue,
    ) -> Option<u64> {
        letibot_provider::registry::lookup(&self.name, file)
            .ok()?
            .window(self.model.as_deref(), cat)
    }
}

/// The door a name builds on `file` - THE place a [`ProviderConfig`] is made from a
/// `[provider.<name>]` entry.
///
/// Every other door fact (`hosting`, `window`, `tail_share`, `url`, `mid_system`) is looked up
/// by the pair this carries, so a door built against a file the session does not read has the
/// wrong facts all at once. One constructor, called with the session's file, keeps a door a door
/// however a session reaches it: start, `/models`, a spawn, inheritance or `task_model`.
pub fn door_named(
    name: &str,
    model: Option<&str>,
    file: Option<&std::path::Path>,
) -> Result<ProviderConfig, String> {
    let preset = letibot_provider::registry::lookup(name.trim(), file)?;
    // A bare door name IS the door's default model, named here rather than left `None` so every
    // door downstream - the start line, the record, the stored row - says the model instead of
    // the word that stood for it.
    let model = match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => letibot_provider::name::default_model(
            preset,
            file,
            &letibot_provider::catalogue::Catalogue::load(),
        ),
    };
    Ok(ProviderConfig {
        name: preset.name.to_string(),
        model: Some(model),
        api_key: None,
        thinking: false,
    })
}

/// Where the model that answers came from, as the startup disclosure says it: four levels
/// plus the file and any fault found. A value on the config rather than a sentence composed
/// where the model is set, so the disclosure cannot go missing exactly when it was surprising.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelSource {
    /// The level that won. [`crate::leticode_config::Level::Builtin`] is the
    /// default, which is the honest answer for a daemon nothing spoke for.
    pub level: crate::leticode_config::Level,
    /// The name that level wrote, when a level wrote one. `None` for the built-in
    /// default, which is not a name somebody typed - it is the model the daemon
    /// was launched on.
    pub value: Option<String>,
    /// The file, when a file is where it came from.
    pub file: Option<PathBuf>,
    /// What the level was, in a phrase: `--provider deepseek`, `[default] in
    /// providers.toml`, `the local server this daemon was launched against`. The
    /// short form of the same fact the level names, for the sentence.
    pub origin: String,
    /// A fault found at startup: a value naming a model this box cannot reach, or an alias
    /// the command line's binding outranks. `None` is the quiet case. Carried here so the banner
    /// says it before the first turn rather than a 400 discovering it.
    pub note: Option<String>,
}

impl ModelSource {
    /// The level and where it was, as one clause: `the user level
    /// (~/.config/letibot/leticode.toml)`.
    pub fn describe(&self) -> String {
        let level = self.level.describe();
        match (&self.file, self.origin.is_empty()) {
            (Some(p), _) => format!("{level} ({})", p.display()),
            (None, true) => level.to_string(),
            (None, false) => format!("{level} — {}", self.origin),
        }
    }

    /// The precedence, in the words a reader gets, so the rule is on the
    /// screen next to the value it decided rather than in a file beside it.
    pub const ORDER: &'static str = "the command line beats the project file, the project file \
         beats the user file, the user file beats the built-in default";

    /// The whole sentence for the `session model` disclosure.
    pub fn render(&self, model: &str) -> String {
        let mut out = format!("main {model} — from {}. ", self.describe());
        out.push_str(&format!(
            "The order is: {}. The built-in default is `[default]` in \
             ~/.config/letibot/providers.toml (what `/models NAME` writes), else the local \
             server this daemon was launched against.",
            Self::ORDER
        ));
        if let Some(note) = &self.note {
            out.push(' ');
            out.push_str(note);
        }
        out
    }
}

/// The box's embedder, and what start-up has to say about it. Shared and interior-mutable because a
/// first-use fetch runs on a thread of its own: offline it waits out the retry ladder before it gives
/// up, and a daemon must open a session meanwhile. No embedder in it is the lexical score.
#[derive(Debug, Clone, Default)]
pub struct EmbedderSlot {
    inner: std::sync::Arc<SlotInner>,
}

#[derive(Debug, Default)]
struct SlotInner {
    embedder: std::sync::OnceLock<std::sync::Arc<letibot_embeddings::Embedder>>,
    /// The fetch sentence, handed out once: the first session that opens says it.
    fetch_note: std::sync::Mutex<Option<String>>,
    /// Why a section the box DID write produced no embedder. Kept rather than taken, because a tier
    /// that is silently absent is a tier nobody can fix and every session's open says it once.
    fault: std::sync::Mutex<Option<String>>,
}

impl EmbedderSlot {
    /// The tier, once the box has one.
    pub fn get(&self) -> Option<&std::sync::Arc<letibot_embeddings::Embedder>> {
        self.inner.embedder.get()
    }

    pub fn fault(&self) -> Option<String> {
        self.inner
            .fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_fault(&self, why: impl Into<String>) {
        *self.inner.fault.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.into());
    }

    /// The first-use fetch sentence, taken by the first session that opens.
    pub fn take_fetch_note(&self) -> Option<String> {
        self.inner
            .fetch_note
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn set_fetch_note(&self, said: impl Into<String>) {
        *self
            .inner
            .fetch_note
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(said.into());
    }

    /// Publish what an open produced, on whatever thread it ran on. The model's own announcement - a
    /// fetch that did happen - replaces the placeholder note the caller left before the thread ran.
    fn install(&self, found: Result<Option<std::sync::Arc<letibot_embeddings::Embedder>>, String>) {
        match found {
            Ok(Some(embedder)) => {
                if let Some(said) = embedder.take_announcement() {
                    eprintln!("  embeddings: {said}");
                    self.set_fetch_note(said);
                }
                // Already filled by another level of the same box: the first one is the tier.
                let _ = self.inner.embedder.set(embedder);
            }
            Ok(None) => {}
            Err(why) => self.set_fault(why),
        }
    }
}

/// Whether opening this section may reach the network: only the built-in model with `download` on.
/// A directory the operator named is a file read, and a URL is not opened until a text is embedded.
fn may_fetch(settings: &letibot_embeddings::Settings) -> bool {
    settings.download
        && matches!(
            settings.mode,
            letibot_embeddings::Mode::Internal { model: None }
        )
}

#[derive(Debug, Clone)]
pub struct Config {
    pub dialect: Dialect,
    /// The skills a session is STARTED with - their bodies preloaded into its prompt on top
    /// of the index every session gets. Declared, never inferred: a `task {skills}` child's
    /// spec fills it, and a child that names none inherits its parent's list at the spawn.
    pub skills: Vec<String>,
    /// The reviewer's declared list, from `[queue] reviewer_skills`: read by the daemon and
    /// handed to the review queue's session as its `skills`, so every reviewer it starts carries
    /// them. Empty is the ordinary case.
    pub reviewer_skills: Vec<String>,
    /// The alias the server reports. Recorded in `turn_metrics` and in the store
    /// several models may share one dialect.
    pub model: String,
    pub endpoint: Endpoint,
    /// The server's context window, in tokens - the wall compaction exists for. From `/props` at
    /// startup, overridable with `--context-window`; `None` when nothing said, because a window
    /// that is not known must not be invented.
    pub context_window: Option<u64>,
    /// The token an image goes where it sits, from `/props` (`serving::served_media_marker`).
    /// Fetched because the server randomises it per process, so it is a fact about the running
    /// server like `n_ctx` - and `None` here means no images on this endpoint, never a guess.
    pub media_marker: Option<String>,
    /// The `[model."…"]` block this session was seated on, when it was one: a server the operator
    /// runs, reached by name (`ModelChoice::Local`, `seat_local_model`). `None` is the daemon's own
    /// server, or a door (which is `provider`).
    ///
    /// The two are otherwise indistinguishable (`provider: None` with an endpoint) and fold
    /// differently: the daemon's own server keeps [`letibot_turn::LOCAL_TAIL_PER_MILLE`] because
    /// its `n_ctx` is allocated whole; a named entry pays for the tail in cold prefill.
    pub fleet_model: Option<String>,
    /// Compact automatically when a turn leaves less than [`Config::headroom`] of the window free -
    /// *compact when you must, as late as possible*. It gates the PRE-EMPTIVE question only: a
    /// refusal is answered through [`Config::at_the_wall`], deliberately without it.
    pub auto_compact: bool,
    /// What this session does at its wall - the wall controller's state and the last count a
    /// provider measured (`crate::wall`).
    pub wall: crate::wall::WallControl,
    /// The operator's pause of this session's idle plan-check (`/nag pause`), or `None`. On
    /// the config because the store row is written from it and read back at open. Never
    /// inherited: the open overwrites it from the child's OWN row.
    pub nags_paused: Option<letibot_sessionlog::NagPause>,
    /// Who made [`Self::nags_paused`], and when. `None` with it.
    pub nags_paused_by: Option<crate::nag_pause::PausedBy>,
    /// The GGUF the vocabulary is read from - the first shard for a split model. `None` is a
    /// daemon for a cloud provider, whose ledger uses the byte vocabulary
    /// (`letibot_tokencore::Vocab::bytes`).
    pub vocab_gguf: Option<PathBuf>,
    /// The root every read-only tool is confined to.
    pub workspace: PathBuf,
    pub socket: PathBuf,
    /// `None` keeps the transcript in memory only - usable, and honest about it. `Some` is a DATA
    /// DIRECTORY (`shared.db` and `projects/<key>.db`, § store-split.md) - or, for a test fixture
    /// only, one file, which is the pre-split shape and is told from a directory by its `.db`.
    pub store: Option<PathBuf>,
    /// The project key a data directory's project file is named by: `--project`, else the key
    /// `store_key` answers - the folder's path hash (which the daemon socket also wears) or the
    /// resumed session's own. `None` derives it from `workspace` at start.
    pub store_key: Option<String>,
    pub session_id: String,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session. Recorded into the store so a subagent tree is a fact on disk, not an
    /// id convention a picker has to reverse-engineer.
    pub parent_session_id: Option<String>,
    /// The session whose point this one takes and is held under, when that is not its parent:
    /// a review queue's reviewer takes the point of the session that put its branch up. `None`
    /// for every other child, whose ceiling is its parent's live point.
    pub point_of: Option<String>,
    /// The Claude Code seat (`cc@<project>`) whose package this daemon serves. Its sessions are
    /// that seat's children, not top-level services, so they stay out of the room.
    pub parent_seat: Option<String>,
    /// Who this session is for, as the registry knew it at open. A package created in a daemon
    /// that is not its own has no `parent_seat`, and this is how it is still known for one.
    pub session_origin: letibot_sessionlog::origin::SessionOrigin,
    /// How deep in a subagent tree this session sits - zero for a root. A config fact, not a
    /// seat fact, because the seat table can express two depths and the ruling wants a configured
    /// number between. Incremented once, at spawn, and read where `task` is seated.
    pub depth: u32,
    /// Where an HTTP head listens, or `None` for the ordinary socket-only
    /// daemon. `--http HOST:PORT`. See [`crate::httphead`].
    pub http: Option<String>,
    /// What the last metered turn cost in each side's tokens, as `(ledger, provider)`. The
    /// ledger counts a rendered prompt with its reasoning blocks; a messages provider is sent
    /// neither, so the ledger ran 1.4-1.8x high - the more a model thinks, the earlier it compacted.
    pub ledger_scale: Option<(u64, u64)>,
    /// The old pair, kept across a switch as an ESTIMATE - `None` until a session moves off
    /// the model it measured on, and cleared by any round on the new one. See [`CarriedScale`].
    pub carried_scale: Option<CarriedScale>,
    /// Whether this session's backend is rooted at `/` - opencode parity: the permission ruleset
    /// not a jail, is the gate. Set for [`Seat::Leticode`] and inherited by its subagents
    /// which re-seat to [`Seat::Coder`] without being re-confined.
    pub unconfined: bool,
    /// A human name for the session, or empty - and then a head shows the id. Deliberately
    /// not derived from the first prompt: a title guessed from content renames itself under
    /// you, and a picker whose rows rename themselves is a picker you cannot learn.
    pub title: String,
    pub owner: String,
    /// The bootstrap system prompt - message 0 of the stable prefix. the build's one fixed
    /// head, except an explicit `--system`; every note, role and seat fact lives in `system_late`.
    pub system: String,
    /// Tiers 1 and 2 only: the shared stable prefix, hashable and shareable across sessions.
    pub system_shared: String,
    /// Tier 3: session-volatile lines (scratch, view, workspace, notes listing, session-specific
    /// own lines), delivered after the shared prefix and the tool schemas.
    pub system_late: String,
    /// Compose [`Config::system`] at open, for the tools this session seats. `Some` for every
    /// session the daemon opens; `None` keeps `system` exactly as given, which is a test's fixture
    /// or the operator's `--system`.
    pub seat_overlay: Option<SeatOverlay>,
    /// What the prompt was composed from, set at open from the seated tools -
    /// `None` before. The fabric's later refreshes render for the same doors.
    pub seat_facts: Option<SeatFacts>,
    /// The operator's `prompts.toml`, loaded once at startup. `Default` (no
    /// overrides) when the file is absent or was refused - which is also the
    /// byte-identical case. See [`Prompts`].
    pub prompts: Prompts,
    /// The project's `leticode.toml`, discovered by walking up from the workspace, with the user
    /// file already merged under it. Models are configuration; permissions are not: this carries
    /// model names and nothing else, so a file cannot widen a capability.
    pub leticode: crate::leticode_config::LeticodeConfig,
    /// The user file alone, `~/.config/letibot/leticode.toml` - because [`Config::leticode`]
    /// is the merge, and a disclosure naming only the merge could not say which file set a key.
    /// This one is for the screen; the session reads the merge.
    pub leticode_user: crate::leticode_config::LeticodeConfig,
    /// Whether a session reads its project's `leticode.toml` - `false` under
    /// `--no-project-config`. Carried because one key is read per SESSION, `[memory]`, whose
    /// project is the session's own workspace ([`crate::leticode_config::memory_policy`]).
    pub read_project_config: bool,
    /// The `leticode.toml` files [`Config::leticode`] was read from, stamped when they were read:
    /// what a session's follow compares against. `None` when a caller set `leticode` itself.
    pub leticode_read: Option<LeticodeRead>,
    /// Whether `[seat] default` may place a child nobody placed in a VM. Off in a fixture, so a
    /// test on a box with a working firecode keeps its children here; the daemon turns it on.
    pub seat_default_applies: bool,
    /// The box's own directories: where its instruction file and its box-wide notes live. Read
    /// once from `$HOME` by [`Config::read_the_box`] and empty in a fixture, so a test's prompt is
    /// a function of its own files and not of whose home the suite runs in.
    pub box_dirs: crate::leticode_config::BoxDirs,
    /// The box's own skill roots (the operator's, the shared install, the data dir a model
    /// writes into), filled by [`Config::read_the_box`] and empty in a fixture. The project's two
    /// conventions are the session's workspace instead: see [`Self::skill_dirs`].
    pub box_skills: letibot_tools::builtins::skill::SkillDirs,
    /// Where the model that answers came from - the level, the file, and any fault found. An
    /// answer that lives in a file the operator has to go and read is not an answer. See
    /// [`ModelSource`].
    pub model_source: ModelSource,
    /// The canonical scale word (off, low, medium, high, max). A local dialect renders it into
    /// the prefix; a cloud door sends it as its own fields.
    pub effort: Option<String>,
    /// The local server's sampling. A cloud provider reads its own model's profile instead.
    pub sampling: Value,
    /// The `providers.toml` a provider's key, URL and profile are read from; `None` is the box's.
    pub providers_file: Option<std::path::PathBuf>,
    /// Whether this daemon keeps the model catalogue's cache fresh by fetching models.dev itself:
    /// `[catalogue] refresh` at both levels, and never when `LETIBOT_MODELS_JSON` pointed the
    /// catalogue at a file of the operator's. Set HERE by `for_the_daemon`, and off in
    /// `for_this_box`, because a fixture must not reach the network - see [`crate::catalogue_refresh`].
    pub catalogue_refresh: bool,
    /// Where this project sits, as a named point ([`letibot_tools::mode::Mode`]). Read from
    /// the per-project store, never chosen here. A separate field from [`Config::seat`] because a
    /// role says which tools are seated and a mode says what each one costs to approve.
    pub mode: letibot_tools::mode::Mode,
    /// The permission ruleset (allow/deny/ask per tool and pattern): the shipped list, then
    /// `~/.config/letibot/permission.json`, then `LETIBOT_PERMISSION`. A subagent inherits it, so
    /// its calls are governed by the same rules as its parent's.
    pub permission: letibot_tools::permission::Ruleset,
    /// The flowy seat this daemon holds, when asked to. See [`FlowyConfig`].
    pub flowy: Option<FlowyConfig>,
    /// What this session is denied below its role - a subagent's downgrade
    /// inherited by every subagent it spawns and only ever added to. `none` for
    /// a session the operator opened. See `letibot_tools::schema::Downgrade`.
    pub downgrade: letibot_tools::schema::Downgrade,
    /// What this session's own commands may see, resolved at open: the config's perimeter, or its
    /// parent's (narrowed, plus what the operator granted for the spawn). `None` before open, when
    /// the level's default table applies. Shared, so a spawn clones a handle and not a list.
    pub perimeter: Option<std::sync::Arc<letibot_tools::exec::perimeter::Perimeter>>,
    /// The paths the operator granted into this session's view mid-session, made at open and
    /// SHARED with every child: a grant on a directory covers what is under it, and one grant
    /// answering for a whole tree is one card instead of one per subagent.
    pub view_grants: Option<std::sync::Arc<letibot_tools::view::ViewGrants>>,
    /// The view grants kept in the store for this session and its review queue, read at open:
    /// `(path, writable, why)`, bound into the view before the first command runs.
    pub kept_views: Vec<(PathBuf, bool, String)>,
    /// Which search provider `web_search` gets, when the operator has not said. A configured
    /// Brave or DeepSeek key is the opt-in, and `--web-search none` turns it off. No key is no tool.
    pub web_search: Option<String>,
    /// Whether `curl` egress is attached behind `web_fetch`. Off by default: a search provider is
    /// opted into by a key the operator placed in a file, while a page fetch reads whatever the
    /// address names - the wider door - so it waits for the flag.
    pub web_fetch: bool,
    /// Where this session's tools run: the host (its own boundary), or a firecode VM - a
    /// subagent's `where`. `Host` for every session the operator opened.
    pub placement: letibot_tools::builtins::task::Placement,
    /// The bound on one arranging step of an ssh placement. `None` is `PLACE_STEP_BOUND`; a test on
    /// a loaded box raises it, since its subject is what the placement does, not how fast.
    pub place_bound: Option<std::time::Duration>,
    /// Extra arguments for `firecode up` when the placement is a VM - the
    /// operator's `--vm-arg`, verbatim, inherited by every subagent placed in a
    /// VM under this session.
    pub vm_args: Vec<String>,
    /// The tree a `firecode` placement copies, when the caller that KNOWS names one - the ONE
    /// repository the work is in. `None` is [`Config::vm_copy_source`]'s resolution, because a session
    /// is seated where a person put it, which is not always a repository.
    pub vm_source: Option<PathBuf>,
    /// The VM this session runs in when it is not its own - the project of an ancestor's
    /// firecode VM, because children live in the same VM. Set by the spawn; `Harness::open`
    /// attaches rather than boots (`FirecodeBackend::attach`).
    pub vm_attach: Option<PathBuf>,
    /// The acceptance check this session's VM runs when it is brought down -
    /// [`letibot_tools::builtins::task::TaskSpec::vm_verify`], applied at the spawn. Not inherited
    /// it is set from each spawn's own spec, so a child's gate is never its parent's by accident.
    pub vm_verify: Option<String>,
    /// Whether the spawn this session is being OPENED for has been stopped: a child's own stop,
    /// read by the placement at every step it can leave, so `job_kill` on a child that has not
    /// opened yet ends the copy, the boot and the checkout's send instead of waiting them out
    ///. [`letibot_tools::builtins::task::Stop::none`] on every session that is not a child
    /// mid-spawn.
    pub stop: letibot_tools::builtins::task::Stop,
    /// A VM session works in its workspace itself, mounted read-write (`firecode up
    /// --mount-rw`) - on a Mac, where firecode can mount. Set by `--where firecode`; `--vm-copy`
    /// turns it off. Never inherited by a child that gets a VM of its own (the spawn clears it).
    pub vm_mount: bool,
    /// Pairs every command this session runs carries, set at a spawn and read into the exec host's
    /// standing environment. Today one: a worktree child's `CARGO_TARGET_DIR`, so it shares the main
    /// tree's build cache - an env var, where a written `.cargo/config.toml` dirtied the tree.
    pub build_env: Vec<(String, String)>,
    /// Where the review queue's reviewers run - the one child whose placement is decided FOR it
    /// (`crate::sessions::gatekeeper::reviewer_placement`). `Host` is the default and the operator's
    /// ruling: a fixture must ask by name ([`Config::allow_vm_reviewers`]) to get a VM.
    pub reviewers: Reviewers,
    /// Where this daemon's merge gate runs - `[queue] gate_host`, `--gate-host`, and
    /// [`crate::mergequeue::gate::gate_host`]. `None` is this machine, which is what a fixture must
    /// get; the daemon is the one caller that reads the file.
    pub gate_host: Option<String>,
    /// How long the daemon's gate waits between two polls of a running step on that host -
    /// `[queue] gate_poll_seconds`, and [`crate::mergequeue::gate::gate_poll`]. A fixture gets
    /// the default; the daemon is the one caller that reads the project file.
    pub gate_poll: std::time::Duration,
    /// Where a gate's build cache goes and how much room its filesystem needs before a gate may
    /// start - `[queue] gate_cache_root`, `gate_cache_days` and `gate_min_free`, read by
    /// [`crate::mergequeue::gate_cache`]. A fixture gets [`crate::mergequeue::gate_cache::Policy::default`]:
    /// the placement's own `target/`, three days, and no floor at all - a test's gate must not
    /// depend on how full the box it runs on is. The daemon is the one caller that reads the file.
    pub gate_cache: crate::mergequeue::gate_cache::Policy,
    /// The daemon's one pool of reviewer machines and what it has running on them, shared by the
    /// queue's workers and the review pool. A fixture's pool probes nothing and places nowhere.
    pub review_hosts: Arc<crate::mergequeue::review::hosts::ReviewHosts>,
    /// `--reviewers-at-once N`. `None` defers to the project's `[queue] reviewers_at_once`, read
    /// per repository, and then to the placement's own number.
    pub reviewers_at_once: Option<usize>,
    /// Which machines a `host` reviewer may use, from `[queue] reviewer_hosts` or
    /// `--reviewer-hosts`. `Some(["local"])` is this machine alone, the default. `None` is
    /// every declared host. A list is exactly those hosts.
    pub reviewer_hosts: Option<Vec<String>>,
    /// The cloud provider the turns go to, when not the local server.
    pub provider: Option<ProviderConfig>,
    /// What to try when the model this session is on is OUT - `[fallback] models` in
    /// `providers.toml`, in the order written; empty is the old behaviour. Read once at startup
    /// like `[default]`, so an edit takes effect on the next daemon.
    pub fallback: Vec<String>,
    /// Per-model lists from a `leticode.toml` `[fallback]` table, keyed by the model that is out
    /// (or `provider/*`); `fallback` above is the `"*"` list they fall through to.
    pub fallback_for: std::collections::BTreeMap<String, Vec<String>>,
    /// How many consecutive model timeouts earn one of those moves. A timeout is the failure that
    /// says nothing about the model - the request never came back - so one is weather and a run of
    /// them is the model. 3 unless a session's own `leticode.toml` says otherwise.
    pub fallback_after_timeouts: u32,
    /// How many times a turn asks a reply the door cut at its output cap (`finish_reason=length`)
    /// for the rest of ITSELF before it keeps what it has and says the answer is incomplete. Each
    /// asking is a round of its own, so this is the multiplier on the round's cap. 2 unless a
    /// session's own `leticode.toml` says otherwise; `0` ends on the cut and says so.
    pub length_continuations: u32,
    /// What a session does when the provider puts a time on a usage limit: `[provider] on_limit` in
    /// a `leticode.toml`, else `switch` with a fallback list and `wait` without one. The operator's
    /// ruling is that a session never fails on a limit with a known reset.
    pub on_limit: crate::leticode_config::OnLimit,
    /// Under `switch`, a reset sooner than this is waited for on the same model rather than
    /// switched away from: `[provider] wait_if_within`. Zero never waits while a fallback is free.
    pub wait_if_within: std::time::Duration,
    /// How long the last resort waits before trying a rate limit that named NO instant again, and
    /// how many such waits it takes before the turn fails. Five minutes, three times:
    /// a limit somebody else's clock lifts is worth three more calls, and not an afternoon.
    pub limit_retry_wait: std::time::Duration,
    pub limit_retry_rounds: u32,
    /// The waits before a round is taken again after its retries were spent on a server that kept
    /// failing (5xx, refused connections), one per try: a turn left while the operator is away is
    /// not lost to an outage that passes.
    ///
    /// A fixture that names an endpoint it expects to fail must empty this, or it sits in the
    /// ladder for over an hour instead of failing. `Vec::new()` = no rungs.
    pub endpoint_waits: Vec<std::time::Duration>,
    /// The steps a park re-tries its request on before the reset, the last repeating:
    /// `[provider] limit_probe`. Empty waits for the reset alone.
    pub limit_probe: Vec<std::time::Duration>,
    /// The clock a limit park is measured by. [`LimitClock::Wall`] in a daemon, and a test hands in
    /// its own so a park of five hours is measured without sleeping through it.
    pub limit_clock: LimitClock,
    /// What the fabric block in the system prompt is, said by whoever composed
    /// it (`Sessions`): live, cached with its age, or unreachable. `None` when
    /// there is no seat, and then there is no block.
    pub fabric: Option<String>,
    /// Paths bound READ-ONLY into the confined view, from `--grant-ro`. The boundary is hermetic, so a
    /// toolchain under `$HOME` is ABSENT rather than denied - which is why `cargo` needs one of these.
    /// Read-only means readable into the transcript, so each is a decision with that consequence.
    pub grants_ro: Vec<std::path::PathBuf>,
    /// Where the merge queue's landing worktrees live - the daemon's own
    /// (`mergequeue::git::landing_root`); `None` in every fixture built with
    /// [`Config::for_this_box`], so no test reaches the box's real `~/.local/share/letibot`.
    pub landing_root: Option<std::path::PathBuf>,
    /// The daemon's notes checkout: `$LETIBOT_NOTES_REPO`, else `[notes] repo`, else
    /// `<data dir>/notes`. `None` in every fixture, which then reads and writes no project notes.
    pub notes_home: Option<std::path::PathBuf>,
    /// Whether `notes_home` came from `$LETIBOT_NOTES_REPO`, which a config key does not override.
    pub notes_home_env: bool,
    /// The directory inside a boundary that commands may write and the model is told is its
    /// scratch. The daemon's scratch root is not bound into the view, because job output lives
    /// there; set when the tools are placed, `None` for a seat with no boundary.
    pub session_scratch: Option<std::path::PathBuf>,
    /// Where this session's tools READ and run when that is not `workspace` as this box spells it: the
    /// checkout on a host, or a guest's tree, in the backend's own spelling, set when the tools are
    /// placed. The prompt's workspace line names this, or the model `cd`s where no directory is.
    pub tools_workspace: Option<String>,
    /// Where a review's own checkout is made - `<temp>/letibot-review-clones` on the daemon, a
    /// fixture's own directory when it drives reviews. One tree per ATTEMPT, so a re-seat can never
    /// touch the tree its previous reviewer is reading. `None` in every other fixture.
    pub review_clones: Option<std::path::PathBuf>,
    /// Whether this daemon runs the merge and review queues - `true` unless `--no-queue`. Wrong
    /// for a package worker: one took its repository's lease, found `main` red
    /// and put an EMERGENCY in front of a model that had never been asked about that tree.
    pub serve_queues: bool,
    /// This daemon is the box's ROOM COORDINATOR (`--room`) - a whole `harnessd` whose only
    /// job is the room: its own socket, data directory, no project, no store, and one session
    /// (`s-room-<host key>`) that arbitrates the queues. Set by `--room` and by nothing else.
    pub room: bool,
    /// Whether this daemon's sessions may join the box's room. `true` on the daemon's own
    /// path, `false` in every fixture - the same rule `landing_root` follows, and for the same
    /// reason: a fixture on a box where the operator runs a coordinator must not post into it.
    pub room_link: bool,
    /// Whether this daemon may ask the room's supervisor to restart the coordinator. `true` on
    /// the daemon's own path and `false` on the coordinator's, because the arbiter's pane is
    /// drawn by the process a restart would kill. `false` in every fixture too.
    pub restart_room: bool,
    /// Where the daemon's own logs live - `<data dir>/logs`, one directory per session. Set by
    /// [`Config::for_the_daemon`]; `None` in every fixture. They were in `<workspace>/.letibot/`
    /// and a child's workspace is its worktree, so every finished child's tree looked dirty.
    pub logs_root: Option<std::path::PathBuf>,
    /// The box's one embedder, built by [`Config::read_embeddings`] from `[embeddings]` and shared by every scorer (notes offer, near-copy gate, context-claim check, skill offer, plan, commit log, compaction's old half).
    /// No embedder in it is the lexical score, the default and every fixture.
    pub embedder: EmbedderSlot,
    /// The common-English list skill offers check description words against, from `[wordfreq]`.
    /// Empty in every fixture, which is names and keywords as evidence.
    pub wordfreq: crate::embeddings::Wordfreq,
    /// Which role this session seats. [`Seat::Orchestrator`] by default, which
    /// is what every invocation gets today. See [`Seat`].
    pub seat: Seat,
    /// `bash` stays off even behind [`Seat::Runner`], and this is the flag. A named hole, not
    /// caution: the invariant is that secret bytes never enter the transcript, the choke point
    /// that would enforce it does not exist yet, and `bash`'s result is an arbitrary byte stream.
    pub allow_bash: bool,
    /// How deep a subagent tree may go; subagents may spawn subagents up to it. Default 3. The seat
    /// names `task`; the limit is enforced at the call and refused by name, not by hiding the tool.
    pub max_subagent_depth: u32,
    /// How long a finished subagent with nothing left to do keeps its thread - ; `None`
    /// keeps it for the daemon's life. Parked as store-only rather than reaped, because a child is
    /// a session and must stay answerable: ~12 MB and two threads each, reopened by the next prompt.
    pub child_park_after: Option<std::time::Duration>,
    /// The starvation cap on held results : a result nothing in the plan waits on is held
    /// for the next turn boundary, and a turn that runs longer than this gets the batch at its next
    /// round boundary anyway. Default [`crate::delivery::HELD_RESULTS_CAP`], the operator's number.
    pub held_results_cap: std::time::Duration,
    /// How long a daemon may have been down for a session's work to be restored on its own
    /// (`crate::restart`). Under it, subagents are resumed and monitors re-armed; over it, the model is
    /// reminded instead. Default [`crate::restart::RESTORE_WITHIN`], one hour.
    pub restore_within: std::time::Duration,
    /// How long a daemon with nothing to do stays up - no head, no turn, no job, no live subagent
    /// no monitor, no queue work - and then it exits (`Sessions::idle_exit_due`), so idle daemons do
    /// not hold replaced builds for days. Default one hour; `0` keeps it up.
    pub idle_exit_after: Option<std::time::Duration>,
    /// When the bounded systemd scope this daemon runs in was made, from the unit name the bridge
    /// gives it (`scope_started_ms`). `None` outside such a scope.
    pub scope_started_ms: Option<u64>,
    /// How old that scope may get before the daemon restarts into a fresh one at an idle point
    /// (`Sessions::age_restart_due`). The scope's bound is an hour past it.
    pub restart_after: Option<std::time::Duration>,
    /// What this daemon does when its executable is replaced by another build: re-execute onto
    /// it at the first idle moment, or keep running (`[daemon] reexec_on_update`). `Never` in
    /// [`Config::for_this_box`], because a fixture's executable is the test binary.
    pub reexec_on_update: crate::reexec::Policy,
    /// Whether this daemon is a one-shot's - started for `letibot "a question"`. It changes one
    /// thing: `bash` refuses `background: true`, because no later head and no daemon would be watching
    /// when the result arrives. `cli.rs` sets it from the steps it was handed.
    pub one_shot: bool,
    /// Who decides a gated call. See [`AdjudicatorChoice`].
    pub adjudicator: AdjudicatorChoice,
    /// Where layer B lives, `HOST:PORT` speaking llama.cpp's `/completion`.
    /// Required by [`AdjudicatorChoice::Model`] and meaningless without it.
    pub oracle: Option<Endpoint>,
    /// Which model answers at that endpoint, when it is not the one doing the work.
    /// `[gatekeeper] model` in providers.toml. `None` means *the session's own model*, which stopped
    /// being right the moment the guard moved to another box: the banner announced the wrong name.
    pub oracle_model: Option<String>,
    /// The authority the operator has declared for their guard, from
    /// `[gatekeeper] intents` / `max_scope` in providers.toml. `None` is the
    /// built-in floor, which is what a box that has said nothing gets.
    pub oracle_scope: Option<letibot_tools::authorise::OracleScope>,
    /// `[gatekeeper] via`, or what the box's configuration implies when the file says nothing:
    /// who answers a card when the endpoint and the shadow both could.
    pub oracle_via: Option<crate::guard_via::Via>,
    /// The memory cap a model's tool call runs under, and the most it may take without the
    /// operator - `providers.toml`'s `[memory]`. Built-in: 64 MiB, and half of
    /// what is free.
    pub memory: letibot_tools::exec::memory::MemoryPolicy,
    /// Layer B's latency budget. The trait's default is 400ms and
    /// `ModelAdjudicator` abandons an oracle that overruns, so this is the knob
    /// that decides whether a given model can hold the seat at all.
    pub oracle_budget: std::time::Duration,
    /// How many output tokens the guard may spend on its answer. `None` is
    /// [`crate::oracle::DEFAULT_MAX_TOKENS`]. It exists for the reply cut off before a verdict
    /// (`UnsureKind::OutOfRoom`), which says to raise this - and raising it costs latency.
    pub oracle_max_tokens: Option<usize>,
    /// What the guard is asked: a verdict, or two scores the thresholds turn
    /// into one. See `crate::oracle::Question`.
    pub oracle_question: crate::oracle::Question,
    /// Start with the guard model consulted on every gated call. Only a starting value
    /// `/supervise` moves it at run time, which is why it is a flag on the gate rather than a mode.
    /// Meaningless without `oracle`, and the gate says so by name rather than pretending.
    pub supervise: bool,
    /// Whether the intent check reads the assistant's prose as well as its tools. Off by default
    /// the tool half cannot fire unless a role seating `todo`/`goal` is in use, while the prose half
    /// fires on any turn that ran no tools - the false positive that turns the check off.
    pub intent_prose: bool,
    /// providers.toml `[nudge]`: the prose half per model, `true` for `announced`. Picked by
    /// [`crate::leticode_config::by_model`]; `intent_prose` above overrides it for every model.
    pub nudge: std::collections::BTreeMap<String, bool>,
    /// providers.toml `[shadow]`: which shadow jobs run, on which model. Off unless the file
    /// turns a job on, and read once at startup so a test's config never reaches the file.
    pub shadow: crate::shadow::config::ShadowConfig,
    pub spill: SpillPolicy,
    pub spill_storage: SpillStorage,
    /// `<data dir>/spills` for the daemon, where a `--spill-dir` root is recorded for `letibot
    /// holds`. `None` in fixtures, so no test writes the data dir.
    pub spill_roots: Option<PathBuf>,
    /// The backstop, and only the backstop. How many rounds one user turn may take before the
    /// daemon stops and says so; `0` is unbounded, and it is the default, because a round count
    /// measures effort and not progress. [`Config::stall_rounds`] is the closed-loop half.
    pub max_tool_rounds: usize,
    /// How many times a round is RE-attempted when the model endpoint fails, after the first try
    /// `0` is none. The count is the ladder's length, not its rule - *what* is retryable lives in
    /// `letibot_http::retry::Policy`, so raising this is patience. Retries, not attempts.
    pub http_retries: u32,
    /// How long a turn keeps retrying when the box has no network (name resolution, no route).
    /// Those waits do not spend `http_retries`; past this the turn ends and says it was offline.
    pub http_offline_budget: std::time::Duration,
    /// How long a turn waits for a `hosting = "self"` door that is out - a refused
    /// connection, a reset before the first byte, or a `503` - before the turn ends and says so.
    /// Waits double from two seconds, capped at thirty per wait, and each ends in a cheap health
    /// probe before the prompt is sent again. `[provider] restart_budget` overrides the hour this
    /// defaults to; the field is also a fixture's seam.
    pub self_door_restart_budget: std::time::Duration,
    /// How many consecutive rounds may produce nothing new before the turn stops. A round produces
    /// nothing new when no call returned an `Ok` result this turn had not already seen
    /// ([`crate::progress`]); `0` turns the check off and leaves the round count as the only stop.
    pub stall_rounds: usize,
    /// Which engine runs this daemon's turns. `Claude` hands every turn to a `claude -p` the
    /// daemon owns: Claude Code runs its own tools, and this daemon keeps the record and the heads.
    pub engine: crate::claude_engine::Engine,
    /// Claude Code's `--permission-mode` when `--claude-permission-mode` names one; `None` follows
    /// this session's approval point ([`crate::claude_engine::permission_mode`]).
    pub claude_mode: Option<String>,
    /// Claude Code's model and, for a handed-over terminal session, its own session id.
    pub claude: crate::claude_engine::Choice,
    /// Claude Code's `--effort`, one of [`crate::claude_engine::EFFORTS`]; `None` is its default.
    /// Apart from [`Self::effort`], which a local model's own profile may have filled.
    pub claude_effort: Option<String>,
    /// `--disallowedTools` rules every claude process gets; [`crate::claude_engine::DENY`] unless
    /// `--claude-deny` names its own.
    pub claude_deny: Vec<String>,
    /// Arguments passed through to every claude process (`--claude-arg`), such as a channel flag.
    pub claude_args: Vec<String>,
    /// The label a claude-engine session's seat is drawn by; `None` is the resumed Claude Code
    /// session's own title or nick. A handed-over terminal session keeps its old address this way.
    pub claude_room_name: Option<String>,
    /// The most agentic turns one prompt may take on Claude Code (`--max-turns`): the file's
    /// `[claude] max_turns`, or what this session's own `/models … max_turns=` last set. `None` is
    /// no cap.
    pub claude_max_turns: Option<u32>,
    /// How long a metered provider may take to answer AT ALL - its response headers - before the
    /// round fails as a timeout. `None` is the provider's own ten minutes, which is right for a box
    /// that has no opinion; an operator who must react to a model API timeout sets its own patience.
    pub provider_timeout: Option<std::time::Duration>,
}

/// The clock a limit park is measured by. The daemon reads the box's own; a test hands in a fixed
/// one, so a park of five hours is measured without sleeping through it and a resume happens when
/// the test says the reset has passed.
#[derive(Debug, Clone, Default)]
pub enum LimitClock {
    /// This box's clock, the only one a daemon ever uses.
    #[default]
    Wall,
    /// A clock a test sets by hand, in Unix millis.
    Fixed(std::sync::Arc<std::sync::atomic::AtomicU64>),
}

impl LimitClock {
    pub fn now_ms(&self) -> u64 {
        match self {
            LimitClock::Wall => letibot_sessionlog::event::now_ms(),
            LimitClock::Fixed(at) => at.load(std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// A fixed clock at `ms`, for a test that drives the park - and the handle it moves.
    pub fn fixed(ms: u64) -> (LimitClock, std::sync::Arc<std::sync::atomic::AtomicU64>) {
        let handle = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(ms));
        (LimitClock::Fixed(handle.clone()), handle)
    }
}

/// Who decides a gated call. A gate that says "allowed" because nothing is wired is worse than no
/// gate, and one that refuses everything because nobody attached fails every call - so there is no
/// value that means nobody. See [`AdjudicatorChoice::parse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdjudicatorChoice {
    /// [`crate::oracle::HttpOracle`] behind [`letibot_tools::ModelAdjudicator`]. The only choice
    /// that can satisfy [`letibot_tools::mode::Prereq::Oracle`], and therefore the only one under
    /// which `automode` opens. It needs `--oracle HOST:PORT`, and `parse` refuses by name without it.
    Model,
    /// [`crate::answers::HeadAdjudicator`] over the session socket - the default for any seat that
    /// can reach the gate, because a daemon in the background with a head attached is the shape people
    /// run. A session with no head refuses at once, naming that fact, not sitting out a deadline.
    #[default]
    Head,
    /// [`letibot_tools::ConsoleAdjudicator`] over the daemon's own stdin/stderr. Right for
    /// `harnessd --prompt …` and for a daemon run in a foreground terminal, and only those: a
    /// head attached over the socket cannot answer it.
    Console,
}

impl AdjudicatorChoice {
    /// The two values this refuses are the interesting part. `none` would be a session that seats
    /// `write` and refuses every call, spelled `--role orchestrator` instead; `model` has the
    /// concept and no oracle behind it, which is the fact worth saying.
    pub fn parse(s: &str) -> Result<AdjudicatorChoice, String> {
        match s {
            "head" => Ok(AdjudicatorChoice::Head),
            "console" => Ok(AdjudicatorChoice::Console),
            "none" => Err(
                "there is no `none`. A seat with write, exec or network tools and \
                 nobody to decide is a session that starts, prints a banner, and \
                 refuses every call with `not_run` — and the model is meanwhile \
                 carrying tool definitions for capabilities it does not have. If you \
                 want a session that cannot write, pass `--role orchestrator`: it \
                 does not seat the tools, so nothing is claimed and nothing refuses."
                    .into(),
            ),
            // Wired as of the HttpOracle. It still needs `--oracle HOST:PORT`
            // `Harness::open` refuses by name when the choice is made without
            // one, rather than silently falling back to a person.
            "model" => Ok(AdjudicatorChoice::Model),
            other => Err(format!(
                "unknown adjudicator `{other}`; this build has head, console, model"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AdjudicatorChoice::Head => "head",
            AdjudicatorChoice::Console => "console",
            AdjudicatorChoice::Model => "model",
        }
    }
}

/// The sections every session gets whatever capabilities it seats: the invariant core of the
/// prompt, before any capability-conditional text.
pub const INVARIANT_SECTIONS: &[&str] = &["identity", "language", "tone"];

/// The base system prompt, composed per seat. Every sentence is true for the seat that
/// reads it: a section is a function of [`SeatFacts`], and one with nothing true to say is left out.
/// Nothing volatile beyond the scratch path - one added `<env>` line once cost a full re-prefill.
/// Invariant core first, then the capability-conditional block in a fixed order, then the
/// session-volatile sections the tier builder moves after the shared prefix.
pub const SECTION_NAMES: &[&str] = &[
    "identity",
    "language",
    "tone",
    "find_and_read",
    "edit_files",
    "working",
    "notes",
    "tree",
    "view",
    "scratch",
];

/// What a session's base prompt is composed from - the facts of its seat that the prompt has
/// sentences about. Read at open (`Harness::open_with_registry`), after the role is resolved and
/// the downgrade applied, so `tools` is what the model is actually given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeatFacts {
    /// The names of the seated tools.
    pub tools: std::collections::BTreeSet<String>,
    /// The scratch directory the backend reaches, when it has one.
    pub scratch: Option<String>,
    /// A subagent: its last reply is its parent's answer, not the operator's.
    pub subagent: bool,
    /// The workspace is a linked git worktree, whose branch the merge queue lands.
    pub worktree: bool,
    /// The tools run in a VM: [`seat_vm`] says how work leaves it.
    pub vm: bool,
    /// The filesystem view a confined session's COMMANDS run inside, in the boundary's own
    /// words ([`letibot_tools::exec::Boundary::model_brief`]). `None` where commands run on this
    /// machine's disk: for those a section would have to deny a view the session has not got.
    pub view: Option<String>,
}

impl SeatFacts {
    /// Facts naming these tools and nothing else.
    pub fn with_tools<I, S>(tools: I) -> SeatFacts
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        SeatFacts {
            tools: tools.into_iter().map(Into::into).collect(),
            ..SeatFacts::default()
        }
    }

    /// Whether `tool` is seated.
    pub fn has(&self, tool: &str) -> bool {
        self.tools.contains(tool)
    }

    /// The doors the fabric block may name for this seat.
    pub fn fabric_reach(&self) -> letibot_flowy::FabricReach {
        letibot_flowy::FabricReach {
            skill: self.has("skill"),
            flowy: self.has("flowy"),
            bash: self.has("bash"),
        }
    }
}

/// `a`, `a or b`, `a, b or c` - the seated subset of a list, spelled for a sentence.
fn either(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

/// The built-in text of one section for one seat, or `None` when the section has
/// nothing true to say there. See [`SECTION_NAMES`].
pub fn default_section(name: &str, f: &SeatFacts) -> Option<String> {
    let any_tool = !f.tools.is_empty();
    match name {
        "identity" => Some(
            "You are a careful software engineering assistant working in a checked-out source \
             tree."
                .into(),
        ),
        "language" => Some(
            "Answer in English unless the user writes in another language, in which case answer \
             in theirs."
                .into(),
        ),
        "tree" => {
            let mut s = String::new();
            if f.has("read") || f.has("grep") || f.has("glob") {
                s.push_str(
                    "Use your tools for questions about **this tree** — its files, their \
                     contents, where something is defined — rather than guessing: a file you \
                     have not read is a file you do not know. ",
                );
            }
            if f.has("transcript") {
                s.push_str(
                    "When the user refers to past work - \"remember we did that?\", \"like last \
                     time\", \"have we tried this before?\" - look it up with `transcript` before \
                     answering from memory or asking them to repeat it: a compaction replaced those \
                     turns with a summary, and the turns are still in the store",
                );
                s.push_str(match f.has("digest") {
                    true => ", with `digest` when the match is large enough to fold. ",
                    false => ". ",
                });
            }
            let web: Vec<&str> = ["`web_search`", "`web_fetch`"]
                .into_iter()
                .filter(|t| f.has(t.trim_matches('`')))
                .collect();
            if web.is_empty() {
                s.push_str(
                    "Answer questions about the world, definitions and arithmetic directly, \
                     without a tool.",
                );
            } else {
                s.push_str(&format!(
                    "Answer questions about the world, definitions and arithmetic directly; use \
                     {} when the answer depends on current facts.",
                    either(&web)
                ));
            }
            if any_tool {
                s.push_str(" When a tool finds nothing, say so; do not fill the gap from memory.");
            }
            Some(s)
        }
        "find_and_read" => (f.has("grep") && f.has("read")).then(|| {
            format!(
                "Find with `grep` and read with `read`{}. `grep` takes a `context` count and \
                 returns the numbered region around each match; `read` takes a `ranges` list for \
                 several windows of one file. To show the user lines of a file, cite them rather \
                 than copying them: an empty code fence labelled with the path and the line range \
                 (```src/main.rs:12-30, then the closing ```, nothing between) is filled with \
                 those lines, numbered as the file numbers them.",
                if f.has("bash") {
                    ", not by piping `grep -n` into `sed`"
                } else {
                    ""
                }
            )
        }),
        "edit_files" => f.has("edit").then(|| {
            format!(
                "Change files with `edit`{}{}. `edit` takes an `edits` list: several changes to \
                 one file, applied in order, all or nothing.",
                if f.has("write") { " and `write`" } else { "" },
                if f.has("bash") {
                    ", never with a script piped into a shell, which leaves the operator no diff"
                } else {
                    ""
                }
            )
        }),
        // The view is the boundary's own account of itself, relayed rather than reworded: a
        // second telling here would be a copy that drifts from the one the failure note uses.
        "view" => f.view.clone(),
        "scratch" => match &f.scratch {
            Some(path) if f.has("write") => Some(format!(
                "Your scratch directory is `{path}`. Put working files there — a generated \
                 script, a fetched page, intermediate output — rather than in the workspace or a \
                 directory you make under /tmp. Creating, writing and deleting inside it need no \
                 permission."
            )),
            _ => None,
        },
        "notes" => f.has("notes").then(|| {
            "Keep standing notes with the `notes` tool: markdown in a notes repository outside the \
             tree that the harness reads into this prompt, so a note outlives a compaction. Write one for \
             something interesting, remarkable or surprising that you would not want to \
             rediscover — not as a summary of what you did. `AGENTS.md` and the box-wide notes \
             are the operator's: read them, do not edit them. A note says what was true or \
             intended when it was written: check it against the tree before taking it as a fact \
             about now, and replace one that has gone stale."
                .to_string()
        }),
        "working" => Some(working(f)),
        "tone" => Some("Be direct. Prefer the shortest answer that is complete.".into()),
        _ => None,
    }
}

/// The `working` section: how results arrive, asking, context, stopping, the queue.
///
/// The head carries only the rules that are true of every seat (`working_head_rules`); the
/// rules that depend on the seat's own facts - jobs and children, asking, child vs root, worktree -
/// are `working_seat_rules` and ride in the late tier, so the head is one text per build.
fn working(f: &SeatFacts) -> String {
    let mut rules = working_before_head(f);
    rules.extend(working_head_rules(f));
    rules.extend(working_after_head(f));
    format_working(rules)
}

/// The `working` rules that depend on the seat's own facts, in the two halves the default
/// prompt keeps around the head rules.
fn working_seat_rules(f: &SeatFacts) -> Vec<String> {
    let mut rules = working_before_head(f);
    rules.extend(working_after_head(f));
    rules
}

fn working_before_head(f: &SeatFacts) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    // A background job is a thing the seat can follow only with the job verbs AND a shell: the
    // verbs alone are a reader's (a no-`--bash` seat keeps them - `wired.rs` holds that), and a
    // seat that can start nothing is not told how its jobs' endings arrive.
    let jobs = f.has("bash") && f.has("job_output");
    let children = f.has("task") || f.has("task_start");
    if jobs || children {
        let what = match (jobs, children) {
            (true, true) => "A background job's or a subagent's",
            (true, false) => "A background job's",
            _ => "A subagent's",
        };
        let at_once = if f.has("todo_write") {
            "if a todo row needs it or wake is \"now\""
        } else {
            "if wake is \"now\""
        };
        rules.push(format!(
            "{what} completion reaches you automatically — when your current turn ends, or at \
             once {at_once}. Do not poll or sleep waiting for it."
        ));
    }
    match (f.has("ask_user_question"), f.has("todo_write")) {
        (true, true) => rules.push(
            "`ask_user_question` blocks until the operator answers: use it when nothing else can \
             go on without them. When only one step waits on their decision, put a `wait_on` \
             with an `operator` question on that `todo_write` row and carry on with the rest of \
             the plan."
                .into(),
        ),
        (true, false) => rules.push(
            "`ask_user_question` blocks until the operator answers: use it when you cannot go on \
             without their decision."
                .into(),
        ),
        (false, true) => rules.push(
            "When a step waits on a decision only the operator can make, put a `wait_on` with an \
             `operator` question on that `todo_write` row and carry on with the rest of the plan."
                .into(),
        ),
        (false, false) => {}
    }
    rules
}

fn working_after_head(f: &SeatFacts) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    let jobs = f.has("bash") && f.has("job_output");
    let children = f.has("task") || f.has("task_start");
    if f.subagent {
        rules.push(
            "You are a subagent: your last reply is the answer the session that started you \
             receives. Keep working until the task is done or you are blocked, then reply with \
             what you did and found, or what blocks you."
                .into(),
        );
        // The hold: a child that ends its turn over a job it started has not answered, and the
        // parent is given nothing until the job ends and the child replies again
        // (`children.rs::waiting_on_jobs`). Said with the job verbs, since a child without them
        // cannot look at what it started anyway.
        if jobs {
            rules.push(letibot_tools::builtins::HELD_AND_WAIT.to_string());
        }
    } else {
        let mut waits: Vec<&str> = Vec::new();
        if jobs {
            waits.push("a job");
        }
        if children {
            waits.push("a subagent");
        }
        waits.push("the operator");
        rules.push(format!(
            "Keep working while there is something you can do. When everything left waits on {}, \
             end your turn and say in one line what it waits on. Do not restate status in place \
             of acting.",
            either(&waits)
        ));
    }
    if f.worktree {
        rules.push(
            "You work on a worktree branch: commit your work there. The merge queue lands it; \
             never push or merge it yourself."
                .into(),
        );
    } else if f.has("task_start") {
        rules.push(
            "A worktree branch is landed by the merge queue; never push or merge one yourself."
                .into(),
        );
    }
    rules
}

/// The `working` rules that are the head's own: the ask-don't-dig rule and the
/// context rule. Neither says anything a seat's own facts change.
fn working_head_rules(f: &SeatFacts) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    if f.has("ask_user_question") {
        rules.push(
            "An operator line whose referent (\"here\", \"this\", \"that one\", \"it\") is not \
             settled by the last few rows: take at most ONE cheap lookup, then ask with \
             `ask_user_question`, offering the likely meanings as options. Never search \
             transcripts, rooms, screens or the filesystem for it."
                .into(),
        );
    }
    rules.push(
        "The harness manages your context and compacts it when it must. Do not size, split or \
         stop work by how much context you think is left."
            .into(),
    );
    rules
}

fn format_working(rules: Vec<String>) -> String {
    let mut s = String::from("How work runs here:");
    for r in rules {
        s.push_str("\n- ");
        s.push_str(&r);
    }
    s
}

/// The seat-specific `working` lines for the late tier: the rules that would have made the
/// head differ by seat. `None` when this seat has no such line.
pub fn seat_working(f: &SeatFacts) -> Option<String> {
    let rules = working_seat_rules(f);
    (!rules.is_empty()).then(|| format_working(rules))
}

/// How work leaves a VM and what the guest lacks, for the late tier of a session placed in one. A
/// session that is not told probes the host's network and `.git` for a way to push.
pub fn seat_vm(f: &SeatFacts) -> Option<String> {
    if !f.vm {
        return None;
    }
    let mut s = String::from(
        "Your tools run in a VM that holds a copy of this project:\n\
         - Commit here. The commits come back to the host when the VM stops, and the session that \
         started you collects and pushes them. You cannot push from here: when the brief says to \
         push, commit and say in your reply that it is not pushed.\n\
         - Test in the VM, with its own `cargo`. A check that runs on the host or on another \
         machine cannot see commits made here: leave it to the session that collects them.\n\
         - A host file a message names is here only if it was copied in, read-only at the same \
         path. When one is missing, say so in your reply and go on without it.",
    );
    if f.has("host") {
        s.push_str(
            "\n- `host` is for a host command the brief names. Do not use it to look for files, a \
             network, a `.git` or a way to push.",
        );
    }
    Some(s)
}

/// How to offer text the person may edit before it is used: a ```proposal fence, which the heads
/// draw as an editable card. letichat gives its agent the same words (`agents/proposals.ts`).
pub const PROPOSAL_GUIDANCE: &str = "\
When you offer text for the person to accept or edit before it is used (a commit message, a pull \
request body, a reply draft, a config snippet), put it in a proposal fence:
```proposal kind=commit id=p1
Subject line

Body
```
kind is one of commit, pr, reply, config, text. id is short and unique in the conversation (p1, \
p2, ...); reuse the id when you revise the same proposal. Optional: title=\"...\".
The person can edit it in place. Their answer arrives as their own message: \"edited proposal p1 \
(commit) v1 -> v2\" with a diff and the final text, \"accepted proposal p1 (commit) v1 \
unchanged\", or \"restored proposal p1 ... to v1 as v3\". Use the final text they send, not your \
draft.
Use plain code blocks for code to read or run. Use a proposal fence only for text that is an offer.";

/// The proposal guidance for the late tier: every session a person talks to, never a subagent,
/// whose reply goes to the session that started it.
pub fn seat_proposals(f: &SeatFacts) -> Option<String> {
    (!f.subagent).then(|| PROPOSAL_GUIDANCE.to_string())
}

/// The built-in prompt for one seat, with no `prompts.toml`. What
/// [`Prompts::compose`] returns when nothing overrides anything.
pub fn default_system(f: &SeatFacts) -> String {
    Prompts::default().compose("", f)
}

/// The one fixed prompt head every session's first system message carries: the build's own
/// base prompt over every built-in tool this build ships, and nothing else. No session id, date,
/// project, path, note, model name, door list or capability shapes it, so every session on every
/// box shares its bytes and one server preamble checkpoint serves them all.
pub fn head_system() -> String {
    static HEAD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HEAD.get_or_init(|| {
        let facts = SeatFacts::with_tools(letibot_tools::head::names().iter().cloned());
        // The head is the build's fixed sections with the fixed `working` rules only; a
        // seat's own `working` lines ride in the late tier (`seat_working`).
        let mut sections: Vec<String> = Vec::new();
        for name in SECTION_NAMES {
            let part = match *name {
                "working" => Some(format_working(working_head_rules(&facts))),
                _ => default_section(name, &facts),
            };
            if let Some(part) = part {
                sections.push(part);
            }
        }
        sections.join("\n\n")
    })
    .clone()
}

/// What a session is given ON TOP of its seat, composed at open with the rest - see
/// [`Config::seat_overlay`].
#[derive(Debug, Clone, Default)]
pub struct SeatOverlay {
    /// The role profile this session is seated as, when it has one (`--role explore`, a `task
    /// {role}` child): its overlay is appended to the prompt and its `tools` narrow the seat's table
    /// ([`crate::harness::open::role_for`]). `None` is a role that is only the seat's own name.
    pub profile: Option<std::sync::Arc<letibot_tools::Profile>>,
    /// The tools the PARENT of this session had, closed over them and never widened: a profile's
    /// allowlist is applied to this as well, so a role cannot hand a child a tool its parent
    /// lacks. `None` for a session with no parent, which is every root.
    pub parent_tools: Option<Vec<String>>,
    /// The role's own paragraph (the review queue's), appended after the standing notes and
    /// after the role's overlay. `None` for every session the operator started.
    pub own: Option<String>,
    /// The session-specific part of `own` (the review queue's room handle, derived from the
    /// workspace path), carried in the volatile tier so the shared prefix stays identical.
    pub own_late: Option<String>,
    /// The fabric block, for a root session holding a seat - rendered at open, when
    /// the session's tools are known, so it names only the doors it has.
    pub fabric: Option<FabricPart>,
    /// Per-session tool facts: the bash policy, the `task` roles and doors, a reach restriction,
    /// the room beat sentence. They ride in the late tier so the head's tool schemas are one fixed
    /// text per build.
    pub tool_notes: Option<String>,
}

/// The fabric as it was read for a session, before it is rendered for the session's tools.
#[derive(Debug, Clone)]
pub enum FabricPart {
    /// Read from the node, or from the cached copy - `source` says which.
    Read {
        ctx: letibot_flowy::FabricContext,
        source: letibot_flowy::FabricSource,
    },
    /// No node and no copy: the block that says so, which names no door.
    Unreachable(String),
}

impl FabricPart {
    /// The block, naming only the doors in `reach`.
    pub fn render(&self, reach: letibot_flowy::FabricReach) -> String {
        match self {
            FabricPart::Read { ctx, source } => ctx.render(source, reach),
            FabricPart::Unreachable(block) => block.clone(),
        }
    }
}

/// The per-model system-prompt overrides, from `prompts.toml` - a separate file from
/// `providers.toml` (mode 600, rewritten by `/models NAME`) because prompt text is not a secret. Its
/// keys are [`SECTION_NAMES`], each replacing that one section in place; `system_extra` adds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompts {
    /// The `[base]` section overrides, keyed by section name. Empty overrides are dropped on
    /// load: an empty string would replace a section with nothing, and keeping it would let an
    /// empty exact block shadow the provider glob it should fall through to.
    base: BTreeMap<String, String>,
    /// The `[base] system_extra`, appended after the sections for every model.
    /// `None` when unset.
    base_extra: Option<String>,
    /// Per-model overrides, keyed by model name. A model with neither a section
    /// override nor a `system_extra` is dropped on load, for the same shadowing
    /// reason.
    models: BTreeMap<String, ModelOverrides>,
}

/// One model's overrides: the sections it replaces (in place) and the
/// `system_extra` it appends (after the base's, when there is one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ModelOverrides {
    /// Section overrides, keyed by section name.
    sections: BTreeMap<String, String>,
    /// The `system_extra` text, appended last. `None` when unset.
    system_extra: Option<String>,
}

/// The file's shape, as parsed. `deny_unknown_fields` on the top level is the report for a
/// section this daemon does not know - a `[foo]` is a parse error, not a silently ignored line.
/// The keys INSIDE a layer are captured by `flatten` and checked in [`Prompts::load`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptsFile {
    #[serde(default)]
    base: Option<BaseSection>,
    #[serde(default)]
    model: BTreeMap<String, ModelSection>,
}

/// The `[base]` layer: section overrides plus the `system_extra` appended for every model.
/// `flatten` captures the section keys so [`Prompts::load`] can refuse an unknown name by name
/// naming `system_extra` is what stops it being mistaken for one.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
struct BaseSection {
    #[serde(flatten)]
    sections: BTreeMap<String, String>,
    #[serde(default)]
    system_extra: Option<String>,
}

/// The `[model."NAME"]` layer: section overrides plus the `system_extra` appended
/// last. The same shape as [`BaseSection`], scoped to one model.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
struct ModelSection {
    #[serde(flatten)]
    sections: BTreeMap<String, String>,
    #[serde(default)]
    system_extra: Option<String>,
}

impl Prompts {
    /// The path beside `providers.toml`: the same config dir, one file over.
    pub fn path() -> PathBuf {
        letibot_provider::keys::config_file()
            .parent()
            .map(|p| p.join("prompts.toml"))
            .unwrap_or_else(|| PathBuf::from("prompts.toml"))
    }

    /// Load `prompts.toml`. A missing file is `Ok` with no overrides - the byte-identical case, not
    /// an error. A file that does not parse, or that names a section this daemon does not know, is
    /// `Err` with the parser's own message (or the section's name) and the path.
    pub fn load(path: &Path) -> Result<Prompts, String> {
        if !path.is_file() {
            return Ok(Prompts::default());
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse_text(&text, path)
    }

    /// The same reader over bytes already in hand, so `config propose` judges a proposal with the
    /// parser the daemon would have used and not with a second one.
    pub fn parse_text(text: &str, path: &Path) -> Result<Prompts, String> {
        let file: PromptsFile =
            toml::from_str(text).map_err(|e| format!("{}: {e}", path.display()))?;

        // The `[base]` layer. An unknown section name is refused by name; an empty
        // one is dropped (it would shadow the provider glob it should fall through
        // to).
        let mut base = BTreeMap::new();
        let mut base_extra = None;
        if let Some(b) = file.base {
            for (name, value) in b.sections {
                if !is_known_section(&name) {
                    return Err(format!(
                        "{}: unknown section name `{name}` in [base]",
                        path.display()
                    ));
                }
                if !value.is_empty() {
                    base.insert(name, value);
                }
            }
            base_extra = b.system_extra.filter(|e| !e.is_empty());
        }

        // The per-model layers, the same rules per block.
        let mut models = BTreeMap::new();
        for (name, m) in file.model {
            let mut sections = BTreeMap::new();
            for (section, value) in m.sections {
                if !is_known_section(&section) {
                    return Err(format!(
                        "{}: unknown section name `{section}` in [model.\"{name}\"]",
                        path.display()
                    ));
                }
                if !value.is_empty() {
                    sections.insert(section, value);
                }
            }
            let system_extra = m.system_extra.filter(|e| !e.is_empty());
            if !sections.is_empty() || system_extra.is_some() {
                models.insert(
                    name,
                    ModelOverrides {
                        sections,
                        system_extra,
                    },
                );
            }
        }

        Ok(Prompts {
            base,
            base_extra,
            models,
        })
    }

    /// The composed system prompt for one model on one seat: the sections that have something true to
    /// say for `seat`, each replaced in place by the model's override, else the provider glob's, else
    /// `[base]`'s, then `system_extra` last. With no file it is `default_system` byte for byte.
    pub fn compose(&self, model_name: &str, seat: &SeatFacts) -> String {
        self.compose_except(model_name, seat, &[])
    }

    /// [`Prompts::compose`] without the named sections - what a tier that moves those sections
    /// elsewhere still takes from the operator's overrides.
    pub fn compose_except(&self, model_name: &str, seat: &SeatFacts, skip: &[&str]) -> String {
        let exact = self.models.get(model_name);
        let glob = model_name
            .split_once('/')
            .map(|(provider, _)| format!("{provider}/*"))
            .and_then(|g| self.models.get(&g));

        let sections: Vec<String> = SECTION_NAMES
            .iter()
            .filter(|name| !skip.contains(name))
            .filter_map(|name| self.section(model_name, name, seat))
            .collect();
        let mut result = sections.join("\n\n");

        // The `[base] system_extra`, appended for every model.
        if let Some(extra) = self.base_extra.as_deref() {
            result.push_str("\n\n");
            result.push_str(extra);
        }
        // The model's `system_extra`, appended last: the exact block's, else the
        // glob's.
        let extra = exact
            .and_then(|m| m.system_extra.as_deref())
            .or_else(|| glob.and_then(|m| m.system_extra.as_deref()));
        if let Some(extra) = extra {
            result.push_str("\n\n");
            result.push_str(extra);
        }

        result
    }

    /// The operator's prompt overrides as late-tier text: `prompts.toml` is a box's file
    /// and a model's sections, so they cannot shape the head every session shares. Empty when
    /// the file overrides nothing.
    pub fn overrides_text(&self, model_name: &str) -> Option<String> {
        let exact = self.models.get(model_name);
        let glob = model_name
            .split_once('/')
            .map(|(provider, _)| format!("{provider}/*"))
            .and_then(|g| self.models.get(&g));
        let mut parts: Vec<String> = Vec::new();
        for name in SECTION_NAMES {
            if let Some(value) = exact
                .and_then(|m| m.sections.get(*name))
                .or_else(|| glob.and_then(|m| m.sections.get(*name)))
                .or_else(|| self.base.get(*name))
            {
                parts.push(format!("[{name}]\n{value}"));
            }
        }
        if let Some(extra) = self.base_extra.as_deref() {
            parts.push(extra.to_string());
        }
        let extra = exact
            .and_then(|m| m.system_extra.as_deref())
            .or_else(|| glob.and_then(|m| m.system_extra.as_deref()));
        if let Some(extra) = extra {
            parts.push(extra.to_string());
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!(
                "Operator prompt overrides (`prompts.toml`) for this model, which supersede the \
                 head's own words:\n\n{}",
                parts.join("\n\n")
            ))
        }
    }

    /// One section as the operator's overrides leave it: the default when nothing replaces it.
    pub fn section(&self, model_name: &str, name: &str, seat: &SeatFacts) -> Option<String> {
        let default = default_section(name, seat)?;
        let exact = self.models.get(model_name);
        let glob = model_name
            .split_once('/')
            .map(|(provider, _)| format!("{provider}/*"))
            .and_then(|g| self.models.get(&g));
        Some(
            exact
                .and_then(|m| m.sections.get(name))
                .or_else(|| glob.and_then(|m| m.sections.get(name)))
                .or_else(|| self.base.get(name))
                .cloned()
                .unwrap_or(default),
        )
    }
}

/// Whether `name` is a section of the base prompt, per [`SECTION_NAMES`].
fn is_known_section(name: &str) -> bool {
    SECTION_NAMES.contains(&name)
}

/// A sixteenth of `w`, floored at 2k and capped at a quarter - see
/// [`Config::headroom`] for why each bound is there. One spelling, because the
/// planning window and the shown one must reserve by the same rule. `pub(crate)` for the fold,
/// which reserves against the window the DOOR let it plan with rather than the session's.
pub(crate) fn headroom_of(w: u64) -> u64 {
    (w / 16).max(2048).min(w / 4)
}

/// The most one ROUND may add to the window - see [`Config::output_room`] for the two door
/// kinds. An eighth of `w` on a door the operator runs, floored at 2k and capped at a quarter for
/// the reasons [`headroom_of`] is bounded; the turn's own sixteenth on a metered one.
fn output_room_of(w: u64, own_server: bool) -> u64 {
    match own_server {
        true => (w / 8).max(2048).min(w / 4),
        false => headroom_of(w),
    }
}

/// The last ratio this session measured, on a model it has since switched away from. A switch
/// clears `Config::ledger_scale`, rightly, but the cleared count then refused a turn before it left
/// the machine - so it converts counts as a named estimate, never as a measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedScale {
    /// The model the pair was measured on, in `/models`' own spelling -
    /// `deepseek/deepseek-flash`. Named in every line that uses it.
    pub model: String,
    /// `(ledger tokens, that model's prompt tokens)` for ONE prompt.
    pub ledger: u64,
    pub provider: u64,
}

/// What the provider last said about this conversation: what it counted as input plus output, and
/// the ledger length it had when it said so. The pre-emptive door's anchor while nothing has
/// measured this ledger - a metered ledger holds a byte per id, which is not a token count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedUsage {
    /// The transcript it was reported on. A fork replaces the base the report counted, and a
    /// count of the old conversation says nothing about the new one.
    pub transcript: String,
    /// The ledger's length when the round's rows were in, so what follows is an append.
    pub ledger: u64,
    /// Input plus output, in the provider's own tokens.
    pub tokens: u64,
}

/// What a byte costs in tokens when nothing has measured it. Four is the rule of thumb for
/// English over a model's own tokenizer; a byte-vocabulary ledger has one id per byte of the
/// rendered prompt, so this is the whole conversion available before a round reports.
const BYTES_A_TOKEN: u64 = 4;

/// What one ledger id is worth in the units a window is counted in: four bytes a token on a
/// BYTE-vocabulary ledger, and one for one on a real tokeniser, where the id IS a token. The two
/// kinds of ledger are one `bool` away from each other and nothing else says which one a count is
/// in, so every conversion takes it rather than assuming the byte half.
pub fn ledger_ids_a_token(ledger_is_bytes: bool) -> u64 {
    match ledger_is_bytes {
        true => BYTES_A_TOKEN,
        false => 1,
    }
}

/// A metered session's size before any round has measured its ledger: the provider's last report
/// plus [`ledger_ids_a_token`] per token for everything appended since it, or the whole prompt at
/// that rate when nothing has been reported yet. Never the raw ledger on a byte ledger, which
/// folded a real session - and never the byte rate on a token ledger, which said a session 64,219
/// tokens deep on a 32,768 window was 19,689 and left it to be refused.
pub fn estimated_before_a_scale(
    reported: Option<&ReportedUsage>,
    ledger: u64,
    ledger_is_bytes: bool,
) -> u64 {
    let per_token = ledger_ids_a_token(ledger_is_bytes);
    match reported {
        Some(r) => r
            .tokens
            .saturating_add(ledger.saturating_sub(r.ledger) / per_token),
        None => ledger / per_token,
    }
}

/// What a ledger count's relation to the answering model's count is known from - the provenance
/// a wall decision turns on, in one value rather than three predicates that have to agree. What
/// matters at the wall is not *is it a measurement* but *is it a measurement of THIS model*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallBasis<'a> {
    /// The ledger IS the prompt (a local session), or a pair was measured on the model
    /// answering now.
    Measured,
    /// The pair was measured on `model`, which this session has switched away from -
    /// a ratio carried across the switch.
    Carried(&'a str),
    /// Nothing has measured anything: a fresh metered provider, or a session whose stored
    /// pair predates `context_ledger`.
    Unmeasured,
}

/// What still stops at `mode`, said after the mode's own words - the always-ask list and layer A's
/// `Blocked` tier are not the mode's to move, and this must agree with the summary it follows.
fn mode_beyond_the_mode(mode: &letibot_tools::mode::Mode) -> &'static str {
    use letibot_tools::mode::{Boundary, Disposition};
    match mode.boundary {
        // `allow-all` in a confined VM: the list does not ask, because nothing behind it is the
        // operator's box.
        Boundary::Structural => {
            "The always-ask list does not ask here: the boundary is structural and nothing inside \
             it reaches this box. The flow rule does not refuse there either — this box's secret \
             stores are not on the guest's disk. What still holds is a call that runs on THIS \
             box: a copy-out target, or a tool that acts here."
        }
        // The same absent list on a box with no boundary at all, and the reason it is absent is a
        // person's answer rather than a confinement - which is exactly the difference the two
        // coordinates exist to keep visible.
        Boundary::OperatorConsented => {
            "The always-ask list does not ask here either — you consented to that, once, in \
             advance, for this box — and nothing confines the session. What still stops is a \
             secret leaving it: that is refused before any mode is consulted."
        }
        // `read-only`: there is nothing for the list to ask about, because the tools are ABSENT
        // rather than refused - so saying it *reaches you at every one of them* would describe
        // actions this point cannot take.
        _ if mode.write == Disposition::Absent
            && mode.exec == Disposition::Absent
            && mode.network == Disposition::Absent =>
        {
            "No write, no command and nothing that leaves the box is seated here, so the \
             always-ask list has nothing to ask about — and nothing at this mode promotes a \
             blocked action."
        }
        Boundary::Operator => {
            "The always-ask list still reaches you at every action on it, whatever this mode \
             admits elsewhere — and nothing at this mode promotes an action the boundary blocks."
        }
    }
}

impl Config {
    /// The `--permission-mode` a Claude Code process of this session runs at: the flag's word, else
    /// the one this session's approval point maps to.
    pub fn claude_permission_mode(&self) -> String {
        self.claude_mode
            .clone()
            .unwrap_or_else(|| crate::claude_engine::permission_mode(&self.mode).to_string())
    }

    /// Who answers a card when the endpoint and the shadow both could: `[gatekeeper] via` when the
    /// operator wrote one, and otherwise what this box has configured - the endpoint first and the
    /// shadow behind it when both are there, because a box whose GPU is down still has the shadow.
    pub fn guard_via(&self) -> crate::guard_via::Via {
        self.oracle_via.unwrap_or_else(|| {
            crate::guard_via::Via::default_for(
                self.oracle.is_some(),
                crate::shadow::is_oracle(self),
            )
        })
    }

    /// What this session does on a stale prompt: its seat's answer, with `[sessions] auto_reseat =
    /// false` turning every reseat into a card. The review queue's session, and a seat in a package,
    /// a one-shot or under a parent, have no person at the card, so those reseat too.
    pub fn on_stale(&self) -> OnStale {
        let seat = match crate::sessions::gatekeeper::is_the_queue_session(self) {
            true => OnStale::Reseat,
            false => self.seat.on_stale(),
        };
        let unattended =
            self.one_shot || self.parent_seat.is_some() || self.parent_session_id.is_some();
        match seat {
            OnStale::Ask if unattended => self.auto_reseat_or_ask(),
            OnStale::Reseat => self.auto_reseat_or_ask(),
            other => other,
        }
    }

    fn auto_reseat_or_ask(&self) -> OnStale {
        match self.leticode.auto_reseat() {
            true => OnStale::Reseat,
            false => OnStale::Ask,
        }
    }

    /// The model API deadlines for a session on `pc` (`None` is the local route, which has the
    /// defaults). `provider_timeout`, when set, is the answer budget over the file's.
    pub fn deadlines_for(&self, pc: Option<&ProviderConfig>) -> crate::leticode_config::Deadlines {
        let mut d = match pc {
            Some(pc) => self.leticode.deadlines(&pc.name, pc.model.as_deref()),
            None => self.leticode.deadlines("", None),
        };
        if let Some(answer) = self.provider_timeout {
            d.answer = answer;
            d.first_byte = d.first_byte.min(answer);
        }
        d
    }

    /// Where `pc`'s first-byte deadline came from, and the key that would raise it: the words a
    /// first-byte ending names. `provider_timeout` caps both deadlines, so it is named when it does.
    pub fn first_byte_said(&self, pc: Option<&ProviderConfig>) -> (String, String) {
        let from = self.leticode.first_byte_from(
            pc.map_or("", |p| p.name.as_str()),
            pc.and_then(|p| p.model.as_deref()),
        );
        match self.provider_timeout {
            Some(t) if t.as_secs() < from.seconds => (
                format!(
                    "{}, held to this daemon's provider timeout of {}",
                    from.said(),
                    crate::restart::span(t)
                ),
                "this daemon's provider timeout".to_string(),
            ),
            _ => (from.said(), format!("{} in leticode.toml", from.to_raise())),
        }
    }

    /// How many pictures one request to `pc` may carry: `[provider] max_images`, per preset or
    /// model. No key anywhere is NO cap, which is every door's default - the local route included.
    pub fn image_budget_for(
        &self,
        pc: Option<&ProviderConfig>,
    ) -> letibot_provider::budget::Budget {
        match pc {
            Some(pc) => self.leticode.image_budget(&pc.name, pc.model.as_deref()),
            None => letibot_provider::budget::Budget::NONE,
        }
    }

    /// How much of the window must stay free for a turn to be safe to start. A compaction is itself a
    /// turn, so firing it with no room left fails like the turn it was meant to prevent. The session
    /// that died was at 93% and the 500 arrived on the NEXT turn.
    pub fn headroom(&self) -> u64 {
        // A sixteenth of the window, floored at 2k so a summary has room, and CAPPED AT A QUARTER so
        // it cannot swallow the window it is reserving in: the first version was `(w/16).max(8192)`
        // which made the reserve larger than the window for any window of 8192 or less.
        headroom_of(self.planning_window().unwrap_or(0))
    }

    /// The most one ROUND may add to the window after the check that let it run: what this door
    /// will let a round generate.
    ///
    /// The turn's reserve ([`Config::headroom`], a sixteenth) is checked once per turn, and one
    /// round can outgrow it. On a door the operator runs nothing bounds a round's generation but
    /// the window (no `n_predict`), so the reserve is an eighth there. A metered door's body
    /// carries the vendor's cap and an overrun comes back refused (`WallWhy::Refused`), so it keeps
    /// the sixteenth and a cloud session's compaction is not made eager.
    pub fn output_room(&self) -> u64 {
        output_room_of(self.planning_window().unwrap_or(0), self.own_server())
    }

    /// The reply cap to name on a MAIN-TURN request, on the few doors where naming one is safe.
    ///
    /// A main-turn request otherwise names no cap, and some routers then apply a small default
    /// (2000 tokens) that cuts replies mid-sentence. On a door the operator runs the cap is our
    /// own round reserve (`output_room_of`, in the door's units), so it matches
    /// [`Config::round_reserve`]. A metered door is sent nothing: its default is the model's
    /// maximum, and a cap above that is a refusal (`WallWhy::Refused`).
    pub fn round_output_cap(&self) -> Option<u32> {
        if !self.own_server() {
            return None;
        }
        u32::try_from(output_room_of(self.context_window?, true)).ok()
    }

    /// The reserve a round ABOUT TO RUN is decided by: what this door may generate, plus `pending` -
    /// the tool results already in hand and to be sent, measured off the last round's own growth -
    /// and never less than the turn's headroom, so a round is never reserved for less than a turn.
    pub fn round_reserve(&self, pending: u64) -> u64 {
        pending
            .saturating_add(self.output_room())
            .max(self.headroom())
    }

    /// The share of the window a fold's verbatim tail takes on THIS session's door, in per-mille.
    ///
    /// Most specific first: the session's `[compaction] tail_share`, else the door's
    /// `[provider.<name>] tail_share`, else the door's kind. A door the operator runs (`hosting =
    /// "self"`, or a named `[model."…"]` entry) answers
    /// [`letibot_turn::SELF_HOSTED_TAIL_PER_MILLE`]: its rebuilt base is cold behind the system
    /// prefix, so the tail costs prefill seconds. The
    /// daemon's own server answers [`letibot_turn::LOCAL_TAIL_PER_MILLE`], where `n_ctx` is
    /// allocated whole and the tail costs room. A metered door uses `tail_budget`'s clamp.
    pub fn tail_share_per_mille(&self) -> u64 {
        if let Some(n) = self.leticode.tail_share_per_mille() {
            return n;
        }
        if let Some(p) = &self.provider
            && let Some(n) =
                letibot_provider::registry::tail_share(&p.name, self.providers_file.as_deref())
        {
            return n;
        }
        match &self.provider {
            // A named entry is a server the operator runs, and the name is the only thing that tells
            // it from the daemon's own: both are `provider: None` with an endpoint. Reading the two
            // as one is what paid `LOCAL_TAIL_PER_MILLE` on the Mac's `darwin-local` children.
            None if self.fleet_model.is_some() => letibot_turn::SELF_HOSTED_TAIL_PER_MILLE,
            None => letibot_turn::LOCAL_TAIL_PER_MILLE,
            Some(_) => letibot_turn::SELF_HOSTED_TAIL_PER_MILLE,
        }
    }

    /// Whether this session's turns go to hardware the operator runs: their own daemon's server, a
    /// `[provider.<name>] hosting = "self"` door, or a named `[model."…"]` entry.
    /// `Harness::cloud_cache`'s question, asked on the config so a reserve can be sized without a
    /// harness.
    pub fn own_server(&self) -> bool {
        match &self.provider {
            None => true,
            Some(p) => p.self_hosted(self.providers_file.as_deref()),
        }
    }

    /// The window and its reserve as a line prints them - in the units the window was given in
    /// which on a metered session are the provider's. `shown_tokens(planning_window)` was the old
    /// spelling, and a round trip through a ratio is not the identity.
    pub fn shown_wall(&self) -> (u64, u64) {
        let w = self.context_window.unwrap_or(0);
        (w, headroom_of(w))
    }

    /// The window, in the units the caller is counting in. Every caller measures `resident` off the
    /// ledger, so the window must be in ledger tokens too - `context_window` is the PROVIDER's number.
    /// The ratio is measured, not assumed, and clamped to [1/4, 16] so one odd turn cannot move it.
    pub fn planning_window(&self) -> Option<u64> {
        let w = self.context_window?;
        let Some((ledger, provider)) = self.scale() else {
            return Some(w);
        };
        if ledger == 0 || provider == 0 {
            return Some(w);
        }
        let scaled = (w as u128 * ledger as u128) / provider as u128;
        Some((scaled.clamp((w / 4) as u128, (w as u128) * 16)) as u64)
    }

    /// The pair every conversion uses - the measurement on the model answering now, else the one
    /// carried across the switch. The carried pair is only consulted for a METERED session: on a local
    /// one the ledger IS the prompt, and a cloud ratio applied to it converts one unit into itself.
    pub fn scale(&self) -> Option<(u64, u64)> {
        if self.provider.is_none() {
            return self.ledger_scale;
        }
        self.ledger_scale
            .or_else(|| self.carried_scale.as_ref().map(|c| (c.ledger, c.provider)))
    }

    /// The model whose measurement is standing in for this one's, when that is what is happening -
    /// `None` once a round on the current model has measured. Every line that prints a converted count
    /// asks this: an estimate in a measurement's clothes is this tree's most expensive kind of wrong.
    pub fn carried_note(&self) -> Option<&str> {
        if self.provider.is_none() || self.ledger_scale.is_some() {
            return None;
        }
        self.carried_scale.as_ref().map(|c| c.model.as_str())
    }

    /// Where this session's count comes from - see [`WallBasis`]. One answer, read by
    /// the wall's decision and by the lines that explain it.
    pub fn wall_basis(&self) -> WallBasis<'_> {
        if self.provider.is_none() || self.ledger_scale.is_some() {
            return WallBasis::Measured;
        }
        match self.carried_note() {
            Some(model) => WallBasis::Carried(model),
            None => WallBasis::Unmeasured,
        }
    }

    /// A ledger count, in the units the operator's header shows. The ledger holds the reasoning rows
    /// a messages provider is never sent, so it over-counts. Falls back to the four-bytes estimate
    /// on a provider session's byte ledger, and to the ledger's own figure otherwise.
    pub fn shown_tokens(&self, ledger_tokens: u64) -> u64 {
        self.provider_tokens(ledger_tokens).unwrap_or_else(|| {
            self.shown_ledger_tokens(
                ledger_tokens,
                self.provider.is_some() && self.vocab_gguf.is_none(),
            )
        })
    }

    /// Whether the ledger counts one id per BYTE: no GGUF was loaded, so the byte vocabulary is in
    /// force and a ledger id is a rendered byte, not a model token.
    pub fn ledger_is_bytes(&self) -> bool {
        self.vocab_gguf.is_none()
    }

    /// A ledger count in token units, with the four-bytes-a-token estimate applied when there is no
    /// measured pair and the ledger counts bytes. The one conversion for printed counts; a token
    /// ledger is left one-for-one.
    pub fn shown_ledger_tokens(&self, ledger_tokens: u64, ledger_is_bytes: bool) -> u64 {
        self.provider_tokens(ledger_tokens)
            .unwrap_or_else(|| ledger_tokens / ledger_ids_a_token(ledger_is_bytes))
    }

    /// True when [`Config::shown_tokens`] is saying something different from the
    /// ledger, so a message can name the other number once rather than per figure.
    pub fn tokens_are_converted(&self) -> bool {
        self.provider_tokens(1_000_000)
            .is_some_and(|v| v != 1_000_000)
    }

    /// A metered model with no measurement of the ratio yet - the window between a switch and the
    /// first round on the new model. Not the same question as `!tokens_are_converted`: a local
    /// session's two counts agree, while an unconverted metered count must be said to be unscaled.
    pub fn tokens_are_unscaled(&self) -> bool {
        self.provider.is_some() && self.scale().is_none()
    }

    /// Ledger tokens as the provider would count them, or `None` if nobody has measured the
    /// ratio yet. `None` is load-bearing: a caller must not substitute the ledger's own figure
    /// which over-counts - the direction that refuses work which would have fitted.
    pub fn provider_tokens(&self, ledger_tokens: u64) -> Option<u64> {
        let (ledger, provider) = self.scale()?;
        if ledger == 0 || provider == 0 {
            return None;
        }
        Some(((ledger_tokens as u128 * provider as u128) / ledger as u128) as u64)
    }

    /// Is the ledger AT THE WALL - within a headroom of the window? [`Config::should_compact`]'s
    /// threshold half, shared by *would the next turn fit* and *a turn was just refused - is there a
    /// way forward?* The second reads it with the flag absent: a stood-down compaction freed nothing.
    pub fn at_the_wall(&self, resident_tokens: u64) -> bool {
        let Some(w) = self.planning_window() else {
            return false;
        };
        crate::harness::over_the_window(resident_tokens, self.headroom(), w)
    }

    /// Is a ROUND about to run at the wall - wider than a turn's wall by the round's own reserve,
    /// because one round can add what a turn's sixteenth reserved for. `pending` is the tool results
    /// already in hand ([`Config::round_reserve`]); the arithmetic is `over_the_window`'s, the one
    /// the switch card and the window line are also decided by.
    pub fn at_the_wall_for_a_round(&self, resident_tokens: u64, pending: u64) -> bool {
        let Some(w) = self.planning_window() else {
            return false;
        };
        crate::harness::over_the_window(resident_tokens, self.round_reserve(pending), w)
    }

    /// The PRE-EMPTIVE question: would the next turn not fit, so should something be tidied
    /// first? [`Config::auto_compact`]'s own gate, and the one the no-progress guard stands down.
    /// A refusal that has already happened is the other question - see [`Config::at_the_wall`].
    pub fn should_compact(&self, resident_tokens: u64) -> bool {
        self.auto_compact && self.at_the_wall(resident_tokens)
    }

    /// [`Config::should_compact`] for a ROUND: the same flag, over the round's reserve. The door a
    /// round is compacted at reads this one, so the decision that stops a round and the decision
    /// that compacts before it cannot disagree about how much room the round needs.
    pub fn should_compact_a_round(&self, resident_tokens: u64, pending: u64) -> bool {
        self.auto_compact && self.at_the_wall_for_a_round(resident_tokens, pending)
    }

    /// The pre-emptive door's question, for a session that may be metered. [`Config::should_compact`],
    /// except that a metered session with no measured scale is judged on the ESTIMATE its last report
    /// gives: its ledger count is bytes against a provider's window, which folded a real session.
    /// `ledger_is_bytes` is whether this session's ledger counts bytes (a byte vocabulary) or tokens
    /// (a real one) - the one fact the estimate cannot read off the count itself.
    pub fn pre_emptive_compact(
        &self,
        resident: u64,
        metered: bool,
        reported: Option<&ReportedUsage>,
        ledger_is_bytes: bool,
    ) -> bool {
        self.pre_emptive_compact_a_round(resident, metered, reported, ledger_is_bytes, 0)
    }

    /// [`Config::pre_emptive_compact`] for the round about to run: the same facts plus the round's
    /// pending tool results, so the reserve is the round's own ([`Config::round_reserve`]).
    /// A caller with no round in hand passes zero and gets the turn's answer.
    pub fn pre_emptive_compact_a_round(
        &self,
        resident: u64,
        metered: bool,
        reported: Option<&ReportedUsage>,
        ledger_is_bytes: bool,
        pending: u64,
    ) -> bool {
        if metered && self.ledger_scale.is_none() {
            // No window is still no reason to act, and the estimate needs none invented for it.
            let Some(w) = self.context_window else {
                return false;
            };
            // The reserve is the window's own: the count is already in the provider's units, and
            // `pending` is a ledger count, so it is not added to one - the round's own generation
            // alone is what this door can reserve in units it counts in.
            return self.auto_compact
                && crate::harness::over_the_window(
                    estimated_before_a_scale(reported, resident, ledger_is_bytes),
                    output_room_of(w, self.own_server()),
                    w,
                );
        }
        self.should_compact_a_round(resident, pending)
    }

    /// Would a turn starting at `resident` tokens fit, with the headroom reserved? The gate the wall
    /// continuation reads, where [`Config::should_compact`] folds in `auto_compact` - a flag the
    /// guard turns off without freeing anything. Measured off the ledger.
    pub fn room_for_next_turn(&self, resident_tokens: u64) -> bool {
        match self.planning_window() {
            Some(w) => !crate::harness::over_the_window(resident_tokens, self.headroom(), w),
            None => false,
        }
    }

    /// Whether this session's VM mounts its workspace read-write instead of copying a tree. A
    /// session placed with `--vm` on a Mac, booting its own VM: not one attached to an ancestor's
    /// (that is the ancestor's mount), and not one whose caller named the tree to copy.
    pub fn vm_mounts_workspace(&self) -> bool {
        cfg!(target_os = "macos")
            && self.vm_mount
            && self.placement == letibot_tools::builtins::task::Placement::Firecode
            && self.vm_attach.is_none()
            && self.vm_source.is_none()
    }

    /// The tree a `firecode` placement copies, as one answer - [`Config::vm_source`] when the caller
    /// that knows named one, the REPOSITORY its workspace is about when it did not, and the workspace
    /// itself when there is no repository to name. The repository, because a folder weighed 72.8 GiB.
    pub fn vm_copy_source(&self) -> PathBuf {
        self.vm_source
            .clone()
            .or_else(|| crate::mergequeue::repo_of_workspace(&self.workspace))
            .unwrap_or_else(|| self.workspace.clone())
    }

    /// Whether this session's commands run in a guest: a firecode placement on this box or on a
    /// declared host, or a session attached to its parent's VM. The one spelling of the question
    /// the `host` tool, its role entry and its gate seam must all answer the same way.
    pub fn in_a_guest(&self) -> bool {
        self.placement.is_vm() || self.vm_attach.is_some()
    }

    /// The clause that says where the tools run, for a session whose workspace line names their tree.
    fn where_the_tools_run(&self) -> String {
        match (self.in_a_guest(), self.placement.host()) {
            (true, Some(host)) => format!(", inside a firecode VM on `{host}`"),
            (true, None) => ", inside a firecode VM".to_string(),
            (false, Some(host)) => format!(", on `{host}`"),
            (false, None) => String::new(),
        }
    }
}

/// Which search provider `web_search` gets, when the operator has not said. A configured key is
/// the opt-in, and `--web-search none` turns it off. No key is no tool.
fn default_web_search() -> Option<String> {
    if letibot_websearch::any_key_available() {
        Some("auto".to_string())
    } else {
        None
    }
}

/// The permission ruleset, last match wins: `~/.config/letibot/permission.json` (the seed until the
/// operator's own file exists, and where an Always allow answer appends), then `LETIBOT_PERMISSION`.
/// An unparsable file is reported and skipped. Reading only: a test must write nothing outside its
/// temp dir, so installing the seed is the daemon's act (`cli::run`).
fn parse_permission() -> letibot_tools::permission::Ruleset {
    use letibot_tools::permission;
    let mut rules = Vec::new();
    if let Some(path) = permission::file_path() {
        match permission::load_file(&path) {
            Ok(mut r) => rules.append(&mut r),
            Err(e) => eprintln!("letibot: permission file not read: {e}"),
        }
        // No file is a fresh box, and a fresh box starts with the seed in force - what installing
        // it and reading it back gave, without a write on a path a fixture also takes.
        if !path.exists() {
            rules = permission::seed();
        }
    }
    if let Some(raw) = std::env::var("LETIBOT_PERMISSION").ok()
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(obj) = value.as_object()
    {
        rules.append(&mut permission::config_to_ruleset(obj).unwrap_or_default());
    }
    rules
}

/// The `leticode.toml` levels a session reads, each with its stamp: the user file, then the
/// project file when one is found and read.
pub type LeticodeRead = Vec<(PathBuf, crate::file_stamp::Stamp)>;

impl Config {
    /// The `leticode.toml` files as they stand now, in [`LeticodeRead`]'s order.
    pub(crate) fn leticode_files(&self) -> LeticodeRead {
        let mut out = Vec::with_capacity(2);
        let user = crate::leticode_config::user_path();
        out.push((user.clone(), crate::file_stamp::Stamp::of(&user)));
        if self.read_project_config
            && let Some(p) = crate::leticode_config::LeticodeConfig::discover(&self.workspace)
            && p != user
        {
            let stamp = crate::file_stamp::Stamp::of(&p);
            out.push((p, stamp));
        }
        out
    }

    /// `providers.toml` as this session reads it: the file the flags named, or the box's own. The
    /// registry's readers take the same `Option` and default the same way; a follower needs one path.
    pub fn providers_file_path(&self) -> std::path::PathBuf {
        self.providers_file
            .clone()
            .unwrap_or_else(letibot_provider::keys::config_file)
    }

    /// Where this config's store is, once, so nothing downstream has to decide between a data
    /// directory and a fixture's file: `--store` names a directory on the daemon's path and the
    /// split set under it opens with this folder's key.
    pub fn store_at(&self) -> Option<StoreAt> {
        let path = self.store.clone()?;
        if path.extension().is_some_and(|e| e == "db") {
            // A `sessions.db` with a project file beside it is a data directory mid-transition.
            // Opened as one file, a carved folder's daemon would write its project rows into the
            // shared file and no reader would look there.
            if let Some(dir) = transition_dir(&path) {
                return Some(StoreAt::Set {
                    dir,
                    key: self.store_key(),
                });
            }
            return Some(StoreAt::File(path));
        }
        Some(StoreAt::Set {
            dir: path,
            key: self.store_key(),
        })
    }

    /// The key this daemon's own rows are in: `--project`, else what `follow_the_session` resolved
    /// from the session's row at start, else the folder's hash (a NEW session's). Never re-derived
    /// later: a resume moves `workspace` after the store is open.
    pub(crate) fn store_key(&self) -> String {
        self.store_key.clone().unwrap_or_else(|| {
            letibot_tokencore::migrate_split::project_key(&self.workspace.to_string_lossy())
        })
    }

    /// A session against the box this repository is developed on - named so because the endpoint, the
    /// model alias and the GGUF path are this machine's, and a `Default` would let them travel silently.
    /// Every fixture builds on it, so `reviewers` is [`Reviewers::Host`].
    pub fn for_this_box(workspace: impl Into<PathBuf>) -> Config {
        let workspace: PathBuf = workspace.into();
        Config {
            dialect: Dialect::Qwen,
            model: "qwen-3.8-flash-next".into(),
            endpoint: Endpoint::new("127.0.0.1", 8080),
            // No default GGUF. This was the development box's own path, which on any
            // other machine is a file that is not there; a provider needs none, and a
            // local model is named by `--vocab` (the launcher always passes one).
            vocab_gguf: None,
            workspace: workspace.clone(),
            socket: letibot_sessionlog::server::default_socket_path(),
            store: None,
            // The folder this config serves, pinned at construction: a session's own workspace is
            // read from the store later and may be another folder.
            store_key: Some(letibot_tokencore::migrate_split::project_key(
                &workspace.to_string_lossy(),
            )),
            session_id: format!("s-{}", now_ns()),
            parent_session_id: None,
            point_of: None,
            parent_seat: None,
            session_origin: Default::default(),
            depth: 0,
            http: None,
            ledger_scale: None,
            carried_scale: None,
            unconfined: false,
            title: String::new(),
            owner: std::env::var("USER").unwrap_or_else(|_| "operator".into()),
            // The fixed head, so a session opened with no seat overlay (a fixture, `--system`
            // aside, m1) has the same bytes as every other seat's head.
            system: head_system(),
            system_shared: String::new(),
            system_late: String::new(),
            seat_overlay: None,
            seat_facts: None,
            // No fallback until `run` reads `[fallback]`: an empty list is the old behaviour
            // exactly, so a test that wants the fallback path sets this field by hand.
            fallback: Vec::new(),
            fallback_for: Default::default(),
            // Three timeouts in a row, which is what a session gets before the daemon stops believing
            // the provider is merely slow.
            fallback_after_timeouts: 3,
            // Two askings: enough that a door which cuts once still gives the whole answer, low
            // enough that a door which cuts every round ends saying so instead of spending the turn.
            length_continuations: 2,
            // A daemon with no file says `wait`: the answer that never throws a turn away.
            on_limit: crate::leticode_config::OnLimit::Wait,
            wait_if_within: crate::leticode_config::DEFAULT_WAIT_IF_WITHIN,
            limit_retry_wait: std::time::Duration::from_secs(300),
            limit_retry_rounds: 3,
            endpoint_waits: [1u64, 2, 5, 10, 30, 30, 30]
                .into_iter()
                .map(|m| std::time::Duration::from_secs(m * 60))
                .collect(),
            limit_probe: crate::leticode_config::DEFAULT_LIMIT_PROBE.to_vec(),
            limit_clock: LimitClock::Wall,
            // No overrides until `run` loads the operator's `prompts.toml`. `Default`
            // is the byte-identical case: a daemon that never reads the file composes
            // the built-in prompt for every seat.
            prompts: Prompts::default(),
            // No project models until `run` discovers and loads the project's
            // `leticode.toml`. `Default` is the byte-identical case: a daemon with
            // no project file runs on its own models and discloses nothing from it.
            leticode: crate::leticode_config::LeticodeConfig::default(),
            // And no user file either, until `run` reads the fixed path beside
            // `providers.toml`. Same byte-identical case at the other level.
            leticode_user: crate::leticode_config::LeticodeConfig::default(),
            read_project_config: true,
            leticode_read: None,
            seat_default_applies: false,
            // An empty box: no instruction file, no box-wide notes, no box skills. A fixture
            // that read this laptop's home would assert about the laptop. The daemon fills these
            // (`for_the_daemon`), and a test that IS about the box passes its own.
            box_dirs: crate::leticode_config::BoxDirs::default(),
            box_skills: letibot_tools::builtins::skill::SkillDirs::default(),
            // Nothing has spoken for the model yet, and `Builtin` is the honest answer: the model
            // is the one this daemon was started on, and the disclosure says exactly that.
            model_source: ModelSource::default(),
            effort: None,
            // Deterministic by default: a harness whose own measurements move
            // between runs cannot tell a regression from a sample.
            sampling: json!({"temperature": 0.0, "top_k": 1, "seed": 7}),
            providers_file: None,
            // A fixture never reaches models.dev: the switch is the daemon's to turn on, in
            // `for_the_daemon`, which reads the operator's file.
            catalogue_refresh: false,
            // Nothing widens by default: this is exactly what an invocation got
            // before roles were reachable. `the_default_seat_is_what_shipped_before`
            // is the test that keeps it true.
            seat: Seat::default(),
            grants_ro: Vec::new(),
            landing_root: None,
            notes_home: None,
            notes_home_env: false,
            session_scratch: None,
            tools_workspace: None,
            // `None` is the daemon's own `<temp>/letibot-review-clones`; a fixture that serves
            // reviews sets its own directory. See the field.
            review_clones: None,
            serve_queues: true,
            room: false,
            room_link: false,
            restart_room: false,
            logs_root: None,
            // No tier until `read_embeddings` reads `[embeddings]`: a fixture scores the words
            // alone, and a daemon that never wrote the section scores exactly what it did before.
            embedder: EmbedderSlot::default(),
            wordfreq: crate::embeddings::Wordfreq::default(),
            // A fixture stands where it always did: `always-ask`. A test opens its session in a
            // scratch folder with no mode row and no oracle, and `automode` - the default for a
            // project nobody configured - refuses exactly that. `for_the_daemon` sets it back.
            mode: letibot_tools::mode::Mode::ALWAYS_ASK,
            // The seed, which a fresh box starts with. The operator's file and search key are read
            // by `read_the_box`: a fixture judged by them passes or fails by whose box it ran on.
            permission: letibot_tools::permission::seed(),
            flowy: None,
            downgrade: letibot_tools::schema::Downgrade::none(),
            perimeter: None,
            view_grants: None,
            kept_views: Vec::new(),
            web_search: None,
            web_fetch: false,
            context_window: None,
            media_marker: None,
            fleet_model: None,
            auto_compact: true,
            wall: crate::wall::WallControl::default(),
            nags_paused: None,
            nags_paused_by: None,
            placement: letibot_tools::builtins::task::Placement::Host,
            place_bound: None,
            vm_args: Vec::new(),
            vm_source: None,
            vm_attach: None,
            vm_verify: None,
            stop: letibot_tools::builtins::task::Stop::none(),
            vm_mount: false,
            build_env: Vec::new(),
            // The safe end: a fixture must not be able to boot a microVM by forgetting a line.
            // `Host` is also the operator's own ruling; the daemon reads the project
            // file in `for_the_daemon`. See the field.
            reviewers: Reviewers::Host,
            // The gate runs here unless the daemon reads otherwise. A fixture must not find
            // its gate on another machine because a file on the operator's box said so - see the
            // field, and `Config::for_the_daemon` for the one caller that reads it.
            gate_host: None,
            // A fixture polls on the production cadence, which is a constant and not a file's
            // answer - see the field, and `Config::for_the_daemon`.
            gate_poll: crate::mergequeue::gate::GATE_POLL_DEFAULT,
            // A fixture builds beside its own tree and is under no floor: the placement's `target/`
            // is what every gate did before `[queue] gate_cache_root` existed.
            gate_cache: crate::mergequeue::gate_cache::Policy::default(),
            // A fixture starts no session with a skill it did not name. The reviewer's list is
            // the daemon's (`for_the_daemon` reads `[queue] reviewer_skills`), and a child's is its
            // spec's - see the fields.
            skills: Vec::new(),
            reviewer_skills: Vec::new(),
            // A fixture's pool is this machine alone, so no test probes or places on a real host.
            review_hosts: crate::mergequeue::review::hosts::ReviewHosts::new(),
            reviewers_at_once: None,
            reviewer_hosts: Some(vec![crate::mergequeue::review::hosts::LOCAL.to_string()]),
            provider: None,
            fabric: None,
            allow_bash: false,
            max_subagent_depth: 3,
            child_park_after: Some(std::time::Duration::from_secs(600)),
            held_results_cap: crate::delivery::HELD_RESULTS_CAP,
            restore_within: crate::restart::RESTORE_WITHIN,
            idle_exit_after: Some(std::time::Duration::from_secs(3600)),
            scope_started_ms: None,
            restart_after: Some(std::time::Duration::from_millis(
                letibot_tools::lifecycle::PACKAGE_HARD_TTL_MS as u64,
            )),
            reexec_on_update: crate::reexec::Policy::Never,
            one_shot: false,
            adjudicator: AdjudicatorChoice::default(),
            oracle: None,
            oracle_model: None,
            oracle_scope: None,
            oracle_via: None,
            memory: Default::default(),
            oracle_budget: std::time::Duration::from_millis(400),
            oracle_max_tokens: None,
            oracle_question: crate::oracle::Question::Verdict,
            supervise: false,
            intent_prose: false,
            nudge: Default::default(),
            shadow: Default::default(),
            spill: SpillPolicy::FILES,
            spill_storage: SpillStorage::Memory,
            spill_roots: None,
            // Unbounded on purpose: `stall_rounds` is the stop that measures progress, and a round
            // count never could. See the field.
            max_tool_rounds: 0,
            http_retries: crate::harness::MAX_HTTP_RETRIES,
            http_offline_budget: letibot_http::retry::OFFLINE_BUDGET,
            self_door_restart_budget: letibot_http::retry::SELF_DOOR_RESTART_BUDGET,
            stall_rounds: 5,
            engine: crate::claude_engine::Engine::Letibot,
            claude_mode: None,
            claude: Default::default(),
            claude_effort: None,
            claude_deny: crate::claude_engine::DENY
                .iter()
                .map(|s| s.to_string())
                .collect(),
            claude_args: Vec::new(),
            claude_room_name: None,
            claude_max_turns: None,
            // The provider's own ten minutes: a box that has an opinion sets it, and a fixture that
            // must measure a timeout sets a short one.
            provider_timeout: None,
        }
    }

    /// The daemon's own configuration: [`Config::for_this_box`], with the project's own answer to
    /// *where do my reviewers run*. The file is read HERE and `--reviewers` is applied by `cli::run`
    /// afterwards; a file that will not parse means `host`, not a stopped daemon.
    pub fn for_the_daemon(workspace: impl Into<PathBuf>) -> Config {
        let mut cfg = Config::for_this_box(workspace);
        // The key follows the FOLDER this daemon serves - `--workspace`, which the parser may move
        // after this call - and not the working directory: a bridge that spawns a daemon does not
        // `cd`, so pinning it here put a session in whichever folder the bridge stood in.
        cfg.store_key = None;
        // The rule the docs state: a project nobody configured is `automode`. Set HERE and not in
        // `for_this_box`, which every fixture builds on and none of them has an oracle.
        cfg.mode = letibot_tools::mode::UNSEEN_PROJECT;
        cfg.seat_default_applies = true;
        cfg.landing_root = crate::mergequeue::git::landing_root().ok();
        // The reviewers' own directory, beside the landing root and for the same reason: it is
        // the daemon's, not a session's, and a fixture that serves reviews names its own.
        cfg.review_clones = Some(std::env::temp_dir().join(crate::mergequeue::review::CLONES_DIR));
        // The box's directories, resolved HERE and once. The harness, the notes reader and
        // the skills index all take them off this config afterwards, so an in-process fixture
        // cannot inherit the operator's `~/.claude` and a daemon reads it exactly as before.
        cfg.read_the_box();
        // Whether this daemon fetches the model catalogue itself: the operator's
        // `[catalogue] refresh`, then the pointer in `LETIBOT_MODELS_JSON`. Read HERE because the
        // refresh task starts before any session opens, which is when `cfg.leticode` is resolved.
        cfg.catalogue_refresh = crate::catalogue_refresh::wanted(&cfg.workspace);
        // The box's word on a replaced executable: the user's file only, idle by default.
        cfg.reexec_on_update = crate::reexec::configured();
        // One read of the project's file for every answer: where its reviewers and gate run, how
        // many reviewers at once, and on which machines. Two reads could disagree about the file.
        let queue = crate::mergequeue::settings::for_repository(&cfg.workspace).unwrap_or_default();
        cfg.reviewers = queue.reviewers;
        cfg.reviewer_skills = queue.reviewer_skills.clone();
        cfg.gate_host = queue.gate_host.clone();
        cfg.gate_poll = queue.gate_poll;
        cfg.gate_cache = crate::mergequeue::gate_cache::Policy::of(&queue);
        cfg.reviewer_hosts = queue.reviewer_hosts.clone();
        // `reviewers_at_once` is not copied: the claiming pass reads it per repository.
        // `$LETIBOT_LOGS_ROOT` first: what a test that spawns a daemon sets, as it sets
        // `$LETIBOT_LANDING_ROOT`, so it never writes into the box's real data directory.
        cfg.read_notes_home();
        // Spills follow the conversation, so they live beside the store, not in this process.
        if let Some(data) = crate::mergequeue::git::letibot_data_dir() {
            cfg.spill_storage = SpillStorage::Dir(data.join(letibot_tools::spill::SPILLS_DIR));
            cfg.spill_roots = Some(data.join(letibot_tools::spill::SPILLS_DIR));
        }
        // One rule, read by the start record before any config exists and by the bridge that
        // captures a daemon's output (`letibot_paths::logs_root`), so all three name one directory.
        cfg.logs_root = letibot_paths::logs_root();
        // And this daemon's sessions may join the box's room (the room's slice 2). Set HERE and
        // not in `for_this_box`, which every fixture builds on: a test's session must not post into
        // the operator's queue, and the socket existing is not consent.
        cfg.room_link = true;
        // And this daemon may ask the launcher to restart the coordinator (slice 4). Armed HERE
        // for the reason above, one degree sharper: a fixture that pressed restart would stop the
        // operator's room. The coordinator's own daemon clears it.
        cfg.restart_room = true;
        cfg
    }

    /// Read this box's own directories, once: its instruction file, its box-wide notes,
    /// its skill roots, its permission rules and its search key. The one place `$HOME` is read for any of them, so everything below takes
    /// them off a config and a caller that never calls this reads an empty box.
    pub fn read_the_box(&mut self) {
        self.permission = parse_permission();
        self.web_search = default_web_search();
        self.box_dirs = crate::leticode_config::BoxDirs::for_this_box();
        self.box_skills = letibot_tools::builtins::skill::SkillDirs::for_this_box(
            None,
            crate::mergequeue::git::letibot_data_dir().as_deref(),
        );
    }

    /// The daemon's notes checkout before any `[notes] repo`: `$LETIBOT_NOTES_REPO`, else
    /// `<data dir>/notes`. Not in `for_this_box`, so no fixture reaches the box's real notes.
    pub fn read_notes_home(&mut self) {
        let env = std::env::var_os(NOTES_REPO_ENV).filter(|v| !v.is_empty());
        self.notes_home_env = env.is_some();
        self.notes_home = env
            .map(PathBuf::from)
            .or_else(|| crate::mergequeue::git::letibot_data_dir().map(|d| d.join("notes")));
    }

    /// The notes checkout every project's notes are committed in, outside every project tree.
    pub fn notes_repo(&self) -> Option<PathBuf> {
        let home = self.notes_home.clone()?;
        if self.notes_home_env {
            return Some(home);
        }
        Some(match self.leticode.notes.repo.as_deref() {
            Some(p) => match p.strip_prefix("~/") {
                Some(rest) => self.box_dirs.home.join(rest),
                None => PathBuf::from(p),
            },
            None => home,
        })
    }

    /// The remote `letibot notes push` sends the checkout to, `[notes] remote`.
    pub fn notes_remote(&self) -> Option<String> {
        self.leticode.notes.remote.clone()
    }

    /// This project's notes: `<notes repo>/<project key>`. Empty when there is no notes repo, and
    /// every reader and the writer treat that as none.
    pub fn project_notes(&self) -> PathBuf {
        match self.notes_repo() {
            Some(repo) => repo.join(project_key_cached(&self.workspace)),
            None => PathBuf::new(),
        }
    }

    /// The box-wide standing notes: the config dir's `notes/`, beside `providers.toml`, which
    /// is the rule `Prompts::path` already uses. Empty when the config names no box, and the
    /// readers treat that as no notes rather than as a relative path into the working directory.
    pub fn global_notes(&self) -> PathBuf {
        match self.box_dirs.config.as_os_str().is_empty() {
            true => PathBuf::new(),
            false => self.box_dirs.config.join("notes"),
        }
    }

    /// The directories this session's skills are read from: the box's roots from the config
    /// and the project's two conventions off this session's own workspace, so a child opened in
    /// another tree reads that tree's skills.
    pub fn skill_dirs(&self) -> letibot_tools::builtins::skill::SkillDirs {
        self.box_skills.in_workspace(&self.workspace)
    }

    /// The skills the operator pinned, `[skills] pin` from the project file and their own: the only
    /// rows the prompt's index carries, and the one list a pin that answers to nothing is found in.
    /// Both levels apply and `--no-project-config` leaves only the operator's, which is the merge.
    pub fn skills_pin(&self) -> &[String] {
        &self.leticode.skills.pin
    }

    /// `[skills] never_offer`, both levels: skills neither offered nor listed as usable.
    pub fn skills_never_offer(&self) -> &[String] {
        &self.leticode.skills.never_offer
    }

    /// `[skills] hide`, both levels: skills the model never sees.
    pub fn skills_hide(&self) -> &[String] {
        &self.leticode.skills.hide
    }

    /// Whether this session runs on a brief rather than for the operator: a subagent, a package,
    /// the review queue, a one-shot or a shadow.
    pub fn is_child(&self) -> bool {
        self.parent_session_id.is_some()
            || self.parent_seat.is_some()
            || self.one_shot
            || self.seat == Seat::Shadow
            || letibot_sessionlog::is_gatekeeper_session(&self.session_id)
    }

    /// Whether this session gets skill offers: an operator's always, a child only with
    /// `[skills] offer_children`, since its brief already names what it needs.
    pub fn offers_skills(&self) -> bool {
        !self.is_child() || self.leticode.skills.offer_children == Some(true)
    }

    /// Whether this session is told about the project's past turns. A package runs on a brief a
    /// bridge handed it (`parent_seat`), like a child on its subagent prompt: the past is not its
    /// subject, and a recall line there is a round spent on somebody else's conversation.
    pub fn offers_recall(&self) -> bool {
        self.parent_seat.is_none()
    }

    /// `[skills.when.<name>]`, both levels resolved: what each skill needs of a seat, over what its
    /// own frontmatter says. The operator's table wins a name both files speak about, whole.
    pub fn skills_when(
        &self,
    ) -> &std::collections::BTreeMap<String, letibot_tools::builtins::skill::SkillWhen> {
        &self.leticode.skills.when
    }

    /// This project's logs directory, shared by its sessions: `<logs_root>/projects/<key>/`, or the
    /// session's own directory with no logs root, as in a fixture.
    pub fn project_logs(&self) -> PathBuf {
        match &self.logs_root {
            Some(root) => root
                .join("projects")
                .join(project_key_cached(&self.workspace)),
            None => self.daemon_logs(),
        }
    }

    /// This session's logs directory: `<logs_root>/<session id>/`, or - with no logs root, as
    /// in a fixture - `<workspace>/.letibot/`, where they were before.
    pub fn daemon_logs(&self) -> PathBuf {
        match &self.logs_root {
            Some(root) => root.join(&self.session_id),
            None => self.workspace.join(".letibot"),
        }
    }

    /// Another session's logs directory, for a record that must outlive it - the room notes it
    /// never took. A fixture with no logs root gets one directory per session here, because two
    /// closed sessions' records must not land in one file.
    pub fn logs_for(&self, session_id: &str) -> PathBuf {
        match &self.logs_root {
            Some(root) => root.join(session_id),
            None => self.workspace.join(".letibot").join(session_id),
        }
    }

    /// Arm this session's review-queue reviewers for a VM - the one named way the value behind
    /// [`Config::reviewers`] becomes [`Reviewers::Vm`]. Two callers, and both mean it: `cli::run` for
    /// `--reviewers vm`, and a test that MEANS to exercise a VM placement.
    pub fn allow_vm_reviewers(&mut self) {
        self.reviewers = Reviewers::Vm;
    }

    /// Read `[embeddings]` and build the box's one embedder. Called once by the daemon start path after both `leticode.toml` levels merge, so fixtures stay lexical-only.
    /// The project's section wins; no section means no embedder and no fault; a failed one keeps the sentence the next session's open publishes.
    pub fn read_embeddings(&mut self) {
        self.read_embeddings_in(crate::mergequeue::git::letibot_data_dir());
    }

    /// [`Config::read_embeddings`] with the data dir handed in, so a test never finds the box's
    /// own model under `~/.local/share/letibot`.
    pub(crate) fn read_embeddings_in(&mut self, data: Option<PathBuf>) {
        let mut levels: Vec<PathBuf> = Vec::new();
        levels.extend(self.leticode.path.clone());
        levels.extend(self.leticode_user.path.clone());
        for file in levels {
            match letibot_embeddings::Settings::load(&file) {
                Ok(settings) if settings.mode.is_off() => continue,
                Ok(settings) => {
                    self.open_the_embedder(settings, data, crate::embeddings::embedder);
                    return;
                }
                Err(why) => {
                    self.embedder.set_fault(why.to_string());
                    return;
                }
            }
        }
    }

    /// Open the tier the section asks for. A first-use fetch goes on a thread of its own, because
    /// offline it waits out the retry ladder and a daemon that opens no session until then is one the
    /// operator believes is broken. `open` is a parameter so a test proves the timing with no network.
    fn open_the_embedder(
        &mut self,
        settings: letibot_embeddings::Settings,
        data: Option<PathBuf>,
        open: impl FnOnce(
            &letibot_embeddings::Settings,
            Option<&Path>,
        )
            -> Result<Option<std::sync::Arc<letibot_embeddings::Embedder>>, String>
        + Send
        + 'static,
    ) {
        if !may_fetch(&settings) {
            self.embedder.install(open(&settings, data.as_deref()));
            return;
        }
        self.embedder.set_fetch_note(
            "the built-in embeddings model is not on disk, so it is being fetched now: every \
             score until it lands is the words alone",
        );
        let slot = self.embedder.clone();
        std::thread::spawn(move || slot.install(open(&settings, data.as_deref())));
    }

    /// Read `[wordfreq]` and load or fetch the list, off the start path. Only a box with an
    /// `[embeddings]` tier uses it, so a box without one fetches nothing.
    pub fn read_wordfreq(&mut self) {
        use letibot_embeddings::wordfreq;
        let mut levels: Vec<PathBuf> = Vec::new();
        levels.extend(self.leticode.path.clone());
        levels.extend(self.leticode_user.path.clone());
        let tier = levels
            .iter()
            .any(|f| letibot_embeddings::Settings::load(f).is_ok_and(|s| !s.mode.is_off()));
        if !tier {
            return;
        }
        let mut settings = wordfreq::Settings::default();
        for file in &levels {
            match wordfreq::Settings::load(file) {
                Ok(Some(found)) => {
                    settings = found;
                    break;
                }
                Ok(None) => continue,
                Err(why) => {
                    self.wordfreq.set_absent(why);
                    return;
                }
            }
        }
        let data = crate::mergequeue::git::letibot_data_dir();
        self.open_the_wordfreq(settings, data, |settings, data| {
            wordfreq::open(
                settings,
                data,
                &wordfreq::Pin::shipped(),
                letibot_http::retry::Policy::standard(),
                &mut |said| eprintln!("  wordfreq: {said}"),
            )
        });
    }

    /// `open` is a parameter so a test loads a fixture list with no network.
    pub(crate) fn open_the_wordfreq(
        &mut self,
        settings: letibot_embeddings::wordfreq::Settings,
        data: Option<PathBuf>,
        open: impl FnOnce(
            &letibot_embeddings::wordfreq::Settings,
            &Path,
        ) -> Result<letibot_embeddings::wordfreq::Words, String>
        + Send
        + 'static,
    ) {
        if !settings.on {
            self.wordfreq.set_absent("[wordfreq] mode = \"off\"");
            return;
        }
        let Some(data) = data else {
            self.wordfreq.set_absent("the box has no data directory");
            return;
        };
        let slot = self.wordfreq.clone();
        slot.set_fetching();
        std::thread::spawn(move || match open(&settings, &data) {
            Ok(words) => slot.set(words),
            Err(why) => slot.set_absent(why),
        });
    }

    /// One caller's tier over the box's embedder, or `None` when the box has none. A fresh tier
    /// each time: what is inside it is that caller's own corpus.
    pub fn tier(&self) -> Option<letibot_embeddings::Tier> {
        crate::embeddings::tier(self.embedder.get())
    }

    /// The model name the prompt lookup runs on: `provider/model` for a metered session, the bare
    /// alias for a local one - the same name `/models` and the header show, so a `prompts.toml` written
    /// against the screen matches. A preset's default is resolved, or no glob would match.
    pub fn prompt_model_name(&self) -> String {
        match &self.provider {
            Some(pc) => {
                let model = pc.model.clone().unwrap_or_else(|| {
                    letibot_provider::registry::lookup(&pc.name, self.providers_file.as_deref())
                        .ok()
                        .map(|p| {
                            letibot_provider::name::default_model(
                                p,
                                self.providers_file.as_deref(),
                                &letibot_provider::catalogue::Catalogue::load(),
                            )
                        })
                        .unwrap_or_default()
                });
                if model.is_empty() {
                    pc.name.clone()
                } else {
                    format!("{}/{}", pc.name, model)
                }
            }
            None => self.model.clone(),
        }
    }

    /// Compose the two tiers for this session's seat, once, at open: the fixed head in `system`
    /// and `prompts.toml`'s overrides, the seat's working rules, the standing notes, the role's
    /// overlay, the session's own paragraph and its fabric block in `system_late`.
    pub fn compose_for_seat(
        &mut self,
        seat: &SeatFacts,
        overlay: &SeatOverlay,
        notes: Option<&str>,
    ) {
        // The head is fixed and every seat-specific line - the role overlay, the seat's
        // working rules and the standing notes - rides in the late tier.
        let (shared, late) = self.tiered_system(seat, overlay, notes, None);
        self.system = shared.clone();
        self.system_shared = shared;
        self.system_late = late;
    }

    /// Compose the prompt in its stability tiers: tiers 1 and 2 in `system_shared` (role-static
    /// instructions and tool schemas, then the project-stable instruction index) and the
    /// session-volatile lines in `system_late`.
    pub(crate) fn compose_for_seat_tiers(
        &mut self,
        seat: &SeatFacts,
        overlay: &SeatOverlay,
        shared_notes: Option<&str>,
        late_notes: Option<&str>,
    ) {
        let (shared, late) = self.tiered_system(seat, overlay, shared_notes, late_notes);
        self.system_shared = shared.clone();
        self.system_late = late;
        self.system = shared;
    }

    /// The session-volatile tier alone, for a base rebuild that re-reads the notes listing.
    pub(crate) fn late_system_for(
        &self,
        seat: &SeatFacts,
        overlay: &SeatOverlay,
        shared_notes: Option<&str>,
        late_notes: Option<&str>,
    ) -> String {
        self.tiered_system(seat, overlay, shared_notes, late_notes)
            .1
    }

    /// The late tier for a session opened with no seat overlay: the seat's own `working`
    /// rules, the standing instruction index and the notes listing - never the head.
    pub(crate) fn late_for_no_overlay(
        &self,
        seat: &SeatFacts,
        shared_notes: Option<&str>,
        late_notes: Option<&str>,
    ) -> String {
        let mut late: Vec<String> = Vec::new();
        if let Some(proposals) = seat_proposals(seat) {
            late.push(proposals);
        }
        if let Some(working) = seat_working(seat) {
            late.push(working);
        }
        if let Some(vm) = seat_vm(seat) {
            late.push(vm);
        }
        if let Some(notes) = shared_notes.filter(|n| !n.trim().is_empty()) {
            late.push(notes.to_string());
        }
        if let Some(notes) = late_notes.filter(|n| !n.trim().is_empty()) {
            late.push(notes.to_string());
        }
        late.join("\n\n")
    }

    /// The composition in its two stability tiers: the head is the build's one fixed base
    /// prompt, and every per-project, per-session, per-seat or per-box line rides in the late tier
    /// after the head's tool schemas. The late tier is ordered by how many sessions share a part:
    /// seat- and box-stable text, then the project's, then the few-valued boundary paragraph, then
    /// the per-session scratch, room handle and workspace lines, so a prefix cache serves the most.
    fn tiered_system(
        &self,
        seat: &SeatFacts,
        overlay: &SeatOverlay,
        shared_notes: Option<&str>,
        late_notes: Option<&str>,
    ) -> (String, String) {
        let name = self.prompt_model_name();
        let head = head_system();
        let mut late: Vec<String> = Vec::new();
        if let Some(proposals) = seat_proposals(seat) {
            late.push(proposals);
        }
        if let Some(working) = seat_working(seat) {
            late.push(working);
        }
        if let Some(vm) = seat_vm(seat) {
            late.push(vm);
        }
        if let Some(overrides) = self.prompts.overrides_text(&name) {
            late.push(overrides);
        }
        if let Some(profile) = &overlay.profile
            && !profile.overlay.is_empty()
        {
            late.push(profile.overlay.trim().to_string());
        }
        if let Some(tools) = &overlay.tool_notes
            && !tools.trim().is_empty()
        {
            late.push(tools.trim().to_string());
        }
        if let Some(notes) = shared_notes.filter(|n| !n.trim().is_empty()) {
            late.push(notes.to_string());
        }
        if let Some(own) = &overlay.own {
            late.push(own.trim_start_matches('\n').to_string());
        }
        if let Some(notes) = late_notes.filter(|n| !n.trim().is_empty()) {
            late.push(notes.to_string());
        }
        if let Some(fabric) = &overlay.fabric {
            late.push(fabric.render(seat.fabric_reach()));
        }
        // Few values (unconfined, or one sandbox shape): after everything shared, before the
        // per-session lines.
        if let Some(view) = self.prompts.section(&name, "view", seat) {
            late.push(view);
        }
        if let Some(scratch) = self.prompts.section(&name, "scratch", seat) {
            late.push(scratch);
        }
        if let Some(own_late) = &overlay.own_late {
            late.push(own_late.trim_start_matches('\n').to_string());
        }
        if !self.workspace.as_os_str().is_empty() {
            // The tree the TOOLS read, where they run: a session placed elsewhere is told the path that
            // exists there, never the placing box's.
            late.push(match self.tools_workspace.as_deref() {
                Some(there) => format!(
                    "Session `{}` works in `{}`{}: every tool call of this session runs there and reads \
                     that tree, so spell paths relative to it.",
                    self.session_id,
                    there,
                    self.where_the_tools_run()
                ),
                None => format!(
                    "Session `{}` works in `{}`.",
                    self.session_id,
                    self.workspace.display()
                ),
            });
        }
        (head, late.join("\n\n"))
    }

    /// Every setting this session runs under, one row each, for the head's config pane (`/config`):
    /// `value` rendered and never a secret, `source` where known, `editable` the verb that changes it
    /// now (empty for rows that take a restart). Folder projects add `listen.NAME` rows.
    pub fn listen_rows(&self) -> Vec<letibot_sessionlog::protocol::SettingRow> {
        let keys = crate::mergequeue::repositories_of_workspace_cached(&self.workspace);
        if keys.len() < 2 {
            return Vec::new();
        }
        let store = self.store_at().and_then(|at| at.open_existing().ok());
        let stored = store
            .as_ref()
            .map(|s| crate::mergequeue::listen::effective(Some(s), &self.workspace, &[]))
            .unwrap_or_default();
        let config = self.leticode.queue_mute();
        keys.iter()
            .map(|k| {
                let name = std::path::Path::new(k)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| k.clone());
                let locked = crate::mergequeue::is_muted(k, config);
                let muted = locked || crate::mergequeue::is_muted(k, &stored);
                letibot_sessionlog::protocol::SettingRow {
                    key: format!("listen.{name}"),
                    value: if muted { "[x] muted" } else { "[ ] listened" }.into(),
                    source: if locked {
                        "leticode.toml [queue] mute".into()
                    } else if muted {
                        "/listen".into()
                    } else {
                        "default".into()
                    },
                    editable: if locked {
                        String::new()
                    } else {
                        format!("/listen -{name} · /listen +{name}")
                    },
                    choices: Vec::new(),
                    tools: Vec::new(),
                }
            })
            .collect()
    }

    /// Whether the turn-end intent check reads the prose for `model`, and why. `--intent-prose`
    /// turns it on for every model; otherwise providers.toml `[nudge]` decides, and nothing is off.
    pub fn prose_nudge(&self, model: &str) -> (bool, String) {
        if self.intent_prose {
            return (true, "--intent-prose".into());
        }
        match crate::leticode_config::by_model_keyed(&self.nudge, model) {
            Some((key, on)) => (*on, format!("[nudge] \"{key}\"")),
            None => (false, "default".into()),
        }
    }

    pub fn settings(
        &self,
        mode_source: &str,
        supervising: bool,
        door_tools: &[letibot_sessionlog::protocol::HeadRunTool],
    ) -> Vec<letibot_sessionlog::protocol::SettingRow> {
        use letibot_sessionlog::protocol::SettingRow;
        let row = |key: &str, value: String, source: &str, editable: &str| SettingRow {
            key: key.into(),
            value,
            source: source.into(),
            editable: editable.into(),
            choices: Vec::new(),
            tools: Vec::new(),
        };
        let choices = |mut r: SettingRow, of: &[&str]| -> SettingRow {
            r.choices = of.iter().map(|s| (*s).to_string()).collect();
            r
        };
        let mut out = Vec::new();
        // Under the claude engine Claude Code's own permission mode decides its calls, and a card
        // it raises names that mode rather than letibot's.
        if self.engine == crate::claude_engine::Engine::Claude {
            out.push(row(
                letibot_sessionlog::protocol::ENGINE_MODE_KEY,
                format!("{} (Claude Code)", self.claude_permission_mode()),
                "--claude-permission-mode",
                "",
            ));
        }
        // What changes now, first: it is what the pane is for. The mode's choices travel with it
        // - `Mode::NAMED` is the one list, given to the head rather than copied, because the copy it
        // kept drifted: it offered `supervised`, which is not a mode.
        out.push(choices(
            row(
                "mode",
                self.mode.name.to_string(),
                mode_source,
                "/mode NAME",
            ),
            &letibot_tools::mode::Mode::NAMED
                .iter()
                .map(|m| m.name)
                .collect::<Vec<_>>(),
        ));
        // What answers the turns, with every model this box can reach. The choices travel with the
        // row because they come from the catalogue, not the build. Which presets hold a key is asked
        // once; the `models.keys` row below publishes this same answer.
        let file = self.providers_file.as_deref();
        let doors = letibot_provider::registry::all(file);
        let keyed: Vec<&str> = doors
            .iter()
            .filter(|p| letibot_provider::keys::resolve(p, None, file).is_ok())
            .map(|p| p.name)
            .collect();
        let hosted = hosted_doors(
            &doors,
            &letibot_provider::registry::Registry::read(file),
            letibot_provider::keys::local_models(None),
            self.endpoint.authority(),
            self.provider.is_none(),
            up_all,
        );
        {
            let cat = letibot_provider::catalogue::Catalogue::load();
            // The local models this fleet declares, right after `local`. This row is what the head's
            // model PICKER draws, and the first cut built it from the compiled-in presets only - so bare
            // `/models` knew no `dense78` the daemon had working. Above the presets: no key, no meter.
            let fleet: Vec<(String, String)> = hosted
                .fleet
                .iter()
                .map(|m| (m.name.clone(), m.url.clone()))
                .collect();
            let listed = model_rows(&doors, &keyed, &cat, &fleet, file);
            let mut names: Vec<String> = listed.iter().map(|(n, _)| n.clone()).collect();
            let mut facts: Vec<String> = listed.iter().map(|(_, f)| f.clone()).collect();
            // One label per choice, empty where the name is the label.
            let mut labels: Vec<String> = vec![String::new(); names.len()];
            let now = match &self.provider {
                // The local alias is kept in the value, and named when it is a declared local
                // model, so the picker shows the row the operator is on. Matched on the address
                // because that is what the switch moved: two blocks can name one alias.
                None => match letibot_provider::keys::local_models(None)
                    .into_iter()
                    .find(|m| {
                        crate::harness::local_url_authority(&m.url).as_deref()
                            == Some(self.endpoint.authority().as_str())
                            && m.model == self.model
                    }) {
                    Some(m) => format!("{} ({} at {})", m.name, m.model, m.url),
                    None => format!("local ({})", self.model),
                },
                Some(pc) => match letibot_provider::registry::lookup(&pc.name, file) {
                    Ok(preset) => format!(
                        "{}/{}",
                        preset.name,
                        pc.model.clone().unwrap_or_else(|| {
                            letibot_provider::name::default_model(preset, file, &cat)
                        })
                    ),
                    Err(_) => pc.name.clone(),
                },
            };
            // Claude Code is a choice on every box that has `claude`: the engine on its default
            // model and one row per friendly model. Each is labelled beside the facts row, since
            // `claude/opus5.5` is a word to switch by and not what a person reads.
            let claude = crate::claude_engine::entries();
            if !names.iter().any(|n| n == "claude") {
                for e in &claude {
                    names.push(e.name.clone());
                    facts.push(e.facts.to_string());
                    labels.push(e.label.clone());
                }
            }
            let now = match self.engine {
                crate::claude_engine::Engine::Claude => self.claude.word(),
                crate::claude_engine::Engine::Letibot => now,
            };
            // A model the operator named that is not one of the defaults is still
            // where this conversation is, so it joins the list rather than being
            // silently absent from a menu that claims to show what answers now.
            if !names.contains(&now) {
                names.insert(1, now.clone());
                let (line, label) = match self.engine {
                    crate::claude_engine::Engine::Claude => {
                        (crate::claude_engine::FACTS.to_string(), self.claude.shown())
                    }
                    crate::claude_engine::Engine::Letibot => {
                        (named_model_facts(&self.provider, &cat, file), String::new())
                    }
                };
                facts.insert(1, line);
                labels.insert(1, label);
            }
            let source = if self.provider.is_none() {
                "--model"
            } else {
                ""
            };
            // The session Claude Code resumes is a detail beside the model, never part of its name.
            let source = match (&self.engine, &self.claude.session) {
                (crate::claude_engine::Engine::Claude, Some(id)) => {
                    format!("Claude Code session {id}")
                }
                _ => source.to_string(),
            };
            let mut r = row("model", now, &source, "/models PROVIDER/MODEL");
            r.choices = names.clone();
            out.push(r);
            // The facts beside those choices, one line each and in the same order, so a reader
            // choosing between two models of one provider is not choosing blind. Its value is
            // where they came from, which is the one thing about a price that can go stale.
            out.push(choices(
                row(
                    letibot_sessionlog::protocol::MODEL_FACTS_KEY,
                    cat.source()
                        .unwrap_or_else(|| "no catalogue on this box".to_string()),
                    "the models catalogue",
                    "",
                ),
                &facts.iter().map(String::as_str).collect::<Vec<_>>(),
            ));
            if labels.iter().any(|l| !l.is_empty()) {
                out.push(choices(
                    row(
                        letibot_sessionlog::protocol::MODEL_LABELS_KEY,
                        "one label per model choice, empty where the name is the label".to_string(),
                        "the engine a choice runs on",
                        "",
                    ),
                    &labels.iter().map(String::as_str).collect::<Vec<_>>(),
                ));
            }
            // Which doors serve the same models, so a card does not list `deepseek`'s models again
            // under `deepseek-anthropic`. The daemon publishes the pairing because a catalogue id is a
            // fact of the preset table. A door with no catalogue is a group of its own.
            let doors: Vec<String> = doors
                .iter()
                .map(|p| match p.catalogue_id {
                    "" => format!("{} own:{}", p.name, p.name),
                    c => format!("{} {c}", p.name),
                })
                .collect();
            out.push(choices(
                row(
                    letibot_sessionlog::protocol::MODEL_DOORS_KEY,
                    "one door per preset, with the catalogue it serves".to_string(),
                    "the preset table",
                    "",
                ),
                &doors.iter().map(String::as_str).collect::<Vec<_>>(),
            ));
        }
        out.push(choices(
            row(
                "supervise",
                if supervising {
                    "on — the guard model answers".into()
                } else {
                    "off".into()
                },
                "",
                "/supervise on|off",
            ),
            &["on", "off"],
        ));
        // The idle plan-check, `on` or `paused until 14:30`. A row, so a pause is findable where
        // every other runtime switch is and a silent board is not mistaken for a broken clock. An
        // on/off choice the config pane can flip. See `nag_pause`.
        out.push(choices(
            row(
                "nags",
                crate::nag_pause::setting_value(
                    self.nags_paused,
                    self.nags_paused_by.as_ref(),
                    letibot_sessionlog::registry::now_ms(),
                ),
                if self.nags_paused.is_some() {
                    "/nag pause, this session"
                } else {
                    ""
                },
                "/nag pause [30m|2h] · /nag resume",
            ),
            &["on", "off"],
        ));
        // A folder project's repositories, each a checkbox: muted ones are not told the gate's news.
        // A mute from leticode.toml is locked (no verb), the rest toggle through `/listen`.
        out.extend(self.listen_rows());
        // And which of those rows this box can actually use. Only the daemon can answer it: a head
        // that guessed would green a row that refuses at the first turn. `local` needs no credential.
        {
            out.push(row(
                letibot_sessionlog::protocol::MODEL_KEYS_KEY,
                keyed.join(","),
                "each preset's own file, variable or opencode's auth.json",
                "/models PROVIDER/MODEL --key PASTE",
            ));
        }
        // And the rows that need no credential at all, which is the other half of the same
        // question and cannot live in the row above - see `MODEL_KEYLESS_KEY`.
        {
            let mut keyless = vec!["local".to_string()];
            for m in &hosted.fleet {
                keyless.push(m.name.clone());
            }
            // Claude Code runs on the operator's own `claude` login, so no key is held for it.
            if crate::claude_engine::available() {
                keyless.push("claude".to_string());
            }
            out.push(row(
                letibot_sessionlog::protocol::MODEL_KEYLESS_KEY,
                keyless.join(","),
                "this daemon's own server, and the [model.\"...\"] blocks with a url that answers",
                "",
            ));
            out.push(row(
                letibot_sessionlog::protocol::MODEL_SELF_KEY,
                hosted.doors.join(","),
                "the [provider.*] doors with hosting = \"self\"",
                "",
            ));
            out.push(row(
                letibot_sessionlog::protocol::MODEL_DOWN_KEY,
                hosted.down.join(","),
                "self-hosted doors whose server refuses a connection now",
                "",
            ));
        }
        // The names an operator may run themselves - part two, decision 3. Carried on the wire
        // rather than compiled into a head: a list a head holds drifts, and the daemon is the side that
        // ENFORCES this one. `value` stays the comma-joined names; `tools` is the same list described.
        let mut tools_row = row(
            letibot_sessionlog::HEAD_RUN_TOOLS_KEY,
            letibot_sessionlog::HEAD_RUN_TOOLS.join(","),
            "default",
            "",
        );
        tools_row.tools = door_tools.to_vec();
        out.push(tools_row);
        // The verbs this daemon answers -, and the same argument: a head completes
        // `/`-commands from a table and forwards a verb it does not know, so this half of the
        // namespace is the daemon's to publish. Neither enumerates the other's.
        out.push(row(
            letibot_sessionlog::protocol::DAEMON_VERBS_KEY,
            crate::slash::VERBS.join(","),
            "default",
            "",
        ));
        // The command files, read on every settings answer so a new file shows on the next
        // refresh. A name a host verb answers is left out: the line would never reach the file.
        {
            let cmds: Vec<_> = crate::commands::list(&self.workspace, &self.box_dirs.config)
                .into_iter()
                .filter(|c| {
                    !crate::slash::VERBS.contains(&c.name.as_str())
                        && !letibot_plugin::command::is_host_verb(&c.name)
                })
                .collect();
            let mut r = row(
                letibot_sessionlog::protocol::DAEMON_COMMANDS_KEY,
                cmds.iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                "command files",
                "",
            );
            r.choices = cmds
                .iter()
                .map(|c| match c.argument_hint.as_str() {
                    "" => c.description.clone(),
                    hint => format!("{hint} - {}", c.description),
                })
                .collect();
            out.push(r);
        }
        // The sections a compaction's record has -, and the same argument: a list a head
        // holds drifts, and this one is the daemon's own template. An absent row means a daemon older
        // than this, and the head then draws the warning's `detail` sentence as it did before.
        out.push(row(
            letibot_sessionlog::COMPACTION_SECTIONS_KEY,
            letibot_turn::WIRE_SECTIONS.join(","),
            "default",
            "",
        ));
        // What the session is.
        out.push(row("session", self.session_id.clone(), "", ""));
        out.push(row("seat", self.seat.as_str().to_string(), "--role", ""));
        out.push(row(
            "workspace",
            self.workspace.display().to_string(),
            "",
            "",
        ));
        // Where the model may work without asking. The base prompt names it too, for a seat
        // that can write there; this row is the operator's copy, for the config pane.
        out.push(row(
            "scratch",
            self.model_scratch().display().to_string(),
            "",
            "",
        ));
        out.push(row("owner", self.owner.clone(), "", ""));
        if let Some(p) = &self.parent_session_id {
            out.push(row("parent", p.clone(), "", ""));
        }
        // The `model` row is up with the changeable ones now: read-only here, it said only the
        // local alias - not what answers the turns once a provider is set, and nothing a head
        // could act on.
        out.push(row(
            "dialect",
            self.dialect.name().to_string(),
            "--dialect",
            "",
        ));
        out.push(row("endpoint", self.endpoint.authority(), "--endpoint", ""));
        out.push(row(
            "vocab",
            match &self.vocab_gguf {
                Some(p) => p.display().to_string(),
                None => "none — the vocabulary is unreachable (no GGUF loaded): the byte \
                         vocabulary is in use, so every token count is estimated at four bytes a \
                         token"
                    .to_string(),
            },
            "--vocab",
            "",
        ));
        out.push(row(
            "context",
            match self.context_window {
                Some(n) => format!("{n} tokens"),
                None => "asked of the server".into(),
            },
            "",
            "",
        ));
        // The row a stood-down compaction is found by. The value carries the pair that turned it
        // off, because `off` alone cannot say WHICH state it is: a `--no-auto-compact` the operator
        // typed, or the wall controller acting on its own - a choice versus a finding.
        out.push(row(
            "auto-compact",
            match (self.auto_compact, &self.wall.state) {
                (false, _) => "off".into(),
                (true, crate::wall::WallState::Stuck { before }) => format!(
                    "off — the wall controller is stuck: the sliced fold of {before} was \
                     measured still within {h} of the {w} window (last measured {last}). A \
                     measured count under {release} re-arms it, as do `/compact` and \
                     `/auto-compact on`; a turn the provider refuses is still folded",
                    h = self.shown_wall().1,
                    w = self.shown_wall().0,
                    last = self.wall.last_measured.unwrap_or(0),
                    release = self
                        .shown_wall()
                        .0
                        .saturating_sub(crate::wall::RELEASE_HEADROOMS * self.shown_wall().1),
                ),
                (true, _) => "on".into(),
            },
            if self.wall.is_stuck() {
                "the wall controller, after every fold was measured still at the wall"
            } else {
                ""
            },
            "",
        ));
        // The controller's state and the last measured count, always - the `auto-compact` row
        // above keys the head's resident line on `off -`, and this one is the state behind it in
        // every case, including the ones that are not news.
        out.push(row(
            "wall",
            self.wall.row("tokens"),
            "the wall controller (measured counts only)",
            "",
        ));
        out.push(match self.engine {
            crate::claude_engine::Engine::Letibot => row(
                "effort",
                self.effort.clone().unwrap_or_else(|| "default".into()),
                "--effort",
                "",
            ),
            crate::claude_engine::Engine::Claude => {
                let levels = [&["default"][..], crate::claude_engine::EFFORTS].concat();
                let now = self.claude_effort.as_deref().unwrap_or("default");
                choices(
                    row(
                        "effort",
                        now.to_string(),
                        "Claude Code's --effort",
                        "/effort LEVEL",
                    ),
                    &levels,
                )
            }
        });
        if let Some(p) = &self.provider {
            out.push(row(
                "provider",
                format!(
                    "{}{}",
                    p.name,
                    p.model
                        .as_ref()
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                ),
                "providers.toml",
                "",
            ));
        }
        // The gate.
        out.push(row(
            "adjudicator",
            self.adjudicator.as_str().to_string(),
            "--adjudicator",
            "",
        ));
        out.push(row(
            "oracle",
            self.oracle
                .as_ref()
                .map(|e| e.authority())
                .unwrap_or_else(|| "none".into()),
            "--oracle",
            "/supervise HOST:PORT",
        ));
        out.push(row(
            "oracle.model",
            self.oracle_model
                .clone()
                .unwrap_or_else(|| "server's default".into()),
            "",
            "",
        ));
        out.push(row(
            "oracle.budget",
            format!("{:.1}s", self.oracle_budget.as_secs_f64()),
            "--oracle-budget",
            "",
        ));
        out.push(row(
            "oracle.max_tokens",
            // The ceiling. Shown rather than implied: a reply cut off at it is a *budget*
            // rather than an unreadable answer, and this is the number to raise - a number an
            // operator cannot see is a number they cannot act on.
            match self.oracle_max_tokens {
                None => format!("{} (default)", crate::oracle::DEFAULT_MAX_TOKENS),
                Some(n) => n.to_string(),
            },
            "--oracle-max-tokens",
            "",
        ));
        out.push(row(
            "oracle.question",
            self.oracle_question.as_str().to_string(),
            "--oracle-question",
            "",
        ));
        out.push(row(
            "oracle.scope",
            match &self.oracle_scope {
                None => "none".into(),
                Some(s) => format!(
                    "{} intent(s) up to {}{}",
                    s.intents.len(),
                    s.max_scope.as_str(),
                    if s.is_declared() {
                        " (declared)"
                    } else {
                        " (earned)"
                    }
                ),
            },
            "providers.toml [gatekeeper] / calibration",
            "",
        ));
        out.push(row(
            "permission",
            format!("{} rule(s)", self.permission.len()),
            "permission.json",
            "Always allow, from a prompt",
        ));
        out.push(row(
            "downgrade",
            if self.downgrade.deny.is_empty() {
                "none".into()
            } else {
                self.downgrade
                    .deny
                    .iter()
                    .map(|a| a.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            },
            "",
            "",
        ));
        out.push(row(
            "bash",
            self.allow_bash.to_string(),
            "--bash / --no-bash",
            "",
        ));
        out.push(row("unconfined", self.unconfined.to_string(), "", ""));
        out.push(row(
            "grants.ro",
            if self.grants_ro.is_empty() {
                "none".into()
            } else {
                self.grants_ro
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            "--grant-ro",
            "",
        ));
        out.push(row("placement", self.placement.as_str(), "", ""));
        if !self.vm_args.is_empty() {
            out.push(row("vm.args", self.vm_args.join(" "), "", ""));
        }
        // Tool results.
        out.push(row("spill", self.output_cap_said(), "--spill-inline", ""));
        out.push(row(
            "spill.storage",
            match &self.spill_storage {
                SpillStorage::Memory => "memory".into(),
                SpillStorage::Dir(_) => format!(
                    "{}, budget {}",
                    self.spill_dir().unwrap_or_default().display(),
                    self.spill_budget()
                        .map_or("none".into(), letibot_tools::lifecycle::human_bytes)
                ),
            },
            "",
            "",
        ));
        out.push(row(
            "max-tool-rounds",
            match self.max_tool_rounds {
                0 => "unlimited".into(),
                n => n.to_string(),
            },
            "",
            "",
        ));
        out.push(row("stall-rounds", self.stall_rounds.to_string(), "", ""));
        let model = crate::harness::model_name_of(&self.provider);
        let (prose, why) = self.prose_nudge(&model);
        out.push(row(
            "intent.prose",
            format!("{} for {model}", if prose { "on" } else { "off" }),
            &why,
            "",
        ));
        // The fabric.
        out.push(row(
            "flowy",
            if self.flowy.is_some() {
                "configured".into()
            } else {
                "off".into()
            },
            "",
            "",
        ));
        out.push(row(
            "fabric",
            self.fabric.clone().unwrap_or_else(|| "none".into()),
            "",
            "",
        ));
        out.push(row(
            "web_search",
            if self.web_search.is_some() {
                "configured".into()
            } else {
                "off".into()
            },
            "$BRAVE_API_KEY, $DEEPSEEK_API_KEY / providers.toml",
            "",
        ));
        out.push(row(
            "web_fetch",
            if self.web_fetch {
                "curl".into()
            } else {
                "off".into()
            },
            "--web-fetch",
            "",
        ));
        // The plumbing.
        out.push(row(
            "socket",
            self.socket.display().to_string(),
            "--socket",
            "",
        ));
        out.push(row(
            "store",
            self.store
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".into()),
            "--store",
            "a data directory: shared.db and projects/<key>.db",
        ));
        out.push(row(
            "project",
            self.store_key
                .clone()
                .unwrap_or_else(|| "this folder's hash".into()),
            "--project",
            "the key projects/<key>.db is named by",
        ));
        out
    }

    /// The scratch the model is told to use: the in-view directory under a boundary, else the
    /// daemon's own.
    pub fn model_scratch(&self) -> std::path::PathBuf {
        self.session_scratch
            .clone()
            .unwrap_or_else(crate::harness::scratch_dir)
    }

    /// The generic output cap this session spills at: `--spill-inline` and `--spill-lines`, else
    /// the project's then the user's `[output]`, else 50 KiB / 2000 lines.
    pub fn output_cap(&self) -> letibot_tools::OutputCap {
        let mut cap = crate::leticode_config::output_cap(
            &self.leticode_user,
            &self.workspace,
            self.read_project_config,
        );
        let set = |cap: Option<usize>, from: Option<usize>| match from {
            None => cap,
            Some(0) => None,
            Some(n) => Some(n),
        };
        cap.bytes = set(cap.bytes, self.spill.bytes);
        cap.lines = set(cap.lines, self.spill.lines);
        cap
    }

    /// The budget this session's project spill store is held to, `None` for no budget.
    pub fn spill_budget(&self) -> Option<u64> {
        crate::leticode_config::spill_budget(
            &self.leticode_user,
            &self.workspace,
            self.read_project_config,
        )
    }

    /// The blob store this session writes, or `None` in memory: a fixture writes no data dir.
    pub fn blob_dir(&self) -> Option<PathBuf> {
        match &self.spill_storage {
            SpillStorage::Memory => None,
            SpillStorage::Dir(root) => Some(blob_dir_of(root)),
        }
    }

    /// What an older daemon wrote under the same root: `<root>/<hash of session id>/`.
    pub fn legacy_spill_dir(&self) -> Option<PathBuf> {
        match &self.spill_storage {
            SpillStorage::Memory => None,
            SpillStorage::Dir(root) => Some(root.join(letibot_tools::spill::content_hash(
                self.session_id.as_bytes(),
            ))),
        }
    }

    /// The project directory spills go to: `<root>/<project key>`, or `None` in memory.
    pub fn spill_dir(&self) -> Option<PathBuf> {
        match &self.spill_storage {
            SpillStorage::Memory => None,
            SpillStorage::Dir(root) => Some(root.join(project_key_cached(&self.workspace))),
        }
    }

    fn output_cap_said(&self) -> String {
        let cap = self.output_cap();
        match (cap.bytes, cap.lines) {
            (None, None) => "off - nothing spills".into(),
            (b, l) => format!(
                "inline cap {} / {}, every tool but {}",
                b.map_or("no byte cap".into(), |b| format!("{b} bytes")),
                l.map_or("no line cap".into(), |l| format!("{l} lines")),
                cap.exempt.join(", ")
            ),
        }
    }

    /// The things that are off, and why - a daemon that does not say *spill is unset* is one whose
    /// operator finds out when a 40 MB grep result lands in the prompt. It takes [`GateWiring`]
    /// rather than deciding, because a disclosure that guesses is what this list exists to prevent.
    pub fn disclosures(&self, wiring: &GateWiring) -> Vec<Disclosure> {
        let mut out = Vec::new();
        // Which models the project file set, said at startup - a file that changes which model
        // answers is disclosed by name, so a session on a project's models does not read as one on the
        // daemon's. Two levels, two lines, because the operator needs to see which one spoke.
        if let Some(path) = &self.leticode.path {
            let set = self.leticode.set_models();
            if !set.is_empty() {
                out.push(Disclosure::on(
                    "project models",
                    format!(
                        "{} sets {} — command line beats this file, this file beats the user \
                         file, the user file beats the built-in default, and a key it does not \
                         set falls through",
                        path.display(),
                        set.join(", ")
                    ),
                ));
            }
        }
        if let Some(path) = &self.leticode_user.path {
            let set = self.leticode_user.set_models();
            if !set.is_empty() {
                out.push(Disclosure::on(
                    "user models",
                    format!(
                        "{} sets {} — the box-wide level, one file for every project; the \
                         nearest project `leticode.toml` overrides it key by key",
                        path.display(),
                        set.join(", ")
                    ),
                ));
            }
        }
        // Which model answers, and which level said so, in one line rather than a file to look up.
        out.push(Disclosure::on(
            "session model",
            self.model_source.render(&self.prompt_model_name()),
        ));
        if self.vocab_gguf.is_none() {
            out.push(Disclosure::off(
                "vocab",
                "UNREACHABLE",
                "the vocabulary is unreachable — no model vocabulary (GGUF) was loaded, so the \
                 ledger counts one id per byte and every token count shown is estimated at four \
                 bytes a token. Pass --vocab <the served model's GGUF> to count with a real \
                 tokenizer.",
            ));
        }
        let cap = self.output_cap();
        if cap.bytes.is_none() && cap.lines.is_none() {
            out.push(Disclosure::off(
                "spill",
                "OFF",
                "no inline cap is set, so no tool result will ever spill and every payload \
                 reaches the model whole. Drop --spill-inline 0 and --spill-lines 0, or set \
                 [output] inline_bytes and inline_lines in leticode.toml.",
            ));
        } else {
            out.push(Disclosure::on("spill", self.output_cap_said()));
            if self.spill_storage == SpillStorage::Memory {
                out.push(Disclosure::off(
                    "spill store",
                    "MEMORY",
                    "no data directory, so a spilled payload does not survive a restart \
                     and `read_blob` fails after one. Pass --spill-dir.",
                ));
            }
        }
        // The stop condition, said out loud. A turn that can only be stopped by a
        // round count cuts working sessions, and an operator who does not know which of the two
        // guards is armed cannot read a stop.
        let backstop = match self.max_tool_rounds {
            0 => "unlimited".to_string(),
            n => format!("{n} rounds"),
        };
        match (self.stall_rounds, self.max_tool_rounds) {
            // Both off: nothing but the model ends a turn. Not a refusal - the operator asked
            // for the backstop to come off and the progress check is theirs to arm - but it is a
            // different setting from either one alone and has to read as one.
            (0, 0) => out.push(Disclosure::off(
                "progress check",
                "NOTHING STOPS A TURN",
                "no progress check and no round backstop: a turn ends when the model \
                 stops calling tools, when it meets the context wall, or when you \
                 interrupt it — and nothing else. A turn that loops forever will loop \
                 forever. Pass --stall-rounds N to arm the check that reads progress, \
                 or --max-tool-rounds N for a count of effort.",
            )),
            (0, _) => out.push(Disclosure::off(
                "progress check",
                "OFF",
                &format!(
                    "nothing measures whether a turn is getting anywhere; the only \
                     stop is the {backstop} backstop, which counts effort rather than \
                     progress. Pass --stall-rounds N."
                ),
            )),
            _ => out.push(Disclosure::on(
                "progress check",
                format!(
                    "stops after {} consecutive rounds producing nothing new; the \
                     round backstop is {backstop}",
                    self.stall_rounds
                ),
            )),
        }
        if self.store.is_none() {
            out.push(Disclosure::off(
                "store",
                "MEMORY",
                "the transcript is not persisted; the session ends with the process. \
                 Pass --store DIR.",
            ));
        }
        // GLM's end-of-turn token is also the name of a thing an agent may be asked to write, so a
        // turn can stop mid-thought with a normal `stop`. Disclosed as on
        // because a list of only the optional checks implies the unconditional ones are absent.
        out.push(Disclosure::on(
            "mid-reasoning check",
            "a turn that stops inside an unterminated reasoning block with no \
             assistant content fails as UnfinishedReasoning and the loop asks the \
             model to continue",
        ));
        // Retrieval, the web tools, the forge and MCP: computed from what the session attached and
        // what it seated, never asserted. A constant sentence about `ask_code`
        // would be true and unchecked, which `GateWiring` exists to prevent.
        for row in wiring.external.startup_disclosures() {
            out.push(Disclosure {
                subject: row.subject.into(),
                state: row.state.into(),
                detail: row.detail,
                active: row.active,
            });
        }
        // Where this project sits. First of the three, because it is the one an operator changes
        // and the other two are consequences of it: the role says which tools exist, the adjudicator
        // says who answers, and this says how much any of it costs. It was the missing line.
        out.push(Disclosure {
            subject: "mode".into(),
            state: String::new(),
            detail: format!(
                "{}. {}",
                self.mode.describe(),
                mode_beyond_the_mode(&self.mode)
            ),
            active: true,
        });
        // The preapproved list. What never asks, by count and by source, and where an *Always
        // allow* answer lands - so an operator who is asked about `git status` can see that the list
        // did not cover it rather than wonder whether the list exists.
        {
            use letibot_tools::permission;
            let file = permission::file_path();
            let from_file = file
                .as_ref()
                .and_then(|p| permission::load_file(p).ok())
                .map(|r| r.len())
                .unwrap_or(0);
            let env = std::env::var_os("LETIBOT_PERMISSION").is_some();
            out.push(Disclosure {
                subject: "preapproved".into(),
                state: format!("{} RULES", self.permission.len()),
                detail: format!(
                    "{from_file} in {}{} — the list is that file (installed once from the \
                     repository's config/permission.json: read-only git and gh, cargo/go/npm/\
                     pytest build and test verbs, the shell's read-only utilities; yours from \
                     then on). A `bash` command is tested one simple command at a time — every \
                     segment must match, and a substitution, a redirection to a file or a \
                     group is never matched — and `Always allow` on a prompt appends the \
                     program and its verb to the file. `deny` rows outrank everything.",
                    file.as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "no file (no $HOME)".into()),
                    if env {
                        ", plus $LETIBOT_PERMISSION"
                    } else {
                        ""
                    }
                ),
                active: true,
            });
        }
        // The scratch directory, to the MODEL. The settings row is for the head's config pane
        // this is the disclosure the `harness` tool reads, and the model is the reader that needs the
        // path - one that invented `/tmp/scratch` would be writing to shared temp space.
        out.push(Disclosure {
            subject: "scratch".into(),
            state: String::new(),
            detail: format!(
                "{} — this session's own working directory. Put generated scripts, \
                 fetched pages and intermediate output here rather than in the \
                 workspace. It is outside the operator's tree, and creating, writing \
                 and DELETING inside it need no permission. This exact path: a \
                 different directory under /tmp is shared temp space, where a delete \
                 is an ask and the name may already be somebody else's.",
                self.model_scratch().display()
            ),
            active: true,
        });
        // The seat, read from the resolved registry rather than from `--role`.
        // A role that resolved to fewer tools than its name suggests is exactly the
        // thing an operator should be able to see, so the names travel with it.
        out.push(Disclosure {
            subject: "role".into(),
            state: String::new(),
            detail: format!(
                "seated as `{}`: {} tool(s) — {}. Access classes present: {}.",
                wiring.role,
                wiring.seated.len(),
                if wiring.seated.is_empty() {
                    "none".to_string()
                } else {
                    wiring.seated.join(", ")
                },
                {
                    let mut c = vec!["read"];
                    if wiring.has_write_tools {
                        c.push("write");
                    }
                    if wiring.has_exec_tools {
                        c.push("exec");
                    }
                    if wiring.has_network_tools {
                        c.push("network");
                    }
                    c.join(" + ")
                }
            ),
            active: true,
        });
        // The backend quotes itself. `HostBackend::describe` answers per backend
        // rather than `read-only` for all, and a banner
        // that paraphrases a wiring is a banner that can be wrong about it.
        out.push(Disclosure {
            subject: "backend".into(),
            state: if wiring.backend_writable {
                "WRITABLE"
            } else {
                ""
            }
            .into(),
            detail: wiring.backend.clone(),
            active: true,
        });
        // Plan mode, and the half of it this build cannot do. Seating `planner` puts the session in
        // plan mode for real; what it cannot do is the *widening* - a role's tool list is stable-prefix
        // bytes, so re-seating `write` costs a full cold re-prefill.
        if self.seat == Seat::Planner {
            out.push(Disclosure::off(
                "plan mode",
                "NO HANDOVER",
                "this session is in plan mode and can record a plan (`write_plan`) and \
                 talk to the fabric (`say`). `exit_plan_mode` commits the plan to the \
                 intent list; it does NOT seat `write` and `edit`, because a role's \
                 tool list is stable-prefix bytes and re-seating mid-session is a full \
                 cold re-prefill of the conversation. Open a `--role coder` session \
                 against the plan to execute it.",
            ));
        }
        // `bash`, and why it is off. Only interesting where it could have been on.
        if self.seat == Seat::Runner && !wiring.seated.iter().any(|t| t == "bash") {
            out.push(Disclosure::off(
                "bash",
                "OFF",
                "the runner role is seated without `bash`, which is its own flag \
                 (--bash) even behind the role. The reason is a named hole, not \
                 caution: docs/boundary-and-adjudication.md §5 — the single choke \
                 point every tool result passes through does not exist, so the \
                 boundary keeps secret bytes out of the process's VIEW and nothing \
                 yet stops a tool result carrying bytes from inside that view into \
                 the transcript. `bash` is the tool whose result is an arbitrary \
                 byte stream. The job verbs and `monitor` are seated and shaped.",
            ));
        }
        let (state, detail, active) = letibot_tools::adjudicate::startup_disclosure_for(
            &wiring.adjudicator,
            wiring.backend_writable,
            // The classes travel, rather than a bool that means "write". The gate is reachable from
            // any class that is not unattended, so a bool would call a planner (`say`) unattended.
            &gated_classes(wiring),
            wiring.denials_surfaced,
        );
        out.push(Disclosure {
            subject: "adjudication".into(),
            state: state.into(),
            detail,
            active,
        });
        // The authorisation trail. Only worth a line where something can reach
        // the gate; on a read-only seat there is nothing to authorise.
        if wiring.has_write_tools || wiring.has_exec_tools || wiring.has_network_tools {
            if wiring.trail_installed {
                out.push(Disclosure::on(
                    "auth trail",
                    "the adjudicator is shown the operator's own words from this \
                     transcript, with their distance in turns and in seconds. \
                     §2: the same command is authorised or not depending on what \
                     was just said, so a decision without the trail is a decision \
                     about a different question.",
                ));
            } else {
                out.push(Disclosure::off(
                    "auth trail",
                    "NOT COLLECTED",
                    "no trail source is installed, so every adjudication sees \
                     `NotCollected` — nobody looked, which is NOT evidence that the \
                     operator said nothing. A model adjudicator refuses on it \
                     rather than deciding blind, and a human one is asked to \
                     approve a command with no idea what asked for it.",
                ));
            }
        }
        // The corpus. Only worth a line where something can reach the gate, for
        // the trail's reason: a read-only seat decides nothing to record.
        if wiring.has_write_tools || wiring.has_exec_tools || wiring.has_network_tools {
            match wiring.corpus {
                Some(c) => out.push(Disclosure::on(
                    "corpus",
                    format!(
                        "every decision this gate makes is written to the session \
                         store, with the model's verdict and the operator's ruling in \
                         separate columns so a disagreement survives as a label. \
                         {} decisions recorded: {} you answered yourself, {} where an \
                         oracle was actually consulted, {} where you and it differ, \
                         {} decided by a model. \
                         `/gate recent` shows them; `/gate ok|grant|revoke ID [note]` \
                         rules on one after the fact.",
                        c.total,
                        c.decided_by_operator,
                        c.measured,
                        c.disagreements,
                        c.model_decided
                    ),
                )),
                None => out.push(Disclosure::off(
                    "corpus",
                    "DISCARDED",
                    "decisions are kept in memory and lost when this daemon exits. \
                     Nothing distinguishes this from a session that is keeping them, \
                     which is why it is said out loud. A labelled decision can only \
                     be collected as a side effect of working, so a run without a \
                     store is a run whose evidence cannot be recovered afterwards.",
                )),
            }
        }
        // The intent diff, the error signal.
        if wiring.intent_encoder {
            out.push(Disclosure::on(
                "intent check",
                "at every turn boundary, what the turn SAID it would do is diffed \
                 against what actually ran, and a mismatch is injected as steering \
                 at the next step boundary. Only an `ok` tool result counts as an \
                 effect; an abstention is an attempt.",
            ));
        } else {
            out.push(Disclosure::off(
                "intent check",
                "NO ENCODER",
                "nothing is measuring what this session's turns actually did, so \
                 'I will start X' and 'I started X' are indistinguishable here. \
                 That is `Verification::NoEncoder` — not complete, and the reason \
                 is ours rather than the model's.",
            ));
        }
        // The monitor wake. Three states, because *nobody armed one* and *the thread would not start* read the same but call for different actions.
        if wiring.seated.iter().any(|t| t == "monitor") {
            match wiring.monitor_wake {
                MonitorWake::Armed => out.push(Disclosure::on(
                    "monitor wake",
                    "a monitor that fires WAKES this session between turns; it does \
                     not wait to be asked.",
                )),
                MonitorWake::Unarmed => out.push(Disclosure::off(
                    "monitor wake",
                    "POLL ONLY",
                    "a fired monitor reaches the model only when something calls \
                     `job_list`. That is a poll, not a wake, and a condition that \
                     fires while nothing is running is a condition nobody acts on. \
                     No daemon armed a wake for this session — a `Harness` driven \
                     directly by a test or by `letibot-m1` never has one.",
                )),
                MonitorWake::Failed => out.push(Disclosure::off(
                    "monitor wake",
                    "POLL ONLY · WAKE FAILED",
                    "a fired monitor reaches the model only when something calls \
                     `job_list`. This is NOT the same as a session nobody armed: the \
                     daemon asked for the waiter and the thread could not be started, \
                     and the `monitor_wake_not_armed` warning on this session's log \
                     says why. Nothing is watching what a firing was meant to wake.",
                )),
            }
        }
        // A subagent's downgrade, said as what is gone: the tools of those
        // classes are not seated, the backend is opened without them, and the
        // ruleset denies them by name. Three readers of one fact, disclosed once.
        if !self.downgrade.is_none() {
            out.push(Disclosure::on(
                "downgrade",
                format!(
                    "{} — below the role's own permissions, inherited from the spawning \
                     session and never widened",
                    self.downgrade.describe()
                ),
            ));
        }
        // The fabric block. What the model was told exists on the shelf and
        // in the memories, and where that reading came from.
        match (&self.flowy, &self.fabric) {
            (None, _) => {}
            (Some(_), None) => out.push(Disclosure::off(
                "fabric",
                "OFF",
                "the seat is held but no fabric block was composed for this session — a \
                 subagent, or a session opened before the seat was up.",
            )),
            (Some(_), Some(line)) => out.push(Disclosure::on("fabric", line.clone())),
        }
        match &self.provider {
            None => {}
            Some(p) if p.self_hosted(self.providers_file.as_deref()) => out.push(Disclosure::on(
                "provider",
                format!(
                    "turns go to {} ({}), SELF-HOSTED (`hosting = \"self\"`): a cache miss costs \
                     prefill time on the operator's hardware, so compaction keeps the prompt warm \
                     as for the own server. The server tokenises, so the ledger is an estimate and \
                     the structural prefix check does not run",
                    p.name,
                    p.model.as_deref().unwrap_or("the preset's default model")
                ),
            )),
            Some(p) => out.push(Disclosure::on(
                "provider",
                format!(
                    "turns go to {} ({}), METERED: every token costs money, the cache figures \
                     are the provider's coarse ones, and the structural prefix check does not \
                     run (D10 — a skip is said, never counted as a pass). The token ledger is \
                     kept as the local record with this session's own vocabulary and is never \
                     sent. Cost per turn is reported only for models priced in \
                     ~/.config/letibot/providers.toml; otherwise it is unpriced, not free",
                    p.name,
                    p.model.as_deref().unwrap_or("the preset's default model")
                ),
            )),
        }
        // What `task(where: firecode)` would get on this host, said where a subagent can be
        // started: the placement's preconditions are said here,
        // not found out at spawn one refusal per attempt.
        if wiring
            .seated
            .iter()
            .any(|t| t == "task" || t == "task_start")
        {
            match &wiring.firecode {
                Some(fc) => out.push(Disclosure::on(
                    "firecode",
                    format!(
                        "a subagent can be placed in a VM: firecode at {}{}. Inside, the guest sees \
                         a copy of this workspace.{} Apart from that, nothing else of this box \
                         reaches it — no host processes, no credentials — so permission checks are \
                         off there: nothing is asked and there is nothing to approve. The guest root \
                         is a layer stack, so what a VM installs and saves is still there next run \
                         rather than reinstalled per call, and a project's toolchains live in its \
                         own layer. Use it for work that must not spend the operator's attention — \
                         a reviewer, a long build, a probe — and for anything you want to be unable \
                         to reach this box.",
                        fc.path.display(),
                        if fc.inherit {
                            ", and a VM's copy inherits its source's layers"
                        } else {
                            " — no layer inheritance (this firecode has no `layer inherit`): \
                             a VM boots on base-image toolchains"
                        },
                        letibot_tools::firecode::dep_sources_disclosure(
                            &letibot_tools::firecode::dep_sources()
                        )
                    ),
                )),
                None => out.push(Disclosure::off(
                    "firecode",
                    "NOT FOUND",
                    "no firecode on the daemon's PATH and no $FIRECODE_BIN, so \
                     `task(where: firecode)` is refused at the call; subagents run in this \
                     session's own boundary",
                )),
            }
        }
        if self.placement == letibot_tools::builtins::task::Placement::Firecode {
            out.push(Disclosure::on(
                "placement",
                format!(
                    "a firecode VM holding a copy of {}: the VM is the boundary, the mode inside \
                     is allow-all, and what this session writes lands in a sibling directory when \
                     it ends.{}",
                    self.vm_copy_source().display(),
                    letibot_tools::firecode::dep_sources_disclosure(
                        &letibot_tools::firecode::dep_sources()
                    )
                ),
            ));
        }
        // The banner half of a remote placement (`docs/remote-hosts.md`). `ON` and not `off`: it
        // changes where every command lands, and it says the other half too - that this is NOT a
        // boundary - because a list of only the guarantees reads as a claim about the rest.
        if let Some(host) = self.placement.host() {
            out.push(Disclosure::on(
                "placement",
                format!(
                    "an ssh host, `{host}`: this session's TOOLS run there — bash, read, write, \
                     edit, jobs — while its model, store and gate stay here. NOT a boundary: \
                     `{host}` is the operator's machine with the operator's files, so the gate \
                     is this box's own gate and every card names the host. The tree is a \
                     checkout of {}, and its commits come back as the branch \
                     `remote/{host}/<short id>` when the session ends",
                    self.vm_copy_source().display()
                ),
            ));
        }
        // The room. Whether anybody said anywhere reaches this session, and as what. The seat's
        // own line - listening, stalled, stopped - is printed by the daemon from the seat, not from
        // here, because a config cannot know whether a listener is actually attached.
        match (&self.flowy, wiring.seated.iter().any(|t| t == "flowy")) {
            (None, true) => out.push(Disclosure::off(
                "flowy",
                "NO SEAT",
                "the `flowy` tool is seated as a door and nothing is behind it: no room is \
                 heard, nothing is said. `/flowy login` in the head attaches a seat to the \
                 running daemon; --flowy at start does the same.",
            )),
            (None, false) => out.push(Disclosure::off(
                "flowy",
                "OFF",
                "no seat and no `flowy` tool: a subagent, or a role with no spare seat.",
            )),
            (Some(_), true) => out.push(Disclosure::on(
                "flowy",
                "a message for the seat — AND a change on its board — arrives as a \
                 firing of the `flowy` monitor; the two are one stream and one \
                 watcher, so a row assigned to you wakes this session exactly as \
                 something said to you does. The board is sampled beside each inbox \
                 poll and delivered on its EDGES: a line when a row arrives in one of \
                 your buckets and one when a bucket empties, silence while the level \
                 holds. `flowy nag` reads the level itself at any time. The `flowy` \
                 tool sets attention per room, subscribes to rows and threads, and \
                 speaks as the seat.",
            )),
            (Some(_), false) => out.push(Disclosure::off(
                "flowy",
                "NOT SEATED",
                "--flowy was given, but this session has no `flowy` tool: a subagent \
                 (which hears the room through its parent, by design), or a role with \
                 no spare seat (runner). Nothing said on the fabric reaches it directly.",
            )),
        }
        out
    }
}

/// The access classes this session seated that can reach the gate, in prompt order. Read off the
/// wiring's booleans, which were themselves read off the seated schemas. `Read` and `Session` are
/// absent because they are unattended - a read-only tool has no code path to a question (clause 4).
fn gated_classes(wiring: &GateWiring) -> Vec<&'static str> {
    let mut out = Vec::new();
    if wiring.has_write_tools {
        out.push("write");
    }
    if wiring.has_exec_tools {
        out.push("exec");
    }
    if wiring.has_network_tools {
        out.push("network");
    }
    out
}

/// What the session actually wired, read from it rather than asserted about it, so the banner cannot
/// claim a boundary the session does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateWiring {
    /// How the adjudicator identifies itself, or a string beginning `none`.
    pub adjudicator: String,
    /// Whether the execution backend was opened with a writable constructor.
    pub backend_writable: bool,
    /// Whether any seated tool declares `Access::Write`.
    pub has_write_tools: bool,
    /// What is behind the tools that need infrastructure this box does not run
    /// read off the seams themselves. The same argument as the three fields above
    /// applied to four more things that can silently be absent.
    pub external: letibot_tools::ExternalWiring,

    // ---- the seams wired on top, every one of them read rather than asserted ---- The role
    // that was actually seated, taken from the resolved registry - not the role that was
    // *asked for*.
    pub role: String,
    /// Every seated tool name, in prompt order. The evidence behind every boolean
    /// below, so a disclosure can be checked rather than believed.
    pub seated: Vec<String>,
    /// Whether any seated tool declares `Access::Exec`. Read off the schemas, so a
    /// build that seats `bash` under some other name still says so.
    pub has_exec_tools: bool,
    /// Whether any seated tool declares `Access::Network`.
    pub has_network_tools: bool,
    /// How the execution backend describes itself - `HostBackend::describe`, which says `read-only`
    /// `writable`, `NOT CONFINED` or names the boundary. It exists so that `describe` does not answer
    /// `read-only` for every backend: the banner *quotes* the backend rather than paraphrasing it.
    pub backend: String,
    /// Whether a [`letibot_tools::DenialSink`] is attached, so a refusal reaches the operator at the
    /// moment it is decided (`docs/boundary-and-adjudication.md`: denials that go nowhere are not
    /// a state to be in silently).
    pub denials_surfaced: bool,
    /// Whether an authorisation trail source is installed, so the adjudicator sees the operator's own
    /// words rather than deciding blind. `false` means every trail is `NotCollected` - *nobody
    /// looked*, which is a different fact from an empty trail, and why `ModelAdjudicator` refuses.
    pub trail_installed: bool,
    /// Whether the intent encoder is attached, so `close_the_turn` can diff what
    /// the turn *said* it would do against what ran. `false` makes every completion
    /// `Verification::NoEncoder` - not complete, and the reason is ours.
    pub intent_encoder: bool,
    /// Whether a fired monitor wakes this session between turns, or only waits to be asked, and which wait it is.
    ///
    /// Three states, not a bool: *no daemon armed one* and *the waiter thread failed to start* differ, and the second already published a `Warning` naming the error. A bare *POLL ONLY* sends a reader after a useless knob.
    pub monitor_wake: MonitorWake,
    /// Whether the gate's decisions are written somewhere durable, and what is already there. `None`
    /// means the corpus is discarded: the rows die with this daemon, and nothing about a session
    /// that is dropping them looks different from one that is keeping them.
    pub corpus: Option<letibot_tokencore::store::CorpusCounts>,
    /// The firecode a subagent would be placed in a VM with, asked once at start - `None`
    /// when this host has none, so `task(where: firecode)` would be refused.
    pub firecode: Option<letibot_tools::firecode::Installed>,
}

/// What the monitor wake is, as the banner has to say it: armed, never armed, or asked for and
/// failed. [`GateWiring::monitor_wake`]'s three states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorWake {
    /// Nothing armed a wake. A `Harness` a test or `letibot-m1` drives directly reports this
    /// honestly: there was no daemon and no thread to start.
    #[default]
    Unarmed,
    /// The daemon's waiter is running, so a firing wakes the session between turns.
    Armed,
    /// The daemon asked for the waiter and the thread could NOT be started
    /// ([`crate::turn_tail::spawn_monitor_wake`]). Different from [`MonitorWake::Unarmed`] because
    /// somebody tried: the error is already a `Warning` on the session's own log.
    Failed,
}

impl GateWiring {
    /// The read-only wiring: no adjudicator, no writable backend, no write tools.
    /// Used by callers that have not opened a session yet.
    pub fn read_only() -> GateWiring {
        GateWiring {
            adjudicator: "none (no adjudicator attached)".into(),
            backend_writable: false,
            has_write_tools: false,
            external: letibot_tools::ExternalWiring::none(),
            role: "orchestrator".into(),
            seated: Vec::new(),
            has_exec_tools: false,
            has_network_tools: false,
            backend: "not opened".into(),
            denials_surfaced: false,
            trail_installed: false,
            intent_encoder: false,
            monitor_wake: MonitorWake::Unarmed,
            corpus: None,
            firecode: None,
        }
    }
}

/// One thing the operator has to know about this session before they trust an answer from it.
/// Structured rather than a sentence because the banner had become a wall of correct prose with the
/// two words that decide whether to trust it - the subject, and whether it is on - buried mid-line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disclosure {
    /// `spill`, `store`, `retrieval`, `adjudication`.
    pub subject: String,
    /// The state, in one word. `UNSET`, `MEMORY`, `INERT`, `NONE` - or empty when
    /// the thing is configured and there is nothing alarming to name.
    pub state: String,
    /// What it means, in full. Never abbreviated for the banner.
    pub detail: String,
    /// Whether the subject is doing anything. `false` is the case that has to be
    /// impossible to miss.
    pub active: bool,
}

impl Disclosure {
    /// Public because the daemon has disclosures the config cannot compute - the
    /// count of stored sessions needs the store open - and a second Disclosure
    /// constructor in the binary is a second way for the banner to be shaped.
    pub fn off(subject: &str, state: &str, detail: &str) -> Disclosure {
        Disclosure {
            subject: subject.into(),
            state: state.into(),
            detail: detail.into(),
            active: false,
        }
    }

    fn on(subject: &str, detail: impl Into<String>) -> Disclosure {
        Disclosure {
            subject: subject.into(),
            state: String::new(),
            detail: detail.into(),
            active: true,
        }
    }
}

impl std::fmt::Display for Disclosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.state.is_empty() {
            write!(f, "{}: {}", self.subject, self.detail)
        } else {
            write!(f, "{}: {} — {}", self.subject, self.state, self.detail)
        }
    }
}

/// Where a daemon's store is, decided once from [`Config::store`] and [`Config::store_key`]: the
/// data directory the split lives under, or - a test fixture's shape, never a deployment's - one
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreAt {
    /// `shared.db` and `projects/<key>.db` under a data directory (§ store-split.md).
    Set { dir: PathBuf, key: String },
    /// One file, the pre-split shape.
    File(PathBuf),
}

/// A path is the one-file shape: a test fixture says `StoreAt::File` this way, and nothing on the
/// daemon's own path goes through it.
impl From<PathBuf> for StoreAt {
    fn from(path: PathBuf) -> StoreAt {
        StoreAt::File(path)
    }
}

impl From<&Path> for StoreAt {
    fn from(path: &Path) -> StoreAt {
        StoreAt::File(path.to_path_buf())
    }
}

impl From<&PathBuf> for StoreAt {
    fn from(path: &PathBuf) -> StoreAt {
        StoreAt::File(path.clone())
    }
}

impl From<&StoreAt> for StoreAt {
    fn from(at: &StoreAt) -> StoreAt {
        at.clone()
    }
}

/// The data directory a `--store` path names, when it is the single file of a store being carved
/// out one project at a time: `sessions.db` beside a `projects/` that holds a project file. A
/// fixture's one-file store has no such directory beside it, so it stays one file.
fn transition_dir(path: &Path) -> Option<PathBuf> {
    use letibot_tokencore::store::split::{LEGACY_FILE, PROJECTS_DIR, SHARED_FILE};
    let dir = path.parent()?;
    if path.file_name().is_none_or(|name| name != LEGACY_FILE) || dir.join(SHARED_FILE).is_file() {
        return None;
    }
    let carved = std::fs::read_dir(dir.join(PROJECTS_DIR))
        .ok()?
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.path().extension().is_some_and(|ext| ext == "db"));
    carved.then(|| dir.to_path_buf())
}

impl StoreAt {
    /// The daemon's door: a set is created when it is not there, so a fresh data directory opens.
    /// A data directory still holding the un-migrated `sessions.db` is refused by name, and the
    /// refusal is the migration's to act on - a daemon never splits a store on its own.
    pub fn open(
        &self,
    ) -> Result<letibot_tokencore::store::Store, letibot_tokencore::store::StoreError> {
        match self {
            StoreAt::Set { dir, key } => letibot_tokencore::store::Store::open_set(dir, key),
            StoreAt::File(path) => {
                self.refuse_a_split_boxes_legacy(path)?;
                letibot_tokencore::store::Store::open(path)
            }
        }
    }

    /// A question's door: nothing is created, and a data directory that has not been split yet is
    /// refused with the command that does it rather than answering from an empty index.
    pub fn open_existing(
        &self,
    ) -> Result<letibot_tokencore::store::Store, letibot_tokencore::store::StoreError> {
        match self {
            StoreAt::Set { dir, key } => {
                letibot_tokencore::store::Store::open_set_existing(dir, key)
            }
            StoreAt::File(path) => {
                self.refuse_a_split_boxes_legacy(path)?;
                letibot_tokencore::store::Store::open(path)
            }
        }
    }

    /// A `sessions.db` path is the one thing this build may not be handed: on a box that HAS been
    /// split, pointing at the old file is how a daemon would go on writing a store nobody reads.
    fn refuse_a_split_boxes_legacy(
        &self,
        path: &Path,
    ) -> Result<(), letibot_tokencore::store::StoreError> {
        let migrated = path.parent().is_some_and(|dir| {
            dir.join(letibot_tokencore::store::split::SHARED_FILE)
                .is_file()
        });
        if path.file_name().is_some_and(|n| n == "sessions.db") && migrated {
            return Err(letibot_tokencore::store::StoreError::Refused(format!(
                "--store {} names the file this store was split out of, and {} is a split store: \
                 point --store at the DIRECTORY, not the old sessions.db",
                path.display(),
                path.parent().unwrap_or(path).display()
            )));
        }
        Ok(())
    }

    /// Where a file holding `table` is, or would be - for a line that names a file, and for a
    /// caller that has to open one itself. `sessions.db` answers a project table until that key is
    /// carved, because that is where its rows still are.
    pub fn path(&self, table: &str) -> PathBuf {
        match self {
            StoreAt::File(path) => path.clone(),
            StoreAt::Set { dir, key } => letibot_tokencore::store::split::file_of(dir, key, table),
        }
    }

    /// The directory a set is under, or the file's own - what a line about "the store" names.
    pub fn display(&self) -> String {
        match self {
            StoreAt::Set { dir, .. } => dir.display().to_string(),
            StoreAt::File(path) => path.display().to_string(),
        }
    }
}

pub fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// The environment variable that puts the notes checkout somewhere else - what a test that spawns
/// a daemon sets, so no test writes into the box's real notes.
pub const NOTES_REPO_ENV: &str = "LETIBOT_NOTES_REPO";

/// The repository a project's notes, logs and spills are keyed by: the checkout the workspace is in,
/// or the one it holds - `~/Projects/letibot` is not a checkout, and keying by its path split one
/// project's notes in two, one folder for the parent and one for every session in the checkout.
fn project_repository(workspace: &Path) -> std::path::PathBuf {
    crate::leticode_config::workspace::repository_of(workspace)
        .unwrap_or_else(|| workspace.to_path_buf())
}

/// [`letibot_tools::notes_repo::project_key`] over [`project_repository`], asked once per workspace:
/// it asks git, and the offer reads the notes every round.
fn project_key_cached(workspace: &Path) -> String {
    static KEYS: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());
    let mut keys = KEYS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, k)) = keys.iter().find(|(w, _)| w == workspace) {
        return k.clone();
    }
    let k = letibot_tools::notes_repo::project_key(&project_repository(workspace));
    keys.push((workspace.to_path_buf(), k.clone()));
    k
}

/// What the model card draws under `local`: the alias is this box's own server, so there is no
/// key to hold and nothing to meter.
const LOCAL_FACTS: &str = "this daemon's own server — no key, no meter";

/// The model card's rows in the order it draws them: `local`, the declared fleet, then a block per
/// provider - every catalogue model for a keyed one, its single default for the rest, since that
/// row's job is to ask for the key. Each row is its switch name and the facts drawn under it.
fn model_rows(
    doors: &[&'static letibot_provider::Preset],
    keyed: &[&str],
    cat: &letibot_provider::catalogue::Catalogue,
    fleet: &[(String, String)],
    file: Option<&Path>,
) -> Vec<(String, String)> {
    let mut out = vec![("local".to_string(), LOCAL_FACTS.to_string())];
    for (name, url) in fleet {
        out.push((name.clone(), format!("at {url}")));
    }
    let prices = letibot_provider::keys::prices(file);
    for p in doors {
        let mut names: Vec<String> = cat
            .models(p.catalogue_id)
            .into_iter()
            .map(|(m, _)| m)
            .collect();
        // A door no catalogue carries lists what its endpoint lists, fetched in the background.
        if names.is_empty()
            && p.origin != letibot_provider::presets::Origin::BuiltIn
            && keyed.contains(&p.name)
            && let Ok(creds) = letibot_provider::keys::resolve(p, None, file)
        {
            names = letibot_provider::registry::listed_models(p, &creds).unwrap_or_default();
        }
        // A key with no catalogue behind it still gets its row: the card losing a provider the
        // operator holds a key for would be worse than a row that says it knows no window.
        if !keyed.contains(&p.name) || names.is_empty() {
            names = vec![letibot_provider::name::default_model(p, file, cat)];
        }
        for m in names {
            out.push((format!("{}/{}", p.name, m), p.facts_line(&m, cat, &prices)));
        }
    }
    out
}

/// Unit tests serve fake doors that record every connection, so a probe would read as a request.
#[cfg(not(test))]
fn up_all(urls: &[String]) -> Vec<bool> {
    letibot_provider::reach::up_all(urls)
}

#[cfg(test)]
fn up_all(urls: &[String]) -> Vec<bool> {
    vec![true; urls.len()]
}

/// What this box hosts itself, as the model rows read it: the fleet blocks whose server answers,
/// every self-hosted door, and those of them (and `local`) that are down.
#[derive(Debug, Default, PartialEq)]
struct Hosted {
    fleet: Vec<letibot_provider::keys::LocalModel>,
    doors: Vec<String>,
    down: Vec<String>,
}

/// A fleet block whose server refuses is dropped (a retired unit). A self-hosted door and `local`
/// stay and are marked down. The server the daemon runs on is never down here.
fn hosted_doors(
    doors: &[&'static letibot_provider::Preset],
    reg: &letibot_provider::registry::Registry,
    fleet: Vec<letibot_provider::keys::LocalModel>,
    local_at: String,
    on_local: bool,
    up: impl Fn(&[String]) -> Vec<bool>,
) -> Hosted {
    let ours: Vec<&letibot_provider::Preset> = doors
        .iter()
        .copied()
        .filter(|p| reg.self_hosted(p.name))
        .collect();
    let mut urls: Vec<String> = fleet.iter().map(|m| m.url.clone()).collect();
    urls.extend(ours.iter().map(|p| p.url.to_string()));
    // The daemon's own server is asked only when this session is not on it: there its answer is
    // never read (`local` is not called down), and a probe is a connection a loopback fixture
    // counts as a request.
    if !on_local {
        urls.push(format!("http://{local_at}"));
    }
    let answers = up(&urls);
    let answered = |i: usize| answers.get(i).copied().unwrap_or(true);
    let runs_on = |url: &str| {
        on_local && letibot_provider::reach::authority(url).as_deref() == Some(&local_at)
    };
    let n = fleet.len();
    let fleet = fleet
        .into_iter()
        .enumerate()
        .filter(|(i, m)| answered(*i) || runs_on(&m.url))
        .map(|(_, m)| m)
        .collect();
    let mut down: Vec<String> = ours
        .iter()
        .enumerate()
        .filter(|(i, _)| !answered(n + i))
        .map(|(_, p)| p.name.to_string())
        .collect();
    if !on_local && !answers.last().copied().unwrap_or(true) {
        down.push("local".to_string());
    }
    Hosted {
        fleet,
        doors: ours.iter().map(|p| p.name.to_string()).collect(),
        down,
    }
}

/// The facts for a model the operator named that the card's list does not hold: their own
/// provider's catalogue entry when the catalogue has one, and the flat sentence when it does not.
fn named_model_facts(
    provider: &Option<ProviderConfig>,
    cat: &letibot_provider::catalogue::Catalogue,
    file: Option<&Path>,
) -> String {
    let unknown = letibot_provider::catalogue::ModelFacts::missing_line().to_string();
    let Some(pc) = provider else {
        return LOCAL_FACTS.to_string();
    };
    let Ok(preset) = letibot_provider::registry::lookup(&pc.name, file) else {
        return unknown;
    };
    let model = match &pc.model {
        Some(m) => m.clone(),
        None => preset.default_model(cat),
    };
    preset.facts_line(&model, cat, &letibot_provider::keys::prices(file))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod compaction_trigger_tests {
    use super::*;

    /// The reserve must leave a usable window at every size. The first version
    /// did not: `(w/16).max(8192)` exceeds any window of 8192 or less, which makes
    /// `should_compact` true before a conversation has said anything.
    #[test]
    fn the_headroom_never_swallows_the_window_it_reserves_in() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        for w in [262144u64, 131072, 32768, 16000, 8192, 4096, 2048, 1024] {
            cfg.context_window = Some(w);
            let h = cfg.headroom();
            assert!(
                h < w,
                "window {w}: headroom {h} is not smaller than the window"
            );
            assert!(
                h <= w / 4,
                "window {w}: headroom {h} is more than a quarter"
            );
            // An empty conversation must never be at the wall.
            assert!(
                !cfg.should_compact(0),
                "window {w} compacts an empty session"
            );
            // And a full one must be.
            assert!(cfg.should_compact(w), "window {w} never compacts");
        }
    }

    /// The reserve is the ROUND's: what this door may generate plus the tool results already in
    /// hand. The operator's measured failure, as numbers - a turn added 21,457 tokens on a
    /// 235k-token conversation against a 16,384 reserve, and the next request generated into the
    /// window (`n_tokens 262143`, `truncated=1`).
    #[test]
    fn a_round_reserves_its_own_generation_and_the_results_in_hand() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        // The door the failure was measured on: the operator's own llama-server, whose body carries
        // no `n_predict` at all, so one round's generation is bounded by the window alone.
        cfg.context_window = Some(262_144);
        assert!(cfg.own_server(), "a daemon's own server is the operator's");
        assert_eq!(cfg.output_room(), 32_768, "an eighth of the window");
        assert_eq!(cfg.round_reserve(0), 32_768);
        assert_eq!(
            cfg.headroom(),
            16_384,
            "the turn's reserve is the sixteenth it was"
        );
        // 235k + a sixteenth is inside the window: the turn's own rule says nothing is wrong yet.
        assert!(!cfg.at_the_wall(235_000));
        // And 235k + an eighth is over it: the round about to run must not be sent.
        assert!(cfg.at_the_wall_for_a_round(235_000, 0));
        assert!(cfg.should_compact_a_round(235_000, 0));
        // The results already in hand are the reserve's other half, measured and added.
        assert_eq!(cfg.round_reserve(21_457), 32_768 + 21_457);
        assert!(cfg.at_the_wall_for_a_round(228_000, 21_457));
        assert!(
            !cfg.at_the_wall_for_a_round(228_000, 0),
            "228k + 32,768 is 260,768 of 262,144 - inside"
        );
        // A round is never reserved for less than a turn, whatever the door.
        for w in [262_144u64, 8_192, 4_096, 1_000_000] {
            cfg.context_window = Some(w);
            assert!(cfg.round_reserve(0) >= cfg.headroom(), "window {w}");
            assert!(!cfg.at_the_wall_for_a_round(0, 0), "window {w}");
        }
    }

    /// A metered door keeps the sixteenth it had: its body carries the vendor's own cap, and a
    /// request that overruns it is refused cheaply. Only a door the operator runs gets the eighth.
    #[test]
    fn a_metered_door_keeps_the_turn_s_reserve() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        // No providers file of this box's own: a built-in door with no `hosting = "self"`.
        cfg.providers_file = Some(std::path::PathBuf::from("/nonexistent/providers.toml"));
        cfg.provider = Some(ProviderConfig {
            name: "deepseek".into(),
            ..Default::default()
        });
        cfg.context_window = Some(262_144);
        assert!(!cfg.own_server());
        assert_eq!(cfg.output_room(), cfg.headroom());
        assert_eq!(cfg.round_reserve(0), 16_384);
        assert!(
            !cfg.at_the_wall_for_a_round(235_000, 0),
            "a metered turn's own rule is unchanged"
        );
    }

    /// The cap a main-turn request names, on the doors where naming one is safe. The failure this
    /// is written for: a `darwin/darwin-180b` round that asked for nothing was answered at exactly
    /// 2000 tokens with `finish_reason=length`, on a server whose `-n` was 32768 - the DOOR'S
    /// default, binding because we never named ours.
    #[test]
    fn a_main_turn_names_the_doors_reserve_and_a_metered_door_names_nothing() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        // The window the measured turn ran on. An eighth of it is 4096: above the 2000 that cut
        // the answer off, and exactly what `round_reserve` already leaves free for the round.
        cfg.context_window = Some(32_768);
        assert!(cfg.own_server());
        assert_eq!(cfg.round_output_cap(), Some(4096));
        assert_eq!(
            cfg.round_output_cap().map(u64::from),
            Some(cfg.output_room()),
            "the body asks for what the wall reserves, so the two cannot disagree"
        );
        // The floor travels with it: a small window still gets a round that can write a paragraph.
        // (The quarter clamp cannot bind on this arm - an eighth is never more than a quarter.)
        cfg.context_window = Some(8_192);
        assert_eq!(cfg.round_output_cap(), Some(2048));
        cfg.context_window = Some(1_000_000);
        assert_eq!(cfg.round_output_cap(), Some(125_000));
        // No window known is no cap named: inventing a number for a door nobody measured is the
        // worse answer.
        cfg.context_window = None;
        assert_eq!(cfg.round_output_cap(), None);
        // A metered door is sent NOTHING, as before - its default is the model's documented
        // maximum, and a cap above that is a refusal rather than a cut.
        cfg.providers_file = Some(std::path::PathBuf::from("/nonexistent/providers.toml"));
        cfg.provider = Some(ProviderConfig {
            name: "deepseek".into(),
            ..Default::default()
        });
        cfg.context_window = Some(32_768);
        assert!(!cfg.own_server());
        assert_eq!(cfg.round_output_cap(), None);
    }

    /// The tail's share, and the three answers it can come from: a `hosting = "self"` door's own
    /// `tail_share`, the session's `[compaction] tail_share` over it, and the kind of door's
    /// default under both. Measured as TOKENS of a 262,144 window, so the test never restates the
    /// constant it is checking.
    #[test]
    fn a_self_hosted_door_s_tail_is_smaller_and_the_files_can_say_otherwise() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-tail-share-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let file = dir.join("providers.toml");
        std::fs::write(
            &file,
            "[provider.selfy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nhosting = \"self\"\n\n[provider.away]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\n\n[provider.tuned]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nhosting = \"self\"\ntail_share = 90\n",
        )
        .expect("a providers file");
        let mut cfg = Config::for_this_box("/tmp");
        // This box's own `leticode.toml` is nobody's fixture.
        cfg.leticode = Default::default();
        cfg.providers_file = Some(file.clone());
        cfg.context_window = Some(262_144);
        let tail = |cfg: &Config| {
            letibot_turn::tail_budget_with_share(
                cfg.planning_window(),
                8_000,
                cfg.headroom(),
                cfg.tail_share_per_mille(),
            )
            .expect("this window allows a tail")
        };
        // The daemon's own server, and then a door the operator runs.
        let own = tail(&cfg);
        cfg.provider = Some(ProviderConfig {
            name: "selfy".into(),
            ..Default::default()
        });
        let hosted = tail(&cfg);
        assert!(
            hosted < own,
            "a door the operator runs carries a smaller tail: {hosted} against {own} tokens"
        );
        // The door's own number, when it has one.
        cfg.provider = Some(ProviderConfig {
            name: "tuned".into(),
            ..Default::default()
        });
        assert_eq!(cfg.tail_share_per_mille(), 90);
        assert_eq!(tail(&cfg), 262_144 * 90 / 1_000, "the door's share, whole");
        // And the session's word over the door's, which is this tree's ladder: leticode.toml is
        // read for the session, providers.toml for the door.
        let mut session = crate::leticode_config::LeticodeConfig::default();
        session.compaction.tail_share = Some(120);
        cfg.leticode = session;
        assert_eq!(cfg.tail_share_per_mille(), 120);
        assert_eq!(tail(&cfg), 262_144 * 120 / 1_000);
        // A metered door never asks (its tail is `tail_budget`'s clamp), and it is `own_server`
        // that says which kind this is.
        assert!(cfg.own_server(), "the tuned door is the operator's");
        cfg.provider = Some(ProviderConfig {
            name: "away".into(),
            ..Default::default()
        });
        assert!(!cfg.own_server(), "a door with no `hosting` is metered");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session seated on a NAMED `[model."…"]` entry is a server the operator runs, and it must
    /// not answer with the daemon's own in-process number.
    ///
    /// The two are the same `Config` in every other respect (`provider: None`, an endpoint, a
    /// window), and a named entry given `LOCAL_TAIL_PER_MILLE` re-prefills a large verbatim tail
    /// cold on every fold. The 150 stays for the daemon's own server, whose `n_ctx` cache is
    /// allocated whole; `fleet_model` is the only thing that tells them apart.
    #[test]
    fn a_named_entry_s_tail_is_the_self_hosted_share_and_the_daemon_s_own_is_not() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-fleet-tail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let file = dir.join("providers.toml");
        // The Mac's shape: a llama-server on this machine, named in the file rather
        // than reached as the daemon's `--url`.
        std::fs::write(
            &file,
            "[model.\"darwin-local\"]\nurl = \"http://127.0.0.1:12345/v1/chat/completions\"\nmodel = \"darwin-local\"\n",
        )
        .expect("a providers file");
        let mut cfg = Config::for_this_box("/tmp");
        cfg.leticode = Default::default();
        cfg.context_window = Some(262_144);
        // The daemon's own server: no entry, so the larger tail.
        assert!(cfg.fleet_model.is_none());
        let own = cfg.tail_share_per_mille();
        assert_eq!(
            own,
            letibot_turn::LOCAL_TAIL_PER_MILLE,
            "the daemon's own server keeps the number it was tuned with"
        );
        // The same session seated on the named entry, which is what `/models darwin-local` does.
        let m = letibot_provider::keys::local_models(Some(&file))
            .into_iter()
            .find(|m| m.name == "darwin-local")
            .expect("the fixture's entry");
        let want = crate::harness::parse_local_url(&m.url).expect("a local url");
        crate::harness::seat_local_model(
            &mut cfg,
            &want,
            &m,
            &crate::harness::LocalSwitch::SameWeights,
        );
        assert_eq!(cfg.fleet_model.as_deref(), Some("darwin-local"));
        assert!(cfg.provider.is_none(), "an entry is no `[provider.…]`");
        assert!(
            cfg.own_server(),
            "and it is still hardware the operator runs"
        );
        assert_eq!(
            cfg.tail_share_per_mille(),
            letibot_turn::SELF_HOSTED_TAIL_PER_MILLE,
            "THE DEFECT: a named entry answered with the in-process server's 150"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Mac's own `providers.toml` shape: `[provider.darwin-local]` and
    /// `[provider.darwin-lab2x1]`, each carrying `protocol`, `url`, `model`, `window` and
    /// `hosting = "self"`, and EACH FOLLOWED BY A `[prices."<model>"]` TABLE. This is the file a
    /// report says yields `provider: None`, the local 150 per mille and no `X-Llama-Priority`, so
    /// every door of the chain is checked here: the registry's answer, the absence of a fleet
    /// entry, the name resolver, `/models`, the daemon's own start choice, and the tail a fold
    /// would take.
    #[test]
    fn a_provider_entry_before_a_prices_table_is_still_a_self_hosted_door() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-mac-shape-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let file = dir.join("providers.toml");
        std::fs::write(
            &file,
            "[provider.darwin-local]\n\
             protocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:12345/v1/chat/completions\"\n\
             model = \"darwin-180b-local\"\n\
             window = 262144\n\
             hosting = \"self\"\n\n\
             [prices.\"darwin-180b-local\"]\ninput = 0.0\ncached = 0.0\noutput = 0.0\n\n\
             [provider.darwin-lab2x1]\n\
             protocol = \"chat-completions\"\n\
             url = \"http://lab2x1:8083/v1/chat/completions\"\n\
             model = \"darwin-180b\"\n\
             window = 262144\n\
             hosting = \"self\"\n\n\
             [prices.\"darwin-180b\"]\ninput = 0.0\ncached = 0.0\noutput = 0.0\n",
        )
        .expect("providers.toml");
        // The file parses, and both entries are usable doors: no fault, no refusal.
        assert_eq!(
            letibot_provider::registry::refused(Some(&file)),
            None,
            "the `[prices]` tables must not make a door unreadable"
        );
        assert_eq!(
            letibot_provider::registry::all(Some(&file))
                .iter()
                .filter(|p| p.name.starts_with("darwin"))
                .count(),
            2,
            "both entries are doors"
        );
        for (door, model) in [
            ("darwin-local", "darwin-180b-local"),
            ("darwin-lab2x1", "darwin-180b"),
        ] {
            assert!(
                letibot_provider::registry::self_hosted(door, Some(&file)),
                "`{door}` says `hosting = \"self\"` and must be read as one the operator runs"
            );
            // No `[model."…"]` block exists, so nothing may be read as a fleet entry.
            assert!(
                !letibot_provider::keys::local_models(Some(&file))
                    .iter()
                    .any(|m| m.name == door),
                "`{door}` is a `[provider.§]` entry, not a `[model.§]` block"
            );
            // The resolver that `/models`, a spawn and a start all share.
            let named = crate::slash::model_named(door, Some(&file));
            assert!(
                matches!(
                    &named,
                    crate::slash::Named::Door { name, .. } if *name == door
                ),
                "`{door}` must resolve as a door, and resolved as {named:?}"
            );
            // And what a door becomes at a session: a provider, not the local path.
            let (choice, _) = crate::slash::models_choice(door, Some(model), None, Some(&file))
                .expect("a door with `hosting = \"self\"` needs no key");
            let crate::slash::ModelChoice::Metered(pc) = choice else {
                panic!("`{door}` was seated as the local path: {choice:?}");
            };
            assert_eq!(pc.name, door);
            assert_eq!(pc.model.as_deref(), Some(model));
            let mut cfg = Config::for_this_box(&dir);
            cfg.leticode = Default::default();
            cfg.provider = Some(pc.clone());
            cfg.providers_file = Some(file.clone());
            cfg.context_window = Some(262_144);
            assert!(cfg.own_server(), "`{door}` is hardware the operator runs");
            assert_eq!(
                cfg.tail_share_per_mille(),
                letibot_turn::SELF_HOSTED_TAIL_PER_MILLE,
                "`{door}`'s folds must not pay the in-process server's 150"
            );
            // The daemon's own start choice, through the same string every door takes.
            let d = letibot_provider::keys::default_choice(Some(&file)).expect("a readable file");
            assert!(d.is_none(), "this fixture writes no `[default]`");
            let (start, _) = crate::slash::start_choice(&format!("{door}/{model}"), Some(&file))
                .expect("the standing choice resolves");
            let crate::slash::ModelChoice::Metered(started) = start else {
                panic!("`{door}/{model}` at start was seated as the local path: {start:?}");
            };
            assert_eq!(
                (started.name.as_str(), started.model.as_deref()),
                (door, Some(model))
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Not knowing the window is not a reason to act. A metered provider has no
    /// `/props`, and inventing a number would compact conversations that had room.
    #[test]
    fn an_unknown_window_never_triggers() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        cfg.context_window = None;
        assert!(!cfg.should_compact(u64::MAX));
        // The estimate has no window to be judged against either, and gets none invented.
        assert!(!cfg.pre_emptive_compact(u64::MAX, true, None, true));
        // And the switch is honoured when the window IS known.
        cfg.context_window = Some(1000);
        cfg.auto_compact = false;
        assert!(!cfg.should_compact(999_999));
    }

    /// A metered session and a window, with nothing measured yet.
    fn a_metered_session() -> Config {
        let mut cfg = Config::for_this_box("/tmp");
        cfg.provider = Some(ProviderConfig {
            name: "deepseek".into(),
            ..Default::default()
        });
        cfg.auto_compact = true;
        cfg.context_window = Some(1_000_000);
        cfg.ledger_scale = None;
        cfg
    }

    /// A round that reported `tokens` when the ledger was `ledger` long.
    fn a_report(ledger: u64, tokens: u64) -> ReportedUsage {
        ReportedUsage {
            transcript: "t-1".into(),
            ledger,
            tokens,
        }
    }

    /// The first send: nothing has reported, so four bytes a token of the prompt is the
    /// whole evidence there is - and a prompt that size is folded before it is refused.
    #[test]
    fn the_first_send_of_a_metered_session_folds_on_four_bytes_a_token() {
        let cfg = a_metered_session();
        // 4.2M bytes of prompt, 1.05M tokens: past the 1M window, so past its 62.5k reserve.
        assert_eq!(estimated_before_a_scale(None, 4_200_000, true), 1_050_000);
        assert!(
            cfg.pre_emptive_compact(4_200_000, true, None, true),
            "a first prompt over the window must fold, not learn from a refusal"
        );
        // 3.5M bytes is 875k: under the reserve line (937.5k), and not folded.
        assert_eq!(estimated_before_a_scale(None, 3_500_000, true), 875_000);
        assert!(!cfg.pre_emptive_compact(3_500_000, true, None, true));
    }

    /// What the provider last said, plus only what came after it: a count just under the
    /// window folds once the appends since it pass the window, which is the report's whole use.
    #[test]
    fn a_reported_count_folds_once_what_followed_it_passes_the_window() {
        let cfg = a_metered_session();
        let reported = a_report(3_400_000, 880_000);
        // On its own it is 880k of 1M - inside the reserve, so no fold.
        assert_eq!(
            estimated_before_a_scale(Some(&reported), 3_400_000, true),
            880_000
        );
        assert!(!cfg.pre_emptive_compact(3_400_000, true, Some(&reported), true));
        // 300k bytes appended since it is 75k tokens: 955k, past the wall.
        assert_eq!(
            estimated_before_a_scale(Some(&reported), 3_700_000, true),
            955_000,
            "the report's count plus four bytes a token for the append"
        );
        assert!(cfg.pre_emptive_compact(3_700_000, true, Some(&reported), true));
    }

    /// Comfortably under is not the wall, with a report or without one: the rule above is a
    /// threshold, not a policy to fold whenever a metered session is unmeasured.
    #[test]
    fn a_session_comfortably_under_the_window_is_not_folded() {
        let cfg = a_metered_session();
        let reported = a_report(1_000_000, 400_000);
        assert_eq!(
            estimated_before_a_scale(Some(&reported), 2_200_000, true),
            700_000
        );
        assert!(!cfg.pre_emptive_compact(2_200_000, true, Some(&reported), true));
        // 2.2M bytes and nothing reported is 550k, and it is not folded either.
        assert_eq!(estimated_before_a_scale(None, 2_200_000, true), 550_000);
        assert!(!cfg.pre_emptive_compact(2_200_000, true, None, true));
    }

    /// A ledger in BYTES must not decide the wall on its own: 2.4M bytes against a 1M window
    /// would fold at about 600k. The estimate is bytes divided by four, and it says which number
    /// it uses.
    #[test]
    fn an_unmeasured_session_is_judged_on_the_estimate_and_not_on_its_ledger() {
        let cfg = a_metered_session();
        let ledger = 2_431_232;
        assert!(
            cfg.should_compact(ledger),
            "the premise: the raw ledger is over the window"
        );
        assert_eq!(
            estimated_before_a_scale(None, ledger, true),
            607_808,
            "2,431,232 bytes at four bytes a token"
        );
        assert!(
            !cfg.pre_emptive_compact(ledger, true, None, true),
            "the raw ledger count was read as tokens again"
        );
        // And the estimate's own edge does fold: 3.75M bytes is 937.5k, the wall of a 1M window.
        assert!(cfg.pre_emptive_compact(3_750_000, true, None, true));
    }

    /// A session whose ledger counts tokens (a real vocabulary, as `--features local` gives) must
    /// not be divided by four, or a ledger deeper than the window is judged inside the wall and
    /// refused for length instead of folded.
    #[test]
    fn a_token_ledger_is_not_divided_by_four() {
        let mut cfg = a_metered_session();
        cfg.context_window = Some(32_768);
        let reported = a_report(8_303, 3_635);
        assert_eq!(
            estimated_before_a_scale(None, 64_219, false),
            64_219,
            "a token ledger is already the provider's unit"
        );
        assert_eq!(
            estimated_before_a_scale(Some(&reported), 64_219, false),
            3_635 + (64_219 - 8_303),
            "the report plus what followed it, one for one"
        );
        assert!(
            cfg.pre_emptive_compact(64_219, true, Some(&reported), false),
            "over the window by twice, so the gate must fold it"
        );
        // The same counts on a byte ledger ARE divided, which is what the four is for.
        assert_eq!(estimated_before_a_scale(None, 64_219, true), 16_054);
        assert!(!cfg.pre_emptive_compact(64_219, true, Some(&reported), true));
    }

    /// A measured scale decides exactly as it did, and a report does not reach that door: with a
    /// pair, the count is the ledger's and the window is converted to match it.
    #[test]
    fn a_measured_scale_decides_as_it_always_did() {
        let mut cfg = a_metered_session();
        // About four ledger bytes a token: a 4M window in the ledger's units.
        cfg.ledger_scale = Some((2_400_000, 600_000));
        assert!(
            !cfg.pre_emptive_compact(2_431_232, true, None, true),
            "~600k of 1M is not the wall"
        );
        assert!(
            cfg.pre_emptive_compact(3_990_000, true, None, true),
            "~997k is"
        );
        // A report that says otherwise changes nothing once something measured the ledger.
        let reported = a_report(100, 999_000);
        assert!(!cfg.pre_emptive_compact(2_431_232, true, Some(&reported), true));
        // A local session measures nothing and needs to: its ledger is the prompt.
        let mut local = cfg.clone();
        local.ledger_scale = None;
        local.provider = None;
        assert!(local.pre_emptive_compact(2_431_232, false, None, false));
        // And the boundary is the ROUND's on a local door: nine tenths of the window plus an
        // eighth reserved is over it, where the turn's sixteenth alone would have been inside.
        assert!(local.pre_emptive_compact(900_000, false, None, false));
        assert!(!local.pre_emptive_compact(800_000, false, None, false));
    }

    /// The wall-continuation gate measures the window, not the flag. `should_compact` folds in
    /// `auto_compact`, and the guard turns that flag off WITHOUT freeing anything - so a gate reading
    /// the flag would see room that is not there. The headroom boundary is exclusive.
    #[test]
    fn the_wall_continuation_gate_measures_the_window_not_the_flag() {
        let mut cfg = Config::for_this_box(std::env::temp_dir());
        cfg.context_window = Some(10_000);
        let h = cfg.headroom();
        assert!(h > 0 && h < 10_000, "{h}");
        assert!(
            !cfg.room_for_next_turn(10_000 - h),
            "resident + headroom == window is the wall, not room"
        );
        assert!(
            cfg.room_for_next_turn(10_000 - h - 1),
            "one token under the wall is room"
        );
        // The flag the no-progress guard flips changes nothing here: this is a
        // measurement, and the guard does not free tokens when it flips it.
        cfg.auto_compact = false;
        assert!(cfg.room_for_next_turn(10_000 - h - 1));
        // Unknown window: no room, the same refusal should_compact gives.
        cfg.context_window = None;
        assert!(!cfg.room_for_next_turn(0));
    }
}

/// When this process's bounded scope was made: the bridge names it
/// `letibot-package-<key>-<nanos>.scope`, `nanos` read just before the scope starts.
pub fn scope_started_ms() -> Option<u64> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    scope_started_in(&cgroup)
}

fn scope_started_in(cgroup: &str) -> Option<u64> {
    // The daemon moves itself into a leaf under its scope, so the scope is any component.
    let unit = cgroup
        .lines()
        .last()?
        .split('/')
        .find(|c| c.starts_with("letibot-package-") && c.ends_with(".scope"))?;
    let (_, nanos) = unit.strip_suffix(".scope")?.rsplit_once('-')?;
    Some((nanos.parse::<u128>().ok()? / 1_000_000) as u64)
}

#[cfg(test)]
mod reference_tests {
    use std::collections::BTreeSet;

    use letibot_config_ref::{files::PROMPTS, probe};

    use super::*;

    #[test]
    fn prompts_tables_are_listed() {
        let top: BTreeSet<&str> = probe::serde_fields::<PromptsFile>()
            .unwrap()
            .iter()
            .copied()
            .collect();
        let roots: BTreeSet<&str> = PROMPTS
            .tables
            .iter()
            .map(|t| t.path.split('.').next().unwrap())
            .collect();
        assert_eq!(top, roots);
        let sections: BTreeSet<&str> = SECTION_NAMES
            .iter()
            .copied()
            .chain(["system_extra"])
            .collect();
        for t in PROMPTS.tables {
            assert_eq!(probe::keys_of(t), sections, "[{}]", t.path);
        }
    }

    /// Every listed key loads in both layers.
    #[test]
    fn every_listed_key_loads() {
        let dir = std::env::temp_dir().join(format!("letibot-promptsref-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prompts.toml");
        let paths: Vec<&str> = PROMPTS.tables.iter().map(|t| t.path).collect();
        let refused = probe::refused_examples(&PROMPTS, &paths, |_, doc| {
            std::fs::write(&path, doc).unwrap();
            Prompts::load(&path).map(|_| ())
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(refused.is_empty(), "{refused:#?}");
    }
}

#[cfg(test)]
mod scope_tests {
    #[test]
    fn a_package_scopes_start_is_read_from_its_unit_name() {
        let line = "0::/user.slice/user-1000.slice/user@1000.service/letibot.slice/\
                    letibot-package-a156c9c34c8e-1798184948418275535.scope\n";
        assert_eq!(super::scope_started_in(line), Some(1_798_184_948_418));
        let leaf = "0::/letibot.slice/letibot-package-k-2000000.scope/daemon\n";
        assert_eq!(super::scope_started_in(leaf), Some(2));
        assert_eq!(
            super::scope_started_in("0::/user.slice/session-2.scope\n"),
            None
        );
    }
}
