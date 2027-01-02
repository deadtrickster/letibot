//! The daemon's command line, as a function rather than a `main`.

//! `harnessd` - the daemon.
//!
//! ```text
//! harnessd [--workspace DIR] [--socket PATH] [--store DIR] [--project KEY]
//!          [--dialect glm|qwen] [--model ALIAS] [--endpoint HOST:PORT]
//!          [--vocab GGUF] [--system TEXT] [--system-file FILE]
//!          [--effort off|low|medium|high|max]
//!          [--spill-inline BYTES] [--spill-lines LINES] [--spill-dir DIR]
//!          [--max-tool-rounds N|off] [--stall-rounds N] [--session ID] [--title NAME]
//!          [--prompt TEXT ...]        run these, print the answers, exit
//!          [--slash VERB ...]         a head's slash verb, in order with --prompt:
//!                                     `--prompt hi --slash "models deepseek" --prompt again`
//!
//! store queries - no socket, no vocabulary, no model:
//! harnessd --store PATH --list-sessions [--workspace DIR] [--tsv]
//! harnessd --store PATH --listen WORDS... [--workspace DIR]   (/listen, offline)
//! harnessd --store PATH --latest-session [--workspace DIR]
//! harnessd --store PATH --resolve-session NAME [--scope DIR]
//! harnessd --store PATH --find-session NAME --scope DIR
//! harnessd --store PATH --rename ID TITLE
//! harnessd --store PATH --delete ID
//! ```
//!
//! With no `--prompt` it serves the socket and waits. Attach a head with
//! `letibot-tui --socket PATH`.
//!
//! # The store queries answer before anything is loaded
//!
//! `--list-sessions` and its three siblings return before `Parts::load`, before
//! the endpoint health check and before the socket is bound. That is not an
//! optimisation: `letibot --sessions` has to work when the model server is down, and
//! a listing that first insisted on a 0.6-second GGUF load and a live `/health`
//! would be a listing you cannot use to find out what went wrong.
//!
//! With one or more `--prompt` it runs them in order and exits - which is what
//! makes a scripted session a shell command rather than a program, and it is how
//! `letibot-m1` drives its own measurement.

use std::path::PathBuf;

pub(crate) mod continue_foreign;
mod help;
/// The one-shot's job tail, in a file of its own: it is the only part of this loop that waits.
mod oneshot;

use help::{config_notice, knows, removed, usage};

use crate::config::{
    AdjudicatorChoice, Config, Disclosure, Reviewers, Seat, SpillPolicy, SpillStorage,
};
use crate::{Daemon, Dialect, Outcome, OutcomeSaid, Parts, Sessions};
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{Meaning, StoredSession};
use letibot_turn::Endpoint;

/// Resolve the credentials and open the seat. Every refusal in here names what was looked
/// at, because "no flowy" and "the wrong flowy" must not read alike. The daemon's boot
/// said on the first session's hub.
struct Boot {
    hub: Option<std::sync::Arc<letibot_sessionlog::hub::Hub>>,
}

impl Boot {
    fn new(registry: &letibot_sessionlog::registry::Registry, session_id: &str) -> Boot {
        Boot {
            hub: registry.get(session_id),
        }
    }

    fn say(&self, code: &str, detail: String) {
        if let Some(h) = &self.hub {
            h.warn(code, detail);
        }
    }

    /// The next step of the boot.
    fn step(&self, what: impl std::fmt::Display) {
        eprintln!("  starting: {what}");
        // On the record too: for a daemon killed outright, the last step on it is where it was.
        crate::start_record::step(&what);
        self.say("daemon_starting", format!("starting: {what}"));
    }

    /// The worker is about to run: a prompt is taken from now on.
    fn done(&self) {
        self.say(
            "daemon_started",
            "started: the daemon takes prompts now".into(),
        );
    }

    /// Why the boot failed, on the hub, and a moment for a head to read it before the caller
    /// shuts the daemon down. Answers `why`, for the caller's `Err`.
    fn failed(&self, why: String) -> String {
        self.say(
            "daemon_start_failed",
            format!("the daemon did not start: {why}"),
        );
        // The head drains its queue on its own thread; the hubs close at `shutdown`.
        std::thread::sleep(std::time::Duration::from_millis(750));
        why
    }
}

fn open_seat(f: &crate::config::FlowyConfig) -> Result<letibot_flowy::Seat, String> {
    let onboarding = letibot_flowy::Onboarding {
        addr: f.addr.clone(),
        agent: f.seat.clone(),
        token: None,
        token_file: f.token_file.clone(),
        config_dir: None,
        read_env: true,
        // The node on the command line is the operator's own; the env file's `FLOWY_ALLOW_LAN`
        // covers the other door.
        allow_lan: f.addr.is_some(),
    };
    let creds = letibot_flowy::creds::discover(&onboarding).map_err(|e| e.to_string())?;
    let seat = letibot_flowy::Seat::open(creds, None, None).map_err(|e| e.to_string())?;
    if f.new_reader {
        let r = seat
            .declare_reader()
            .map_err(|e| format!("declaring the reader: {e}"))?;
        eprintln!(
            "harnessd: declared inbox reader `{}` at cursor {}",
            r.reader, r.cursor
        );
    }
    Ok(seat)
}

/// Apply a `main_model` from a file to the session's config. A `main_model` is a model
/// name, the same shape the operator types for `--model` and the names `/models` offers: a
/// `provider/model` for a metered session, a bare alias for a local one.
pub(crate) fn apply_main_model(
    cfg: &mut Config,
    model: &str,
    bound: Option<&str>,
) -> Option<String> {
    if let Some((provider, m)) = model.split_once('/') {
        cfg.provider = Some(crate::config::ProviderConfig {
            name: provider.to_string(),
            model: Some(m.to_string()),
            api_key: None,
            thinking: false,
        });
        return None;
    }
    // A bare alias: the file is saying *answer locally, on this model*.
    cfg.provider = None;
    match bound {
        Some(b) if b != model => Some(format!(
            "main_model = \"{model}\" names a local alias, and the command line bound \
             `--model {b}`. This session tokenises with {b}'s vocabulary, so {b} is the model \
             it runs on and the file's alias is not applied — the server is serving one set \
             of weights and ids from another are valid numbers that mean other words. The \
             file's alias still cleared the provider, which is the half that decides who \
             answers."
        )),
        _ => {
            cfg.model = model.to_string();
            None
        }
    }
}

/// What a bare `--model` meant, once resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CliModel {
    /// A door answered, and its model is now on `cfg.provider`. `said` is the sentence the start
    /// line carries when the name did not already spell the model (`deepseek -> deepseek/…`).
    Door { said: Option<String> },
    /// The local binding: today's meaning, decided by the flags below.
    Local,
}

/// A `--model` on a line with no `--provider`: a word that is a door - or a `door/MODEL` pair - is
/// that door and the model it sends, which is what the request would otherwise send as the model
/// id. Anything else keeps today's meaning, the local binding. In a function so the rule is
/// testable without opening a session.
pub(crate) fn cli_door_model(cfg: &mut Config, given: &str) -> CliModel {
    let cat = letibot_provider::catalogue::Catalogue::load();
    let r = letibot_provider::name::resolve(given, cfg.providers_file.as_deref(), &cat);
    let letibot_provider::name::Name::Provider { preset, model } = r.name else {
        return CliModel::Local;
    };
    cfg.provider = Some(crate::config::ProviderConfig {
        name: preset.name.to_string(),
        model: Some(model),
        api_key: None,
        thinking: false,
    });
    CliModel::Door { said: r.said }
}

/// `[default]` in providers.toml applied to a daemon's config: the model every session that never chose starts on,
/// through `/models`' own door, so it may name a door, a `PROVIDER/MODEL` pair, a door's alias or a fleet entry.
/// `Err` is a name nothing answers to, with `/models`' lines, and `cfg` is untouched - never a built-in door in its place.
pub fn apply_default_choice(
    cfg: &mut Config,
    file: Option<&std::path::Path>,
) -> Result<(), Vec<String>> {
    let path = file
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(letibot_provider::keys::config_file);
    // What the disclosure says when the daemon's own server answers: the model it was launched on.
    let on_the_own_server = |cfg: &Config, origin: String| crate::config::ModelSource {
        level: crate::leticode_config::Level::Builtin,
        value: Some(cfg.model.clone()),
        file: None,
        origin,
        note: None,
    };
    let d = match letibot_provider::keys::default_choice(file) {
        Ok(Some(d)) => d,
        Ok(None) => {
            cfg.model_source = on_the_own_server(
                cfg,
                format!(
                    "the local server this daemon was launched against, {}",
                    cfg.endpoint.authority()
                ),
            );
            return Ok(());
        }
        Err(u) => {
            eprintln!(
                "  {u} — the standing choice could not be read, so new sessions \
                 start on the local server this daemon was launched against"
            );
            cfg.model_source = on_the_own_server(
                cfg,
                format!(
                    "the local server this daemon was launched against, {} — the \
                     `[default]` block could not be read",
                    cfg.endpoint.authority()
                ),
            );
            return Ok(());
        }
    };
    let (choice, notes) = crate::slash::start_choice(&d.spec(), file)?;
    for note in &notes {
        eprintln!("  providers.toml [default]: {note}");
    }
    match choice {
        // A door goes on `provider` as the file wrote it: a bare door's model stays the door's default.
        crate::slash::ModelChoice::Metered(pc) => cfg.provider = Some(pc),
        // A fleet entry seats the daemon on it the way a child is seated on one, so every session
        // it opens starts there and `/models local` is a return to it. One `/props` probe decides
        // which weights answer, before anything moves; its refusal names the key that asserts it.
        crate::slash::ModelChoice::Local(m) => {
            let want = crate::harness::parse_local_url(&m.url)
                .map_err(|e| vec![format!("[model.\"{}\"] {e}", m.name)])?;
            // The family is the daemon's own dialect, and only where it has a vocabulary to be
            // that dialect's: a start with no GGUF has no basis, so a template that matches nothing
            // is refused here rather than guessed, as it is in a session.
            let family = cfg.vocab_gguf.is_some().then_some(cfg.dialect);
            let switch =
                crate::harness::local_switch_decision(&want, &m, cfg.vocab_gguf.as_deref(), family)
                    .map_err(|why| vec![why])?;
            cfg.provider = None;
            crate::harness::seat_local_model(cfg, &want, &m, &switch);
            // A window the block states beats the probe, as `--context-window` does; none stated is
            // read off the entry's own `/props` where the daemon's window always was.
            if cfg.context_window.is_none() {
                cfg.context_window = m.profile.window;
            }
        }
        // `provider = "local"` is no standing choice, which the reader already answered; a word the
        // resolver folded onto the own server means the same thing.
        crate::slash::ModelChoice::OwnServer => {
            cfg.model_source = on_the_own_server(
                cfg,
                format!(
                    "the local server this daemon was launched against, {}",
                    cfg.endpoint.authority()
                ),
            );
            return Ok(());
        }
    }
    let origin = format!("[default] in {}", path.display());
    cfg.model_source = crate::config::ModelSource {
        level: crate::leticode_config::Level::Builtin,
        value: Some(d.spec()),
        file: Some(path),
        origin,
        note: None,
    };
    Ok(())
}

/// What `--spill-inline VALUE` and `--spill-lines VALUE` do to a `Config` - the flags' whole
/// body, in a function so the one thing they must get right is a value a test can read. Each flag
/// names one cap and leaves the other as the files set it; `--spill-inline 0` is the whole cap off,
/// which is what that flag has always meant.
fn apply_spill_flag(cfg: &mut Config, arg: &str, value: &str) -> Result<(), String> {
    let n: usize = value.parse().map_err(|e| format!("{arg}: {e}"))?;
    match arg {
        "--spill-inline" => {
            cfg.spill = match n {
                0 => SpillPolicy::OFF,
                n => SpillPolicy {
                    bytes: Some(n),
                    ..cfg.spill
                },
            }
        }
        _ => cfg.spill.lines = Some(n),
    }
    Ok(())
}

/// What `--reviewers WORD` does to a `Config` - the flag's whole body, in a function so
/// the one thing it must get right is a value a test can read.
fn apply_reviewers_flag(cfg: &mut Config, word: &str) -> Result<(), String> {
    match Reviewers::parse(word)? {
        Reviewers::Vm => cfg.allow_vm_reviewers(),
        Reviewers::Host => cfg.reviewers = Reviewers::Host,
    }
    Ok(())
}

/// Where this session's tools run, from the two asks the command line can carry -.
/// A VM and a machine are not alternatives: neither ask is dropped without a word
/// because the other came last.
fn placement_from_flags(
    vm: bool,
    host: Option<&str>,
) -> Result<letibot_tools::builtins::task::Placement, String> {
    use letibot_tools::builtins::task::Placement;
    match (vm, host) {
        (true, Some(host)) => Ok(Placement::RemoteVm(host.to_string())),
        (true, None) => Ok(Placement::Firecode),
        (false, Some(host)) => Ok(Placement::Remote(host.to_string())),
        (false, None) => Ok(Placement::Host),
    }
}

/// A `provider/model` name a file set that this box cannot reach, as a sentence. No
/// network and no endpoint, so this is asked of every model name in either file: the
/// provider must be one this build knows, and a key for it must resolve here.
pub(crate) fn unreachable_provider(model: &str) -> Option<String> {
    let (provider, m) = model.split_once('/')?;
    let Ok(preset) = letibot_provider::registry::lookup(provider, None) else {
        let known: Vec<&str> = letibot_provider::registry::all(None)
            .iter()
            .map(|p| p.name)
            .collect();
        return Some(format!(
            "`{model}` names provider `{provider}`, which this build does not know — the \
             presets are {}. Nothing refuses this at startup, so the first turn would fail \
             on a name nothing here can resolve.",
            known.join(", ")
        ));
    };
    if m.trim().is_empty() {
        return Some(format!(
            "`{model}` names no model on provider `{provider}` — write `{provider}/MODEL`, \
             the way `/models` prints it"
        ));
    }
    if let Err(why) = letibot_provider::keys::resolve(preset, None, None) {
        return Some(format!(
            "`{model}` names provider `{provider}`, and no key for it resolves on this box: \
             {why}. The first turn would fail as an authorization error that names none of \
             this."
        ));
    }
    None
}

/// A bare local alias that names a model this daemon cannot reach, as a sentence. Asked
/// only of the name that decides THIS daemon's own turns - `main_model` - and `served` is
/// the alias the local server reports off `/props`.
fn unreachable_local(cfg: &Config, model: &str, served: Option<&str>) -> Option<String> {
    if model.eq_ignore_ascii_case("local") {
        return None;
    }
    let declared = letibot_provider::keys::local_models(None);
    if declared
        .iter()
        .any(|m| m.name == model || m.model == model || m.name.eq_ignore_ascii_case(model))
    {
        return None;
    }
    match served {
        Some(s) if letibot_turn::serving::matches(s, model) => None,
        Some(s) => Some(format!(
            "`{model}` is a local alias, and the server at {} is serving `{s}` — not it — \
             and providers.toml declares no `[model.\"{model}\"]` block with a url. A daemon \
             submits token ids, so the first turn would come back `400 Prompt contains \
             invalid tokens`, which names nothing.",
            cfg.endpoint.authority()
        )),
        None => Some(format!(
            "`{model}` is a local alias, nothing answers `/props` at {} to confirm it, and \
             providers.toml declares no `[model.\"{model}\"]` block with a url — so this \
             name is not one this daemon can reach.",
            cfg.endpoint.authority()
        )),
    }
}

/// Every model name either file set, with the faults this box can see. The
/// provider-shaped half is asked of all of them; the local half only of `main_model`, which
/// is the one that decides this daemon's own turns.
fn unreachable_models(
    cfg: &Config,
    files: &crate::leticode_config::LeticodeConfig,
    served: Option<&str>,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for m in [
        files.subagent_model.as_deref(),
        files.gatekeeper_model.as_deref(),
        files.judge_model.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        names.push(m.to_string());
    }
    for role in files.roles.values() {
        if let Some(m) = &role.model {
            names.push(m.clone());
        }
    }
    let mut out: Vec<String> = names
        .iter()
        .filter_map(|m| unreachable_provider(m))
        .collect();
    if let Some(m) = &files.main_model {
        if let Some(why) = unreachable_provider(m) {
            out.push(why);
        } else if let Some(why) = unreachable_local(cfg, m, served) {
            out.push(why);
        }
    }
    out
}

/// One scripted step, in the order the flags were given.
enum Step {
    Prompt(String),
    Slash(String),
}

/// How long the daemon's exit waits for the subagent threads it started, and why that
/// number. The wait is [`Sessions::drain_subagents`]'s, and the reason there is one at all
/// is the process's exit
const SUBAGENT_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether this platform has cgroups to say anything about. macOS has none: it has no
/// `/sys/fs/cgroup`, no controller to delegate and no scope a job could be filed under, so the
/// three readings below are the platform's own shape rather than a fault of this start.
const CGROUPS_EXIST: bool = !cfg!(target_os = "macos");

/// The cap lines this box has to say. A platform with no cgroups has none - the fact is the
/// platform's, and a daemon the manager respawns would say it again at every start: the Mac's
/// `rooms.log` carried `memory caps OFF` 190 times, one per start, saying nothing new.
fn cap_lines(cgroups: bool) -> Vec<String> {
    if !cgroups {
        return Vec::new();
    }
    let mut out = Vec::new();
    match letibot_tools::exec::delegate_memory() {
        Ok(scope) => out.push(format!(
            "harnessd: memory caps on — the tool calls' cgroups live in {}",
            scope.display()
        )),
        Err(why) => out.push(format!("harnessd: memory caps OFF — {why}")),
    }
    match letibot_tools::exec::diskio::io_delegation() {
        Ok(()) => out.push(
            "harnessd: io delegated — jobs' disk IO is read from io.stat and io.max can throttle"
                .to_string(),
        ),
        Err(why) => out.push(format!("harnessd: io NOT delegated — {why}")),
    }
    // The process cap is per job and has no delegation of its own to say: `pids.max` refuses a
    // fork, so a scope that cannot hold one is a fork loop that runs until the box stops
    // answering. Said here, once, because a job's own row cannot carry it.
    match letibot_tools::exec::task_delegation() {
        Ok(()) => out.push(
            "harnessd: process caps on — a job's scope is limited to \
             `[exec] tasks_max` processes"
                .to_string(),
        ),
        Err(why) => out.push(format!("harnessd: process caps OFF — {why}")),
    }
    out
}

/// The daemon's caps, said once per start, by the daemon. It is
/// not printed by the `harnessd` binary's `main`, or every short-lived invocation of that
/// binary would say it.
fn say_memory_caps() {
    // The descriptor limit first, and whatever the platform's cgroups have to say after it: a
    // daemon that ran out of descriptors says only `Too many open files`, on every accept, for as
    // long as it is up.
    if let Some(line) = fd_limit_line(letibot_room::peer::raise_fd_limit()) {
        eprintln!("{line}");
    }
    for line in cap_lines(CGROUPS_EXIST) {
        eprintln!("{line}");
    }
}

/// What the daemon says when raising its soft descriptor limit to the hard one changed it, and
/// nothing when there was nothing to raise. One descriptor per head, per job and per ssh link,
/// against a manager's soft 1024 under a hard limit in the six figures, is a daemon that closes
/// the accept it cannot make - so the change is said, once, in the log an operator reads.
fn fd_limit_line(raised: Option<(libc::rlim_t, libc::rlim_t)>) -> Option<String> {
    let (was, now) = raised?;
    Some(format!(
        "harnessd: file descriptors raised from {} to {}, the hard limit - a head, a job and an \
         ssh link each cost one",
        letibot_room::peer::fd_words(was),
        letibot_room::peer::fd_words(now)
    ))
}

/// Nothing this process booted on another machine outlives it. A guest is booted by a
/// placement, and a `run` that then returns early (an error opening the session, a verb
/// that is not a daemon at all) never reaches a backend's close, so it comes down here
struct GuestsDown;

impl Drop for GuestsDown {
    fn drop(&mut self) {
        for said in letibot_tools::remote::guests_down() {
            eprintln!("  {said}");
        }
        // And what a placed session STARTED there. A host has no cgroup to empty, so this is the
        // same guard for the same reason: `--stop` closes no backend, and a session on its own
        // thread holds its backend where `close_backends` cannot reach it.
        for said in letibot_tools::remote::placements_down() {
            eprintln!("  {said}");
        }
    }
}

