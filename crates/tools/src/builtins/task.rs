//! `task`: spawn a subagent and collect its answer; starting it is not running it.
//! A child inherits its parent's ruleset and `access` may narrow it, never widen it; `where`
//! picks the substrate and changes no permission. The runner is a seam whose default refuses.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

// The child's state and its evidence come from the one judgement both doors read, so
// `task_result` and the idle plan-check cannot answer differently about one child.
use crate::builtins::todo::{ChildDoing, RunningChild, child_doing, child_evidence};
use crate::exec::perimeter::{PerimeterGrant, SUBAGENT, Secret, TOP_LEVEL, Widen, WidenItem};
use crate::runtime::{Invocation, InvokeCtx, Tool};
pub use crate::schema::Downgrade;
use crate::schema::{Access, ToolSchema};

/// What a `where: firecode` call asks before it commits to a boot: does this box have a free VM
/// slot NOW. This is [`crate::firecode::taps::Source`], named for the question the tool asks it,
/// so a caller hands in a count rather than reading `/sys/class/net` from inside a spawn: the
/// daemon passes [`crate::firecode::taps::Here`], a test passes the `Capacity` it built.
pub use crate::firecode::taps::Source as VmCapacity;

/// Where a subagent runs.
/// Not `Copy`: a placement may carry a host name, and a name is a `String`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Placement {
    /// The parent's own boundary, whatever it is.
    #[default]
    Host,
    /// A firecode VM. Which hypervisor is the backend's business.
    Firecode,
    /// Another machine, over ssh (`where: "host:lab2x1"`). The name is one the operator
    /// declared in the hosts file, checked against it at the call.
    Remote(String),
    /// A firecode VM on that machine (`--host NAME --vm`, `where: "host:NAME:vm"`): the
    /// tools run in a guest booted by the host's own `firecode`, so the boundary is a VM.
    RemoteVm(String),
}

/// The handle's `seam:` line for a placement: what the child's work is made of and where it
/// comes back. Empty for the host, whose work is the worktree itself.
fn placement_seam(placement: &Placement) -> String {
    match placement {
        // No branch on this path. The VM works on a copy, and firecode delivers the copy's
        // final state as a directory beside it when the VM comes down - the old line promised a
        // branch, which a reader then went looking for (FIRECODE-NOTES).
        Placement::Firecode => {
            "  seam: the VM works on a COPY of the tree; its work comes back as \
             a directory beside that copy when the VM comes down, not as this branch — diff \
             it and take what you want.\n"
                .to_string()
        }
        // A branch, and a true one: the remote works on a checkout, so its commits come back
        // by `git fetch`, and the line names the branch so the parent need not guess it.
        Placement::Remote(host) => format!(
            "  seam: the child works on {host} in its own checkout of this repository; what it \
             commits comes back here as the branch `remote/{host}/<its short id>` when it ends. \
             Uncommitted remote edits stay there.\n"
        ),
        // The guest is a boundary, but its tree is a copy on the host, so the checkout the
        // branch comes home from is the host's and a commit has to leave the guest first.
        Placement::RemoteVm(host) => format!(
            "  seam: the child works inside a firecode VM on {host}, on a guest copy of its \
             checkout; what it commits comes back here as the branch `remote/{host}/<its short \
             id>` when the VM stops. Uncommitted edits inside the guest stay there.\n"
        ),
        Placement::Host => String::new(),
    }
}

/// What `where` asked and what this box can honour.
struct Where {
    placement: Placement,
    /// Somebody SAID `where`. `false` is the default placement, which nobody chose and a spawn
    /// may then let `[seat] default` answer.
    asked: bool,
    /// The child was moved off what the caller asked for, and this is the sentence that says so.
    /// One cause today: `where: firecode` on a box whose every tap is held, where the boot would
    /// wait minutes to die in `firecode up` instead of working here now.
    moved: Option<String>,
}

/// The `where` argument, refused when it cannot be honoured here: nothing is spawned and the
/// refusal names `host` as the way on. `firecode` is the CLI to look for when the caller names
/// one; the hosts are passed in so a test can say which file, and so are the provider doors, which
/// a refusal reads for the reason [`provider_not_a_host`] gives.
///
/// A VM on THIS box is asked one thing more: whether a tap is free for it. A box with a firecode
/// that cannot take a guest is not a reason to stop the work, so the child moves to the parent's
/// boundary and the answer says which fact moved it - see [`no_free_vm`]. The taps of another
/// machine are that machine's business and are never read from here.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn placement_arg(
    args: &serde_json::Value,
    firecode: Option<&std::path::Path>,
    hosts: &crate::remote::Hosts,
    providers: &[String],
    capacity: Option<&dyn VmCapacity>,
) -> Result<Where, Invocation> {
    let placement = match args.get("where").and_then(|v| v.as_str()) {
        None => {
            return Ok(Where {
                placement: Placement::Host,
                asked: false,
                moved: None,
            });
        }
        Some(w) => Placement::parse(w).map_err(|e| {
            Invocation::failed(
                "`where` was not understood",
                with_provider_hint(&format!("{e}. Nothing was spawned."), w, providers),
            )
        })?,
    };
    if placement == Placement::Firecode
        && let Err(why) = match firecode {
            Some(bin) => crate::firecode::firecode_available_at(bin.to_path_buf()),
            None => crate::firecode::firecode_available(),
        }
    {
        return Err(Invocation::failed(
            "this host cannot place a subagent in a VM",
            format!(
                "{why}, so `where: firecode` cannot be honoured. Nothing was spawned. Leave \
                 `where` out (or say `host`) to run the subagent inside your own boundary; \
                 for a VM, the operator puts `firecode` on the daemon's PATH or names it in \
                 $FIRECODE_BIN and restarts the daemon."
            ),
        ));
    }
    // The CLI is there; the question is whether it has room NOW.
    if placement == Placement::Firecode
        && let Some(said) = no_free_vm(capacity)
    {
        return Ok(Where {
            placement: Placement::Host,
            // Still `asked`: a spawn that sees an unasked placement applies `[seat] default`,
            // which here is `vm`, and boots the VM this one just declined.
            asked: true,
            moved: Some(said),
        });
    }
    if let Some(name) = placement.host()
        && hosts.get(name).is_none()
    {
        return Err(Invocation::failed(
            "this box has no such host",
            with_provider_hint(
                &format!(
                    "{}, so `where: host:{name}` cannot be honoured. Nothing was spawned. A \
                     remote child needs a machine the operator declared; leave `where` out to \
                     run it in your own boundary.",
                    hosts.refusal(name)
                ),
                name,
                providers,
            ),
        ));
    }
    Ok(Where {
        placement,
        asked: true,
        moved: None,
    })
}

/// The sentence naming a firecode shortage on this box, or `None` when a tap is free or nothing
/// answers. Only a SHORTAGE moves a start: a box with no tap at all is not out of capacity, it is
/// a firecode that cannot take guests, and that is firecode's own refusal to explain rather than
/// a fact to route around. No facts never moves anything - a wrong refusal stops work a boot
/// would have finished.
fn no_free_vm(capacity: Option<&dyn VmCapacity>) -> Option<String> {
    let c = VmCapacity::capacity(capacity?)?;
    if !c.full() {
        return None;
    }
    let mut said = format!("no free firecode tap on this box: {}", c.busy_line());
    let holders = c.holders();
    if !holders.is_empty() {
        said = format!("{said}; held by {}", holders.join("; "));
    }
    Some(said)
}

/// The refusal plus one sentence when the word names a provider door: `where: host:NAME` and
/// `model: PROVIDER/MODEL` share a shape, and a host refusal alone sends the caller hunting.
/// The reverse case is harnessd's `subagent_model_in`.
fn with_provider_hint(refusal: &str, word: &str, providers: &[String]) -> String {
    match provider_not_a_host(word, providers) {
        Some(provider) => format!(
            "{refusal} `{provider}` is a provider in {}, not a machine: `where` names a host the \
             operator declared in hosts.toml and `model` names a provider. To run the child on \
             that provider, leave `where` out and pass `model: {provider}/<model>` - `/models` \
             lists what each door has.",
            crate::providers::providers_file().display()
        ),
        None => refusal.to_string(),
    }
}

/// `word`, or the part of it before a `/`, as a provider the operator has a door for - spelled as
/// the file spells it, case-insensitively. The `/` is there because `where: "glm/glm-4.6"` is a
/// model name typed into the host argument, which is the same mix-up in the other direction.
fn provider_not_a_host<'a>(word: &str, providers: &'a [String]) -> Option<&'a String> {
    let word = word.split('/').next().unwrap_or(word).trim();
    if word.is_empty() {
        return None;
    }
    providers.iter().find(|p| p.eq_ignore_ascii_case(word))
}

/// The `verify` argument: an acceptance check firecode runs after a VM-placed child finishes
/// ([`TaskSpec::vm_verify`]). Refused off a VM, where nothing would run it - taking it silently
/// would leave the caller believing in a gate that does not exist. `moved` is the sentence naming
/// why the child is not in the VM it asked for, when this box moved it: the advice "add
/// `where: firecode`" is advice the caller already took.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn verify_arg(
    args: &serde_json::Value,
    placement: &Placement,
    moved: Option<&str>,
) -> Result<Option<String>, Invocation> {
    let Some(v) = args
        .get("verify")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return Ok(None);
    };
    if *placement != Placement::Firecode {
        let (head, hint) = match moved {
            Some(said) => (
                "`verify` needs a VM, and this box has none for this child",
                format!(
                    "the check is run by firecode, after the child finishes and before its VM \
                     stops, and this child has no VM to run it in: {said}. Nothing was spawned. \
                     Leave `verify` out and check the child's work yourself, or start again when \
                     a tap is free."
                ),
            ),
            None => (
                "`verify` needs `where: firecode`",
                "the check is run by firecode, after the child finishes and before its VM stops; \
                 a child on the host has no VM to run it in. Nothing was spawned. Add `where: \
                 firecode`, or leave `verify` out and check the child's work yourself."
                    .to_string(),
            ),
        };
        return Err(Invocation::failed(head, hint));
    }
    if let Some(why) = verify_placeholder(v, &a_program_here) {
        return Err(Invocation::failed(
            format!("`verify: \"{v}\"` is not an acceptance check: {why}"),
            "the check decides whether the child's work is done, and firecode records its exit \
             status as the verdict - so a placeholder reports a verdict that means nothing (an \
             unknown word exits 127, which reads as *the work is not done* whatever the child did). \
             Nothing was spawned. Name the command that decides the work, e.g. `verify: \
             \"cargo test -p letibot-tools\"`, or leave `verify` out and check the child's work \
             yourself.",
        ));
    }
    Ok(Some(v.to_string()))
}

/// Commands whose exit status carries nothing, however real they are: a check that cannot fail is a
/// field filled in, not a gate.
const NO_OP_WORDS: &[&str] = &[
    "true",
    "false",
    "yes",
    "no",
    ":",
    "none",
    "n/a",
    "na",
    "tbd",
    "todo",
    "fixme",
    "placeholder",
    "later",
    "skip",
    "noop",
    "null",
    "nil",
];

/// Why `cmd` cannot be an acceptance check, or `None` when it can.
///
/// Two shapes a placeholder takes: too short to be a program (`x`, `..`), and a single word that no
/// shell on this box can run - which is what `verify: "x"` was, and it was accepted, spawned, and
/// recorded as a failed check nobody had written. `resolves` is the caller's answer to *is
/// this word a program here*, so a test says which words exist instead of inheriting a box.
pub fn verify_placeholder(cmd: &str, resolves: &dyn Fn(&str) -> bool) -> Option<String> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return Some("it is empty".to_string());
    }
    if cmd.chars().count() < 3 {
        return Some(format!(
            "`{cmd}` is {} character(s), which names no command",
            cmd.chars().count()
        ));
    }
    if NO_OP_WORDS.iter().any(|w| w.eq_ignore_ascii_case(cmd)) {
        return Some(format!(
            "`{cmd}` exits the same way whatever the child did, so its status is not a verdict"
        ));
    }
    // One word with no shell syntax in it NAMES a program (`cargo` waits for no arguments and
    // exits 1), so the question is whether that program is here at all. A word with a `/` in it
    // names a FILE in the tree the VM is booted on, which is not this box's to look at.
    let one_word = !cmd
        .chars()
        .any(|c| c.is_whitespace() || ";|&<>$()`\"'*?[]{}#~".contains(c));
    if one_word && !cmd.contains('/') && !resolves(cmd) {
        return Some(format!(
            "`{cmd}` is one word, it is not a program on this box's PATH, and a check is a command \
             that runs"
        ));
    }
    None
}

/// Whether `word` is a program on this box's `PATH`: what [`verify_placeholder`] is handed in
/// production for a bare name. A path is never asked here - it names a file in the copied tree.
fn a_program_here(word: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let executable = |p: &std::path::Path| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(word))))
        .unwrap_or(false)
}

/// The refusal a `task` call gets for a name a RUNNING child of this session already answers to.
///
/// One sentence, in the tool's own words, because a caller that named a child it is already running
/// meant to reach that child: silently starting a second under `<name>-2` is two agents on one job,
/// and no answer says so.
pub fn a_running_child_has_that_name(slug: &str) -> String {
    format!("`{slug}` is running; `task_message` reaches it; another slug starts a new child")
}

impl Placement {
    /// `host`, `firecode`, `host:NAME`, or `host:NAME:vm` for a VM on that machine. The name
    /// keeps its case, a hostname not being a keyword, while keywords are matched
    /// case-insensitively because that is how a model writes them.
    pub fn parse(s: &str) -> Result<Placement, String> {
        let trimmed = s.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(name) = lower
            .find(':')
            .filter(|i| matches!(&lower[..*i], "host" | "remote"))
            .map(|i| trimmed[i + 1..].trim())
        {
            if name.is_empty() {
                return Err(
                    "`host:` needs a name — `where: \"host:lab2x1\"`, one of the hosts in \
                     ~/.config/letibot/hosts.toml"
                        .to_string(),
                );
            }
            // `host:NAME:vm` is a VM ON that machine: `--host NAME --vm` writes it and
            // `Placement::as_str` reads it back, so the two spellings are one fact.
            let base = name.len().saturating_sub(3);
            if name.len() > 3
                && name.is_char_boundary(base)
                && name[base..].eq_ignore_ascii_case(":vm")
            {
                let named = name[..base].trim();
                if named.is_empty() {
                    return Err("`host::vm` needs a host name between the colons".to_string());
                }
                return Ok(Placement::RemoteVm(named.to_string()));
            }
            return Ok(Placement::Remote(name.to_string()));
        }
        match lower.as_str() {
            "" | "host" | "here" => Ok(Placement::Host),
            "firecode" | "vm" | "firecracker" | "libvirt" => Ok(Placement::Firecode),
            other => Err(format!(
                "`{other}` is not a placement. There are four: `host` (the default), \
                 `firecode` (a VM), `host:NAME` (one of the machines the operator declared in \
                 ~/.config/letibot/hosts.toml), and `host:NAME:vm` (a VM on that machine)"
            )),
        }
    }

    /// The spelling that round-trips through [`Placement::parse`] - a recorded subagent's
    /// spec is written with this and read back with that, so the two are one fact.
    pub fn as_str(&self) -> String {
        match self {
            Placement::Host => "host".to_string(),
            Placement::Firecode => "firecode".to_string(),
            Placement::Remote(name) => format!("host:{name}"),
            Placement::RemoteVm(name) => format!("host:{name}:vm"),
        }
    }

    /// Is this placement a firecode VM, on this box or on a host, so the question is
    /// answered once rather than spelled as a `match` in each caller.
    pub fn is_vm(&self) -> bool {
        matches!(self, Placement::Firecode | Placement::RemoteVm(_))
    }

    /// The machine this placement is on, when it is another one.
    pub fn host(&self) -> Option<&str> {
        match self {
            Placement::Remote(name) | Placement::RemoteVm(name) => Some(name),
            _ => None,
        }
    }
}

/// When a model a parent hands a child takes effect - the card's four moments, in the card's own
/// words. `Ask` is deliberately NOT one of them: a tool call has no person in front of it, so a
/// parent cannot put a card in front of a child on a tool call's say-so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelWhen {
    /// At the end of the turn the child is in - what `/models X` does with nothing on the line, and
    /// what the card leaves selected. Its remaining rounds run on the model it started on.
    #[default]
    TurnEnd,
    /// At its next round boundary: the round in flight finishes as it started.
    NextRound,
    /// Now: the call in flight is cancelled and the round restarts on the new model.
    Now,
    /// When its next fold lands - the moment the card's fourth row names.
    OnCompaction,
}

impl ModelWhen {
    /// The four words, in the order the card offers them.
    pub const WORDS: [&'static str; 4] = ["turn-end", "next-round", "now", "on-compaction"];

    /// The word a `/models` line carries for this moment - the same word the card's row says.
    pub fn word(self) -> &'static str {
        match self {
            ModelWhen::TurnEnd => "turn-end",
            ModelWhen::NextRound => "next-round",
            ModelWhen::Now => "now",
            ModelWhen::OnCompaction => "on-compaction",
        }
    }

    /// The moment a word names, or `None` for anything that is not one of the four. An empty word
    /// is REFUSED rather than read as `turn-end`: `/models` takes no empty moment either, and an
    /// argument present-but-empty is a mistake about the argument, not the argument left off.
    pub fn of_word(word: &str) -> Option<ModelWhen> {
        match word.trim() {
            "turn-end" => Some(ModelWhen::TurnEnd),
            "next-round" => Some(ModelWhen::NextRound),
            "now" => Some(ModelWhen::Now),
            "on-compaction" => Some(ModelWhen::OnCompaction),
            _ => None,
        }
    }
}

/// The model a child answers on, as its daemon reads it: what a parent's `task_result` row says
/// beside the liveness, because a `task_model` call answers only *queued* and the row is where the
/// parent finds out what the child is on now and what is still waiting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildModel {
    /// What its turns go to now, in `/models`' spelling.
    pub model: String,
    /// The switch that put it there: the moment's word, and the wall clock rendered by the DAEMON
    /// (this crate has no clock of the wall to render it with).
    pub taken: Option<LandedModel>,
    /// A switch the child has been told about and has not taken: what it will move to, and the
    /// moment it will be taken at.
    pub waiting: Option<WaitingModel>,
}

/// A switch that landed, said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedModel {
    /// The model the switch landed ON. Carried because the record outlives the switch: a per-turn
    /// override, a fleet move or a `/models` that landed by another door changes what the child
    /// answers on without writing one, and a moment paired with a model it was not taken on says
    /// "on X since 22:41" about a switch somebody made about Y.
    pub model: String,
    pub when: String,
    /// The clock it landed at, as the daemon renders it (`22:41`).
    pub at: String,
}

/// A switch that has been named and not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingModel {
    pub model: String,
    pub when: String,
}

