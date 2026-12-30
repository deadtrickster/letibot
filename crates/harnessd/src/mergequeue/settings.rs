//! The queues' per-project settings - the `[queue]` table of the project's `leticode.toml`
//! found by walking up from the repository the way every `leticode.toml` is found.
//!
//! ```toml
//! [queue]
//! serve = ["letibot/letibot"]    # repositories this daemon is assigned to serve, relative
//!                                 #   to its workspace or absolute (default: none served)
//! serve_subrepos = false          # opt in: every repository found under the workspace
//! owner = "letibot"               # the session (its `/rename` title or its id) that hears
//!                                 #   this project's queue and gate news (default: none - no
//!                                 #   session of the daemon hears it)
//! target = "feat/memory-engine"   # the branch this project lands on
//! merge_via_session = false       # a review that cannot run is handed to the
//!                                 #   project's main session to gate and merge (default: no -
//!                                 #   raise only)
//! red_target = "fix"              # when the target goes red, the reviewer of the
//!                                 #   red tip opens a fix branch through the queue ("fix",
//!                                 #   the default) or the operator is only told ("raise")
//! gate_carry = ["images", "vendor"] # gitignored inputs the gate needs, COPIED from the
//!                                 #   operator's checkout into the landing tree before every
//!                                 #   gate run (default: none)
//! reviewers = "host"              # where this project's reviewers run: `host` (the default -
//!                                 #   on this machine, as the children that author the
//!                                 #   branches do) or `vm` (each reviewer in a firecode
//!                                 #   microVM)
//! gate_host = "lab2x1"             # the gate's machine, when it is not this one: the gate's
//!                                 #   steps run on a host the operator declared in
//!                                 #   `hosts.toml` (default: empty - this machine)
//! gate_poll_seconds = 5.0         # how long the gate waits between two polls of a running
//!                                 #   step there, ±10% each time so a poll does not land on
//!                                 #   the same point of the host's own work (default: 5.0)
//! gate_train = 3                  # how many approved branches one gate may judge together:
//!                                 #   they are rebased one onto the last, gated ONCE, and
//!                                 #   landed one commit at a time. A red stack is bisected
//!                                 #   until the failing branch is parked (default: 1 - one
//!                                 #   branch, one gate)
//! reviewers_at_once = 4           # how many reviewers this queue runs AT ONCE. Default:
//!                                 #   `vm` is the box's VM slots; `host` is what the pool
//!                                 #   of machines can take, from their cores
//! gate_in = "firecode"            # run the gate's steps inside a firecode VM over the gate's
//!                                 #   checkout (read-only, nothing copied back). A machine
//!                                 #   without a working firecode leaves the tip UNJUDGED.
//!                                 #   Default: "host" - the steps run on the gate machine
//! reviewer_hosts = ["lab2x1"]     # opt in: the declared hosts a `host` reviewer may be placed
//!                                 #   on (`["*"]` is all of them). Default: this machine only
//! reviewers_run_suites = true     # opt in: a reviewer's `bash` may run whole test suites.
//!                                 #   Default: refused, a reviewer runs single named tests
//! gate_deadline_minutes = 45      # the deadline of one whole gate run, counted from when the
//!                                 #   run's first step starts; the setup before it has its own
//!                                 #   bound. Default: 30
//! gate_cache_root = "/build/letibot-gate"  # where each gate's BUILD CACHE lives -
//!                                 #   `<root>/<repo>-<hex>` on the box's build disk rather
//!                                 #   than `<placement>/target` on whatever disk the placement
//!                                 #   landed on. Default: the placement's own `target/`
//! gate_cache_days = 3             # a gate placement's `target/` nothing has written to for
//!                                 #   this long is removed when the next gate starts, or the
//!                                 #   daemon does. Default: 3
//! gate_min_free = "30G"           # free space the filesystem holding a gate's target - and
//!                                 #   the landing root - must have before a gate starts: the
//!                                 #   stale caches are removed first, and if that is not
//!                                 #   enough the gate does NOT run. Default: 30G
//! gate_regates = 2                # how many times a daemon that takes the queue may gate a
//!                                 #   RED tip again without a person: each after a growing wait,
//!                                 #   then the tip is parked for a person. Default: 2
//! auto_gate = true                # opt in: a daemon taking the queue gates `main`'s tip and
//!                                 #   re-gates judged tips on its own. Default: false - a target
//!                                 #   gates only for an enqueued branch or `/queue regate`.
//! [queue.claude]                  # the reviewers are headless `claude -p` runs instead of
//!                                 #   letibot children. The table absent is the letibot
//!                                 #   reviewer.
//! binary = "/usr/local/bin/claude" # the executable; an absolute path
//! allowed_tools = ["Read", "Grep"] # `--allowedTools`, default Read, Grep, Glob and the three
//!                                 #   read-only git commands a diff needs
//! permission_mode = "default"     # `--permission-mode`, default "default"
//! timeout_seconds = 3600          # the row's own deadline, default the queue's hour
//! ```
//!
//! `gate_carry` exists because the landing tree is a worktree with nothing gitignored. Entries stay
//! inside the repository: absolute, `..`, `.git` and the root are refused here, a symlink out, a
//! missing or a tracked path at gate time. Copied, never symlinked, so a gate cannot write back.
//!
//! The ACCEPTED key set is the reference's, not this file's: `[queue]` takes every key
//! `letibot --config-reference leticode.toml` lists for it, whether or not this reader reads it,
//! and a key that is not listed there is refused by name. One table has one key set.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use letibot_config_ref::{files::LETICODE, probe};

use crate::leticode_config::LeticodeConfig;

/// The environment names a project's `[queue] gate_env` may set: the apparatus a gate's steps
/// measure against, and nothing that opens a door or moves the gate's own knobs.
pub const GATE_ENV_NAMES: [&str; 7] = [
    "LETIBOT_VOCAB_GGUF",
    "LETIBOT_GLM_GGUF",
    "LETIBOT_CALIBRATION",
    "LETIBOT_COMPLETION_URL",
    "LETIBOT_MODEL_ALIAS",
    "LETIBOT_TEST_CHROME",
    "LETIBOT_SCREEN_BROWSER",
];

/// What a red target sets in motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedTarget {
    /// The reviewer of the red tip opens a fix branch, through the queue like any other, and
    /// the operator is told.
    Fix,
    /// The operator is told, and nothing is opened.
    Raise,
}

impl RedTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            RedTarget::Fix => "fix",
            RedTarget::Raise => "raise",
        }
    }
}

/// Where a project's reviewers run - `[queue] reviewers`, and the one thing a project
/// can say about the review queue's own children. The key is named for WHAT it chooses
/// (which of the queue's children, and where they run) rather than for the machinery
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reviewers {
    /// On this machine - a reviewer is a `gatekeeper`-seated child on the host, in a
    /// checkout of the head it judges. The default.
    #[default]
    Host,
    /// In a firecode microVM - the VM is the boundary, so the reviewer's `bash` asks nobody.
    Vm,
}

impl Reviewers {
    pub fn as_str(self) -> &'static str {
        match self {
            Reviewers::Host => "host",
            Reviewers::Vm => "vm",
        }
    }

    /// The two words, and nothing else - a value this build does not know is refused by name
    /// with both of them in the sentence, rather than defaulted.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "host" => Ok(Reviewers::Host),
            "vm" => Ok(Reviewers::Vm),
            other => Err(format!(
                "reviewers = \"{other}\" — the words are \"host\" (a reviewer runs on this \
                 machine, in a checkout of the head it judges — the default) and \"vm\" (each \
                 reviewer is booted in a firecode microVM)"
            )),
        }
    }
}

/// Where a gate's steps run on the gate machine - `[queue] gate_in`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GateIn {
    /// Directly on the gate machine. The default.
    #[default]
    Host,
    /// Inside a firecode VM over the gate's checkout.
    Firecode,
    /// `[seat] default` decides, resolved when the gate starts. Never what a file says: a gate
    /// whose suite boots VMs cannot run in one, so an unplaced gate is `Host`.
    Seat,
}