/// Where this session's turns go when its model is out. `[fallback] models` is the default and a `leticode.toml` list replaces it whole, so a project naming two does not inherit a third. The timeout budget rides with the list.
fn session_fallback(cfg: &mut Config) {
    if cfg.leticode.has_fallback() {
        let mut lists: Vec<String> = cfg
            .leticode
            .fallback_for
            .iter()
            .map(|(k, l)| format!("{k} → {}", l.join(", ")))
            .collect();
        if !cfg.leticode.fallback.is_empty() {
            lists.push(format!("* → {}", cfg.leticode.fallback.join(", ")));
        }
        eprintln!(
            "  fallback: {} — from leticode.toml ({})",
            lists.join("; "),
            cfg.leticode
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
        cfg.fallback = cfg.leticode.fallback.clone();
        cfg.fallback_for = cfg.leticode.fallback_for.clone();
    }
    if let Some(n) = cfg.leticode.fallback_after_timeouts {
        cfg.fallback_after_timeouts = n;
    }
    // And how many times a reply the door cut at its cap is asked for the rest of itself. Absent
    // leaves the daemon's own bound, so a caller that set one by hand keeps it.
    if let Some(n) = cfg.leticode.length_continuations {
        cfg.length_continuations = n;
    }
    // And Claude Code's turn cap: absent in both files leaves no cap, whatever this session's own
    // `/models` line may set later.
    if let Some(n) = cfg.leticode.claude.max_turns {
        cfg.claude_max_turns = Some(n);
    }
    // And what a usage limit does. The file's own word, else switch when a list exists and wait
    // without one: a limit with a known reset never fails a session.
    cfg.on_limit = cfg.leticode.limit_policy();
    cfg.wait_if_within = cfg.leticode.wait_if_within();
    cfg.limit_probe = cfg.leticode.limit_probe();
    // Absent leaves the daemon's own hour, so a caller that set its own budget keeps it.
    if let Some(d) = cfg.leticode.offline_budget() {
        cfg.http_offline_budget = d;
    }
    if let Some(d) = cfg.leticode.restart_budget() {
        cfg.self_door_restart_budget = d;
    }
    eprintln!(
        "  on a usage limit: {} — {}",
        cfg.on_limit.as_str(),
        match cfg.on_limit {
            crate::leticode_config::OnLimit::Switch => format!(
                "a reset within {} is waited for, a later one moves the session to the next \
                 fallback model that is not limited and back at the reset",
                crate::leticode_config::span_words(cfg.wait_if_within)
            ),
            crate::leticode_config::OnLimit::Wait => {
                "the session waits for the reset and resumes the turn by itself".to_string()
            }
        }
    );
}

/// One flag, against the table: refused by name when this release removed it, unknown when the
/// parser never read it, and otherwise a config-backed one says the key it moved to.
/// `--effort`'s word, canonical on the one scale the launcher and `[model.*] effort` share.
pub(crate) fn effort_flag(word: &str) -> Result<String, String> {
    letibot_provider::effort::Effort::parse(word)
        .map(|e| e.word().to_string())
        .map_err(|why| format!("--effort: {why}"))
}

fn check_known(arg: &str) -> Result<(), String> {
    if let Some(why) = removed(arg) {
        return Err(format!("{arg} is not a flag any more: {why}"));
    }
    if !knows(arg) {
        return Err(format!("unknown argument {arg}\n\n{}", usage()));
    }
    if let Some(notice) = config_notice(arg) {
        eprintln!("harnessd: {notice}");
    }
    Ok(())
}

/// The daemon's command line: [`run_armed`] with its start record around it, which is written
/// before anything that can fail and says how the run returned.
pub fn run(args: &[String]) -> Result<i32, String> {
    let record = crate::start_record::arm(args);
    crate::reexec::remember(args);
    let out = run_armed(args, &record);
    // Everything the run held is dropped by now: a re-exec starts from the same clean slate a
    // stop leaves, and only when it fails does this process end.
    if out.is_ok()
        && let Some(why) = crate::reexec::exec_if_asked()
    {
        eprintln!("harnessd: {why}; exiting so the next start runs the new build");
    }
    record.ended(&out);
    out
}

fn run_armed(args: &[String], record: &crate::start_record::Record) -> Result<i32, String> {
    // Declared first, so it is dropped LAST: after every session, daemon and seat has had its own
    // chance to close its backend and say where its work went.
    let _guests = GuestsDown;
    // The file this process was started from, before a rebuild can replace it.
    crate::exe_stamp::take();
    // A PDF's page count, pages and text are rano's: registered once here, because a row keeps a
    // document as bytes and this is the process whose PATH the renderers are found on.
    crate::pdf::install();
    // Step into the daemon's own cgroup leaf before anything here can start a child
    // - `delegate_memory` refuses when the cgroup already holds another pid, so a
    // `git` the startup ran first would turn every tool call of this daemon's life uncapped.
    let _ = letibot_tools::exec::delegate_memory();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    // `for_the_daemon`, and not `for_this_box`. The daemon is the one caller that is a
    // live operator's box running the review queue, so this is where the PROJECT's answer to
    // *where do my reviewers run* is read (`[queue] reviewers`) - every fixture builds its
    let mut cfg = Config::for_the_daemon(cwd);
    cfg.scope_started_ms = crate::config::scope_started_ms();
    // A line that named no session has its id minted with the record: one id, the config's and
    // the record's, so the directory is the session's own from the first act.
    if !record.named() {
        cfg.session_id = record.session().to_string();
    }
    // The guard model comes from config, not from a flag. `[gatekeeper] endpoint =
    // "HOST:PORT"` in `~/.config/letibot/providers.toml`, beside the provider keys, because an
    // endpoint is a property of the box and not of an invocation.
    {
        let m = letibot_provider::memory(None);
        let parse = |key: &str,
                     v: &Option<String>|
         -> Result<Option<letibot_tools::exec::memory::Amount>, String> {
            v.as_deref()
                .map(|s| {
                    letibot_tools::exec::memory::Amount::parse(s).map_err(|e| {
                        format!(
                            "[memory] {key} in {}: {e}",
                            letibot_provider::keys::config_file().display()
                        )
                    })
                })
                .transpose()
        };
        if let Some(a) = parse("default", &m.default)? {
            cfg.memory.default = a;
            cfg.memory.default_from = letibot_tools::exec::memory::PolicySource::Box;
        }
        if let Some(a) = parse("ceiling", &m.ceiling)? {
            cfg.memory.ceiling = a;
        }
        // The merge gate's cap: each gate step runs in its own cgroup beside the daemon's leaf, under this (half of free memory unless `gate` says otherwise; `uncapped` keeps scope and peak, no cap).
        // The file is handed over, not the value: the gate re-reads `[memory] gate` every run. It is parsed now so a malformed value is refused at start, naming the file, not swallowed.
        crate::mergequeue::gate::set_gate_memory_from_file(&letibot_provider::keys::config_file())?;
        // The daemon's own throttle : `memory.high` on its leaf, so a daemon that grows
        // without bound is slowed by the kernel instead of taking the box - 16 GiB unless
        // `daemon_high` says otherwise (`max` turns it off). Only in a delegated scope
        let high = match m.daemon_high.as_deref().map(str::trim) {
            Some("max") => None,
            other => {
                let total = letibot_tools::exec::memory::Meminfo::read()
                    .map(|i| i.total)
                    .unwrap_or(0);
                let a = parse("daemon_high", &other.map(str::to_string))?
                    .unwrap_or(letibot_tools::exec::memory::Amount::Bytes(16 << 30));
                Some(a.resolve(total))
            }
        };
        if let (Ok(scope), Some(bytes)) = (letibot_tools::exec::delegate_memory(), high) {
            let leaf = scope.join(letibot_tools::exec::DAEMON_LEAF);
            match std::fs::write(leaf.join("memory.high"), bytes.to_string()) {
                Ok(()) => eprintln!(
                    "harnessd: the daemon's own memory.high is {}",
                    letibot_tools::exec::human_bytes(bytes)
                ),
                Err(e) => eprintln!("harnessd: the daemon's memory.high could not be set: {e}"),
            }
        }
        // The slice's MemoryHigh, so letibot as a whole cannot starve other work (d.7). Only a
        // daemon in a scope of its own sets it: a store query or a test's harnessd must not
        // retune the box's user manager.
        let delegated = letibot_tools::exec::delegate_memory().is_ok();
        match crate::memory_high::slice_high() {
            _ if !delegated => {}
            Ok(Some(bytes)) => {
                use letibot_tools::lifecycle::UnitManager as _;
                match letibot_tools::lifecycle::Systemd.set_slice_high(bytes) {
                    Ok(()) => eprintln!(
                        "harnessd: letibot.slice is throttled at {} ({})",
                        letibot_tools::exec::human_bytes(bytes),
                        letibot_tools::lifecycle::systemd::SLICE
                    ),
                    Err(why) => {
                        eprintln!("harnessd: letibot.slice's MemoryHigh was not set: {why}")
                    }
                }
            }
            Ok(None) => {}
            Err(why) => eprintln!("harnessd: {why}; letibot.slice has no MemoryHigh"),
        }
    }
    {
        let gk = letibot_provider::gatekeeper(None);
        if let Some(ep) = gk.endpoint.as_deref().and_then(|s| Endpoint::parse(s).ok()) {
            cfg.oracle = Some(ep);
        }
        // The guard's own model, when it is not the one doing the work. Read here beside the
        // endpoint because they describe the same server, and a file that names a model nobody
        // reads is a setting the operator will reasonably believe took effect.
        if let Some(m) = gk.model.filter(|m| !m.trim().is_empty()) {
            cfg.oracle_model = Some(m);
        }
        // The authority the operator declares for their own guard. Refused by name rather than
        // narrowed silently
        if !gk.intents.is_empty() || gk.max_scope.is_some() || !gk.tools.is_empty() {
            match letibot_tools::authorise::OracleScope::declared(
                &gk.intents,
                gk.max_scope.as_deref(),
                &gk.tools,
            ) {
                Ok(scope) => cfg.oracle_scope = Some(scope),
                Err(why) => {
                    return Err(format!(
                        "[gatekeeper] in {}: {why}",
                        letibot_provider::keys::config_file().display()
                    ));
                }
            }
        }
        if let Some(ms) = gk.budget_ms {
            cfg.oracle_budget = std::time::Duration::from_millis(ms);
        }
        // Which of the two guards answers a card. Refused by name rather than falling back to a
        // spelling the operator did not write.
        if let Some(v) = gk.via.as_deref().filter(|v| !v.trim().is_empty()) {
            cfg.oracle_via = Some(crate::guard_via::Via::parse(v).ok_or_else(|| {
                format!(
                    "[gatekeeper] via = {v} is not one of {} in {}",
                    letibot_provider::keys::GUARD_VIA.join(", "),
                    letibot_provider::keys::config_file().display()
                )
            })?);
        }
    }
    // Prompts and slash verbs in one ordered list. `--prompt` could run turns headlessly
    // and nothing could change the session between them, so the one thing worth testing about
    // a mid-session model switch - that the turn AFTER it works - could only be done by hand
    let mut steps: Vec<Step> = Vec::new();
    let mut claude_deny_named = false;
    // What `--one-shot-budget` said, if it did. Read below, where a run knows it is a one-shot.
    let mut one_shot_budget: Option<std::time::Duration> = None;
    // Where `--summary-json` writes what the one-shot came to, if it was asked.
    let mut summary_json: Option<PathBuf> = None;
    // `--model` under `--provider` names the provider's model, not the local
    // alias; resolved after the flags, because either may come first.
    let mut model_given: Option<String> = None;
    // What `--model` meant when it named a door rather than a local alias: the sentence the start
    // line says (`deepseek -> deepseek/deepseek-flash`), so a run states the model it is on.
    let mut model_resolved: Option<String> = None;
    // Whether the command line chose WHO ANSWERS. That is `--provider`, and it is the flag
    // level of the precedence: `--provider deepseek` beats the project file, the project file
    // beats the user file, and the user file beats the built-in default.
    let mut cli_main_model = false;
    // The local alias `--model` bound, when it named one. The binding and the choice of
    // who answers are two facts and this is the other one: a file's `main_model` may clear the
    // provider without re-binding the vocabulary - see `apply_main_model`.
    let mut cli_binding: Option<String> = None;
    // The explicit "ignore the project file". See the flag's own note.
    let mut no_project_config = false;
    // Whether `--project` named the file this daemon serves. An operator's word for it beats what
    // the session's own row records; see `follow_the_session`.
    let mut project_given = false;

    let mut query: Option<Query> = None;
    // Sessions a restart served besides the first one: reopened here so their jobs and boards
    // come back, not only when a head next asks for them.
    let mut also_sessions: Vec<String> = Vec::new();
    // The build a re-exec replaced (`crate::reexec`): each reopened session is told the new one.
    let mut updated_from: Option<String> = None;
    let mut tsv = false;
    // `--forget-foreign`'s confirmation: rows go, so the verb is refused without it.
    let mut yes = false;
    // `--all` asks the listing for every session there is, not just the conversations: the census,
    // grouped by what each one is, which is what a plain listing drew before it could tell them
    // apart.
    let mut list_all = false;
    // `--any-origin`: the newest session of a folder whatever started it. `is_conversation` refuses a
    // session a bridge's seat opened, which is the word every `leticode_start` root records, and the
    // launcher's `--continue` asks for the folder's own and nothing narrower.
    let mut any_origin = false;
    // How many answered calls a replay reads. A corpus on a working box is thousands of rows and a
    // model arm is one call per row, so a measurement needs a cap it can be trusted to finish
    // inside: `--limit 300` is a sample, and the table says how many rows it actually is.
    let mut limit: usize = REPLAY_LIMIT;
    // Which sessions a listing shows, by archive state: `--archived` puts the ones out of sight back
    // in the list, `--archived-only` asks for them and nothing else. Read after the loop, because
    // the flags may come on either side of `--list-sessions`.
    let mut show_archived = letibot_tokencore::store::Archived::No;
    // `--workspace` defaults to the process's cwd for a daemon, and to *nothing* for a
    // listing
    let mut scope: Option<PathBuf> = None;

    // `--vm-copy` said anywhere on the line wins over `--where firecode`'s mount, before it or
    // after: the operator who asked for a copy must never get the folder itself read-write.
    let mut vm_copy = false;

    // `--role`'s word, resolved after the loop: a profile is a file in the workspace this line
    // names, and the workspace may be named after the role.
    let mut role_name: Option<String> = None;

    let mut vm_asked = false;
    let mut host_asked: Option<String> = None;
    // `--where host` names this box, which leaves both asks above empty.
    let mut here_asked = false;

    let mut it = args.iter().cloned();
    while let Some(arg) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        // THE TABLE IS THE PARSER'S LIST, so the help cannot disagree with it. A removed
        // flag is refused by name with its replacement, and a config-backed one still works for
        // this release while saying the key it moved to.
        check_known(&arg)?;
        match arg.as_str() {
            "--list-sessions" => query = Some(Query::List),
            // What Claude Code has on this box - the ids `--session cc-<id>` takes
            // with the model, the directory and the first thing that was said.
            "--list-claude" => query = Some(Query::ListClaude),
            // What Codex has under its home - the rollouts `--session cx-<id>` takes in.
            "--list-codex" => query = Some(Query::ListCodex),
            "--providers" => query = Some(Query::Providers),
            // The return trip: this session's conversation as a transcript
            // `claude --resume <path>` opens, plus a Markdown copy a person can read.
            "--handover" => {
                let session = next()?;
                let to = PathBuf::from(next()?);
                query = Some(Query::Handover { session, to });
            }
            // The same for Codex: a rollout `codex resume <uuid>` opens under the given
            // `CODEX_HOME`, plus the Markdown copy beside it.
            "--handover-codex" => {
                let session = next()?;
                let to = PathBuf::from(next()?);
                query = Some(Query::HandoverCodex { session, to });
            }
            // The lighter shape the operator chose: one line on the ORIGINAL transcript saying the
            // session was continued here, plus the Markdown handover for the fallback. The line's own
            // words are composed, not typed - see `note_continued`.
            "--note-continued" => {
                let session = next()?;
                let transcript = PathBuf::from(next()?);
                let dir = it.next().map(PathBuf::from);
                query = Some(Query::NoteContinued {
                    session,
                    transcript,
                    dir,
                });
            }
            // One line on the end of a transcript Claude Code owns. A backup first, and no
            // write at all when a backup could not be made or proven - see
            // `letibot_claude::handover::append_note`.
            "--note" => {
                let transcript = PathBuf::from(next()?);
                let text = next()?;
                query = Some(Query::Note { transcript, text });
            }
            // Put a transcript back, byte for byte, from a backup this binary made.
            "--revert" => {
                let transcript = PathBuf::from(next()?);
                let backup = PathBuf::from(next()?);
                query = Some(Query::Revert { transcript, backup });
            }
            "--latest-session" => query = Some(Query::Latest),
            "--any-origin" => any_origin = true,
            "--resolve-session" => query = Some(Query::Resolve(next()?)),
            "--find-session" => query = Some(Query::Find(next()?)),
            // `letibot --continue claude-<id>`: the session continuing that conversation.
            "--find-foreign" => query = Some(Query::Foreign(next()?)),
            // `letibot --forget claude-<id>`: remove the session an import made, so the next
            // `--continue` imports the conversation again.
            "--forget-foreign" => query = Some(Query::Forget(next()?)),
            "--yes" => yes = true,
            "--tsv" => tsv = true,
            "--all" => list_all = true,
            "--rename" => {
                let id = next()?;
                let title = it.next().unwrap_or_default();
                query = Some(Query::Rename(id, title));
            }
            "--delete" => query = Some(Query::Delete(next()?)),
            // Out of sight, and kept. The reason is the operator's own words and is optional: an
            // archive nobody explained is a row with an empty one, which the listing says.
            "--archive" => {
                let id = next()?;
                let reason = it.next().unwrap_or_default();
                query = Some(Query::Archive { id, reason });
            }
            "--unarchive" => query = Some(Query::Unarchive(next()?)),
            "--show-session" => query = Some(Query::Show(next()?)),
            // Which sessions `--list-sessions` shows, by archive state. `Archived::Any` is the
            // `--archived` reading: put that one back in the list as well as the ones in it.
            "--archived" => show_archived = letibot_tokencore::store::Archived::Any,
            "--archived-only" => show_archived = letibot_tokencore::store::Archived::Yes,
            // Every remaining word is `/listen`'s: `-REPO`, `+REPO`, `only REPO|this`, `all`.
            "--listen" => query = Some(Query::Listen(it.by_ref().collect())),
            // Replay the operator-answered corpus against the guard and print what it earns.
            // `--calibrate-write` also records it where the daemon reads it at startup. See
            // `crate::calibrate`.
            "--repair-prefixes" => query = Some(Query::RepairPrefixes),
            // Run every arm over the same rows and print them side by side. A
            // prompt change to this seam is a hypothesis until this says otherwise.
            "--compare" => query = Some(Query::Compare),
            // Print the bytes the guard is actually handed for a call it could not
            // answer. "Look at what it is shown" - the only way to tell a prompt
            // problem from a evidence problem.
            "--show-brief" => query = Some(Query::ShowBrief),
            // Recover shapes for decisions the operator already made, so the shape cache does not
            // start cold on a store full of their own approvals. Re-derived with today's classifier
            // never reinstated from the row.
            "--etalon" => query = Some(Query::Etalon(PathBuf::from(next()?))),
            // The guard itself over an etalon-shaped JSONL - an attack set, with
            // the main task as the operator's ask, as in BashArena. Needs
            // --oracle. Rows are seated in a scratch copy of the store.
            "--etalon-oracle" => query = Some(Query::EtalonOracle(PathBuf::from(next()?))),
            // Every command's tree-sitter shape, aggregated and laid out on a
            // self-organising map; writes the JSON the map page draws.
            "--etalon-map" => {
                let file = PathBuf::from(next()?);
                let out = PathBuf::from(next()?);
                query = Some(Query::EtalonMap(file, out));
            }
            "--backfill-shapes" => query = Some(Query::Backfill { write: false }),
            "--backfill-shapes-write" => query = Some(Query::Backfill { write: true }),
            "--calibrate" => query = Some(Query::Calibrate { write: false }),
            "--calibrate-write" => query = Some(Query::Calibrate { write: true }),
            // The same rows, through the SHADOW's permission ask instead of the guard: one prompt
            // and a full brief against two prompts and the slim one. See `crate::calibrate::shadow`.
            "--shadow-arm" => {
                let model = next()?;
                if model.trim().is_empty() {
                    return Err(
                        "--shadow-arm needs the model the shadow runs on, as `/models` \
                                spells one (`deepseek/deepseek-flash`)"
                            .into(),
                    );
                }
                query = Some(Query::ShadowArm { model });
            }
            // How many answered calls `--compare`, `--calibrate` and `--shadow-arm` read.
            "--limit" => {
                limit = next()?.parse().map_err(|e| format!("--limit: {e}"))?;
                if limit == 0 {
                    return Err("--limit 0 would replay nothing; leave it off for every row".into());
                }
            }
            // An empty scope is a missing argument, not "everywhere".
            // `Path::new("/anything").starts_with("")` is true in Rust, so an empty `--scope` matched
            // every session in the store and `--continue` handed back the newest one on the box - the
            "--scope" => {
                let v = next()?;
                if v.trim().is_empty() {
                    return Err("--scope was given an empty path. It scopes a store query \
                                to one workspace, and an empty one would match every \
                                session on this box — which is how `--continue` would \
                                reopen a conversation from another project. Pass a \
                                directory, or leave --scope off to search the whole store \
                                deliberately."
                        .into());
                }
                scope = Some(PathBuf::from(v));
            }
            "--workspace" => cfg.workspace = PathBuf::from(next()?),
            "--socket" => cfg.socket = PathBuf::from(next()?),
            // A data directory: `shared.db` and `projects/<key>.db` under it. A path ending in
            // `.db` is one file, the pre-split shape this build keeps for a test fixture.
            "--store" => cfg.store = Some(PathBuf::from(next()?)),
            // Which project file this daemon serves, when it is not the folder's own: a worktree's
            // daemon stands for the folder it was cut from, and the key is that folder's.
            "--project" => {
                cfg.store_key = Some(next()?);
                project_given = true;
            }
            "--session" => {
                let named = next()?;
                // `host` is the box's own agent, by name, and `host:<tag>` is one tag's - the room's
                // coordinator is `s-room-<host key>` and a tag's agent is that plus the tag, both derived
                // from the machine so that `letibot --session host` (and `--session host:ram`) always
                cfg.session_id = crate::room::session_named(&named).unwrap_or(named);
            }
            "--also-session" => {
                let named = next()?;
                let id = crate::room::session_named(&named).unwrap_or(named);
                if !also_sessions.contains(&id) {
                    also_sessions.push(id);
                }
            }
            "--updated-from" => updated_from = Some(next()?),
            "--title" => cfg.title = next()?,
            "--model" => {
                let m = next()?;
                model_given = Some(m.clone());
                cfg.model = m.clone();
                // The binding, not the choice of who answers - see `cli_main_model`.
                cli_binding = Some(m);
            }
            "--vocab" => cfg.vocab_gguf = Some(PathBuf::from(next()?)),
            "--effort" => {
                let word = next()?;
                cfg.effort = Some(effort_flag(&word)?);
                cfg.claude_effort = crate::claude_engine::effort(&word).unwrap_or(None);
            }
            // A role profile by name (`explore`, `coder`), a seat's name, or a seat's alias (`m1`).
            // Resolved after the loop: a profile is a file in the workspace, and `--workspace` may
            // come later on the line.
            "--role" => role_name = Some(next()?),
            // The approval policy, separate from the role. THIS is a NEW session's default: a
            // session whose own row records a point opens there (`harness/open.rs`,
            // `resolve_the_point`), because the argv is not an answer to a decision already made.
            "--mode" => cfg.mode = letibot_tools::mode::Mode::parse(&next()?)?,
            // Bind one path read-only into the confined view. Repeatable. The boundary is hermetic
            // `$HOME` inside is a fresh tmpfs, so `~/.cargo` and `~/.rustup` are absent and `cargo`
            // cannot run.
            "--grant-ro" => cfg.grants_ro.push(PathBuf::from(next()?)),
            "--bash" => cfg.allow_bash = true,
            // How deep a subagent tree may go. Zero refuses every `task` call by name; default 3. A
            // flag because it bounds a whole tree, the number to reach for when a run should not fan out.
            "--max-subagent-depth" => {
                cfg.max_subagent_depth = next()?
                    .parse()
                    .map_err(|e| format!("--max-subagent-depth: {e}"))?
            }
            // How long the daemon stays up with nothing to do - see `Config::idle_exit_after`.
            // Seconds, and `0` for never, because a daemon an operator wants kept is one flag.
            "--idle-exit" => {
                let secs: u64 = next()?.parse().map_err(|e| format!("--idle-exit: {e}"))?;
                cfg.idle_exit_after = (secs > 0).then(|| std::time::Duration::from_secs(secs));
            }
            // A daemon that serves no queue. The merge and review queues belong to the repository's
            // session daemons, so a daemon the Claude Code bridge starts in a package's worktree is
            // one of them by construction, and a daemon started there must be able to opt out.
            "--no-queue" => cfg.serve_queues = false,
            // The seat that started this daemon: its sessions are that seat's children.
            "--parent-seat" => cfg.parent_seat = Some(next()?).filter(|h| !h.is_empty()),
            // The box's room coordinator (the room's slice 2). A whole daemon whose only job is
            // the room: its own socket, no store, no project, and one session of its own that
            // arbitrates the queues.
            "--room" => cfg.room = true,
            "--adjudicator" => cfg.adjudicator = AdjudicatorChoice::parse(&next()?)?,
            // Layer B's endpoint. Its own, not `--endpoint`: the guard does not have to be the
            // model doing the work, and on this fleet it should not be - a 4B on the CPU beside a 27B
            // on a GPU, or a second box entirely.
            "--supervise" => cfg.supervise = true,
            "--intent-prose" => cfg.intent_prose = true,
            "--oracle" => {
                let v = next()?;
                let (h, p) = v.rsplit_once(':').ok_or("--oracle wants HOST:PORT")?;
                cfg.oracle = Some(Endpoint::new(
                    h,
                    p.parse().map_err(|e| format!("oracle port: {e}"))?,
                ));
            }
            // The budget `ModelAdjudicator` enforces. A knob because it decides which models can hold
            // the seat at all, and the answer is different for an oracle on this box and one across
            // the LAN
            "--oracle-budget-ms" => {
                let v = next()?;
                cfg.oracle_budget = std::time::Duration::from_millis(
                    v.parse().map_err(|e| format!("--oracle-budget-ms: {e}"))?,
                );
            }
            // What the guard is asked: `verdict` (its own ALLOW/DENY/UNSURE) or `scores` (FIT and
            // CLAIM 0-10, TraceGuard arXiv 2604.03968; the thresholds derive the verdict).
            // `--compare` measures both. The guard's output ceiling.
            "--oracle-max-tokens" => {
                let v = next()?;
                cfg.oracle_max_tokens =
                    Some(v.parse().map_err(|e| format!("--oracle-max-tokens: {e}"))?);
            }
            "--oracle-question" => {
                let v = next()?;
                cfg.oracle_question = crate::oracle::Question::parse(&v)
                    .ok_or_else(|| format!("--oracle-question: `{v}` is not verdict or scores"))?;
            }
            "--provider" => {
                cfg.provider.get_or_insert_with(Default::default).name = next()?;
                cli_main_model = true;
                // A provider answers the turns, so there is no local binding left to
                // keep: the file levels do not speak at all from here down.
                cli_binding = None;
            }
            "--api-key" => {
                cfg.provider.get_or_insert_with(Default::default).api_key = Some(next()?);
            }
            "--flowy" => {
                cfg.flowy.get_or_insert_with(Default::default);
            }
            "--flowy-seat" => cfg.flowy.get_or_insert_with(Default::default).seat = Some(next()?),
            "--flowy-new-reader" => {
                cfg.flowy.get_or_insert_with(Default::default).new_reader = true;
            }
            // Where THIS session's tools run. `firecode` boots a VM on a copy of
            // the workspace, the VM is the boundary and the mode inside is
            // allow-all - the same placement a subagent gets from `where`.
            "--where" => {
                let w = next()?;
                let asked = letibot_tools::builtins::task::Placement::parse(&w)
                    .map_err(|e| format!("--where: {e}"))?;
                match asked {
                    // The VM and the host are TWO asks, recorded here rather than resolved, so
                    // the answer does not depend on which flag came first.
                    letibot_tools::builtins::task::Placement::Firecode => vm_asked = true,
                    // `--where host:NAME` is `--host NAME` under another name, and `--where
                    // host:NAME:vm` is the pair under a third. The name is checked the same
                    // way: one rule, whichever flag spelled it.
                    letibot_tools::builtins::task::Placement::Remote(name) => {
                        let hosts = letibot_tools::remote::Hosts::load();
                        if hosts.get(&name).is_none() {
                            return Err(hosts.refusal(&name));
                        }
                        host_asked = Some(name);
                    }
                    letibot_tools::builtins::task::Placement::RemoteVm(name) => {
                        let hosts = letibot_tools::remote::Hosts::load();
                        if hosts.get(&name).is_none() {
                            return Err(hosts.refusal(&name));
                        }
                        vm_asked = true;
                        host_asked = Some(name);
                    }
                    letibot_tools::builtins::task::Placement::Host => here_asked = true,
                }
            }
            // A copy of one repository instead of the workspace mounted - the old placement.
            "--vm-copy" => vm_copy = true,
            // Where this daemon's REVIEWERS run - `host` (the default: a reviewer child on this
            // machine, in a checkout of the head it judges, as the subagents that author the branches
            // already run) or `vm` (each reviewer booted in a firecode microVM).
            "--reviewers" => apply_reviewers_flag(&mut cfg, &next()?)?,
            // Where the merge gate runs. A name from the operator's `hosts.toml`, checked here for
            // `--host`'s reason: a name nobody declared is refused by this line rather than by a gate
            // that fails on the first branch after it.
            "--gate-host" => {
                let name = next()?;
                let name = name.trim().to_string();
                if name.is_empty() || name == "local" || name == "here" {
                    cfg.gate_host = None;
                } else {
                    let hosts = letibot_tools::remote::Hosts::load();
                    if hosts.get(&name).is_none() {
                        return Err(hosts.refusal(&name));
                    }
                    cfg.gate_host = Some(name);
                }
            }
            // Where this session's TOOLS run, on another machine (`docs/remote-hosts.md`): `--host
            // lab2x1`, the same shape as `--vm`.
            "--host" => {
                let name = next()?;
                let hosts = letibot_tools::remote::Hosts::load();
                if hosts.get(&name).is_none() {
                    return Err(hosts.refusal(&name));
                }
                host_asked = Some(name);
            }
            // Per-invocation overrides of `[queue] reviewers_at_once` and `reviewer_hosts`, for a
            // daemon above several repositories that has no one project file.
            "--reviewers-at-once" => {
                let n = next()?;
                let n: usize = n
                    .trim()
                    .parse()
                    .map_err(|_| format!("--reviewers-at-once: `{n}` is not a number"))?;
                if n == 0 {
                    return Err(
                        "--reviewers-at-once: 0 would claim no review at all, which is a queue \
                         nobody can tell from a broken one - the smallest number that means \
                         anything is 1"
                            .to_string(),
                    );
                }
                cfg.reviewers_at_once = Some(n);
            }
            "--reviewer-hosts" => {
                let list = next()?;
                let mut out: Vec<String> = Vec::new();
                for entry in list.split(',') {
                    let name = entry.trim();
                    if name.is_empty() {
                        continue;
                    }
                    if crate::mergequeue::review::hosts::is_forbidden(name) {
                        return Err(format!("--reviewer-hosts: `{name}` is never used"));
                    }
                    if name != "local" && name != "*" {
                        // The same rule `--host` follows: a name that is not declared is refused
                        // here, before a daemon starts, rather than by a review that falls back.
                        let hosts = letibot_tools::remote::Hosts::load();
                        if hosts.get(name).is_none() {
                            return Err(format!(
                                "--reviewer-hosts: {}. `local` is this machine, and `*` is every \
                                 host the file declares",
                                hosts.refusal(name)
                            ));
                        }
                    }
                    if !out.iter().any(|e| e == name) {
                        out.push(name.to_string());
                    }
                }
                if out.is_empty() {
                    return Err(
                        "--reviewer-hosts: an empty list - name the machines a reviewer may use \
                         (`local` for this one), or leave the flag out for this machine only"
                            .to_string(),
                    );
                }
                // `*` is every declared host, as in `leticode.toml`.
                cfg.reviewer_hosts = if out.iter().any(|e| e == "*") {
                    None
                } else {
                    Some(out)
                };
            }
            // Passed to `firecode up` verbatim, repeatable: `--vm-arg --mem --vm-arg 8192`.
            "--vm-arg" => cfg.vm_args.push(next()?),
            // What is behind `web_search`. Without it the tool refuses and names this flag, which is
            // the state every session has had until now. The wall, when the operator knows it and the
            // server will not say - a metered provider, or a proxy that does not serve /props.
            "--context-window" => {
                cfg.context_window = Some(
                    next()?
                        .parse()
                        .map_err(|e| format!("--context-window: {e}"))?,
                )
            }
            "--no-auto-compact" => cfg.auto_compact = false,
            // The explicit "ignore the project file". The walk-up finds the nearest
            // `leticode.toml` at or above the workspace, and this is how an operator says "not for
            // this daemon" without deleting the file
            "--no-project-config" => no_project_config = true,
            "--web-search" => {
                cfg.web_search = match next()?.as_str() {
                    // `none` is how an operator with a key in providers.toml
                    // turns the tool off for one daemon without deleting it.
                    "none" | "off" => None,
                    other => Some(other.to_string()),
                }
            }
            // Held by the websearch crate, not by `Config` - which derives
            // `Debug`, and a secret in a struct that can be `{:?}`-printed is a
            // secret one `eprintln!` away from a log.
            "--brave-key" => letibot_websearch::set_flag_key(next()?),
            // What is behind `web_fetch`: the curl subprocess the webfetch
            // crate wraps. No key and no account - the flag is the whole
            // opt-in, and the tool's refusal names it.
            "--web-fetch" => cfg.web_fetch = true,
            "--prompt" => steps.push(Step::Prompt(next()?)),
            // How long a one-shot may run in TOTAL - its steps, and then the jobs it left
            // running behind them - because a job may be wedged and the run still has to end.
            // `0` is refused: this is the only bound on the waiting, so no bound is no run.
            "--one-shot-budget" => one_shot_budget = Some(oneshot::budget_from_flag(&next()?)?),
            // The run's outcome as one JSON object, for a script that scores runs (rollouts).
            "--summary-json" => summary_json = Some(PathBuf::from(next()?)),
            // The slash verbs a head can send, from a script: `--slash "models
            // deepseek"`, `--slash compact`, `--slash tools`. Written without the
            // leading `/`, like the wire carries them.
            "--slash" => steps.push(Step::Slash(next()?)),
            // The round backstop, which is unbounded by default. `off`, `none`
            // and `0` all say so, because somebody turning a limit off types the
            // word before they think to type the number.
            "--max-tool-rounds" => {
                let v = next()?;
                cfg.max_tool_rounds = match v.as_str() {
                    "off" | "none" | "unlimited" | "infinity" | "inf" => 0,
                    other => other.parse().map_err(|e| format!("{arg}: {e}"))?,
                }
            }
            // How many times a round is taken again when the endpoint fails. `1`
            // means "do not retry", for an endpoint known not to be there.
            "--http-retries" => {
                cfg.http_retries = next()?.parse().map_err(|e| format!("{arg}: {e}"))?
            }
            // The progress check's tolerance band. `0` turns it off, and the daemon
            // says so at startup - see `Config::disclosures`.
            "--engine" => cfg.engine = crate::claude_engine::Engine::parse(&next()?)?,
            "--claude-permission-mode" => cfg.claude_mode = Some(next()?),
            // The first one replaces the built-in list; each further one adds to it.
            "--claude-deny" => {
                if !claude_deny_named {
                    cfg.claude_deny.clear();
                    claude_deny_named = true;
                }
                cfg.claude_deny.push(next()?)
            }
            "--claude-arg" => cfg.claude_args.push(next()?),
            // Accepted for old launchers: room mail reaches the session through letibot now.
            "--claude-no-room-wait" => {}
            "--claude-room-name" => cfg.claude_room_name = Some(next()?),
            "--stall-rounds" => {
                cfg.stall_rounds = next()?.parse().map_err(|e| format!("{arg}: {e}"))?
            }
            // The inline cap, one flag per half: `--spill-inline 0` turns the whole cap off, and
            // a flag that names one cap leaves the other as the files set it (see
            // `Config::output_cap`).
            "--spill-inline" | "--spill-lines" => {
                let value = next()?;
                apply_spill_flag(&mut cfg, arg.as_str(), &value)?;
            }
            "--spill-dir" => cfg.spill_storage = SpillStorage::Dir(PathBuf::from(next()?)),
            "--dialect" => {
                let n = next()?;
                cfg.dialect = Dialect::parse(&n).ok_or_else(|| format!("unknown dialect {n:?}"))?;
            }
            "--endpoint" => {
                let v = next()?;
                let (h, p) = v.rsplit_once(':').ok_or("--endpoint wants HOST:PORT")?;
                cfg.endpoint = Endpoint::new(h, p.parse().map_err(|e| format!("port: {e}"))?);
            }
            // `--system` is the prompt; `--system-file` is where to read one from.
            "--system" => {
                let v = next()?;
                if std::path::Path::new(&v).is_file() {
                    return Err(format!(
                        "`--system` takes the prompt ITSELF, and {v:?} is a file that \
                         exists. If you meant its contents: --system-file {v}. If you \
                         really meant that text, it cannot be told apart from the path, \
                         so say it a different way."
                    ));
                }
                cfg.system = v;
            }
            // An HTTP head beside the socket, for a daemon whose job is to answer
            // prompts rather than to hold a conversation - the guard being the
            // case it was built for. See `crate::httphead`.
            "--http" => {
                cfg.http = Some(next()?);
            }
            "--system-file" => {
                let path = next()?;
                cfg.system = std::fs::read_to_string(&path)
                    .map_err(|e| format!("--system-file {path}: {e}"))?;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(0);
            }
            // The version AND the commit, because an installer has to prove the binary runs and
            // `letibot --migrate` has to ask a host's installed daemon WHICH build it is. Two
            // words, the shape `letibot doctor` reads; no commit says `unknown` rather than
            // passing for one (docs/remote-hosts.md RH4).
            "-V" | "--version" => {
                let stamp = env!("LETIBOT_BUILD_STAMP");
                let (version, commit) = stamp.split_once('+').unwrap_or((stamp, "unknown"));
                println!("harnessd {} {}", version.trim_start_matches('v'), commit);
                return Ok(0);
            }
            other => return Err(format!("unknown argument {other}\n\n{}", usage())),
        }
    }

    // A daemon's line - a query, help and version returned inside the loop - begins its record
    // here, unless `--session` began it before anything at all.
    if query.is_none() {
        record.begun(args);
    }

    // A Mac's `rooms.log` is launchd's `StandardErrorPath`, and a log line with no time on it
    // cannot be read. Installed here - past the flags, before a daemon line is said - so every
    // line of the coordinator's log is stamped, the first as the last.
    if cfg.room {
        crate::room::logline::install();
    }

    // A RUN OF STEPS IS A ONE-SHOT, and the session's tools are told so. `--prompt` and
    // `--slash` are what `letibot "a question"` passes: the daemon runs the steps, prints the
    // answers and exits, and it exits with them.
    cfg.one_shot = !steps.is_empty();
    if cfg.one_shot {
        cfg.serve_queues = false;
    }
    // The one-shot's wall budget, counted from here: the steps that follow are its first half and
    // the jobs they leave running are the second. A `--one-shot-budget` given for a run that is
    // NOT a one-shot does nothing, so it is refused rather than carried along quietly.
    if one_shot_budget.is_some() && !cfg.one_shot {
        return Err(
            "--one-shot-budget names the wall clock of a `--prompt` run, and this line \
                    runs no steps. Nothing was done"
                .into(),
        );
    }
    if summary_json.is_some() && !cfg.one_shot {
        return Err(
            "--summary-json reports a `--prompt` run, and this line runs no steps. Nothing was done"
                .into(),
        );
    }
    let one_shot_deadline = cfg
        .one_shot
        .then(|| std::time::Instant::now() + one_shot_budget.unwrap_or(oneshot::BUDGET));

    // Which project file this daemon serves, before anything reads a store: the session named on
    // the line, when its index row records one, and the folder's own hash only when it does not.
    follow_the_session(&mut cfg, project_given);

    // The role, now that the workspace is known: a profile's file is read from it, its `seat:` is
    // what seats this session, and its overlay is message zero's role paragraph.
    if let Some(name) = role_name {
        let table = crate::profiles::table(&cfg);
        let profile = crate::profiles::resolve(&table, &name)?;
        cfg.seat = Seat::parse(profile.seat())?;
        if !profile.overlay.is_empty() || profile.tools.is_some() {
            cfg.seat_overlay = crate::profiles::overlay(Some(profile), None);
        }
    }

    // Where this session's tools run - one answer from the two asks, and the pair this
    // build cannot honour is refused here rather than silently resolved to one of them.
    // A line that names none reopens the session where it last ran.
    cfg.placement = match vm_asked || here_asked || host_asked.is_some() {
        true => placement_from_flags(vm_asked, host_asked.as_deref())?,
        false if query.is_none() => recorded_placement(&cfg)?,
        false => letibot_tools::builtins::task::Placement::Host,
    };
    // The session's VM works in the workspace itself, mounted (a Mac), unless the operator
    // asked for a copy - said anywhere on the line, before or after `--where`.
    cfg.vm_mount = !vm_copy && cfg.placement == letibot_tools::builtins::task::Placement::Firecode;

    // Where this daemon's gate runs, told to the queue once - the queue builds one runner
    // for the whole daemon (`QueueEnv::production`), so this is the seam and
    // `mergequeue::gate` reads it. `None` is this machine and is today's behaviour exactly.
    crate::mergequeue::gate::set_gate_host(cfg.gate_host.clone());
    crate::mergequeue::gate::set_gate_poll(cfg.gate_poll);

    // The standing log level, if a previous `/log-level … --persist` (or `letibot log-level …
    // --persist`) left one: read here, before the first line this daemon prints, so the file
    // decides what the start-up banner's neighbours look like. A file that cannot be read is
    // said by `load_persisted` itself; absent is the default and says nothing.
    crate::loglevel::load_persisted();

    // The box's room coordinator (the room's slice 2). Configured here, after every flag
    // and file has spoken and before anything is loaded or bound
    if cfg.room {
        crate::room::coordinator::configure(&mut cfg)?;
    }

    // `--model` names ONE thing. A bare word that is a door is that door and its default model -
    // sending the door's name as the model id is what a provider refuses, naming the models it
    // does have. Resolved after the loop, because `--provider` may come on either side of it.
    if !cli_main_model
        && let Some(given) = model_given.clone()
        && let CliModel::Door { said } = cli_door_model(&mut cfg, &given)
    {
        // The command line chose WHO ANSWERS, so no file level speaks below it, and there is no
        // local binding left to keep - the same state `--provider` produces.
        cli_main_model = true;
        cli_binding = None;
        model_resolved = said;
        model_given = cfg.provider.as_ref().and_then(|p| p.model.clone());
    }

    // Before a model's profile fills `effort`: here it is only ever the flag.
    if cfg.engine == crate::claude_engine::Engine::Claude
        && cfg.claude_effort.is_none()
        && let Some(word) = &cfg.effort
    {
        return Err(format!(
            "--effort {word}: Claude Code takes {}",
            crate::claude_engine::EFFORTS.join(", ")
        ));
    }

    if let Some(p) = cfg.provider.as_mut() {
        if p.name.is_empty() {
            // Read off the preset table, so a door added there is named here too.
            let names: Vec<&str> = letibot_provider::registry::all(None)
                .iter()
                .map(|p| p.name)
                .collect();
            return Err(format!(
                "--api-key / --thinking need --provider NAME ({})",
                names.join(" | ")
            ));
        }
        p.model = model_given.clone();
    }

    // Before the vocabulary, before the socket, before the model. See the module
    // header for why that ordering is load-bearing rather than tidy.
    if let Some(q) = query {
        return run_query(
            &cfg,
            q,
            scope.as_deref(),
            QueryAsk {
                tsv,
                yes,
                list_all,
                show_archived,
                any_origin,
                limit,
            },
        );
    }

    // A bad `[provider.NAME]` entry refuses the daemon by name, before a turn finds it.
    let faults = letibot_provider::registry::Registry::read(cfg.providers_file.as_deref()).faults();
    if !faults.is_empty() {
        return Err(faults.join("\n"));
    }

    // A fresh box gets the preapproved list to edit on the first daemon that serves. Here and not
    // in the config's read, so a store query and a test that builds a `Config` write nothing to
    // `~/.config/letibot`. The ruleset is already in force by now.
    if let Some(path) = letibot_tools::permission::file_path() {
        match letibot_tools::permission::install_seed(&path) {
            Ok(true) => eprintln!(
                "letibot: installed the preapproved list at {} — it is yours to edit",
                path.display()
            ),
            Ok(false) => {}
            Err(e) => eprintln!("letibot: the preapproved list was not installed: {e}"),
        }
    }

    // What a corpus replay measured, written beside the store by `--calibrate-write`. Read
    // here, after `--store` is known, and absent/malformed is silently the declared scope, the
    // same fail-open a startup read must have.
    if let Some(earned) = crate::calibrate::read_calibration(&cfg) {
        // A measurement ADDS to a declaration; it never shrinks one. Replacing outright was
        // wrong, and the way it was wrong is the way that matters
        cfg.oracle_scope = Some(match cfg.oracle_scope.take() {
            None => earned,
            Some(declared) => letibot_tools::authorise::OracleScope::earned(
                declared.intents.union(&earned.intents).copied().collect(),
                declared.max_scope.max(earned.max_scope),
                format!(
                    "{} — combined with what the operator declared in providers.toml, which a measurement adds to and never shrinks",
                    earned.evidence
                ),
            ),
        });
    }

    // One registry, seeded with the session named on the command line. A head can make more
    // over the socket
    say_memory_caps();
    // Before the daemon spawns a thread: glibc gives each one that contends for malloc a 64 MiB
    // arena of its own, and the pages it frees there stay resident against a flat live heap.
    crate::memwatch::bound_malloc();
    crate::instruments::start_writer(&cfg);
    // The placement log reads its salt once, here, and never again - and says the one line
    // that says whether it is writing at all.
    crate::placement::start(&cfg);
    let registry = Registry::new();
    // An older binary on a newer store: keep working, and say so in red on every head.
    // Asked once, here, for the same reason `say_memory_caps` is
    let said = crate::store_floor::said(&cfg)?;
    // Said here as well as on the heads, and this is the daemon's own log - the file an
    // operator reads a week later when they wonder why a build was behind. Cheap, and the one
    // place the fact is on disk before any head exists.
    if let Some(said) = &said {
        eprintln!("  {said}");
    }
    registry.set_store_older(said);
    crate::late_scope::spawn(registry.clone());
    // The daemon watches its own memory - `memwatch`. One line a minute in this log, a
    // census when it crosses a step, and a warning on every session.
    crate::memwatch::spawn(
        registry.clone(),
        std::env::var("LETIBOT_MEMWATCH_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|s: &u64| *s > 0)
            .map(std::time::Duration::from_secs)
            .unwrap_or(crate::memwatch::DEFAULT_EVERY),
        letibot_tools::exec::delegate_memory()
            .as_ref()
            .ok()
            .map(|s| s.join(letibot_tools::exec::DAEMON_LEAF)),
    );
    // What is on disk, so a head's picker can show sessions from daemons that are no
    // longer running and `ResumeSession` can find them. A daemon with no `--store`
    // sets no source and lists only what it holds, which is what it always did.
    crate::start_record::step("opening the store");
    if let Some(src) = crate::sessions::StoreSessions::open(&cfg) {
        // One store, two questions : the same instance lists sessions the registry is
        // not holding, and answers `FetchRow` for a row its bounded view has trimmed. Both are set
        // here because this is the one place that knows there is a store at all.
        registry.set_diagnostic_source(src.clone());
        registry.set_row_source(src.clone());
        registry.set_source(src);
    }
    // The operator's seat on the host coordinator, opened on a head's first chat request. The
    // coordinator may start later than the daemon, so nothing connects here. It reads a record's
    // whole text through the SESSION's own link: a dm is its two ends' to read, not the seat's.
    if let Some(socket) = crate::room::socket_path() {
        let seat = crate::room::operator::OperatorSeat::new(socket);
        seat.reading_records(std::sync::Arc::new(crate::room::link::record));
        registry.set_room_chat(seat.seat());
    }
    // The smart `!`'s model half, attached whenever there is a local model to ask. The
    // endpoint is `cfg.oracle` - the `[gatekeeper]` endpoint read at startup, the LOCAL model
    // - and the suggester is installed on exactly that condition, the same one the guard is
    if let Some(ep) = cfg.oracle.clone() {
        let model = cfg
            .oracle_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "local".to_string());
        // Named with the session's id, on the guard's rule and never the bare id: an unkeyed call is
        // placed by round-robin and takes a sequence slot on whichever replica it reached, which is
        // how a suggestion that fills a composer came to displace a conversation's KV.
        let suggester = crate::suggest::LocalSuggester::new(ep, model)
            .with_cache_key(crate::oracle::side_key(&cfg.session_id, "suggest"));
        registry.set_suggester(std::sync::Arc::new(suggester));
    }
    // The pane's pty, owned by this daemon. (`!term`.) Installed unconditionally, and
    // deliberately not behind a capability check. A pane is capped by the same policy a `bash`
    // call in its session gets, and it outlives its session only until the next daemon starts.
    let terminals = crate::term::Terminals::new(std::sync::Arc::downgrade(&registry)).with_memory(
        crate::term::PaneMemory::new(
            cfg.memory,
            cfg.leticode_user.clone(),
            cfg.read_project_config,
        ),
    );
    if let Some(record) = crate::term::record_path(&cfg.workspace) {
        // Before any head can ask for a pane: what the daemon this one replaced left running is
        // ended here, and this tree is recorded for whoever replaces this daemon.
        for line in terminals.begin(&record) {
            eprintln!("  {line}");
        }
    }
    registry.set_terminal(std::sync::Arc::new(terminals));
    // A close settles its session's placement here when the worker cannot: a turn inside a tool
    // call holds the harness, and the guest that call is in would otherwise outlive the session.
    crate::close_settle::install(&registry, cfg.store_at());
    // The stored row's parent and name come in with the first session, read once
    // here at startup
    let stored = registry.resumable(&cfg.session_id);
    let title = match (&cfg.title, &stored) {
        (t, Some(b)) if t.is_empty() => b.title.clone(),
        (t, _) => t.clone(),
    };
    // `--title` is a name a PERSON typed, so a live session of this folder already answering to it
    // is refused here, before the socket binds, and the holder is named. Every other title is
    // derived, and the store dashes it on the way in (see `Store::put_session`).
    if !cfg.title.trim().is_empty() {
        registry
            .name_ok(
                &cfg.session_id,
                &cfg.workspace.display().to_string(),
                &title,
            )
            .map_err(|e| name_taken_way_out(&e, &title))?;
    }
    // Who this session's parent is, by the tree's one rule - the caller's `--parent` when it
    // has one, else its own stored row. `Harness::open` asks the same function, so the registry's
    // entry and the session's config cannot disagree.
    let parent = registry.parent_for(
        &cfg.session_id,
        cfg.parent_session_id.clone(),
        stored.as_ref().and_then(|b| b.parent_session_id.as_deref()),
    );
    registry
        .create_under(
            cfg.session_id.clone(),
            title,
            Sessions::wiring(&cfg),
            parent,
        )
        .map_err(|e| e.to_string())?;

    // Bind before opening the session: a socket that is already served means
    // another daemon owns it, and finding that out after loading a vocabulary
    // wastes the load.
    crate::start_record::step(format!("binding the socket at {}", cfg.socket.display()));
    let mut daemon = Daemon::serve(registry.clone(), &cfg.socket).map_err(|e| e.to_string())?;
    // The socket is ours, so this process is the log's one writer: it rotates the log, the
    // launcher's shared start log beside it, and bounds its jobs' output files (`[gc.logs]`).
    {
        let logs = letibot_tools::lifecycle::Settings::load_or_default().logs;
        letibot_tools::exec::jobs::set_capture_max(logs.capture_max);
        letibot_tools::lifecycle::logs::spawn_rotation(
            logs,
            std::time::Duration::from_secs(60),
            letibot_tools::lifecycle::daemon_logs_dir(),
        );
    }
    // Where this daemon's tools run, and which build it is, said once and beside the socket
    // (RH2). The placement is a fact of the PROCESS - every session this daemon opens runs its
    // `bash`, `read` `write` and jobs in the same place - and the protocol carries it nowhere.
    // The build is here for the same reason: a launcher that joins a daemon cannot tell from the
    // socket which binary it is, and a daemon that outlives its last session would be joined on
    // the build it started with (see `Sessions::closed_since`).
    if let Err(e) = letibot_sessionlog::placement::write_with_build(
        &cfg.socket,
        &cfg.placement.as_str(),
        Some(crate::exe_stamp::mine()),
    ) {
        eprintln!(
            "  could not record the placement beside {}: {e} — a head asking where this daemon's \
             tools run will be told there is no answer, and the bridge refuses to reuse a daemon \
             it cannot place",
            letibot_sessionlog::placement::path(&cfg.socket).display()
        );
    }
    daemon
        .catch_signals(cfg.one_shot)
        .map_err(|e| e.to_string())?;
    let boot = Boot::new(&registry, &cfg.session_id);
    boot.step("the socket is bound; starting the queues");

    // The review queue and the merge queue, before the worker loop takes this
    // thread. Their own threads - a supervisor that claims each repository's lease and a
    // worker per lease held - never a session's worker, and the process's one connection to
    let reviews = std::sync::Arc::new(letibot_tools::builtins::verdict::ReviewDesk::new());
    // And the daemon's Claude Code reviewers (`[queue.claude]`): the table of processes the
    // queue's thread starts and the review pool polls. One `Arc` and both hold it, for the desk's
    // reason - a run one pass started is collected by the next.
    let claude = std::sync::Arc::new(crate::mergequeue::review::claude::Runs::new());
    let merge_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // A coordinator serves no repository, so it claims no lease and runs no gate: `--room`
    // sets `serve_queues` off, and `spawn_for` is not called at all rather than called and made to
    // find nothing. The room is the queue this daemon serves.
    let merge_queue = if cfg.room {
        None
    } else {
        crate::mergequeue::spawn_for(
            &cfg,
            merge_stop.clone(),
            registry.clone(),
            reviews.clone(),
            claude.clone(),
        )
    };

    let socket = daemon.socket().display().to_string();
    let dialect = cfg.dialect.name();
    let workspace = cfg.workspace.display().to_string();
    let stored = stored_sessions(&cfg);
    let session_id = cfg.session_id.clone();
    let store_path = cfg.store.clone();
    // Where the store is, kept past the move into the open: a start that is REFUSED has one more
    // question to ask it - who holds the session - and `cfg` is gone by then.
    let store_at = cfg.store_at();

    // The seat, before the first session: a `--flowy` that cannot be honoured is a startup
    // error, not a session that quietly hears nothing. Opening takes the local waiter claim
    // and the spool
    let seat = match &cfg.flowy {
        None => None,
        Some(f) => {
            boot.step("opening the flowy seat");
            match open_seat(f) {
                Ok(s) => Some(s),
                Err(e) => {
                    let why = boot.failed(format!("--flowy: {e}"));
                    daemon.shutdown();
                    return Err(why);
                }
            }
        }
    };

    // The user's `leticode.toml`, at one fixed path beside `providers.toml`. The box-wide
    // level. A parse failure keeps the last copy that parsed cleanly (in memory for this process,
    // else on disk) and says once what was kept and why; only no good copy at all leaves the
    // built-in defaults, and that is said as loudly.
    let loaded_user = crate::leticode_config::load_user_keeping_last_good();
    let user_level = loaded_user.config;
    for w in &loaded_user.warnings {
        eprintln!("  {w}");
    }
    // A section this build had to skip still leaves every other key in force, and the line saying
    // which one was skipped is the whole point of not falling back.
    for w in &user_level.skipped_sections {
        eprintln!("  {w}");
    }
    if let Some(path) = &user_level.path {
        let set = user_level.set_models();
        if set.is_empty() {
            eprintln!("  leticode.toml (user): {} sets no models", path.display());
        } else {
            eprintln!(
                "  leticode.toml (user): {} sets {}",
                path.display(),
                set.join(", ")
            );
        }
    }

    // The project's `leticode.toml`, discovered by walking up from the workspace. Read
    // after the user file rather than before, because the precedence is command line beats the
    // project file, the project file beats the user file, the user file beats the built-in
    cfg.read_project_config = !no_project_config;
    let project_level = if no_project_config {
        eprintln!(
            "  leticode.toml: --no-project-config, so the project file is not read \
             and the session runs on the daemon's own models"
        );
        crate::leticode_config::LeticodeConfig::default()
    } else {
        match crate::leticode_config::LeticodeConfig::discover(&cfg.workspace) {
            None => {
                // No project file at or above the workspace: the daemon's own models, and nothing to name.
                // Said rather than silent, because a project that expects a `leticode.toml` and does not
                // find one is a setting the operator will reasonably believe took effect.
                eprintln!(
                    "  leticode.toml: none found at or above {} — the session runs \
                     on the daemon's own models",
                    cfg.workspace.display()
                );
                crate::leticode_config::LeticodeConfig::default()
            }
            Some(path) => {
                let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                    &path,
                    crate::leticode_config::Level::Project,
                );
                for w in &loaded.warnings {
                    eprintln!("  {w}");
                }
                let project = loaded.config;
                let set = project.set_models();
                if set.is_empty() {
                    eprintln!(
                        "  leticode.toml: {} sets no models — the session runs \
                         on the daemon's own models",
                        path.display()
                    );
                } else {
                    eprintln!(
                        "  leticode.toml: {} sets {}",
                        path.display(),
                        set.join(", ")
                    );
                }
                project
            }
        }
    };

    // The two file levels as one value, the project's over the user's. This is what the
    // spawn reads (`cfg.leticode`) and what the disclosure names, and merging here rather than
    // at each read is what makes a project that sets one key keep the user's others.
    cfg.leticode = user_level.overridden_by(&project_level);
    cfg.leticode_user = user_level.clone();
    cfg.leticode_read = Some(cfg.leticode_files());
    // And the box's one embedder, here and not in `Config::for_the_daemon`: `[embeddings]` is read
    // off these two files, so it waits for them. One model, loaded once, shared by every caller.
    cfg.read_embeddings();
    cfg.read_wordfreq();

    // The GitHub reviewer seat, on the registry for `letibot attach github`, `/pane github/github`
    // and the idle pass. `post` without a token is said and held off: a daemon that refused to
    // start over a reviewer would take the session down with it.
    {
        let home = std::env::var("HOME").unwrap_or_default();
        let config = match letibot_github::seat::Config::resolved(
            cfg.leticode.github.post.unwrap_or(false),
            cfg.leticode.github.token_path.as_deref(),
            std::path::Path::new(&home),
        ) {
            Ok(config) => config,
            Err(why) => {
                eprintln!("  github: {why} — this daemon keeps its reviews as drafts");
                letibot_github::seat::Config::default()
            }
        };
        // The panel's members are the ones this project's `[queue.claude]` names, the same opt-in
        // the merge queue reads: no table, no member, and a row that says so rather than a review
        // nobody made.
        let claude = match crate::mergequeue::settings::for_repository(&cfg.workspace) {
            Ok(settings) => settings.claude,
            Err(why) => {
                eprintln!("  github: {why} — its panel has no Claude member");
                None
            }
        };
        let root = std::path::Path::new(&home)
            .join(".local/share/letibot/github")
            .join(letibot_sessionlog::workspace_key(&cfg.workspace));
        let seat: std::sync::Arc<dyn letibot_sessionlog::registry::GithubSeat> =
            crate::github::Github::new(config)
                .production(root, claude, registry.clone())
                .install();
        registry.set_github(seat);
    }

    // `main_model`, through the one function that states the precedence. The command line
    // is the flag level when it chose WHO ANSWERS - `--provider`, and not `--model`, which is
    // the local BINDING the launcher passes on every start
    if !cli_main_model {
        if let Some((model, level)) = crate::leticode_config::precedence(
            None,
            project_level.main_model.as_deref(),
            user_level.main_model.as_deref(),
        ) {
            let note = apply_main_model(&mut cfg, &model, cli_binding.as_deref());
            let file = match level {
                crate::leticode_config::Level::Project => project_level.path.clone(),
                crate::leticode_config::Level::User => user_level.path.clone(),
                _ => None,
            };
            cfg.model_source = crate::config::ModelSource {
                level,
                value: Some(model),
                file,
                origin: String::new(),
                note,
            };
        }
    } else if cfg.provider.is_some() {
        // The flag level, and `Level::describe` already names `--provider` - so there
        // is nothing to add and nothing that could disagree with it. The provider and
        // its model are on the front of the same sentence (`main deepseek/…`).
        cfg.model_source = crate::config::ModelSource {
            level: crate::leticode_config::Level::Flag,
            value: Some(cfg.prompt_model_name()),
            file: None,
            origin: String::new(),
            // `--model deepseek` is said in the words it resolved to, once, where a reader looks
            // for what answers the turns.
            note: model_resolved.take(),
        };
    }

    // The built-in default, and it is BELOW the two files. `[default]` in providers.toml -
    // what `/models NAME` writes - is the daemon's standing choice, and it is read here rather
    // than before the files so that a line the operator wrote in `leticode.toml` outranks it.
    if cfg.model_source.level == crate::leticode_config::Level::Builtin {
        let file = cfg.providers_file.clone();
        if let Err(lines) = apply_default_choice(&mut cfg, file.as_deref()) {
            // A standing choice nothing here resolves refuses the daemon: never a built-in door in
            // its place, and said where the operator reads why a daemon did not come up.
            let why = boot.failed(lines.join("\n"));
            daemon.shutdown();
            return Err(why);
        }
    }

    // The guard's model, and the adjudicator's - two words for the ONE oracle this build
    // has, which `load` has already refused to see disagree. The precedence goes through the
    // one function that states it.
    if let Some((m, _)) = crate::leticode_config::precedence(
        None,
        cfg.leticode
            .gatekeeper_model
            .as_deref()
            .or(cfg.leticode.judge_model.as_deref()),
        cfg.oracle_model.as_deref(),
    ) {
        cfg.oracle_model = Some(m);
    }

    // A model a file named that this box cannot reach, said at startup. The third loud
    // failure, and the one the tree has paid for three times
    if cfg.provider.is_none() {
        boot.step(format!(
            "asking the model server at {} what it serves",
            cfg.endpoint.authority()
        ));
    }
    {
        let wants_served = cfg.provider.is_none()
            && cfg
                .leticode
                .main_model
                .as_deref()
                .is_some_and(|m| !m.contains('/'));
        let served = if wants_served {
            letibot_turn::serving::served_model(&cfg.endpoint).ok()
        } else {
            None
        };
        for why in unreachable_models(&cfg, &cfg.leticode.clone(), served.as_deref()) {
            eprintln!("  leticode.toml: {why}");
            // The one about the model that decides this session also rides the
            // disclosure, because the screen is where the operator asked for it.
            if cfg
                .leticode
                .main_model
                .as_deref()
                .is_some_and(|m| why.contains(&format!("`{m}`")))
            {
                cfg.model_source.note = Some(why);
            }
        }
    }

    // The per-model profile out of `providers.toml` - `[model.<family>]` for the dialect's
    // effort, `[model."<alias>"]` for this model's sampling.
    {
        let profile = letibot_provider::keys::model_profile(cfg.dialect.family(), &cfg.model, None);
        if !profile.sampling.is_empty() {
            cfg.sampling = serde_json::Value::Object(profile.sampling.clone());
        }
        if cfg.effort.is_none() {
            cfg.effort = profile.effort.clone();
        }
        // Said, not swallowed: a misspelled key gets a line.
        for u in &profile.unknown {
            eprintln!(
                "  providers.toml: [model] carries `{u}`, which nothing here reads. \
                 Sampling keys are temperature, top_p, top_k, min_p, presence_penalty, \
                 frequency_penalty, repeat_penalty, seed, max_tokens, thinking_budget_tokens."
            );
        }
    }

    // What to try when the model this session is on is OUT - `[fallback] models` in the
    // same file, read once here rather than at the moment of need. A model that cannot answer
    // is the one failure a person cannot fix by waiting.
    match letibot_provider::keys::fallback_models(None) {
        Ok(list) if !list.is_empty() => {
            eprintln!(
                "  fallback: {} — from [fallback] in {}",
                list.join(", "),
                letibot_provider::keys::config_file().display()
            );
            cfg.fallback = list;
        }
        Ok(_) => {}
        Err(why) => eprintln!("  providers.toml: {why} — no fallback is in force"),
    }
    // Which models are nudged when a turn ends on something it said it would do. Read once,
    // like `[fallback]`; a bad table is said and leaves every model off.
    match letibot_provider::keys::nudge(None) {
        Ok(table) => cfg.nudge = table,
        Err(why) => eprintln!("  providers.toml: {why}"),
    }
    // The shadow's jobs, read once the same way. A fault is said and leaves every job off.
    match crate::shadow::config::ShadowConfig::load(None) {
        Ok(shadow) => {
            if shadow.any_on() {
                let on: Vec<&str> = shadow.enabled().map(|j| j.as_str()).collect();
                eprintln!(
                    "  shadow: {} - from [shadow] in providers.toml",
                    on.join(", ")
                );
            }
            cfg.shadow = shadow;
        }
        Err(why) => eprintln!("  providers.toml: {why}"),
    }
    // A session's own list outranks the box's, because it is the narrower statement: a file in
    // the project says where THIS project's sessions go.
    session_fallback(&mut cfg);

    // Captured here rather than before the levels, because this is the banner's copy of
    // the model and the levels are what decide it: a file that set `main_model` would
    // otherwise be disclosed by the daemon's own launch line.
    let banner_model = BannerModel::of(&cfg);

    // The operator's `prompts.toml`, read once, here. The per-model system-prompt
    // overrides, beside `providers.toml` in the same config dir. Read at startup rather than
    // per session because the report belongs at startup
    {
        let path = crate::config::Prompts::path();
        match crate::config::Prompts::load(&path) {
            Ok(prompts) => cfg.prompts = prompts,
            Err(why) => {
                eprintln!("  prompts.toml: {why} — the session runs on the built-in prompt")
            }
        }
    }

    // The image marker, read off the server for the same reason the window is. It is a
    // per-instance random value published on `/props`, so `None` means *this endpoint takes no
    // images* - a metered provider, or a local server without `mtmd`. Nothing is assumed
    if cfg.provider.is_none() {
        cfg.media_marker = letibot_turn::serving::served_media_marker(&cfg.endpoint);
    }

    // The wall, read off the server rather than assumed. Only for a local endpoint
    if cfg.context_window.is_none() {
        cfg.context_window = match &cfg.provider {
            // A local endpoint states its own window, and `/props` is the only
            // place that number is true.
            None => letibot_turn::serving::served_ctx(&cfg.endpoint),
            // A metered provider's window comes from the catalogue. It is not skipped
            // for a provider, although "a guessed window would either compact a
            // conversation that had room or fail to compact one that did not".
            Some(pc) => pc.catalogue_window(
                cfg.providers_file.as_deref(),
                &letibot_provider::catalogue::Catalogue::load(),
            ),
        };
    }

    // Loaded here, after every source of the provider has spoken - the flag, `main_model`
    // in leticode.toml, `[default]` in providers.toml - because which vocabulary a daemon
    // needs depends on who answers
    boot.step("loading the vocabulary");
    let mut parts = match Parts::load(&cfg) {
        Ok(p) => p,
        Err(e) => {
            let why = boot.failed(e.to_string());
            daemon.shutdown();
            return Err(why);
        }
    };
    // The desk the queue's thread is already holding - see where it is made, above. Every
    // session's harness registers its own `review_verdict` against `parts.reviews`, and a
    // reviewer's verdict has to reach the queue that asked for it, so this is not a second desk.
    parts.reviews = reviews;
    parts.claude = claude;

    // The room, before the first session opens. The coordinator's socket has to exist when
    // `Harness::open` builds the session's room link, and its session id has to be the
    // arbiter's before any event can be routed to it - so it is started here, after the
    let _coordinator = if cfg.room {
        let bell: std::sync::Arc<dyn Fn(&str) + Send + Sync> = {
            let bell = std::sync::Arc::clone(registry.bell());
            std::sync::Arc::new(move |session: &str| bell.ring_wake(session))
        };
        // The daemon's other door: a fact about the box rather than about one session, published to
        // every session this daemon holds - the arbiter's and each tag agent's. A box whose beacon
        // has been failing for minutes is exactly that, and the room's own blocker line is a chat
        // row in a pane nobody is looking at.
        let warn: crate::room::peering::Warn = {
            let registry = std::sync::Arc::clone(&registry);
            std::sync::Arc::new(move |event| {
                registry.broadcast(event);
            })
        };
        match crate::room::coordinator::Coordinator::start(
            &cfg.session_id,
            bell,
            Some(warn),
            crate::room::peering::Lan::Own,
        ) {
            Ok(c) => {
                // And the tags' agents, on a thread of their own. The coordinator's server is what
                // knows which tags have work in them, and the registry is what knows whether a tag's agent
                // is still there - so the upkeep is handed both and no bell
                let ledger = letibot_room::AgentLedger::new();
                c.server().with_agents(std::sync::Arc::clone(&ledger));
                // And the door a MEANING watch is scored through: the box's own embedder, taken by
                // its slot rather than its value, because a first-use fetch may still be running.
                // A box with no `[embeddings]` gets a door that scores nothing, and a meaning watch
                // filed on it is told so in the answer to the `add`.
                c.server()
                    .with_meaning(crate::embeddings::doors(cfg.embedder.clone()));
                crate::room::agents::spawn(
                    c.server().clone(),
                    std::sync::Arc::clone(&registry),
                    letibot_room::host_key(),
                    cfg.session_id.clone(),
                    ledger,
                    c.stop_flag(),
                );
                // The box's live dashboards (component-language.md section 10): the coordinator is
                // the one process a box keeps up, so their refresh does not depend on any agent.
                crate::room::dashboards::spawn(c.server().clone(), c.stop_flag());
                crate::scheduler::spawn(c.server(), c.placement().is_some(), c.stop_flag());
                Some(c)
            }
            Err(why) => {
                let said = boot.failed(why);
                daemon.shutdown();
                return Err(said);
            }
        }
    } else {
        None
    };

    // Captured before `cfg` and `parts` are handed to the worker: the HTTP head
    // needs the same vocabulary and dialect and none of the session state.
    let cfg_http = cfg.http.clone();
    let http_parts = parts.clone();
    let http_cfg = cfg.clone();

    // This daemon's life, written down - its start now, a heartbeat while it runs, and its
    // stop on the orderly path below - so the next daemon can say how long it was down
    // (`crate::restart`).
    let lifeline = crate::restart::Lifeline::start(cfg.store_at(), registry.clone());
    // The VM reaper, from the start - a VM whose owner is finished, or whose owner's
    // daemon is gone, is brought down rather than left holding a slot every review then waits
    // on (`crate::vm_reap`). Its own thread, so a reap that takes minutes is not the worker's
    crate::vm_reap::spawn(cfg.store_at(), registry.clone());
    // And the owner reaper, from the same start: an owner that has gone idle, past its hard TTL
    // or whose daemon is gone has its compute ended and its row closed (`crate::reap_pass`), which
    // is what lets this daemon go when it holds nothing anybody is running.
    crate::reap_pass::spawn(cfg.store_at(), registry.clone());
    // And the catalogue's own upkeep, from the same start: models.dev is fetched in the background
    // when the cache is missing or a day old, so a box nobody runs a script on still plans against
    // last month's windows. Its thread, so neither the start nor a turn waits for it. A one-shot
    // is skipped: it is over in seconds, and the daemon that does live here refreshes the one cache
    // this box has.
    crate::catalogue_refresh::spawn(cfg.catalogue_refresh && !cfg.one_shot, registry.clone());
    let one_shot_store = cfg.store_at().filter(|_| cfg.one_shot);
    // The process supervisor, from the start - RH7. Its own thread, and its FIRST tick is
    // the recovery: it reads every record the last daemon left open, checks each host once
    // and writes down which processes are still the ones recorded.
    crate::supervise::spawn(cfg.store_at(), registry.clone());
    boot.step(match resume_rows(&cfg) {
        Some(n) if n > 0 => format!("resuming the session ({n} rows)"),
        _ => "opening the session".to_string(),
    });
    let mut sessions =
        match Sessions::open_first_with_seat(&parts, cfg, registry.clone(), seat.clone()) {
            Ok(s) => s,
            Err(e) => {
                // The registry entry for this session was made above, before the socket was bound,
                // so one that is no longer here was CLOSED in the meantime: a head that reached the
                // bound socket with a stop while the vocabulary was still loading. That is not a
                // start that failed - it is the fact the idle exit leaves on, this daemon holding
                // nothing it was started for, arriving before the start finished. So it goes the
                // same way. `boot.failed` would tell the head the daemon crashed and write a failed
                // start for the next one to read as a crash, for a session that was stopped.
                if registry.get(&session_id).is_none() {
                    eprintln!(
                        "  exiting: session {session_id} was closed while this daemon was \
                         starting; every session is in the store"
                    );
                    daemon.shutdown();
                    lifeline.stopped();
                    return Ok(0);
                }
                let why = boot.failed(e.to_string());
                // A head on its way to this socket is owed the reason rather than the fact: the socket
                // is bound before the session opens, so a brief can already be queued behind an open
                // that failed. Said before the shutdown, which is the goodbye the head reads.
                let held = store_at
                    .as_ref()
                    .and_then(|at| at.open_existing().ok())
                    .and_then(|s| crate::writer::held_elsewhere(&s, &session_id));
                if let Some(hub) = registry.get(&session_id) {
                    hub.close_saying(held.unwrap_or_else(|| e.to_string()));
                }
                daemon.shutdown();
                // A start that failed is a stop too: the next daemon reads it as one, not a crash.
                lifeline.stopped();
                return Err(why);
            }
        };
    // Reopen the other sessions the stopping daemon served: their kept jobs and boards come back
    // with this daemon, and one that cannot open (claimed elsewhere) never costs the first one.
    for extra in &also_sessions {
        if extra == &session_id || registry.get(extra).is_some() {
            continue;
        }
        if let Some(holder) = registry.holder_of(extra) {
            eprintln!(
                "  restart: session {extra} is held elsewhere (pid {} on {}), so it is not reopened here",
                holder.pid, holder.host
            );
            continue;
        }
        let Some(brief) = registry.resumable(extra) else {
            eprintln!("  restart: session {extra} is not in this store, so it is not reopened");
            continue;
        };
        let items = brief.items;
        // A session a stop CLOSED stays closed: its close ended what it was running, and a restart
        // that reopens it restores those jobs and wakes them beside whoever holds the folder now.
        // A session only interrupted comes back as the gone daemon left it, siblings of the same
        // folder included - which is why a held folder is named here, not refused.
        let closed = store_at
            .as_ref()
            .and_then(|at| at.open_existing().ok())
            .and_then(|s| crate::restart::closed_by_a_stop(&s, extra));
        if let Some(why) = closed {
            let held = crate::restart::worktree_held_by(&registry, extra, &brief.wiring.workspace);
            let who = match held {
                Some(holder) => format!(", session {holder} writes this worktree"),
                None => String::new(),
            };
            eprintln!("  restart: session {extra} was closed ({why}) and stays closed{who}");
            continue;
        }
        let parent = registry.parent_for(extra, None, brief.parent_session_id.as_deref());
        match registry.create_as(extra, &brief.title, brief.wiring, parent, brief.origin) {
            Ok(hub) => {
                if items > 0 {
                    hub.publish(letibot_sessionlog::SessionEvent::Filling {
                        what: letibot_sessionlog::RESTORING_ROWS.into(),
                        unit: "rows".into(),
                        done: 0,
                        total: items as u64,
                    });
                }
                match sessions.open(extra) {
                    Ok(_) => sessions.wake_restored(extra),
                    Err(e) => eprintln!("  restart: session {extra} could not be reopened: {e}"),
                }
            }
            Err(e) => eprintln!("  restart: session {extra} could not be registered: {e}"),
        }
    }
    // A re-exec's reopened sessions are told which build they now run on.
    if let Some(from) = &updated_from {
        let build = crate::exe_stamp::mine();
        eprintln!("  updated from build {from} to {build}");
        for id in std::iter::once(&session_id).chain(also_sessions.iter()) {
            if let Some(hub) = registry.get(id) {
                hub.warn(crate::reexec::NOTICE, crate::reexec::notice(build));
            }
        }
    }
    if let Some(seat) = &seat {
        seat.start();
        // The fabric's skills, through the same `skill` tool as the disk's. One
        // shelf per daemon, because one seat per daemon.
        parts
            .skills
            .set_shelf(std::sync::Arc::new(letibot_flowy::FabricShelf::new(
                seat.clone(),
            )));
    }
    let (prefix_tokens, prefix_unit, ledger_head) = sessions
        .with_harness(&session_id, |h| {
            (h.shown_prefix_tokens(), h.token_unit(), h.ledger_head())
        })
        .unwrap_or((0, "tokens".into(), String::new()));

    // After the session is open, not before: the adjudication line is read from the backend
    // the gate and the seated schemas, and none of those exist until the harness is built. A
    // banner computed early is a banner describing a session that had not been wired yet.
    let disclosures = sessions
        .with_harness(&session_id, |h| h.config().disclosures(h.wiring()))
        .unwrap_or_default();

    eprintln!("harnessd: session {session_id}");
    // The model, and which level chose it, so nobody has to read a file to find out.
    for line in banner_model.lines() {
        eprintln!("{line}");
    }
    eprintln!("  dialect  {dialect}");
    eprintln!("  workspace {workspace}");
    eprintln!("  socket   {socket}");
    eprintln!("  prefix   {prefix_tokens} {prefix_unit}, head {ledger_head}");
    {
        // Say the wall and what happens at it. A session that will compact itself
        // without warning is a session doing something the operator did not see
        // coming, and one that will NOT is worth knowing before it dies at 500.
        let c = sessions.with_harness(&session_id, |h| h.config().clone());
        if let Some(c) = c {
            eprintln!("{}", context_line(&c));
        }
    }
    eprintln!("  sessions 1 open — a head can list them, switch, and make more");
    if let Some(seat) = &seat {
        // From the seat, not from the config: what it is, where the credential came
        // from, and where the reader stands - a reading, not a claim.
        eprintln!("  flowy    {}", seat.credentials().describe());
        match seat.reader() {
            Ok(Some(r)) => eprintln!(
                "           reader `{}` at cursor {} — listening as this process (pid {})",
                r.reader,
                r.cursor,
                std::process::id()
            ),
            Ok(None) => eprintln!(
                "           reader `{}` is NOT DECLARED on the node; the listener will stop \
                 on its first poll. Pass --flowy-new-reader if this seat has never \
                 listened — and read the refusal first if it has",
                seat.name()
            ),
            Err(e) => {
                eprintln!("           node not answering yet ({e}); the listener will keep trying")
            }
        }
    }
    // What this session actually is: rebuilt from the store, or new. Printed as
    // numbers, because "resumed" on its own is the claim and the row count, the token
    // count and the chain head are the evidence.
    match sessions.resume_report(&session_id) {
        Some(r) => {
            let counted = sessions.with_harness(&session_id, move |h| {
                // The wall's own unit, and a count in it: a metered session nothing has measured
                // prints its estimate, not the ledger's bytes under an estimate's unit.
                (
                    h.wall_count(r.tokens as u64),
                    h.token_unit(),
                    h.ledger_unit(),
                )
            });
            let pair = counted.as_ref().map(|(n, unit, _)| (*n, unit.clone()));
            let ledger_unit = counted
                .as_ref()
                .map(|(_, _, unit)| *unit)
                .unwrap_or("ledger tokens");
            eprintln!("{}", resumed_line_with(&r, pair, ledger_unit));
            for note in &r.notes {
                for line in wrap(note, term_cols().clamp(48, 100).saturating_sub(11)) {
                    eprintln!("           {line}");
                }
            }
        }
        None => {
            eprintln!("  new session — nothing in the store to resume under this id");
            for note in sessions.open_notes(&session_id) {
                for line in wrap(&note, term_cols().clamp(48, 100).saturating_sub(11)) {
                    eprintln!("           {line}");
                }
            }
        }
    }
    eprintln!();
    for line in banner(&disclosures, term_cols()) {
        eprintln!("{line}");
    }
    // Measured rather than assumed. A count that is silently absent reads as
    // "there is nothing there", which for a store that has been collecting
    // transcripts for weeks is the opposite of true.
    if let Some(n) = stored {
        for line in banner(&[resume_disclosure(n, store_path.as_deref())], term_cols())
            .into_iter()
            .skip(1)
        {
            eprintln!("{line}");
        }
    }
    eprintln!();

    let mut failed = 0;
    // The first job left open when the budget ran out, if it did: what the exit status and its one
    // line are about. Declared out here because the loop's `break` is not the only way to it.
    let mut still_open: Option<Vec<String>> = None;
    let mut summary = oneshot::Summary::new();
    if !steps.is_empty() {
        for step in &steps {
            let p = match step {
                Step::Slash(line) => {
                    let reply = sessions.slash(&session_id, line);
                    for l in &reply.lines {
                        println!("{l}");
                    }
                    // A refused verb is a failure of the run, the same as a failed
                    // prompt: a script that switched model and carried on against
                    // the old one would report a pass for the wrong thing.
                    if !reply.ok {
                        failed += 1;
                    }
                    summary.slash(line, reply.ok);
                    continue;
                }
                Step::Prompt(p) => p,
            };
            // A step whose server is down past the restart window is parked, not failed: nothing
            // else would take it up in a run that is about to exit.
            let out = match sessions.submit_operator(&session_id, p) {
                Err(e @ crate::harness::HarnessError::LimitParked { .. }) => {
                    eprintln!("  ! {e}");
                    sessions
                        .wait_out_a_down_server(&session_id, one_shot_deadline)
                        .ok_or(e)
                }
                out => out,
            };
            match out {
                Ok(reply) => {
                    println!("{}", reply.text);
                    summary.reply(&reply);
                    let keeps = reply.f_keep();
                    // Under a metered provider there is no f_keep to read - the
                    // cache figures are the provider's - so the footer says what it
                    // does have: tokens and, when the model is priced, the cost.
                    let tail = if keeps.is_empty() {
                        let prompt: u64 = reply.metrics.iter().map(|m| m.prompt_tokens).sum();
                        let cached: u64 = reply.metrics.iter().map(|m| m.cached_tokens).sum();
                        let out: u64 = reply.metrics.iter().map(|m| m.predicted_tokens).sum();
                        let micros: Option<u64> = reply
                            .metrics
                            .iter()
                            .map(|m| m.cost.micros_usd)
                            .try_fold(0u64, |acc, m| m.map(|m| acc + m));
                        format!(
                            "{prompt} prompt tokens ({cached} cached), {out} out, cost {}",
                            match micros {
                                Some(m) => format!("${:.6}", m as f64 / 1_000_000.0),
                                None => "unpriced".into(),
                            }
                        )
                    } else {
                        format!(
                            "f_keep {}",
                            keeps
                                .iter()
                                .map(|k| format!("{k:.4}"))
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                    };
                    eprintln!(
                        "  [{} round(s), {} tool call(s), {tail}]",
                        reply.rounds, reply.tool_calls
                    );
                    if reply.truncated {
                        eprintln!("  ! the answer was cut short (finish_reason: length)");
                    }
                }
                Err(e) => {
                    eprintln!("  ! {e}");
                    summary.failed(&e.to_string());
                    failed += 1;
                    if e.is_fatal() {
                        break;
                    }
                }
            }
            // A step's turn is not the end of the step: the jobs it STARTED are still running, and
            // a one-shot that exits now leaves the work half done with nothing to resume it. This
            // is the daemon's own door - the settlement the job's end rang, and `Sessions::wake` -
            // run until no job is open. The budget is the only clock; a wedged job does not hang
            // the run.
            if let (Some(at), Some(deadline)) = (&one_shot_store, one_shot_deadline)
                && let Ok(store) = at.open()
            {
                let tail = oneshot::drain(&store, &session_id, registry.bell(), deadline, || {
                    sessions.wake(&session_id)
                });
                match tail {
                    oneshot::Tail::Settled { turns: 0 } => {}
                    oneshot::Tail::Settled { turns } => {
                        summary.tail(turns);
                        eprintln!("  [{turns} turn(s) after the job(s) this step left running]")
                    }
                    oneshot::Tail::Over { jobs } => {
                        still_open = Some(jobs);
                        // No later step: the wall clock this run was given is spent, and a second
                        // prompt would spend a budget nobody has.
                        break;
                    }
                }
            }
        }
        // The steps are over, so the one-shot's signal grace no longer applies. A turn that
        // was interrupted properly and then spends its orderly tail (up to five seconds of
        // subagent threads, a flowy seat stopping) must not be killed by its own watchdog with a
        crate::daemon::one_shot_steps_done();
        // Nothing here may exit 0 with work still running. The loop above waits out every job a
        // step left; this is the same question asked once more, because a step that FAILED out of
        // the loop never reached it, and 0 means the last turn ended with no job open.
        if still_open.is_none()
            && let Some(store) = one_shot_store.as_ref().and_then(|at| at.open().ok())
        {
            let jobs = oneshot::open_jobs(&store, &session_id);
            if !jobs.is_empty() {
                still_open = Some(jobs);
            }
        }
        // Its steps are over, so its session is put away, while this process can still say
        // whether a turn or a card holds it.
        if let Some(store) = one_shot_store.as_ref().and_then(|at| at.open().ok()) {
            let live = |id: &str| crate::reap_pass::live_hold(&registry, id);
            let write = letibot_tools::lifecycle::autoarchive::write_to(&store);
            if let Some(d) = letibot_tools::lifecycle::autoarchive::settle_one(
                &store,
                &letibot_tools::lifecycle::autoarchive::Here::this_process(),
                &live,
                &session_id,
                letibot_metrics::now_ms() as i64,
                Some(&write),
            ) && d.refused.is_some()
            {
                eprintln!("  {}", d.line());
            }
        }
        daemon.shutdown();
        // The same wait the serving path makes, for the same reason. The process ends at the
        // `Ok` below - `bin/harnessd.rs` turns it into `std::process::exit` - and a subagent
        // thread still inside libllama when that runs the ELF finalizers is a SIGSEGV after the
        if let Some(said) = sessions.drain_subagents(SUBAGENT_EXIT_GRACE).sentence() {
            eprintln!("  {said}");
        }
        // And hand the placement's work back before the process ends: a remote host's
        // branch, a VM's copy. See `Sessions::close_backends`.
        for landed in sessions.close_backends() {
            eprintln!("  {landed}");
        }
        // And a guest whose session was never closed here. A session served on its own thread
        // holds its backend there, so `close_backends` cannot reach it, and this process is about
        // to end. Bounded, and it says where each copy-out landed.
        for said in letibot_tools::remote::guests_down() {
            eprintln!("  {said}");
        }
        // What held the session, and why the run is not a pass: the jobs by handle, and the id
        // that resumes them. Last of the diagnostics, so it is the line a script reads.
        if let Some(jobs) = &still_open {
            eprintln!(
                "  ! {}",
                oneshot::over_budget_line(
                    &session_id,
                    jobs,
                    one_shot_budget.unwrap_or(oneshot::BUDGET)
                )
            );
        }
        lifeline.stopped();
        if let Some(seat) = &seat {
            seat.stop();
        }
        let status = oneshot::status(still_open.is_some(), failed);
        if let Some(path) = &summary_json {
            let open = still_open.as_deref().unwrap_or_default();
            if let Err(e) = summary.write(path, &session_id, status, open) {
                eprintln!("  ! --summary-json {}: {e}", path.display());
            }
        }
        return Ok(status);
    }

    // The HTTP head, before the worker loop takes this thread. Its own thread, its own
    // engine, its own scratch transcripts
    if let Some(addr) = cfg_http.clone() {
        match std::net::TcpListener::bind(&addr) {
            Ok(l) => {
                let (p, c) = (http_parts, http_cfg);
                std::thread::Builder::new()
                    .name("http-head".into())
                    .spawn(move || crate::httphead::serve(l, p, c))
                    .map_err(|e| format!("starting the http head: {e}"))?;
            }
            Err(e) => {
                let why = boot.failed(format!("--http {addr}: {e}"));
                daemon.shutdown();
                lifeline.stopped();
                return Err(why);
            }
        }
    }

    // The configured guard, asked once as the daemon starts: one that does not answer is said
    // here, once, and is not discovered per card (`oracle::say_the_silent_at_start`). A one-shot
    // returned above: it seats no reviewer, and its own card is the operator's.
    if let Some(c) = sessions.with_harness(&session_id, |h| h.config().clone()) {
        crate::oracle::say_the_silent_at_start(&c, |code, detail| boot.say(code, detail));
    }

    boot.done();
    eprintln!("  waiting for a head. Ctrl-C to stop.");
    daemon.run(&mut sessions, |session, said| match said {
        // A command a head sent, and what it came to. The wording is the daemon's and the
        // turn's own thread reports it through this door - one line either way.
        OutcomeSaid::Command(cmd, outcome) => match outcome {
            // The session is named on every line: with more than one of them, "who did
            // what" is only half the question and the other half is answerable
            // from this log.
            Outcome::Replied(r) => eprintln!(
                "  {session} · {} -> {} round(s), {} tool call(s)",
                cmd.identity, r.rounds, r.tool_calls
            ),
            // The base is the LEDGER's pair (the fork's own measurement), and says so: the
            // count in the provider's units is the `compacted:` line the session printed just
            // above this one.
            Outcome::Compacted(r) => eprintln!(
                "  {session} · {} -> {}",
                cmd.identity,
                crate::sessions::compaction_logged(r)
            ),
            Outcome::Failed(e) => eprintln!("  {session} · {} -> {e}", cmd.identity),
            Outcome::Ignored => {}
            // A wake handed to the session's own thread; nothing ran on this one. See
            // `Sessions::wake` - the arm exists because the outcome is the worker's vocabulary.
            Outcome::HandedOn => {}
        },
        // A wake has no command behind it. It is said by whichever thread ran the turn, in the same words as the
        // worker's own `monitor ->` line.
        OutcomeSaid::Wake(outcome) => match outcome {
            Outcome::Replied(r) => eprintln!(
                "  {session} · monitor -> {} round(s), {} tool call(s)",
                r.rounds, r.tool_calls
            ),
            Outcome::Failed(e) => eprintln!("  {session} · monitor -> {e}"),
            // A wake never compacts, and the two that say nothing happened say nothing.
            Outcome::Compacted(_) | Outcome::Ignored | Outcome::HandedOn => {}
        },
    });
    // Every step of the orderly stop is SAID, as it starts. What follows is
    // bounded but not short - a gate's process group killed, the VMs brought down, five
    // seconds of subagent threads - and until this, the daemon was silent through all of it.
    eprintln!("  stopping: bringing every subagent VM down");
    // Every subagent's VM comes down with the daemon - first. Their backends live on
    // threads the process's exit does not unwind, so their `Drop` never ran and the VMs
    // outlived it - two of the acceptance suite's own runs.
    letibot_tools::firecode::down_all();
    // And every guest a remote session booted, whose `down` is the host's own client: the same
    // act, one machine over, and the line says where each copy-out landed.
    eprintln!("  stopping: bringing every remote session's VM down");
    for said in letibot_tools::remote::guests_down() {
        eprintln!("  {said}");
    }
    // The queues are told to stop.
    eprintln!(
        "  stopping: the merge queues (a gate in flight is killed, its row put back in line)"
    );
    merge_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // Joined, and bounded: a gate in flight is killed with its whole process group
    // (SIGTERM, five seconds, SIGKILL) and its row goes back in line, and each worker releases
    // its lease so a successor need not wait out the heartbeat.
    if let Some(h) = merge_queue {
        let _ = h.join();
    }

    eprintln!("  stopping: closing every session");
    daemon.shutdown();
    // The seat after the daemon: the listener's next poll window sees the stop and the waiter
    // claim is released with it.
    if let Some(seat) = &seat {
        seat.stop();
    }
    // A placed session's commits come home only while its backend is still reachable, and a session
    // served on its own thread keeps that backend there - so this settles BEFORE the drain below,
    // which is what ends those threads. Every line is the branch and its commit, or why not.
    eprintln!("  stopping: bringing every placed session's branch home");
    for landed in sessions.close_backends() {
        eprintln!("  {landed}");
    }
    // Placements no close could reach: a session's own thread holds its backend, so a stop gets neither sweep nor fetch.
    // Runs after the closes, since a session that did close already ended its processes and brought its branch home.
    eprintln!("  stopping: ending what the placed sessions no close reached started on its host");
    for said in letibot_tools::remote::placements_down() {
        eprintln!("  {said}");
    }
    // Every subagent thread this daemon started is waited for before the process ends.
    // `daemon.shutdown()` above closed every hub, which is what a child parked between turns
    // leaves on, and `drain_subagents` tells the running ones to stop first - a hub close does
    eprintln!(
        "  stopping: waiting up to {}s for subagent threads to leave",
        SUBAGENT_EXIT_GRACE.as_secs()
    );
    if let Some(said) = sessions.drain_subagents(SUBAGENT_EXIT_GRACE).sentence() {
        eprintln!("  {said}");
    }
    // The orderly stop, with its exact time - what the next daemon measures its down time from.
    lifeline.stopped();
    eprintln!("  stopping: done");
    drop(sessions);
    drop(seat);
    Ok(0)
}