/// Whether the spawn a tree PLACEMENT belongs to has been stopped while it opened.
///
/// The opening thread asks at every step it can leave (each file of the copy, a `firecode up`,
/// each ssh step), so a `job_kill` on an unopened child ends the work rather than waiting for a
/// copy and a boot nobody wants. A flag, not a message: the reader is blocked inside a call.
#[derive(Clone, Default)]
pub struct Stop(Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>);

impl Stop {
    /// A stop nobody asks: what a caller that cannot be stopped carries.
    pub fn none() -> Stop {
        Stop(None)
    }

    /// A stop that asks `asked` every time it is read.
    pub fn asked(asked: impl Fn() -> bool + Send + Sync + 'static) -> Stop {
        Stop(Some(std::sync::Arc::new(asked)))
    }

    /// Whether this spawn has been stopped. Cheap, because it is read per copied file.
    pub fn hit(&self) -> bool {
        self.0.as_ref().is_some_and(|asked| asked())
    }

    /// Whether a stop was ever plugged in: a caller that would otherwise ask a question nobody
    /// can answer can skip the check entirely.
    pub fn is_wired(&self) -> bool {
        self.0.is_some()
    }
}

impl std::fmt::Debug for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A closure has no Debug, and what a reader of a spec needs is whether one is there.
        f.write_str(if self.is_wired() {
            "Stop(asked)"
        } else {
            "Stop(none)"
        })
    }
}

/// What a placement says when it was abandoned part-way, so the answer names the step a stop
/// reached: `what` is that step, in the words the placement's own refusals use.
pub fn stopped_while_opening(what: &str) -> String {
    format!(
        "stopped while opening: `job_kill` reached this subagent before its session opened, so \
         {what} was abandoned and torn down instead of being carried to the end. It never ran a \
         turn, so there is nothing to collect and nothing was copied back."
    )
}

/// What one `task` call asked for, beyond the prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskSpec {
    pub role: String,
    pub downgrade: Downgrade,
    pub placement: Placement,
    /// Whether `placement` is somebody's ASK or only the field's default. `Placement::Host` is
    /// both an empty spec's value and the word `host`, and the two are not the same thing: a
    /// child nobody placed gets `[seat] default` (a VM unless the file says otherwise), and a
    /// child whose caller wrote `where: "host"` runs here whatever the file says.
    pub placement_asked: bool,
    /// Which model the child runs on. `None` inherits the parent's, `Some("local")` is the
    /// daemon's own server, and `Some("provider/model")` a cloud preset resolved through the
    /// same door `/models` uses, so a name a person can type is a name a child can run on.
    pub model: Option<String>,
    /// Where the child's files live, when `task_start` arranged a tree for it. `None` is a
    /// plain `task` call working in the parent's workspace; `Some` is a worktree the runner
    /// created before the spawn. See [`WorktreePlacement`] for why it rides the spec.
    pub worktree: Option<WorktreePlacement>,
    /// The tree a `firecode` placement copies, when the caller knows one the default resolution
    /// would not name. `None` resolves the child's workspace to the repository it is about, and a
    /// VM that copied one tree while the record says another lies silently.
    pub vm_source: Option<PathBuf>,
    /// The acceptance check a VM-placed child is held to: a shell command firecode runs after the
    /// child finishes and before the VM stops, whose exit status is the verdict. Without it a
    /// placed child's "done" is its own word. `None` on the host: no VM to run it in.
    pub vm_verify: Option<String>,
    /// The child's name, its slug, when the caller has one to give: a child named by its session id
    /// rings no bell. `None` is the runner derives it, which knows the session's other children and
    /// so makes the name unique among them, as [`unique_slug`] does for a worktree.
    pub slug: Option<String>,
    /// A tool's own helper, not the model's child: `digest`'s part readers. The tool that starts
    /// one waits for it and reads its answer ([`TaskRunner::consumed`]), so the model never gets
    /// its handle, and a restart neither resumes nor re-delivers it.
    pub helper: bool,
    /// The skills this child is started with, their bodies preloaded into its prompt on top of
    /// the index every session gets. Names are checked before the child exists, so a typo is a
    /// refusal. Empty means none of its own, which for a child is its parent's list.
    pub skills: Vec<String>,
    /// The `[perimeter.<name>]` table this child is started on, when the caller named one. `None`
    /// is the `subagent` table: the level's default, narrowed by whatever the project wrote.
    pub perimeter: Option<String>,
    /// What the operator GRANTED for this spawn beyond the parent's perimeter, and the reason it
    /// gave. Empty is the ordinary case, and a spawn's own answer lands on this child alone.
    pub widen: Vec<crate::exec::perimeter::WidenItem>,
    pub widen_because: Option<String>,
    /// The session whose point this child takes in place of its parent's: the review queue's
    /// reviewer, whose row names the session that put the branch up. `None` is the parent's,
    /// which is every child's rule. Whether the named one has a point to hand down is the
    /// runner's question, asked at the spawn.
    pub point_of: Option<String>,
}

/// What one `task_start` call asked for, beyond the prompt and the [`TaskSpec`]: the slug, the base
/// the branch is cut from, and whether the main checkout was asked for. The runner answers with a
/// [`WorktreePlacement`]: the request is what the caller typed, the placement is what is on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeSpec {
    /// The slug the worktree and branch are named by. Empty is *derive it from the
    /// prompt* - the default, and the one [`slug_from_prompt`] answers.
    pub slug: String,
    /// The base ref the branch is cut from. `None` is the repository's queue target (`target`),
    /// not the current checkout's HEAD; `head` cuts from that HEAD, and any other value is a ref.
    pub base: Option<String>,
    /// The exception: work in the main checkout rather than a fresh worktree.
    /// `false` is the default - a `task_start` that did not name the main tree creates
    /// a worktree, and the main tree is the thing it exists to keep the child out of.
    pub main_tree: bool,
    /// The repository to cut the worktree from, when it is not the one the session root is in:
    /// a session may run a level above its repositories, and then the root is in none. Relative
    /// to the session root, or absolute. `None` is the session root's own repository.
    pub repo: Option<String>,
    /// The path the caller named for the child's tree, when it named one: a checkout that is
    /// already there, or the place a worktree is to be created. `None` is the default, where the
    /// runner picks the path under the repository. This is the door a parent briefing work in
    /// ANOTHER repository uses: the child opens in that tree, not in the parent's.
    pub path: Option<String>,
    /// The branch a created tree is cut on, when the caller named one. `None` and
    /// `agent/<slug>` is the default. Ignored for a checkout that already exists, which is on
    /// whatever branch it is on.
    pub branch: Option<String>,
}

/// Where a `task_start` child works, as the runner arranged it: the path, the branch and the base
/// SHA. It rides the [`TaskSpec`] rather than a second argument to [`TaskRunner::start`], because
/// the spawn is where a spec becomes a session, and a session elsewhere lies about its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreePlacement {
    /// The path the child works in. A worktree path for the default, the main
    /// checkout's path for the exception.
    pub path: String,
    /// The branch the child works on: `agent/<slug>` for a worktree, the main tree's
    /// own branch for the exception.
    pub branch: String,
    /// The base SHA the branch was cut from. The main tree's HEAD for the exception.
    pub base_sha: String,
    /// Whether the child works in the main checkout - the exception, named in the
    /// answer so the operator sees it rather than finds it.
    pub main_tree: bool,
}

/// The handle a `task_start` call returns, with the placement it arranged: a plain `task` returns a
/// bare handle, since the child works where the parent works. The placement is the point, a handle
/// that does not say where the child is leaving the operator to go and find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHandle {
    /// The handle `task_result` collects by.
    pub handle: String,
    /// Where the child works, as the runner arranged it.
    pub placement: WorktreePlacement,
}

/// The slug a `task_start` child's worktree and branch are named by, derived from the prompt when
/// the caller did not name one. Deterministic in the prompt on purpose: the same subtask asked
/// twice gets the same slug, which is what makes refusing an existing path meaningful.
pub fn slug_from_prompt(prompt: &str) -> String {
    const MAX: usize = 40;
    const WORDS: usize = 4;
    let mut slug = String::new();
    for word in prompt.split_whitespace().take(WORDS) {
        for c in word.chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c.to_ascii_lowercase());
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        }
        if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.chars().count() > MAX {
        slug = slug.chars().take(MAX).collect::<String>();
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    if slug.is_empty() {
        "task".to_string()
    } else {
        slug
    }
}

/// Why a slug the caller named cannot name a worktree and a branch, or `None`: the slug becomes
/// a directory and a ref, and a trimmed one let `/` nest, `..` escape the worktrees folder and a
/// space make a branch git refuses after the directory already existed.
pub fn slug_refusal(slug: &str) -> Option<String> {
    let why = if slug.contains("..") {
        "it contains `..`, which would leave the worktrees folder"
    } else if slug.contains('/') {
        "it contains `/`, which would nest the worktree's directory and the branch's ref"
    } else if slug.chars().any(char::is_whitespace) {
        "it contains whitespace, which no branch name may"
    } else if slug.starts_with('-') || slug.starts_with('.') || slug.ends_with('.') {
        "it starts with `-` or `.`, or ends with `.`, which a branch name may not"
    } else if slug.ends_with(".lock") {
        "it ends with `.lock`, which a branch name may not"
    } else if slug
        .chars()
        .any(|c| c.is_control() || "~^:?*[\\@{".contains(c))
    {
        "it contains a character a branch name may not (`~ ^ : ? * [ \\ @ {` or a control)"
    } else {
        return None;
    };
    Some(format!(
        "the slug `{slug}` cannot name a worktree and a branch: {why}. Use letters, digits and \
         `-`, e.g. `{}`.",
        slug_from_prompt(slug)
    ))
}

/// The first free slug from `base`: `base`, then `base-2`, `base-3`, where `taken` says whether
/// one is used. A derived slug collides whenever two briefs begin alike, and being nobody's
/// choice it yields to the next free one rather than refusing the spawn.
pub fn unique_slug(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..1000)
        .map(|n| format!("{base}-{n}"))
        .find(|s| !taken(s))
        .unwrap_or_else(|| format!("{base}-{}", std::process::id()))
}

/// One child, by the names it answers to: its handle, and its slug, the name [`TaskSpec::slug`]
/// gave it. `own` says whether THIS session started it: a handle list is shared with the tree, so a
/// name is looked for among its own children first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildName {
    pub handle: String,
    pub slug: Option<String>,
    pub own: bool,
    /// No `subagent_run` row was ever written for this child, its spawn having lost the store to
    /// another writer or predated its first record, and how far it got: a lost child has no answer
    /// and nothing that resumes it, so the listing says so.
    pub lost: Option<LostChild>,
}

/// One RUNNING child's process table, handed to the session that started it so that a parent can
/// say what its children are running. `label` is [`subagent_label`] — the name the parent calls the
/// child by — and is what a row is tagged with.
///
/// The host is read-only in practice: every job tool resolves a handle in the CALLING session's own
/// host, so a parent that names a child's job is refused rather than answered. This is a listing, not
/// a hand-over of ownership.
#[derive(Clone)]
pub struct ChildHost {
    pub label: String,
    pub host: std::sync::Arc<dyn crate::exec::ProcessHost>,
    /// The end this child's own RECORD holds, when it has one: `done`, `failed`, `abandoned`,
    /// `paused`. A child that finished is running nothing, whatever its process table still says -
    /// a job cut off by the daemon's stop can leave a `running` row under a child that is over.
    pub ended: Option<String>,
}

/// How far a child with no record got: the class both the listing and the single-handle answer
/// read, so a parent can tell a child that died mid-`bash` from one that never opened. The
/// judgement is the runner's, since the tools crate cannot see a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LostChild {
    /// Its last row is an answer - an `Assistant` with no call after it. The text a reader
    /// gets IS that row, and nothing recorded a settlement, so it is
    /// [`NOT_A_FINISHED_ANSWER`].
    Answered,
    /// It stopped before an answer, and the words say where - `before it wrote a single row`,
    /// `mid-bash, on a call it never got an answer to`, `after bash's result`. They are
    /// `subagent_record::EndedIn::brief`'s, and they read on from *"it stopped "*.
    Stopped(String),
}

/// What the text of a child with no record is, in one sentence: the caveat both doors carry, so a
/// parent is never handed a turn that stopped mid-way under the name of a finished answer. Nothing
/// here may say the child finished or guess why the row is missing.
pub const NOT_A_FINISHED_ANSWER: &str =
    "whatever it had written when it stopped, not a finished answer";

impl ChildName {
    /// `fix-login · s-…-sub-3`, or the bare handle for a child nobody named - the job rule
    /// ([`crate::exec::job_label`]), so a child and a job are named the same way in every
    /// sentence about them.
    pub fn label(&self) -> String {
        subagent_label(self.slug.as_deref(), &self.handle)
    }
}

/// The one spelling of a child's name in a sentence: `slug · handle`, or the handle alone, the same
/// function a job's label is ([`crate::exec::job_label`]). The full handle stays, since it is what
/// the model collects by.
pub fn subagent_label(slug: Option<&str>, handle: &str) -> String {
    crate::exec::job_label(slug, handle)
}

/// A label split back into its name and handle, the inverse of [`subagent_label`], for a reader
/// of a sentence written either way. Only an `s-` handle on the right is a child's, so a label
/// that merely contains a `·` is not misread.
pub fn split_subagent_label(label: &str) -> (Option<&str>, &str) {
    match label.rsplit_once(" · ") {
        Some((slug, handle)) if handle.starts_with("s-") && !slug.trim().is_empty() => {
            (Some(slug), handle)
        }
        _ => (None, label),
    }
}

/// Which child the caller meant, over a list of children in hand. Pure, so the rules are assertable
/// without a runner: the handle wins, and a name that fits more than one child is not a name. A
/// name is looked for among this session's own children first, then in the rest of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickedChild {
    /// Exactly one child: its handle.
    One(String),
    /// No child has that handle and none carries that name.
    Unknown,
    /// The name fits more than one child, so it does not identify one.
    Ambiguous(Vec<ChildName>),
}

pub fn pick_child(children: &[ChildName], asked: &str) -> PickedChild {
    let asked = asked.trim();
    if asked.is_empty() {
        return PickedChild::Unknown;
    }
    if children.iter().any(|c| c.handle == asked) {
        return PickedChild::One(asked.to_string());
    }
    let named: Vec<&ChildName> = children
        .iter()
        .filter(|c| c.slug.as_deref() == Some(asked))
        .collect();
    let own: Vec<&ChildName> = named.iter().copied().filter(|c| c.own).collect();
    let pool = if own.is_empty() { named } else { own };
    match pool.as_slice() {
        [] => PickedChild::Unknown,
        [one] => PickedChild::One(one.handle.clone()),
        many => PickedChild::Ambiguous(many.iter().map(|c| (*c).clone()).collect()),
    }
}

/// A child, from what the caller wrote: its handle, or its slug. A name two children carry is
/// refused, naming them; a string that is neither is handed on unchanged, so the runner's refusal
/// names it as asked and `task_message` may address a peer.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
pub fn resolve_child(runner: &dyn TaskRunner, asked: &str) -> Result<String, Invocation> {
    resolve_child_in(&runner.children(), asked)
}

/// [`resolve_child`] over a list already in hand.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
pub fn resolve_child_in(children: &[ChildName], asked: &str) -> Result<String, Invocation> {
    match pick_child(children, asked) {
        PickedChild::One(handle) => Ok(handle),
        PickedChild::Unknown => Ok(asked.trim().to_string()),
        PickedChild::Ambiguous(many) => Err(ambiguous_child(asked, &many)),
    }
}

/// The refusal for a name more than one child carries. It names the child the way it was asked
/// for - the job rule - and lists the candidates by their labels, so the next call can use the
/// handle.
pub fn ambiguous_child(asked: &str, many: &[ChildName]) -> Invocation {
    let lines: String = many.iter().map(|c| format!("  {}\n", c.label())).collect();
    Invocation::failed(
        format!(
            "`{}` is the name of {} subagents, so it does not name one",
            asked.trim(),
            many.len()
        ),
        format!(
            "{lines}\nNothing was done. Use the handle — the name was meant to save looking it \
             up, and a name that fits two subagents cannot do that.\n"
        ),
    )
}

/// The name a plain `task` child gets: the `slug` it was given, or the one
/// [`slug_from_prompt`] derives, made unique among the names `taken` already holds (`-2`, `-3`,
/// …) - a child's name is a handle, and a name two children answer to resolves to neither.
pub fn child_slug(given: Option<&str>, prompt: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = match given.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => slug_from_prompt(prompt),
    };
    unique_slug(&base, taken)
}