impl GateIn {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "host" => Ok(GateIn::Host),
            "firecode" => Ok(GateIn::Firecode),
            other => Err(format!(
                "gate_in = \"{other}\" - the words are \"host\" (the steps run on the gate \
                 machine - the default) and \"firecode\" (each step runs in a firecode VM)"
            )),
        }
    }

    /// The word a resolved gate runs under, for a row that has to say where it ran.
    pub fn as_str(self) -> &'static str {
        match self {
            GateIn::Host => "host",
            GateIn::Firecode => "firecode",
            GateIn::Seat => "the seat's default",
        }
    }
}

/// One project's queue settings, with where they came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSettings {
    /// The branch this project lands on; `None` is *the repository's default* (`main`, else
    /// `master`, else what the main checkout has out).
    pub target: Option<String>,
    /// Decision 4's option. Default `false`: raise only.
    pub merge_via_session: bool,
    /// Decision 11's default. `Fix` unless the project says `raise`.
    pub red_target: RedTarget,
    /// Gitignored paths (relative to the repository's root) copied from the operator's checkout
    /// into the landing tree before every gate run. Empty by default. Each entry has passed
    /// [`super::carry::validate`].
    pub gate_carry: Vec<String>,
    /// Where this project's reviewers run ([`Reviewers`]). `Host` unless the project says `vm`.
    pub reviewers: Reviewers,
    /// How many approved branches one gate may judge together - `[queue] gate_train`. `1`
    /// is one branch and one gate, which is what every project gets until it says otherwise and
    /// what the queue did before this key existed: nothing about the default path changed.
    pub gate_train: usize,
    /// Where this project's GATE runs - `[queue] gate_host`, a name from the operator's
    /// `hosts.toml`, or `None` for this machine (the default, and what every project gets until
    /// it says otherwise). The name is not checked here
    pub gate_host: Option<String>,
    /// How long the gate waits between two polls of a running step - `[queue]
    /// gate_poll_seconds`. [`super::gate::GATE_POLL_DEFAULT`] unless the project says otherwise;
    /// the poll is also the step's poke, so [`super::gate::GATE_POLL_LONGEST`] is a ceiling.
    pub gate_poll: std::time::Duration,
    /// Whether the gate's steps run in a firecode VM - `[queue] gate_in`.
    pub gate_in: GateIn,
    /// The skills this project's reviewers are started with - `[queue] reviewer_skills`. The
    /// bodies are preloaded into each reviewer's prompt, on top of the index every session gets
    /// (`Config::skills`, which the review queue's session carries). Empty is the ordinary case.
    pub reviewer_skills: Vec<String>,
    /// `[queue] reviewers_at_once`. `None` is the placement's own number
    /// ([`super::capacity::review_limit`]).
    pub reviewers_at_once: Option<usize>,
    /// `[queue] reviewer_hosts`, the opt-in to fan reviewers out. Absent is this machine alone
    /// (`["local"]`). `None` is every declared host (`["*"]`). A list is exactly those names.
    pub reviewer_hosts: Option<Vec<String>>,
    /// `[queue] reviewers_run_suites`: a reviewer's `bash` may run whole test suites. Off by
    /// default, because the gate runs the suite and a reviewer that repeats it dies at its limits.
    pub reviewers_run_suites: bool,
    /// `[queue] gate_deadline_minutes`: one gate run's deadline. `None` is the daemon's thirty
    /// minutes ([`super::gate::GATE_DEADLINE`]).
    pub gate_deadline: Option<std::time::Duration>,
    /// `[queue] gate_regates`: how many times a daemon taking the queue may gate a judged tip
    /// again on its own ([`super::verbs::regate_at_start`]). `0` never does, and every tip is a
    /// person's to re-gate.
    pub gate_regates: u32,
    /// `[queue] auto_gate`: the opt-in for a daemon taking the queue to gate the target's tip on
    /// its own and re-gate judged tips (`[queue] auto_gate`, or an `auto_gate = true` line in the
    /// repository's AGENTS.md). Default `false`: a target gate runs only for an explicitly
    /// enqueued branch, an explicit `/queue regate`, or this opt-in.
    pub auto_gate: bool,
    /// `[queue] grant_ttl_hours`: how long a session answer on a relayed queue card covers the
    /// queue. It covers every later reviewer, so it is bounded in time rather than by one seat.
    pub grant_ttl_hours: u64,
    /// `[queue.claude]`, when this project's reviewers are Claude Code runs (`claude -p`) instead
    /// of letibot children. `None`, the table absent, is the letibot reviewer.
    pub claude: Option<super::review::claude::Settings>,
    /// `[queue] gate_min_free`: free space the filesystem holding a gate's target - and the
    /// landing root - must have before a gate starts. [`GATE_MIN_FREE`] unless the project says
    /// otherwise.
    pub gate_min_free: u64,
    /// `[queue] gate_env`: variables handed to every gate step, on this machine or the gate host,
    /// over the gate's own environment. Only the apparatus names (`GATE_ENV_NAMES`); empty by
    /// default, which is the environment the gate built before this key existed.
    pub gate_env: BTreeMap<String, String>,
    /// `[queue] gate_cache_root`: where every gate's build cache lives, `<root>/<repo>-<hex>` - a
    /// directory on the box's build disk rather than under the placement. `None` keeps the
    /// placement's own `target/`, which is every gate's directory until an operator says this.
    pub gate_cache_root: Option<PathBuf>,
    /// `[queue] gate_cache_days`: a gate placement's `target/` nothing has written to for this
    /// many days is removed. [`GATE_CACHE_DAYS`] unless the project says otherwise.
    pub gate_cache_days: u64,
    /// `[queue] serve`: repositories this daemon is assigned to serve, as written - a relative
    /// path is resolved against the daemon's workspace. Empty means no queue is served.
    pub serve: Vec<PathBuf>,
    /// `[queue] serve_subrepos`: assign every repository the workspace is a session of (the old
    /// parent-folder discovery). Off by default; `serve` names one repository explicitly.
    pub serve_subrepos: bool,
    /// `[queue] owner`: the session (its `/rename` title or its id) that hears this project's
    /// queue and gate news. `None` is nobody: the queue runs, `queue status` still answers, and
    /// the operator's heads still draw it, but no session of the daemon is told.
    pub owner: Option<String>,
    /// The file they were read from, for the pane; `None` when there was none.
    pub path: Option<PathBuf>,
}

impl Default for QueueSettings {
    fn default() -> Self {
        QueueSettings {
            target: None,
            merge_via_session: false,
            red_target: RedTarget::Fix,
            gate_carry: Vec::new(),
            reviewers: Reviewers::Host,
            gate_train: 1,
            gate_host: None,
            gate_poll: super::gate::GATE_POLL_DEFAULT,
            // A gate is a seat with no head: `[seat] default` decides, and the daemon resolves it
            // when the gate starts. A fixture that wants this machine says `GateIn::Host`.
            gate_in: GateIn::Host,
            reviewer_skills: Vec::new(),
            reviewers_at_once: None,
            reviewer_hosts: Some(vec!["local".to_string()]),
            reviewers_run_suites: false,
            gate_deadline: None,
            gate_regates: GATE_REGATES,
            auto_gate: false,
            grant_ttl_hours: GRANT_TTL_HOURS,
            gate_min_free: GATE_MIN_FREE,
            gate_cache_root: None,
            gate_cache_days: GATE_CACHE_DAYS,
            gate_env: BTreeMap::new(),
            claude: None,
            serve: Vec::new(),
            serve_subrepos: false,
            owner: None,
            path: None,
        }
    }
}