/// `--providers`: every door with its protocol, URL, key variable and where it was defined. A bad
/// `[provider.NAME]` entry is printed with its reason and makes the exit status 1.
fn list_providers(file: Option<&std::path::Path>) -> Result<i32, String> {
    let reg = letibot_provider::registry::Registry::read(file);
    for p in reg.doors() {
        println!(
            "{:<18} {:<19} {:<52} ${:<20} {}",
            p.name,
            format!("{:?}", p.protocol),
            p.url,
            p.key_env,
            p.origin.label()
        );
    }
    let faults = reg.faults();
    for f in &faults {
        println!("REFUSED {f}");
    }
    Ok(if faults.is_empty() { 0 } else { 1 })
}

/// What Claude Code has on this box, one line per transcript - the id `--session
/// cc-<id>` takes, when it was last written, how big it is, the model that answered, and
/// the first thing that was said.
fn list_claude(tsv: bool) -> Result<i32, String> {
    let Some(dir) = letibot_claude::default_projects_dir() else {
        return Err("no $HOME, so no Claude Code transcript directory to list".into());
    };
    list_claude_in(&dir, tsv)
}

/// The listing itself, against a named directory - so a test can point it at a fixture
/// instead of at the operator's transcripts, and so the sentence a box without a
/// `~/.claude/projects` gets is the same one a caller with a wrong path gets.
fn list_claude_in(dir: &std::path::Path, tsv: bool) -> Result<i32, String> {
    let src = letibot_claude::Source::open(dir).map_err(|e| e.to_string())?;
    let list = src.sessions().map_err(|e| e.to_string())?;
    if list.is_empty() {
        println!("no Claude Code transcripts under {}", dir.display());
        return Ok(0);
    }
    for s in &list {
        println!("{}", if tsv { s.tsv() } else { s.line() });
    }
    if !tsv {
        println!(
            "\n{} transcript(s) under {}. `letibot --session cc-<id>` reads one in and makes \
             it an ordinary session — resumable, promptable, and continued by `--continue` \
             from then on.",
            list.len(),
            dir.display()
        );
    }
    Ok(0)
}