/// Whether `agent/<slug>`'s worktree path or branch exists in the repository at `under`.
fn slug_taken(under: &str, slug: &str) -> bool {
    if std::fs::symlink_metadata(worktree_path(under, slug)).is_ok() {
        return true;
    }
    std::process::Command::new("git")
        .arg("-C")
        .arg(under)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{}", worktree_branch(slug)))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The path a `task_start` worktree is created at, from the repo's workspace and the slug:
/// `<workspace>/.claude/worktrees/agent-<slug>`, the shape the operator's own worktrees take. Pure,
/// so tool and runner compute one path, a reported path the runner did not create being a claim.
pub fn worktree_path(workspace: &str, slug: &str) -> String {
    match worktree_home(std::path::Path::new(workspace)) {
        Some(home) => format!("{}/agent-{slug}", home.display()),
        None => format!("{workspace}/.claude/worktrees/agent-{slug}"),
    }
}

/// Where a repository's worktrees live, when its layout says: a repository in a folder of its own
/// name keeps them beside it, and one in an org folder keeps them in the org's `worktrees`, one
/// folder per repository. `None` keeps `.claude/worktrees` in the repository.
pub fn worktree_home(repo: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = repo.file_name()?;
    let parent = repo.parent()?;
    if parent.file_name() == Some(name) {
        return Some(parent.join("worktrees"));
    }
    let repos = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .filter(|e| e.path().join(".git").is_dir())
        .count();
    (repos >= 2).then(|| parent.join("worktrees").join(name))
}

/// The branch a `task_start` worktree is cut onto, from the slug: `agent/<slug>`, named for what
/// it is, an agent's work cut from the base the caller named and to be landed by a merge queue
/// rather than pushed. See [`TaskStartTool`] for that rule.
pub fn worktree_branch(slug: &str) -> String {
    format!("agent/{slug}")
}

/// The rule a worktree child is given: the branch is the deliverable, so the work goes onto it and
/// the finished tree is clean. The daemon checks the same at turn end. An inherited cargo config
/// rides along: see [`cargo_patch_note`].
pub fn worktree_brief(path: &str, branch: &str) -> String {
    worktree_brief_with(path, branch, None)
}

/// [`worktree_brief`] with a `brief_` layer's added words. The placement and the deliverable rule
/// are the host's and cannot be moved by a layer: a brief that lost "the branch is the
/// deliverable" is a child whose work nobody can land.
pub fn worktree_brief_with(path: &str, branch: &str, brief_add: Option<&str>) -> String {
    let mut said = format!(
        "[the deliverable] You work in the worktree `{path}` on branch `{branch}`, and the \
         branch is the deliverable: commit your work to it as you go and before you finish. \
         A finished child's worktree is clean (`git status --porcelain` prints nothing), and \
         your final answer names the commit(s)."
    );
    if let Some(note) = cargo_patch_note(std::path::Path::new(path)) {
        said.push_str("\n\n");
        said.push_str(&note);
    }
    if let Some(add) = brief_add.map(str::trim).filter(|a| !a.is_empty()) {
        said.push_str("\n\n");
        said.push_str(add);
    }
    said
}

/// A cargo config above the tree that patches a crate. Cargo reads `.cargo/config.toml` upwards,
/// but the merge queue's landing tree lies outside the repository, so a build that passes here can
/// fail there. `None` when nothing above the tree patches anything.
pub fn cargo_patch_note(worktree: &std::path::Path) -> Option<String> {
    let start = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    for dir in start.ancestors().skip(1) {
        for name in [".cargo/config.toml", ".cargo/config"] {
            let path = dir.join(name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let patched = patched_crates(&text);
            if patched.is_empty() {
                continue;
            }
            return Some(format!(
                "[the build here is not the build the merge queue runs] Cargo reads \
                 `.cargo/config.toml` from a tree's parents, and `{}` replaces {} with a path of \
                 its own. The queue's landing tree is made outside this repository and has no such \
                 file, so the gate builds what `Cargo.toml` says. Before you call this done, check \
                 the change against that build rather than this one.",
                path.display(),
                match patched.as_slice() {
                    [one] => format!("`{one}`"),
                    many => format!("{} crates (`{}`)", many.len(), many.join("`, `")),
                }
            ));
        }
    }
    None
}

/// The crates a config's `[patch…]` sections replace. Comments are not sections, and a section runs
/// to the next header, so `[build]` after a patch is not read as one.
fn patched_crates(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_patch = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_patch = line.starts_with("[patch");
            continue;
        }
        if in_patch && let Some((key, _)) = line.split_once('=') {
            let key = key.trim().trim_matches('"');
            if !key.is_empty() && !out.iter().any(|seen| seen == key) {
                out.push(key.to_string());
            }
        }
    }
    out
}

/// The paths a brief names that the child's OWN view will not hold, so the spawn's answer says
/// so while the parent still has the words in front of it. Nothing is widened and nothing is
/// refused; the parent copies the file into the child's tree or rephrases.
///
/// A child in the parent's own tree inherits the parent's view, so the fence answers instead.
/// System roots every view binds (`/usr`, `/etc`, …) are never named.
pub fn outside_the_childs_view(
    prompt: &str,
    backend: &dyn crate::backend::ExecBackend,
    child_root: &str,
) -> Vec<String> {
    let tree = std::path::Path::new(child_root);
    // A caller with no path for the child - a backend that does not name its workspace - has
    // nothing to compare against, and a guess here would be a warning about a tree nothing saw.
    if child_root.is_empty() {
        return Vec::new();
    }
    // Its own tree or the parent's: a child in the parent's workspace is judged by the fence,
    // because that is the view it inherits.
    let own_tree = backend.workspace_path().as_deref() != Some(child_root);
    let mut out: Vec<String> = Vec::new();
    for word in path_words(prompt) {
        let abs = absolute(&word, tree, backend.home_path().as_deref());
        let held = match own_tree {
            true => abs.starts_with(tree) || under_a_system_root(&abs),
            false => backend.reads(&abs),
        };
        if !held && !out.iter().any(|seen| seen == &word) {
            out.push(word);
        }
    }
    out
}

/// The sentence a spawn's answer adds for [`outside_the_childs_view`]: none when the brief names
/// nothing the child cannot reach, which is the ordinary case.
pub fn outside_the_childs_view_line(outside: &[String]) -> String {
    const NAMED: usize = 4;
    if outside.is_empty() {
        return String::new();
    }
    let named: Vec<String> = outside
        .iter()
        .take(NAMED)
        .map(|p| format!("`{p}`"))
        .collect();
    let more = match outside.len() > NAMED {
        true => format!(" and {} more", outside.len() - NAMED),
        false => String::new(),
    };
    format!(
        "\n\nThe brief names {} path(s) this child's own view will not hold: {}{more}. A `read` of \
         one is refused as outside its view — copy it into the child's tree, or have the child \
         work from something inside it. Its view was not widened.",
        outside.len(),
        named.join(", ")
    )
}

/// The words of `text` that read as a path: one containing `/`, not a URL, not an option, and with
/// the punctuation a sentence puts around one stripped off. `KEY=/path` contributes the path, which
/// is how a brief spells a directory it hands over.
fn path_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let word = match word.split_once('=') {
            // An assignment's VALUE is the path; `CARGO_TARGET_DIR=/build/x` named one.
            Some((head, tail)) if !head.contains('/') && tail.contains('/') => tail,
            _ => word,
        };
        let word = word.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | ':'
            )
        });
        let word = word.trim_end_matches(['.', '!', '?']);
        if word.len() < 3
            || !word.contains('/')
            || word.contains("://")
            || word.contains('*')
            || word.contains('$')
            || word.starts_with('-')
        {
            continue;
        }
        if !out.iter().any(|seen| seen == word) {
            out.push(word.to_string());
        }
    }
    out
}

/// A brief's path as one this box can compare: `~` is the session's home, and a relative path
/// starts in the child's tree - so `../other-unit/x` is answered where it actually lands.
fn absolute(word: &str, tree: &std::path::Path, home: Option<&str>) -> std::path::PathBuf {
    let joined = match word.strip_prefix("~/") {
        Some(rest) => match home {
            Some(home) => std::path::Path::new(home).join(rest),
            None => std::path::PathBuf::from(word),
        },
        None => match std::path::Path::new(word).is_absolute() {
            true => std::path::PathBuf::from(word),
            false => tree.join(word),
        },
    };
    // Lexical only: `..` is worked out as the words say it, because the path it climbs to may not
    // exist yet and a canonicalise would answer about the wrong directory.
    let mut out = std::path::PathBuf::new();
    for part in joined.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The roots every view binds read-only: a brief naming one is naming a program, not an artifact.
fn under_a_system_root(path: &std::path::Path) -> bool {
    const SYSTEM: &[&str] = &[
        "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc", "/dev", "/proc", "/sys",
        "/run", "/opt", "/nix", "/System", "/Library",
    ];
    SYSTEM
        .iter()
        .any(|root| path.starts_with(root) && path != std::path::Path::new(root))
}

/// Where a spawned subagent has got to: the variant is the child's first turn's record, `child` is
/// its present, and the difference is what lets a parent tell a child working from one parked
/// between turns from one wedged mid-call. `None` means this runner keeps no such record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    /// Not answered yet. `note` is the daemon's own one-line account of it (see
    /// [`TaskRunner::collect`] and `TaskSlot::note`): the progress line its spawn wrote while it
    /// opened, or - for a child whose turn ended over jobs it started and could not settle - the
    /// wait it is on. It is NOT the child's last word, and nothing prints it as one.
    Running {
        note: Option<String>,
        /// What the daemon can see about the child right now, or `None` when it keeps no record.
        child: Option<RunningChild>,
    },
    /// Its turn ended, with this answer.
    Done {
        answer: String,
        /// The child's present, which the answer is not. `Some` with `working == false` is a
        /// child that is still HERE and between turns - the state whose only door is a message.
        child: Option<RunningChild>,
    },
    /// It did not finish, and this is why.
    Failed { why: String },
    /// Its turn ended and something it started did not: a background job was still running when
    /// the substrate went down with the turn, and was killed there. `answer` is the child's own
    /// words and `why` is what died under it - a finish over a killed job is not a finish.
    Killed { answer: String, why: String },
    /// No subagent by that name was ever spawned here.
    Unknown,
}

impl TaskStatus {
    /// Which of the states the child is in, or `None` when this runner keeps no reading - the
    /// one word a listing row and the full sentence both start from.
    pub fn doing(&self) -> Option<ChildDoing> {
        match self {
            TaskStatus::Running { child, .. } | TaskStatus::Done { child, .. } => {
                child.as_ref().map(child_doing)
            }
            TaskStatus::Failed { .. } | TaskStatus::Killed { .. } | TaskStatus::Unknown => None,
        }
    }

    /// The child's present as one clause: the state, the evidence, and the move that state asks
    /// for, or `None` when there is no reading to give. The state and its evidence are the tools
    /// crate's one judgement; only the move differs, and here it names `task_message`.
    pub fn child_now(&self) -> Option<String> {
        self.child_now_saying(None)
    }

    /// The same clause with the model fact beside the liveness: which model the child answers on,
    /// when that changed, and what is still waiting. The reading is the daemon's (`ChildModel`), and
    /// `None` draws the clause exactly as [`Self::child_now`] does - a runner with nothing to say.
    pub fn child_now_saying(&self, model: Option<&ChildModel>) -> Option<String> {
        let doing = self.doing()?;
        let child = match self {
            TaskStatus::Running { child, .. } | TaskStatus::Done { child, .. } => child.as_ref()?,
            TaskStatus::Failed { .. } | TaskStatus::Killed { .. } | TaskStatus::Unknown => {
                return None;
            }
        };
        let next = match doing {
            // Nothing to do but let it work, which is true of a working child only.
            ChildDoing::Working => "it is alive and working, and its answer reaches you on its own",
            // A parked child is not stuck and not working; the one door that reaches it is the
            // parent's own message.
            ChildDoing::BetweenTurns => {
                "nothing is running in it, so `task_message` is what starts a turn for it — a \
                 message reaches a parked child, and it hears it as its parent's words"
            }
            // A turn in flight that has published nothing for the window: the one state a reader
            // is sent to LOOK at, and the one `job_kill` answers.
            ChildDoing::Quiet | ChildDoing::NoEvidence => {
                "check whether it is stuck: `job_kill` stops a child that is wedged, and `transcript` \
                 with `session` set to its handle reads what it did"
            }
            // A reader that could not read the child at all steers nobody: a guess about a state
            // nobody saw is how a working child gets killed.
            ChildDoing::Unknown => {
                "nothing here can say what it is doing, so wait for its answer rather than judging it"
            }
        };
        Some(format!(
            "it is {} ({}){} — {next}",
            doing.said(),
            child_evidence(child),
            model.map(model_said).unwrap_or_default()
        ))
    }
}

/// The model clause in a running child's row. `since` is said only for a child whose switch this
/// daemon saw land: a child on the model it opened on has no moment it was taken at, and inventing
/// one would be a lie about a switch nobody made.
fn model_said(m: &ChildModel) -> String {
    if m.model.is_empty() {
        return String::new();
    }
    // The moment is said only when the switch was taken ON this model. A record left over from
    // another switch - a per-turn override, a fleet move, a `/models` that landed by another door -
    // names a time and a moment that belong to a model the child is not on.
    let mut said = match &m.taken {
        Some(t) if t.model == m.model => format!(" · on {} since {} ({})", m.model, t.at, t.when),
        _ => format!(" · on {}", m.model),
    };
    if let Some(w) = &m.waiting {
        said.push_str(&format!(" · switching to {} at {}", w.model, w.when));
    }
    said
}

/// What a finished `task_start` child's branch became, the answer to [`TaskRunner::finished`]. The
/// tool layer does not know what a merge queue is, and that is the point: what it needs is the one
/// sentence a person reads, plus a refusal when the enqueue could not be done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finished {
    /// The child's branch was put in the queue for landing: this is the entry, or, when the finish
    /// was noticed twice, the same entry it already had. The two are one value because they are one
    /// fact, and the id is carried so a reader can find the row.
    Queued {
        /// The entry's id, which is the child's own handle.
        id: String,
        /// The branch the entry is about.
        branch: String,
    },
    /// There is no branch to land, and this is why - a plain `task` child works in the
    /// parent's own tree, and a `task_start` in the main checkout works on main itself.
    NoBranch { why: String },
}

/// WHO stopped a child, kept in `subagent_run.stopped_by` and read at the resume door. A stop by a
/// PERSON or the PARENT is final; a stop the DAEMON made for its own reasons (session close, VM
/// reap, shutdown) leaves the child resumable.
///
/// `as_word`/`from_word` are the column's words. A `killed` row with no cause predates the column,
/// when only a person or a parent could write it, so `None` reads as `Person`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopBy {
    /// A person stopped this child - an act on the child itself, from outside its parent.
    Person,
    /// Its parent session stopped it: the parent's own `job_kill`, or the parent's turn being
    /// interrupted and its children going with it.
    Parent,
    /// A session ABOVE its parent stopped it - a grandparent's `job_kill` reaching a grandchild,
    /// or a session's stop running down a subtree it does not own directly. `String` is that
    /// session's handle, empty when the door did not carry one: the actor is named in the row
    /// whenever the act arrived with one, and the reading is the same either way. Final like a
    /// parent's, because an ancestor's `job_kill` is as much an act against the child as its own
    /// parent's is, and a resume would undo a thing somebody asked for.
    Ancestor(String),
    /// The daemon closed the session the child was running under. This is the idle reaper's act,
    /// and the one that took a planner's whole subtree mid-turn with nobody asking for it.
    DaemonClose,
    /// The daemon is going away - a stop or a restart. An orderly one leaves the row `running`
    /// rather than writing this; the word is here for the door that does write a stop.
    DaemonStop,
    /// The daemon reaped the VM this child was working in.
    DaemonVmReap,
    /// Nobody stopped it: its own turn ended with a job of its own still killed under it, which is
    /// what `TaskStatus::Killed` means. Final like a stop, because its turn is over and it answered
    /// - but not said as one, because naming a person here would be a lie about an act nobody took.
    JobsKilled,
    /// A LIVE stop whose door did not say who acted: an interrupt whose id is neither a tag of ours
    /// nor a head's own. Filing it as a person's was the last place the tree invented an actor - a
    /// daemon's own act, read as somebody's. Final like a person's, because refusing a resume is
    /// the safe way to be wrong; said as nobody, because no person stood there. A ROW whose column
    /// is `NULL` is still [`StopBy::Person`]: a row written before the column has no other meaning.
    Unsaid,
}

impl StopBy {
    /// The cause's prefix in the row and on the interrupt: everything but the ancestor's handle.
    const ANCESTOR: &'static str = "ancestor";
    /// [`Self::ANCESTOR`] with the separator that introduces the handle.
    const ANCESTOR_PREFIX: &'static str = "ancestor:";

    /// The word the column holds. An ancestor's carries its handle after a `:`, because a session
    /// id never holds one (they are minted as `s-<digits>`, `sub-<digits>`, `cc-<uuid>` and
    /// `s-room-<key>-<escaped tag>`, and the tag's escape is `[a-z0-9_-]`), so the split is exact.
    pub fn as_word(&self) -> String {
        match self {
            StopBy::Person => "person".to_string(),
            StopBy::Parent => "parent".to_string(),
            StopBy::Ancestor(actor) if actor.is_empty() => Self::ANCESTOR.to_string(),
            StopBy::Ancestor(actor) => format!("{}:{actor}", Self::ANCESTOR),
            StopBy::DaemonClose => "daemon:close".to_string(),
            StopBy::DaemonStop => "daemon:stop".to_string(),
            StopBy::DaemonVmReap => "daemon:vm-reap".to_string(),
            StopBy::JobsKilled => "jobs-killed".to_string(),
            StopBy::Unsaid => "unsaid".to_string(),
        }
    }

    /// The cause a row records. `None` - a `killed` row written before schema 69 - is a person's,
    /// which is the only thing it could have been: no other door wrote `killed` then.
    pub fn from_word(word: Option<&str>) -> StopBy {
        // Read before the arms below, which would call an ancestor's stop a person's.
        if let Some(w) = word {
            if let Some(actor) = w.strip_prefix(Self::ANCESTOR_PREFIX) {
                return StopBy::Ancestor(actor.to_string());
            }
            if w == Self::ANCESTOR {
                // A cause whose door carried no handle: still an ancestor's, still final.
                return StopBy::Ancestor(String::new());
            }
        }
        match word {
            Some("parent") => StopBy::Parent,
            Some("jobs-killed") => StopBy::JobsKilled,
            // The word this build writes for a live stop nobody owned. Without this arm it fell to
            // the person's default below, and an unsaid stop was written and read back as a
            // person's - an actor invented for an act nobody took.
            Some("unsaid") => StopBy::Unsaid,
            Some(w) if w.starts_with("daemon:") => match w {
                "daemon:stop" => StopBy::DaemonStop,
                "daemon:vm-reap" => StopBy::DaemonVmReap,
                _ => StopBy::DaemonClose,
            },
            // Including `None`, and any word this build does not know: an unknown word is read as
            // the final stop it looks like, because refusing a resume is the safe way wrong.
            _ => StopBy::Person,
        }
    }

