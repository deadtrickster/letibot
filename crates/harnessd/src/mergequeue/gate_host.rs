//! The gate on a declared host, so a gate can use the machines `hosts.toml` declares.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use letibot_tokencore::store::MergeGateOutcome;
use letibot_tools::remote::{Hosts, Paths, Ssh, expand_root};
use letibot_tools::rpc;

use super::gate::{
    Done, GATE_DEFAULT_JOBS, GateControl, GateRun, GateVerdict, Judged, StepEnd, StepExit,
    StepMemory, apparatus_absent_words, assemble, clause_of, judge, many, now_ms, read_excerpt,
    tempfile_in,
};
use super::gate_tick::{self, Tick};
use super::git;

pub mod run;

pub use run::{Claim, Owner};

/// How long one poll may take - and this is the HEALTH question, not the step's deadline. It is
/// shorter than the tick's window on purpose: a poll that is still in flight is a daemon that is
/// here, and one that outlived the window would be read by the step's watchdog as a dead one.
pub const POLL_BOUND: Duration = Duration::from_secs(10);

/// The priority the launcher starts at: `nice` 10 and a fifth of systemd's default weight. A gate on
/// a declared host once took a 32-core box to load 140 and every session there failed its cgroup
/// join, so a step now uses idle cores and yields them the moment a session on that box wants one.
pub const GATE_NICE: i32 = 10;
/// The priority the step and cargo inside it are lowered to by the launcher script itself.
pub const GATE_STEP_NICE: i32 = 19;
pub const GATE_CPU_WEIGHT: u32 = 20;
pub const GATE_IO_WEIGHT: u32 = 20;

/// The wall clock on one arranging call (`mkdir`, a `git fetch`, a `git worktree`), on the
/// transfer and on the kill. Each names what it bounds in the sentence it refuses with.
const SETUP_BOUND: Duration = Duration::from_secs(120);
const TRANSFER_BOUND: Duration = Duration::from_secs(900);
const KILL_BOUND: Duration = Duration::from_secs(30);

/// `ssh`'s own exit code for *the connection failed* - never a remote command's, by OpenSSH's
/// convention. It is the one code that says the far side never ran anything, so it is what this
/// module counts as *not reached* for the breaker.
const SSH_TROUBLE: i32 = 255;

/// The variable a project's gate puts on a step to make an apparatus skip fatal -
/// `LETIBOT_REQUIRE_APPARATUS`, read by `letibot_tokencore::apparatus::required`.
pub const APPARATUS_ENV: &str = "LETIBOT_REQUIRE_APPARATUS";

/// The things a `LETIBOT_REQUIRE_APPARATUS` step can demand that a MACHINE either has or has not,
/// in the words the tree's own tests use (`crates/tools/tests/confine.rs`).
pub const CGROUP_APPARATUS: &str =
    "a cgroup v2 subtree this user may write (the process-lifetime tree)";
pub const BWRAP_APPARATUS: &str =
    "a usable confinement boundary (bwrap, an unprivileged user namespace, a cgroup v2 subtree)";
/// The user manager a test reaches through `$XDG_RUNTIME_DIR/systemd/private` (or
/// `systemctl --user`): a box with no manager fails every such test with a sentence about the bus.
pub const USER_MANAGER_APPARATUS: &str =
    "a systemd user manager (the user scope bus at $XDG_RUNTIME_DIR/systemd/private)";
/// The vocabulary GGUF a test loads: a split model is useless without its other shards, and the
/// tests that load it fail one by one instead of the machine being named once.
pub const VOCABULARY_APPARATUS: &str = "a complete vocabulary GGUF (llama.cpp cannot load a split model whose other shards are missing)";

/// What a machine can do about the apparatus a step DEMANDS - asked once per gate, and only
/// when a step carries the prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Apparatus {
    /// The machine has no cgroup of its own to give a step, but a transient DELEGATED scope does -
    /// `systemd-run --user --scope -p Delegate=yes`, the scope the launcher starts the daemon in. The
    /// gate starts the step inside one, so the demand is met rather than dropped.
    pub own_scope: bool,
    /// What this machine has not got, in the tree's own words. Empty when it has everything the
    /// probe knows how to ask for.
    pub missing: Vec<String>,
}

impl Apparatus {
    /// The line the first step's row carries when this gate wrapped a step in a scope of its own,
    /// and nothing when it did not, so a gate on a machine that has everything reads as before.
    fn evidence(&self, host: &str, wrapped: bool) -> Option<String> {
        wrapped.then(|| {
            format!(
                "[gate on `{host}`: each step was started in a delegated scope of its own \
                 (`systemd-run --user --scope -p Delegate=yes`), because that is what gives a \
                 step here the cgroup v2 subtree the project's step demands]"
            )
        })
    }
}

/// The command with the project's apparatus demand taken off, or `None` when the step makes
/// none. A gate step is one shell line, and the demand is the leading
/// `LETIBOT_REQUIRE_APPARATUS=<value>` assignment.
pub fn apparatus_prefix(step: &str) -> Option<&str> {
    let rest = step.strip_prefix(APPARATUS_ENV)?.strip_prefix('=')?;
    let end = rest.find(char::is_whitespace)?;
    let (value, tail) = rest.split_at(end);
    if value.is_empty() || value == "0" {
        return None;
    }
    Some(tail.trim_start())
}

/// One step as this machine will be asked to run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Planned<'a> {
    /// The command, the project's own text.
    pub command: &'a str,
    /// This machine cannot meet the demand, so the step is not run: a skip is not a pass.
    pub blocked: bool,
    /// Start it inside a transient delegated scope, so it has a cgroup of its own.
    pub own_scope: bool,
}

/// [`Planned`] for one step on one machine - pure, so the three answers are a unit test.
pub fn plan_step<'a>(step: &'a str, apparatus: &Apparatus) -> Planned<'a> {
    if apparatus_prefix(step).is_none() {
        // A step that demands nothing is run exactly as it was written, and is not wrapped: the
        // scope exists for the apparatus, not as a new habit.
        return Planned {
            command: step,
            blocked: false,
            own_scope: false,
        };
    }
    if !apparatus.missing.is_empty() {
        return Planned {
            command: step,
            blocked: true,
            own_scope: false,
        };
    }
    Planned {
        command: step,
        blocked: false,
        own_scope: apparatus.own_scope,
    }
}

/// `export NAME='value'` lines for a step's or a probe's environment, from `[queue] gate_env`.
/// Names come validated from the settings reader; values are one shell-quoted word each.
pub fn env_prelude(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(name, value)| format!("export {name}={}\n", sq(value)))
        .collect()
}

/// The apparatus question, as one shell script - the whole of what a host is asked before
/// its steps run. It is an EXPERIMENT and not an inspection, which is the point
pub fn apparatus_probe() -> String {
    apparatus_probe_for(&BTreeMap::new())
}

/// [`apparatus_probe`] with the project's `[queue] gate_env` exported first, so the probe asks
/// about the vocabularies and endpoint the steps will actually use.
pub fn apparatus_probe_for(env: &BTreeMap<String, String>) -> String {
    // A marker a fixture can recognise: `crates/harnessd/tests/gate_host.rs`'s fake ssh answers on
    // it instead of running a probe about the box the test happens to run on.
    const MARK: &str = "# letibot-apparatus-probe";
    // The same two lines on both sides of `systemd-run`: the cgroup this process is in (the v2
    // line of `/proc/self/cgroup` is `0::<path>`, and `${line#*:*:}` is the path - no `sed`, so the
    // quoting stays one layer), and whether a directory can be made in it.
    const ASK: &str = "line=$(cat /proc/self/cgroup); own=/sys/fs/cgroup${line#*:*:}; \
         [ -n \"${line#*:*:}\" ] && mkdir -p \"$own/letibot-probe.$$\" 2>/dev/null && \
         rmdir \"$own/letibot-probe.$$\"";
    let mut s = String::new();
    s.push_str(MARK);
    s.push('\n');
    s.push_str(&env_prelude(env));
    s.push_str("cgroup=no\n");
    s.push_str(&format!(
        "if [ -d /sys/fs/cgroup ] && sh -c '{ASK}' 2>/dev/null; then cgroup=here\n"
    ));
    s.push_str(&format!(
        "elif systemd-run --user --scope -p Delegate=yes --quiet -- sh -c '{ASK}' \
         >/dev/null 2>&1; then cgroup=own-scope\n"
    ));
    s.push_str("fi\n");
    s.push_str("bwrap=no; command -v bwrap >/dev/null 2>&1 && bwrap=yes\n");
    s.push_str(
        "manager=no; if systemd-run --user --scope --quiet -- true >/dev/null 2>&1; then \
         manager=yes; fi\n",
    );
    // The two vocabularies the tests load, and every shard of a split one.
    s.push_str(
        "vocab=yes; \
         for a in \"${LETIBOT_VOCAB_GGUF:-$HOME/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf}\" \
         \"${LETIBOT_GLM_GGUF:-$HOME/models/glm-5.3-flash/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf}\"; do \
         [ -f \"$a\" ] || vocab=no; \
         case \"$a\" in *-00001-of-?????.gguf) \
         head=${a%-00001-of-*}; of=${a##*-of-}; of=${of%.gguf}; n=$of; \
         while [ \"${n#0}\" != \"$n\" ]; do n=${n#0}; done; i=1; \
         while [ \"$i\" -le \"$n\" ]; do \
         [ -f \"$head-$(printf '%05d' \"$i\")-of-$of.gguf\" ] || vocab=no; \
         i=$((i+1)); done;; esac; done\n",
    );
    s.push_str("printf 'manager=%s\\nvocab=%s\\n' \"$manager\" \"$vocab\"\n");
    s.push_str("printf 'cgroup=%s\\nbwrap=%s\\n' \"$cgroup\" \"$bwrap\"");
    s
}