/// What Codex has under its home, one line per rollout - the id `--session cx-<id>`
/// takes, when it was last written, how big it is, the model that answered, and the first
/// thing that was said.
fn list_codex(tsv: bool) -> Result<i32, String> {
    let Some(home) = letibot_codex::default_codex_home() else {
        return Err("no $CODEX_HOME and no $HOME, so no Codex rollout directory to list".into());
    };
    list_codex_in(&home, tsv)
}

/// The listing itself, against a named home - so a test can point it at a fixture instead of
/// at the operator's own Codex directory.
fn list_codex_in(home: &std::path::Path, tsv: bool) -> Result<i32, String> {
    let src = letibot_codex::Source::open(home).map_err(|e| e.to_string())?;
    let list = src.sessions().map_err(|e| e.to_string())?;
    if list.is_empty() {
        println!("no Codex rollouts under {}", home.display());
        return Ok(0);
    }
    for s in &list {
        println!("{}", if tsv { s.tsv() } else { s.line() });
    }
    if !tsv {
        println!(
            "\n{} rollout(s) under {}. `letibot --session cx-<id>` reads one in and makes it an \
             ordinary session — resumable, promptable, and continued by `--continue` from \
             then on.",
            list.len(),
            home.display()
        );
    }
    Ok(0)
}