/// What this reader reads out of `[queue]`. NOT the accepted set, which is the reference's
/// ([`keys_are_documented`]): a key documented and not read here is accepted and left alone, so
/// the table cannot be refused by the reader that happens not to have learned the key yet.
#[derive(Debug, Default, serde::Deserialize)]
struct QueueTable {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    merge_via_session: Option<bool>,
    #[serde(default)]
    red_target: Option<String>,
    #[serde(default)]
    gate_carry: Vec<String>,
    #[serde(default)]
    reviewers: Option<String>,
    #[serde(default)]
    gate_host: Option<String>,
    /// A real number, because a poll every second and a half is a setting an operator may want.
    /// `f64` so that a zero, a negative and a nonsense are refused by name below.
    #[serde(default)]
    gate_poll_seconds: Option<f64>,
    #[serde(default)]
    gate_in: Option<String>,
    /// The reviewer's declared skills; a name that resolves to nothing is refused by the `task`
    /// tool before the child starts, not silently dropped.
    #[serde(default)]
    reviewer_skills: Vec<String>,
    /// `i64`, not `usize`, so that `0` and a negative number are refused with a sentence naming
    /// the key rather than with a deserialiser's complaint about a type.
    #[serde(default)]
    gate_train: Option<i64>,
    #[serde(default)]
    reviewers_at_once: Option<i64>,
    #[serde(default)]
    reviewer_hosts: Option<Vec<String>>,
    #[serde(default)]
    reviewers_run_suites: Option<bool>,
    #[serde(default)]
    grant_ttl_hours: Option<i64>,
    #[serde(default)]
    gate_deadline_minutes: Option<i64>,
    /// `[queue] gate_cache_root`: a path as the box reads it, `~` or absolute. Refused rather
    /// than guessed when it is neither.
    #[serde(default)]
    gate_cache_root: Option<String>,
    /// `i64` for the reason `gate_train` is: `0` is refused by name.
    #[serde(default)]
    gate_cache_days: Option<i64>,
    /// A size as `parse_size` reads it (`30G`, `512M`). A number nothing can parse is refused by
    /// name, never defaulted - a floor that quietly became 30 GiB is a rule nobody can read.
    #[serde(default)]
    gate_min_free: Option<String>,
    #[serde(default)]
    gate_regates: Option<i64>,
    #[serde(default)]
    auto_gate: Option<bool>,
    /// `[queue.gate_env]`: a table of NAME = "value", validated against [`GATE_ENV_NAMES`] by
    /// [`gate_env_of`] rather than deserialised into a map, so a bad name is refused by name.
    #[serde(default)]
    gate_env: Option<toml::Value>,
    /// `[queue] serve`: relative paths resolve against the daemon's workspace.
    #[serde(default)]
    serve: Vec<String>,
    #[serde(default)]
    serve_subrepos: Option<bool>,
    /// `[queue] owner`: the session name or id whose model hears this project's queue news.
    #[serde(default)]
    owner: Option<String>,
    /// `[queue.claude]`: present is *this project's reviewers are Claude Code runs*.
    #[serde(default)]
    claude: Option<ClaudeTable>,
}

/// `[queue.claude]`, as far as this reader reads it. The accepted set is the reference's, as it
/// is for the table above.
#[derive(Debug, Default, serde::Deserialize)]
struct ClaudeTable {
    #[serde(default)]
    binary: Option<String>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    /// `i64`, not `usize`, so that `0` and a negative number are refused with a sentence naming the
    /// key rather than with a deserialiser's complaint about a type.
    #[serde(default)]
    timeout_seconds: Option<i64>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct FileWithQueue {
    #[serde(default)]
    queue: Option<toml::Value>,
}

/// Whether the reference lists `key` under table `path`: as one of that table's own keys, or as
/// the root of a table listed under it (`claude`, for `[queue]`).
fn reference_lists(path: &str, key: &str) -> bool {
    let prefix = format!("{path}.");
    LETICODE.tables.iter().any(|t| {
        if t.path == path {
            t.keys.iter().any(|k| probe::matches(k.key, key))
        } else {
            t.path
                .strip_prefix(&prefix)
                .is_some_and(|rest| probe::matches(rest.split('.').next().unwrap_or(rest), key))
        }
    })
}

/// Every key the reference lists under `path`, sub-table roots included, sorted: the sentence a
/// refusal carries.
fn listed_keys(path: &str) -> Vec<&'static str> {
    let prefix = format!("{path}.");
    let mut out: Vec<&'static str> = Vec::new();
    for t in LETICODE.tables {
        if t.path == path {
            out.extend(t.keys.iter().map(|k| k.key));
        } else if let Some(rest) = t.path.strip_prefix(&prefix) {
            out.push(rest.split('.').next().unwrap_or(rest));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The refusal of a key the reference does not list, naming it and naming every key that is.
/// `is not a key` is the phrase [`probe::refuses_name`] looks for.
fn not_a_key(path: &str, key: &str) -> String {
    let listed = listed_keys(path);
    let listed = listed
        .iter()
        .map(|k| format!("`{k}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[{path}] `{key}` is not a key; the keys are {listed} — `letibot --config-reference \
         leticode.toml` says what each means"
    )
}

/// The accepted key set of `[queue]` and of every table under it, read from the reference rather
/// than from a list kept beside this reader. A key the reference lists and this reader does not
/// read is accepted and left for the reader that owns it, as the census's three always were. A key
/// the reference does not list is refused by name, so a typo costs the operator a sentence rather
/// than a silently ignored setting. Two readers with two lists refuse a documented file.
fn keys_are_documented(path: &str, table: &toml::Value) -> Result<(), String> {
    // Not a table is a value, and `try_into` says what it found in the file's own words.
    let Some(items) = table.as_table() else {
        return Ok(());
    };
    for (key, value) in items {
        if !reference_lists(path, key) {
            return Err(not_a_key(path, key));
        }
        let sub = format!("{path}.{key}");
        if LETICODE.table(&sub).is_some() {
            keys_are_documented(&sub, value)?;
        }
    }
    Ok(())
}

/// `[queue.gate_env]`: the table of NAME = "value" a gate hands every step. Only the apparatus
/// names in [`GATE_ENV_NAMES`], and a path for the three path names, an absolute one.
fn gate_env_of(
    value: Option<&toml::Value>,
    path: &Path,
) -> Result<BTreeMap<String, String>, String> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let list = GATE_ENV_NAMES
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let Some(table) = value.as_table() else {
        return Err(format!(
            "{}: [queue.gate_env] is a table of NAME = \"value\" pairs; the names are {list}",
            path.display()
        ));
    };
    let mut out = BTreeMap::new();
    for (name, value) in table {
        if !GATE_ENV_NAMES.contains(&name.as_str()) {
            return Err(format!(
                "{}: [queue.gate_env] `{name}` is not an environment variable the gate hands a \
                 step; the names are {list}",
                path.display()
            ));
        }
        let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "{}: [queue.gate_env] `{name}` must be a non-empty string",
                path.display()
            ));
        };
        if text.contains(['\n', '\r']) {
            return Err(format!(
                "{}: [queue.gate_env] `{name}` is one line, not a multi-line string",
                path.display()
            ));
        }
        if (name.ends_with("_GGUF")
            || name == "LETIBOT_CALIBRATION"
            || name == "LETIBOT_SCREEN_BROWSER")
            && !text.starts_with('/')
        {
            return Err(format!(
                "{}: [queue.gate_env] `{name}` = {text:?} is a path on the gate machine and must \
                 be absolute",
                path.display()
            ));
        }
        if name == "LETIBOT_COMPLETION_URL"
            && !text
                .rsplit_once(':')
                .is_some_and(|(h, p)| !h.is_empty() && !h.contains('/') && p.parse::<u16>().is_ok())
        {
            return Err(format!(
                "{}: [queue.gate_env] `LETIBOT_COMPLETION_URL` = {text:?} is HOST:PORT, with no \
                 scheme - the live tests parse it that way",
                path.display()
            ));
        }
        out.insert(name.clone(), text.to_string());
    }
    Ok(out)
}

/// A queue grant's life when `[queue] grant_ttl_hours` is not set.
pub const GRANT_TTL_HOURS: u64 = 24;

/// A gate's build cache is removed after this many days with nothing written to it - `[queue]
/// gate_cache_days`. Three days: a gate runs on every landing, so a cache untouched for three is
/// one whose repository stopped landing there, not one between two runs.
pub const GATE_CACHE_DAYS: u64 = 3;

/// Free space the filesystem holding a gate's target must have before a gate starts - `[queue]
/// gate_min_free`, and the same floor for the landing root. Thirty GiB: the incident this exists
/// for ended with 4 GiB free and firecode refusing to boot a VM under 6.
pub const GATE_MIN_FREE: u64 = 30 << 30;
/// How many automatic re-gates of one judged tip a daemon may make when `[queue] gate_regates` is
/// not set: two, so a machine that was loaded for one gate is not mistaken for a red branch, and a
/// branch that is red stays red for a person rather than for a loop.
pub const GATE_REGATES: u32 = 2;