    /// Whether this stop ends the child: only an act against the child itself is final, and the
    /// child's own ending over a killed job, which no resume would improve. A stop the daemon made
    /// for its own reasons leaves it resumable, which is what `task_resume` asks.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            StopBy::Person
                | StopBy::Parent
                | StopBy::Ancestor(_)
                | StopBy::JobsKilled
                | StopBy::Unsaid
        )
    }

    /// The prefix of the interrupt's client-request id, so a reader of the child's queue can see
    /// whose act the interrupt was. `job_kill` keeps its own spelling: that id is what a fixture and
    /// a parent's watcher match on for the stop a person or a parent asked for.
    pub fn tag(&self) -> String {
        match self {
            StopBy::Person | StopBy::Parent => "job_kill".to_string(),
            // The bare word: the actor rides the id this cause goes out under, not the tag - see
            // [`Self::interrupt_id`] for why a handle cannot sit here.
            StopBy::Ancestor(_) => Self::ANCESTOR.to_string(),
            StopBy::DaemonClose => "daemon_close".to_string(),
            StopBy::DaemonStop => "daemon_stop".to_string(),
            StopBy::DaemonVmReap => "daemon_vm_reap".to_string(),
            StopBy::JobsKilled => "jobs_killed".to_string(),
            StopBy::Unsaid => "unsaid".to_string(),
        }
    }

    /// The id the interrupt goes out under: the tag and the child's short id, and for an ancestor's
    /// the ACTOR after a trailing `:`. A session id holds no `:`, so the split is unambiguous.
    ///
    /// The id is what fixtures and a parent's watcher match on, not how the cause is read back: the
    /// cause is a value on the interrupt (`CommandKind::Interrupt`'s `by`).
    pub fn interrupt_id(&self, child_short: &str) -> String {
        match self {
            StopBy::Ancestor(actor) if !actor.is_empty() => {
                format!("{}-{child_short}:{actor}", Self::ANCESTOR)
            }
            by => format!("{}-{child_short}", by.tag()),
        }
    }

    /// What the interrupted child is told stopped it. Its own transcript reads these words, so an
    /// actor said here that was not there is a wrong record a second time over.
    pub fn stop_words(&self) -> String {
        match self {
            StopBy::Person => {
                "`job_kill` stopped this subagent; whatever it had written is incomplete"
                    .to_string()
            }
            StopBy::Parent => {
                "its parent stopped it with `job_kill`; whatever it had written is incomplete"
                    .to_string()
            }
            // Named, because the child is told who reached it, and a session below the actor can
            // only read its own transcript to find out.
            StopBy::Ancestor(actor) if actor.is_empty() => {
                "a session above its parent stopped it with `job_kill`; whatever it had written is \
                 incomplete"
                    .to_string()
            }
            StopBy::Ancestor(actor) => format!(
                "`{actor}` stopped it with `job_kill`; whatever it had written is incomplete"
            ),
            StopBy::DaemonClose => {
                "the daemon closed the session it was running under; whatever it had written is \
                 incomplete"
                    .to_string()
            }
            StopBy::DaemonStop => {
                "the daemon is going away; whatever it had written is incomplete".to_string()
            }
            StopBy::DaemonVmReap => {
                "the daemon reaped the VM it was working in; whatever it had written is incomplete"
                    .to_string()
            }
            StopBy::Unsaid => {
                "the door that stopped it did not say who; whatever it had written is incomplete"
                    .to_string()
            }
            StopBy::JobsKilled => {
                "its turn ended with a job of its own still killed under it".to_string()
            }
        }
    }

    /// Who is named in the sentence saying the stop did NOT happen. Only the door that asked can be
    /// named, and a daemon close is not a `job_kill`.
    pub fn refuser(&self) -> String {
        match self {
            StopBy::Person => "`job_kill`".to_string(),
            StopBy::Parent => "the parent's `job_kill`".to_string(),
            StopBy::Ancestor(actor) if actor.is_empty() => {
                "a session above the parent's `job_kill`".to_string()
            }
            StopBy::Ancestor(actor) => format!("`{actor}`'s `job_kill`"),
            StopBy::DaemonClose => "the daemon's close".to_string(),
            StopBy::DaemonStop => "the daemon's stop".to_string(),
            StopBy::DaemonVmReap => "the VM reap".to_string(),
            StopBy::JobsKilled => "the killed jobs".to_string(),
            StopBy::Unsaid => "the door that did not say who".to_string(),
        }
    }
}

/// Starts subagents and collects them. Starting is not running: a round's calls run in order on one
/// thread, so a blocking start would hold every call behind it for as long as the child lived,
/// which reads as a hang. A subagent is minutes of work, so starting one returns a handle.
pub trait TaskRunner: Send + Sync {
    /// Start the subtask and return the handle it can be collected by. Returns
    /// when the child is spawned, not when it is finished.
    fn start(&self, prompt: &str, spec: &TaskSpec) -> Result<String, String>;

    /// Arrange the tree, then start the child: the `task_start` door. The order is the difference
    /// from [`Self::start`], an existing path being refused here rather than by a child that never
    /// started; a runner that cannot arrange a tree refuses by name, as [`Self::kill`] does.
    fn start_worktree(
        &self,
        _prompt: &str,
        _spec: &TaskSpec,
        _worktree: &WorktreeSpec,
    ) -> Result<WorktreeHandle, String> {
        Err(
            "this session's runner cannot arrange a worktree: a `task_start` needs the \
             runner that owns the tree to create the worktree before it spawns the child, \
             and this one does not. Nothing was arranged and nothing was spawned."
                .into(),
        )
    }

    /// Where a spawned subagent has got to, waiting up to `timeout` for it to
    /// finish. A zero timeout is a poll.
    fn collect(&self, handle: &str, timeout: std::time::Duration) -> TaskStatus;

    /// Where a child has got to, for a READER (`task_result`): [`Self::collect`] by default, and a
    /// runner that records children answers from its record for one a restart left without a slot,
    /// so the listing, the single answer and `task_resume` read one state.
    fn look(&self, handle: &str, timeout: std::time::Duration) -> TaskStatus {
        self.collect(handle, timeout)
    }

    /// Whether this child has no record, and how far it got: `None` for a recorded child and for a
    /// runner that keeps no store. A keyed question, because the listing carries only the children
    /// a row was due for, while a model may name any of its children.
    fn lost(&self, _handle: &str) -> Option<LostChild> {
        None
    }

    /// This child's settlement has been read, by `task_result` or by the tool that started a
    /// helper. A runner that records children marks the record delivered, so a restart does not
    /// hand the same answer over as news. A runner that records nothing has nothing to mark.
    fn consumed(&self, _handle: &str) {}

    /// The handles this session has started, oldest first - what `task_result`
    /// lists when it is called with no handle, so a model that lost one can find
    /// it without the operator.
    fn started(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether this child is waiting for a place under the running-children cap and has not opened.
    fn queued(&self, _handle: &str) -> bool {
        false
    }

    /// Whether this child has been told to stop and has not ended yet: `job_kill` reached it - an
    /// opening child included - so it is winding down, and its state is not news about the work.
    /// A reader that had only *running* to say about it read a stop as business as usual.
    fn stopping(&self, _handle: &str) -> bool {
        false
    }

    /// The handle of a RUNNING child of this session that already answers to `slug`, when one is.
    /// A name is an address: a `task` that asked for one in use meant to reach that child, so the
    /// spawn is refused rather than renamed behind the caller's back.
    fn running_named(&self, _slug: &str) -> Option<String> {
        None
    }

    /// The children a handle or a name may resolve to, with their slugs: what [`resolve_child`]
    /// reads and what the sentences about a child label it by. The default is [`Self::started`]
    /// with no names, so a runner that keeps none resolves handles as before.
    fn children(&self) -> Vec<ChildName> {
        self.started()
            .into_iter()
            .map(|handle| ChildName {
                handle,
                slug: None,
                own: true,
                lost: None,
            })
            .collect()
    }

    /// The process tables of the children that are RUNNING right now, so a parent's job listing can
    /// say what its children are running. A child that has finished is NOT here: its jobs went with
    /// its session, and a row for a child nobody can act on is the noise this must not become.
    ///
    /// The default is none, which is what a runner that starts no processes of its own has.
    fn child_hosts(&self) -> Vec<ChildHost> {
        Vec::new()
    }

    /// The slug of one child, `None` for a child nobody named or this runner does not know.
    fn slug_of(&self, handle: &str) -> Option<String> {
        self.children()
            .into_iter()
            .find(|c| c.handle == handle)
            .and_then(|c| c.slug)
    }

    /// The session that started this one: the address a child speaks to its parent by, under
    /// [`PARENT_HANDLE`]. The upward edge lacked an address, not a door, since `task_message` takes
    /// any live id but nothing told a child the one it cannot guess.
    fn parent(&self) -> Option<String> {
        None
    }

    /// What this spawn's answer has to add about where the child really went, when the runner
    /// had to move it off a door that cannot pay onto the same model on a sibling door. `None` for
    /// the ordinary spawn - a caller that asked for `glm` and got `glm` owes nobody a sentence, and
    /// the answer already names the model it was given.
    fn moved_at_spawn(&self, _handle: &str) -> Option<String> {
        None
    }

    /// The doors this session can answer on, each with the model a bare word for it sends.
    /// `task`'s description is built from this, so a model that has been told "use X subagents" can
    /// name a door it can see instead of guessing at one and spending a spawn on it. Empty for a
    /// runner with no configuration of its own, and the description then says nothing at all.
    fn doors(&self) -> Vec<DoorOffer> {
        Vec::new()
    }

    /// What a child of this session runs on when the caller names no model: the operator's choice
    /// for this session's subagents, the tree's `[subagents] model`, else the model this session is
    /// on. `None` for a runner that cannot say, and the description then leaves the line out.
    fn children_default(&self) -> Option<String> {
        None
    }

    /// `slug · handle` for one child, or the handle - [`subagent_label`] over [`Self::slug_of`].
    fn label_of(&self, handle: &str) -> String {
        subagent_label(self.slug_of(handle).as_deref(), handle)
    }

    /// A `task_start` child has finished: its branch goes to be landed, the seam the merge queue's
    /// enqueue hangs on, and it is the runner and not the tool, which has no brief, no placement
    /// and no store. `NoBranch` is the ordinary answer for a plain `task`; `Err` is a real failure.
    fn finished(&self, handle: &str) -> Result<Finished, String> {
        let _ = handle;
        Ok(Finished::NoBranch {
            why: "this session's runner arranges no worktree, so a child of it leaves no \
                  branch to land"
                .into(),
        })
    }

    /// Stop a subagent. `Ok` is what was done, in the words the operator gets; `Err` is why it
    /// could not be. A subagent is not a process, so the kill is an interrupt of the child's turn.
    ///
    /// The door for a caller that cannot say WHO stood at it; a caller that knows (a person's tool
    /// call, an ancestor session) uses [`Self::kill_by`], so the row records rather than infers.
    fn kill(&self, handle: &str) -> Result<String, String> {
        Err(format!(
            "this session's runner cannot stop `{handle}`: a subagent is stopped by \
             interrupting the turn it is running, which only the runner that started it \
             can do. Nothing was stopped."
        ))
    }

    /// Stop one child and record WHO stopped it - the fact that decides whether the child may be
    /// brought back later, so a runner that keeps a row about the child overrides THIS one and not
    /// `kill`. The default has no row to write, so the cause is nothing to record and it forwards.
    ///
    /// A cause already recorded and FINAL is not rewritten by a later call: the row keeps the act
    /// over whatever policy reached the child afterwards, which is the rule [`StopBy::is_final`] is
    /// read by at the resume door.
    fn kill_by(&self, handle: &str, by: StopBy) -> Result<String, String> {
        let _ = by;
        self.kill(handle)
    }

    /// Say something to a session that is still working, or to a peer: the handle may name any live
    /// session. A message is not a second prompt, being an agent's utterance, so it authorises
    /// nothing. A running turn hears it at its next boundary.
    fn send(&self, handle: &str, _text: &str) -> Result<String, String> {
        Err(format!(
            "this session's runner cannot message `{handle}`: a subagent is reached through \
             the turn it is running, which only the runner that started it can do. Nothing \
             was sent."
        ))
    }

    /// Move a live subagent onto another model, in `/models`' own words, to be taken at `when`. A
    /// runner that holds no session of its own refuses: a child's model is the answer of the session
    /// that answers with it, and only the runner that started one can put a new one in place. Nothing
    /// is changed on the refusal.
    fn set_model(&self, handle: &str, _model: &str, _when: ModelWhen) -> Result<String, String> {
        Err(format!(
            "this session's runner cannot move `{handle}` to another model: a subagent answers \
             on the model its own session resolved, which only the runner that started it can \
             change. Nothing was moved, and the child is still on the model it was on."
        ))
    }

    /// Which model a child answers on, with the switch that put it there and any switch it has been
    /// told about and has not taken. The default is *nothing to say*, which is what a runner holding
    /// no session of its own answers, and the row is drawn without the clause.
    fn child_model(&self, _handle: &str) -> Option<ChildModel> {
        None
    }

    /// Stop every child this session still owns: a parent being stopped stops its children first,
    /// so the tree never leaves work computing for nobody. The children, not the subtree, so the
    /// walk down is one level per session, one result each. Not a restart policy.
    ///
    /// `by` is WHO is stopping them, and each child's row keeps the word: a daemon closing the
    /// session is not a person stopping a child, and only the second is final at the resume door.
    fn stop_all(&self, _by: StopBy) -> Vec<(String, Result<String, String>)> {
        Vec::new()
    }

    /// Wait until every child this session started has left its own thread, up to `timeout`; `true`
    /// when they all have. A child's thread is spawned detached, so nothing can tell one that has
    /// finished from one still running, and a thread still inside `libllama` at exit is a SIGSEGV.
    fn wait_for_children(&self, _timeout: std::time::Duration) -> bool {
        true
    }

    /// How many children this session started still have a thread, the ones [`Self::stop_all`]
    /// would stop. A session with any is not idle, whatever its own queue says: a child it waits on
    /// can settle at any moment and must find its parent's reader there.
    fn live_children(&self) -> usize {
        0
    }

    /// How many of this session's children have not answered yet - still on their task, as
    /// opposed to answered and idle. A child with any is not done: its
    /// answer is held until they have. Zero for a runner that keeps no slots.
    fn unsettled_children(&self) -> usize {
        0
    }

    /// Bring back the children a daemon that is gone left running, called once when this session is
    /// opened. [`RestoreMode::Resume`] brings each back, [`RestoreMode::Remind`] only reports it,
    /// so the model can resume it itself. A runner that records nothing has nothing to bring back.
    fn resume_recorded(&self, _mode: RestoreMode) -> Vec<RestartedChild> {
        Vec::new()
    }

    /// Announce the children this session ALREADY has on its own hub, as the spawn announces one -
    /// the other half of a session's open, and the one that covers the child nothing spawns:
    /// a child this daemon holds is `subagent_record::decide`'s `Leave`, so no thread runs to say
    /// it is there, and a session reopened inside one daemon drew no row for a child that had been
    /// working all along. The answer is how many were announced; a runner that keeps no records
    /// announces none.
    fn announce_children(&self) -> usize {
        0
    }

    /// Bring back ONE child a daemon that is gone left unfinished - the `task_resume` door,
    /// and the same door the automatic restore goes through. `Ok` is the sentence for the model;
    /// `Err` is why it was not brought back, with nothing spawned.
    fn resume(&self, handle: &str) -> Result<String, String> {
        Err(format!(
            "no subagent runner that records children is installed here, so `{handle}` cannot \
             be resumed. Nothing was spawned."
        ))
    }

    /// Start `handle` again on its stored session, with the prompt and spec a fresh start would
    /// get - the review queue's door for a reviewer its daemon lost, whose children are not
    /// recorded. `Ok` is the handle; `Err` is why, with nothing spawned.
    fn reopen(&self, handle: &str, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
        Err(format!(
            "this runner cannot reopen a stored child, so `{handle}` was not reopened"
        ))
    }
}

/// Whether a restart brings children back, or only says what they were doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    /// The daemon was down a short while: bring each mid-task child back.
    Resume,
    /// It was down long enough that the world may have moved on: report each child and how to
    /// bring it back with `task_resume`, and leave the decision to the model.
    Remind,
}

/// What a parent's open did with one child a previous daemon left behind - see
/// [`TaskRunner::resume_recorded`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartedChild {
    /// The child's handle, which is also its session id.
    pub handle: String,
    /// The subtask's first line, for the sentence a person reads.
    pub title: String,
    pub fate: RestartFate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartFate {
    /// It was mid-task, and it is running again in its own session.
    Resumed,
    /// It had already settled and its parent had not been handed the settlement: it is handed
    /// over now, and nothing is respawned.
    Settled,
    /// It was mid-task and was NOT brought back; `why` is the sentence.
    NotResumed { why: String },
    /// It was mid-task, the daemon was down past the restore threshold, and it was left for the
    /// model to bring back (`task_resume`) - where it was working, so the reminder can say.
    Reminded {
        worktree: Option<String>,
        branch: Option<String>,
    },
}

/// The default: no runner, and it says so rather than pretending to have run.
pub struct NoTaskRunner;

impl TaskRunner for NoTaskRunner {
    fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
        Err("no subagent runner is installed in this session".into())
    }

    fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
        TaskStatus::Unknown
    }
}

pub struct TaskTool {
    runner: Arc<dyn TaskRunner>,
    /// The firecode CLI a `where: firecode` call is checked against, when the caller names one;
    /// `None` is the host's answer ([`crate::firecode::firecode_available`]). A field and not an
    /// environment variable, which a test setting it would race against every other reader.
    firecode_bin: Option<std::path::PathBuf>,
    /// The machines `where: "host:NAME"` may name. `None` is [`crate::remote::Hosts::load`], which
    /// reads the operator's file, the only place a host may be declared. A field so a test says
    /// which file without an environment variable that would race the other readers of it.
    hosts: Option<crate::remote::Hosts>,
    /// The provider doors a refusal names when the caller typed one where a host belongs - see
    /// [`TaskTool::with_providers`]. `None` is [`crate::providers::names`], the operator's file.
    providers: Option<Vec<String>>,
    /// The box's VM slots a `where: firecode` call is asked about - see
    /// [`TaskTool::with_capacity`]. `None` is no facts, which moves nothing: a registry built by
    /// hand boots as it always did instead of reading `/sys/class/net` on the machine the test
    /// runs on. The daemon passes the real taps.
    capacity: Option<Arc<dyn VmCapacity>>,
    /// The skills corpus a call's `skills` names are checked against. `None` in a registry a
    /// test built by hand: a call that names one is then refused rather than spawned with a
    /// list nothing could vouch for.
    skills: Option<Arc<crate::builtins::skill::SkillRegistry>>,
    /// The roles this seat may start, with the one line each. The description lists them, so a
    /// role the model cannot have is a name it never asks for; empty is a registry built without
    /// a daemon behind it, where no list is written into the prompt.
    roles: Vec<RoleOffer>,
}