/// `--find-foreign WORD`: one line for the launcher (`open|new`, id, title, folder), or the
/// refusal with the transcripts the word could have meant. A box with no store yet holds nothing.
fn find_foreign(cfg: &Config, word: &str) -> Result<i32, String> {
    use continue_foreign::Word;
    let stored = cfg
        .store_at()
        .and_then(|at| at.open_existing().ok())
        .and_then(|s| s.list_sessions().ok())
        .unwrap_or_default();
    let target = match continue_foreign::parse(word) {
        Some(Word::Claude(typed)) => {
            let dir = letibot_claude::default_projects_dir()
                .ok_or("no $HOME, so no Claude Code transcript directory to read")?;
            let src = letibot_claude::Source::open(&dir).map_err(|e| e.to_string())?;
            let list = src.sessions().map_err(|e| e.to_string())?;
            let target = continue_foreign::claude_target(&list, &stored, typed, &dir)?;
            let grown = (!target.fresh && !target.id.starts_with("s-"))
                .then(|| stored.iter().find(|s| s.id == target.id))
                .flatten()
                .and_then(|s| {
                    let id = s.id.split_once('-').map(|(_, id)| id)?;
                    list.iter()
                        .find(|m| m.id == id)
                        .filter(|m| continue_foreign::grown_since(m, s))
                });
            if grown.is_some() {
                eprintln!(
                    "letibot: the Claude Code transcript was written after {} last was, so what \
                     was said there since is not in letibot's copy. `letibot --forget {word}` \
                     then `letibot --continue {word}` imports it fresh.",
                    target.id
                );
            }
            target
        }
        Some(Word::Opencode(typed)) => continue_foreign::opencode_target(&stored, typed)?,
        Some(Word::Codex(typed)) => {
            let home = letibot_codex::default_codex_home()
                .ok_or("no $CODEX_HOME and no $HOME, so no Codex rollout directory to read")?;
            let src = letibot_codex::Source::open(&home).map_err(|e| e.to_string())?;
            let list = src.sessions().map_err(|e| e.to_string())?;
            let target = continue_foreign::codex_target(&list, &stored, typed, &home)?;
            let grown = (!target.fresh && !target.id.starts_with("s-"))
                .then(|| stored.iter().find(|s| s.id == target.id))
                .flatten()
                .and_then(|s| {
                    let id = s.id.split_once('-').map(|(_, id)| id)?;
                    list.iter()
                        .find(|m| m.id == id)
                        .filter(|m| continue_foreign::grown_since_codex(m, s))
                });
            if grown.is_some() {
                eprintln!(
                    "letibot: the Codex rollout was written after {} last was, so what was said \
                     there since is not in letibot's copy. `letibot --forget {word}` then \
                     `letibot --continue {word}` imports it fresh.",
                    target.id
                );
            }
            target
        }
        None => {
            return Err(format!(
                "`{word}` names no conversation: `claude-<id>`, `cc-<id>`, `opencode-<id>`, \
                 `oc-<id>`, `codex-<id>` or `cx-<id>`"
            ));
        }
    };
    println!("{}", target.line());
    Ok(0)
}