/// The tools a gate's steps name, once each, in the order first named: `cargo`, and the binary a
/// subcommand hands its work to on the `PATH` - `cargo nextest` runs `cargo-nextest`, `cargo
/// clippy` runs `cargo-clippy`, `cargo fmt` runs `rustfmt`. A word is read without the shell's
/// punctuation and by its last path segment, so `'cargo` and `~/.cargo/bin/cargo` both name it.
pub fn tools_of(steps: &[String]) -> Vec<String> {
    fn bare(word: &str) -> &str {
        let word = word.trim_matches(|c: char| {
            !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.' | '+' | '/')
        });
        word.rsplit_once('/').map_or(word, |(_, last)| last)
    }
    // What one word runs, given the subcommand word after it.
    fn named(word: &str, sub: Option<&str>) -> Vec<&'static str> {
        match (word, sub) {
            ("cargo", Some("nextest")) => vec!["cargo", "cargo-nextest"],
            ("cargo", Some("clippy")) => vec!["cargo", "cargo-clippy"],
            ("cargo", Some("fmt")) => vec!["cargo", "rustfmt"],
            ("cargo", _) => vec!["cargo"],
            ("cargo-nextest", _) => vec!["cargo-nextest"],
            ("cargo-clippy", _) => vec!["cargo-clippy"],
            ("rustfmt", _) => vec!["rustfmt"],
            _ => vec![],
        }
    }
    let mut tools: Vec<String> = Vec::new();
    for step in steps {
        let words: Vec<&str> = step.split_whitespace().map(bare).collect();
        for (i, word) in words.iter().enumerate() {
            // `cargo +nightly fmt` names `rustfmt` too: a toolchain selector is not the subcommand.
            let sub = words[i + 1..].iter().copied().find(|w| !w.starts_with('+'));
            for tool in named(word, sub) {
                if !tools.iter().any(|t| t == tool) {
                    tools.push(tool.to_string());
                }
            }
        }
    }
    tools
}

/// The tools question as one shell script, asked where the steps run - the same login shell and
/// `mise exec` wrapper as their launcher ([`Ssh::remote_command`]), in the tree - so it reads a
/// step's `PATH`. A `--scope` inherits that environment, so the probe makes none of its own.
pub fn tool_probe(tree: &str, tools: &[String]) -> String {
    // A marker a fixture can recognise, as [`apparatus_probe`] has one.
    let list: Vec<String> = tools.iter().map(|t| sq(t)).collect();
    format!(
        "# letibot-tool-probe\n\
         cd {} || exit 97\n\
         for t in {}; do\n\
           if command -v \"$t\" >/dev/null 2>&1; then echo \"tool=$t=yes\"; else echo \"tool=$t=no\"; fi\n\
         done",
        sq(tree),
        list.join(" ")
    )
}

/// [`tool_probe`]'s answer, read: the tools it said are not there. A tool the answer did not name is
/// not known to be missing.
pub fn tools_missing(said: &str, tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter(|t| said.lines().any(|l| l.trim() == format!("tool={t}=no")))
        .cloned()
        .collect()
}

/// [`apparatus_probe`]'s answer, read - named fields, because a login shell is entitled to say
/// something of its own before them.
pub fn apparatus_from(said: &str) -> Apparatus {
    let field = |key: &str| {
        said.lines()
            .find_map(|l| l.trim().strip_prefix(key).map(|v| v.trim().to_string()))
    };
    let cgroup = field("cgroup=").unwrap_or_default();
    let mut missing = Vec::new();
    if field("bwrap=").as_deref() != Some("yes") {
        missing.push(BWRAP_APPARATUS.to_string());
    }
    // An answer that did not name the manager is not a machine known to be without one - the
    // same rule `tools_missing` keeps; the probe this build writes always names it.
    if field("manager=").is_some_and(|v| v != "yes") {
        missing.push(USER_MANAGER_APPARATUS.to_string());
    }
    if field("vocab=").is_some_and(|v| v != "yes") {
        missing.push(VOCABULARY_APPARATUS.to_string());
    }
    let own_scope = match cgroup.as_str() {
        "here" => false,
        "own-scope" => true,
        _ => {
            missing.push(CGROUP_APPARATUS.to_string());
            false
        }
    };
    Apparatus { own_scope, missing }
}

/// Whether `name` can start a firecode VM: `firecode doctor` there, before any tree is sent.
pub fn firecode_ready(name: &str, worktree: &Path) -> Result<(), String> {
    let remote = Remote::open(name, worktree)?;
    remote
        .call(
            &format!("asking `firecode doctor` on {name}"),
            &format!("{} doctor", super::gate_firecode::REMOTE_BIN),
            SETUP_BOUND,
        )
        .map(|_| ())
}

/// The gate, on `name`'s machine - the whole of [`super::gate::run_gate`]'s host arm.
pub fn run_on_host(
    name: &str,
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    in_firecode: bool,
) -> GateRun {
    run_on_host_for(
        name,
        worktree,
        steps,
        ctl,
        in_firecode,
        &super::gate::GateSubject::default(),
    )
}

/// [`run_on_host`] for a run that carries what it is compared against: the launcher exports the base
/// and writes the changed-path list on the host, beside the step's output.
pub fn run_on_host_for(
    name: &str,
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    in_firecode: bool,
    subject: &super::gate::GateSubject,
) -> GateRun {
    let remote = match Remote::open(name, worktree) {
        Ok(r) => r,
        Err(why) => return infra(steps, why),
    };
    // One repository runs ONE gate at a time on one host, whoever started it: the run directory
    // carries a lock and a record, so a daemon that takes the queue joins the run already there
    // (one gate, one verdict) or takes the directory from an owner that is gone.
    let mut mine = Owner {
        daemon: this_daemon_words(),
        run_id: String::new(),
        repository: dir_name(worktree),
        target: String::new(),
        sha: git::rev_parse(&remote.local, "HEAD").unwrap_or_default(),
        step: 0,
        of_step: steps.len(),
        command: String::new(),
        started_ms: now_ms(),
        beat_ms: now_ms(),
    };
    mine.run_id = format!("{}-{}", mine.sha, mine.started_ms);
    match remote.claim_run() {
        Ok(Claim::Wait(waited)) => return remote.join(&waited, steps, ctl),
        Ok(Claim::Stale(waited)) => {
            // A run nobody drives: its step group ends first, then the directory is taken.
            remote.end_stale(&waited);
            match remote.claim_run() {
                Ok(Claim::Ours) => {}
                Ok(Claim::Wait(waited)) => return remote.join(&waited, steps, ctl),
                Ok(Claim::Stale(_)) => {
                    return infra(
                        steps,
                        format!(
                            "the gate directory on {name} could not be taken from a run nobody drives"
                        ),
                    );
                }
                Err(why) => return infra(steps, why),
            }
        }
        Ok(Claim::Ours) => {}
        Err(why) => return infra(steps, why),
    }
    // Held from here: every return path, a panic included, gives the directory back.
    let _held = Held(&remote);
    remote.beat();
    if let Err(why) = remote.own(&mine) {
        return infra(steps, why);
    }
    let mut cost = Cost::default();
    if let Err(why) = remote.prepare(ctl, &mut cost) {
        return infra(steps, format!("{why}{}", cost.said(&remote, ctl.budget)));
    }
    // A host without a working firecode judges nothing: the steps are not run on it bare.
    if in_firecode
        && let Err(why) = remote.call(
            &format!("asking `firecode doctor` on {name}"),
            &format!("{} doctor", super::gate_firecode::REMOTE_BIN),
            SETUP_BOUND,
        )
    {
        return GateRun {
            verdict: GateVerdict::Infra(super::gate_firecode::unjudged(&format!(
                "`firecode doctor` failed on {name}: {why}"
            ))),
            steps: steps
                .iter()
                .map(|s| letibot_tokencore::store::MergeGateStep {
                    command: s.clone(),
                    outcome: MergeGateOutcome::NotRun,
                    output: String::new(),
                    started_ms: 0,
                    elapsed_ms: 0,
                })
                .collect(),
        };
    }
    // Asked once the tree is there, so the probe reads the `PATH` a step would.
    let lacking = match remote.lacking(steps) {
        Ok(lacking) => lacking,
        Err(why) => return infra(steps, why),
    };
    if !lacking.is_empty() {
        return super::gate::not_run(steps, super::gate::tool_absent_words(name, &lacking, steps));
    }
    // The demand the step makes of the MACHINE is asked of the machine, once, before it runs
    // where it can be met the gate meets it (a delegated scope of its own)
    let apparatus = remote.apparatus(steps, &ctl.gate_env);
    let mut done: Vec<Done> = Vec::with_capacity(steps.len());
    let mut wrapped = false;
    for (i, step) in steps.iter().enumerate() {
        let plan = plan_step(step, &apparatus);
        if plan.blocked {
            let what = apparatus.missing.join("\n");
            done.push(Done {
                command: step.clone(),
                started_ms: now_ms(),
                elapsed_ms: 0,
                judged: Judged {
                    outcome: MergeGateOutcome::NotRun,
                    output: String::new(),
                    verdict: Some(GateVerdict::Infra(apparatus_absent_words(
                        step,
                        &what,
                        Some(name),
                    ))),
                },
            });
            break;
        }
        wrapped |= plan.own_scope;
        // The record says which step this run is on, so a reader - a pane on the gate host, a daemon
        // that wants this directory - knows without asking the daemon that started it.
        mine = mine.at_step(i + 1, step, now_ms());
        let _ = remote.own(&mine);
        let started = now_ms();
        let wrapped;
        let command = if in_firecode {
            wrapped = super::gate_firecode::launch_with_subject(
                super::gate_firecode::REMOTE_BIN,
                plan.command,
                &remote.tree,
                subject,
            );
            wrapped.as_str()
        } else {
            plan.command
        };
        let (end, refused) =
            remote.run_step(command, plan.own_scope, (i + 1, steps.len()), ctl, subject);
        let elapsed = now_ms().saturating_sub(started);
        let judged = judge(
            step,
            end,
            StepMemory::Elsewhere(name.to_string()),
            0,
            ctl.budget,
            &refused,
        );
        let last = judged.verdict.is_some();
        done.push(Done {
            command: step.clone(),
            started_ms: started,
            elapsed_ms: elapsed,
            judged,
        });
        if last {
            break;
        }
    }
    // A step wrapped in a scope of its own is said on the first row of the log.
    if let Some(line) = apparatus.evidence(name, wrapped)
        && let Some(first) = done.first_mut()
    {
        first.judged.output = if first.judged.output.is_empty() {
            line
        } else {
            format!("{line}\n{}", first.judged.output.trim_end())
        };
    }
    // Where the time went, on the first row of the log: a first gate on a host pays for a transport and
    // a build cache that are nobody's code, and a row that says *twenty minutes* has to say which.
    if let Some(first) = done.first_mut() {
        let note = cost.line(&remote, ctl.budget);
        first.judged.output = if first.judged.output.is_empty() {
            note
        } else {
            format!("{}\n{note}", first.judged.output.trim_end())
        };
    }
    assemble(steps, done)
}