/// The settings from the nearest `leticode.toml` at or above `repo`. No file or no `[queue]` is
/// the defaults. A `[queue]` that does not parse, or names a key the reference does not list, is
/// an `Err`, never a default.
pub fn for_repository(repo: &Path) -> Result<QueueSettings, String> {
    let Some(path) = LeticodeConfig::discover(repo) else {
        return Ok(QueueSettings {
            auto_gate: agents_declares_auto_gate(repo),
            ..QueueSettings::default()
        });
    };
    let mut s = parse(&path)?;
    if agents_declares_auto_gate(repo) {
        s.auto_gate = true;
    }
    Ok(s)
}

/// Whether the repository's AGENTS.md opts into the daemon gating the target on its own: the
/// line `auto_gate = true` (or `auto_gate: true`), the file next to `[queue] auto_gate = true`.
pub fn agents_declares_auto_gate(repo: &Path) -> bool {
    let Some(text) = std::fs::read_to_string(repo.join("AGENTS.md")).ok() else {
        return false;
    };
    text.lines().any(|line| {
        let l = line.trim().trim_start_matches('-').trim();
        l.eq_ignore_ascii_case("auto_gate = true") || l.eq_ignore_ascii_case("auto_gate: true")
    })
}

/// Parse one file's `[queue]` table.
pub fn parse(path: &Path) -> Result<QueueSettings, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let file: FileWithQueue = toml::from_str(&text).map_err(|e: toml::de::Error| {
        let why = letibot_config_ref::redact::toml_error(&text, e.span(), e.message());
        format!("{}: {why}", path.display())
    })?;
    let Some(table) = file.queue else {
        return Ok(QueueSettings {
            path: Some(path.to_path_buf()),
            ..Default::default()
        });
    };
    keys_are_documented("queue", &table).map_err(|e| format!("{}: {e}", path.display()))?;
    let q: QueueTable = table
        .try_into()
        .map_err(|e| format!("{}: [queue]: {e}", path.display()))?;
    let gate_env = gate_env_of(q.gate_env.as_ref(), path)?;
    let red_target = match q.red_target.as_deref().map(str::trim) {
        None | Some("fix") => RedTarget::Fix,
        Some("raise") => RedTarget::Raise,
        Some(other) => {
            return Err(format!(
                "{}: [queue] red_target = \"{other}\" — the words are \"fix\" (the reviewer of the \
                 red tip opens a fix branch through the queue) and \"raise\" (the operator is \
                 told, nothing is opened)",
                path.display()
            ));
        }
    };
    let reviewers = match q.reviewers.as_deref().map(str::trim) {
        None => Reviewers::Host,
        Some(w) => Reviewers::parse(w).map_err(|e| format!("{}: [queue] {e}", path.display()))?,
    };
    let gate_in = match q.gate_in.as_deref() {
        // Nobody said: the host. A gate whose own suite boots VMs cannot run inside one, so the
        // seat default (a VM) never moves a queue gate; `gate_in = "firecode"` is the ask for one.
        None => GateIn::Host,
        Some(w) => GateIn::parse(w).map_err(|e| format!("{}: [queue] {e}", path.display()))?,
    };
    let gate_train = match q.gate_train {
        None => 1,
        Some(n) if n >= 1 => n as usize,
        Some(other) => {
            return Err(format!(
                "{}: [queue] gate_train = {other} — it is how many approved branches one gate may \
                 judge together, so it is 1 (one branch, one gate — the default) or more. `0` would \
                 mean a train that never runs a gate",
                path.display()
            ));
        }
    };
    let gate_regates = match q.gate_regates {
        None => GATE_REGATES,
        Some(n) if n >= 0 => n as u32,
        Some(other) => {
            return Err(format!(
                "{}: [queue] gate_regates = {other} - it is how many times a daemon taking the \
                 queue may gate a red tip again on its own, so it is 0 or more (the default is \
                 {GATE_REGATES})",
                path.display()
            ));
        }
    };
    let grant_ttl_hours = match q.grant_ttl_hours {
        None => GRANT_TTL_HOURS,
        Some(n) if n >= 1 => n as u64,
        Some(other) => {
            return Err(format!(
                "{}: [queue] grant_ttl_hours = {other} - it is how long a queue grant lasts, so \
                 it is 1 or more (the default is {GRANT_TTL_HOURS})",
                path.display()
            ));
        }
    };
    let gate_deadline = match q.gate_deadline_minutes {
        None => None,
        Some(n) if n >= 1 => Some(std::time::Duration::from_secs(n as u64 * 60)),
        Some(other) => {
            return Err(format!(
                "{}: [queue] gate_deadline_minutes = {other} - it is how long one gate run may \
                 take, so it is 1 or more (the default is 30)",
                path.display()
            ));
        }
    };
    // A poll is also the step's poke, so an interval the watchdog's window cannot carry would end
    // a healthy step: two polls, one of them missed, have to fit inside that window.
    let gate_poll = match q.gate_poll_seconds {
        None => super::gate::GATE_POLL_DEFAULT,
        Some(s) => {
            let longest = super::gate::GATE_POLL_LONGEST.as_secs_f64();
            // 0.1 s is below one ssh round trip, so a smaller number could only mean a tighter
            // loop - the one setting that would spend the CPU this parameter exists to save.
            if !(s.is_finite() && s >= 0.1 && s <= longest) {
                return Err(format!(
                    "{}: [queue] gate_poll_seconds = {s} - it is how long the gate waits between \
                     two polls of a running step, so it is a number of seconds from 0.1 to {longest} \
                     (the default is {}). Each poll is also what tells the step that the daemon is \
                     still there, and a longer gap than that ends a healthy step",
                    path.display(),
                    super::gate::GATE_POLL_DEFAULT.as_secs_f64()
                ));
            }
            std::time::Duration::from_secs_f64(s)
        }
    };
    let mut gate_carry = Vec::new();
    for entry in &q.gate_carry {
        let rel = super::carry::validate(entry).map_err(|e| format!("{}: {e}", path.display()))?;
        gate_carry.push(rel.to_string_lossy().into_owned());
    }
    // A number of reviewers, or nothing. Zero is refused rather than read as "no reviewers":
    // a queue that claims nothing is a queue nobody can tell from a broken one, and an operator
    // who wants none wants `reviewers` left alone and the target not red.
    let reviewers_at_once = match q.reviewers_at_once {
        None => None,
        Some(n) if n >= 1 => Some(n as usize),
        Some(n) => {
            return Err(format!(
                "{}: [queue] reviewers_at_once = {n} - a queue runs at least one reviewer at a \
                 time, so the smallest number that means anything here is 1 (and leaving the key \
                 out is the placement's own number)",
                path.display()
            ));
        }
    };
    // Absent is this machine. `["*"]` becomes `None`, every declared host. An empty entry
    // and a forbidden host are refused by name rather than dropped.
    let reviewer_hosts = match q.reviewer_hosts {
        None => Some(vec![super::review::hosts::LOCAL.to_string()]),
        Some(list) => {
            let mut out: Vec<String> = Vec::new();
            for entry in &list {
                let name = entry.trim();
                if name.is_empty() {
                    return Err(format!(
                        "{}: [queue] reviewer_hosts has an empty entry - every entry is a host \
                         name the operator declared in `hosts.toml`, or `\"local\"` for this \
                         machine",
                        path.display()
                    ));
                }
                if super::review::hosts::is_forbidden(name) {
                    return Err(format!(
                        "{}: [queue] reviewer_hosts names `{name}`, which is never used",
                        path.display()
                    ));
                }
                if !out.iter().any(|e| e == name) {
                    out.push(name.to_string());
                }
            }
            if out.iter().any(|e| e == "*") {
                None
            } else {
                Some(out)
            }
        }
    };
    // Where a gate's build cache goes, and the two numbers that decide when it is given back.
    let gate_cache_root = match q.gate_cache_root.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(p) if p.starts_with('/') || p.starts_with("~") => Some(PathBuf::from(p)),
        Some(other) => {
            return Err(format!(
                "{}: [queue] gate_cache_root = \"{other}\" - it is where every gate's build \
                 cache lives (`<root>/<repo>-<hex>`), so it is an absolute path or one starting \
                 with `~`: a relative path would name a directory inside whichever tree a gate \
                 happened to be gating",
                path.display()
            ));
        }
    };
    let gate_cache_days = match q.gate_cache_days {
        None => GATE_CACHE_DAYS,
        Some(n) if n >= 1 => n as u64,
        Some(other) => {
            return Err(format!(
                "{}: [queue] gate_cache_days = {other} - it is how many days a gate's build \
                 cache may go unwritten before it is removed, so it is 1 or more (the default is \
                 {GATE_CACHE_DAYS})",
                path.display()
            ));
        }
    };
    // A size, or nothing. A word nothing can read is refused by name: this floor is the one thing
    // between a full root disk and a gate run, and a typo must not silently mean the default.
    let gate_min_free = match q.gate_min_free.as_deref().map(str::trim) {
        None | Some("") => GATE_MIN_FREE,
        Some(size) => letibot_tools::exec::diskio::parse_size(size).map_err(|e| {
            format!(
                "{}: [queue] gate_min_free = \"{size}\" - {e}. It is the free space the \
                 filesystem holding a gate's target - and the landing root - must have before a \
                 gate starts (the default is {}), written as `30G` or `512M`",
                path.display(),
                letibot_tools::exec::scope::human_bytes(GATE_MIN_FREE)
            )
        })?,
    };
    let mut serve = Vec::new();
    for entry in &q.serve {
        let raw = entry.trim();
        if raw.is_empty() {
            return Err(format!(
                "{}: [queue] serve has an empty entry - every entry is a path of a repository \
                 this daemon is assigned to serve, relative to its workspace or absolute",
                path.display()
            ));
        }
        let p = PathBuf::from(raw);
        if !serve.contains(&p) {
            serve.push(p);
        }
    }
    // Absent or blank is nobody: a project that names no owner has no session hearing its queue.
    let owner = q
        .owner
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty());
    Ok(QueueSettings {
        serve,
        serve_subrepos: q.serve_subrepos.unwrap_or(false),
        owner,
        gate_carry,
        gate_in,
        reviewers,
        gate_host: q
            .gate_host
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty()),
        gate_env,
        gate_poll,
        reviewers_at_once,
        reviewer_hosts,
        reviewers_run_suites: q.reviewers_run_suites.unwrap_or(false),
        gate_deadline,
        gate_regates,
        auto_gate: q.auto_gate.unwrap_or(false),
        grant_ttl_hours,
        gate_min_free,
        gate_cache_root,
        gate_cache_days,
        claude: match q.claude {
            None => None,
            Some(c) => Some(claude_settings(&c, path)?),
        },
        target: q
            .target
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
        merge_via_session: q.merge_via_session.unwrap_or(false),
        red_target,
        gate_train,
        reviewer_skills: q
            .reviewer_skills
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        path: Some(path.to_path_buf()),
    })
}