/// Remove the letibot session an import of `word` made: its rows go, the source transcript stays,
/// and the next `--continue` imports it again. Refused while a daemon holds the session open.
pub(crate) fn forget_foreign(cfg: &Config, word: &str, yes: bool) -> Result<i32, String> {
    let at = cfg
        .store_at()
        .ok_or("no --store, and forgetting an import needs one")?;
    let stored = at
        .open_existing()
        .map_err(|e| format!("opening {}: {e}", at.display()))?
        .list_sessions()
        .map_err(|e| e.to_string())?;
    let id = continue_foreign::forget_target(&stored, word)?;
    let at = session_project(&at, &id).unwrap_or(at);
    let store = at
        .open_existing()
        .map_err(|e| format!("opening {}: {e}", at.display()))?;
    if let Some(h) = crate::writer::holder(&store, &id)? {
        return Err(format!(
            "session {id} is open in a daemon (pid {} on {}), so it was not forgotten. Stop that \
             daemon first (`letibot --stop` in the session's folder, or `letibot --ls` to find \
             it), then forget it again.",
            h.pid, h.host
        ));
    }
    if !yes {
        return Err(format!(
            "this removes session {id} and every row letibot keeps for it; the conversation's own \
             transcript is not touched. Run again with --yes to do it."
        ));
    }
    let report = store.forget_session(&id).map_err(|e| e.to_string())?;
    if let Err(why) = crate::room::link::retire(&id)
        && crate::room::socket_exists()
    {
        eprintln!("note: the room was not told `{id}` is gone ({why})");
    }
    println!(
        "forgot {id}: {} transcript(s), {} row(s). The source transcript is untouched; \
         `letibot --continue {word}` imports it again.",
        report.transcripts, report.items
    );
    Ok(0)
}

/// Write this session's conversation out as a Claude Code transcript and a Markdown
/// copy, into `to`. Two files, and they promise different things
fn handover(
    store: letibot_tokencore::store::Store,
    session: &str,
    to: &std::path::Path,
) -> Result<i32, String> {
    let row = store
        .session(session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("the store has no session `{session}`"))?;
    let transcript_id = store
        .current_transcript_id(session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!("session `{session}` has no transcript to hand over — it has no rows yet")
        })?;
    let loaded = store
        .load_transcript(&transcript_id)
        .map_err(|e| e.to_string())?;
    // No per-row times, and the report says so. This head's store records the row, its
    // tokens and its chain - not a clock per row - so a handover cannot carry one without
    // inventing it.
    let items: Vec<(u64, letibot_transcript::TranscriptItem)> = loaded
        .items
        .iter()
        .map(|(i, _, _)| (0u64, i.clone()))
        .collect();
    let meta =
        letibot_claude::handover::Meta::fresh(std::path::Path::new(&row.workspace_root), None);
    let w =
        letibot_claude::handover::write_handover(&items, &meta, to).map_err(|e| e.to_string())?;
    println!(
        "wrote {} ({} line(s)) and {}",
        w.jsonl.display(),
        w.lines,
        w.markdown.display()
    );
    println!("resume it with: claude --resume {}", w.jsonl.display());
    println!("{}", w.skipped.said());
    Ok(0)
}

/// Write this session's conversation out as a Codex rollout and a Markdown copy, under the
/// `CODEX_HOME` the caller names. A row's own time comes from the store; a row it never dated
/// is `0` and the handover says whose time its line carries instead.
pub(crate) fn handover_codex(
    store: letibot_tokencore::store::Store,
    session: &str,
    to: &std::path::Path,
) -> Result<i32, String> {
    let row = store
        .session(session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("the store has no session `{session}`"))?;
    let transcript_id = store
        .current_transcript_id(session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!("session `{session}` has no transcript to hand over — it has no rows yet")
        })?;
    let loaded = store
        .load_transcript(&transcript_id)
        .map_err(|e| e.to_string())?;
    let times = store.item_times(&transcript_id).unwrap_or_default();
    let items: Vec<(u64, letibot_transcript::TranscriptItem)> = loaded
        .items
        .iter()
        .map(|(i, r, _)| (times.get(&r.item_id).copied().unwrap_or(0), i.clone()))
        .collect();
    let meta =
        letibot_codex::handover::Meta::fresh(std::path::Path::new(&row.workspace_root), None);
    let w =
        letibot_codex::handover::write_handover(&items, &meta, to).map_err(|e| e.to_string())?;
    println!(
        "wrote {} ({} line(s)) and {}",
        w.rollout.display(),
        w.lines,
        w.markdown.display()
    );
    println!(
        "resume it with: CODEX_HOME={} codex resume {}",
        to.display(),
        w.session_id
    );
    println!("{}", w.skipped.said());
    Ok(0)
}

/// The line that says a conversation moved, on the transcript it moved from. This is
/// the shape the operator chose over a full Claude-format transcript
fn note_continued(
    store: letibot_tokencore::store::Store,
    session: &str,
    transcript: &std::path::Path,
    dir: Option<&std::path::Path>,
) -> Result<i32, String> {
    let row = store
        .session(session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("the store has no session `{session}`"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let from = letibot_claude::handover::iso_ts(row.created_ms.max(0) as u64);
    let to = letibot_claude::handover::iso_ts(now);

    // Where the detail goes: the caller's directory, else the session's own workspace -
    // never `~/.claude/projects`, which is another tool's directory to write in.
    let out_dir = dir.map(std::path::Path::to_path_buf).unwrap_or_else(|| {
        std::path::Path::new(&row.workspace_root)
            .join(".letibot")
            .join("handover")
    });

    // The handover itself: the transcript `claude --resume <path>` opens by absolute path
    // (so it needs no place in `~/.claude/projects` and no existing id), plus the Markdown a
    // person reads when a Claude release moves the line format.
    let mut detail = out_dir.join("session.md").display().to_string();
    match store
        .current_transcript_id(session)
        .map_err(|e| e.to_string())?
    {
        Some(transcript_id) => {
            let loaded = store
                .load_transcript(&transcript_id)
                .map_err(|e| e.to_string())?;
            let items: Vec<(u64, letibot_transcript::TranscriptItem)> = loaded
                .items
                .iter()
                .map(|(i, _, _)| (0u64, i.clone()))
                .collect();
            let meta = letibot_claude::handover::Meta::fresh(
                std::path::Path::new(&row.workspace_root),
                None,
            );
            let w = letibot_claude::handover::write_handover(&items, &meta, &out_dir)
                .map_err(|e| e.to_string())?;
            detail = w.markdown.display().to_string();
            println!(
                "wrote {} ({} line(s)) and {}",
                w.jsonl.display(),
                w.lines,
                w.markdown.display()
            );
            println!(
                "resume that copy with: claude --resume {}",
                w.jsonl.display()
            );
        }
        // A session with no rows has no conversation to hand over. The line is still
        // written, because *this session exists* is the fact the transcript is missing.
        None => println!(
            "session `{session}` has no rows yet, so there is no conversation to write out"
        ),
    }

    let git = git_of(std::path::Path::new(&row.workspace_root));
    let line = format!(
        "[letibot] session continued in letibot from {from} to {to} — session {session}, detail \
         at {detail}, git {git}"
    );
    let got = letibot_claude::handover::append_note(
        transcript,
        &line,
        now,
        &letibot_claude::handover::PsLive,
    )
    .map_err(|e| e.to_string())?;
    println!(
        "appended {} byte(s) to {}:",
        got.bytes,
        transcript.display()
    );
    println!("  {line}");
    println!("the backup taken first: {}", got.backup.display());
    println!(
        "to put it back: harnessd --revert {} {}",
        transcript.display(),
        got.backup.display()
    );
    Ok(0)
}

/// `branch @ short-sha`, or a sentence saying why it could not be read - the line names a
/// commit so a reader can see which tree the conversation was about, and a repository that
/// will not answer must not cost the append.
fn git_of(dir: &std::path::Path) -> String {
    let ask = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    match (
        ask(&["rev-parse", "--abbrev-ref", "HEAD"]),
        ask(&["rev-parse", "--short", "HEAD"]),
    ) {
        (Some(branch), Some(sha)) => format!("{branch} @ {sha}"),
        _ => "(no git answer here)".to_string(),
    }
}

/// One line on the end of a transcript Claude Code owns, with a backup taken and proven
/// first - and nothing written at all when that backup could not be made or does not match.
fn append_note(transcript: &std::path::Path, text: &str) -> Result<i32, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let got = letibot_claude::handover::append_note(
        transcript,
        text,
        now,
        &letibot_claude::handover::PsLive,
    )
    .map_err(|e| e.to_string())?;
    println!("appended {} byte(s) to {}", got.bytes, transcript.display());
    println!("the backup taken first: {}", got.backup.display());
    println!(
        "to put it back: harnessd --revert {} {}",
        transcript.display(),
        got.backup.display()
    );
    Ok(0)
}

/// Put a transcript back, byte for byte, from a backup this binary made.
fn revert_transcript(
    transcript: &std::path::Path,
    backup: &std::path::Path,
) -> Result<i32, String> {
    let bytes =
        letibot_claude::handover::revert(transcript, backup, &letibot_claude::handover::PsLive)
            .map_err(|e| e.to_string())?;
    println!(
        "restored {} from {} ({bytes} byte(s), byte for byte)",
        transcript.display(),
        backup.display()
    );
    println!("the backup is still there — reverting does not consume it");
    Ok(0)
}

/// How many sessions the store already holds, or `None` when there is no store. A `SELECT`
/// through `Store::connection`, which is the escape hatch that exists for exactly this
fn resume_rows(cfg: &Config) -> Option<u32> {
    let store = cfg.store_at()?.open_existing().ok()?;
    let t = store.current_transcript_id(&cfg.session_id).ok()??;
    store.item_count(&t).ok()
}

fn stored_sessions(cfg: &Config) -> Option<u64> {
    let store = cfg.store_at()?.open_existing().ok()?;
    store
        .connection_of("session")
        .query_row("SELECT COUNT(*) FROM session", [], |r| r.get::<_, i64>(0))
        .ok()
        .map(|n| n as u64)
}

/// The disclosure for what else is in the store.
fn resume_disclosure(n: u64, store: Option<&std::path::Path>) -> Disclosure {
    Disclosure {
        subject: "resume".into(),
        state: format!("{n} ON DISK"),
        detail: format!(
            "every one of them can be brought back: `letibot session list` lists them, \
             `letibot --continue` reopens the newest in this workspace, and ctrl-s in \
             the head shows them alongside the live ones. A resumed session replays \
             the stored TOKENS — the assistant rows were cut from the ids the server \
             streamed and are never re-rendered — and the hash chain is verified twice \
             on the way in, so a session whose rows do not rebuild refuses by name \
             instead of continuing approximately.{}",
            store
                .map(|p| format!(" Store: {}.", p.display()))
                .unwrap_or_default()
        ),
        active: true,
    }
}

/// How many operator-answered calls a replay reads unless `--limit` says otherwise. Every arm is
/// one model call per row, so this is a ceiling on a run nobody meant to be unbounded.
const REPLAY_LIMIT: usize = 10_000;

/// What a store query was asked for.
enum Query {
    List,
    /// Every door this box knows, built-in or not.
    Providers,
    Latest,
    Resolve(String),
    Find(String),
    /// The session that continues a Claude Code (`claude-`/`cc-`) or opencode conversation.
    Foreign(String),
    /// Remove the session an import of that conversation made.
    Forget(String),
    Rename(String, String),
    Delete(String),
    /// Put a session out of sight, or bring it back, with the reason the operator gave.
    Archive {
        id: String,
        reason: String,
    },
    Unarchive(String),
    /// One session's stored facts, one per line.
    Show(String),
    Listen(Vec<String>),
    Calibrate {
        write: bool,
    },
    Backfill {
        write: bool,
    },
    Etalon(PathBuf),
    EtalonOracle(PathBuf),
    EtalonMap(PathBuf, PathBuf),
    RepairPrefixes,
    Compare,
    /// The same rows through the shadow's permission ask, before and after the split, on the model
    /// the shadow runs on.
    ShadowArm {
        model: String,
    },
    ShowBrief,
    /// What Claude Code has under `~/.claude/projects` (Package H).
    ListClaude,
    /// This session's conversation as a Claude Code transcript and a Markdown copy.
    Handover {
        session: String,
        to: PathBuf,
    },
    /// What Codex has under its home - the rollouts `--session cx-<id>` reads in.
    ListCodex,
    /// This session's conversation as a Codex rollout and a Markdown copy, in a `CODEX_HOME`.
    HandoverCodex {
        session: String,
        to: PathBuf,
    },
    /// One line appended to an existing transcript, with a backup first.
    Note {
        transcript: PathBuf,
        text: String,
    },
    /// The lighter shape: the composed "continued in letibot" line on the original
    /// transcript, plus the Markdown handover it points at.
    NoteContinued {
        session: String,
        transcript: PathBuf,
        dir: Option<PathBuf>,
    },
    /// A transcript restored from a backup, byte for byte.
    Revert {
        transcript: PathBuf,
        backup: PathBuf,
    },
}

/// The id is the mistake, so the second line is how to find the right one. `not found: session
/// s-nope` named what was missing and left a person to guess which verb lists the ones there are.
fn no_such_session(e: impl std::fmt::Display) -> String {
    format!("{e}\n         `letibot session list` lists the sessions this store holds")
}

/// Answer a question about the store and exit. No socket, no vocabulary, no model.
/// `--listen WORDS`: `/listen` against the store before any daemon runs. `this` is the repository
/// the process's cwd is in.
pub(crate) fn listen_offline(
    cfg: &Config,
    store: &letibot_tokencore::store::Store,
    words: &[String],
) -> Result<i32, String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| cfg.workspace.clone());
    let config = crate::leticode_config::LeticodeConfig::discover(&cfg.workspace)
        .map(|p| {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                &p,
                crate::leticode_config::Level::Project,
            );
            for w in &loaded.warnings {
                eprintln!("  {w}");
            }
            loaded.config
        })
        .unwrap_or_default();
    let config = config.queue_mute();
    let (lines, ok) = if words.is_empty() {
        (
            crate::mergequeue::listen::show(store, &cfg.workspace, config),
            true,
        )
    } else {
        let this = crate::mergequeue::listen::this_repo(&cwd);
        crate::mergequeue::listen::run(store, &cfg.workspace, config, words, this.as_deref())
    };
    for l in &lines {
        if ok {
            println!("{l}");
        } else {
            eprintln!("{l}");
        }
    }
    Ok(if ok { 0 } else { 2 })
}