/// Every step `not_run`, and the reason the gate could not run at all.
fn infra(steps: &[String], why: String) -> GateRun {
    super::gate::not_run(
        steps,
        format!(
            "the gate could not run on the declared host: {why}. Nothing was judged — the tip is \
             UNJUDGED, not red, and the queue is not halted by it: it is gated again on a later \
             pass. `[queue] gate_host` in the project's leticode.toml (or `--gate-host`) chooses \
             the machine, and an empty value runs the gate here."
        ),
    )
}

/// Every step `not_run`, for a run that judged nothing.
fn not_run(steps: &[String]) -> Vec<letibot_tokencore::store::MergeGateStep> {
    steps
        .iter()
        .map(|s| letibot_tokencore::store::MergeGateStep {
            command: s.clone(),
            outcome: MergeGateOutcome::NotRun,
            output: String::new(),
            started_ms: 0,
            elapsed_ms: 0,
        })
        .collect()
}

/// A wait for another run's verdict that outlived the gate's own deadline: TIMED OUT, and said so -
/// the tip is not green because somebody else's gate was slow.
fn timed_out_waiting(steps: &[String], waited: &Owner, host: &str, ctl: &GateControl) -> GateRun {
    GateRun {
        steps: not_run(steps),
        verdict: GateVerdict::TimedOut(format!(
            "the gate's deadline ({}) passed while this daemon waited for `{}` to finish on {host}; \
             nothing here was judged",
            clause_of(ctl.budget),
            waited.words()
        )),
    }
}

/// A wait for another run's verdict that this daemon ended: nothing was judged about the code, so
/// the tip keeps its retry rather than becoming a verdict.
fn stopped_waiting(steps: &[String], why: &str) -> GateRun {
    GateRun {
        steps: not_run(steps),
        verdict: GateVerdict::Stopped(format!("the wait for another run's verdict ended: {why}")),
    }
}

/// The `age_ms=` a run script answered with.
fn age_of(said: &str) -> Option<u64> {
    said.lines()
        .find_map(|l| l.trim().strip_prefix("age_ms="))
        .and_then(|n| n.trim().parse().ok())
}

/// The record between the age line and `record-end`, as the run script printed it.
fn record_of(said: &str) -> &str {
    let Some((_, after)) = said.split_once("age_ms=") else {
        return "";
    };
    let Some((_, rest)) = after.split_once('\n') else {
        return "";
    };
    rest.split("record-end").next().unwrap_or("")
}

/// The run directory this gate holds - given back however the run ends. A killed or panicked gate
/// that left its lock behind would make every later gate on this host wait for a run that is gone.
struct Held<'a>(&'a Remote);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Who is running this gate, as a person reads it: `<host>/<owner>`, the daemon's own lease claim.
fn this_daemon_words() -> String {
    let me = super::lease::this_daemon();
    format!("{}/{}", me.host, me.owner)
}

/// One repository's gate directory on one host - where the tree, the git store and the build cache
/// live, and the connection they are reached through.
struct Remote {
    ssh: Ssh,
    /// The host's name, for the sentences a row carries.
    name: String,
    /// The landing worktree here, which is what is sent and where the log is written.
    local: PathBuf,
    /// `<root>/gate/<repo>-<hex>`, absolute on that machine - the same `<repo>-<hex>` the local
    /// landing directory uses (`git::landing_dir_in`), so a host and a box name one repository
    /// one way.
    dir: String,
    src: String,
    tree: String,
    target: String,
    run: String,
    /// Whether this gate is the one that makes the build cache - asked before `mkdir` touches it
    /// because a cold gate on a host is a whole dependency tree compiled from nothing.
    cold: bool,
    /// Free KiB on the filesystem the gate's directory is on, as the host answered at open: a first
    /// gate writes tens of gigabytes, and a machine with 6 GiB left is where a link fails with `Bus
    /// error`.
    free_kb: Option<u64>,
    /// The tick this gate's steps are poked on - the default here, a short one in a test.
    tick: Tick,
    /// How long this gate waits between two polls of a running step - `[queue]
    /// gate_poll_seconds` ([`super::gate::gate_poll`]), each drawn ±10% so a poll does not land on
    /// the same point of the host's own periodic work.
    poll: Duration,
    seq: AtomicU64,
}

/// The files one step keeps on the machine that runs it, and the tick its watchdog watches on. One
/// value, because the launcher writes all of them and every poll reads most of them.
#[derive(Debug, Clone)]
pub struct Files {
    pub launcher: String,
    /// The launcher's pid, which is its process group wherever the host has `setsid`.
    pub pid: String,
    pub out: String,
    pub exit: String,
    /// Where the daemon's pokes land, and what the step's watchdog reads them from.
    pub beat: String,
    /// The run directory's own heartbeat ([`run::BEAT`]): the run's liveness, where `beat` is the
    /// step's.
    pub run_beat: String,
    pub tick: Tick,
}

/// One step the host runs: its number on the host, which step it is of how many (what the pane
/// reads), its command, and whether it gets a cgroup of its own.
struct StepOnHost<'a> {
    n: usize,
    at: (usize, usize),
    step: &'a str,
    own_scope: bool,
}

impl Remote {
    fn open(name: &str, worktree: &Path) -> Result<Remote, String> {
        let hosts = Hosts::load();
        let Some(host) = hosts.get(name).cloned() else {
            return Err(hosts.refusal(name));
        };
        let ssh = Ssh::connect(host.clone(), None, Paths::from_env())?;
        // The root, made and read back as an absolute path: `expand_root` keeps a `~` for the FAR shell
        // (the rake RH1 and RH4 both paid for), and `pwd -P` turns that machine's home into a path this
        // side can splice anywhere, following symlinks.
        let root = expand_root(&host.root);
        let said = call_ok(
            &ssh,
            &format!("making the gate's root `{}` on {name}", host.root),
            &format!("mkdir -p {root} && cd {root} && pwd -P"),
            SETUP_BOUND,
        )?;
        let root = said.trim().to_string();
        if !root.starts_with('/') {
            return Err(format!(
                "`{}` on {name} answered {root:?} rather than an absolute path, so the gate has \
                 nowhere on that machine to put the tree",
                host.root
            ));
        }
        let dir = format!("{}/gate/{}", root.trim_end_matches('/'), dir_name(worktree));
        let src = format!("{dir}/src.git");
        let tree = format!("{dir}/tree");
        // Where this gate builds: `[queue] gate_cache_root` on THAT machine when it names one -
        // the placement's own `target/` is on whatever disk the host's root landed on, and on a
        // box whose root is small that is the 223 GB nobody removed.
        let policy = super::gate_cache::policy();
        let target = match policy.root_there() {
            Some(cache) => format!("{}/{}", cache.trim_end_matches('/'), dir_name(worktree)),
            None => format!("{dir}/target"),
        };
        let run = format!("{dir}/run");
        // The stale caches on this host first, in a call of its own: a 223 GB `rm -rf` is minutes
        // and must not spend the setup call's bound less the gate never starts. A sweep that could
        // not answer is said and not fatal - a gate refused because a `find` timed out would be a
        // worse fault than the disk this exists for.
        if policy.days > 0 {
            let gate_root = format!("{}/gate", root.trim_end_matches('/'));
            let sweep = super::gate_cache::remote_sweep(&gate_root, policy.days);
            match call_ok(
                &ssh,
                &format!("reclaiming the stale gate caches on {name}"),
                &sweep,
                super::gate_cache::SWEEP_BOUND,
            ) {
                // Said on this daemon's stderr, where a person reads what a gate start did: the
                // host's own lines cannot log here by themselves.
                Ok(said) => {
                    for line in said.lines().map(str::trim) {
                        if line.starts_with("gate cache:") {
                            super::gate_cache::log(line);
                        }
                    }
                }
                Err(why) => eprintln!("  merge queue: {name}: no stale cache was reclaimed: {why}"),
            }
        }
        let said = call_ok(
            &ssh,
            &format!("asking what `{target}` already has, and how much room {name} has"),
            &format!(
                "if [ -d '{target}' ] && [ -n \"$(ls -A '{target}')\" ]; then echo cache=warm; \
                 else echo cache=cold; fi; \
                 mkdir -p '{dir}' '{run}' '{target}'; \
                 echo \"free=$(df -P -k '{target}' | tail -1 | awk '{{print $4}}')\""
            ),
            SETUP_BOUND,
        )?;
        // Named fields, not line positions: a login shell is entitled to say something of its own before
        // these lines, and a `motd` read as a cache state is a sentence about the wrong thing.
        let field = |key: &str| -> Option<String> {
            said.lines()
                .find_map(|l| l.trim().strip_prefix(key).map(|v| v.trim().to_string()))
        };
        let cold = field("cache=").as_deref() != Some("warm");
        let free_kb = field("free=").and_then(|kb| kb.parse::<u64>().ok());
        // The floor, on the filesystem this host's target is on: a gate that has to build 200 GB
        // of artifacts into 4 GiB free fails minutes later with a linker `Bus error`, and its row
        // would call that a fault in the branch.
        if let Some(kb) = free_kb
            && kb.saturating_mul(1024) < policy.min_free
        {
            return Err(format!(
                "gate not run: {} free on {name}, needs {}. `[queue] gate_min_free` is this floor; \
                 `gate_cache_root` moves the build cache to a disk with room",
                letibot_tools::lifecycle::human_bytes(kb.saturating_mul(1024)),
                letibot_tools::lifecycle::human_bytes(policy.min_free)
            ));
        }
        let r = Remote {
            src,
            tree,
            target,
            run,
            cold,
            free_kb,
            tick: Tick::default(),
            poll: super::gate::gate_poll(),
            ssh,
            name: name.to_string(),
            local: worktree.to_path_buf(),
            dir: dir.clone(),
            seq: AtomicU64::new(0),
        };
        // From here the wrapper points at the tree, because a toolchain is pinned by the
        // `mise.toml`/`.tool-versions` in the tree the work is in - and because `mise exec -C` REFUSES
        // a directory that does not exist, so the directory had to be made first.
        let mut r = r;
        r.ssh = r.ssh.clone().with_dir(r.dir.clone());
        Ok(r)
    }