impl TaskTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskTool {
            runner,
            firecode_bin: None,
            hosts: None,
            providers: None,
            capacity: None,
            skills: None,
            roles: Vec::new(),
        }
    }

    /// The profiles this seat may start - the same list [`TaskReach`] enforces, said in the
    /// description so the model chooses from it rather than learning it from a refusal.
    pub fn with_roles(mut self, roles: Vec<RoleOffer>) -> Self {
        self.roles = roles;
        self
    }

    /// Read a call's `skills` against `skills` rather than refusing the argument outright.
    pub fn with_skills(mut self, skills: Arc<crate::builtins::skill::SkillRegistry>) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Check `where: firecode` against `bin` rather than the host's `$FIRECODE_BIN`/PATH.
    pub fn with_firecode_bin(mut self, bin: impl Into<std::path::PathBuf>) -> Self {
        self.firecode_bin = Some(bin.into());
        self
    }

    /// Ask `capacity` whether this box has a free VM tap before a `where: firecode` child commits
    /// to a boot. Production passes [`crate::firecode::taps::Here`]; a test passes the count it
    /// wants, so the placement is decided on a stated answer and not on the box.
    pub fn with_capacity(mut self, capacity: Arc<dyn VmCapacity>) -> Self {
        self.capacity = Some(capacity);
        self
    }

    /// Read `where: "host:NAME"` against `hosts` rather than the operator's file.
    pub fn with_hosts(mut self, hosts: crate::remote::Hosts) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// Say these are the provider doors rather than reading `providers.toml`, so a test can name
    /// the door that a `where: <provider>` mistake collides with.
    pub fn with_providers(mut self, providers: Vec<String>) -> Self {
        self.providers = Some(providers);
        self
    }

    /// `task`'s own opening prose: static, so it stays in the shared prefix.
    fn description_head() -> &'static str {
        "Start a subagent subtask. Give `prompt`; optionally `role` (permitted roles below), \
         `access` (narrow below your permissions: `read-only`, or comma-separated \
         `no-write`, `no-exec`, `no-network`; never widens), `where` (`host` default, \
         `firecode` VM, or `host:NAME`), and `model` (`local` or `PROVIDER/MODEL`; unknown \
         names refuse at spawn). Returns at once with a handle while the child runs. "
    }

    /// `task`'s own closing prose: static too.
    fn description_tail() -> String {
        format!(
            "{} `task_result` shows its state or re-reads its answer. When the work is in \
              ANOTHER repository, give `worktree`: the child opens there as its own project, \
              read-write with no card, and that repository's main checkout is readable; in \
              yours every file of its work would be outside its view. **A child that writes \
              code must be told to END with the repository's own format check (`sh \
              scripts/check-fmt.sh <the ref it was cut from>` in this tree)**, and `cargo test \
              --workspace --no-run` when it changes a type's SHAPE: a tested child can still \
              be unformatted or break callers it never ran.",
            super::DELIVERED
        )
    }

    /// The configured tail: roles and the doors this box answers on go last so a box's doors
    /// do not split the shared prose. Both are operator data the clause-6 lint must not judge.
    fn description_config(&self) -> String {
        // The roles are the seat's; listing them lets a model choose one instead of learning from
        // a refusal. A description is prompt bytes, so nothing is written with no daemon behind
        // the registry, and a fixture's `task` then refuses every name, which is true there.
        let roles = if self.roles.is_empty() {
            String::new()
        } else {
            let rows: Vec<String> = self
                .roles
                .iter()
                .map(|r| format!("{} — {}", r.name, r.purpose))
                .collect();
            format!(
                " The roles this seat may start, and what each is for: {}. `role` defaults to \
                 `{}`.",
                rows.join("; "),
                self.roles
                    .iter()
                    .find(|r| r.name == "coder")
                    .map(|r| r.name.as_str())
                    .unwrap_or(self.roles[0].name.as_str())
            )
        };
        // And the doors, with the model a bare word for each sends. A model told "use darwin
        // subagents" had no way to see which door that is: it read the word as a machine, tried
        // `local`, and then `darwin/darwin`, which died of `404 Unknown model id`. Three spawns for
        // one line. The runner answers live, so a door appended to providers.toml is here.
        let doors = {
            let doors = self.runner.doors();
            if doors.is_empty() {
                String::new()
            } else {
                let rows: Vec<String> = doors.iter().map(DoorOffer::spec).collect();
                let default = self
                    .runner
                    .children_default()
                    .unwrap_or_else(|| "the model this session is on".to_string());
                format!(
                    " The doors this box can answer on, each with the model a bare word for it \
                     sends: {}. Children default to `{default}`; `model` names one of those, and a \
                     name no door answers to is refused before a child starts.",
                    rows.join(", ")
                )
            }
        };
        roles + &doors
    }

    /// The schema with the two operator-data pieces passed in: the real ones for a call's own
    /// `schema`, and the build's fixed substitutes for `head_schema`.
    fn schema_with(&self, role: String, config: String) -> ToolSchema {
        let description = format!(
            "{}{}{}",
            Self::description_head(),
            Self::description_tail(),
            config
        );
        ToolSchema::new(
            "task",
            description,
            json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "description": "The subtask for the subagent."},
                    "role": {"type": "string", "description": role},
                    "access": {"type": "string", "description": "Narrow below your own permissions: `read-only` (no write, exec or network), or comma-separated `no-write`, `no-exec`, `no-network`. Omit to inherit; never widens. **`read-only` removes `bash`, so a reviewer cannot run `git status` or `git diff`; pass `no-write` instead** to keep the shell."},
                    "where": {"type": "string", "description": "`host` (default: your own boundary), `firecode` (a VM copy of this workspace, permission checks off inside, when a tap is free - else this box, and the answer says which), or `host:NAME` (a declared machine: tools run over ssh, model stays here). Call `hosts` to list machines and `hosts {probe: true}` for load. Placement never changes permissions."},
                    "verify": {"type": "string", "description": "With `where: firecode`: a shell command run in the child's project AFTER it finishes and before the VM stops; its exit status is the verdict, reported with its log. Refused otherwise."},
                    "repo": {"type": "string", "description": "With `where: firecode`: the repository the VM copies (relative or absolute). Required when the session root holds several; refused otherwise."},
                    "worktree": {"type": "string", "description": "For work in ANOTHER repository: an existing checkout (absolute or relative to the session root) or a path to create as a worktree of `repository` on `branch`. The child opens there as its own project, read-write with no card; the main checkout is readable. Refused with a VM placement."},
                    "repository": {"type": "string", "description": "With `worktree` to CREATE: repository to cut from (relative or absolute); refuses a path that already exists."},
                    "branch": {"type": "string", "description": "With `worktree` and `repository`: branch to cut on. Omit for `agent/<slug>`."},
                    "model": {"type": "string", "description": "Run the child on another model: `local`, `PROVIDER/MODEL`, or `claude[/MODEL]` (Claude Code runs the child and its own tools on this box; a root at automode or allow-all, no `access`, no VM). Unknown names refuse at spawn."},
                    "slug": {"type": "string", "description": "A short child name (letters, digits, `-`) accepted by `task_result`, `task_message` and `job_kill` in place of the handle; defaults to a unique derivation from the prompt."},
                    "wake": {"type": "string", "enum": ["now", "later"], "description": WAKE_ARG},
                    "skills": {"type": "array", "items": {"type": "string"}, "description": "Skills preloaded into this child's prompt in addition to the index; an unknown name refuses before the child starts."},
                    "perimeter": {"type": "string", "description": "`[perimeter.<name>]` from `leticode.toml`; the child starts from YOUR perimeter and may only narrow it. Wider access needs `widen` (a card for the operator)."},
                    "widen": widen_arg()
                },
                "required": ["prompt"]
            }),
            // `Session`, not `Exec`: `task` runs no host command itself, delegating to a child turn
            // whose own gate governs its calls. As `Exec` it would hit the rule that exec always
            // asks, and a subagent that could not be spawned without a head would never run.
            Access::Session,
        )
    }
}

/// The `wake` argument's description, the same for `task` and `task_start` (`task_start`
/// had none, while its result promised a delivery `wake` decides).
const WAKE_ARG: &str = "`later`: no wake needed — answer shows at your next turn and `wait` does \
     not hold on it. `now`: wake the moment it finishes, even mid-turn. Absent: its end wakes \
     you.";

impl Tool for TaskTool {
    fn head_schema(&self) -> ToolSchema {
        self.schema_with(HEAD_ROLE_ARG.to_string(), String::new())
    }

    fn schema(&self) -> ToolSchema {
        self.schema_with(role_arg(&self.roles), self.description_config())
    }

    /// The lint judges only `task`'s own prose: the roles and model doors it lists are operator
    /// data, and a version or year in a configured model name must never stop a daemon starting.
    fn description_to_lint(&self, _schema: &ToolSchema) -> String {
        format!("{}{}", Self::description_head(), Self::description_tail())
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(prompt) = args.get("prompt").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task needs a prompt",
                "call `task` with `prompt` set to the subtask.",
            );
        };
        let role = args.get("role").and_then(|v| v.as_str()).unwrap_or("coder");
        // The role is checked HERE, against this seat's own list, before anything is composed: an
        // unknown name is a fact about the call, and the answer names the roles it could have had.
        // The spawn checks it again - this door is not the only one (`task_start`, a resume).
        if let Some(refused) = role_refusal(&self.roles, role) {
            return refused;
        }
        let downgrade = match args.get("access").and_then(|v| v.as_str()) {
            None => Downgrade::none(),
            Some(a) => match Downgrade::parse(a) {
                Ok(d) => d,
                Err(e) => {
                    return Invocation::failed(
                        "`access` was not understood",
                        format!("{e}. Nothing was spawned."),
                    );
                }
            },
        };
        let asked_where = match placement_arg(
            args,
            self.firecode_bin.as_deref(),
            &hosts_of(&self.hosts),
            &providers_of(&self.providers),
            self.capacity.as_deref(),
        ) {
            Ok(w) => w,
            Err(refused) => return refused,
        };
        let placement = asked_where.placement;
        let placement_asked = asked_where.asked;
        // Why the child is not where the caller asked for it, when it is not. Said in the answer
        // below: a parent that is not told goes on believing the work runs in a VM.
        let moved_off = asked_where.moved;
        let vm_verify = match verify_arg(args, &placement, moved_off.as_deref()) {
            Ok(v) => v,
            Err(refused) => return refused,
        };
        // The repository a VM copies, when the model names one - only for a VM.
        let vm_repo = args
            .get("repo")
            .and_then(|v| v.as_str())
            .map(|r| r.trim().trim_end_matches('/').to_string())
            .filter(|r| !r.is_empty() && r != ".")
            .map(std::path::PathBuf::from);
        if vm_repo.is_some() && placement != Placement::Firecode {
            return Invocation::failed(
                "`repo` names the repository a VM copies, and this child is not placed in one",
                match &moved_off {
                    Some(said) => format!(
                        "this box moved the child off the VM it asked for: {said}. Nothing was \
                         spawned. Drop `repo`, or start again when a tap is free."
                    ),
                    None => "add `where: firecode`, or drop `repo` — a child on the host works \
                             in your own tree, and `task_start` takes `repo` for a worktree."
                        .to_string(),
                },
            );
        }
        // When the child's answer reaches the model - refused by name before anything
        // spawns, as `bash` does.
        let wake = match super::bash::wake_arg(args) {
            Ok(w) => w,
            Err(refused) => return refused,
        };
        // The child's name, when the caller gave one: held to `task_start`'s rule for a slug,
        // so one name is spelled one way whichever tool started the child. Absent, the runner
        // derives it from the prompt as `task_start` does.
        let slug = args
            .get("slug")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(s) = &slug
            && let Some(why) = slug_refusal(s)
        {
            return Invocation::failed(
                format!("the slug `{s}` is not a name"),
                format!("{why} Nothing was spawned."),
            );
        }
        // The skills, checked before anything is spawned. A name nothing answers to would
        // otherwise be a child that boots without the instructions its parent named, which is
        // the silent-provenance defect this file refuses everywhere else.
        let skills = match args.get("skills").and_then(|v| v.as_array()) {
            None => Vec::new(),
            Some(items) => {
                let named: Vec<String> = items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let Some(registry) = &self.skills else {
                    return Invocation::failed(
                        "`skills` cannot be checked here",
                        "this registry seats no skill corpus, so no name can be vouched for and                          nothing was spawned. Drop `skills`.",
                    );
                };
                let unknown: Vec<&str> = named
                    .iter()
                    .filter(|n| registry.load_any(n).is_err())
                    .map(String::as_str)
                    .collect();
                if !unknown.is_empty() {
                    let here = registry
                        .index_rows()
                        .0
                        .iter()
                        .map(|r| r.name.clone())
                        .collect::<Vec<_>>();
                    return Invocation::failed(
                        format!(
                            "no skill named {} — the skills here are {}",
                            unknown.join(", "),
                            if here.is_empty() {
                                "none".to_string()
                            } else {
                                here.join(", ")
                            }
                        ),
                        "`skill` action=\"list\" shows every one; nothing was spawned.",
                    );
                }
                named
            }
        };
        // What this child sees, checked before anything is spawned: its perimeter is composed from
        // this session's own and may only narrow it, and anything wider is a card.
        let (perimeter, widen, widen_because) = match perimeter_args(ctx, args) {
            Ok(p) => p,
            Err(refused) => return refused,
        };
        // A child placed in a tree of its OWN, when the parent's work is elsewhere: `worktree`
        // names a checkout that is already there, or a path to create as a worktree of
        // `repository` on `branch`. A child born in the parent's project while its work is in
        // another repository sees none of its own files.
        let worktree = args
            .get("worktree")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let repository = args
            .get("repository")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let branch = args
            .get("branch")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if worktree.is_none() && (repository.is_some() || branch.is_some()) {
            return Invocation::failed(
                "`repository` and `branch` name the tree a `worktree` is cut from, and none was given",
                "nothing was spawned. Name the `worktree` the child should work in, or drop both \
                 and the child works in your own workspace."
                    .to_string(),
            );
        }
        if worktree.is_some() && placement.is_vm() {
            return Invocation::failed(
                "a VM child works on a copy of one tree, so a `worktree` cannot be what it works in",
                "the VM copies a tree and the child's commits stay in the copy, so a worktree \
                 arranged here would be a tree nothing runs in. Nothing was spawned. Drop \
                 `worktree` for this placement."
                    .to_string(),
            );
        }
        // The slug the child was named, kept for a worktree: it is also the branch's name.
        let named_slug = slug.clone().unwrap_or_default();
        let spec = TaskSpec {
            role: role.to_string(),
            downgrade,
            placement,
            placement_asked,
            perimeter,
            widen,
            widen_because,
            // A `task` call names nobody whose point the child takes: the review queue is the
            // one caller that does, and it does not come through this door.
            point_of: None,
            model: args
                .get("model")
                .and_then(|v| v.as_str())
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            // A plain `task` works in the parent's workspace: no worktree is arranged.
            worktree: None,
            // And a VM placement copies that workspace's own copy source, which is the repository
            // it is about whenever there is one to name, or the one the model NAMES with `repo`: a
            // VM holds one repository. The spawn refuses one that is not a repository.
            vm_source: vm_repo,
            vm_verify,
            slug,
            // A child the model started is the model's, never a tool's helper.
            helper: false,
            skills,
        };
        let (handle, placed) = match worktree {
            None => match self.runner.start(prompt, &spec) {
                Ok(h) => (h, None),
                Err(e) => return Invocation::failed(e, "the subagent did not start."),
            },
            Some(at) => {
                let request = WorktreeSpec {
                    slug: named_slug,
                    base: None,
                    main_tree: false,
                    repo: repository.map(str::to_string),
                    path: Some(at.to_string()),
                    branch: branch.map(str::to_string),
                };
                match self.runner.start_worktree(prompt, &spec, &request) {
                    Ok(h) => (h.handle, Some(h.placement)),
                    Err(e) => return Invocation::failed(e, "the subagent did not start."),
                }
            }
        };
        // The name the runner gave it, for every sentence below: `slug · handle`.
        let label = self.runner.label_of(&handle);
        ctx.progress(format!("subagent {label} started"));
        if let Some(w) = wake {
            ctx.want_completion(&handle, w);
        }
        // Where a placed child works, named in the answer: a caller who asked for another
        // repository's tree has to be able to check that is where the child is.
        let place = match &placed {
            Some(p) => format!(
                "  path: {}\n  branch: {}\n  base: {}\n",
                p.path, p.branch, p.base_sha
            ),
            None => String::new(),
        };
        // Where the child really went, when the runner had to move off a door that cannot
        // pay. The answer names the model the CALLER asked for above, so the two lines together say
        // both halves - and a caller who is not told would go on believing the child is on the door
        // it named.
        let moved = match self.runner.moved_at_spawn(&handle) {
            Some(said) => format!("\n\n{said}"),
            None => String::new(),
        };
        // And the same for a placement this box moved: the child is not in the VM its parent
        // briefed it for, and the sentence names the fact that moved it.
        let off_vm = match &moved_off {
            Some(said) => format!("  placement: {said}, so the child runs on this box.\n"),
            None => String::new(),
        };
        // A child in a tree of its own sees that tree only, so a brief that points it at a sibling's
        // artifacts is refused reads the parent never hears about.
        let child_root = match &placed {
            Some(p) => p.path.clone(),
            None => ctx.backend.workspace_path().unwrap_or_default(),
        };
        let unseen = outside_the_childs_view_line(&outside_the_childs_view(
            prompt,
            ctx.backend,
            &child_root,
        ));
        // `Backgrounded`, not `Ok`: the outcome names a fact about the world, this is running and
        // has not answered yet, and an `Ok` here would be grounding for an answer nothing produced.
        Invocation::backgrounded(
            handle.clone(),
            std::time::Duration::ZERO,
            letibot_transcript::Backgrounding::Asked,
            format!(
                "`task_result` with task=\"{handle}\" shows where it has got to.{}",
                crate::builtins::todo::attach_now(ctx, "child", &handle)
            ),
            format!(
                // Running and unwaited is the envelope's; the `task_result` call is `next`'s.
                "started subagent `{label}` as `{}`.\n  subtask: {}\n{place}{off_vm}\n{}",
                match &spec.model {
                    // The model is named when the child was given one - a spawn that
                    // prints only the role would leave the reader to guess which model is
                    // answering, and the whole point of the argument is that they chose.
                    Some(m) => format!("{m} (as a {})", spec.role),
                    None => spec.role.clone(),
                },
                first_line(prompt),
                super::DELIVERED,
            ) + &queued_line(self.runner.as_ref(), &handle)
                + &moved
                + &unseen,
        )
    }
}

/// The line a spawn's answer adds when the child is waiting for a place rather than running.
fn queued_line(runner: &dyn TaskRunner, handle: &str) -> String {
    if runner.queued(handle) {
        "\n\nIt is QUEUED: the `[subagents]` running cap is full, and it starts by itself when a \
         running child finishes. `job_kill` takes it out of the queue."
            .to_string()
    } else {
        String::new()
    }
}

/// The `widen` argument, one object so the reason and the grants cannot arrive apart: a card
/// without a reason is a card nobody can answer.
fn widen_arg() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "description": "What the child needs BEYOND your perimeter, and why; anything you do not \
                         already hold goes to the operator as a card, even at allow-all. Applies \
                         only to this child; its own children inherit at most it.",
        "properties": {
            "grants_ro": {"type": "array", "items": {"type": "string"}, "description": "Paths this child may read, `~/` or absolute."},
            "grants_rw": {"type": "array", "items": {"type": "string"}, "description": "Paths this child may write, `~/` or absolute."},
            "secrets": {"type": "array", "items": {"type": "string"}, "description": "Named secrets it may carry: `github`."},
            "because": {"type": "string", "description": "The reason, in your words: what the child cannot do without this."}
        },
        "required": ["because"]
    })
}