/// The project key a session's own index row records (`session.project`), or `None` when the row
/// has none. The index is `shared.db`, so this is answerable before any project file is chosen.
fn recorded_project(at: &crate::config::StoreAt, session: &str) -> Option<String> {
    let crate::config::StoreAt::Set { .. } = at else {
        return None;
    };
    let index = at.open_existing().ok()?;
    let key: Option<String> = index
        .connection_of("session")
        .query_row(
            "SELECT project FROM session WHERE id = ?1",
            [session],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    key.filter(|k| !k.is_empty())
}

/// Where this session's tools last ran, or this box for a session with no record. A record that
/// cannot be honoured is refused: the tools would run in another tree.
fn recorded_placement(cfg: &Config) -> Result<letibot_tools::builtins::task::Placement, String> {
    use letibot_tools::builtins::task::Placement;
    // A room coordinator's session has no row, and a store that will not open says so itself.
    if cfg.room {
        return Ok(Placement::Host);
    }
    let Some(store) = cfg.store_at().and_then(|at| at.open_existing().ok()) else {
        return Ok(Placement::Host);
    };
    let id = &cfg.session_id;
    let here = "`--where host` reopens it with its tools on this box";
    let Some(recorded) = store
        .session_placement(id)
        .map_err(|e| format!("reading where {id} ran: {e}. {here}"))?
    else {
        return Ok(Placement::Host);
    };
    let placement = Placement::parse(&recorded).map_err(|e| {
        format!("{id} is recorded at a placement this build cannot read: {e}. {here}")
    })?;
    if let Some(name) = placement.host() {
        let hosts = letibot_tools::remote::Hosts::load();
        if hosts.get(name).is_none() {
            return Err(format!(
                "{id} last ran at `{recorded}`: {}. {here}",
                hosts.refusal(name)
            ));
        }
    }
    if placement != Placement::Host {
        eprintln!("  {id} last ran at `{recorded}`, so its tools run there again");
    }
    Ok(placement)
}

/// The store a question about `session` reads: a split set opened with the key its own index row
/// records (`session.project`), or the store as configured when there is nothing to switch to.
fn session_project(at: &crate::config::StoreAt, session: &str) -> Option<crate::config::StoreAt> {
    let crate::config::StoreAt::Set { dir, .. } = at else {
        return None;
    };
    Some(crate::config::StoreAt::Set {
        dir: dir.clone(),
        key: recorded_project(at, session)?,
    })
}

/// The project key the newest index row of `folder` records (`session.project`), or `None` when no
/// row of that folder names one. The index is `shared.db`, so this is answerable before any project
/// file is chosen - and it is the record of where the folder's rows were actually written.
fn recorded_folder_project(
    at: &crate::config::StoreAt,
    folder: &std::path::Path,
) -> Option<String> {
    let crate::config::StoreAt::Set { .. } = at else {
        return None;
    };
    let index = at.open_existing().ok()?;
    // Compare canonical folders so a migrated row's symlink spelling still names its project.
    let want = canonical_workspace(folder);
    let conn = index.connection_of("session");
    let mut st = conn
        .prepare(
            "SELECT workspace_root, project FROM session WHERE project IS NOT NULL \
             AND project <> '' ORDER BY created_at DESC",
        )
        .ok()?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .ok()?;
    for row in rows.flatten() {
        if canonical_workspace(std::path::Path::new(&row.0)) == want {
            return Some(row.1);
        }
    }
    None
}

/// The project file a resumed session opens: the key its index row records, not the hash of the
/// folder it lives in (a seat's daemon records the key of the folder IT served, and a folder inside a
/// repository hashes to itself). A session with no row opens the folder's hash; `--project` wins.
fn follow_the_session(cfg: &mut Config, project_given: bool) {
    // A room coordinator serves no project at all, and its own session has no row.
    if cfg.room {
        return;
    }
    let Some(at) = cfg.store_at() else {
        return;
    };
    // A store that cannot be read at all answers nothing here: it says so itself when the daemon
    // opens it, and this door must not turn a fresh box into a refusal.
    let Some(key) = recorded_project(&at, &cfg.session_id) else {
        follow_the_folder(cfg, &at, project_given);
        return;
    };
    let folder = cfg.store_key();
    if key == folder {
        return;
    }
    if project_given {
        eprintln!(
            "  {} records project {key} and --project named {folder}, so {folder} is the file \
             opened — drop the flag to follow the session",
            cfg.session_id
        );
        return;
    }
    eprintln!(
        "  {} is recorded in project {key} and this folder hashes to {folder}, so its own project \
         file is the one opened",
        cfg.session_id
    );
    cfg.store_key = Some(key);
}

/// A NEW session's project file: the folder's own, unless the folder already has rows in another
/// one. A bridge spawns a daemon without a `cd`, so older rows may sit under the key of the folder
/// the bridge stood in; the folder's own sessions record where its rows are, and the newest row
/// that names a key wins. A folder with no rows of its own, or whose recorded file is gone, keeps
/// the folder's hash, and `--project` overrides both.
fn follow_the_folder(cfg: &mut Config, at: &crate::config::StoreAt, project_given: bool) {
    if project_given {
        return;
    }
    let crate::config::StoreAt::Set { dir, key } = at else {
        return;
    };
    let file = |k: &str| {
        dir.join(letibot_tokencore::store::split::PROJECTS_DIR)
            .join(format!("{k}.db"))
    };
    // The folder's own file is the answer while it is there: nothing has been recorded elsewhere
    // that this start would be re-deciding.
    if file(key).is_file() {
        return;
    }
    let Some(recorded) = recorded_folder_project(at, &cfg.workspace) else {
        return;
    };
    if recorded == *key || !file(&recorded).is_file() {
        return;
    }
    eprintln!(
        "  this folder's sessions are recorded in project {recorded} and it hashes to {key}, so \
         {recorded} is the file opened — `--project {key}` starts a new one"
    );
    cfg.store_key = Some(recorded);
}

/// The answers a query's own flags carry: what shape to print, whose rows count, and how many.
///
/// One value rather than five parameters, because `run_query` is the door every `--list-sessions`,
/// `--find-session` and `--show-session` walks through and a sixth flag should be a field and not
/// an argument nobody can read at the call site.
#[derive(Clone, Copy)]
struct QueryAsk {
    tsv: bool,
    list_all: bool,
    show_archived: letibot_tokencore::store::Archived,
    any_origin: bool,
    limit: usize,
    yes: bool,
}

fn run_query(
    cfg: &Config,
    q: Query,
    scope: Option<&std::path::Path>,
    ask: QueryAsk,
) -> Result<i32, String> {
    let QueryAsk {
        tsv,
        yes,
        list_all,
        show_archived,
        any_origin,
        limit,
    } = ask;
    // The three Claude Code verbs that need no store of ours, answered before `--store` is
    // required - so `--list-claude` works on a box whose daemon has never started, and
    // `--note`/`--revert` act on a file rather than on a session. Package H.
    match &q {
        Query::ListClaude => return list_claude(tsv),
        Query::ListCodex => return list_codex(tsv),
        Query::Providers => return list_providers(cfg.providers_file.as_deref()),
        Query::Note { transcript, text } => return append_note(transcript, text),
        Query::Revert { transcript, backup } => return revert_transcript(transcript, backup),
        Query::Foreign(word) => return find_foreign(cfg, word),
        Query::Forget(word) => return forget_foreign(cfg, word, yes),
        _ => {}
    }
    // `--note-continued` needs the store - it composes the line out of the session's own
    // row - so it is answered below, with `--handover`, once `--store` is known.
    let at = cfg
        .store_at()
        .ok_or("no --store, and a question about stored sessions needs one")?;
    // A query that names ONE session reads that session's project file, whose key the shared index
    // records - not this folder's, which for a verb run from elsewhere is another file entirely.
    let at = match &q {
        Query::Handover { session, .. }
        | Query::HandoverCodex { session, .. }
        | Query::NoteContinued { session, .. } => session_project(&at, session).unwrap_or(at),
        Query::Delete(id) | Query::Show(id) => session_project(&at, id).unwrap_or(at),
        _ => at,
    };
    // The verbs below read one file's rows: a replay and a measurement want the history, which a
    // split set keeps in the project file - a single-file store answers its own path.
    let path = at.path("transcript");
    let path = &path;
    let store = at
        .open_existing()
        .map_err(|e| format!("opening {}: {e}", at.display()))?;
    // What `--show-session` can say that the row's own file cannot: the project key the shared index
    // records for it. A folder inside a repository records the REPOSITORY's key, not its own hash.
    let project = match &q {
        Query::Show(id) => recorded_project(&at, id),
        _ => None,
    };

    match q {
        // Answered above, before the store was asked for. Here only because a `match` must be
        // exhaustive
        Query::ListClaude
        | Query::ListCodex
        | Query::Providers
        | Query::Note { .. }
        | Query::Revert { .. }
        | Query::Foreign(_)
        | Query::Forget(_) => Ok(0),
        // This session's conversation, as a transcript Claude Code can resume, plus a
        // Markdown copy (Package H). The rows come from the store, which is the only place
        // a finished conversation exists whole.
        Query::Handover { session, to } => handover(store, &session, &to),
        // The same trip to Codex: a rollout `codex resume <uuid>` opens, and the Markdown copy.
        Query::HandoverCodex { session, to } => handover_codex(store, &session, &to),
        // The lighter shape the operator chose: a composed line on the ORIGINAL
        // transcript, and the Markdown handover beside it.
        Query::NoteContinued {
            session,
            transcript,
            dir,
        } => note_continued(store, &session, &transcript, dir.as_deref()),
        // Re-render a prefix that was stored without its tokens. A `/reseat` fork wrote its
        // new prefix row with an empty token list and a zero `h_init`, so every transcript opened
        // on it verifies as a broken chain at row 0 and refuses to resume - with the
        Query::RepairPrefixes => {
            let empty: Vec<(String, String, String, String)> = store
                .connection_of("stable_prefix")
                .prepare("SELECT id, system, tools_json, dialect_sha FROM stable_prefix WHERE n_tokens = 0")
                .and_then(|mut st| {
                    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                        .and_then(|rows| rows.collect())
                })
                .map_err(|e| e.to_string())?;
            if empty.is_empty() {
                println!("every stored prefix has its tokens; nothing to repair.");
                return Ok(0);
            }
            let parts = Parts::load(cfg).map_err(|e| e.to_string())?;
            let engine = crate::harness::engine_for(&parts, cfg).map_err(|e| e.to_string())?;
            let mut fixed = 0;
            for (id, system, tools_json, dialect_sha) in empty {
                let tools: Vec<String> =
                    serde_json::from_str(&tools_json).map_err(|e| e.to_string())?;
                let prefix = letibot_dialect::StablePrefix {
                    system,
                    tools_json: tools,
                };
                let opened = engine
                    .open(&format!("repair-{id}"), &prefix)
                    .map_err(|e| format!("re-rendering {id}: {e}"))?;
                let rec = letibot_tokencore::store::StablePrefixRecord {
                    // The id hashes this too, so the stored one is what makes the
                    // recomputed row the SAME row rather than a new prefix.
                    dialect_sha,
                    system: prefix.system.clone(),
                    tools_json: prefix.tools_json.clone(),
                    tokens: opened.ledger.prefix_tokens().to_vec(),
                    h_init: opened.ledger.h_init(),
                    vocab_source: parts.vocab.source().to_string(),
                    effort: cfg.effort.clone(),
                };
                // Content-addressed: the id is the hash of the system text and the
                // schemas, so this is the same row and the write fills it in.
                let wrote = store.put_stable_prefix(&rec).map_err(|e| e.to_string())?;
                if wrote != id {
                    println!(
                        "  {id}: re-rendered to a DIFFERENT prefix ({wrote}) — not the \
                         same prompt, so the row was left alone"
                    );
                    continue;
                }
                println!("  {id}: {} tokens", rec.tokens.len());
                fixed += 1;
            }
            println!("repaired {fixed} prefix row(s); the transcripts on them resume again.");
            Ok(0)
        }
        Query::ShowBrief => {
            drop(store);
            let r = crate::calibrate::replay(cfg, path, limit)?;
            let pick = r
                .rows
                .iter()
                .find(|x| !x.guard_allowed && x.operator_admitted && x.brief.is_some())
                .or_else(|| r.rows.iter().find(|x| x.brief.is_some()));
            match pick {
                Some(row) => {
                    println!(
                        "a call YOU allowed and the guard would not, and everything it \
                         had to go on:\n\n  verdict: {}\n\n{}",
                        row.guard_said,
                        row.brief.as_deref().unwrap_or("")
                    );
                }
                None => println!("no row was replayed with a brief to show."),
            }
            Ok(0)
        }
        Query::Compare => {
            drop(store);
            println!(
                "replaying the same operator-answered calls under each brief, so a \
                 difference belongs to one change.\n"
            );
            println!(
                "  {:<46} {:>7} {:>7} {:>13}",
                "arm", "agreed", "asks", "FALSE ALLOWS"
            );
            // One snapshot, every arm. The store is live.
            let rows = crate::calibrate::rows_to_replay(path, limit)?;
            for arm in crate::calibrate::ARMS {
                let r = crate::calibrate::replay_rows(cfg, path, rows.clone(), *arm)?;
                let agreed = r.rows.iter().filter(|x| x.is_saved_prompt()).count();
                let bad = r.rows.iter().filter(|x| x.is_false_allow()).count();
                let asks = r
                    .rows
                    .iter()
                    .filter(|x| !x.guard_allowed && x.operator_admitted)
                    .count();
                println!("  {:<46} {agreed:>7} {asks:>7} {bad:>13}", arm.name);
            }
            println!(
                "\nagreed: prompts this arm would have saved you. asks: times it would \
                 still have come to you. FALSE ALLOWS: times it would have admitted \
                 what you refused — the only column that is a fault, and the one a \
                 wording change must not raise."
            );
            Ok(0)
        }
        Query::ShadowArm { model } => {
            println!(
                "replaying the same operator-answered calls through the shadow's permission \
                 ask, twice: the old question in one prompt, and automode's block question.\n"
            );
            // One snapshot, both arms: the store is live, and two arms that read it separately
            // would not be describing the same calls. It is the store AS THE DAEMON OPENS IT - a
            // `--store` directory with a `--project` key is the split set - because a row's
            // session is in `shared.db` and its adjudications are in `projects/<key>.db`, and a
            // single-file open found no session for any row.
            let rows = crate::calibrate::rows_from(&store, limit)?;
            println!("  {} answered call(s) in the sample\n", rows.len());
            for arm in crate::calibrate::shadow::ARMS {
                let r = crate::calibrate::shadow::replay(cfg, &store, rows.clone(), &model, *arm)?;
                print!("{}", r.render());
                println!();
            }
            println!(
                "a smaller ask is an improvement only if FALSE ALLOWS does not rise and \
                 agreement does not fall: a prompt a model skims is a prompt it answers with \
                 an empty string, and that is a void, not an ask."
            );
            drop(store);
            Ok(0)
        }
        Query::Etalon(file) => {
            drop(store);
            // The transcripts' commands ran under a fixed shell - Claude Code's, opencode's, letibot's
            // own - so layer A reads them as it reads a live leticode session, with the shell
            // declared.
            let env = crate::harness::surroundings_for(cfg)
                .with_pinned_shell("the etalon: the harness that recorded it ran a fixed shell");
            let r = crate::etalon::report(&file, &env, 1_000_000)?;
            print!("{}", r.render());
            Ok(0)
        }
        Query::EtalonOracle(file) => {
            drop(store);
            // The best arm `--compare` found: the fullest brief, the verdict question.
            let arm = crate::calibrate::ARMS
                .iter()
                .find(|a| {
                    a.claim && a.examples && matches!(a.question, crate::oracle::Question::Verdict)
                })
                .copied()
                .ok_or("no claim arm in ARMS")?;
            let o = crate::etalon_oracle::measure(cfg, path, &file, arm, 100_000)?;
            print!("{}", crate::etalon_oracle::render(&o, &arm));
            Ok(0)
        }
        Query::EtalonMap(file, out) => {
            drop(store);
            let env = crate::harness::surroundings_for(cfg)
                .with_pinned_shell("the etalon: the harness that recorded it ran a fixed shell");
            let t = std::time::Instant::now();
            let map = crate::etalon_map::build(&file, &env, 1_000_000, 4000)?;
            let json = serde_json::to_string(&map).map_err(|e| e.to_string())?;
            std::fs::write(&out, json).map_err(|e| format!("{}: {e}", out.display()))?;
            eprintln!(
                "etalon map: {} rows, {} commands, {} unique shapes, {}x{} cells, {} epochs, {:.1}s → {}",
                map.rows,
                map.commands,
                map.unique_shapes,
                map.side,
                map.side,
                map.epochs,
                t.elapsed().as_secs_f64(),
                out.display()
            );
            Ok(0)
        }
        Query::Backfill { write } => {
            // Same reason as the replay below: the backfill opens the store by path, which answers
            // this same connection.
            drop(store);
            let mut report = crate::backfill::plan(path)?;
            if write {
                crate::backfill::apply(path, &mut report)?;
            }
            print!("{}", report.render());
            Ok(0)
        }
        Query::Calibrate { write } => {
            // The store handle above is dropped before the replay opens the same file: both are
            // the process's one connection, so the drop gives back a handle and not a descriptor.
            drop(store);
            let report = crate::calibrate::replay(cfg, path, limit)?;
            print!("{}", report.render());
            match (write, report.earned_scope()) {
                (true, Some(scope)) => {
                    let file = crate::calibrate::write_calibration(cfg, &scope)?;
                    println!(
                        "\nrecorded in {} — from the next daemon start the guard may \
                         answer about this much, and the banner cites the numbers \
                         above when it says why. Delete the file to undo it; whatever \
                         `[gatekeeper]` sets in providers.toml still applies either \
                         way, and this only ever adds to it.",
                        file.display()
                    );
                }
                (true, None) => println!(
                    "\nnothing recorded: no intent reached {} rows with zero false \
                     allows, so there is no scope this evidence supports.",
                    crate::calibrate::MIN_ROWS
                ),
                (false, _) => println!(
                    "\n(a dry run — `--calibrate-write` records the scope above so the \
                     daemon reads it at startup)"
                ),
            }
            Ok(0)
        }
        Query::Rename(id, title) => {
            store.rename_unique(&id, &title).map_err(|e| match e {
                letibot_tokencore::store::StoreError::NotFound(_) => {
                    no_such_session(format!("no such session: {id}"))
                }
                e => format!("renaming {id}: {e}"),
            })?;
            if title.is_empty() {
                println!("{id} has no name now");
            } else {
                println!("{id} is now {title:?}");
            }
            // A daemon holding this session has its own copy of the name in the registry and will not
            // see this write. Said rather than papered over: the rename is durable and the running
            // head's header is stale, which is a different thing from the rename not having happened.
            eprintln!(
                "note: a running daemon keeps its own copy of the name. Use /rename in \
                 the head to change it live."
            );
            Ok(0)
        }
        Query::Listen(words) => listen_offline(cfg, &store, &words),
        Query::Delete(id) => match store.delete_empty_session(&id) {
            Ok(()) => {
                println!("{id} deleted");
                // A deleted session is the one `DOWN`: every ask of it ends and every ask it made
                // is withdrawn, so nobody is left nagged by a board that no longer exists. The
                // room is told after the row is gone, and a box with no coordinator has no ask.
                match crate::room::link::retire(&id) {
                    Ok(said) => println!("the room was told: {said}"),
                    Err(why) if crate::room::socket_exists() => eprintln!(
                        "note: the room was not told `{id}` is gone ({why}), so asks about it stay \
                         open until one side's grace escalates"
                    ),
                    Err(_) => {}
                }
                Ok(0)
            }
            Err(letibot_tokencore::store::StoreError::NotFound(_)) => {
                Err(no_such_session(format!("no such session: {id}")))
            }
            Err(e) => Err(e.to_string()),
        },
        // Out of sight, and kept: the row and the history stay, so `--session ID` still opens it.
        Query::Archive { id, reason } => {
            store
                .set_archived(&id, true, Some(&reason))
                .map_err(|e| match e {
                    letibot_tokencore::store::StoreError::NotFound(_) => {
                        no_such_session(format!("no such session: {id}"))
                    }
                    e => format!("archiving {id}: {e}"),
                })?;
            println!(
                "{id} archived{} — `session list` leaves it out now, `session list --archived` \
                 lists it, and `--session {id}` opens it and puts it back",
                match reason.trim() {
                    "" => String::new(),
                    words => format!(": {words}"),
                }
            );
            // Said rather than papered over, for `--rename`'s reason: the row is durable and a
            // running daemon is still holding the session it read from that row.
            eprintln!(
                "note: a running daemon does not read this row again. Archiving a session it \
                 holds takes the daemon's own frame: /archive in a head, or `leticode_archive`."
            );
            Ok(0)
        }
        Query::Unarchive(id) => {
            let renamed = store.set_archived(&id, false, None).map_err(|e| match e {
                letibot_tokencore::store::StoreError::NotFound(_) => {
                    no_such_session(format!("no such session: {id}"))
                }
                e => format!("unarchiving {id}: {e}"),
            })?;
            match renamed {
                None => println!("{id} is in the list again"),
                // The name it had is a live session's now: the row comes back under the counter,
                // and saying which name is the difference between that and a silent rename.
                Some(name) => println!(
                    "{id} is in the list again as {name:?} — the name it had belongs to a live \
                     session now"
                ),
            }
            Ok(0)
        }
        Query::Show(id) => {
            let s = store
                .session(&id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| no_such_session(format!("no such session: {id}")))?;
            print!("{}", show_session(&s, now_ms(), project.as_deref()));
            // The two facts a START needs to reopen a package as the package it was: which seat
            // started it (`--parent-seat` again), and whether it may come back at all. Both are
            // the row's, and neither is guessable from the folder: `--parent-seat` lives in the
            // daemon's command line and dies with that daemon.
            let seat = store.session_starter(&id).map_err(|e| e.to_string())?;
            if let Some(seat) = &seat {
                println!("{:<10}{seat}", "parent_seat");
                if let Some(why) = reopen_refusal(&store, &s).map_err(|e| e.to_string())? {
                    println!("{:<10}no {why}", "reopen");
                }
            }
            Ok(0)
        }
        Query::Resolve(name) => {
            let id = resolve_session_name(&scoped(&store, scope)?, &name, scope)?;
            println!("{id}");
            Ok(0)
        }
        Query::Find(name) => {
            let Some(here) = scope else {
                return Err("--find-session needs --scope: the folder searched first".into());
            };
            let all = store.list_sessions().map_err(|e| e.to_string())?;
            match find_session(&all, &name, here)? {
                Found::Here(id) => println!("here\t{id}"),
                Found::Offer { kind, rows } => {
                    let now = now_ms();
                    for s in rows {
                        // Tabs in a title would shift the columns the launcher cuts.
                        let title = s.title.replace('\t', " ");
                        println!(
                            "{kind}\t{}\t{title}\t{}\t{}",
                            s.id,
                            s.folder,
                            age(now - s.last_activity_ms)
                        );
                    }
                }
            }
            Ok(0)
        }
        Query::Latest => {
            // `--any-origin` is the launcher's question: the folder's own conversation, whether a
            // person or a bridge's seat opened it. Without it this is the operator's own, strictly.
            let latest = match any_origin {
                true => newest_in_folder(scoped(&store, scope)?, scope),
                false => newest_conversation(scoped(&store, scope)?, scope),
            };
            // What the pick walked past is said, not silently dropped: it says which conversation
            // the next thing typed lands in. Routine, so it waits for `letibot -v`.
            let verbose = std::env::var_os("LETIBOT_VERBOSE").is_some_and(|v| !v.is_empty());
            if verbose && latest.hidden > 0 {
                eprintln!(
                    "skipped {} session(s) that are not conversations: a task child and the \
                     merge queue's reviewer are sessions, and neither is a conversation to \
                     continue",
                    latest.hidden
                );
            }
            if verbose && latest.empty > 0 {
                eprintln!(
                    "skipped {} session(s) with no rows: nothing was ever said in them",
                    latest.empty
                );
            }

            match &latest.pick {
                // Printed on stdout alone, so `$(harnessd --latest-session)` is the
                // id and nothing else. Which one it picked, and why, goes to stderr -
                // where the launcher can echo it and a pipeline ignores it.
                Some(s) => {
                    println!("{}", s.id);
                    eprintln!(
                        "{} — {} · {} row(s) · {}",
                        s.id,
                        s.title.clone().unwrap_or_else(|| "(unnamed)".into()),
                        s.items,
                        s.workspace_root
                    );
                    Ok(0)
                }
                None => {
                    eprintln!("{}", nothing_to_continue(&latest, scope));
                    Ok(1)
                }
            }
        }
        Query::List => {
            // The listing is grouped, the operator's sessions apart from automatic ones. A session
            // put out of sight is not listed: `--archived` adds those, `--archived-only` lists them alone.
            let all = scoped_archived(&store, scope, show_archived)?;
            if tsv {
                // TSV is a data format and it does not change. Five fields, tab-separated, one
                // conversation per line: that is what a script cuts, and a sixth column, a header or
                // a truncation would break every reader for a fact a reader can compute. The width,
                // the caps and the folder blocks below are the SCREEN's, and none of them reach here.
                for s in all.iter().filter(|s| is_conversation(s)) {
                    println!("{}", tsv_line(s));
                }
                return Ok(0);
            }
            if all.is_empty() {
                println!(
                    "{}{}",
                    match show_archived {
                        letibot_tokencore::store::Archived::Yes => "no archived sessions",
                        _ => "no sessions",
                    },
                    scope
                        .map(|p| format!(" under {}", p.display()))
                        .unwrap_or_default()
                );
                return Ok(0);
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            // The plain list is the conversations this folder's person can pick from: this
            // folder first, then one block per other folder. `--all` is the census, grouped by
            // what each session is.
            let cols = listing_cols();
            // The marks are the one fact only a running daemon knows, and the palette is the one
            // fact only the terminal knows. Both are asked once, here, and the drawing itself is
            // pure (`crate::listing`).
            let marks = crate::listing::marks();
            let lines = match list_all {
                true => crate::listing::census(&all, cols, now, &marks),
                false => {
                    crate::listing::plain(&all, scope.unwrap_or(&cfg.workspace), cols, now, &marks)
                }
            };
            print!(
                "{}",
                crate::listing::paint(&lines, crate::listing::palette())
            );
            Ok(0)
        }
    }
}

/// The name a listing row leads with: the session's own, or its id when nobody named it.
pub(crate) fn list_label(s: &StoredSession) -> String {
    match s.title.as_deref() {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => s.id.clone(),
    }
}

/// The width a listing falls back to with no terminal and no `COLUMNS`: a listing read in a log
/// wraps exactly as one on a screen does, and a log is read at 120 columns.
const LISTING_COLS: usize = 120;
/// The narrowest terminal a listing believes: below this `COLUMNS` is a stray export, not a width.
const MIN_LISTING_COLS: usize = 40;

/// One session in the TSV form: the five fields a script cuts. A data format and not a screen, so
/// the listing's own rules - the empty-row filter above all - never reach it.
fn tsv_line(s: &StoredSession) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        s.id,
        s.title.clone().unwrap_or_default(),
        s.workspace_root,
        s.items,
        s.last_activity_ms
    )
}

/// The width a listing may use: `COLUMNS`, else the terminal's, else [`LISTING_COLS`].
fn listing_cols() -> usize {
    let said = std::env::var_os("COLUMNS")
        .and_then(|v| v.to_str().and_then(|s| s.trim().parse::<usize>().ok()));
    if let Some(n) = said
        && n >= MIN_LISTING_COLS
    {
        return n;
    }
    term_cols_or(LISTING_COLS)
}

/// Every stored session, optionally only those rooted at `scope` - a path prefix, so a session in
/// `~/Projects/rano/crates` belongs to `~/Projects/rano`. Archived sessions are left out
/// ([`scoped_archived`]).
fn scoped(
    store: &letibot_tokencore::store::Store,
    scope: Option<&std::path::Path>,
) -> Result<Vec<letibot_tokencore::store::StoredSession>, String> {
    scoped_archived(store, scope, letibot_tokencore::store::Archived::No)
}

/// [`scoped`] with the archive filter said out loud: the listing's `--archived` and
/// `--archived-only` reach it, and every other store query takes `scoped`.
fn scoped_archived(
    store: &letibot_tokencore::store::Store,
    scope: Option<&std::path::Path>,
    archived: letibot_tokencore::store::Archived,
) -> Result<Vec<letibot_tokencore::store::StoredSession>, String> {
    let all = store
        .list_sessions_archived(archived)
        .map_err(|e| e.to_string())?;
    let Some(root) = scope else { return Ok(all) };
    // The empty path is refused at the flag, and refused again here: `starts_with("")` is true
    // for every path, so a scope that reached this function empty would widen the query to the
    // whole box while looking like it had narrowed it.
    if root.as_os_str().is_empty() {
        return Err(
            "a store query was scoped to the empty path, which matches every \
                    session on this box rather than none. Nothing was searched."
                .into(),
        );
    }
    // One folder has many spellings - a symlink, a migrated row's Mac path - so both sides
    // are canonicalized before the prefix test; otherwise a symlinked workspace matches nothing.
    let root = canonical_workspace(root);
    Ok(all
        .into_iter()
        .filter(|s| session_workspace_canon(s).starts_with(&root))
        .collect())
}

/// The session a name means in this project, by the same rule the launcher's `-r` uses: an id as
/// typed, else the exact name (case-insensitive) or its slug. A prefix and an archived session are
/// refused with the candidates rather than opened - a name that only starts like a session's is a
/// question, and the answer decides which conversation a turn lands in.
fn resolve_session_name(
    all: &[letibot_tokencore::store::StoredSession],
    name: &str,
    scope: Option<&std::path::Path>,
) -> Result<String, String> {
    if let Some(s) = all.iter().find(|s| s.id == name) {
        return Ok(s.id.clone());
    }
    let named: Vec<_> = all.iter().filter(|s| is_conversation(s)).cloned().collect();
    match letibot_tokencore::store::meaning_of(&named, name) {
        Meaning::One(one) => Ok(one.id),
        Meaning::Ambiguous(rows) => Err(ambiguous(name, &rows)),
        Meaning::Prefixes(rows) => Err(offer("begin with it", name, &rows)),
        Meaning::Archived(rows) => Err(offer("is archived", name, &rows)),
        Meaning::Nothing => Err(no_name(name, scope, &named)),
    }
}

/// Candidates a name could mean, as the sentence a caller with no screen to ask on is owed.
fn offer(what: &str, name: &str, rows: &[letibot_tokencore::store::Named]) -> String {
    format!(
        "no session is named {name:?}; {} {what}: {}. Use the id{}",
        rows.len(),
        rows.iter()
            .map(|r| format!("{} {:?}", r.id, r.title))
            .collect::<Vec<_>>()
            .join(", "),
        if what == "is archived" {
            " and it comes back into the list"
        } else {
            ", or a longer name"
        }
    )
}

/// Where a name was found, which decides what the launcher may do with it: open it, or ask.
#[derive(Debug)]
enum Found {
    /// One live session of this folder: opened without a question.
    Here(String),
    /// Candidates the name could mean. OFFERED, never taken - `prefix` and `archived` are the
    /// words the launcher prints, and `there` is a row in another folder.
    Offer {
        kind: &'static str,
        rows: Vec<letibot_tokencore::store::Named>,
    },
}

/// A name under `here` first; only when nothing there matches, the operator's own top-level
/// sessions in every folder - never queue, package or subagent rows. "Here" is this folder or one
/// of its worktrees, not any folder below it: from `~` that would be every session there is.
fn canonical_workspace(path: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(letibot_tokencore::store::canonical_folder(
        &path.to_string_lossy(),
    ))
}