/// `[queue.claude]` as the reviewer's settings. A missing or relative binary, an empty tool and a
/// timeout of nothing are refused BY NAME - the table is the one switch a project has for running
/// a reviewer that is not a session, and a typo in it must not be read as *off*.
fn claude_settings(
    c: &ClaudeTable,
    path: &Path,
) -> Result<super::review::claude::Settings, String> {
    let binary = c.binary.as_deref().map(str::trim).unwrap_or_default();
    if binary.is_empty() {
        return Err(format!(
            "{}: [queue.claude] names no `binary` - this table is how a project says its reviewers \
             are headless `claude -p` runs, so it is the path of that executable, or the table is \
             left out and the letibot reviewer runs as before",
            path.display()
        ));
    }
    if !Path::new(binary).is_absolute() {
        return Err(format!(
            "{}: [queue.claude] binary = \"{binary}\" - it is an absolute path to the `claude` \
             executable, because a run's working directory is the reviewer's clone of the branch \
             and a relative path would name a file inside it",
            path.display()
        ));
    }
    let mut settings = super::review::claude::Settings::new(PathBuf::from(binary));
    if !c.allowed_tools.is_empty() {
        let mut tools: Vec<String> = Vec::new();
        for entry in &c.allowed_tools {
            let name = entry.trim();
            if name.is_empty() {
                return Err(format!(
                    "{}: [queue.claude] allowed_tools has an empty entry - every entry is a tool \
                     name the run may use, and a reviewer allowed nothing can read nothing",
                    path.display()
                ));
            }
            if !tools.iter().any(|t| t == name) {
                tools.push(name.to_string());
            }
        }
        settings.allowed_tools = tools;
    }
    if let Some(mode) = c.permission_mode.as_deref().map(str::trim) {
        if mode.is_empty() {
            return Err(format!(
                "{}: [queue.claude] permission_mode is empty - leave the key out for the run's \
                 own mode (`{}`), or name the one Claude Code should start in",
                path.display(),
                super::review::claude::DEFAULT_PERMISSION_MODE
            ));
        }
        settings.permission_mode = mode.to_string();
    }
    match c.timeout_seconds {
        None => {}
        Some(n) if n >= 1 => settings.timeout = std::time::Duration::from_secs(n as u64),
        Some(n) => {
            return Err(format!(
                "{}: [queue.claude] timeout_seconds = {n} - it is how long a review run may take \
                 before the queue ends it with SIGINT, so the smallest number that means anything \
                 here is 1 (and leaving the key out is the queue's own hour)",
                path.display()
            ));
        }
    }
    Ok(settings)
}