/// What a spawn says about its child's perimeter: the `[perimeter.<name>]` table it names, the
/// grants that table does not cover, and the reason. A widening is asked of the operator HERE,
/// before anything is spawned, so a refusal spawns nothing at all.
#[allow(clippy::result_large_err, clippy::type_complexity)] // Invocation is the failed row the caller shows
fn perimeter_args(
    ctx: &InvokeCtx<'_>,
    args: &serde_json::Value,
) -> Result<(Option<String>, Vec<WidenItem>, Option<String>), Invocation> {
    let named = args
        .get("perimeter")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(n) = &named
        && n == TOP_LEVEL
    {
        return Err(Invocation::failed(
            format!("`{n}` is the top level's own perimeter, and a child is never on it"),
            "a child starts from your perimeter at the tight level and may only narrow it. Name \
             a `[perimeter.<name>]` table, or leave `perimeter` out. Nothing was spawned."
                .to_string(),
        ));
    }
    let Some(widen) = args.get("widen") else {
        return Ok((named, Vec::new(), None));
    };
    let list = |key: &str| -> Result<Vec<String>, Invocation> {
        let bad = || {
            Invocation::failed(
                format!("`widen.{key}` is a list of strings"),
                "nothing was spawned.",
            )
        };
        match widen.get(key) {
            None => Ok(Vec::new()),
            Some(v) => v
                .as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|x| x.as_str().map(str::to_string).ok_or_else(bad))
                .collect(),
        }
    };
    let grants_ro = list("grants_ro")?;
    let grants_rw = list("grants_rw")?;
    let mut secrets = Vec::new();
    for name in list("secrets")? {
        let Some(s) = Secret::parse(&name) else {
            return Err(Invocation::failed(
                format!("`{name}` is not a secret this build knows"),
                format!(
                    "the names are: {}. Nothing was spawned.",
                    Secret::ALL
                        .iter()
                        .map(|s| s.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        };
        secrets.push(s);
    }
    let because = widen
        .get("because")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let want = Widen {
        grants_ro,
        grants_rw,
        secrets,
        because: because.clone(),
        from: None,
    };
    if want.is_empty() {
        return Ok((named, Vec::new(), because));
    }
    let Some(because) = because else {
        return Err(Invocation::failed(
            "`widen` needs a `because`",
            "widening a perimeter is put to the operator as a card, and a card without a reason \
             is one nobody can answer. Nothing was spawned."
                .to_string(),
        ));
    };
    let Some(parent) = ctx.perimeter() else {
        return Err(Invocation::failed(
            "`widen` needs this session's own perimeter, and this runtime has none",
            "the daemon opens a session with the perimeter its config gives it; without one \
             nothing can be said to be wider. Nothing was spawned."
                .to_string(),
        ));
    };
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let items = parent.widening(&want, &home).map_err(|why| {
        Invocation::failed(
            "that widening is not one this build would grant",
            format!("{why}. Nothing was spawned."),
        )
    })?;
    if items.is_empty() {
        return Ok((named, items, Some(because)));
    }
    let child = named.clone().unwrap_or_else(|| SUBAGENT.to_string());
    let ask = parent.ask(&child, &items, Some(&because));
    match ctx.grant_perimeter(&ask) {
        PerimeterGrant::Granted => Ok((named, items, Some(because))),
        PerimeterGrant::Refused(why) => Err(Invocation::failed(
            "the operator refused this widening, so nothing was spawned",
            format!(
                "the child would have been WIDER than this session's `{}` perimeter: {}. The \
                 refusal, in their words: {why}",
                parent.name,
                items
                    .iter()
                    .map(|i| i.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        PerimeterGrant::NotAsked => Err(Invocation::failed(
            "nobody could be asked whether this child may be wider than its parent",
            format!(
                "it asks for {} beyond this session's `{}` perimeter. Widening a perimeter is \
                 the operator's call and not a mode's, so it does not happen on a question \
                 nobody answered. Nothing was spawned.",
                items
                    .iter()
                    .map(|i| i.label())
                    .collect::<Vec<_>>()
                    .join(", "),
                parent.name
            ),
        )),
    }
}

/// The operator's hosts as this call sees them: the one a test handed in, or the file.
fn hosts_of(given: &Option<crate::remote::Hosts>) -> crate::remote::Hosts {
    match given {
        Some(h) => h.clone(),
        None => crate::remote::Hosts::load(),
    }
}

/// The provider doors as this call sees them: the ones a test handed in, or the file. Read the way
/// [`hosts_of`] reads the hosts, because the two are one question - which file knows this word.
fn providers_of(given: &Option<Vec<String>>) -> Vec<String> {
    match given {
        Some(p) => p.clone(),
        None => crate::providers::names(),
    }
}

/// The subtask's first line, for a one-line echo. The whole prompt back would be
/// the model's own bytes returned to it as a result.
fn first_line(prompt: &str) -> String {
    let l = prompt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if l.chars().count() <= 100 {
        return l.to_string();
    }
    format!("{}…", l.chars().take(100).collect::<String>())
}

/// `task_start`: arrange a subagent's placement before it spawns it. Placement lives in the tool,
/// not in the caller's memory: the worktree is created first, an existing path is refused by name,
/// and only then does the child start in the tree just made.
pub struct TaskStartTool {
    runner: Arc<dyn TaskRunner>,
    /// The firecode CLI a `where: firecode` call is checked against - see
    /// [`TaskTool::with_firecode_bin`].
    firecode_bin: Option<std::path::PathBuf>,
    /// The machines `where: "host:NAME"` may name - see [`TaskTool::with_hosts`].
    hosts: Option<crate::remote::Hosts>,
    /// The provider doors a refusal names - see [`TaskTool::with_providers`].
    providers: Option<Vec<String>>,
    /// The box's VM slots a `where: firecode` call is asked about - see
    /// [`TaskTool::with_capacity`]; `None` is no facts, which moves nothing.
    capacity: Option<Arc<dyn VmCapacity>>,
    /// The skills corpus a call's `skills` names are checked against - see
    /// [`TaskTool::with_skills`].
    skills: Option<Arc<crate::builtins::skill::SkillRegistry>>,
    /// The roles this seat may start - see [`TaskTool::with_roles`].
    roles: Vec<RoleOffer>,
}

impl TaskStartTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskStartTool {
            runner,
            firecode_bin: None,
            hosts: None,
            providers: None,
            capacity: None,
            skills: None,
            roles: Vec::new(),
        }
    }

    /// The profiles this seat may start - see [`TaskTool::with_roles`].
    pub fn with_roles(mut self, roles: Vec<RoleOffer>) -> Self {
        self.roles = roles;
        self
    }

    /// Check `where: firecode` against `bin` rather than the host's `$FIRECODE_BIN`/PATH.
    pub fn with_firecode_bin(mut self, bin: impl Into<std::path::PathBuf>) -> Self {
        self.firecode_bin = Some(bin.into());
        self
    }

    /// Ask `capacity` whether this box has a free VM tap before a `where: firecode` child commits
    /// to a boot - see [`TaskTool::with_capacity`].
    pub fn with_capacity(mut self, capacity: Arc<dyn VmCapacity>) -> Self {
        self.capacity = Some(capacity);
        self
    }

    /// Read a call's `skills` against `skills` rather than refusing the argument outright.
    pub fn with_skills(mut self, skills: Arc<crate::builtins::skill::SkillRegistry>) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Read `where: "host:NAME"` against `hosts` rather than the operator's file.
    pub fn with_hosts(mut self, hosts: crate::remote::Hosts) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// Say these are the provider doors rather than reading `providers.toml` - see
    /// [`TaskTool::with_providers`].
    pub fn with_providers(mut self, providers: Vec<String>) -> Self {
        self.providers = Some(providers);
        self
    }

    fn schema_with(&self, role: String) -> ToolSchema {
        ToolSchema::new(
            "task_start",
            "Arrange a subagent's placement BEFORE spawn: create a git worktree, then start it \
             there. Give `prompt`; optionally `role`, `access`, `where`, `model` as for `task`, \
             plus `base` (cut from: `target` default, `head` or a ref), `slug` (worktree/branch name, derived \
             from prompt), `main_tree` (use the main checkout; the exception), `worktree`, \
             `branch` and `repo`. By default the child gets a fresh worktree `agent-<slug>` — \
             under the project's `worktrees` folder when the repository lives in one, else \
             `.claude/worktrees` — on branch `agent/<slug>`, sharing the main tree's cargo build \
             cache; an existing path refuses by name and spawns nothing. The branch is NEVER \
             pushed; a merge queue lands it. Correct a child in the wrong PLACE with \
             `task_message`, not killing. "
                .to_string()
                + super::DELIVERED
                + " `task_result` shows its state or re-reads its answer.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "description": "The subtask for the subagent."},
                    "role": {"type": "string", "description": role},
                    "access": {"type": "string", "description": "Narrow below your own permissions: `read-only` (no write, exec or network), or comma-separated `no-write`, `no-exec`, `no-network`. Omit to inherit; never widens. **`read-only` removes `bash`, so a reviewer cannot run `git status` or `git diff`; pass `no-write` instead** to keep the shell."},
                    "where": {"type": "string", "description": "`host` (default: your own boundary), `firecode` (a VM copy of this workspace, permission checks off inside, when a tap is free - else this box, and the answer says which), or `host:NAME` (a declared machine: tools run over ssh, model stays here). Call `hosts` to list machines and `hosts {probe: true}` for load. Placement never changes permissions."},
                    "verify": {"type": "string", "description": "With `where: firecode`: a shell command run in the child's project AFTER it finishes and before the VM stops; its exit status is the verdict, reported with its log. Refused otherwise."},
                    "model": {"type": "string", "description": "Run the child on another model: `local`, `PROVIDER/MODEL`, or `claude[/MODEL]` (Claude Code runs the child and its own tools on this box; a root at automode or allow-all, no `access`, no VM). Unknown names refuse at spawn."},
                    "base": {"type": "string", "description": "Where the branch is cut from: `target` (default, the repository's queue target - `origin/<target>` after a fetch, else the local branch), `head` (the checkout's HEAD), or a ref."},
                    "slug": {"type": "string", "description": "Slug naming the worktree and branch; default derived from the prompt."},
                    "main_tree": {"type": "boolean", "description": "Work in the main checkout instead of a fresh worktree. The exception; off by default."},
                    "worktree": {"type": "string", "description": "Where to put the tree when the default place is not wanted: absolute or relative to the session root. An existing path must be a checkout and is used as it stands (own branch/HEAD, nothing created); a missing path is cut as a worktree of `repo` on `branch`."},
                    "branch": {"type": "string", "description": "Branch the created worktree is cut on; default `agent/<slug>`."},
                    "repo": {"type": "string", "description": "Repository to work in when it is not the one the session root is in (a session above its repositories names one); relative or absolute."},
                    "wake": {"type": "string", "enum": ["now", "later"], "description": WAKE_ARG},
                    "skills": {"type": "array", "items": {"type": "string"}, "description": "Skills preloaded into this child's prompt in addition to the index; an unknown name refuses before the child starts."},
                    "perimeter": {"type": "string", "description": "`[perimeter.<name>]` from `leticode.toml`; the child starts from YOUR perimeter and may only narrow it. Wider access needs `widen` (a card for the operator)."},
                    "widen": widen_arg()
                },
                "required": ["prompt"]
            }),
            // `Session`, exactly as `task` is: this arranges a tree and delegates to a child turn
            // whose own gate governs its write, exec and network calls. The git work happens in the
            // runner; this layer has no git and no exec.
            Access::Session,
        )
    }
}

impl Tool for TaskStartTool {
    fn head_schema(&self) -> ToolSchema {
        self.schema_with(HEAD_ROLE_ARG.to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.schema_with(role_arg(&self.roles))
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(prompt) = args.get("prompt").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_start needs a prompt",
                "call `task_start` with `prompt` set to the subtask.",
            );
        };
        let role = args.get("role").and_then(|v| v.as_str()).unwrap_or("coder");
        // Same list, same refusal: `task_start` is `task` with a worktree arranged first.
        if let Some(refused) = role_refusal(&self.roles, role) {
            return refused;
        }
        let downgrade = match args.get("access").and_then(|v| v.as_str()) {
            None => Downgrade::none(),
            Some(a) => match Downgrade::parse(a) {
                Ok(d) => d,
                Err(e) => {
                    return Invocation::failed(
                        "`access` was not understood",
                        format!("{e}. Nothing was arranged and nothing was spawned."),
                    );
                }
            },
        };
        // Checked before the worktree is arranged: a refusal here leaves nothing behind.
        let firecode = self.firecode_bin.as_deref();
        let asked_where = match placement_arg(
            args,
            firecode,
            &hosts_of(&self.hosts),
            &providers_of(&self.providers),
            self.capacity.as_deref(),
        ) {
            Ok(w) => w,
            Err(refused) => return refused,
        };
        let placement = asked_where.placement;
        let placement_asked = asked_where.asked;
        // The child moved off the VM it asked for, and the fact that moved it, said in the answer.
        let moved_off = asked_where.moved;
        let vm_verify = match verify_arg(args, &placement, moved_off.as_deref()) {
            Ok(v) => v,
            Err(refused) => return refused,
        };
        // `task_start` takes `wake` as `task` does, refused by name before anything is
        // arranged.
        let wake = match super::bash::wake_arg(args) {
            Ok(w) => w,
            Err(refused) => return refused,
        };
        let model = args
            .get("model")
            .and_then(|v| v.as_str())
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        let base = args
            .get("base")
            .and_then(|v| v.as_str())
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        let slug_arg = args
            .get("slug")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let main_tree = args
            .get("main_tree")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let repo = args
            .get("repo")
            .and_then(|v| v.as_str())
            .map(|r| r.trim().trim_end_matches('/').to_string())
            .filter(|r| !r.is_empty() && r != ".");
        // Where to put the tree, when the caller does not want the default place: the door a parent
        // briefing work in ANOTHER repository uses.
        let at = args
            .get("worktree")
            .and_then(|v| v.as_str())
            .map(|p| p.trim().trim_end_matches('/').to_string())
            .filter(|p| !p.is_empty());
        let cut_on = args
            .get("branch")
            .and_then(|v| v.as_str())
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());

        // The two name different trees, and a spawn that quietly picked one would work in the tree
        // the caller did not choose.
        if main_tree && at.is_some() {
            return Invocation::failed(
                "`main_tree` and `worktree` name two different trees",
                "nothing was arranged and nothing was spawned. `main_tree` is *work in the main \
                 checkout, here*; `worktree` is *work in that tree*. Name one of them."
                    .to_string(),
            );
        }
        // A VM child works on a COPY of the tree, so a worktree arranged here is not the tree its
        // commits land in. `main_tree` promises no branch, so it is not this case.
        if placement.is_vm() && !main_tree {
            // A guest on a declared host comes home as a remote branch, so the reason is that
            // branch and not "nothing to enqueue" - that sentence is this box's VM alone.
            let why = match &placement {
                Placement::RemoteVm(host) => format!(
                    "the child works inside a firecode VM on {host}, and what it commits comes \
                     back here as the branch `remote/{host}/<its short id>` when the VM stops - \
                     not into a worktree arranged here, so `agent/<slug>` would stay at its base"
                ),
                _ => "a VM works on a copy of this tree, so the child's commits stay in the copy \
                      and the branch `agent/<slug>` never leaves its base, with nothing to \
                      enqueue for review"
                    .to_string(),
            };
            return Invocation::failed(
                "task_start cannot arrange a worktree for a child in a VM",
                format!(
                    "{why}. Use `task` with the same `where`, whose completion says where the \
                     work comes back. Nothing was arranged and nothing was spawned."
                ),
            );
        }

        // The slug, derived from the prompt when the caller did not name one: the derivation is the
        // default, not a lock, so a caller wanting another name for the same work passes `slug`. A
        // named one is checked before anything is made.
        if let Some(s) = &slug_arg
            && let Some(why) = slug_refusal(s)
        {
            return Invocation::failed(
                format!("the slug `{s}` is not a name"),
                format!("{why} Nothing was arranged and nothing was spawned."),
            );
        }
        let named = slug_arg.is_some();
        let mut slug = slug_arg.unwrap_or_else(|| slug_from_prompt(prompt));

        // The workspace, or the refusal that names its absence. A remote session's workspace is on
        // another machine, and this tool creates worktrees with the local `git`, so it refuses
        // rather than making one under a path that belongs there.
        if let Some(host) = ctx.backend.host_label() {
            return Invocation::failed(
                "task_start arranges a worktree on this machine, and this session's tools run \
                 elsewhere",
                format!(
                    "this session works on {host}, so a worktree made here would be a tree the \
                     child could not reach. Nothing was arranged and nothing was spawned. Use \
                     `task` — a child of a remote session runs on the same host and gets its \
                     own checkout there, on branch `remote/<its short id>`."
                ),
            );
        }
        let Some(workspace) = ctx.backend.workspace_path() else {
            return Invocation::failed(
                "task_start needs a workspace",
                "this session has no workspace to arrange a worktree in. Nothing was \
                 arranged and nothing was spawned.",
            );
        };

        // The refusal of an existing path, by name and without spawning anything: a path that
        // already exists, a directory or a worktree an earlier `task_start` made, is refused here
        // rather than by a child that never started. A path the caller NAMED is its own answer:
        // the runner uses it when it is a checkout and refuses it when it is not.
        if !main_tree && at.is_none() {
            // Under the named repository, when there is one - the runner arranges it there.
            let under = match &repo {
                Some(r) if r.starts_with('/') => r.clone(),
                Some(r) => format!("{workspace}/{r}"),
                None => workspace.clone(),
            };
            // A derived slug that is taken becomes the next free one (`-2`, `-3`, …).
            if !named {
                slug = unique_slug(&slug, |s| slug_taken(&under, s));
            }
            let path = worktree_path(&under, &slug);
            if std::fs::symlink_metadata(&path).is_ok() {
                return Invocation::failed(
                    format!("the path {path} already exists"),
                    format!(
                        "`{path}` is already a directory or a worktree, so a fresh \
                         worktree cannot be created there. Nothing was arranged and \
                         nothing was spawned. Use a different `slug`, or `main_tree: \
                         true` to work in the main checkout (the exception)."
                    ),
                );
            }
        }

        // The skills, checked before anything is spawned. A name nothing answers to would
        // otherwise be a child that boots without the instructions its parent named, which is
        // the silent-provenance defect this file refuses everywhere else.
        let skills = match args.get("skills").and_then(|v| v.as_array()) {
            None => Vec::new(),
            Some(items) => {
                let named: Vec<String> = items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let Some(registry) = &self.skills else {
                    return Invocation::failed(
                        "`skills` cannot be checked here",
                        "this registry seats no skill corpus, so no name can be vouched for and                          nothing was spawned. Drop `skills`.",
                    );
                };
                let unknown: Vec<&str> = named
                    .iter()
                    .filter(|n| registry.load_any(n).is_err())
                    .map(String::as_str)
                    .collect();
                if !unknown.is_empty() {
                    let here = registry
                        .index_rows()
                        .0
                        .iter()
                        .map(|r| r.name.clone())
                        .collect::<Vec<_>>();
                    return Invocation::failed(
                        format!(
                            "no skill named {} — the skills here are {}",
                            unknown.join(", "),
                            if here.is_empty() {
                                "none".to_string()
                            } else {
                                here.join(", ")
                            }
                        ),
                        "`skill` action=\"list\" shows every one; nothing was spawned.",
                    );
                }
                named
            }
        };
        // And what it sees, checked before the tree is arranged: a refusal here leaves nothing.
        let (perimeter, widen, widen_because) = match perimeter_args(ctx, args) {
            Ok(p) => p,
            Err(refused) => return refused,
        };
        let spec = TaskSpec {
            role: role.to_string(),
            downgrade,
            placement,
            placement_asked,
            perimeter,
            widen,
            widen_because,
            point_of: None,
            model,
            // The runner fills this after the git work: the placement is a fact the
            // spawn carries, and the tool does not invent one the runner did not make.
            worktree: None,
            // A `task_start` works in the worktree it just arranged, so a VM placement copies
            // that - the child's own workspace, which is what `None` means.
            vm_source: None,
            vm_verify,
            // The child is named after its worktree - the slug its branch `agent/<slug>` is
            // cut from, already made unique against the repository above. A main-tree child has
            // no branch of its own and is still named by the same slug.
            slug: Some(slug.clone()),
            // A child the model started is the model's, never a tool's helper.
            helper: false,
            skills,
        };
        let worktree_spec = WorktreeSpec {
            slug,
            base,
            main_tree,
            repo,
            path: at,
            branch: cut_on,
        };

        let handle = match self.runner.start_worktree(prompt, &spec, &worktree_spec) {
            Ok(h) => h,
            Err(e) => return Invocation::failed(e, "the subagent did not start."),
        };
        let label = self.runner.label_of(&handle.handle);
        ctx.progress(format!(
            "subagent {label} started in {}",
            handle.placement.path
        ));
        if let Some(w) = wake {
            ctx.want_completion(&handle.handle, w);
        }

        // The placement is in the answer: the handle names the path, the branch and the base SHA,
        // so the caller and the operator see where the child works without re-reading the brief.
        // The main tree is named as the exception, and a firecode spawn says the VM got a copy.
        let where_line = if worktree_spec.path.is_some() && handle.placement.main_tree {
            format!(
                "the checkout the caller named (`{}`) — nothing was created",
                handle.placement.path
            )
        } else if handle.placement.main_tree {
            "the main checkout (the exception — a fresh worktree is the default)".to_string()
        } else {
            "a fresh worktree".to_string()
        };
        let seam_line = match handle.placement.main_tree {
            true => String::new(),
            false => placement_seam(&spec.placement),
        };
        // The child is not in the VM its caller asked for, and the answer says which fact moved
        // it - the worktree lines above say where it is instead.
        let off_vm = match &moved_off {
            Some(said) => format!("  placement: {said}, so the child runs on this box.\n"),
            None => String::new(),
        };
        // The build here is not the gate's build, when a cargo config above the tree says so:
        // said in the answer as well as in the brief, because it is the parent who reads this.
        let build_line = match handle.placement.main_tree {
            true => String::new(),
            false => match cargo_patch_note(std::path::Path::new(&handle.placement.path)) {
                Some(note) => format!("  {note}\n"),
                None => String::new(),
            },
        };
        // `Backgrounded`, not `Ok` - the same reason `task` gives: the outcome
        // names a fact about the world, *this is running and has not answered yet*.
        let unseen = outside_the_childs_view_line(&outside_the_childs_view(
            prompt,
            ctx.backend,
            &handle.placement.path,
        ));
        Invocation::backgrounded(
            handle.handle.clone(),
            std::time::Duration::ZERO,
            letibot_transcript::Backgrounding::Asked,
            format!(
                "`task_result` with task=\"{0}\" shows where it has got to.{1}",
                handle.handle,
                crate::builtins::todo::attach_now(ctx, "child", &handle.handle)
            ),
            format!(
                "started subagent `{}` as `{}` in {}.\n  subtask: {}\n  path: {}\n  \
                 branch: {}\n  base: {}\n{off_vm}{seam_line}{build_line}\nThe branch is the \
                 deliverable and is NOT pushed; it is to be landed by a merge queue. {} A child \
                 in the wrong PLACE is corrected with `task_message`, not killed: killing is for \
                 wrong work.",
                label,
                match &spec.model {
                    Some(m) => format!("{m} (as a {})", spec.role),
                    None => spec.role.clone(),
                },
                where_line,
                first_line(prompt),
                handle.placement.path,
                handle.placement.branch,
                handle.placement.base_sha,
                super::DELIVERED,
            ) + &queued_line(self.runner.as_ref(), &handle.handle)
                + &unseen,
        )
    }
}