    fn next(&self) -> usize {
        self.seq.fetch_add(1, Ordering::Relaxed) as usize
    }

    // -- one run per repository per host ------------------------------------------------------

    /// The run's lock directory, its record and the file every poll pokes.
    fn lock_path(&self) -> String {
        format!("{}/{}", self.run, run::LOCK)
    }

    fn owner_path(&self) -> String {
        format!("{}/{}", self.lock_path(), run::OWNER)
    }

    fn beat_path(&self) -> String {
        format!("{}/{}", self.run, run::BEAT)
    }

    /// Take this repository's run directory, or say what is already in it: one `mkdir`, and - when
    /// it is somebody else's - the record and how long ago the host last heard from them, in the
    /// host's own clock.
    fn claim_run(&self) -> Result<Claim, String> {
        let said = self.call(
            &format!(
                "asking who is gating {} on {}",
                run::dir_tail(&self.dir),
                self.name
            ),
            &run::claim_script(&self.lock_path(), &self.beat_path()),
            SETUP_BOUND,
        )?;
        if said.contains("claim=mine") {
            return Ok(Claim::Ours);
        }
        let age = age_of(&said).unwrap_or(u64::MAX);
        Ok(run::claim_of(
            Some(Owner::parse(record_of(&said)).unwrap_or_default()),
            age,
        ))
    }

    /// Write the record - before the first step, and again as each step starts, so a reader knows
    /// which step it is on without asking the daemon that started it.
    fn own(&self, o: &Owner) -> Result<(), String> {
        self.feed(
            &format!("recording the gate on {}", self.name),
            &format!("cat > '{}'", self.owner_path()),
            SETUP_BOUND,
            o.render().as_bytes(),
        )
    }

    /// Give the run directory back: the lock and its record go with it.
    fn release(&self) {
        let _ = self.call(
            &format!("releasing the gate directory on {}", self.name),
            &run::release_script(&self.lock_path()),
            KILL_BOUND,
        );
    }

    /// Say the run is alive. The transfer of a cold tree can be fifteen minutes of silence, so the
    /// daemon says so before and after it - a silence of [`run::STALE_MS`] is then a daemon that is
    /// gone, not a transfer that is slow.
    fn beat(&self) {
        let _ = self.call(
            &format!("hearing the gate on {} still runs", self.name),
            &run::beat_line(&self.beat_path()),
            POLL_BOUND,
        );
    }

    /// Is the run in the directory still going? The lock's own existence is the answer.
    fn locked(&self) -> bool {
        self.call(
            &format!("asking whether a gate is still running on {}", self.name),
            &format!("[ -d '{}' ] && echo held || echo free", self.lock_path()),
            POLL_BOUND,
        )
        .map(|said| said.contains("held"))
        // A host that cannot be asked is not a host to start a second suite on.
        .unwrap_or(true)
    }

    /// Wait for the run holding the directory to end, then read what IT judged - one gate on one
    /// repository gives one verdict, however many daemons wanted to run it.
    fn join(&self, waited: &Owner, steps: &[String], ctl: &GateControl) -> GateRun {
        let mut rng = letibot_http::retry::fresh_seed();
        while self.locked() {
            if ctl.past() {
                return timed_out_waiting(steps, waited, &self.name, ctl);
            }
            if ctl.stop.load(Ordering::Relaxed) {
                return stopped_waiting(steps, "the daemon is stopping");
            }
            if !(ctl.alive)() {
                return stopped_waiting(steps, "this daemon lost the repository's lease");
            }
            super::sleep_unless_stopped(jittered(self.poll, &mut rng), ctl.stop);
        }
        match self.verdict_of(steps, ctl) {
            Ok(run) => run,
            Err(why) => infra(
                steps,
                format!(
                    "another run was gating this repository on {} ({}) and ended, and its verdict \
                     could not be read: {why}",
                    self.name,
                    waited.words()
                ),
            ),
        }
    }

    /// The verdict the run in the directory came to, from the step files it left: its output and
    /// its exit status, judged by the same rule a local gate judges by. The times are that run's,
    /// and this daemon does not know them.
    fn verdict_of(&self, steps: &[String], ctl: &GateControl) -> Result<GateRun, String> {
        let mut done: Vec<Done> = Vec::new();
        for (i, step) in steps.iter().enumerate() {
            let files = self.files(i);
            let Some(code) = self.read_file(&files.exit)? else {
                break;
            };
            let code: i32 = code
                .trim()
                .parse()
                .map_err(|_| format!("`{}`'s exit was {code:?}", files.exit))?;
            let out = self.read_file(&files.out)?.unwrap_or_default();
            let judged = judge(
                step,
                ended(code, super::gate::text_excerpt(&out)),
                StepMemory::Elsewhere(self.name.clone()),
                0,
                ctl.budget,
                "",
            );
            let last = judged.verdict.is_some();
            done.push(Done {
                command: step.clone(),
                started_ms: 0,
                elapsed_ms: 0,
                judged,
            });
            if last {
                break;
            }
        }
        if done.is_empty() {
            return Err("it left no step of its own behind".into());
        }
        Ok(assemble(steps, done))
    }

    /// One file's whole text on the host - `None` when it is not there.
    fn read_file(&self, path: &str) -> Result<Option<String>, String> {
        let said = self.call(
            &format!("reading `{path}` on {}", self.name),
            &format!("if [ -f '{path}' ]; then echo file=yes; cat '{path}'; else echo file=no; fi"),
            SETUP_BOUND,
        )?;
        match said.contains("file=yes") {
            true => Ok(Some(
                said.split_once('\n')
                    .map(|(_, rest)| rest)
                    .unwrap_or("")
                    .to_string(),
            )),
            false => Ok(None),
        }
    }

    /// End what a run nobody drives left behind, so the tree and the build cache are not two runs'
    /// at once - its step group first, then the directory itself.
    fn end_stale(&self, o: &Owner) {
        let at = o.step.saturating_sub(1);
        let _ = self.call(
            &format!("ending a gate nobody drives on {}", self.name),
            &kill_script(&self.files(at).pid),
            KILL_BOUND,
        );
        self.release();
    }

    // -- the far side's file names, one per step ------------------------------------------------

    fn files(&self, n: usize) -> Files {
        let run = self.run.as_str();
        Files {
            launcher: format!("{run}/step-{n}.sh"),
            pid: format!("{run}/step-{n}.pid"),
            out: format!("{run}/step-{n}.out"),
            exit: format!("{run}/step-{n}.exit"),
            beat: format!("{run}/step-{n}.beat"),
            run_beat: self.beat_path(),
            tick: self.tick,
        }
    }
    /// The marker a poll's answer leads with - unique per run and step, so the step's own output cannot
    /// be mistaken for it and a login shell's chatter is skipped rather than parsed.
    fn tag(&self, n: usize) -> String {
        format!("@@letibot-gate-{}-{n}@@", std::process::id())
    }

    // -- one call, bounded and through the breaker ----------------------------------------------

    fn call(&self, what: &str, script: &str, within: Duration) -> Result<String, String> {
        let argv = self.ssh.argv(&self.ssh.remote_command(script));
        let answer = run(
            what,
            &self.name,
            self.ssh.program(),
            &argv,
            within,
            None,
            true,
        )
        .map_err(|m| m.why)?;
        if answer.code == 0 {
            return Ok(String::from_utf8_lossy(&answer.out).into_owned());
        }
        Err(answer.refusal(what, &self.name))
    }

    /// The same call, with bytes on its stdin - how the launcher and the bundle leave this box
    /// without being spliced into an argv.
    fn feed(&self, what: &str, script: &str, within: Duration, bytes: &[u8]) -> Result<(), String> {
        let argv = self.ssh.argv(&self.ssh.remote_command(script));
        let answer = run(
            what,
            &self.name,
            self.ssh.program(),
            &argv,
            within,
            Some(bytes),
            true,
        )
        .map_err(|m| m.why)?;
        if answer.code == 0 {
            Ok(())
        } else {
            Err(answer.refusal(what, &self.name))
        }
    }