/// The target for `repo` - the project's, else the repository's default.
pub fn target_for(repo: &Path, settings: &QueueSettings) -> Option<String> {
    settings
        .target
        .clone()
        .or_else(|| super::git::default_target(repo))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> (PathBuf, PathBuf) {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "letibot-queue-settings-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        std::fs::write(dir.join("leticode.toml"), text).unwrap();
        (dir.clone(), dir.join("repo"))
    }

    /// The whole file is parsed for `[queue]`, so a line broken in another table is this error too.
    #[test]
    fn a_broken_header_line_is_not_quoted() {
        let (dir, _) =
            file("[mcp.a]\nheaders = { Authorization = \"Bearer fake-mcp-token-0123\"\n");
        let why = parse(&dir.join("leticode.toml")).unwrap_err();
        assert!(!why.contains("fake-mcp-token"), "{why}");
        assert!(why.contains("line 2"), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Decisions 4, 11 and 12 are per project, read from the project's own file, walked up to.
    #[test]
    fn a_project_names_its_target_its_red_policy_and_its_fallback() {
        let (dir, repo) = file(
            "main_model = \"local\"\n[queue]\ntarget = \"feat/memory-engine\"\n\
             merge_via_session = true\nred_target = \"raise\"\n",
        );
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.target.as_deref(), Some("feat/memory-engine"));
        assert!(s.merge_via_session);
        assert_eq!(s.red_target, RedTarget::Raise);
        // The model reader still reads the same file.
        assert!(LeticodeConfig::load(&dir.join("leticode.toml")).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gate_deadline_minutes_is_read_and_zero_is_refused() {
        let (dir, repo) = file("[queue]\ngate_deadline_minutes = 45\n");
        assert_eq!(
            for_repository(&repo).unwrap().gate_deadline,
            Some(std::time::Duration::from_secs(45 * 60))
        );
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ngate_deadline_minutes = 0\n",
        )
        .unwrap();
        let e = for_repository(&repo).unwrap_err();
        assert!(e.contains("gate_deadline_minutes = 0"), "{e}");
        std::fs::write(dir.join("leticode.toml"), "[queue]\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().gate_deadline, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The re-gate budget: read from the project, two by default, and a negative number refused by
    /// name - `0` is a real answer (the queue never re-gates a judged tip on its own).
    #[test]
    fn gate_regates_is_read_and_a_negative_is_refused() {
        let (dir, repo) = file("[queue]\ngate_regates = 0\n");
        assert_eq!(for_repository(&repo).unwrap().gate_regates, 0);
        std::fs::write(dir.join("leticode.toml"), "[queue]\ngate_regates = 5\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().gate_regates, 5);
        std::fs::write(dir.join("leticode.toml"), "[queue]\ngate_regates = -1\n").unwrap();
        let e = for_repository(&repo).unwrap_err();
        assert!(e.contains("gate_regates = -1"), "{e}");
        std::fs::write(dir.join("leticode.toml"), "[queue]\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().gate_regates, GATE_REGATES);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_table_is_the_defaults_and_an_unknown_key_is_refused_by_name() {
        let (dir, repo) = file("main_model = \"local\"\n");
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.target, None);
        assert!(
            !s.merge_via_session,
            "decision 4: raise only, unless the project opts in"
        );
        assert_eq!(s.red_target, RedTarget::Fix);
        assert!(s.gate_carry.is_empty(), "nothing is carried unless named");
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ntarget_branch = \"x\"\n",
        )
        .unwrap();
        let e = for_repository(&repo).unwrap_err();
        assert!(e.contains("target_branch"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `reviewers` says where this project's reviewers run, and `host` is what a project that
    /// says nothing gets. A word this build does not
    /// know is refused BY NAME with both of them in the sentence, like every other key here.
    #[test]
    fn reviewers_defaults_to_host_and_a_word_this_build_does_not_know_is_refused() {
        let (dir, repo) = file("main_model = \"local\"\n[queue]\ntarget = \"main\"\n");
        assert_eq!(for_repository(&repo).unwrap().reviewers, Reviewers::Host);
        std::fs::write(dir.join("leticode.toml"), "[queue]\nreviewers = \"vm\"\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().reviewers, Reviewers::Vm);
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\nreviewers = \"firecode\"\n",
        )
        .unwrap();
        let e = for_repository(&repo).unwrap_err();
        assert!(e.contains("\"firecode\""), "{e}");
        assert!(e.contains("\"host\"") && e.contains("\"vm\""), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The census's two numbers are `leticode-config`'s - read from the user's file and the
    /// project's over it - and this reader ACCEPTS them rather than refusing the whole table. A
    /// project that moves its census's threshold must not lose its target.
    #[test]
    fn the_census_numbers_are_accepted_here_and_read_by_the_config() {
        let (dir, repo) = file(
            "[queue]\ntarget = \"main\"\nstuck_after_seconds = 900\nstuck_repeat_seconds = \
             7200\n",
        );
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.target.as_deref(), Some("main"));
        // And the reader that owns them reads the same file.
        let cfg = LeticodeConfig::load(&dir.join("leticode.toml")).unwrap();
        assert_eq!(cfg.queue.stuck_after_seconds, Some(900));
        assert_eq!(cfg.queue.stuck_repeat_seconds, Some(7200));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `gate_host` is a machine's name or nothing - a value that is only whitespace is the
    /// default (this machine), not a host called `""`, and a name is passed on as written.
    #[test]
    fn gate_host_is_a_name_or_nothing() {
        let (dir, repo) = file("main_model = \"local\"\n[queue]\ntarget = \"main\"\n");
        assert_eq!(for_repository(&repo).unwrap().gate_host, None);
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ngate_host = \"lab2x1\"\n",
        )
        .unwrap();
        assert_eq!(
            for_repository(&repo).unwrap().gate_host.as_deref(),
            Some("lab2x1")
        );
        std::fs::write(dir.join("leticode.toml"), "[queue]\ngate_host = \"  \"\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().gate_host, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `[queue] gate_cache_root`, `gate_cache_days` and `gate_min_free`: the build disk a gate
    /// writes its cache to, how long a cache may sit unwritten, and the floor below which a gate
    /// does not start. Absent is every gate's behaviour before this key existed, and each refusal
    /// names its own key rather than letting a typo become a default.
    #[test]
    fn the_gate_cache_keys_are_read_and_each_refusal_names_its_key() {
        let (dir, repo) = file("[queue]\ntarget = \"main\"\n");
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.gate_cache_root, None, "the placement's own `target/`");
        assert_eq!(s.gate_cache_days, GATE_CACHE_DAYS);
        assert_eq!(s.gate_min_free, GATE_MIN_FREE);

        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ngate_cache_root = \"/build/letibot-gate\"\ngate_cache_days = 7\n\
             gate_min_free = \"50G\"\n",
        )
        .unwrap();
        let s = for_repository(&repo).unwrap();
        assert_eq!(
            s.gate_cache_root.as_deref(),
            Some(std::path::Path::new("/build/letibot-gate"))
        );
        assert_eq!(s.gate_cache_days, 7);
        assert_eq!(s.gate_min_free, 50 << 30);

        // `~` is kept as written: it is THIS box's home here and the far machine's there.
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ngate_cache_root = \"~/build/gate\"\n",
        )
        .unwrap();
        assert_eq!(
            for_repository(&repo).unwrap().gate_cache_root.as_deref(),
            Some(std::path::Path::new("~/build/gate"))
        );

        for (text, want) in [
            (
                "[queue]\ngate_cache_root = \"build/gate\"\n",
                "gate_cache_root",
            ),
            ("[queue]\ngate_cache_days = 0\n", "gate_cache_days"),
            ("[queue]\ngate_cache_days = -1\n", "gate_cache_days"),
            (
                "[queue]\ngate_min_free = \"thirty gigs\"\n",
                "gate_min_free",
            ),
        ] {
            std::fs::write(dir.join("leticode.toml"), text).unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `gate_poll_seconds` is the wait between two polls: five seconds unless named, a real number
    /// (not a whole one), and refused BY NAME where the step's watchdog would read the gap as a
    /// dead daemon rather than a slow one.
    #[test]
    fn gate_poll_is_seconds_and_refused_past_the_watchdog_window() {
        let (dir, repo) = file("main_model = \"local\"\n[queue]\ntarget = \"main\"\n");
        assert_eq!(
            for_repository(&repo).unwrap().gate_poll,
            crate::mergequeue::gate::GATE_POLL_DEFAULT,
            "the default is the tick every step's watchdog already counts"
        );
        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\ngate_poll_seconds = 1.5\n",
        )
        .unwrap();
        assert_eq!(
            for_repository(&repo).unwrap().gate_poll,
            std::time::Duration::from_millis(1500)
        );
        for bad in ["0", "-2", "0.01", "60"] {
            std::fs::write(
                dir.join("leticode.toml"),
                format!("[queue]\ngate_poll_seconds = {bad}\n"),
            )
            .unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains("gate_poll_seconds"), "{bad}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `gate_train` is one branch and one gate unless a project says more, and `0` is refused
    /// by name rather than read as *a train that never runs a gate*.
    #[test]
    fn gate_train_is_one_unless_named_and_zero_is_refused() {
        let (dir, repo) = file("main_model = \"local\"\n[queue]\ntarget = \"main\"\n");
        assert_eq!(
            for_repository(&repo).unwrap().gate_train,
            1,
            "the default is today's behaviour: one branch, one gate"
        );
        assert_eq!(QueueSettings::default().gate_train, 1);
        std::fs::write(dir.join("leticode.toml"), "[queue]\ngate_train = 3\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().gate_train, 3);
        for bad in ["0", "-2"] {
            std::fs::write(
                dir.join("leticode.toml"),
                format!("[queue]\ngate_train = {bad}\n"),
            )
            .unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains("gate_train"), "{bad}: {e}");
            assert!(e.contains(bad), "{bad}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `reviewers_at_once` and `reviewer_hosts` are read per project. Absent hosts mean this
    /// machine alone, `["*"]` is every declared host, and `lubuntu3` is refused by name.
    #[test]
    fn the_reviewers_limit_and_its_pool_are_read_or_refused_by_name() {
        let (dir, repo) = file("main_model = \"local\"\n[queue]\ntarget = \"main\"\n");
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.reviewers_at_once, None, "the placement's own number");
        assert_eq!(
            s.reviewer_hosts,
            Some(vec!["local".to_string()]),
            "reviewers stay on this machine unless the project opts in"
        );
        assert_eq!(QueueSettings::default().reviewer_hosts, s.reviewer_hosts);

        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\nreviewers_at_once = 6\nreviewer_hosts = [\"lab2x1\", \" lubuntu2 \", \
             \"lab2x1\"]\n",
        )
        .unwrap();
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.reviewers_at_once, Some(6));
        assert_eq!(
            s.reviewer_hosts.as_deref(),
            Some(["lab2x1".to_string(), "lubuntu2".to_string()].as_slice()),
            "trimmed, and a name twice is one machine"
        );

        std::fs::write(
            dir.join("leticode.toml"),
            "[queue]\nreviewer_hosts = [\"*\"]\n",
        )
        .unwrap();
        assert_eq!(
            for_repository(&repo).unwrap().reviewer_hosts,
            None,
            "`*` is every declared host"
        );

        for (text, want) in [
            ("[queue]\nreviewers_at_once = 0\n", "reviewers_at_once"),
            ("[queue]\nreviewers_at_once = -2\n", "reviewers_at_once"),
            (
                "[queue]\nreviewer_hosts = [\"lab2x1\", \"\"]\n",
                "reviewer_hosts",
            ),
            (
                "[queue]\nreviewer_hosts = [\"lab2x1\", \"lubuntu3\"]\n",
                "lubuntu3",
            ),
        ] {
            std::fs::write(dir.join("leticode.toml"), text).unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `gate_carry` is read as paths inside the repository, and an entry outside it is refused
    /// by name - the whole `[queue]` with it, never silently dropped.
    #[test]
    fn gate_carry_is_paths_inside_the_repository_and_one_outside_is_refused_by_name() {
        let (dir, repo) = file("[queue]\ngate_carry = [\"images\", \"./vendor/\"]\n");
        let s = for_repository(&repo).unwrap();
        assert_eq!(
            s.gate_carry,
            vec!["images".to_string(), "vendor".to_string()]
        );
        for bad in ["/etc", "../sibling", "images/../../x", ".git", ".", ""] {
            std::fs::write(
                dir.join("leticode.toml"),
                format!("[queue]\ngate_carry = [\"images\", \"{bad}\"]\n"),
            )
            .unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains(&format!("\"{bad}\"")), "{bad}: {e}");
            assert!(e.contains("gate_carry"), "{bad}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `[queue.claude]` is what makes a project's reviewers headless `claude -p` runs, and the
    /// table absent is the letibot reviewer - so OFF is the default every project already had. The
    /// binary, the tools and the timeout are the project's; the rest is the module's own default.
    #[test]
    fn the_claude_table_is_off_until_a_project_names_a_binary() {
        let (dir, repo) = file("[queue]\ntarget = \"main\"\n");
        assert_eq!(
            for_repository(&repo).unwrap().claude,
            None,
            "a queue nobody configured runs letibot reviewers, exactly as before"
        );

        std::fs::write(
            dir.join("leticode.toml"),
            "[queue.claude]\nbinary = \"/usr/local/bin/claude\"\n",
        )
        .unwrap();
        let claude = for_repository(&repo).unwrap().claude.expect("the run");
        assert_eq!(claude.binary, PathBuf::from("/usr/local/bin/claude"));
        assert_eq!(
            claude.allowed_tools,
            super::super::review::claude::DEFAULT_TOOLS
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>(),
            "a reader, a searcher and a lister: nothing that can write"
        );
        assert_eq!(
            claude.permission_mode,
            super::super::review::claude::DEFAULT_PERMISSION_MODE
        );
        assert_eq!(
            claude.timeout,
            super::super::review::claude::DEFAULT_TIMEOUT,
            "the queue's own hour, until a project says otherwise"
        );

        std::fs::write(
            dir.join("leticode.toml"),
            "[queue.claude]\nbinary = \"/opt/claude\"\nallowed_tools = [\"Read\", \"Bash(git diff:*)\", \
             \"Read\"]\npermission_mode = \"bypassPermissions\"\ntimeout_seconds = 90\n",
        )
        .unwrap();
        let claude = for_repository(&repo).unwrap().claude.expect("the run");
        assert_eq!(claude.binary, PathBuf::from("/opt/claude"));
        assert_eq!(
            claude.allowed_tools,
            vec!["Read".to_string(), "Bash(git diff:*)".to_string()],
            "trimmed, and a tool named twice is one tool"
        );
        assert_eq!(claude.permission_mode, "bypassPermissions");
        assert_eq!(claude.timeout, std::time::Duration::from_secs(90));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A `[queue.claude]` this build cannot obey is refused BY NAME - the whole table with it. A
    /// binary nobody can run, an empty tool and a timeout of nothing are a project that meant to
    /// have Claude reviewers and would otherwise be read as *off*.
    #[test]
    fn a_claude_table_that_cannot_be_obeyed_is_refused_by_name() {
        let (dir, repo) = file("[queue.claude]\nbinary = \"/usr/local/bin/claude\"\n");
        for (text, want) in [
            ("[queue.claude]\nallowed_tools = [\"Read\"]\n", "binary"),
            ("[queue.claude]\nbinary = \"\"\n", "binary"),
            ("[queue.claude]\nbinary = \"claude\"\n", "absolute"),
            (
                "[queue.claude]\nbinary = \"/opt/claude\"\nallowed_tools = [\"Read\", \"\"]\n",
                "allowed_tools",
            ),
            (
                "[queue.claude]\nbinary = \"/opt/claude\"\npermission_mode = \"  \"\n",
                "permission_mode",
            ),
            (
                "[queue.claude]\nbinary = \"/opt/claude\"\ntimeout_seconds = 0\n",
                "timeout_seconds",
            ),
            (
                "[queue.claude]\nbinary = \"/opt/claude\"\ntimeout_seconds = -5\n",
                "timeout_seconds",
            ),
            (
                "[queue.claude]\nbinary = \"/opt/claude\"\nbinaryy = \"/x\"\n",
                "binaryy",
            ),
        ] {
            std::fs::write(dir.join("leticode.toml"), text).unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `[queue] serve` assigns the repositories a daemon serves; `serve_subrepos` opts into the
    /// old parent-folder discovery. An empty path is refused by name.
    #[test]
    fn serve_assigns_repositories_and_an_empty_entry_is_refused() {
        let (dir, repo) =
            file("[queue]\nserve = [\"letibot/letibot\", \"/srv/other\"]\nserve_subrepos = true\n");
        let s = for_repository(&repo).unwrap();
        assert_eq!(
            s.serve,
            vec![
                PathBuf::from("letibot/letibot"),
                PathBuf::from("/srv/other")
            ]
        );
        assert!(s.serve_subrepos);
        std::fs::write(dir.join("leticode.toml"), "[queue]\nserve = [\"  \"]\n").unwrap();
        let e = for_repository(&repo).unwrap_err();
        assert!(e.contains("[queue] serve"), "{e}");
        assert!(e.contains("empty entry"), "{e}");
        std::fs::write(dir.join("leticode.toml"), "[queue]\n").unwrap();
        let s = for_repository(&repo).unwrap();
        assert!(
            s.serve.is_empty() && !s.serve_subrepos,
            "nothing assigned by default"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `[queue.claude]` is the QUEUE's table, and the model reader must still read the file: a
    /// session of that project losing its models because a reviewer was configured would be a
    /// second, silent cost of one key.
    #[test]
    fn the_model_reader_still_reads_a_file_with_a_claude_table() {
        let (dir, _repo) = file(
            "main_model = \"local\"\n[queue.claude]\nbinary = \"/usr/local/bin/claude\"\n\
             timeout_seconds = 600\n",
        );
        assert!(
            LeticodeConfig::load(&dir.join("leticode.toml")).is_ok(),
            "the `[queue]` table is the queue's own reader's, and this one ignores what it does \
             not know"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Auto-gating is opt-in: off by default, on from `[queue] auto_gate = true` or from an
    /// `auto_gate = true` line in the repository's AGENTS.md.
    #[test]
    fn auto_gate_is_off_by_default_and_opted_into_from_file_or_agents_md() {
        let (dir, repo) = file("main_model = \"local\"\n");
        assert!(!for_repository(&repo).unwrap().auto_gate);
        std::fs::write(dir.join("leticode.toml"), "[queue]\nauto_gate = true\n").unwrap();
        assert!(for_repository(&repo).unwrap().auto_gate);
        std::fs::write(dir.join("leticode.toml"), "[queue]\nauto_gate = false\n").unwrap();
        assert!(!for_repository(&repo).unwrap().auto_gate);
        std::fs::write(dir.join("leticode.toml"), "[queue]\n").unwrap();
        std::fs::write(repo.join("AGENTS.md"), "# agents\n\nauto_gate = true\n").unwrap();
        assert!(for_repository(&repo).unwrap().auto_gate);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `[queue] owner` is the session name or id whose model hears the queue; absent or blank
    /// names nobody, so a project with no owner keeps every session of the daemon silent.
    #[test]
    fn owner_is_read_and_absent_or_blank_is_nobody() {
        let (dir, repo) = file("[queue]\nowner = \"letibot\"\n");
        assert_eq!(
            for_repository(&repo).unwrap().owner.as_deref(),
            Some("letibot")
        );
        std::fs::write(dir.join("leticode.toml"), "[queue]\nowner = \"  \"\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().owner, None);
        std::fs::write(dir.join("leticode.toml"), "[queue]\n").unwrap();
        assert_eq!(for_repository(&repo).unwrap().owner, None);
        assert_eq!(QueueSettings::default().owner, None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod reference_tests {
    use std::collections::BTreeSet;

    use super::*;

    fn fields<'de, T: serde::Deserialize<'de>>() -> BTreeSet<&'static str> {
        probe::serde_fields::<T>()
            .unwrap()
            .iter()
            .copied()
            .collect()
    }

    /// Every key this reader reads is one the reference lists: it keeps no key of its own. The
    /// accepted set is the reference's ([`keys_are_documented`]), so this is the direction that
    /// still bites — a field added here and not to the reference is refused at parse time. The
    /// comparison is against the same list the reader consults, sub-table roots (`claude`)
    /// included, not against one table's keys alone.
    #[test]
    fn every_key_this_reader_has_is_listed() {
        for (path, read) in [
            ("queue", fields::<QueueTable>()),
            ("queue.claude", fields::<ClaudeTable>()),
        ] {
            let listed: BTreeSet<&'static str> = listed_keys(path).into_iter().collect();
            let private: Vec<&str> = read.difference(&listed).copied().collect();
            assert!(
                private.is_empty(),
                "[{path}] read here and not in the reference: {private:?}"
            );
        }
    }

    /// A `[queue]` with every key the reference documents, plus `[queue.claude]`, read by EVERY
    /// reader of that table: the queue's own and the model's. A documented key one reader has never
    /// heard of refuses the whole table, and the project's reviewer cannot start. The document is
    /// built from the reference rather than typed out, so it says what the reference says the day a
    /// key is added.
    #[test]
    fn the_documented_queue_table_loads_in_every_reader() {
        let mut doc = String::new();
        for path in ["queue", "queue.claude"] {
            let t = LETICODE
                .table(path)
                .unwrap_or_else(|| panic!("[{path}] not listed"));
            doc.push_str(&format!("[{}]\n", t.path));
            doc.push_str(t.needs);
            for k in t.keys {
                doc.push_str(&format!("{} = {}\n", probe::concrete(k.key), k.example));
            }
            doc.push('\n');
        }
        let dir =
            std::env::temp_dir().join(format!("letibot-queue-documented-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("leticode.toml");
        std::fs::write(&path, &doc).unwrap();
        // The queue's reader: the table is accepted, and what this reader owns of it is read.
        let s = parse(&path).unwrap_or_else(|why| {
            panic!("the queue's reader refused the documented table: {why}\n{doc}")
        });
        assert_eq!(s.target.as_deref(), Some("main"));
        assert_eq!(s.serve, vec![PathBuf::from("letibot/letibot")]);
        assert!(s.serve_subrepos);
        assert_eq!(s.owner.as_deref(), Some("letibot"));
        assert_eq!(s.gate_train, 4);
        assert!(s.merge_via_session && s.reviewers_run_suites && s.auto_gate);
        assert!(s.claude.is_some(), "`[queue.claude]` is read here");
        // The model's reader: the same file, and its three census keys READ rather than merely
        // tolerated - a session of this project keeping its models is the other half of the fix.
        let cfg = LeticodeConfig::load(&path).unwrap_or_else(|why| {
            panic!("the model's reader refused the documented table: {why}\n{doc}")
        });
        assert_eq!(cfg.queue.stuck_after_seconds, Some(900));
        assert_eq!(cfg.queue.stuck_repeat_seconds, Some(7200));
        assert_eq!(cfg.queue.mute, vec!["letibot".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A key the reference does not list is still refused, by name, in the sub-table as in the
    /// table: the tolerance is for documented keys, not for typos.
    #[test]
    fn an_undocumented_key_is_refused_in_either_table() {
        for (doc, key) in [
            ("[queue]\nserve2 = [\"x\"]\n", "serve2"),
            ("[queue.claude]\nbinaryy = \"/x\"\n", "binaryy"),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "letibot-queue-undocumented-{}-{}",
                std::process::id(),
                key
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("leticode.toml");
            std::fs::write(&path, doc).unwrap();
            let why = parse(&path).unwrap_err();
            assert!(why.contains(key), "{doc}: {why}");
            assert!(probe::refuses_name(&why), "{doc}: {why}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod gate_env_tests {
    use super::*;

    fn file(text: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "letibot-queue-gate-env-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("leticode.toml"), text).unwrap();
        (dir.clone(), dir)
    }

    #[test]
    fn gate_env_is_the_apparatus_names_only_and_refused_by_name() {
        let (dir, repo) = file(
            "[queue.gate_env]\nLETIBOT_VOCAB_GGUF = \"/models/qwen-00001-of-00006.gguf\"\n\
             LETIBOT_GLM_GGUF = \"/models/glm-00001-of-00006.gguf\"\n\
             LETIBOT_COMPLETION_URL = \"192.168.1.9:8080\"\n\
             LETIBOT_MODEL_ALIAS = \"qwen-3.8-flash-next\"\n",
        );
        let s = for_repository(&repo).unwrap();
        assert_eq!(s.gate_env.len(), 4);
        assert_eq!(
            s.gate_env.get("LETIBOT_COMPLETION_URL").map(String::as_str),
            Some("192.168.1.9:8080")
        );
        assert!(QueueSettings::default().gate_env.is_empty());
        for (text, want) in [
            ("[queue]\ngate_env = { PATH = \"/bin\" }\n", "PATH"),
            (
                "[queue.gate_env]\nLETIBOT_VOCAB_GGUF = \"relative.gguf\"\n",
                "LETIBOT_VOCAB_GGUF",
            ),
            (
                "[queue.gate_env]\nLETIBOT_COMPLETION_URL = \"http://x:8080\"\n",
                "LETIBOT_COMPLETION_URL",
            ),
            (
                "[queue.gate_env]\nLETIBOT_MODEL_ALIAS = \"\"\n",
                "LETIBOT_MODEL_ALIAS",
            ),
            (
                "[queue.gate_env]\nLETIBOT_MODEL_ALIAS = 7\n",
                "LETIBOT_MODEL_ALIAS",
            ),
            (
                "[queue.gate_env]\nLETIBOT_COMPLETION_URL = \"a:notaport\"\n",
                "LETIBOT_COMPLETION_URL",
            ),
        ] {
            std::fs::write(dir.join("leticode.toml"), text).unwrap();
            let e = for_repository(&repo).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The documented `[queue.gate_env]` table loads through this reader as well as the model's.
    #[test]
    fn the_documented_gate_env_table_loads() {
        let t = LETICODE.table("queue.gate_env").expect("listed");
        let mut doc = format!("[{}]\n{}", t.path, t.needs);
        for k in t.keys {
            doc.push_str(&format!("{} = {}\n", k.key, k.example));
        }
        let (dir, repo) = file(&doc);
        let s = parse(&dir.join("leticode.toml")).unwrap_or_else(|why| panic!("{why}\n{doc}"));
        assert_eq!(s.gate_env.len(), 7);
        LeticodeConfig::load(&dir.join("leticode.toml")).unwrap_or_else(|why| {
            panic!("the model's reader refused the documented table: {why}\n{doc}")
        });
        let _ = std::fs::remove_dir_all(dir);
        let _ = repo;
    }

    #[test]
    fn gate_env_may_name_the_screen_apparatus() {
        let (dir, repo) = file(
            "[queue.gate_env]\nLETIBOT_TEST_CHROME = \"1\"\n\
             LETIBOT_SCREEN_BROWSER = \"/home/dead/.local/bin/google-chrome\"\n",
        );
        let s = for_repository(&repo).unwrap();
        assert_eq!(
            s.gate_env.get("LETIBOT_TEST_CHROME").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            s.gate_env.get("LETIBOT_SCREEN_BROWSER").map(String::as_str),
            Some("/home/dead/.local/bin/google-chrome")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