/// What a seat may reach through the `task` family: the children `task_result` and
/// `task_message` address, and the roles `task` may start. The daemon's runner reaches any live
/// session, right for a person's seat and wrong for the review queue's, which holds its reviewers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskReach {
    pub scope: Reach,
    /// The roles this seat may start, with the one line each. Empty is a registry built without a
    /// daemon behind it: no list is written into the description, and every name is unknown.
    pub roles: Vec<RoleOffer>,
}

/// How far a seat's `task_result` and `task_message` reach.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    /// Any child this session started, and - for a message - any live session's id.
    #[default]
    Anywhere,
    /// Only the children this session's runner holds: the review queue's own reviewers.
    OwnChildren,
}

/// One role a seat may start, as the description lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleOffer {
    pub name: String,
    /// The profile's one line, so the model chooses a role instead of finding out from a refusal.
    pub purpose: String,
}

/// One door this session can answer on, as `task`'s description lists it: the name a `model`
/// argument writes, and the model a bare word for that door sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorOffer {
    pub name: String,
    pub model: String,
}

impl DoorOffer {
    /// The spelling a caller writes: `darwin-lab2x1/darwin-180b`.
    pub fn spec(&self) -> String {
        format!("{}/{}", self.name, self.model)
    }
}

impl TaskReach {
    /// Anywhere, with the roles a caller hands in.
    pub fn anywhere() -> TaskReach {
        TaskReach::default()
    }

    /// The review queue's: its own children only.
    pub fn own_children() -> TaskReach {
        TaskReach {
            scope: Reach::OwnChildren,
            roles: Vec::new(),
        }
    }

    /// The same scope with the roles this seat may start.
    pub fn with_roles(mut self, roles: Vec<RoleOffer>) -> TaskReach {
        self.roles = roles;
        self
    }

    /// Whether this seat may start `role`, and the sentence when it may not.
    pub fn may_start(&self, role: &str) -> Result<(), String> {
        if self.roles.iter().any(|r| r.name == role) {
            return Ok(());
        }
        let here = self.names();
        if here.is_empty() {
            return Err(format!(
                "`{role}` is not a role this seat can start: it starts none. Nothing was spawned."
            ));
        }
        Err(format!(
            "`{role}` is not a role this seat can start. The roles it can: {here}. Nothing was \
             spawned."
        ))
    }

    /// The names, comma-separated, for a refusal.
    pub fn names(&self) -> String {
        self.roles
            .iter()
            .map(|r| r.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Default for RoleOffer {
    fn default() -> RoleOffer {
        RoleOffer {
            name: "coder".into(),
            purpose: String::new(),
        }
    }
}

/// The refusal for a role this seat may not start, or `None` when it may. Asked by both spawn
/// tools, so `task` and `task_start` cannot answer one name two ways; the SPAWN asks it again,
/// because a tool is not the only door into a child.
fn role_refusal(roles: &[RoleOffer], role: &str) -> Option<Invocation> {
    if roles.is_empty() || roles.iter().any(|r| r.name == role) {
        return None;
    }
    let here: Vec<&str> = roles.iter().map(|r| r.name.as_str()).collect();
    Some(Invocation::failed(
        format!("`{role}` is not a role this seat can start"),
        format!(
            "the roles it can: {}. Nothing was spawned.",
            here.join(", ")
        ),
    ))
}

/// The `role` argument's description: the list of what this seat may start, or nothing to say.
fn role_arg(roles: &[RoleOffer]) -> String {
    if roles.is_empty() {
        return "The subagent's role. This registry seats no role list, so a name here is refused."
            .into();
    }
    let names: Vec<&str> = roles.iter().map(|r| r.name.as_str()).collect();
    let default = if names.contains(&"coder") {
        "coder"
    } else {
        names[0]
    };
    format!(
        "The subagent's role: {}. Defaults to `{default}`; a name that is not one of these is \
         refused with the list.",
        names.join(", ")
    )
}

/// The fixed `role` argument in the prompt head: the roles list is a seat's, so it rides
/// in the late context block.
const HEAD_ROLE_ARG: &str = "The subagent's role: a name from the roles list in the context block. Defaults to `coder`; \
     a name that is not one of these is refused with the list.";

/// The roles and doors a seat's `task` may use, for the late tier; empty when the box has
/// neither.
pub fn config_context(
    roles: &[RoleOffer],
    doors: &[DoorOffer],
    child_default: Option<&str>,
) -> String {
    let roles_said = if roles.is_empty() {
        String::new()
    } else {
        let rows: Vec<String> = roles
            .iter()
            .map(|r| format!("{} — {}", r.name, r.purpose))
            .collect();
        format!(
            "The roles this seat may start, and what each is for: {}. `role` defaults to `{}`.",
            rows.join("; "),
            roles
                .iter()
                .find(|r| r.name == "coder")
                .map(|r| r.name.as_str())
                .unwrap_or(roles[0].name.as_str())
        )
    };
    let doors_said = if doors.is_empty() {
        String::new()
    } else {
        let rows: Vec<String> = doors.iter().map(DoorOffer::spec).collect();
        let default = child_default.unwrap_or("the model this session is on");
        format!(
            "The doors this box can answer on, each with the model a bare word for it sends: \
             {}. Children default to `{default}`; `model` names one of those, and a name no door \
             answers to is refused before a child starts.",
            rows.join(", ")
        )
    };
    match (roles_said.is_empty(), doors_said.is_empty()) {
        (true, true) => String::new(),
        (false, true) => roles_said,
        (true, false) => doors_said,
        (false, false) => format!("{roles_said} {doors_said}"),
    }
}

/// What a `Reach::OwnChildren` seat's `task_result`/`task_message`/`task_model` refuse, for the
/// late tier: the fixed head schema names the wider reach.
pub fn reach_context(reach: &TaskReach) -> Option<String> {
    match reach.scope {
        Reach::Anywhere => None,
        Reach::OwnChildren => Some(
            "Only the children this session started may be read, addressed or moved: it holds the \
             reviewers it was handed and no other session, and any other handle is refused by \
             name."
                .into(),
        ),
    }
}

/// The refusal for a handle a [`Reach::OwnChildren`] seat may not address - the handle the
/// caller named, after names and slugs have resolved, so the sentence quotes what it asked with.
fn outside_its_children(
    reach: &TaskReach,
    runner: &dyn TaskRunner,
    handle: &str,
    verb: &str,
) -> Option<Invocation> {
    if reach.scope == Reach::Anywhere || runner.children().iter().any(|c| c.handle == handle) {
        return None;
    }
    let did = if verb == "task_message" {
        "sent"
    } else {
        "read"
    };
    Some(Invocation::failed(
        format!("`{handle}` is not one of this session's children, so `{verb}` cannot address it"),
        format!(
            "this seat reads and corrects the children it started - here the reviewers the queue's \
             clock started for the rows on its board - and no other session in the daemon. The \
             handles it holds are the ones in `{verb}`'s listing. Nothing was {did}."
        ),
    ))
}

/// `task_result` - collect a subagent `task` started.
pub struct TaskResultTool {
    runner: Arc<dyn TaskRunner>,
    reach: TaskReach,
}

impl TaskResultTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskResultTool {
            runner,
            reach: TaskReach::anywhere(),
        }
    }

    /// Narrow what this seat may read to the children it started - see [`TaskReach`].
    pub fn with_reach(mut self, reach: TaskReach) -> Self {
        self.reach = reach;
        self
    }

    fn schema_with(&self, only_its_own: &str) -> ToolSchema {
        ToolSchema::new(
            "task_result",
            format!(
                "Look at a subagent started by `task`. Its answer is delivered to you \
             (when your current turn ends, or at once if a todo row needs it or wake is \
             \"now\"); this shows its state or re-reads the answer. Give `task` (the handle `task` returned) to see where it has got to. \
             `timeout_ms` blocks only for a child this session is not already being \
             told about. \
             The three endings are three different outcomes: it answered, it failed, or \
             its turn has not ended — and in that third case the answer says WHICH state \
             the child is in, because *still working* was printed about a child that was \
             working, one that was between turns and one that had wedged: `working` (leave \
             it), `between turns` (nothing is running in it — `task_message` starts a turn \
             for it), `quiet` (a turn is in flight and nothing has come out of it — check \
             whether it is stuck). Call with no `task` to list the subagents this \
             session started.{only_its_own}"
            ),
            json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The handle `task` returned, or the child's slug. Omit to list this session's subagents."},
                    "timeout_ms": {"type": "integer", "description": "Block up to this long for a subagent whose answer is not already being delivered to you. Omit to report its state without waiting."}
                }
            }),
            // Reading the answer of a child that has already been governed by its
            // own gate. Nothing here reaches the host.
            Access::Read,
        )
    }
}

impl Tool for TaskResultTool {
    fn head_schema(&self) -> ToolSchema {
        self.schema_with("")
    }

    fn schema(&self) -> ToolSchema {
        // A seat handed only its own children is told so: a description naming what the seat will
        // refuse is the prompt contradicting the tool, which is what this pair was seated to end.
        let only_its_own = match self.reach.scope {
            Reach::Anywhere => "",
            Reach::OwnChildren => {
                " Only the children this session started may be read: it holds the reviewers it was \
                 handed and no other session, and a handle that is not one is refused by name."
            }
        };
        self.schema_with(only_its_own)
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(handle) = args.get("task").and_then(|v| v.as_str()) else {
            let started = self.runner.children();
            if started.is_empty() {
                return Invocation::ok(
                    "this session has started no subagents. `task` starts one and \
                     returns the handle to collect it by."
                        .to_string(),
                );
            }
            let mut out = format!("{} subagent(s) started here:\n", started.len());
            for c in &started {
                let h = &c.handle;
                let status = self.runner.look(h, std::time::Duration::ZERO);
                // The listing says the state, not liveness: `running` about a child between turns
                // is the sentence this stops printing, and the word is the one the single-handle
                // answer uses. A child with no record is marked as one and says how far it got.
                let state = match (&c.lost, &status) {
                    // Answered, and it is NOT a finished answer - nothing recorded a
                    // settlement, so the text is whatever the child had written when it stopped.
                    (Some(LostChild::Answered), _) => format!(
                        "answered, read from its own session — {NOT_A_FINISHED_ANSWER}; no record \
                         of it was ever written"
                    ),
                    (Some(LostChild::Stopped(where_)), _) => format!(
                        "gone with no answer — it stopped {where_}; nothing is running it, and no \
                         record of it was ever written"
                    ),
                    (None, TaskStatus::Running { note, .. }) if self.runner.stopping(h) => {
                        // A stop reached it and it has not ended yet: the note is the spawn's
                        // account of the opening it is WINDING DOWN, which is not the child's work.
                        match note {
                            Some(n) => format!("stopping — {n}"),
                            None => "stopping".to_string(),
                        }
                    }
                    (None, TaskStatus::Running { note, .. }) => match (status.doing(), note) {
                        (Some(doing), Some(n)) => format!("{} — {n}", doing.said()),
                        (Some(doing), None) => doing.said().to_string(),
                        (None, Some(n)) => format!("running — {n}"),
                        (None, None) => "running".into(),
                    },
                    (None, TaskStatus::Done { .. }) => "answered".into(),
                    (None, TaskStatus::Failed { .. }) => "failed".into(),
                    (None, TaskStatus::Killed { .. }) => {
                        "answered, and a job it had running was killed with its substrate — not a \
                         clean finish; `task_result` on the handle says what died"
                            .into()
                    }
                    (None, TaskStatus::Unknown) => "unknown".into(),
                };
                out.push_str(&format!("  {} — {state}\n", c.label()));
            }
            return Invocation::ok(out);
        };
        // The handle, or the child's name - the job rule: the id wins, a name two children
        // carry is refused naming them, and anything else goes on as it was written.
        let handle = match resolve_child(self.runner.as_ref(), handle) {
            Ok(h) => h,
            Err(refused) => return refused,
        };
        let handle = handle.as_str();
        if let Some(refused) =
            outside_its_children(&self.reach, self.runner.as_ref(), handle, "task_result")
        {
            return refused;
        }
        // Asked BY HANDLE, not looked up in the list. The list carries only the children a
        // record was due for; a child from before the store recorded any is one a model may still
        // name, and its answer needs the same caveat.
        let lost = self.runner.lost(handle);
        let label = self.runner.label_of(handle);
        // A deadline always applies, and its expiry is its own outcome rather
        // than being reported as completion - `job_wait`'s rule, for the same
        // reason: a wait that ran out and a child that answered are two facts.
        let timeout = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .map(std::time::Duration::from_millis)
            .unwrap_or(std::time::Duration::ZERO);
        // A watched child is looked at, not waited on: the daemon hands its answer to the model as
        // a turn of its own, so a wait would hold the floor while the answer is already on its way.
        // Unwatched handles keep the blocking wait they asked for.
        let timeout = if !timeout.is_zero() && ctx.completion_delivered(handle) {
            // And the wait is the model saying it wants this one: the answer is
            // delivered the moment it lands rather than held for the next break, which is the
            // promise the sentence below makes.
            ctx.want_completion(handle, crate::runtime::WantedNow::Awaited);
            let status = self.runner.look(handle, std::time::Duration::ZERO);
            // Read AFTER the look, and carried into every clause below: a switch that lands while
            // this call waits is in the row it returns. A runner with nothing to read (every fake,
            // and `NoTaskRunner`) draws the row exactly as it drew it before.
            let on_model = self.runner.child_model(handle);
            match &status {
                TaskStatus::Running { .. } => {
                    // The steering clause, in a value rather than inside the `format!`: the
                    // reading's own sentence when the daemon has one, and the pair of tools that
                    // have always been named when it has none (every fake, and `NoTaskRunner`).
                    let next = status
                        .child_now_saying(on_model.as_ref())
                        .unwrap_or_else(|| {
                            "`task_message` steers it and `job_kill` stops it".into()
                        });
                    return Invocation::ok(format!(
                        "nothing to wait for: {}, and its answer reaches you on its own when it \
                         finishes — the daemon is watching it and, because you asked, hands you \
                         the result the moment it lands, unprompted. Waiting here would hold the floor \
                         while the answer is already on its way. Carry on with something \
                         else; {next}.{}",
                        running_said(&label, &status),
                        the_daemons_note(&status)
                    ));
                }
                _ => std::time::Duration::ZERO,
            }
        } else {
            timeout
        };
        let status = self.runner.look(handle, timeout);
        // The same read, after the wait this call asked for: `timeout_ms` is where a parent's
        // `task_model` most often lands, and a row read before it is one switch behind.
        let on_model = self.runner.child_model(handle);
        // An answer or a failure read here has been handed to the model - the delivery the
        // watcher would otherwise make - so the runner marks it read, and a daemon restart does
        // not announce it again as news.
        if matches!(
            status,
            TaskStatus::Done { .. } | TaskStatus::Failed { .. } | TaskStatus::Killed { .. }
        ) {
            self.runner.consumed(handle);
        }
        match status {
            TaskStatus::Done { ref answer, .. } => {
                // A child with no record's text is not a finished answer, and it is said BEFORE the
                // text: nothing recorded its settlement, so the only witness is its own last row,
                // and an interrupted turn comes back as an answer with whatever it wrote.
                let answer = match &lost {
                    Some(LostChild::Answered) => format!(
                        "{NOT_A_FINISHED_ANSWER}: nothing recorded this child's settlement, so \
                         nothing says its turn ended. `{handle}` and its transcript hold everything \
                         it did — `transcript` with session=\"{handle}\" reads it.\n\n{answer}"
                    ),
                    _ => answer.clone(),
                };
                // The child has finished, so its branch goes to be landed: the one door the tool
                // layer has onto a child's finish. A plain `task` child answers `NoBranch`, which
                // is why nothing is appended for it. The answer comes first, the queue line after.
                let now = status
                    .child_now_saying(on_model.as_ref())
                    .map(|said| format!("\n\n[child] {said}"));
                match self.runner.finished(handle) {
                    Ok(Finished::Queued { id, branch }) => Invocation::ok(format!(
                        "{answer}\n\n[merge queue] `{branch}` is enqueued as `{id}` and is \
                         waiting to be landed: the gatekeeper reviews it against the brief it \
                         was given, then the queue rebases it at the tip of main and runs the \
                         gate. The worktree stays until it lands.{}",
                        now.unwrap_or_default()
                    )),
                    Ok(Finished::NoBranch { .. }) => {
                        Invocation::ok(format!("{answer}{}", now.unwrap_or_default()))
                    }
                    // A failure is said, not swallowed. The branch is not pushed and nobody
                    // else carries it, so a parent told nothing would believe the work was on
                    // its way to main when it is sitting on a branch in a worktree.
                    Err(why) => Invocation::ok(format!(
                        "{answer}\n\n[merge queue] the branch of `{label}` was NOT enqueued: \
                         {why} Its worktree and branch are untouched — nothing has been deleted \
                         — but nothing will land it until it is enqueued.{}",
                        now.unwrap_or_default()
                    )),
                }
            }
            TaskStatus::Failed { why } => Invocation::failed(
                format!("subagent `{label}` did not finish"),
                format!(
                    "{why}\n\nNothing of its work is lost: it has its own session, \
                         and `transcript` with session=\"{handle}\" reads it."
                ),
            ),
            // Its turn ended, and a job it left running was killed with the substrate that turn
            // closed. The answer is still the child's, and it is not a finish: an abstention is
            // the envelope for exactly that, so nothing reads it as the work being done.
            TaskStatus::Killed { ref answer, why } => Invocation::abstained(
                format!("subagent `{label}` finished, with a job killed under it"),
                format!(
                    "{why}\n\nIts own last word: \n\n{answer}\n\nNothing else of its work is \
                     lost: it has its own session, and `transcript` with session=\"{handle}\" \
                     reads it."
                ),
            ),
            // A stop reached it and it has not ended yet. Said before the two Running arms, or a
            // `job_kill` would leave the model reading *running* about a child that is winding
            // down - the state the report's caller could do nothing about.
            TaskStatus::Running { .. } if self.runner.stopping(handle) => Invocation::abstained(
                format!("subagent `{label}` is stopping"),
                format!(
                    "`job_kill` reached `{label}` and it has not ended yet, so it is winding down \
                     and nothing it is doing now is the work you started.{}{} Its ending reaches \
                     you on its own: a child stopped before its first turn never runs one, and a \
                     child stopped mid-turn ends at its next boundary. Nothing is copied back from \
                     a child that ran no turn.",
                    the_daemons_note(&status),
                    status
                        .child_now_saying(on_model.as_ref())
                        .map(|said| format!(" Right now {said}."))
                        .unwrap_or_default()
                ),
            ),
            // The sentence that said one thing about three states: "still working" was printed
            // about a child working, one parked after its turn and one wedged mid-call. The
            // headline now names the state, and a look is not a wait that ran out.
            TaskStatus::Running { .. } if timeout.is_zero() && ctx.completion_delivered(handle) => {
                Invocation::abstained(
                    format!("subagent `{label}` is {}", doing_word(&status)),
                    format!(
                        "`{label}` has not answered yet; its answer is delivered to you when it \
                         finishes.{}{}",
                        the_daemons_note(&status),
                        status
                            .child_now_saying(on_model.as_ref())
                            .map(|said| format!(" Right now {said}."))
                            .unwrap_or_default()
                    ),
                )
            }
            TaskStatus::Running { .. } => Invocation::abstained(
                format!("subagent `{label}` is {}", doing_word(&status)),
                format!(
                    "the deadline passed and `{label}` has not answered yet{}. {} This is \
                     the wait ending, not the subagent ending — call `task_result` again \
                     with a longer `timeout_ms`, or do something else and collect it \
                     later.",
                    the_daemons_note(&status),
                    status
                        .child_now_saying(on_model.as_ref())
                        .map(|said| format!("Right now {said}."))
                        .unwrap_or_default()
                ),
            ),
            TaskStatus::Unknown => {
                // The names in the refusal itself: a guessed name otherwise costs a listing call.
                let names: Vec<String> = self.runner.children().iter().map(|c| c.label()).collect();
                const SHOWN: usize = 20;
                let hint = match names.len() {
                    0 => "this session has started no subagents.".to_string(),
                    n if n <= SHOWN => format!("the ones that were: {}.", names.join(", ")),
                    n => format!(
                        "the ones that were: {}, and {} more - `task_result` with no `task` \
                         lists them all.",
                        names[n - SHOWN..].join(", "),
                        n - SHOWN
                    ),
                };
                Invocation::failed(
                    format!("no subagent called `{handle}` was started here"),
                    hint,
                )
            }
        }
    }
}