    // -- the tree, on the host --------------------------------------------------------------

    /// Put the landing tree on the host - the bundle (the repository's metadata), the worktree at the
    /// tip, and then the tree itself over `rsync`.
    fn prepare(&self, ctl: &GateControl, cost: &mut Cost) -> Result<(), String> {
        let head = git::rev_parse(&self.local, "HEAD").ok_or_else(|| {
            format!(
                "the landing tree {} has no HEAD to send",
                self.local.display()
            )
        })?;
        let branches: Vec<String> = ["main", "master"]
            .iter()
            .filter(|b| git::rev_parse(&self.local, &format!("refs/heads/{b}")).is_some())
            .map(|b| b.to_string())
            .collect();
        self.check(ctl)?;
        // What the host already has, as the bundle's prerequisites - its own refs are the record
        // so there is no stamp file to fall out of step with the repository.
        let began = Instant::now();
        let have = self.call(
            &format!("asking what {} already has", self.name),
            &format!(
                "mkdir -p '{}' && [ -d '{}' ] || git init -q --bare '{}'; \
                 git -C '{}' for-each-ref --format='%(objectname)' refs/gate refs/heads 2>/dev/null",
                self.dir, self.src, self.src, self.src
            ),
            SETUP_BOUND,
        )?;
        let have: Vec<&str> = have
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if !have.contains(&head.as_str()) {
            self.send_bundle(&head, &branches, &have, ctl)?;
        }
        cost.repo_ms = Some(began.elapsed().as_millis() as u64);
        self.check(ctl)?;
        let began = Instant::now();
        self.call(
            &format!("putting the landing tree at {head} on {}", self.name),
            &worktree_script(&self.src, &self.tree, &head),
            SETUP_BOUND,
        )?;
        // The bare store the host's worktree points into has no HEAD of its own: point it at the
        // tip being judged, so a reader of the worktree's repository identity resolves `HEAD`.
        self.call(
            &format!(
                "pointing the host repository's HEAD at the gated tip on {}",
                self.name
            ),
            &format!(
                "git -C {src} update-ref refs/gate/tip {head} && \
                 git -C {src} symbolic-ref HEAD refs/gate/tip",
                src = sq(&self.src),
                head = sq(&head),
            ),
            SETUP_BOUND,
        )?;
        cost.checkout_ms = Some(began.elapsed().as_millis() as u64);
        self.check(ctl)?;
        let began = Instant::now();
        self.beat();
        self.rsync(ctl)?;
        self.beat();
        cost.tree_ms = Some(began.elapsed().as_millis() as u64);
        Ok(())
    }