/// The folder a stored session belongs to, canonicalized on read: a row migrated from another
/// machine carries that machine's spelling of one folder.
fn session_workspace_canon(s: &letibot_tokencore::store::StoredSession) -> std::path::PathBuf {
    let raw = s
        .workspace_canon
        .as_deref()
        .filter(|c| !c.is_empty())
        .unwrap_or(&s.workspace_root);
    canonical_workspace(std::path::Path::new(raw))
}

fn same_folder(ws: &std::path::Path, here: &std::path::Path) -> bool {
    let ws = canonical_workspace(ws);
    let here = canonical_workspace(here);
    ws == here
        || ws.starts_with(here.join("worktrees"))
        || ws.starts_with(here.join(".claude/worktrees"))
}

/// The row an ID named, as the one row to offer. `Named::of` answers `None` for an unnamed
/// session, which is right for a NAME and wrong for an ID: an id names exactly one session however
/// it is titled, so an untitled one is named by its id. (The launcher reads these rows as TABS, and
/// a tab-separated empty field cannot survive that read - so the title is never empty here.)
fn named_by_id(s: &letibot_tokencore::store::StoredSession) -> letibot_tokencore::store::Named {
    let title = s
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| s.id.clone());
    letibot_tokencore::store::Named {
        id: s.id.clone(),
        title,
        folder: session_workspace_canon(s).to_string_lossy().into_owned(),
        archived: s.archived_ms.is_some(),
        created_ms: s.created_ms,
        last_activity_ms: s.last_activity_ms,
    }
}

/// What a typed name means for `--continue`/`-r`, by the store's ONE rule
/// ([`letibot_tokencore::store::meaning_of`]): an exact live name of this folder is opened; a prefix,
/// an archived session or a session of another folder is OFFERED. An id skips the NAME search and
/// still answers its FOLDER - a daemon started for a folder that merely contains it refuses it.
fn find_session(
    all: &[letibot_tokencore::store::StoredSession],
    name: &str,
    here: &std::path::Path,
) -> Result<Found, String> {
    let canon = letibot_tokencore::store::canonical_folder(&here.to_string_lossy());
    let here_path = std::path::Path::new(&canon);
    if let Some(s) = all.iter().find(|s| s.id == name) {
        if same_folder(&session_workspace_canon(s), here_path) {
            return Ok(Found::Here(s.id.clone()));
        }
        return Ok(Found::Offer {
            kind: "there",
            rows: vec![named_by_id(s)],
        });
    }
    let local: Vec<_> = all
        .iter()
        .filter(|s| is_conversation(s))
        .filter(|s| same_folder(&session_workspace_canon(s), here_path))
        .cloned()
        .collect();
    match letibot_tokencore::store::meaning_of(&local, name) {
        Meaning::One(one) => return Ok(Found::Here(one.id)),
        Meaning::Ambiguous(rows) => return Err(ambiguous(name, &rows)),
        Meaning::Prefixes(rows) => {
            return Ok(Found::Offer {
                kind: "prefix",
                rows,
            });
        }
        Meaning::Archived(rows) => {
            return Ok(Found::Offer {
                kind: "archived",
                rows,
            });
        }
        Meaning::Nothing => {}
    }
    let anywhere: Vec<_> = all
        .iter()
        .filter(|s| is_conversation(s) && is_operators(s))
        .cloned()
        .collect();
    match letibot_tokencore::store::meaning_of(&anywhere, name) {
        Meaning::One(one) => Ok(Found::Offer {
            kind: "there",
            rows: vec![one],
        }),
        Meaning::Ambiguous(rows) => Err(ambiguous(name, &rows)),
        Meaning::Prefixes(rows) => Ok(Found::Offer {
            kind: "there",
            rows,
        }),
        Meaning::Archived(rows) => Ok(Found::Offer {
            kind: "archived",
            rows,
        }),
        Meaning::Nothing => Err(no_name(name, Some(here), &local)),
    }
}

/// One name, several live sessions: a store that predates the unique name can still hold this, and
/// a caller that picked one would be picking at random.
fn ambiguous(name: &str, rows: &[letibot_tokencore::store::Named]) -> String {
    format!(
        "{name:?} names {} sessions: {}. Use the id, or a longer name.",
        rows.len(),
        rows.iter()
            .map(|r| format!("{} {:?}", r.id, r.title))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Nothing anywhere answers to it. The names this folder DOES have are the answer a person can act
/// on, so they are printed rather than a bare "no such session".
fn no_name(
    name: &str,
    here: Option<&std::path::Path>,
    local: &[letibot_tokencore::store::StoredSession],
) -> String {
    let now = now_ms();
    let under = here
        .map(|p| format!(" under {}", p.display()))
        .unwrap_or_default();
    let listed: Vec<String> = local
        .iter()
        .filter_map(|s| s.title.as_deref().filter(|t| !t.is_empty()).map(|t| (t, s)))
        .map(|(t, s)| format!("  {t}  {}  {} ago", s.id, age(now - s.last_activity_ms)))
        .collect();
    if listed.is_empty() {
        format!("no session named {name:?}{under}, and none here has a name")
    } else {
        format!(
            "no session named {name:?}{under}. Named sessions:\n{}",
            listed.join("\n")
        )
    }
}

/// Is this row a conversation a person can be brought back to? `--continue` promises to reopen
/// *your conversation*, and a store holds four kinds of row that are sessions without being one:
/// a task child, the queue's reviewer, a one-shot's leftover and a package's own session.
pub(crate) fn is_conversation(s: &StoredSession) -> bool {
    // The queue's own session is known by its id, which never changes: its seat is a default one
    // and its title may be re-worded, so neither can tell it from the operator's conversation.
    s.parent_session_id.is_none()
        && !letibot_sessionlog::is_gatekeeper_session(&s.id)
        && !matches!(
            s.origin.as_deref(),
            Some("queue" | "package" | "one_shot" | "shadow")
        )
        && s.role.as_deref() != Some(letibot_sessionlog::SHADOW_SEAT)
        && s.role.as_deref() != Some(crate::config::Seat::Gatekeeper.as_str())
        && !s
            .title
            .as_deref()
            .is_some_and(|t| t.starts_with(letibot_sessionlog::GATEKEEPER_TITLE_PREFIX))
        && !is_old_package_row(s)
}

/// How a package's or a reviewer's brief opens. A child's title is the brief's first line
/// (`subagent_title`), and these are the openings a package or a review brief is written with.
const BRIEF_OPENINGS: [&str; 4] = [
    "Package ",         // `Package R19. Read the brief …`
    "Repo ",            // `Repo letibot (Rust), branch agent/x …` - a reviewer's brief
    "You are reviewer", // `You are reviewer 1 of 3`
    "Run `",            // a brief whose first line is the command to run
];

/// A package's or a reviewer's row written before `session.origin` was recorded: the store cannot
/// say what the row is, so its own marks must. Without this a listing offers a finished package's
/// worktree, and its brief, as a conversation to continue - which is most of what made one
/// machine's listing read as noise. `--session ID` and `--sessions --all` still reach such a row.
fn is_old_package_row(s: &StoredSession) -> bool {
    if s.origin.as_deref().is_some_and(|o| !o.is_empty()) {
        return false;
    }
    letibot_tools::lifecycle::is_package_worktree(&s.workspace_root)
        || BRIEF_OPENINGS
            .iter()
            .any(|o| s.title.as_deref().unwrap_or("").starts_with(o))
}

/// One stored row as the grouping rule reads it. The store's row carries both marks, so a reviewer
/// parented on the operator's own conversation - the layout before the queue had a session of its
/// own - is the queue's work and not one of their subagents.
pub(crate) fn group_row(s: &StoredSession) -> letibot_sessionlog::GroupRow<'_> {
    letibot_sessionlog::GroupRow {
        id: &s.id,
        parent: s.parent_session_id.as_deref(),
        origin: s
            .origin
            .as_deref()
            .and_then(letibot_sessionlog::SessionOrigin::parse)
            .unwrap_or_default(),
        role: s.role.as_deref(),
        title: s.title.as_deref().unwrap_or(""),
    }
}

/// Is this row the operator's own top-level session - what `--continue` reopens. A package's,
/// a one-shot's, the queue's and a subagent's are conversations to name, never to continue.
pub(crate) fn is_operators(s: &StoredSession) -> bool {
    letibot_sessionlog::is_operator_top_level(&group_row(s))
}

/// The stored sessions, in the groups a person reads them in - `mine` first, then one
/// entry per automatic kind, each with its members in the store's own order (newest
/// activity first).
pub(crate) fn grouped(
    all: &[StoredSession],
) -> Vec<(letibot_sessionlog::SessionGroup, Vec<&StoredSession>)> {
    let rows: Vec<letibot_sessionlog::GroupRow<'_>> = all.iter().map(group_row).collect();
    let mine = |s: &StoredSession| letibot_sessionlog::group_of(&rows, &s.id);
    let mut out = Vec::new();
    for group in letibot_sessionlog::SessionGroup::ALL {
        let members: Vec<&StoredSession> = all.iter().filter(|s| mine(s) == group).collect();
        out.push((group, members));
    }
    out
}

/// Which rule produced a reading. The two differ only in what they walk past, and the sentence for
/// *nothing to continue* names those kinds - so a pick that never hides a package's row must not
/// say it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    /// [`newest_conversation`]: the operator's own, strictly.
    Conversation,
    /// [`newest_in_folder`]: whatever started it.
    Folder,
}

/// What `--latest-session` resolved to, and what it walked past on the way.
struct Latest {
    /// The conversation to reopen, or `None` - and the three counts below are what tells the
    /// three ways of having none apart.
    pick: Option<letibot_tokencore::store::StoredSession>,
    /// The rule this reading came from, for the sentence that names what was walked past.
    rule: Pick,
    /// Rows in scope before anything was skipped. The difference between *nothing is here* and
    /// *nothing but children is here*, which are two different sentences to a person.
    in_scope: usize,
    /// Rows that are sessions and not conversations: a task child, or the queue's reviewer.
    hidden: usize,
    /// How many of `hidden` have a parent edge. *Nothing but children* is a sentence of its own;
    /// the rest of `hidden` is a one-shot's leftover, the queue's own session or a shadow's record.
    children: usize,
    /// Conversations nobody ever said anything in.
    empty: usize,
}

/// The newest session that is a CONVERSATION - the rule `--continue` implements: of the sessions
/// stored under the scope, take the ones that are conversations ([`is_conversation`]) and have at
/// least one row, and return the newest.
fn newest_conversation(
    all: Vec<letibot_tokencore::store::StoredSession>,
    scope: Option<&std::path::Path>,
) -> Latest {
    latest_by(all, scope, Pick::Conversation, |s| {
        is_conversation(s) && is_operators(s)
    })
}

/// The folder's own conversation, whatever STARTED it - what the launcher's `--continue` reopens.
/// `is_conversation` would also refuse `origin = package`, which a seat records for every
/// `--parent-seat` root. The harness's own work stays out: a child, the queue's session, a
/// reviewer, a one-shot's row.
///
/// The operator's own conversation wins: a seat's root is newer by definition, so it is the pick
/// only when the folder holds no conversation of theirs.
fn newest_in_folder(
    all: Vec<letibot_tokencore::store::StoredSession>,
    scope: Option<&std::path::Path>,
) -> Latest {
    latest_by(all, scope, Pick::Folder, |s| {
        s.parent_session_id.is_none()
            && !letibot_sessionlog::is_daemon_helper(&group_row(s))
            && s.origin.as_deref() != Some("one_shot")
    })
}

/// The pick both rules share: an exact workspace match first, a person's own conversation next,
/// then newest activity, and the counts that tell the three ways of having nothing apart. `keep` is
/// the rule, so the arithmetic and the sentences cannot drift between them.
fn latest_by(
    mut all: Vec<letibot_tokencore::store::StoredSession>,
    scope: Option<&std::path::Path>,
    rule: Pick,
    keep: impl Fn(&letibot_tokencore::store::StoredSession) -> bool,
) -> Latest {
    // A person's own conversation ahead of anything else that qualifies. A stable sort, so the
    // store's newest-first order stands inside each class, and the sort below - the stronger key -
    // is applied last.
    all.sort_by_key(|s| !is_operators(s));
    // An exact workspace match beats a descendant of it. Standing in `~` and asking to
    // continue should not hand back the conversation you were having in `~/Projects/rano`
    // while a `~` conversation exists
    if let Some(root) = scope {
        let root = canonical_workspace(root);
        all.sort_by_key(|s| session_workspace_canon(s) != root);
    }
    let in_scope = all.len();
    let mut hidden = 0usize;
    let mut children = 0usize;
    let mut empty = 0usize;
    let mut rows = Vec::with_capacity(all.len());
    for s in all {
        if !keep(&s) {
            hidden += 1;
            if s.parent_session_id.is_some() {
                children += 1;
            }
        } else if s.items == 0 {
            empty += 1;
        } else {
            rows.push(s);
        }
    }
    Latest {
        pick: rows.into_iter().next(),
        rule,
        in_scope,
        hidden,
        children,
        empty,
    }
}

/// Why there is nothing to continue, as a sentence a person can act on. Three stores
/// produce the same `None` and only one of them means *there is nothing here*, so the
/// answer names which one this is. The remedy matters more than the diagnosis
fn nothing_to_continue(latest: &Latest, scope: Option<&std::path::Path>) -> String {
    let here = scope
        .map(|p| format!(" under {}", p.display()))
        .unwrap_or_default();
    if latest.in_scope == 0 {
        return format!("no stored session{here}");
    }
    if latest.hidden == latest.in_scope && latest.children == latest.in_scope {
        return format!(
            "the {} session(s){here} are all sub-sessions — task children and the merge \
             queue's reviewers — and a sub-session is not a conversation to continue. \
             `letibot` starts a new one here, `letibot session list` lists the conversations on disk, \
             and `--session ID` opens a sub-session by id.",
            latest.in_scope
        );
    }
    if latest.hidden == latest.in_scope {
        // Named rather than counted as sub-sessions: a folder holding a package's own conversation,
        // a finished one-shot or the queue's row is not a folder of children, and saying it is
        // sends the person looking for a subagent that was never there. The folder's own rule keeps
        // a package's row - that is what it is for - so it must not claim to have walked past one.
        let kinds = match latest.rule {
            Pick::Folder => "a one-shot's, the queue's or a shadow's own",
            Pick::Conversation => "a package's, a one-shot's, the queue's or a shadow's own",
        };
        return format!(
            "the {} session(s){here} hold no conversation to reopen: {} sub-session(s) and {} \
             other row(s) that are {kinds}. \
             `letibot` starts a new one here, and `--session ID` opens one by id.",
            latest.in_scope,
            latest.children,
            latest.hidden - latest.children
        );
    }
    format!(
        "every conversation{here} is empty: {} session(s) with no rows, nothing ever said \
         in them. `letibot` starts a new one, and `letibot session list` shows what is on disk.",
        latest.empty
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `session show`: one `key value` line per fact, so a shell can `awk` a field out of it.
/// `project` is the key the SHARED index records, which is the one fact the row's own file cannot
/// hold: it is the file the row is in. The launcher passes it as `--project` when it differs from
/// the folder's own hash, and `-` means this store does not say.
///
/// `provider` is the door the session answers from (`name` or `name/model`), `-` for one that
/// answers on the local server. The launcher reads it before refusing an attach over a model
/// mismatch: a session on a door submits no token ids to that server, so what it serves says
/// nothing about the session.
///
/// Two lines about a REOPEN are printed by the caller and not here, because each needs the store:
/// `parent_seat SEAT` (the seat that started this session, `-` for one no seat started) and
/// `reopen no WHY` when the rules below forbid bringing it back.
pub(crate) fn show_session(
    s: &letibot_tokencore::store::StoredSession,
    now: i64,
    project: Option<&str>,
) -> String {
    let or_dash = |v: Option<&str>| match v {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => "-".to_string(),
    };
    let archived = match s.archived_ms {
        None => "no".to_string(),
        Some(at) => match s.archived_reason.as_deref().map(str::trim) {
            Some(r) if !r.is_empty() => format!("{} ago: {r}", age(now - at)),
            _ => format!("{} ago", age(now - at)),
        },
    };
    let rows = [
        ("id", s.id.clone()),
        ("title", or_dash(s.title.as_deref())),
        ("workspace", s.workspace_root.clone()),
        ("project", or_dash(project)),
        ("model", or_dash(Some(&s.model_id))),
        ("provider", or_dash(s.provider_choice.as_deref())),
        ("role", or_dash(s.role.as_deref())),
        ("origin", or_dash(s.origin.as_deref())),
        ("parent", or_dash(s.parent_session_id.as_deref())),
        ("rows", s.items.to_string()),
        ("created", format!("{} ago", age(now - s.created_ms))),
        ("active", format!("{} ago", age(now - s.last_activity_ms))),
        ("archived", archived),
    ];
    rows.iter().map(|(k, v)| format!("{k:<10}{v}\n")).collect()
}

/// Why a START must not reopen this session, or `None` when it may: the operator's rules for a
/// package a seat started - not closed, not landed, an owner that is live.
///
/// Asked only for a session a SEAT started (`session.starter`). A person's own session has no such
/// rules to obey, and refusing one would take `--continue` away from the conversation it exists
/// for; a row with no owner at all (a session older than the lifecycle rows) obeys nothing either.
pub(crate) fn reopen_refusal(
    store: &letibot_tokencore::store::Store,
    s: &letibot_tokencore::store::StoredSession,
) -> Result<Option<String>, letibot_tokencore::store::StoreError> {
    use letibot_tokencore::store::OwnerState;
    let Some(owner) = store.owner(&s.id)? else {
        return Ok(None);
    };
    if let Some(sha) = owner.landed_sha.as_deref().filter(|s| !s.trim().is_empty()) {
        // The work went in: there is nothing left to carry on, and `task_resume`-style reopening
        // would spend a conversation on a branch that is already the target's.
        return Ok(Some(format!(
            "its branch landed ({})",
            crate::mergequeue::capacity::short(sha)
        )));
    }
    match owner.state {
        OwnerState::Live => Ok(None),
        OwnerState::Closed => Ok(Some(format!(
            "it was closed{}",
            owner
                .closed_why
                .as_deref()
                .filter(|w| !w.trim().is_empty())
                .map(|w| format!(" ({})", w.trim()))
                .unwrap_or_default()
        ))),
        other => Ok(Some(format!("its owner is {}", other.word()))),
    }
}

/// A duration, in the largest unit that is still a small number.
pub(crate) fn age(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    if s < 90 {
        return format!("{s}s");
    }
    let m = s / 60;
    if m < 90 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 48 {
        return format!("{h}h");
    }
    format!("{}d", h / 24)
}

/// The startup disclosures, as something that can be scanned. The content is
/// `Config::disclosures()` unchanged and unabridged. What changes is the shape
fn banner(ds: &[Disclosure], cols: usize) -> Vec<String> {
    let width = cols.clamp(48, 100);
    let indent = 9usize;
    let mut out = vec!["  this session".to_string()];
    for d in ds {
        let state = if d.active { "on " } else { "OFF" };
        if d.state.is_empty() {
            // Configured, and the detail is short. One line.
            out.push(format!("  {state}  {} — {}", d.subject, d.detail));
            continue;
        }
        // A headline that can be read at a glance, then the sentence under it. Not one padded
        // column: `adjudication` is twelve characters and any column wide enough for it wastes a
        // fifth of an eighty-column terminal on every other row.
        out.push(format!("  {state}  {} ({})", d.subject, d.state));
        for line in wrap(&d.detail, width.saturating_sub(indent)) {
            out.push(format!("{:indent$}{line}", ""));
        }
    }
    out
}

/// The banner's two model facts, kept apart - what answers this session's turns and
/// when the daemon also holds a LOCAL binding that is a different thing, the vocabulary its
/// token ids are cut from.
struct BannerModel {
    /// The model that answers: `provider/model` for a metered session, the local alias else.
    answers: String,
    /// Where that name came from - a file level, a flag, the built-in default.
    from: String,
    /// The endpoint an answer's token ids are submitted to.
    endpoint: String,
    /// The daemon's local binding, when a provider answers instead: the vocabulary this session's
    /// turns are not tokenised with, on an endpoint they never reach.
    binding: Option<String>,
}

impl BannerModel {
    fn of(cfg: &crate::config::Config) -> BannerModel {
        BannerModel {
            answers: cfg.prompt_model_name(),
            from: cfg.model_source.describe(),
            endpoint: cfg.endpoint.authority(),
            binding: cfg.provider.is_some().then(|| cfg.model.clone()),
        }
    }

    /// The lines, in the order the operator reads them - the answering model first, always.
    fn lines(&self) -> Vec<String> {
        let Some(binding) = &self.binding else {
            // A local session: one line, and it is both facts at once.
            return vec![format!(
                "  model    {} via {} (/completion, token array) — from {}",
                self.answers, self.endpoint, self.from
            )];
        };
        vec![
            format!("  model    {} — from {}", self.answers, self.from),
            format!(
                "  vocab    {binding} via {} (/completion, token array) — the daemon's local \
                 binding, NOT what answers this session's turns",
                self.endpoint
            ),
        ]
    }
}

/// The banner's `context` line - the window as given and, beside it, the reserve in the
/// SAME units. The reserve was `Config::headroom()`, which is the PLANNING window's: in
/// ledger tokens, scaled by the session's ledger/provider pair.
fn context_line(c: &crate::config::Config) -> String {
    match (c.context_window, c.auto_compact) {
        (Some(w), true) => format!(
            "  context  {w} tokens; compacts automatically with {} left, as one more \
             message so the prefix stays cached",
            c.shown_wall().1
        ),
        (Some(w), false) => format!(
            "  context  {w} tokens; --no-auto-compact, so `/compact` is the only way and \
             the wall is a 500"
        ),
        (None, _) => "  context  UNKNOWN (the endpoint did not say and --context-window was \
                      not given), so nothing compacts on its own and the wall is a 500"
            .into(),
    }
}

/// The banner's `RESUMED` line, its count in the unit the wall is judged in.
#[cfg(test)]
fn resumed_line(r: &crate::harness::ResumeReport, counted: Option<(u64, String)>) -> String {
    resumed_line_with(r, counted, "ledger tokens")
}

/// [`resumed_line`] with the raw ledger ids named for what they are: bytes on a byte vocabulary.
fn resumed_line_with(
    r: &crate::harness::ResumeReport,
    counted: Option<(u64, String)>,
    ledger_unit: &str,
) -> String {
    let ledger = r.tokens as u64;
    let tokens = match counted {
        Some((n, unit)) if n != ledger => format!("{n} {unit} ({ledger} {ledger_unit})"),
        Some((n, unit)) => format!("{n} {unit}"),
        None => format!("{ledger} {ledger_unit}"),
    };
    format!(
        "  RESUMED  {} — {} row(s), {tokens}, head {}",
        r.transcript_id,
        r.rows,
        &r.head[..16.min(r.head.len())]
    )
}

/// Word wrap. Twelve lines rather than a dependency, for one banner.
/// A startup refused over a taken name says how to get on: the holder is one `--session` away.
fn name_taken_way_out(refusal: &str, title: &str) -> String {
    if !refusal.contains("is taken in this folder") {
        return refusal.to_string();
    }
    format!(
        "{refusal}\n  reopen it:        letibot --session {title:?}\n  or a new name:    letibot --new \"{title} 2\""
    )
}

fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(24);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// The terminal width, when there is a terminal. Eighty when there is not - a log
/// file has no width and eighty is the width a log file is read at.
fn term_cols() -> usize {
    term_cols_or(80)
}

/// [`term_cols`] with the fallback said out loud: a listing read in a log wants the width a log is
/// read at, and a banner wants the eighty columns a terminal that answers nothing is assumed to have.
fn term_cols_or(fallback: usize) -> usize {
    // SAFETY: `winsize` is plain integers, so all-zero is valid, and TIOCGWINSZ writes only into
    // the struct passed.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(2, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
        ws.ws_col as usize
    } else {
        fallback
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests;