/// The state of a child whose turn has not ended, in words: `working`, `between turns`, `quiet` or
/// `showing nothing yet` when the daemon has a reading, `still working` when it has none. One
/// function, because the no-wait and deadline sentences must not disagree about which state it is.
fn doing_word(status: &TaskStatus) -> String {
    match status.doing() {
        Some(doing) => doing.said().to_string(),
        None => "still working".to_string(),
    }
}

/// `task_result`'s half of the child's state, with the name attached - the state word and the
/// child's handle, for a sentence that has to say which child it is about.
fn running_said(label: &str, status: &TaskStatus) -> String {
    format!("`{label}` is {}", doing_word(status))
}

/// The daemon's own line about a child that has not answered, as an aside on any sentence that would
/// otherwise leave it out: its spawn's progress, or the wait its jobs left it on. One function,
/// because the three arms of `task_result` that print it must not read as three different facts.
fn the_daemons_note(status: &TaskStatus) -> String {
    match status {
        TaskStatus::Running { note: Some(n), .. } => format!(" ({n})"),
        _ => String::new(),
    }
}

/// The one handle a session may address its parent by: `parent`. Reserved, not resolved as a name:
/// it is read before [`resolve_child`], so a session whose id or slug is literally `parent` can
/// never be reached by it. Not an authority: a child's message is recorded as the child's.
pub const PARENT_HANDLE: &str = "parent";

/// The session a `task`-shaped handle names, with [`PARENT_HANDLE`] answered first: `parent` is
/// reserved, so [`TaskRunner::parent`] answers it and nothing else, and only another handle goes on
/// to [`resolve_child`]'s handles-and-slugs resolution.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn addressed(runner: &dyn TaskRunner, asked: &str) -> Result<String, Invocation> {
    if asked.trim() != PARENT_HANDLE {
        return resolve_child(runner, asked);
    }
    match runner.parent() {
        Some(id) => Ok(id),
        None => Err(Invocation::failed(
            "this session has no parent to speak to",
            format!(
                "`{PARENT_HANDLE}` is the session that started this one, and nothing started \
                 this one: a session at the top of its tree is addressed by its own id. Nothing \
                 was sent."
            ),
        )),
    }
}

/// `task_message`: say something to a session, running or not. The third thing a parent does to
/// work it handed off: `task` starts a child, `task_result` reads it, `job_kill` stops it, and this
/// steers it. The handle may name any live session, child or peer.
pub struct TaskMessageTool {
    runner: Arc<dyn TaskRunner>,
    reach: TaskReach,
}

impl TaskMessageTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskMessageTool {
            runner,
            reach: TaskReach::anywhere(),
        }
    }

    /// Narrow who this seat may address to the children it started - see [`TaskReach`].
    pub fn with_reach(mut self, reach: TaskReach) -> Self {
        self.reach = reach;
        self
    }

    fn schema_with(&self, who: &str, only_its_own: &str) -> ToolSchema {
        ToolSchema::new(
            "task_message",
            format!(
                "Say something to a session — a live correction. Give \
                 `task` (the handle `task` returned, {who}, or `parent` for the \
                 session that started this one) and `text` (what to say). It is not a second \
                 prompt: the session hears it as your message and carries on. A session whose turn \
                 is running hears it at its next round boundary; a session that has answered and is \
                 waiting is woken and runs a turn for it; a child still starting (queued for a \
                 place, or opening its placement) has no session yet, so the message is kept in the \
                 store and it reads it after its brief when it opens - say it now, do not hold it. \
                 Refused by name if no session of that id is live. Read a subagent with \
                 `task_result`; stop one with `job_kill`.{only_its_own}"
            ),
            json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": format!("The handle `task` returned (or the child's slug), {who} to address, or `parent` — the session that started this one.")},
                    "text": {"type": "string", "description": "What to say to the session. It keeps working; this steers what it does next."}
                },
                "required": ["task", "text"]
            }),
            // `Session`, exactly as `task` and `task_result` are: this reaches a child's own
            // session and nothing on the host. The child's own gate governs whatever it does
            // with what it is told - a parent cannot use a message to launder a capability.
            Access::Session,
        )
    }
}

impl Tool for TaskMessageTool {
    fn head_schema(&self) -> ToolSchema {
        self.schema_with("the id of any live session", "")
    }

    fn schema(&self) -> ToolSchema {
        // Same rule as `task_result`'s: the seat that may address only its own children says so in
        // its own description, instead of promising a door onto every session and refusing it.
        let (who, only_its_own) = match self.reach.scope {
            Reach::Anywhere => ("the id of any live session", ""),
            Reach::OwnChildren => (
                "the handle of one of this session's children",
                " Only the children this session started may be addressed: it holds the reviewers \
                 it was handed and no other session, and any other handle is refused by name.",
            ),
        };
        self.schema_with(who, only_its_own)
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(handle) = args.get("task").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_message needs the `task` handle",
                "call `task_message` with `task` set to the handle `task` returned.",
            );
        };
        let Some(text) = args.get("text").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_message needs `text`",
                "call `task_message` with `text` set to what the subagent should be told.",
            );
        };
        let text = text.trim();
        if text.is_empty() {
            return Invocation::failed(
                "the message was empty",
                "an empty message is not a correction. Nothing was sent.",
            );
        }
        let handle = match addressed(self.runner.as_ref(), handle) {
            Ok(h) => h,
            Err(refused) => return refused,
        };
        let handle = handle.as_str();
        if let Some(refused) =
            outside_its_children(&self.reach, self.runner.as_ref(), handle, "task_message")
        {
            return refused;
        }
        match self.runner.send(handle, text) {
            Ok(said) => Invocation::ok(said),
            // A refusal comes back unchanged, like `job_kill`'s: the runner is the only thing
            // that knows whether the child heard it, and a refusal reformatted into a success
            // would report a state change nothing made.
            Err(why) => Invocation::failed(format!("subagent `{handle}` was not messaged"), why),
        }
    }
}

/// `task_model`: move a live subagent onto another model, from the parent's seat, at one of the
/// four moments the `/models` card offers (`turn-end` when the argument is left off). What travels
/// is the same line `/models` resolves, and the answer names the moment it took - the honest answer
/// to a call is only *queued*; `task_result`'s row is where the child's model is read.
pub struct TaskModelTool {
    runner: Arc<dyn TaskRunner>,
    reach: TaskReach,
}

impl TaskModelTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskModelTool {
            runner,
            reach: TaskReach::anywhere(),
        }
    }

    /// Narrow who this seat may address to the children it started - see [`TaskReach`]. A peer's
    /// model is not this seat's to move, and `Reach::OwnChildren` is the scope this tool is for.
    pub fn with_reach(mut self, reach: TaskReach) -> Self {
        self.reach = reach;
        self
    }

    fn schema_with(&self, who: &str, only_its_own: &str) -> ToolSchema {
        ToolSchema::new(
            "task_model",
            format!(
                "Move a live subagent onto another model — `/models` at that child, from your seat. \
                 Give `task` (the handle `task` returned, {who}, or `parent` for the session that \
                 started this one), `model` (the same word `/models` takes: a provider, \
                 `provider/model`, or a model this fleet declares) and optionally `when`, the moment \
                 it is taken at - one of `turn-end` (the default: the child finishes the turn it is \
                 in on the model it started on), `next-round`, `now` (the call in flight is \
                 cancelled and the round restarts on the new model), `on-compaction`. The name is \
                 resolved before \
                 anything is queued, so an unknown provider, an ambiguous one, or a provider with \
                 no key is refused with the fix `/models` gives and nothing moves; so is a `when` \
                 that is not one of the four. The answer names the moment it took, and the child's \
                 row in `task_result` says which model it answers on, since when, and what is \
                 still pending.{only_its_own}"
            ),
            json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": format!("The handle `task` returned (or the child's slug), {who} to move, or `parent` — the session that started this one.")},
                    "model": {"type": "string", "description": "What the child should answer on, in the words `/models` takes: a provider door, `provider/model`, a model this fleet declares, or `claude[/model]` for Claude Code."},
                    "when": {"type": "string", "enum": ["turn-end", "next-round", "now", "on-compaction"], "description": "The moment the child takes it, one of the four the `/models` card offers. Omitted means `turn-end`; an empty word is refused. `ask` is not one of them: a tool call has no person in front of it to answer a card."}
                },
                "required": ["task", "model"]
            }),
            // `Session`, as the rest of the family is: this reaches a child's own session and
            // nothing on the host. The child's gate still governs whatever it does next - a parent
            // cannot buy a capability by choosing the model its child answers on.
            Access::Session,
        )
    }
}

impl Tool for TaskModelTool {
    fn head_schema(&self) -> ToolSchema {
        self.schema_with("the id of any live session", "")
    }

    fn schema(&self) -> ToolSchema {
        // Same rule as `task_message`'s: the seat that may address only its own children says so in
        // its own description rather than promising a door onto every session and refusing it.
        let (who, only_its_own) = match self.reach.scope {
            Reach::Anywhere => ("the id of any live session", ""),
            Reach::OwnChildren => (
                "the handle of one of this session's children",
                " Only the children this session started may be moved: another session's model is \
                 that session's answer, and any other handle is refused by name.",
            ),
        };
        self.schema_with(who, only_its_own)
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(handle) = args.get("task").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_model needs the `task` handle",
                "call `task_model` with `task` set to the handle `task` returned.",
            );
        };
        let Some(model) = args.get("model").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_model needs `model`",
                "call `task_model` with `model` set to the model the child should answer on. \
                 `models` at that child lists what it can take.",
            );
        };
        let model = model.trim();
        if model.is_empty() {
            return Invocation::failed(
                "no model was named",
                "an empty model is not a switch: nothing was queued at the child. Name one, or \
                 ask the child what it can answer on with `/models`.",
            );
        }
        let handle = match addressed(self.runner.as_ref(), handle) {
            Ok(h) => h,
            Err(refused) => return refused,
        };
        let handle = handle.as_str();
        if let Some(refused) =
            outside_its_children(&self.reach, self.runner.as_ref(), handle, "task_model")
        {
            return refused;
        }
        // The moment is read and refused HERE, before the runner is asked: a word that is not one of
        // the four must not reach the child as a line the child would then misread, and nothing has
        // been queued at the point this refusal answers.
        let when = match args.get("when") {
            None => ModelWhen::default(),
            Some(v) => match v.as_str().map(ModelWhen::of_word) {
                Some(Some(when)) => when,
                _ => {
                    return Invocation::failed(
                        format!(
                            "`{}` is not a moment a switch is taken at",
                            v.as_str().unwrap_or_default()
                        ),
                        format!(
                            "`when` is one of the four the `/models` card offers: {}. Nothing was \
                             queued at the child, and it is still on the model it was on.",
                            ModelWhen::WORDS.join(", ")
                        ),
                    );
                }
            },
        };
        match self.runner.set_model(handle, model, when) {
            Ok(said) => Invocation::ok(said),
            // A refusal comes back unchanged, like `task_message`'s: the runner is the only thing
            // that knows whether the child took the line, and a refusal dressed as a success would
            // report a model the child never answered on.
            Err(why) => Invocation::failed(format!("subagent `{handle}` was not moved"), why),
        }
    }
}

/// `task_resume`: bring back a subagent a daemon restart left unfinished, in one call. It resumes
/// the child in its own session, same id, transcript, worktree, branch, role and model, and
/// continues its turn with a restart notice.
pub struct TaskResumeTool {
    runner: Arc<dyn TaskRunner>,
}

impl TaskResumeTool {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        TaskResumeTool { runner }
    }
}

impl Tool for TaskResumeTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "task_resume",
            "Bring back a subagent that a daemon restart left unfinished. Give `task` (its \
             handle, which is its session id). It resumes in its own session — same \
             conversation, worktree, branch, role and model — and carries on from where it \
             was; collect it with `task_result` as before. Refused by name for a child that is \
             running, finished, or that this session did not start.",
            json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The handle of the subagent to bring back, or its slug."}
                },
                "required": ["task"]
            }),
            // `Session`, as `task` is: it restarts a child session of this one.
            Access::Session,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &serde_json::Value) -> Invocation {
        let Some(handle) = args.get("task").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "task_resume needs the `task` handle",
                "call `task_resume` with `task` set to the subagent's handle.",
            );
        };
        let handle = match resolve_child(self.runner.as_ref(), handle) {
            Ok(h) => h,
            Err(refused) => return refused,
        };
        let handle = handle.as_str();
        match self.runner.resume(handle) {
            // `Backgrounded`, as `task`'s is - the child is working again and has not
            // answered, and the outcome is what arms this session's watcher for its result.
            Ok(said) => Invocation::backgrounded(
                handle.to_string(),
                std::time::Duration::ZERO,
                letibot_transcript::Backgrounding::Asked,
                format!(
                    "{} `task_result` with task=\"{handle}\" shows where it has got to.",
                    super::DELIVERED
                ),
                said,
            ),
            Err(why) => Invocation::failed(format!("subagent `{handle}` was not resumed"), why),
        }
    }
}

#[cfg(test)]
mod tests;