    fn has_commit(&self, sha: &str) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&self.local)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// The tip and the target branch as one (usually thin) bundle, sent on the connection's stdin.
    fn send_bundle(
        &self,
        head: &str,
        branches: &[String],
        have: &[&str],
        ctl: &GateControl,
    ) -> Result<(), String> {
        let local = std::env::temp_dir().join(format!(
            "letibot-gate-bundle-{}-{}.bundle",
            std::process::id(),
            self.next()
        ));
        let mut args: Vec<String> = vec![
            "-C".into(),
            self.local.display().to_string(),
            "bundle".into(),
            "create".into(),
            local.display().to_string(),
            "HEAD".into(),
        ];
        args.extend(branches.iter().cloned());
        // A base this repository lacks is fatal to `git bundle`: the host keeps the commits of a
        // repository that was since recreated or rewritten at the same path.
        let have: Vec<&str> = have
            .iter()
            .copied()
            .filter(|sha| self.has_commit(sha))
            .collect();
        if !have.is_empty() {
            args.push("--not".into());
            args.extend(have.iter().map(|s| s.to_string()));
        }
        let made = std::process::Command::new("git")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("running git bundle: {e}"))?;
        let bytes = if made.status.success() {
            std::fs::read(&local).unwrap_or_default()
        } else {
            Vec::new()
        };
        if bytes.is_empty() {
            let _ = std::fs::remove_file(&local);
            return Err(format!(
                "git bundle produced nothing for {head} on {}: {}",
                self.name,
                String::from_utf8_lossy(&made.stderr).trim()
            ));
        }
        // The refspecs are the BUNDLE's heads, not the ones this side asked for: a thin bundle whose
        // prerequisite already covers a branch drops that ref, so what to fetch is read off the bundle
        // rather than assumed.
        let refspecs = bundle_refspecs(&local, head)?;
        let _ = std::fs::remove_file(&local);
        self.check(ctl)?;
        let remote = format!("{}/in.bundle", self.dir);
        self.feed(
            &format!("sending {head} to {} ({} bytes)", self.name, bytes.len()),
            &format!("cat > '{remote}'"),
            TRANSFER_BOUND,
            &bytes,
        )?;
        self.call(
            &format!("storing {head} on {}", self.name),
            &format!(
                "git -C '{}' fetch --no-tags '{}' {} && rm -f '{}'",
                self.src,
                remote,
                refspecs.iter().map(|r| sq(r)).collect::<Vec<_>>().join(" "),
                remote
            ),
            TRANSFER_BOUND,
        )?;
        Ok(())
    }

    /// The landing tree, over the host's declared key and root.
    fn rsync(&self, ctl: &GateControl) -> Result<(), String> {
        self.check(ctl)?;
        let argv = rsync_argv(&self.ssh, &self.local, &self.tree);
        let what = "sending the landing tree".to_string();
        let answer = run(
            &what,
            &self.name,
            Path::new("rsync"),
            &argv,
            TRANSFER_BOUND,
            None,
            true,
        )
        .map_err(|m| m.why)?;
        if answer.code == 0 {
            return Ok(());
        }
        Err(format!(
            "{} — nothing was run there",
            answer.refusal(&what, &self.name)
        ))
    }

    /// The deadline, the daemon's stop flag and the lease, asked between the calls that arrange
    /// things - a stop must not wait out a `git fetch`.
    fn check(&self, ctl: &GateControl) -> Result<(), String> {
        if ctl.past() {
            return Err("the gate's deadline passed before the tree was on the host".into());
        }
        if ctl.stop.load(Ordering::Relaxed) {
            return Err("the daemon stopped before the tree was on the host".into());
        }
        if !(ctl.alive)() {
            return Err(
                "this daemon lost the repository's lease before the tree was on the host, and a \
                 daemon that does not own the repository may not land into it"
                    .into(),
            );
        }
        Ok(())
    }

    // -- one step ---------------------------------------------------------------------------

    /// The tools the steps name that this machine has not got - one call, and none when the steps
    /// name no tool. A probe that cannot answer is a gate that cannot know, so it is said rather
    /// than guessed past: the next call would have been the step's own launch.
    fn lacking(&self, steps: &[String]) -> Result<Vec<String>, String> {
        let tools = tools_of(steps);
        if tools.is_empty() {
            return Ok(Vec::new());
        }
        let said = self.call(
            &format!(
                "asking {} whether it has the tools the gate runs",
                self.name
            ),
            &tool_probe(&self.tree, &tools),
            SETUP_BOUND,
        )?;
        Ok(tools_missing(&said, &tools))
    }

    /// What this machine can do about the apparatus a step demands - one call, and only when a
    /// step carries the prefix, so a project whose gate demands nothing pays nothing. A probe
    /// that cannot answer changes NOTHING
    fn apparatus(&self, steps: &[String], env: &BTreeMap<String, String>) -> Apparatus {
        if !steps.iter().any(|s| apparatus_prefix(s).is_some()) {
            return Apparatus::default();
        }
        match self.call(
            &format!("asking {} what apparatus it has", self.name),
            &apparatus_probe_for(env),
            SETUP_BOUND,
        ) {
            Ok(said) => apparatus_from(&said),
            Err(_) => Apparatus::default(),
        }
    }

    /// One step on the host: start it detached, poll it, and kill its group if it outlives the gate.
    /// The log arrives at the local path the local gate would have written, so the pane and the failure
    /// excerpt do not change.
    fn run_step(
        &self,
        step: &str,
        own_scope: bool,
        at: (usize, usize),
        ctl: &GateControl,
        subject: &super::gate::GateSubject,
    ) -> (StepEnd, String) {
        // The files are named by the step's position in the run, because that is how every
        // reader finds them when this daemon is gone: `verdict_of` reads `files(i)` per step and
        // `end_stale` kills `files(o.step - 1)`. A number drawn from this `Remote`'s sequence -
        // which the bundle's temp name also draws from - shifts them by one once a bundle is sent.
        let n = at.0 - 1;
        let log = match tempfile_in(&self.local) {
            Ok(l) => l,
            Err(e) => return (StepEnd::Infra(e), String::new()),
        };
        if let Err(e) = std::fs::File::create(&log) {
            return (
                StepEnd::Infra(format!("{}: {e}", log.display())),
                String::new(),
            );
        }
        // The same tail as a local gate's: this box's copy of the log is what the polls append to, so a
        // pane reads the running step of a gate on another machine here. The step is published at
        // its launch ([`Self::run_step_into`]), when its command is the one running.
        let _running = super::gate::step_guard(&self.local);
        let job = StepOnHost {
            n,
            at,
            step,
            own_scope,
        };
        let end = self.run_step_into(job, &log, ctl, subject);
        let _ = std::fs::remove_file(&log);
        let refused = match end {
            StepEnd::Red(..) => self.refusals(n),
            _ => String::new(),
        };
        (end, refused)
    }

    /// What `apparatus::present` appended to the step's refusals file there (the launcher names it
    /// beside the step's output). Nothing when it cannot be read: a red is then the code's.
    fn refusals(&self, n: usize) -> String {
        let tag = format!("{}-refused", self.tag(n));
        let script = format!(
            "echo '{tag}'; cat '{}.refused' 2>/dev/null; true",
            self.files(n).out
        );
        match self.call("reading the step's refusals", &script, SETUP_BOUND) {
            Ok(said) => said
                .split_once(&format!("{tag}\n"))
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    fn run_step_into(
        &self,
        s: StepOnHost<'_>,
        log: &Path,
        ctl: &GateControl,
        subject: &super::gate::GateSubject,
    ) -> StepEnd {
        let StepOnHost {
            n,
            at,
            step,
            own_scope,
        } = s;
        let files = self.files(n);
        let launcher = launcher_script_for_env(
            step,
            &self.tree,
            &self.target,
            &files,
            own_scope,
            subject,
            &ctl.gate_env,
        );
        let script = files.launcher.clone();
        if let Err(why) = self.feed(
            &format!("writing `{step}`'s launcher on {}", self.name),
            &format!("cat > '{script}'"),
            SETUP_BOUND,
            launcher.as_bytes(),
        ) {
            return StepEnd::Infra(why);
        }
        // The step files outlive the run that wrote them and keep their names across runs. The
        // launcher truncates `out` only when its step's subshell opens it - after the nice
        // re-exec, the pid write and the runtime-dir setup - and on a loaded host the first poll
        // lands between: it must find no file, not the previous run's bytes.
        if let Err(why) = self.call(
            &format!("starting `{step}` on {}", self.name),
            &format!(
                "rm -f '{}'; {}",
                files.out,
                launch_script(&script, &files.exit)
            ),
            SETUP_BOUND,
        ) {
            return StepEnd::Infra(why);
        }
        // R748: the command is running on the host now, and both clocks of the run start here -
        // the budget is armed once, at the first step's launch, and the worker measures it from
        // the same instant. The transfer of the tree and the launcher before this line are the
        // setup, bounded by their own cap.
        if at.0 == 1 {
            ctl.arm_at_step();
        }
        super::gate::watch_step(&self.local, step, at.0, at.1, log);
        let mut offset: u64 = 0;
        // When this daemon last asked the repository's lease holder whether it is still one. The
        // step's own liveness is not this clock: that is the poke every tick, inside the poll.
        let mut last_lease = Instant::now();
        // A poll that was not answered is a question to ask again, not a step to kill: what a miss says
        // is *the machine was busy*, and what ends a step is its own deadline.
        let mut missed: u32 = 0;
        let mut last_miss = String::new();
        let mut last_within = POLL_BOUND;
        // One seed for this gate's jitter: two daemons gating at once draw different waits.
        let mut rng = letibot_http::retry::fresh_seed();
        loop {
            if ctl.past() {
                self.kill(n);
                return StepEnd::Deadline(said_with_misses(
                    read_excerpt(log),
                    missed,
                    &last_miss,
                    last_within,
                ));
            }
            if ctl.stop.load(Ordering::Relaxed) {
                self.kill(n);
                return StepEnd::Stopped(read_excerpt(log), "the daemon is stopping".into());
            }
            if last_lease.elapsed() >= Duration::from_secs(5) {
                last_lease = Instant::now();
                if !(ctl.alive)() {
                    self.kill(n);
                    return StepEnd::Stopped(
                        read_excerpt(log),
                        "this daemon lost the repository's lease, so it may not land".into(),
                    );
                }
            }
            // A poll never outlives the gate: the last one before the deadline is bounded by what
            // is left of it, so the verdict arrives when the deadline says and not a bound later.
            let within = POLL_BOUND.min(ctl.deadline().saturating_duration_since(Instant::now()));
            last_within = within;
            let answered = match self.poll(n, offset, within) {
                Ok(poll) => {
                    missed = 0;
                    if !poll.bytes.is_empty() {
                        offset += poll.bytes.len() as u64;
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .append(true)
                            .create(true)
                            .open(log)
                        {
                            let _ = f.write_all(&poll.bytes);
                        }
                    }
                    if let Some(code) = poll.exit {
                        let tail = read_excerpt(log);
                        return ended(code, tail);
                    }
                    true
                }
                Err(miss) if miss.unreached => {
                    // No machine answered, so there is nothing to wait for - this is not a slow host.
                    // The group is killed and the step is UNJUDGED, because nothing about the code was
                    // read.
                    self.kill(n);
                    return StepEnd::Infra(format!(
                        "{}: `{step}` was started on {} and its process group was killed here. \
                         What it had written is above, and nothing was judged about the code",
                        miss.why, self.name
                    ));
                }
                Err(miss) => {
                    missed += 1;
                    last_miss = miss.why;
                    false
                }
            };
            // Not a backoff: a poll IS the poke, so this spacing is the step's heartbeat, and the
            // project's number is only what the watchdog's window can carry. A miss keeps the tick,
            // because a retry is worth making at once where the last one found the host busy.
            let nap = if answered {
                jittered(self.poll, &mut rng)
            } else {
                files.tick.every
            };
            super::sleep_unless_stopped(nap, ctl.stop);
        }
    }

    /// How the step is, and whatever it has written since `offset` - one round trip, so a
    /// step's progress and its state cannot disagree about which moment they describe. The round
    /// trip IS the poke: the far side bumps the beat before it answers, so a daemon that stops
    /// asking is a daemon the step's own watchdog ends. `within` is [`POLL_BOUND`] or what is left
    /// of the gate, whichever is less
    fn poll(&self, n: usize, offset: u64, within: Duration) -> Result<Poll, Missed> {
        let tag = self.tag(n);
        let script = poll_script(&tag, &self.files(n), offset);
        let argv = self.ssh.argv(&self.ssh.remote_command(&script));
        let what = format!("asking how `{}` is doing", self.name);
        let answer = run_poll(&what, &self.name, self.ssh.program(), &argv, within)?;
        if answer.code == SSH_TROUBLE {
            return Err(Missed::gone(answer.refusal(&what, &self.name)));
        }
        if answer.code != 0 && answer.out.is_empty() {
            return Err(Missed::gone(answer.refusal(&what, &self.name)));
        }
        let at = find(&answer.out, tag.as_bytes()).ok_or_else(|| {
            Missed::gone(format!(
                "{} answered without this gate's marker: {}",
                self.name,
                tail(&String::from_utf8_lossy(&answer.out), 400)
            ))
        })?;
        let rest = &answer.out[at + tag.len()..];
        let nl = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let line = String::from_utf8_lossy(&rest[..nl]).into_owned();
        let mut fields = line.split_whitespace();
        let _alive = fields.next();
        let exit = fields.next().and_then(|e| e.parse::<i32>().ok());
        let bytes = if nl < rest.len() {
            rest[nl + 1..].to_vec()
        } else {
            Vec::new()
        };
        Ok(Poll { exit, bytes })
    }

    /// `SIGTERM` to the far side's group, five seconds, then `SIGKILL` - the local gate's own
    /// discipline, one machine over. `kill -TERM -<pid>` is the group because the launcher is
    /// `setsid`'d
    fn kill(&self, n: usize) {
        let script = kill_script(&self.files(n).pid);
        let _ = self.call(
            &format!("ending the gate's step on {}", self.name),
            &script,
            KILL_BOUND,
        );
    }
}

/// What one poll answered: the step's exit code when it has one, and the bytes it wrote since the last
/// poll.
struct Poll {
    exit: Option<i32>,
    bytes: Vec<u8>,
}

/// Why a call did not answer, and whether the far side was reached at all - the same words to a person
/// and two different verdicts to the gate.
#[derive(Debug)]
struct Missed {
    why: String,
    /// `true` when nothing reached the machine: ssh could not dial it, the breaker has already decided
    /// it is down, or the far side ran nothing. `false` when the question was sent and this box's clock
    /// ran out first - a machine too busy to answer, which is asked again.
    unreached: bool,
}

impl Missed {
    /// The call was made and no answer came back in time - ask again.
    fn slow(why: String) -> Missed {
        Missed {
            why,
            unreached: false,
        }
    }
    /// No machine answered - there is nothing to wait for.
    fn gone(why: String) -> Missed {
        Missed {
            why,
            unreached: true,
        }
    }
}

/// Where a first gate's time went - the three phases before the first step, measured, plus what the
/// host's own build cache was: a cold cache is a whole dependency tree compiled inside the steps.
#[derive(Default)]
struct Cost {
    repo_ms: Option<u64>,
    checkout_ms: Option<u64>,
    tree_ms: Option<u64>,
}

impl Cost {
    /// One line for the gate's log: what arrived, how long it took, and what the host had room
    /// for.
    fn line(&self, r: &Remote, budget: Duration) -> String {
        let at = |v: Option<u64>| match v {
            Some(ms) => format!("{:.2} s", ms as f64 / 1000.0),
            None => "not reached".to_string(),
        };
        let transport = self.repo_ms.unwrap_or(0) + self.tree_ms.unwrap_or(0);
        let cache = if r.cold {
            "COLD — this gate made it, so the first step below pays for the whole dependency tree"
        } else {
            "warm"
        };
        format!(
            "[gate on {}: the repository {}, the checkout {}, the tree {} — {:.2} s of transport \
             out of the gate's {}; build cache {cache}; {}]",
            r.name,
            at(self.repo_ms),
            at(self.checkout_ms),
            at(self.tree_ms),
            transport as f64 / 1000.0,
            clause_of(budget),
            free_words(r.free_kb),
        )
    }

    /// The same line as a paragraph on a failure, or nothing at all when no phase was measured.
    fn said(&self, r: &Remote, budget: Duration) -> String {
        if self.repo_ms.is_none() && self.checkout_ms.is_none() && self.tree_ms.is_none() {
            return String::new();
        }
        format!("\n\n{}", self.line(r, budget))
    }
}

/// Free space as a sentence says it.
fn free_words(kb: Option<u64>) -> String {
    match kb {
        Some(kb) if kb >= 1024 * 1024 => {
            format!(
                "{:.1} GiB free on that filesystem",
                kb as f64 / (1024.0 * 1024.0)
            )
        }
        Some(kb) => format!("{:.1} MiB free on that filesystem", kb as f64 / 1024.0),
        None => "free space unknown there".to_string(),
    }
}

/// The step's tail, and what the gate was doing when its deadline came - a verdict has to
/// say that the last minutes of it were spent asking a question nobody answered. `bound` is
/// the bound the LAST poll was given
fn said_with_misses(tail: String, missed: u32, last: &str, bound: Duration) -> String {
    if missed == 0 {
        return tail;
    }
    format!(
        "{tail}\n\n[gate: {} in a row were not answered within {} s while this step ran — the \
         last said: {last}]",
        many(missed as usize, "poll", "polls"),
        bound.as_secs()
    )
}

/// A far-side step's exit status as [`StepExit`] - and the difference matters, which is why
/// this is a function with a test rather than a `Code(n)`.
pub fn exit_of(code: i32) -> StepExit {
    if (129..=192).contains(&code) {
        StepExit::Signal(code - 128)
    } else {
        StepExit::Code(code)
    }
}

fn ended(code: i32, tail: String) -> StepEnd {
    match exit_of(code) {
        StepExit::Code(0) => StepEnd::Ok(tail),
        other => StepEnd::Red(tail, other),
    }
}

// ---------------------------------------------------------------------------------------------
// The far side's scripts, as values
// ---------------------------------------------------------------------------------------------

/// The launcher - one file per step, sent over the connection's stdin and never spliced into an
/// argv, so the step's text needs no quoting. `( … )` is a subshell, not `{ … }`. `ulimit -Sc 0`
/// covers the step and everything it forks: a step the gate kills for size dumps no core. The last
/// thing it starts is the watchdog ([`gate_tick::watchdog_script`]), so a step whose daemon stops
/// poking it - a crash, a `SIGKILL`, a box that went to sleep - ends itself.
pub fn launcher_script(
    step: &str,
    tree: &str,
    target: &str,
    files: &Files,
    own_scope: bool,
) -> String {
    launcher_script_for(
        step,
        tree,
        target,
        files,
        own_scope,
        &super::gate::GateSubject::default(),
    )
}

/// [`launcher_script`] for a run that carries what it is compared against: the base is exported and
/// the changed-path list is written on the host, beside the step's output.
pub fn launcher_script_for(
    step: &str,
    tree: &str,
    target: &str,
    files: &Files,
    own_scope: bool,
    subject: &super::gate::GateSubject,
) -> String {
    launcher_script_for_env(
        step,
        tree,
        target,
        files,
        own_scope,
        subject,
        &BTreeMap::new(),
    )
}

/// [`launcher_script_for`] with the project's `[queue] gate_env` exported over the defaults.
pub fn launcher_script_for_env(
    step: &str,
    tree: &str,
    target: &str,
    files: &Files,
    own_scope: bool,
    subject: &super::gate::GateSubject,
    env: &BTreeMap<String, String>,
) -> String {
    let Files {
        pid,
        out,
        exit,
        beat,
        tick,
        ..
    } = files;
    let watchdog = gate_tick::watchdog_script(beat, tick);
    // A step that needs a cgroup of its own gets one from systemd, not from this daemon: a
    // transient delegated scope is the one shape that is the step's alone. The weights are the
    // scope's, so a gate shares the box instead of taking it. The subshell stays a subshell and
    // the step stays the project's own text, quoted once
    let run = if own_scope {
        format!(
            "exec systemd-run --user --scope -p Delegate=yes -p CPUWeight={GATE_CPU_WEIGHT} \
             -p IOWeight={GATE_IO_WEIGHT} --quiet -- bash -c {}",
            sq(step)
        )
    } else {
        step.to_string()
    };
    // The apparatus, exported by the launcher and computed on the host: the three paths
    // `scripts/gate-env.sh` threads for the local gate, by the same rule - the caller's value if
    // it named one, else the box's file under the real HOME, only when it is there. `gate-env.sh`
    // itself cannot wrap the step: its `exec env -i "$@"` cannot exec a shell builtin, and it
    // copies the config into a scratch the run dir will not take.
    let apparatus = "real=${HOME:-/nonexistent}; \\
         for a in \\
           LETIBOT_VOCAB_GGUF=\"$real/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf\" \\
           LETIBOT_GLM_GGUF=\"$real/models/glm-5.3-flash/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf\" \\
           LETIBOT_CALIBRATION=\"$real/.local/share/letibot/calibration\"; do \\
           n=${a%%=*}; v=${a#*=}; cur=${!n:-}; [ -z \"$cur\" ] || v=$cur; \\
           [ -e \"$v\" ] && export \"$n=$v\"; done; \\
         unset real a n v cur";
    // The step's runtime dir, as `scripts/gate-env.sh` gives a local step: its own short directory,
    // with the host's user manager socket linked in, so the manager is reachable and the
    // operator's own sockets in the real runtime dir are not. No session bus - it carries the keyring.
    // TMPDIR is kept short (else `/tmp`) because tests derive AF_UNIX socket names from it and
    // the login shell's can be long enough to push the daemon's `-peer.sock` past `sun_path` (the
    // same reason rcheck gives bridge tests `/tmp`).
    let runtime = "export TMPDIR=\"${TMPDIR:-/tmp}\"; \
         [ \"${#TMPDIR}\" -le 7 ] || export TMPDIR=/tmp; \
         rt=$(mktemp -d \"$TMPDIR/g.XXXXXX\") || exit 96; \
         chmod 700 \"$rt\" || exit 96; \
         trap 'rm -rf \"$rt\"' EXIT; \
         real_run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}; \
         if [ -S \"$real_run/systemd/private\" ]; then \
           mkdir -p \"$rt/systemd\" && ln -sf \"$real_run/systemd/private\" \"$rt/systemd/private\"; \
         fi; \
         export XDG_RUNTIME_DIR=\"$rt\"; \
         unset DBUS_SESSION_BUS_ADDRESS; \
         unset real_run";
    // A step in a transient user scope: its bash moves itself into a leaf of the scope and enables
    // the scope root's controllers there, so `host_tree` can root a memory-capable tree beside the
    // leaf even when cargo, nextest and the tests share it. BASH_ENV is read once, by the `bash -c`
    // inside the scope, and that shell unsets it before the step runs.
    let leaf = if own_scope {
        "cat > \"$rt/scope-leaf\" <<'LEAF'\n\
line=$(cat /proc/self/cgroup 2>/dev/null) || line=\n\
own=/sys/fs/cgroup${line#*:*:}\n\
if [ -n \"${line#*:*:}\" ] && mkdir -p \"$own/step\" 2>/dev/null && echo $$ > \"$own/step/cgroup.procs\" 2>/dev/null; then\n\
  for c in $(cat \"$own/cgroup.controllers\" 2>/dev/null); do echo \"+$c\" > \"$own/cgroup.subtree_control\" 2>/dev/null || true; done\n\
fi\n\
unset BASH_ENV\n\
LEAF\n\
export BASH_ENV=\"$rt/scope-leaf\"; "
    } else {
        ""
    };
    // What the run is compared against, written on the host beside this step's output: the same two
    // facts a local step is handed in its environment (`gate.rs::StepEnv`).
    let subject = subject.prelude(&format!("{out}.changed"));
    let env = env_prelude(env);
    format!(
        "#!/bin/bash\n\
         if [ -z \"${{LETIBOT_GATE_NICED:-}}\" ]; then exec env LETIBOT_GATE_NICED=1 nice -n {GATE_STEP_NICE} bash \"$0\" \"$@\"; fi\n\
         echo $$ > '{pid}'\n\
         ulimit -Sc 0\n\
         cd '{tree}' || exit 97\n\
         mkdir -p \"$HOME/.cache/letibot/firecode\" 2>/dev/null || true\n\
         export CARGO_TARGET_DIR='{target}'\n\
         export CARGO_BUILD_JOBS=\"${{CARGO_BUILD_JOBS:-{GATE_DEFAULT_JOBS}}}\"\n\
         export NEXTEST_TEST_THREADS=\"${{NEXTEST_TEST_THREADS:-{GATE_DEFAULT_JOBS}}}\"\n\
         export RUST_TEST_THREADS=\"${{RUST_TEST_THREADS:-{GATE_DEFAULT_JOBS}}}\"\n\
         rm -f '{out}.refused'\n\
         export LETIBOT_APPARATUS_REFUSALS='{out}.refused'\n\
         {runtime}\n\
         {leaf}\n\
         {apparatus}\n\
         {env}{subject}\n\
         printf '0\\n' > '{beat}'\n\
         {watchdog} &\n\
         ( {run} ) > '{out}' 2>&1\n\
         echo $? > '{exit}'\n"
    )
}

/// Start it and go - detached, `setsid` where the host has it (so its pid is its process group and
/// [`kill_script`] reaches everything it forked), all three streams on `/dev/null` so the ssh call
/// returns rather than waiting for the step. `nice` is on the launcher, so the step and everything
/// it forks inherit the priority without the project's own text being rewritten.
pub fn launch_script(script: &str, exit: &str) -> String {
    format!(
        "rm -f '{exit}'; \
         if command -v setsid >/dev/null 2>&1; then setsid nice -n {GATE_NICE} bash '{script}' \
         </dev/null >/dev/null 2>&1 & \
         else nohup nice -n {GATE_NICE} bash '{script}' </dev/null >/dev/null 2>&1 & fi; echo started"
    )
}

/// How the step is, and what it has written since `offset` - the marker first, so a login
/// shell's own chatter is skipped, and the bytes after it are the step's, untouched. The poke is
/// the FIRST thing it does, because the round trip that fetches the output is also the one that
/// says the daemon is still here.
pub fn poll_script(tag: &str, files: &Files, offset: u64) -> String {
    let Files {
        pid,
        out,
        exit,
        beat,
        run_beat,
        ..
    } = files;
    format!(
        "{}; {}; \
         e=; if [ -f '{exit}' ]; then e=$(cat '{exit}' 2>/dev/null); fi; \
         a=no; if [ -f '{pid}' ]; then p=$(cat '{pid}' 2>/dev/null); \
         [ -n \"$p\" ] && kill -0 \"$p\" 2>/dev/null && a=yes; fi; \
         printf '{tag} %s %s\\n' \"$a\" \"$e\"; \
         tail -c +{} '{out}' 2>/dev/null",
        gate_tick::poke_script(beat),
        run::beat_line(run_beat),
        offset + 1
    )
}

/// End the step's group: `SIGTERM`, up to five seconds, then `SIGKILL` - the local gate's own numbers.
/// A host without `setsid` started the step as its own process, so the plain kill is the fallback
/// rather than a silently useless `-<pid>`.
pub fn kill_script(pid: &str) -> String {
    format!(
        "p=$(cat '{pid}' 2>/dev/null); \
         if [ -n \"$p\" ]; then \
           kill -TERM -\"$p\" 2>/dev/null || kill -TERM \"$p\" 2>/dev/null; \
           i=0; while kill -0 \"$p\" 2>/dev/null && [ $i -lt 50 ]; do sleep 0.1; i=$((i+1)); done; \
           kill -KILL -\"$p\" 2>/dev/null || kill -KILL \"$p\" 2>/dev/null; \
           echo \"ended $p\"; \
         else echo 'no pid file, so nothing to end'; fi"
    )
}

/// Put the host's worktree at `head` - the same three commands the local landing worktree
/// gets (`checkout --detach --force`, `reset --hard`, `clean -fd`), so a gate never judges
/// a file the previous one left behind. `-e`, not `-d`
pub fn worktree_script(src: &str, tree: &str, head: &str) -> String {
    format!(
        "if [ -e '{tree}/.git' ]; then \
           cd '{tree}' && git checkout --detach --force '{head}' && git reset --hard '{head}' && \
           git clean -fd; \
         else git -C '{src}' worktree add --detach '{tree}' '{head}'; fi"
    )
}

/// The `rsync` invocation, as a value - the brief's transport, and the one thing about it a
/// test can assert without a second machine. `-a` keeps modes and mtimes (a script's `+x`
/// matters). `--delete` so a file the branch REMOVED is gone there too.
pub fn rsync_argv(ssh: &Ssh, src: &Path, dest: &str) -> Vec<String> {
    let mut rsh = sq(&ssh.program().display().to_string());
    for flag in ssh.flags() {
        rsh.push(' ');
        rsh.push_str(&sq(&flag));
    }
    vec![
        "-a".to_string(),
        "--delete".to_string(),
        "--exclude=/.git".to_string(),
        "--exclude=/target".to_string(),
        "-e".to_string(),
        rsh,
        format!("{}/", src.display()),
        format!("{}:{}", ssh.destination(), dest),
    ]
}

/// `<repo>-<hex>` - the same name the local landing directory has (`git::landing_dir_in`), so one
/// repository is spelled one way on both machines.
pub fn dir_name(worktree: &Path) -> String {
    git::landing_dir_in(Path::new("."), worktree)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string())
}

/// The refspecs a bundle can actually be fetched by - its own heads, with `HEAD` renamed to
/// the ref the host's worktree is put at. `git bundle list-heads <file>` is one line per
/// ref the bundle carries.
fn bundle_refspecs(bundle: &Path, head: &str) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("git")
        .args(["bundle", "list-heads"])
        .arg(bundle)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("running git bundle list-heads: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git bundle list-heads {}: {}",
            bundle.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut specs = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some((_, name)) = line.split_once(' ') else {
            continue;
        };
        if name == "HEAD" {
            specs.push("+HEAD:refs/gate/tip".to_string());
        } else {
            specs.push(format!("+{name}:{name}"));
        }
    }
    if !specs.iter().any(|s| s.ends_with("refs/gate/tip")) {
        // No `HEAD` in the bundle: the tip itself is a prerequisite, which `prepare` has already
        // ruled out - but a ref the worktree can be put at is still needed, and the commit is
        // there, so name it by its sha.
        specs.push(format!("+{head}:refs/gate/tip"));
    }
    Ok(specs)
}

/// `poll` moved by ±10%: a poll that landed on the host's own periodic work (a compile every N
/// seconds) lands elsewhere next time. Half of it drawn by the tree's ±20% jitter is ±10% of the
/// whole, so one rule for "must not act in step" serves and nothing is copied.
fn jittered(poll: Duration, rng: &mut u64) -> Duration {
    let half = poll / 2;
    half + letibot_http::retry::spread(half, rng)
}

/// One shell word, quoted.
fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The end of `text`, at most `cap` bytes - [`super::gate::tail`]'s rule, for a sentence.
fn tail(text: &str, cap: usize) -> String {
    super::gate::tail(text, cap)
}

// ---------------------------------------------------------------------------------------------
// One bounded call
// ---------------------------------------------------------------------------------------------

/// One bounded call's answer, as the far side gave it - `Debug` because a test that expects a miss
/// prints the answer it got instead, and a panic saying `Answer` is not much of a sentence.
#[derive(Debug)]
struct Answer {
    out: Vec<u8>,
    err: Vec<u8>,
    code: i32,
}

impl Answer {
    /// What a failed call is told - the far side's own words when it had any, and a sentence about the
    /// machine when the failure was the connection rather than the command.
    fn refusal(&self, what: &str, host: &str) -> String {
        let said = if self.err.is_empty() {
            String::from_utf8_lossy(&self.out).trim().to_string()
        } else {
            String::from_utf8_lossy(&self.err).trim().to_string()
        };
        let said = if said.is_empty() {
            "it said nothing".to_string()
        } else {
            tail(&said, 800)
        };
        if self.code == SSH_TROUBLE {
            format!(
                "{what} did not reach {host}: ssh exited {SSH_TROUBLE}, which is a connection or \
                 authentication failure and never a remote command's own status — {said}"
            )
        } else {
            format!("{what} on {host}: exit {}: {said}", self.code)
        }
    }
}

/// One bounded call through the breaker - the discipline `docs/remote-hosts.md` states for
/// every call this box makes to a declared host
fn run(
    what: &str,
    host: &str,
    program: &Path,
    argv: &[String],
    within: Duration,
    fed: Option<&[u8]>,
    report: bool,
) -> Result<Answer, Missed> {
    let pass = rpc::before(host).map_err(|why| Missed::gone(format!("{what}: {why}")))?;
    let began = Instant::now();
    let ended = {
        let _slot =
            rpc::enter(host, within).map_err(|why| Missed::slow(format!("{what}: {why}")))?;
        match fed {
            Some(bytes) => rpc::run_bounded_fed(program, argv, within, bytes),
            None => rpc::run_bounded(program, argv, within),
        }
    };
    let outcome = match &ended {
        rpc::Ended::Answered(_) => rpc::Outcome::Ok,
        rpc::Ended::TimedOut => rpc::Outcome::TimedOut,
        rpc::Ended::Unstartable(_) => rpc::Outcome::Unknown,
    };
    let answered = match &ended {
        rpc::Ended::Answered(out) => out.status.code() != Some(SSH_TROUBLE),
        _ => false,
    };
    rpc::after(host, pass, answered);
    if report {
        rpc::record(host, what, began.elapsed(), outcome);
    }
    match ended {
        rpc::Ended::Answered(out) => Ok(Answer {
            out: out.stdout,
            err: out.stderr,
            code: out.status.code().unwrap_or(-1),
        }),
        // The clock, not the machine: this is the one failure that says nothing about whether the host
        // is there - the question was sent and this box gave up waiting - so it comes back as a miss a
        // caller may ask again rather than as an unreachable host.
        rpc::Ended::TimedOut => Err(Missed::slow(format!(
            "{what} on {host} did not answer within {} s and the ssh this daemon started was \
             killed with its whole process group",
            within.as_secs()
        ))),
        rpc::Ended::Unstartable(e) => Err(Missed::gone(format!("{what}: {e}"))),
    }
}

/// A poll - [`run`] with the record ring left alone, because a heartbeat is not news.
fn run_poll(
    what: &str,
    host: &str,
    program: &Path,
    argv: &[String],
    within: Duration,
) -> Result<Answer, Missed> {
    run(what, host, program, argv, within, None, false)
}

/// The same call, requiring success - the arranging steps (`mkdir`, a `git fetch`), which have no
/// useful non-zero answer.
fn call_ok(ssh: &Ssh, what: &str, script: &str, within: Duration) -> Result<String, String> {
    let argv = ssh.argv(&ssh.remote_command(script));
    let answer = run(
        what,
        &ssh.host().name,
        ssh.program(),
        &argv,
        within,
        None,
        true,
    )
    .map_err(|m| m.why)?;
    if answer.code == 0 {
        Ok(String::from_utf8_lossy(&answer.out).into_owned())
    } else {
        Err(answer.refusal(what, &ssh.host().name))
    }
}

#[cfg(test)]
mod tests;
