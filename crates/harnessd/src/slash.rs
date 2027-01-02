//! The daemon's slash verbs: `/flowy …` and `/models …`, as the operator typed them in a
//! head answered on the session's log. Each verb does what it can with what it was given
//! and, when something is missing, says the exact next command rather than a manual.

use std::path::PathBuf;

use letibot_flowy::creds::{Credentials, Onboarding, discover};
use letibot_flowy::{Seat, SeatState};

use crate::config::ProviderConfig;

/// One verb's outcome: lines for the head, and whether it worked.
#[derive(Debug, Clone)]
pub struct SlashReply {
    pub lines: Vec<String>,
    pub ok: bool,
}

impl SlashReply {
    fn ok(lines: Vec<String>) -> Self {
        SlashReply { lines, ok: true }
    }

    pub fn listing(lines: Vec<String>) -> Self {
        SlashReply { lines, ok: true }
    }

    pub fn refused(lines: Vec<String>) -> Self {
        SlashReply { lines, ok: false }
    }

    /// The warning this reply is published as: its kind as the code (`slash_listing`, `slash`,
    /// `slash_refused`) and the echoed line first with any secret masked, so a key never lands
    /// in the log.
    pub fn warning(&self, line: &str) -> (&'static str, String) {
        let code = match (self.ok, Slash::parse(line).lists()) {
            (false, _) => "slash_refused",
            (true, true) => "slash_listing",
            (true, false) => "slash",
        };
        (code, format!("/{}\n{}", echo(line), self.lines.join("\n")))
    }
}

/// A slash line as it may be echoed or logged: secret arguments masked.
pub fn echo(line: &str) -> String {
    letibot_sessionlog::hub::redact_key_args(line)
}

/// When a `/models NAME` switch takes effect relative to the turn in flight: the one word the
/// picker's Enter and the pending line's shortcuts put after the name. Absent is [`Self::Unasked`],
/// which is a typed line and applies exactly as it always has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsWhen {
    /// A typed line with no when-word: the plain switch, unchanged (`/models NAME`).
    Unasked,
    /// Ask through the question door - the picker's Enter while a turn is in flight (`when`).
    Ask,
    /// The turn in flight finishes on the model it started on; the switch stands where it ends.
    TurnEnd,
    /// The call in flight and its tool calls finish; the next call goes to the new model
    /// (`next-round`).
    NextRound,
    /// The call in flight is cancelled and asked again on the new model, once (`now`).
    Now,
    /// The session's next fold: the model it is on writes the summary, and the switch stands right
    /// after the fold lands (`on-compaction`).
    OnCompaction,
}

impl ModelsWhen {
    /// The word `/models` takes for it, after the name. Only [`Self::Unasked`] has none: every
    /// named moment is spelled, the turn's end included, because a bare `/models NAME` is cut
    /// for as `now` on a stalled round and would cancel a call the caller promised to wait out.
    pub fn word(self) -> &'static str {
        match self {
            ModelsWhen::Unasked => "",
            ModelsWhen::TurnEnd => "turn-end",
            ModelsWhen::Ask => "when",
            ModelsWhen::NextRound => "next-round",
            ModelsWhen::Now => "now",
            ModelsWhen::OnCompaction => "on-compaction",
        }
    }

    /// The word as the line spells it, or `None` for a word that is not one of the five.
    ///
    /// `turn-end` is accepted because the daemon sends it: a session's choice for its subagents is
    /// forwarded to each child as `/models NAME <moment>`, and `task_model` queues the same line
    /// (`harness/children.rs`), both spelled as `SwitchWhen::word()` does. A line with no word
    /// parses as a plain switch, which a stalled round cuts for as `now`. `pub(crate)` for the
    /// census test below: a word a door writes that this parser does not know is read as a model
    /// name, and nothing else would say so.
    pub(crate) fn of_word(word: &str) -> Option<Self> {
        match word {
            "when" => Some(ModelsWhen::Ask),
            "turn-end" => Some(ModelsWhen::TurnEnd),
            "next-round" => Some(ModelsWhen::NextRound),
            "now" => Some(ModelsWhen::Now),
            "on-compaction" => Some(ModelsWhen::OnCompaction),
            _ => None,
        }
    }
}

/// completes `/`-commands from a table and forwards a verb it does not recognise here, so
/// this is the authority for the daemon's half of the namespace.
pub const VERBS: &[&str] = &[
    "auto-compact",
    "boundary",
    "clear",
    "default-model",
    "effort",
    "flowy",
    "fork",
    "gate",
    "job",
    "listen",
    "log-level",
    "login",
    "logout",
    "mcp",
    "models",
    "monitor",
    "nag",
    "note",
    "permissions",
    "priority",
    "prune",
    "queue",
    "remote-control",
    "retry",
    "shadow",
    "subagents",
    "supervise",
    "tools",
];

/// What `/remote-control` asks for: the state, or a move. Bare is a toggle because the verb is a
/// switch, as `/t` and `/think` are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteControlVerb {
    Status,
    On,
    Off,
    Toggle,
}

/// What `/priority` asks for: which of the box's server queues this session's model requests
/// claim. Bare is the state rather than a cycle: the three words are a choice, not a switch, and a
/// person who types the verb to find out should not have typed it twice to put it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityVerb {
    Status,
    Interactive,
    Background,
    Auto,
}

/// What `/login chat` asks for: the linked accounts, a code to approve, or a code to decline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginChatVerb {
    List,
    Approve { code: String },
    Deny { code: String },
}

/// `/models NAME max_turns=N|none`: this session's Claude Code turn cap, over the file's `[claude]
/// max_turns`. `none` is no cap. Only a switch onto Claude Code reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnCap {
    Turns(u32),
    None,
}

impl TurnCap {
    /// The cap as a number of turns; `None` is no cap.
    pub fn turns(self) -> Option<u32> {
        match self {
            TurnCap::Turns(n) => Some(n),
            TurnCap::None => None,
        }
    }

    /// The word's value, or the sentence refusing it. `None` for a word that is not a cap's.
    fn of_word(word: &str) -> Result<Option<TurnCap>, String> {
        let Some(value) = word
            .strip_prefix("max_turns=")
            .or_else(|| word.strip_prefix("max-turns="))
        else {
            return Ok(None);
        };
        let value = value.trim();
        if let Ok(n) = value.parse::<u32>() {
            return match n {
                0 => Err("a cap is at least one turn, and `max_turns=none` lifts it".into()),
                n => Ok(Some(TurnCap::Turns(n))),
            };
        }
        match value {
            "none" | "off" => Ok(Some(TurnCap::None)),
            other => Err(format!(
                "`max_turns={other}` is neither a number of turns nor `none`; write \
                 `max_turns=40` or `max_turns=none`"
            )),
        }
    }
}

/// What `/subagents` asks for: the number in force, a new one for this session's tree, or the
/// config's number back. Only the operator's line reaches any of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapWant {
    Report,
    Set(usize),
    Default,
}

/// `flowy status`, `flowy login …`, `flowy logout`, `models …` - parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    FlowyStatus,
    FlowyLogin {
        seat: Option<String>,
        addr: Option<String>,
        token: Option<String>,
        token_file: Option<PathBuf>,
        new_reader: bool,
    },
    FlowyLogout,
    /// `/clear [what to do next]` - a fresh conversation for the same session. The board, jobs
    /// subagents and settings carry on; the history does not, not even as a summary. See
    /// `harness/clear.rs`.
    Clear {
        /// The rest of the line, quoted in the orientation as the operator's - `None` for a
        /// bare `/clear`.
        next: Option<String>,
    },
    /// `/fork [N|ROW]` - a new session that is this conversation up to message N, or up to a row
    /// the head drew by id. Bare lists the messages. See `harness/fork.rs`.
    Fork(ForkPoint),
    /// `/listen [-REPO] [+REPO] [only REPO|this] [all]` - which repositories of a folder project
    /// this folder's sessions hear gate news of. No words lists them.
    Listen(Vec<String>),
    /// `/retry` (alias `/reconnect`) asks the failed turn's last request again as it was,
    /// adding no user, notice or steering row.
    Retry,
    /// `/prune` - the oldest tool-call bodies leave this conversation as stubs, each kept in
    /// the spill store under an id `recall` opens. No summary runs, so the verb works with no
    /// model behind it. See `harness/prune.rs`.
    Prune,
    /// `/job` lists this session's background jobs; `/job ID` reads what one
    /// wrote. The pane counted those bytes and could not show them.
    Job {
        job: Option<String>,
        offset: u64,
    },
    /// `/job kill ID`: end a running job - the jobs pane's `x`. Its completion tells the model the
    /// operator killed it.
    JobKill(String),
    /// `/monitor retire NAME`: end a monitor the model armed - the monitors pane's `x`. The
    /// model is told it was retired, and by whom, on its next turn.
    MonitorRetire(String),
    /// `/note accept [N]` or `/note decline [N]`: the operator's answer to the shadow's note
    /// proposal on row N, the newest when N is left out.
    Note {
        accept: bool,
        row: Option<usize>,
    },
    /// `/shadow` lists the reads the shadow answered; `/shadow revoke [N]` takes grant N back,
    /// the newest when N is left out; `/shadow arm` re-arms a tripped breaker.
    Shadow {
        revoke: Option<Option<usize>>,
        arm: bool,
    },
    /// What this session's commands get: paths, network, env, hidden. See [`crate::perimeter`].
    Boundary,
    /// `/permissions` lists the grants kept for this session and its review queue;
    /// `/permissions revoke ID` removes one. See [`crate::grants`].
    Permissions {
        revoke: Option<i64>,
    },
    /// What this conversation can call, and what it only looks like it can.
    Tools,
    Models,
    /// Switch what answers THIS conversation. The standing choice belongs to
    /// [`Slash::DefaultModel`]
    ModelsSet {
        provider: String,
        model: Option<String>,
        /// A key pasted while switching is still stored - a credential is not a preference, and
        /// making somebody paste it twice is the wrong half to forget.
        key: Option<String>,
        /// When the switch takes, relative to a turn in flight. One word after the name; absent
        /// is today's line, so a typed `/models NAME` and a tool's are unchanged.
        when: ModelsWhen,
        /// `--subagents`: the model this session's SUBAGENTS run on, and not what answers this
        /// conversation. Running children are told the line; children spawned later start on it.
        /// The name, the key and the moment mean the same thing either way.
        subagents: bool,
        /// `max_turns=N|none`: this session's Claude Code turn cap, read by a switch onto Claude
        /// Code and refused beside any other target or `--subagents`.
        max_turns: Option<TurnCap>,
    },
    /// `/models cancel`: call off the switch that is waiting for its moment. The status row's
    /// shortcut for a switch waiting on a compaction, which is the one wait with no bound on it - a
    /// conversation that stops growing stops folding, and the switch would stand for ever.
    ModelsCancel,
    /// What a new session starts on, in `providers.toml`. `None` reports it.
    DefaultModel(Option<String>),
    /// `/log-level [warn|info|debug] [--persist]` - this DAEMON's log level, live: a daemon-wide
    /// act on the process's own filter ([`crate::loglevel`]), so no session is open for it and
    /// none changes. `None` reports the level and the standing choice; `--persist` writes the
    /// level to the file daemons read at start. See [`log_level`].
    LogLevel {
        filter: Option<String>,
        persist: bool,
    },
    /// `/effort [off|low|medium|high|max]` - this session's effort on the one scale. `None`
    /// reports it.
    Effort(Option<String>),
    /// The supervised-labelling verb. See [`gate`].
    Gate(GateVerb),
    /// The merge queue's own verb, for the one act on an entry that is a person's. `/queue`
    /// alone is the head's - it opens the pane and never reaches here. What does is the
    /// sub-verb, because restarting a review is a daemon act
    Queue(QueueVerb),
    /// A queue verb with its scope named - `/queue all VERB …` acts across every repository
    /// `/queue /PATH VERB …` in that one. A bare [`Slash::Queue`] is [`QueueScope::Here`].
    QueueIn {
        scope: QueueScope,
        verb: QueueVerb,
    },
    /// Turn the guard model on or off on the running session. `None` reports. `at` carries an
    /// address the first time somebody names one; it is remembered, so the second `/supervise`
    /// is one word.
    Supervise {
        want: Option<bool>,
        at: Option<String>,
    },
    /// How many subagents this session's tree runs at once: `/subagents`, `/subagents N`,
    /// `/subagents default`. See `crate::harness::subagent_cap`.
    Subagents(CapWant),
    /// `/remote-control [on|off|status]`: expose this session to the head API (LibreChat). Bare
    /// toggles. The operator's verb, persisted on the session's row, never inherited by a child.
    RemoteControl(RemoteControlVerb),
    /// `/priority [interactive|background|auto]`: which of the box's server queues this session's
    /// model requests claim. Bare is the state. The operator's verb, persisted on the session's
    /// row, never inherited by a child - a child's queue is its own reading of who is watching it.
    Priority(PriorityVerb),
    /// `/login chat [CODE|deny CODE]`: link a LibreChat account to `letibot-mcp head-api` by the
    /// code LibreChat shows. Bare lists the linked labels; a code approves it (the head confirms
    /// first); `deny CODE` declines it so LibreChat hears denied at once.
    LoginChat(LoginChatVerb),
    /// `/logout chat LABEL`: revoke a linked LibreChat account's token; the head API stops
    /// accepting it on its next request.
    LogoutChat {
        label: String,
    },
    /// The operator's pause of this session's idle plan-check - `/nag`, `/nag pause
    /// [DURATION]`, `/nag resume`. See [`crate::nag_pause`].
    Nag(crate::nag_pause::NagVerb),
    /// `/auto-compact [on|status]` - the wall controller, by hand. `on` re-arms the compaction
    /// before a turn: a `Stuck` controller, and an operator's own `--no-auto-compact`. `status`
    /// (and bare) reports the state.
    AutoCompact {
        on: bool,
    },
    /// `/mcp` lists this session's MCP servers; `/mcp reload` re-reads the config and
    /// reconciles; `/mcp restart NAME` restarts one. See [`crate::mcp::Live`].
    Mcp(crate::mcp::Verb),
    Help(String),
    /// A verb this daemon has not got: `command_<verb>` in the session's own stack is offered the line
    /// before the sentence that has always answered one. `line` is the rest of the line as
    /// typed, and `verb` is the word the export is named after.
    Unknown {
        verb: String,
        line: String,
    },
}

/// Where a `/fork` is asked for: at nothing (list the messages), at the n-th message of the
/// conversation, or at a row of it by the id a head holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkPoint {
    /// `/fork` alone: the messages it can be taken at.
    List,
    /// `/fork N`: the N-th message of the conversation's stored history.
    Message(usize),
    /// `/fork <transcript>.<row>`: a row the head drew. A message from before a compaction is
    /// held by a head but cannot be numbered by it, so the head names the row it drew.
    Row(String),
}

/// What the operator is asking of the merge queue. A person's verdict on what the review
/// said, and a person's decision to stop holding the entry at all. `veto` carries the
/// person's own words because the message the child receives is built from them
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueVerb {
    /// Re-attempt one entry's review. `entry` is the id the pane's row carries.
    Restart { entry: String },
    /// The person's verdict replaces the review's - the entry returns to the queue, and the queue
    /// then does its normal thing: rebase at the tip, gate, land. Never past the gate.
    Approve { entry: String },
    /// The person's rejection, delivered to the child that did the work. `why` is their own words
    /// empty when they gave none.
    Veto { entry: String, why: String },
    /// Drop the entry from the queue. The branch and its worktree stay.
    Rm { entry: String },
    /// Re-ask the review of the parked entries - the whole queue, or the one entry named. The
    /// review states only: no branch moves, no worktree is swept, no row is deleted.
    Reset { entry: Option<String> },
    /// Delete entries from the queue - the whole queue, or the one entry named. The branch and its
    /// worktree stay; the row and its verdict go.
    Clean { entry: Option<String> },
    /// Gate the target's tip again, even when it was already judged. `target` is the project's
    /// `[queue] target` when none is named
    Regate {
        repository: Option<String>,
        target: Option<String>,
    },
}

/// Which repositories a `/queue` verb may act in. A sweep typed in one project's session must not
/// withdraw another project's parked rows; the default is the session's own repository, and any
/// other needs the line to say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueScope {
    /// The repository the session's workspace is a session of.
    Here,
    /// Every repository the queues hold - `/queue all …`.
    All,
    /// The repository at this path - `/queue /PATH …`.
    Repo(String),
}

/// What the operator is saying about a decision the gate already made. Not the same as
/// answering a question the gate asked: that is answered before the call runs and recorded
/// as a `human:` verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerb {
    /// Recent decisions, newest first, so the operator can see what to rule on.
    Recent { limit: usize, only_unlabelled: bool },
    /// How much corpus there is. A count nobody can see is a count nobody keeps.
    Counts,
    /// A ruling on one decision.
    Rule {
        request_id: String,
        kind: &'static str,
        note: String,
    },
    /// Lift this session's refusal circuit breaker so its calls are asked again. A SEAT
    /// names itself and the daemon checks the name against the session's recorded starter; a line
    /// naming nobody is the person at a head, who needs no name to act.
    Reopen { seat: String },
}

/// How far up the parent edge [`reopen_claim`] climbs looking for the seat that started a session.
/// Subagents nest a level or two; the bound is what makes a store with a cycle in it end the call.
const STARTER_WALK: usize = 8;

/// What the store says about one session: the seat written down as its starter, and the session it
/// is a child of. Either can be absent for a reason that is not the seat's - the bridge's own write
/// lands seconds after the row - so a named seat is checked against both, and both absent is the
/// refusal's own sentence rather than a silent pass.
pub type SessionTrace = (Option<String>, Option<String>);

/// Who may lift a session's breaker, and the sentence that says so when the line may not.
///
/// The seat that STARTED the session reads its refusals, so only it may say "ask again". `trace`
/// answers the seat written as starter and the parent edge; the walk climbs parents because a
/// subagent records no starter of its own. The parent edge is read at every level because a
/// bridge's `starter` write lands seconds after the row - the pair `Bridge::started` reads.
pub fn reopen_claim(
    session: &str,
    named: &str,
    trace: &dyn Fn(&str) -> SessionTrace,
) -> Result<(), String> {
    // A line naming nobody is the person at a head: their yes needs no seat to stand behind it.
    if named.is_empty() {
        return Ok(());
    }
    let local = letibot_room::SeatId::parse(named).map(|id| id.local);
    // The nearest starter found on the way up, for the sentence that refuses: who may, or the
    // fact that nobody here says.
    let mut owner: Option<String> = None;
    let mut here = session.to_string();
    for _ in 0..STARTER_WALK {
        let (starter, parent) = trace(&here);
        if starter.as_deref() == Some(named) {
            return Ok(());
        }
        if local
            .as_deref()
            .is_some_and(|l| parent.as_deref() == Some(l))
        {
            return Ok(());
        }
        if owner.is_none() {
            owner = starter;
        }
        match parent {
            Some(parent) if parent != here => here = parent,
            _ => break,
        }
    }
    Err(match owner {
        Some(who) => format!(
            "{session}'s breaker belongs to the seat that started it, `{who}`, to reopen; this \
             line named `{named}`. The operator's own way is `/gate reopen` at a head, with no \
             seat named."
        ),
        None => format!(
            "{session}'s breaker belongs to the seat that started it, and no starter is recorded \
             for it or for any session above it here, so no seat may reopen it from a line naming \
             itself. The operator's own way is `/gate reopen` at a head, with no seat named."
        ),
    })
}

/// Whether `named` is the seat that owns `session`: its starter, or the seat whose local half
/// is on the parent edge, walked up so a child of that seat's session belongs to it too. The
/// same two traces [`reopen_claim`] reads, without the refusal sentence.
pub fn seat_owns_session(session: &str, named: &str, trace: &dyn Fn(&str) -> SessionTrace) -> bool {
    if named.is_empty() {
        return false;
    }
    let local = letibot_room::SeatId::parse(named).map(|id| id.local);
    let mut here = session.to_string();
    for _ in 0..STARTER_WALK {
        let (starter, parent) = trace(&here);
        if starter.as_deref() == Some(named) {
            return true;
        }
        if local
            .as_deref()
            .is_some_and(|l| parent.as_deref() == Some(l))
        {
            return true;
        }
        match parent {
            Some(parent) if parent != here => here = parent,
            _ => break,
        }
    }
    false
}

/// Whether `session` hangs off `named`'s own conversation by the parent edge, walked up so a
/// child of that seat's session belongs to the same seat. The parent edge is what a bridge's
/// `leticode_start` supplies before anything is written; its own starter row lands seconds later.
pub fn seat_parent_owns(session: &str, named: &str, trace: &dyn Fn(&str) -> SessionTrace) -> bool {
    if named.is_empty() {
        return false;
    }
    let Some(local) = letibot_room::SeatId::parse(named).map(|id| id.local) else {
        return false;
    };
    let mut here = session.to_string();
    for _ in 0..STARTER_WALK {
        let (_, parent) = trace(&here);
        if parent.as_deref() == Some(local.as_str()) {
            return true;
        }
        match parent {
            Some(parent) if parent != here => here = parent,
            _ => break,
        }
    }
    false
}

/// `PROVIDER[/MODEL]`, split - the one spelling of a model name in this tree. A function
/// rather than two `split_once('/')`s because the two callers must not disagree about what
/// `deepseek/deepseek-flash` means
pub fn split_model_name(spec: &str) -> (String, Option<String>) {
    match spec.split_once('/') {
        Some((p, m)) => (p.to_string(), Some(m.to_string())),
        None => (spec.to_string(), None),
    }
}

impl Slash {
    /// Whether this moves the session itself onto an engine of its own - Claude Code or Codex:
    /// a change of engine, which the metered doors' cards and pending switches cannot carry.
    pub fn onto_engine(&self) -> bool {
        matches!(self, Slash::ModelsSet { provider, model, subagents: false, .. }
        if {
            let word = match model {
                Some(m) => format!("{provider}/{m}"),
                None => provider.clone(),
            };
            crate::claude_engine::Choice::names(&word) || crate::codex_engine::Choice::names(&word)
        })
    }

    /// Whether this verb's answer is a listing a head opens in its pane, rather than a note.
    pub fn lists(&self) -> bool {
        matches!(
            self,
            Slash::Tools
                | Slash::Boundary
                | Slash::Permissions { revoke: None }
                | Slash::Models
                | Slash::Mcp(_)
                | Slash::Job { .. }
                | Slash::Gate(GateVerb::Recent { .. } | GateVerb::Counts)
        )
    }

    pub fn parse(line: &str) -> Slash {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first().copied() {
            Some("flowy") => match words.get(1).copied() {
                None | Some("status") => Slash::FlowyStatus,
                Some("logout") => Slash::FlowyLogout,
                Some("login") => {
                    let mut seat = None;
                    let mut addr = None;
                    let mut token = None;
                    let mut token_file = None;
                    let mut new_reader = false;
                    let mut i = 2;
                    while i < words.len() {
                        match words[i] {
                            "--addr" | "--url" => {
                                addr = words.get(i + 1).map(|s| s.to_string());
                                i += 2;
                            }
                            "--token" => {
                                token = words.get(i + 1).map(|s| s.to_string());
                                i += 2;
                            }
                            "--token-file" => {
                                token_file = words.get(i + 1).map(PathBuf::from);
                                i += 2;
                            }
                            "--new-reader" | "--new" => {
                                new_reader = true;
                                i += 1;
                            }
                            w if !w.starts_with("--") && seat.is_none() => {
                                seat = Some(w.to_string());
                                i += 1;
                            }
                            _ => i += 1,
                        }
                    }
                    Slash::FlowyLogin {
                        seat,
                        addr,
                        token,
                        token_file,
                        new_reader,
                    }
                }
                Some(other) => Slash::Help(format!(
                    "/flowy {other}: the verbs are status, login [SEAT] [--addr URL] [--token T | \
                     --token-file PATH] [--new-reader], logout"
                )),
            },
            Some("auto-compact") => match words.get(1).copied() {
                Some("on") => Slash::AutoCompact { on: true },
                None | Some("status") => Slash::AutoCompact { on: false },
                Some(other) => Slash::Help(format!(
                    "/auto-compact [on|status] — `{other}` is neither; `off` is \
                     --no-auto-compact at the daemon's start"
                )),
            },
            Some("clear") => Slash::Clear {
                next: line
                    .trim_start()
                    .strip_prefix("clear")
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string),
            },
            Some("prune") => Slash::Prune,
            Some("retry") | Some("reconnect") => Slash::Retry,
            Some("fork") => match words.get(1) {
                None => Slash::Fork(ForkPoint::List),
                // A row id is how a head names a message it holds but cannot number, and the
                // daemon resolves it against the conversation's stored history.
                Some(w) if w.contains('.') => Slash::Fork(ForkPoint::Row(w.to_string())),
                Some(w) => match w.parse::<usize>() {
                    Ok(n) if n > 0 => Slash::Fork(ForkPoint::Message(n)),
                    _ => Slash::Help(
                        "`/fork N` names a message by its number; `/fork` lists them".into(),
                    ),
                },
            },
            Some("listen") => Slash::Listen(words[1..].iter().map(|w| w.to_string()).collect()),
            // `/log-level [LEVEL] [--persist]`: the level is one word and the persist is one
            // flag, so the whole line is those two things and nothing else. A second word that
            // is not the flag is a level that is not a level, and the Help names the words.
            Some("log-level") | Some("loglevel") => {
                let persist = words.contains(&"--persist");
                let rest: Vec<&str> = words[1..]
                    .iter()
                    .copied()
                    .filter(|w| *w != "--persist")
                    .collect();
                match rest.as_slice() {
                    [] => Slash::LogLevel {
                        filter: None,
                        persist,
                    },
                    [one] => Slash::LogLevel {
                        filter: Some((*one).to_string()),
                        persist,
                    },
                    many => Slash::Help(format!(
                        "/log-level [warn|info|debug] [--persist] - `{}` is not a level; the \
                         levels are `warn` (the default), `info` and `debug`",
                        many.join(" ")
                    )),
                }
            }
            Some("tools") => Slash::Tools,
            Some("boundary") => Slash::Boundary,
            Some("permissions") | Some("grants") => match (words.get(1).copied(), words.get(2)) {
                (None, _) | (Some("list"), _) => Slash::Permissions { revoke: None },
                (Some("revoke"), Some(id)) => match id.parse::<i64>() {
                    Ok(id) => Slash::Permissions { revoke: Some(id) },
                    Err(_) => Slash::Help(format!(
                        "/permissions revoke ID - `{id}` is not a grant id; `/permissions` lists them"
                    )),
                },
                _ => Slash::Help(
                    "/permissions [revoke ID] - lists this session's kept grants, or revokes one".into(),
                ),
            },
            // `off` and `on` are kept as the same verbs, because they are what somebody reaches
            // for first; the replies use `pause` and `resume`.
            Some("nag") | Some("nags") => match crate::nag_pause::parse(&words[1..]) {
                Ok(verb) => Slash::Nag(verb),
                Err(why) => Slash::Help(why),
            },
            // Three spellings, because all three are what somebody reaches for.
            Some("default-model") | Some("default_model") | Some("default") => {
                Slash::DefaultModel(words.get(1).map(|w| w.to_string()))
            }
            Some("effort") => Slash::Effort(words.get(1).map(|w| w.to_string())),
            Some("job") | Some("jobs") if words.get(1) == Some(&"kill") => match words.get(2) {
                Some(id) => Slash::JobKill((*id).to_string()),
                None => Slash::Help("`/job kill ID` names the job to kill".into()),
            },
            Some("job") | Some("jobs") => {
                let job = words.get(1).filter(|w| !w.starts_with("--")).map(|w| w.to_string());
                // `--offset N` continues a read the ring had more of; the reply
                // names the next offset, so this is a copy rather than a sum.
                let offset = words
                    .iter()
                    .position(|w| *w == "--offset")
                    .and_then(|i| words.get(i + 1))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                Slash::Job { job, offset }
            }
            Some("note") => match (words.get(1).copied(), words.get(2).map(|n| n.parse::<usize>())) {
                (Some(v @ ("accept" | "decline")), None | Some(Ok(_))) if words.len() <= 3 => {
                    Slash::Note {
                        accept: v == "accept",
                        row: words.get(2).and_then(|n| n.parse().ok()),
                    }
                }
                _ => Slash::Help(
                    "/note accept [N] saves the shadow's proposed note on row N (the newest when \
                     N is left out); /note decline [N] drops it"
                        .into(),
                ),
            },
            Some("shadow") => match (words.get(1).copied(), words.get(2).map(|n| n.parse::<usize>())) {
                (None, _) => Slash::Shadow { revoke: None, arm: false },
                (Some("arm"), None) => Slash::Shadow { revoke: None, arm: true },
                (Some("revoke"), None | Some(Ok(_))) if words.len() <= 3 => Slash::Shadow {
                    revoke: Some(words.get(2).and_then(|n| n.parse().ok())),
                    arm: false,
                },
                _ => Slash::Help(
                    "/shadow lists the reads the shadow answered; /shadow revoke [N] takes grant N \
                     back (the newest when N is left out); /shadow arm re-arms a tripped breaker"
                        .into(),
                ),
            },
            Some("monitor") => match (words.get(1).copied(), words.get(2)) {
                (Some("retire"), Some(name)) => Slash::MonitorRetire((*name).to_string()),
                _ => Slash::Help(
                    "/monitor retire NAME ends a monitor; /monitors (or the count on the box's \
                     edge) shows them"
                        .into(),
                ),
            },
            Some("models") | Some("model") => {
                // `--subagents` names the SCOPE and is not part of the name, the key or the moment:
                // it is taken out here, so every word after it keeps the meaning it had.
                let subagents = words[1..].contains(&"--subagents");
                let argv: Vec<&str> = words[1..]
                    .iter()
                    .copied()
                    .filter(|w| *w != "--subagents")
                    .collect();
                match argv.first().copied() {
                    None | Some("list") => Slash::Models,
                    // The pending switch's own cancel: exactly these two words. A switch's target is
                    // a door's name, and `cancel` is not one, so anything longer is the plain verb
                    // looking at a provider nobody has, and is answered as it always was.
                    Some("cancel") if argv.len() == 1 && !subagents => Slash::ModelsCancel,
                    Some(spec) => {
                        let (provider, model) = split_model_name(spec);
                        let key_at = argv
                            .iter()
                            .position(|w| *w == "--key" || *w == "--api-key");
                        let key = key_at
                            .and_then(|i| argv.get(i + 1))
                            .map(|s| s.to_string());
                        // The when-word is a whole word after the name, and never the key's value.
                        let when = argv
                            .iter()
                            .enumerate()
                            .skip(1)
                            .filter(|(i, _)| Some(*i) != key_at.map(|k| k + 1))
                            .find_map(|(_, w)| ModelsWhen::of_word(w))
                            .unwrap_or(ModelsWhen::Unasked);
                        // The cap is one `max_turns=` word after the name, never the key's value.
                        let mut max_turns = None;
                        for (i, w) in argv.iter().enumerate().skip(1) {
                            if Some(i) == key_at.map(|k| k + 1) {
                                continue;
                            }
                            match TurnCap::of_word(w) {
                                Ok(None) => {}
                                Ok(Some(cap))
                                    if !subagents && crate::claude_engine::Choice::names(spec) =>
                                {
                                    max_turns = Some(cap)
                                }
                                Ok(Some(_)) => {
                                    return Slash::Help(format!(
                                        "/models {spec}: `max_turns=` caps this session's own turns \
                                         on Claude Code (`/models claude/opus5.5 max_turns=40`), and \
                                         this line does not move it there. Nothing changed"
                                    ));
                                }
                                Err(why) => return Slash::Help(format!("/models {spec}: {why}")),
                            }
                        }
                        Slash::ModelsSet {
                            provider,
                            model,
                            key,
                            when,
                            subagents,
                            max_turns,
                        }
                    }
                }
            },
            Some("login") => match words.get(1).copied() {
                Some("chat") => match (words.get(2).copied(), words.get(3).copied()) {
                    (None, _) => Slash::LoginChat(LoginChatVerb::List),
                    (Some("deny") | Some("no") | Some("decline"), Some(code)) => {
                        Slash::LoginChat(LoginChatVerb::Deny {
                            code: code.to_string(),
                        })
                    }
                    (Some(code), None) => Slash::LoginChat(LoginChatVerb::Approve {
                        code: code.to_string(),
                    }),
                    _ => Slash::Help(
                        "/login chat CODE — one code, the one LibreChat shows; `/login chat` lists \
                         the linked accounts"
                            .into(),
                    ),
                },
                _ => Slash::Help(
                    "/login is two things here: `/login chat [CODE]` links a LibreChat account to \
                     the head API (bare lists the linked ones), `/flowy login` for the fabric, \
                     `/models PROVIDER --key K` for a cloud model"
                        .into(),
                ),
            },
            Some("logout") => match (words.get(1).copied(), words.get(2).copied()) {
                (Some("chat"), Some(label)) => Slash::LogoutChat {
                    label: label.to_string(),
                },
                (Some("chat"), None) => Slash::Help(
                    "/logout chat LABEL — `/login chat` lists the linked labels; the head API \
                     stops accepting a revoked token at once"
                        .into(),
                ),
                _ => Slash::Help(
                    "/logout chat LABEL revokes a LibreChat account's token; the fabric's own is \
                     `/flowy logout`"
                        .into(),
                ),
            },
            // One word, no arguments, and it lands on the session in front of you. Bare
            // `/supervise` turns it on, because asking somebody to say `on` after a verb with one
            // obvious direction is the ceremony that makes a feature go unused.
            Some("supervise") | Some("supervised") => match words.get(1).copied() {
                None | Some("on") | Some("1") | Some("yes") => {
                    Slash::Supervise { want: Some(true), at: None }
                }
                Some("off") | Some("0") | Some("no") => {
                    Slash::Supervise { want: Some(false), at: None }
                }
                Some("status") | Some("?") => Slash::Supervise { want: None, at: None },
                // Anything with a colon is an address, because that is what a person means by
                // `/supervise 192.168.1.76:8090`.
                Some(other) if other.contains(':') => Slash::Supervise {
                    want: Some(true),
                    at: Some(other.to_string()),
                },
                Some(other) => Slash::Help(format!(
                    "/supervise [on|off|status|HOST:PORT] — `{other}` is none of those"
                )),
            },
            // The running-children cap of THIS session's tree. A bare verb reports: the number in
            // force is the thing an operator reads before moving it, and unlike `supervise` there is
            // no obvious direction to default a bare word to.
            Some("subagents") => match words.get(1).copied() {
                None | Some("status") | Some("?") => Slash::Subagents(CapWant::Report),
                Some("default") | Some("clear") => Slash::Subagents(CapWant::Default),
                Some(w) => match w.parse::<usize>() {
                    Ok(n) if n > 0 => Slash::Subagents(CapWant::Set(n)),
                    Ok(_) => Slash::Help(
                        "/subagents N: N is at least one - a cap of zero leaves the tree never \
                         able to spawn"
                            .into(),
                    ),
                    Err(_) => Slash::Help(format!(
                        "/subagents [N|default] — `{w}` is neither a number nor `default`"
                    )),
                },
            },
            Some("priority") => match words.get(1).copied() {
                None | Some("status") | Some("?") => Slash::Priority(PriorityVerb::Status),
                Some("interactive") | Some("front") => Slash::Priority(PriorityVerb::Interactive),
                // `batch` is the word the wire and the door use, so it is accepted here too.
                Some("background") | Some("batch") => Slash::Priority(PriorityVerb::Background),
                Some("auto") | Some("default") => Slash::Priority(PriorityVerb::Auto),
                Some(other) => Slash::Help(format!(
                    "/priority [interactive|background|auto] — `{other}` is none; bare says what \
                     the next request claims and why"
                )),
            },
            Some("remote-control") => match words.get(1).copied() {
                None | Some("toggle") => Slash::RemoteControl(RemoteControlVerb::Toggle),
                Some("on") | Some("1") | Some("true") => {
                    Slash::RemoteControl(RemoteControlVerb::On)
                }
                Some("off") | Some("0") | Some("false") => {
                    Slash::RemoteControl(RemoteControlVerb::Off)
                }
                Some("status") | Some("?") => Slash::RemoteControl(RemoteControlVerb::Status),
                Some(other) => Slash::Help(format!(
                    "/remote-control [on|off|status] — `{other}` is none; bare toggles this \
                     session's exposure to the head API (LibreChat)"
                )),
            },
            // `/queue` is two verbs under one word, and only one is the daemon's.
            Some("queue") => match words.get(1).copied() {
                // A scope first: `all`, or a path - a sub-verb never starts with `/`.
                Some(w) if w == "all" || w.starts_with('/') => {
                    let scope = if w == "all" {
                        QueueScope::All
                    } else {
                        QueueScope::Repo(w.to_string())
                    };
                    match Slash::parse(&format!("queue {}", words[2..].join(" "))) {
                        Slash::Queue(verb) => Slash::QueueIn { scope, verb },
                        Slash::QueueIn { .. } => {
                            Slash::Help(format!("/queue {w}: name one scope, not two"))
                        }
                        other => other,
                    }
                }
                Some("restart") => match words.get(2) {
                    Some(id) => Slash::Queue(QueueVerb::Restart {
                        entry: (*id).to_string(),
                    }),
                    None => Slash::Help(
                        "/queue restart ENTRY-ID — `/queue` lists the entries, and each row \
                         carries its id"
                            .into(),
                    ),
                },
                Some("approve") => match words.get(2) {
                    Some(id) => Slash::Queue(QueueVerb::Approve {
                        entry: (*id).to_string(),
                    }),
                    None => Slash::Help(
                        "/queue approve ENTRY-ID — the person's verdict replaces the review's, \
                         and the queue then rebases, gates and lands it. `/queue` lists the \
                         entries, and each row carries its id"
                            .into(),
                    ),
                },
                // The reason is the rest of the line: a rejection a child cannot read a reason in
                // is a rejection it cannot act on.
                Some("veto") => match words.get(2) {
                    Some(id) => Slash::Queue(QueueVerb::Veto {
                        entry: (*id).to_string(),
                        why: words[3.min(words.len())..].join(" "),
                    }),
                    None => Slash::Help(
                        "/queue veto ENTRY-ID [in your words] — the entry's child is sent back to \
                         work with what you said and the review's reasons, and the entry waits \
                         for it. `/queue` lists the entries, and each row carries its id"
                            .into(),
                    ),
                },
                Some("rm") | Some("remove") | Some("delete") => match words.get(2) {
                    Some(id) => Slash::Queue(QueueVerb::Rm {
                        entry: (*id).to_string(),
                    }),
                    None => Slash::Help(
                        "/queue rm ENTRY-ID — the queue forgets the entry; the branch and its \
                         worktree stay. `/queue` lists the entries, and each row carries its id"
                            .into(),
                    ),
                },
                // `reset` and `clean` take an id or none, and none is the whole queue: a verb
                // that insisted on an id would make re-asking twenty parked entries twenty
                // commands, which is the ceremony these two exist to remove.
                Some("reset") => Slash::Queue(QueueVerb::Reset {
                    entry: words.get(2).map(|id| (*id).to_string()),
                }),
                Some("clean") => Slash::Queue(QueueVerb::Clean {
                    entry: words.get(2).map(|id| (*id).to_string()),
                }),
                // A path first is the repository - a branch name never starts with `/`.
                Some("regate") => match (words.get(2).copied(), words.get(3).copied()) {
                    (Some(repo), target) if repo.starts_with('/') => {
                        Slash::Queue(QueueVerb::Regate {
                            repository: Some(repo.to_string()),
                            target: target.map(str::to_string),
                        })
                    }
                    (target, _) => Slash::Queue(QueueVerb::Regate {
                        repository: None,
                        target: target.map(str::to_string),
                    }),
                },
                Some(other) => Slash::Help(format!(
                    "/queue {other}: the sub-verbs are `approve ENTRY-ID`, `veto ENTRY-ID [in your \
                     words]`, `rm ENTRY-ID`, `restart ENTRY-ID`, `reset [ENTRY-ID]`, `clean \
                     [ENTRY-ID]` and `regate [/REPO] [TARGET]`, each about this session's \
                     repository unless `/queue all VERB …` or `/queue /REPO VERB …` names \
                     another scope. A bare `/queue` opens the merge-queue pane."
                )),
                None => Slash::Help(
                    "/queue opens the merge-queue pane; `/queue approve ENTRY-ID` lets an entry \
                     through, `/queue veto ENTRY-ID [why]` sends it back to the child that did the \
                     work, `/queue rm ENTRY-ID` drops it, `/queue restart ENTRY-ID` asks the \
                     gatekeeper again about a parked entry, `/queue reset [ENTRY-ID]` re-asks the \
                     reviews of every parked entry (or of one), `/queue clean [ENTRY-ID]` \
                     deletes rows from the queue (or one), and `/queue regate [/REPO] [TARGET]` \
                     gates the target's tip again even when it was already judged — all of \
                     them about this session's repository; `/queue all …` is every repository's \
                     queues and `/queue /REPO …` one other's"
                        .into(),
                ),
            },
            Some("gate") => {
                let note = |from: usize| words[from.min(words.len())..].join(" ");
                match words.get(1).copied() {
                    None | Some("recent") => Slash::Gate(GateVerb::Recent {
                        limit: words.get(2).and_then(|w| w.parse().ok()).unwrap_or(20),
                        only_unlabelled: false,
                    }),
                    // The working queue for somebody labelling as they go: what has
                    // not been ruled on yet.
                    Some("todo") | Some("pending") => Slash::Gate(GateVerb::Recent {
                        limit: words.get(2).and_then(|w| w.parse().ok()).unwrap_or(20),
                        only_unlabelled: true,
                    }),
                    Some("corpus") | Some("counts") => Slash::Gate(GateVerb::Counts),
                    // Three verbs, not two, because "the gate was right" is a label and not a
                    // no-op: a corpus holding only the corrections teaches that every decision
                    // was wrong.
                    Some(k @ ("ok" | "upheld" | "grant" | "granted" | "revoke" | "revoked")) => {
                        let Some(id) = words.get(2) else {
                            return Slash::Help(format!(
                                "/gate {k} REQUEST-ID [note] — `/gate todo` lists what is unruled"
                            ));
                        };
                        let kind = match k {
                            "ok" | "upheld" => "upheld",
                            "grant" | "granted" => "granted",
                            _ => "revoked",
                        };
                        Slash::Gate(GateVerb::Rule {
                            request_id: (*id).to_string(),
                            kind,
                            note: note(3),
                        })
                    }
                    Some("reopen") => Slash::Gate(GateVerb::Reopen {
                        seat: words.get(2).copied().unwrap_or("").to_string(),
                    }),
                    Some(other) => Slash::Help(format!(
                        "/gate {other}: the verbs are recent [N], todo [N], corpus, \
                         ok|grant|revoke REQUEST-ID [note], and reopen [SEAT]"
                    )),
                }
            }
            Some("mcp") => match (words.get(1).copied(), words.get(2)) {
                (None | Some("list"), _) => Slash::Mcp(crate::mcp::Verb::List),
                (Some("reload"), _) => Slash::Mcp(crate::mcp::Verb::Reload),
                (Some("restart"), Some(name)) => {
                    Slash::Mcp(crate::mcp::Verb::Restart((*name).to_string()))
                }
                (Some("restart"), None) => {
                    Slash::Help("/mcp restart NAME - one of the names /mcp lists".into())
                }
                // No path is this checkout's own `.mcp.json`, which is the file a warning names;
                // a path pins one the operator read elsewhere.
                (Some("pin"), path) => {
                    Slash::Mcp(crate::mcp::Verb::Pin(path.map(|p| (*p).to_string())))
                }
                (Some(other), _) => Slash::Help(format!(
                    "/mcp {other}: the verbs are /mcp, /mcp reload, /mcp restart NAME and \
                     /mcp pin [PATH]"
                )),
            },
            Some(other) => Slash::Unknown {
                verb: (*other).to_string(),
                line: line
                    .trim()
                    .strip_prefix(other)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string(),
            },
            None => Slash::Help("/help".into()),
        }
    }
}

/// One `/` line whose verb this daemon has not got: offered to `command_<verb>` in the session's
/// stack, else answered with the unknown-verb sentence. A layer that traps, passes or is absent
/// leaves exactly that sentence, so a layer can never break the fallback.
pub fn unknown_verb(
    host: Option<&crate::plugins::PluginHost>,
    hub: Option<&std::sync::Arc<letibot_sessionlog::hub::Hub>>,
    session: &str,
    verb: &str,
    line: &str,
) -> SlashReply {
    layer_answer(host, hub, session, verb, line).unwrap_or_else(|| SlashReply {
        lines: vec![format!("unknown command `/{verb}` - /help lists them")],
        ok: false,
    })
}

/// The `command_<verb>` layer's reply, or `None` when no layer takes the line - so a caller can
/// try a command file before the unknown-verb sentence.
pub fn layer_answer(
    host: Option<&crate::plugins::PluginHost>,
    hub: Option<&std::sync::Arc<letibot_sessionlog::hub::Hub>>,
    session: &str,
    verb: &str,
    line: &str,
) -> Option<SlashReply> {
    let (Some(host), Some(hub)) = (host, hub) else {
        return None;
    };
    let input = letibot_plugin::command::Input {
        v: letibot_plugin::V,
        verb: verb.to_string(),
        line: line.to_string(),
        session: Some(session.to_string()),
        feeds: Default::default(),
    };
    let input = serde_json::to_value(&input).ok()?;
    let answered = host
        .ask(hub, &letibot_plugin::command::hook(verb), &input)
        .and_then(|r| r.answer)?;
    // The daemon performs one act: a sentence. Anything else is a layer asking for a verb the daemon
    // does not have on this side either, and the person is told which rather than left with silence.
    if let Some(text) = acted(&answered, "say") {
        let text = text.get("text").and_then(|t| t.as_str()).unwrap_or("");
        return Some(SlashReply {
            lines: text.lines().map(str::to_string).collect(),
            ok: !text.is_empty(),
        });
    }
    if let Some(refusal) = answered.get("refusal").and_then(|r| r.as_str()) {
        return Some(SlashReply {
            lines: vec![refusal.to_string()],
            ok: false,
        });
    }
    let named = answered
        .get("act")
        .and_then(|a| a.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or("no act at all");
    Some(SlashReply {
        lines: vec![format!(
            "the `{verb}` layer answered `{named}`, and this daemon performs only `say` — \
             nothing was done"
        )],
        ok: false,
    })
}

/// The arguments of an answer's act, when the act is the one named.
fn acted(answer: &serde_json::Value, name: &str) -> Option<serde_json::Value> {
    let act = answer.get("act")?;
    (act.get("name")?.as_str()? == name).then(|| act.get("args").cloned().unwrap_or_default())
}

// ------------------------------------------------------------- flowy

pub fn flowy_status(seat: Option<&Seat>) -> SlashReply {
    let Some(seat) = seat else {
        return SlashReply::ok(vec![
            "flowy: no seat is attached to this daemon.".into(),
            "  /flowy login attach the seat on the usual path ($FLOWY_AGENT, or the only".into(),
            "                          token under ~/.config/flowy/agents/)".into(),
            "  /flowy login SEAT which seat, when there are several".into(),
            "  /flowy login SEAT --token T [--addr URL]   a seat this box has never held".into(),
        ]);
    };
    let st = seat.state();
    let stats = seat.stats();
    let mut lines = vec![
        format!("flowy: seat `{}` — {}", seat.name(), st.word()),
        format!("  {}", seat.credentials().describe()),
        match seat.reader() {
            Ok(Some(r)) => format!("  reader `{}` at cursor {}", r.reader, r.cursor),
            Ok(None) => {
                "  reader NOT DECLARED on the node (/flowy login --new-reader, after reading why)"
                    .into()
            }
            Err(e) => format!("  reader: could not ask ({e})"),
        },
        format!(
            "  polls {}, delivered {}, node-filtered {}, acks {} (failed {}), last poll {}",
            stats.polls,
            stats.delivered,
            stats.server_skipped,
            stats.acks,
            stats.ack_failures,
            stats.last_poll.as_deref().unwrap_or("never")
        ),
        format!("  sessions attached: {}", seat.attached_names()),
    ];
    if let SeatState::Stopped { .. } | SeatState::Stalled { .. } = st {
        lines.push(
            "  (a stalled seat keeps trying; a stopped one needs /flowy logout and /flowy login)"
                .into(),
        );
    }
    SlashReply::ok(lines)
}

/// The seats this box holds tokens for.
fn seats_on_disk() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let dir = PathBuf::from(home).join(".config/flowy/agents");
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_file())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Resolve credentials for a login, writing the seat's files when a token was
/// pasted. Every refusal names the next command.
pub fn flowy_login_credentials(
    seat: Option<&str>,
    addr: Option<&str>,
    token: Option<&str>,
    token_file: Option<&PathBuf>,
) -> Result<(Credentials, Vec<String>), Vec<String>> {
    let mut notes = Vec::new();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| vec!["$HOME is not set".to_string()])?;
    let cfg_dir = home.join(".config/flowy");
    // A pasted token is written where the usual path reads it, so the next
    // daemon needs no flag. Needs a seat name to file it under.
    if let Some(t) = token {
        let Some(name) = seat else {
            return Err(vec![
                "a pasted token needs the seat's name to be filed under:".into(),
                "  /flowy login SEAT --token …".into(),
            ]);
        };
        let agents = cfg_dir.join("agents");
        std::fs::create_dir_all(&agents).map_err(|e| vec![format!("{}: {e}", agents.display())])?;
        let path = agents.join(name);
        std::fs::write(&path, format!("{}\n", t.trim()))
            .map_err(|e| vec![format!("{}: {e}", path.display())])?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        notes.push(format!("wrote the token to {} (mode 600)", path.display()));
        let env = cfg_dir.join(format!("env-{name}"));
        if !env.is_file() {
            let node = addr.unwrap_or(letibot_flowy::creds::DEFAULT_ADDR);
            // The operator typed the node here, so a LAN one is their own word for it - and the
            // file keeps that word for the daemon starts after this one.
            let host = node
                .split("://")
                .nth(1)
                .unwrap_or(node)
                .trim_end_matches('/');
            let host = if let Some(rest) = host.strip_prefix('[') {
                rest.split(']').next().unwrap_or(rest)
            } else {
                host.split(':').next().unwrap_or(host)
            };
            let lan = if letibot_flowy::creds::is_loopback(host) {
                String::new()
            } else {
                "export FLOWY_ALLOW_LAN=1\n".to_string()
            };
            let body = format!(
                "export FLOWY_ADDR={node}\nexport FLOWY_AGENT={name}\n{lan}export FLOWY_TOKEN=$(cat ~/.config/flowy/agents/{name})\n"
            );
            std::fs::write(&env, body).map_err(|e| vec![format!("{}: {e}", env.display())])?;
            notes.push(format!("wrote {} (node {node})", env.display()));
        }
    }
    let onboarding = Onboarding {
        addr: addr.map(str::to_string),
        agent: seat.map(str::to_string),
        token: None,
        token_file: token_file.cloned(),
        config_dir: None,
        read_env: true,
        // The node on this login's own command line is the operator's word for a node off this
        // machine; the daemon starts after it read the env file this wrote.
        allow_lan: true,
    };
    match discover(&onboarding) {
        Ok(c) => Ok((c, notes)),
        Err(e) => {
            let mut lines = vec![format!("flowy login: {e}")];
            let seats = seats_on_disk();
            if seat.is_none() && seats.len() > 1 {
                lines.push("  seats on this box:".into());
                for s in &seats {
                    lines.push(format!("    /flowy login {s}"));
                }
            } else if seats.is_empty() {
                lines.push("  no seat token on this box. The operator mints one on the node (`flowy mint`)".into());
                lines.push(
                    "  and then:  /flowy login SEAT --token PASTE [--addr http://node:8787]".into(),
                );
            }
            Err(lines)
        }
    }
}

// ------------------------------------------------------------- models

/// Every provider this build knows, with its auth state, and the local server.
pub fn models_listing(current: &str) -> Vec<String> {
    // Read once for the whole listing rather than per provider: it is a 4MB file.
    let cat = letibot_provider::catalogue::Catalogue::load();
    let mut lines = vec![format!("models — now answering: {current}")];
    lines.push(
        "  local the llama.cpp server this daemon was started against   /models local".into(),
    );
    // This fleet's own models, above the presets, because they cost nothing and a listing that
    // buries them under the metered providers reads as "the choices are cloud".
    for m in letibot_provider::keys::local_models(None) {
        let sampling = if m.profile.sampling.is_empty() {
            "the built-in sampling".to_string()
        } else {
            m.profile
                .sampling
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        lines.push(format!(
            "  {:<16} {:<18} at {}   {sampling}   /models {}",
            m.name, m.model, m.url, m.name
        ));
    }
    // Claude Code, above the metered providers for the same reason: it needs no key from this box.
    for e in crate::claude_engine::entries() {
        lines.push(format!("  {:<22} {}   /models {}", e.name, e.facts, e.name));
    }
    if crate::claude_engine::available() {
        lines.push(
            "  a Claude Code line takes `max_turns=N`, this session's cap on one prompt's turns \
             (`max_turns=none` lifts it)"
                .into(),
        );
    }
    // Codex is the other engine: the engine on its default, then each model its own
    // `model/list` names, through the same `/models` word as any other choice.
    for e in crate::codex_engine::entries() {
        lines.push(format!("  {:<22} {}   /models {}", e.name, e.facts, e.name));
    }
    for p in letibot_provider::registry::all(None) {
        let auth = match letibot_provider::keys::resolve(p, None, None) {
            Ok(c) if !c.has_key() => "no key needed (hosting = \"self\")".to_string(),
            Ok(c) => format!("key from {}", c.from),
            Err(_) => format!(
                "NO KEY — /models {} --key PASTE, or export ${}",
                p.name, p.key_env
            ),
        };
        let origin = match p.origin {
            letibot_provider::presets::Origin::BuiltIn => String::new(),
            o => format!("   ({})", o.label()),
        };
        lines.push(format!(
            "  {:<16} default model {:<18} {auth}   /models {}/MODEL{origin}",
            p.name,
            // The door's own `[<preset>] model` beats the catalogue's rule: it is the word the
            // operator wrote, and the word a bare `--model {0}` sends.
            letibot_provider::name::default_model(p, None, &cat),
            p.name
        ));
    }
    lines.push(format!(
        "  the standing choice is in {} ([default]); /models writes it",
        letibot_provider::keys::config_file().display()
    ));
    lines
}

/// What `/models NAME` resolved to. Three kinds, because there are three: a metered
/// provider, the daemon's own server, and a model this fleet declares. Two of the three are
/// local, and that is the axis this tree already turns on
#[derive(Debug, Clone, PartialEq)]
pub enum ModelChoice {
    /// `/models local` - this daemon's own server, exactly as it was started.
    OwnServer,
    /// A local model this fleet declares - a `[model."…"]` block with a url. No key, no meter.
    Local(letibot_provider::keys::LocalModel),
    /// A cloud preset, metered.
    Metered(ProviderConfig),
}

/// Resolve a `/models PROVIDER[/MODEL] [--key K]` into a config for THIS session. It stores
/// a pasted key and nothing else. The standing choice is [`default_model`]'s job - see
/// [`Slash::ModelsSet`] for why the two were split.
pub fn models_choice(
    provider: &str,
    model: Option<&str>,
    key: Option<&str>,
    file: Option<&std::path::Path>,
) -> Result<(ModelChoice, Vec<String>), Vec<String>> {
    let mut notes = Vec::new();
    if provider == "local" {
        return Ok((ModelChoice::OwnServer, notes));
    }
    // The operator's own names first: a fleet block is something they wrote in their own file, a
    // preset is a name this binary ships, and if the two collide the file wins.
    if let Some(m) = letibot_provider::keys::local_models(file)
        .into_iter()
        .find(|m| m.name == provider)
    {
        if !m.profile.unknown.is_empty() {
            notes.push(format!(
                "[model.\"{}\"] has keys this does not read: {}",
                m.name,
                m.profile.unknown.join(", ")
            ));
        }
        return Ok((ModelChoice::Local(m), notes));
    }
    // A word no door answers by name, tried as a PREFIX of the doors this box can answer on
    // (`darwin-lab` among `darwin-lab2x1`). One match is what the word meant and is said; more than
    // one is a question the word did not answer, and every candidate is named rather than the first
    // taken - picking for the caller is how `darwin` reached a server nobody chose.
    let mut provider = provider.to_string();
    if letibot_provider::registry::lookup(&provider, file).is_err() {
        let mut candidates = letibot_provider::doors::starting_with(&provider, file);
        match candidates.len() {
            1 => {
                let one = candidates.remove(0);
                notes.push(format!(
                    "`{provider}` -> {}: the only door this box has whose name starts with it",
                    one.spec()
                ));
                provider = one.name;
            }
            0 => {}
            _ => {
                return Err(vec![letibot_provider::doors::ambiguous_sentence(
                    &provider,
                    &candidates,
                )]);
            }
        }
    }
    let preset = letibot_provider::registry::lookup(&provider, file)
        .map_err(|e| unknown_name_refusal(e, &provider, file))?;
    if let Some(k) = key {
        match letibot_provider::keys::store_key(file, preset.name, k) {
            Ok(f) => notes.push(format!(
                "stored the {} key in {} (mode 600)",
                preset.name,
                f.display()
            )),
            Err(e) => return Err(vec![format!("could not store the key: {e}")]),
        }
    }
    if let Err(e) = letibot_provider::keys::resolve(preset, None, file) {
        return Err(vec![
            format!("{e}"),
            format!(
                "  /models {}{} --key PASTE",
                preset.name,
                model.map(|m| format!("/{m}")).unwrap_or_default()
            ),
        ]);
    }
    // The model half, checked before anything is sent to it. A door this box HOSTS answers only
    // the ids its server was started with, so a name its entry never named is refused here
    // rather than spending a spawn on a `404 Unknown model id`.
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty())
        && let Some(why) = letibot_provider::name::not_the_doors_model(preset, m, file)
    {
        return Err(vec![why]);
    }
    // And the door itself through the one constructor every path that builds a door uses, which
    // names the model the same way.
    let door = crate::config::door_named(preset.name, model, file).map_err(|e| vec![e])?;
    Ok((ModelChoice::Metered(door), notes))
}

impl ModelChoice {
    /// What this choice is called in `/models`' own spelling: the word a stored row keeps and the word
    /// a child is told. One function, so a session's record and the line its children receive cannot
    /// spell the same model two ways.
    pub fn target(&self) -> String {
        match self {
            ModelChoice::OwnServer => "local".to_string(),
            ModelChoice::Local(m) => m.name.clone(),
            ModelChoice::Metered(pc) => match &pc.model {
                Some(m) => format!("{}/{m}", pc.name),
                None => pc.name.clone(),
            },
        }
    }
}

/// The word that puts a session's subagents back on the tree's `[subagents] model`:
/// `/models inherit --subagents`. A word nothing else can be, since no door and no fleet entry is
/// called `inherit` and a typo here would otherwise read as an unknown provider.
pub const INHERIT: &str = "inherit";

/// What one `/models …` line asks for, with its scope settled: this conversation's answering model,
/// or the model a session's SUBAGENTS run on. One resolution for the three doors that carry such a
/// line - the worker's, a running turn's, and a subagent's own - so a scope cannot be read one way
/// by the door that answers it and another by the door that forwards it.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelsRequest {
    /// What answers this conversation: `/models NAME`. Boxed for the size: a `ModelChoice` carries a
    /// whole `ProviderConfig` and the other arm is two small fields, and an enum pays the largest.
    Conversation(Box<ModelChoice>, Vec<String>),
    /// What this session's subagents run on: `/models NAME --subagents`, the target in `/models`'
    /// spelling, or `None` for `inherit` - the tree's `[subagents] model` decides again.
    Subagents {
        target: Option<String>,
        notes: Vec<String>,
    },
}

/// [`ModelsRequest`] from the words a parsed line carries.
pub fn models_request(
    provider: &str,
    model: Option<&str>,
    key: Option<&str>,
    subagents: bool,
    file: Option<&std::path::Path>,
) -> Result<ModelsRequest, Vec<String>> {
    if !subagents {
        let (choice, notes) = models_choice(provider, model, key, file)?;
        return Ok(ModelsRequest::Conversation(Box::new(choice), notes));
    }
    if provider.trim() == INHERIT || provider.trim().is_empty() {
        // A key needs the door it belongs to, and `inherit` names none: refused rather than dropped,
        // since a credential somebody typed is not something to discard in silence.
        if key.is_some() {
            return Err(vec![
                "a key belongs to a provider: `/models PROVIDER/MODEL --key PASTE`, and `inherit` \
                 names none. Nothing was stored and nothing changed"
                    .to_string(),
            ]);
        }
        return Ok(ModelsRequest::Subagents {
            target: None,
            notes: Vec::new(),
        });
    }
    let (choice, notes) = models_choice(provider, model, key, file)?;
    Ok(ModelsRequest::Subagents {
        target: Some(choice.target()),
        notes,
    })
}

/// The lines that answer a name `registry::lookup` refused: the lookup's own sentence, the entry
/// that serves the word as its MODEL when one does - which is the answer the operator would
/// otherwise have to diff out of the fleet list - and what this fleet declares.
fn unknown_name_refusal(e: String, provider: &str, file: Option<&std::path::Path>) -> Vec<String> {
    let mut lines = vec![e];
    let serving = letibot_provider::name::fleet_entries_serving(provider, file);
    if !serving.is_empty() {
        lines.push(format!(
            "  {}",
            letibot_provider::name::serving_sentence(provider, &serving)
        ));
    }
    let models = letibot_provider::keys::local_models(file);
    let fleet: Vec<&str> = models.iter().map(|m| m.name.as_str()).collect();
    if !fleet.is_empty() {
        lines.push(format!("  this fleet declares: {}", fleet.join(", ")));
    }
    lines
}

/// The name the daemon's `/models` door takes for this word, or the sentence for a word this box
/// cannot answer to at all; a missing KEY is `models_choice`'s to say, and a line carrying its own
/// `--key` comes back as it came (the key is the daemon's to store, and a name cannot travel with it).
pub fn resolved_model_name(spec: &str, file: Option<&std::path::Path>) -> Result<String, String> {
    let (word, with_key) = match spec.split_once("--key") {
        Some((head, _)) => (head.trim_end(), Some(spec.to_string())),
        None => (spec.trim(), None),
    };
    // Claude Code is an engine `/models` moves to, not the metered door `claude` names here. A
    // model Claude Code has not is refused by name before the resolver reads `claude` as the API.
    if let Some(why) = crate::claude_engine::Choice::refusal(word) {
        return Err(why);
    }
    if let Some(choice) = crate::claude_engine::Choice::parse(word) {
        return Ok(choice.name());
    }
    // Codex is an engine too, not a door: the word goes to the session's `/models` as it is.
    if let Some(choice) = crate::codex_engine::Choice::parse(word) {
        return Ok(choice.name());
    }
    let cat = letibot_provider::catalogue::Catalogue::load();
    let name = match resolve_named(word, file, &cat) {
        Named::Door { name, model, .. } => format!("{name}/{model}"),
        Named::Local { alias, .. } if alias == "local" || fleet_model_named(&alias, file) => alias,
        Named::Ambiguous { model, names } => {
            return Err(letibot_provider::name::serving_sentence(&model, &names));
        }
        // Neither `local`, a fleet entry nor a door: the refusal the daemon's own door would have
        // given, said here so nothing is opened first.
        Named::Local { alias, .. } => {
            return Err(unknown_name_refusal(lookup_said(&alias, file), &alias, file).join("\n"));
        }
        Named::Unknown { provider, .. } => {
            return Err(
                unknown_name_refusal(lookup_said(&provider, file), &provider, file).join("\n"),
            );
        }
    };
    Ok(with_key.unwrap_or(name))
}

/// The registry's own sentence for a name it does not know, so the door that refuses early and
/// the door that answers a `/models` line say one thing. Only an unknown name reaches it.
fn lookup_said(name: &str, file: Option<&std::path::Path>) -> String {
    letibot_provider::registry::lookup(name, file)
        .err()
        .unwrap_or_else(|| format!("`{name}` is not a name this box can answer to"))
}

/// What a model string means, without asking for a key: the shape a caller that is BUILDING an
/// argv or a daemon record needs, where a missing key must reach the daemon's own sentence rather
/// than a refusal here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// A door this build knows, and the model a bare word for it sends.
    Door {
        name: &'static str,
        model: String,
        said: Option<String>,
    },
    /// `PROVIDER/MODEL` whose provider nothing here knows: kept as asked, so the refusal that
    /// names the doors is the one the operator reads.
    Unknown {
        provider: String,
        model: Option<String>,
    },
    /// The local binding: `local`, a fleet model, or a name no door claims - with what the
    /// resolver said about the word when it mapped it (a model's name to the entry serving it).
    Local { alias: String, said: Option<String> },
    /// A word two or more fleet entries serve as their `model`: no address is chosen, and the
    /// refusal names every candidate.
    Ambiguous { model: String, names: Vec<String> },
}

/// [`Named`] for one string, through the tree's one rule ([`letibot_provider::name::resolve`]).
pub fn model_named(spec: &str, file: Option<&std::path::Path>) -> Named {
    resolve_named(spec, file, &letibot_provider::catalogue::Catalogue::load())
}

pub(crate) fn resolve_named(
    spec: &str,
    file: Option<&std::path::Path>,
    cat: &letibot_provider::catalogue::Catalogue,
) -> Named {
    let r = letibot_provider::name::resolve(spec, file, cat);
    match r.name {
        letibot_provider::name::Name::Provider { preset, model } => Named::Door {
            name: preset.name,
            model,
            said: r.said,
        },
        letibot_provider::name::Name::Unresolved { provider, model } => {
            Named::Unknown { provider, model }
        }
        letibot_provider::name::Name::Local(alias) => Named::Local {
            alias,
            said: r.said,
        },
        letibot_provider::name::Name::Ambiguous { model, names } => {
            Named::Ambiguous { model, names }
        }
    }
}

/// `PROVIDER[/MODEL] [--key K]` as ONE string - what `--model`, a spawn's `model` and
/// `leticode_start` carry - resolved by the tree's one rule and then through [`models_choice`].
pub fn models_choice_named(
    spec: &str,
    key: Option<&str>,
    file: Option<&std::path::Path>,
) -> Result<(ModelChoice, Vec<String>), Vec<String>> {
    let cat = letibot_provider::catalogue::Catalogue::load();
    let named = resolve_named(spec, file, &cat);
    let (provider, model, said) = match named {
        Named::Door { name, model, said } => (name.to_string(), Some(model), said),
        Named::Unknown { provider, model } => (provider, model, None),
        Named::Local { alias, said } => (alias, None, said),
        // Nothing was chosen between the addresses that answer the word, so the refusal names
        // every one of them rather than `models_choice` refusing it as an unknown provider.
        Named::Ambiguous { model, names } => {
            return Err(vec![letibot_provider::name::serving_sentence(
                &model, &names,
            )]);
        }
    };
    let (choice, mut notes) = models_choice(&provider, model.as_deref(), key, file)?;
    notes.extend(said);
    Ok((choice, notes))
}

/// What a session that never chose starts on: `spec` through the resolution `/models` gives it, with no key
/// asked - a missing key is the first turn's own card (`Harness::obtain_key`), not a refusal at a daemon's start.
/// A name nothing answers to is refused with `models_choice`'s own lines.
pub fn start_choice(
    spec: &str,
    file: Option<&std::path::Path>,
) -> Result<(ModelChoice, Vec<String>), Vec<String>> {
    let cat = letibot_provider::catalogue::Catalogue::load();
    // The model as it was written, for a door: a bare door keeps meaning *its default*, read
    // wherever the model is sent, and not the default of the day this daemon started on.
    let written = spec
        .trim()
        .split_once('/')
        .map(|(_, m)| m.trim())
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    match resolve_named(spec, file, &cat) {
        Named::Door { name, said, .. } => Ok((
            ModelChoice::Metered(ProviderConfig {
                name: name.to_string(),
                model: written,
                api_key: None,
                thinking: false,
            }),
            said.into_iter().collect(),
        )),
        // Neither is a door, so `models_choice` refuses each with the lookup's own words before it
        // would ask for any key: a provider nothing here knows, a bare word no fleet entry declares.
        Named::Unknown { provider, model } => {
            models_choice(&provider, model.as_deref(), None, file)
        }
        Named::Local { alias, .. } => models_choice(&alias, None, None, file),
        // Nothing was chosen between the addresses that answer the word; the refusal names every
        // one of them rather than `models_choice` refusing it as an unknown provider.
        Named::Ambiguous { model, names } => Err(vec![letibot_provider::name::serving_sentence(
            &model, &names,
        )]),
    }
}

/// Is this name a model the fleet declares - a `[model."…"]` block with an address? The
/// same list [`models_choice`] looks in, so the two cannot disagree about which names take
/// the fleet path.
pub fn fleet_model_named(provider: &str, file: Option<&std::path::Path>) -> bool {
    letibot_provider::keys::local_models(file)
        .iter()
        .any(|m| m.name == provider)
}

/// Can a RUNNING TURN take this `/models` line up at all? A metered switch is a backend
/// built and put in place, so the turn may take the line. `local` is yes only when the
/// session is not on another model's weights. A `--subagents` line is always yes: it re-seats
/// nothing here - the children are told, and this session's engine, vocabulary and conversation are
/// untouched - so neither refusal is about it. Left out, a fleet-model target waited for the turn to
/// end and the moment the operator asked for was dropped on the way.
pub fn mid_turn_switch_ok(line: &str, on_foreign_weights: bool) -> bool {
    mid_turn_switch_ok_in(line, on_foreign_weights, None)
}

/// [`mid_turn_switch_ok`] against a named `providers.toml`: the file is a parameter for
/// `subagent_model_in`'s reason - which names this fleet declares is read from it, and a test that
/// cannot name one is a test of whatever happens to be in the operator's config.
pub fn mid_turn_switch_ok_in(
    line: &str,
    on_foreign_weights: bool,
    file: Option<&std::path::Path>,
) -> bool {
    match Slash::parse(line) {
        // The engine under a running turn cannot change: the line waits for the turn's end.
        s if s.onto_engine() => false,
        Slash::ModelsSet {
            provider,
            subagents,
            ..
        } => {
            if subagents {
                return true;
            }
            if provider == "local" {
                return !on_foreign_weights;
            }
            !fleet_model_named(&provider, file)
        }
        _ => false,
    }
}

/// `/default-model` - what a NEW session starts on, and the other half of `/models`.
/// One verb doing two things is what made the operator ask how to
/// do either. `None` reports.
pub fn default_model(want: Option<&str>, file: Option<&std::path::Path>) -> SlashReply {
    let Some(want) = want else {
        let now = letibot_provider::keys::default_choice(file);
        let path = file
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| letibot_provider::keys::config_file().display().to_string());
        return SlashReply {
            lines: vec![
                match now {
                    Ok(Some(d)) => format!(
                        "new sessions start on {}, from [default] in {path}",
                        d.spec()
                    ),
                    Ok(None) => format!(
                        "no standing choice in {path}, so a new session starts on the \
                         local server its daemon was launched against"
                    ),
                    // The file is there and could not be read: a fault, not an absence, so the
                    // absence sentence must not be printed. The path and the parser's message
                    // are the fix.
                    Err(u) => format!(
                        "{u} — the standing choice could not be read, so a new \
                         session starts on the local server its daemon was launched \
                         against"
                    ),
                },
                "`/default-model PROVIDER[/MODEL]` sets it; `/default-model local` \
                 clears it. This conversation is unaffected either way — `/models` is \
                 the verb for that."
                    .into(),
            ],
            ok: true,
        };
    };
    if want == "local" {
        return match letibot_provider::keys::set_default(file, "local", None) {
            Ok(f) => SlashReply {
                lines: vec![format!(
                    "new sessions start on their daemon's own local model; the standing \
                     choice in {} is cleared. This conversation is unchanged.",
                    f.display()
                )],
                ok: true,
            },
            Err(e) => SlashReply {
                lines: vec![e],
                ok: false,
            },
        };
    }
    // The model as it was typed, for a door: the pair's second half, or none for a bare word.
    let model = want.split_once('/').map(|(_, m)| m);
    // The word goes through the door a START goes through, so it may be a fleet entry's own name as well as a
    // door, a door's alias or a `PROVIDER/MODEL` pair, and a name nothing answers to is refused with `/models`' lines.
    // The entry is written under its name alone: its block names the model it serves, and nothing asks it for a key.
    let (name, model, door) = match start_choice(want, file) {
        Ok((ModelChoice::Metered(pc), _)) => (pc.name.clone(), model, Some(pc.name)),
        Ok((ModelChoice::Local(m), _)) => (m.name, None, None),
        Ok((ModelChoice::OwnServer, _)) => ("local".to_string(), None, None),
        Err(lines) => {
            return SlashReply { lines, ok: false };
        }
    };
    // The key is checked before the choice is written, so a default nothing can authenticate is
    // never left for the next daemon to discover at its first turn. Only a door has one.
    let preset = match door.map(|d| letibot_provider::registry::lookup(&d, file)) {
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => {
            return SlashReply {
                lines: vec![e],
                ok: false,
            };
        }
        None => None,
    };
    if let Some(preset) = preset
        && let Err(e) = letibot_provider::keys::resolve(preset, None, file)
    {
        return SlashReply {
            lines: vec![
                format!("{e}"),
                format!("  /models {} --key PASTE stores it", preset.name),
                "Nothing was written: a standing choice nothing can authenticate would \
                 refuse at the first turn of every session that inherited it."
                    .into(),
            ],
            ok: false,
        };
    }
    // What the next session starts on, in the spelling the report below reads back: a door and
    // its model, or the fleet entry's own name.
    let starts = match (&preset, model) {
        (Some(p), Some(m)) => format!("{}/{}", p.name, m),
        (Some(p), None) => format!(
            "{}/{}",
            p.name,
            letibot_provider::name::default_model(
                p,
                file,
                &letibot_provider::catalogue::Catalogue::load(),
            )
        ),
        (None, _) => name.clone(),
    };
    match letibot_provider::keys::set_default(file, &name, model) {
        Ok(f) => SlashReply {
            lines: vec![
                format!(
                    "new sessions start on {starts}, written to [default] in {}",
                    f.display()
                ),
                "This conversation is unchanged — `/models` switches the one you are in.".into(),
            ],
            ok: true,
        },
        Err(e) => SlashReply {
            lines: vec![e],
            ok: false,
        },
    }
}

/// `/log-level [LEVEL] [--persist]`: this DAEMON's log level, and nothing else. The level is a
/// fact of the process ([`crate::loglevel`]), so no session is open for it, none changes, and
/// the answer names what each level shows rather than a manual. `--persist` writes the level to
/// the file daemons read at start; without it the change lives until this daemon stops.
pub fn log_level(filter: Option<&str>, persist: bool) -> SlashReply {
    use crate::loglevel::Level;
    let Some(want) = filter else {
        // The read form: the level now, and the standing choice if there is one.
        let now = crate::loglevel::current();
        let standing = match crate::loglevel::read_persisted() {
            None => "Nothing is persisted: a new daemon on this box starts on `warn`.".to_string(),
            Some(Ok(level)) => format!(
                "The standing choice in {} is `{}`, read at start.",
                crate::loglevel::persist_path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "?".into()),
                level.word()
            ),
            Some(Err(why)) => format!("{why} — a new daemon starts on `warn`."),
        };
        return SlashReply {
            lines: vec![
                format!(
                    "this daemon's log level is `{}`. `warn` prints warnings and the once-per-life \
                     lines; `info` adds the idle pass's activity; `debug` adds memwatch's periodic \
                     readings and the large-allocation backtraces.",
                    now.word()
                ),
                standing,
                "`/log-level LEVEL` changes it for this daemon until it stops; `--persist` writes \
                 the level to the file daemons started after it read."
                    .into(),
            ],
            ok: true,
        };
    };
    let Some(level) = Level::parse(want) else {
        return SlashReply {
            lines: vec![format!(
                "`{want}` is not a level; the levels are `warn` (the default), `info` and `debug`."
            )],
            ok: false,
        };
    };
    let old = crate::loglevel::set(level);
    // The daemon's own log says the move, at the warn class, so a week later the log explains
    // why it went quiet or loud: the change is the one thing that must not be silent.
    eprintln!("log-level: {} -> {}", old.word(), level.word());
    let mut lines = vec![format!(
        "log level is now `{}` (was `{}`); this daemon prints {} from now on.",
        level.word(),
        old.word(),
        match level {
            Level::Warn => "warnings and the once-per-life lines".to_string(),
            Level::Info => "those plus the idle pass's activity".to_string(),
            Level::Debug => {
                "those plus memwatch's periodic readings and the large-allocation backtraces"
                    .to_string()
            }
        }
    )];
    if persist {
        match crate::loglevel::persist_path() {
            None => lines.push(
                "This box has no config dir, so nothing was persisted; the change lives until \
                 this daemon stops."
                    .into(),
            ),
            Some(path) => match crate::loglevel::save_to(&path, level) {
                Ok(()) => lines.push(format!(
                    "Persisted to {} - daemons started after it read `{}` at start.",
                    path.display(),
                    level.word()
                )),
                // The change itself took; only the writing of it failed, and that is said.
                Err(e) => lines.push(format!(
                    "The level changed, but persisting it failed ({e}); it lives until this \
                     daemon stops."
                )),
            },
        }
    } else {
        lines.push(
            "This change lives until this daemon stops; `--persist` writes it to the file \
             daemons started after it read."
                .into(),
        );
    }
    SlashReply { lines, ok: true }
}

#[cfg(test)]
mod tests {
    /// A reply is published under its kind, and the echo never carries a secret.
    #[test]
    fn a_reply_is_typed_by_its_verb_and_its_echo_masks_the_key() {
        let ok = SlashReply::ok(vec!["switched".into()]);
        let (code, detail) = ok.warning("models deepseek/deepseek-flash --key sk-SECRET");
        assert_eq!(code, "slash");
        assert_eq!(
            detail,
            "/models deepseek/deepseek-flash --key •••\nswitched"
        );
        let (code, detail) = ok.warning("flowy login seat --token tok-SECRET");
        assert!(!detail.contains("SECRET"), "{detail}");
        assert_eq!(code, "slash");
        assert_eq!(
            SlashReply::ok(vec!["a".into(), "b".into()])
                .warning("tools")
                .0,
            "slash_listing"
        );
        assert_eq!(SlashReply::ok(vec![]).warning("job j1").0, "slash_listing");
        let refused = SlashReply {
            lines: vec!["no".into()],
            ok: false,
        };
        assert_eq!(refused.warning("tools").0, "slash_refused");
    }

    /// A fleet model is selectable by name, and it is not a provider: no key is looked for and
    /// none is needed.
    #[test]
    fn a_fleet_block_is_a_choice_models_can_resolve() {
        let f = fleet_file("a_fleet_block_is_a_choice");
        let (choice, notes) = models_choice("dense78", None, None, Some(&f)).expect("resolving");
        match choice {
            ModelChoice::Local(m) => {
                assert_eq!(m.name, "dense78");
                assert_eq!(m.model, "qwen-3.8-27b");
                assert_eq!(m.url, "http://192.168.1.78:8082");
                assert_eq!(
                    m.profile.sampling.get("temperature").unwrap().as_f64(),
                    Some(0.7)
                );
                assert_eq!(
                    m.profile
                        .sampling
                        .get("thinking_budget_tokens")
                        .unwrap()
                        .as_i64(),
                    Some(1024),
                    "a llama.cpp knob survives: this is not the OpenAI shape"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(notes.is_empty(), "{notes:?}");
    }

    /// The operator's own names come first: the file is theirs, the preset list is this binary's
    /// and a collision resolves to the thing the person typed a block for.
    #[test]
    fn a_fleet_name_wins_over_a_preset_of_the_same_name() {
        let f = tmp_file(
            "a_fleet_name_wins",
            "[model.\"grok\"]\nurl = \"http://192.168.1.78:8082\"\nmodel = \"qwen-3.8-27b\"\n",
        );
        let (choice, _) = models_choice("grok", None, None, Some(&f)).expect("resolving");
        assert!(
            matches!(&choice, ModelChoice::Local(m) if m.model == "qwen-3.8-27b"),
            "{choice:?}"
        );
    }

    /// A name nobody declared lists what is declared. A refusal that named only the presets would
    /// answer a question the operator was not asking, on a box whose models are all in that file.
    #[test]
    fn an_unknown_name_names_this_fleets_own_models() {
        let f = fleet_file("an_unknown_name_names");
        let e = models_choice("dense97", None, None, Some(&f)).unwrap_err();
        assert!(
            e.iter().any(|l| l.contains("dense78")),
            "the refusal shows what this fleet has: {e:?}"
        );
    }

    /// A word that is an entry's MODEL rather than its name is refused by name, and the refusal
    /// says which entry serves it: the operator who typed `qwen-3.8-27b` is one line from the
    /// switch, not from a diff of the fleet list done by hand.
    #[test]
    fn a_refused_word_that_an_entry_serves_names_that_entry() {
        let f = fleet_file("a_refused_word_served");
        let e = models_choice("qwen-3.8-27b", None, None, Some(&f)).unwrap_err();
        let said = e
            .iter()
            .find(|l| l.contains("is the model"))
            .expect("the refusal names the entry that serves the word");
        assert!(
            said.contains("`qwen-3.8-27b` is the model `dense78` serves")
                && said.contains("/models dense78"),
            "{said}"
        );
        // The fleet list still stands under it, and a word nothing serves gets no such line.
        assert!(e.iter().any(|l| l.contains("this fleet declares")), "{e:?}");
        let none = models_choice("qwen-3.9-99b", None, None, Some(&f)).unwrap_err();
        assert!(
            !none.iter().any(|l| l.contains("is the model")),
            "nothing serves this one: {none:?}"
        );
        assert!(none.iter().any(|l| l.contains("dense78")), "{none:?}");
    }

    /// The door `leticode_start` asks before it opens anything: the name the daemon's `/models`
    /// verb takes for the word, and the refusal for a word this box cannot answer to at all.
    #[test]
    fn the_start_door_answers_a_model_word_with_the_entry_behind_it() {
        let f = fleet_file("the_start_door");
        // What the server answers to, and the block's own name, reach the same entry.
        assert_eq!(
            resolved_model_name("qwen-3.8-27b", Some(&f)).as_deref(),
            Ok("dense78"),
            "the operator named the model the entry serves"
        );
        assert_eq!(
            resolved_model_name("dense78", Some(&f)).as_deref(),
            Ok("dense78")
        );
        assert_eq!(
            resolved_model_name("local", Some(&f)).as_deref(),
            Ok("local")
        );
        // A door is the door and the model it sends, which is what the row is written with.
        let door = resolved_model_name("grok", Some(&f)).expect("grok is a door");
        assert!(door.starts_with("grok/"), "{door}");
        // A line that brings its own key keeps it: the daemon stores the key, so what is answered
        // here has to be a line that door can still parse.
        assert_eq!(
            resolved_model_name("glm --key sk-secret", Some(&f)).as_deref(),
            Ok("glm --key sk-secret"),
            "the key travels to the door that stores it"
        );
        // A word nothing answers to is refused HERE, and the sentence is the daemon's own.
        // Claude Code is an engine, never the metered `anthropic` door `claude` aliases.
        assert_eq!(
            resolved_model_name("claude/opus", Some(&f)).as_deref(),
            Ok("claude/opus")
        );
        let why = resolved_model_name("nonesuch", Some(&f)).unwrap_err();
        assert!(
            why.contains("`nonesuch` is not a provider this box knows")
                && why.contains("this fleet declares: dense78"),
            "{why}"
        );
    }

    /// Codex is an engine word too, not a door the resolver can answer: `/models codex` keeps it.
    #[test]
    fn a_codex_word_resolves_as_the_engine_it_is() {
        let f = fleet_file("a_codex_word_resolves_as_the_engine_it_is");
        assert_eq!(
            resolved_model_name("codex", Some(&f)).as_deref(),
            Ok("codex")
        );
        assert_eq!(
            resolved_model_name("codex/gpt-5.3-codex", Some(&f)).as_deref(),
            Ok("codex/gpt-5.3-codex")
        );
    }

    /// `/default-model NAME` takes a fleet entry's own name and writes it under that name; the report
    /// names the entry back, and what a start resolves for it is the entry - the verb, the report and
    /// the daemon's start are one resolution.
    #[test]
    fn a_fleet_entry_is_a_standing_choice() {
        let f = fleet_file("a_fleet_entry_is_a_standing_choice");
        let set = default_model(Some("dense78"), Some(&f));
        assert!(set.ok, "{:?}", set.lines);
        assert!(
            set.lines[0].starts_with("new sessions start on dense78, written to [default] in "),
            "{:?}",
            set.lines
        );
        assert!(
            set.lines[1].contains("This conversation is unchanged"),
            "{:?}",
            set.lines
        );
        let written = letibot_provider::keys::default_choice(Some(&f))
            .expect("the file reads")
            .expect("the choice was written");
        assert_eq!(written.spec(), "dense78");
        let report = default_model(None, Some(&f));
        assert!(
            report.lines[0].starts_with("new sessions start on dense78, from [default] in "),
            "{:?}",
            report.lines
        );
        let (choice, _) = start_choice(&written.spec(), Some(&f)).expect("the start resolves it");
        assert!(
            matches!(&choice, ModelChoice::Local(m) if m.name == "dense78" && m.model == "qwen-3.8-27b"),
            "{choice:?}"
        );
        // A word nothing answers to is refused, with `/models`' lines and not a bare lookup.
        let refused = default_model(Some("dense97"), Some(&f));
        assert!(!refused.ok, "{:?}", refused.lines);
        assert!(
            refused
                .lines
                .iter()
                .any(|l| l.contains("this fleet declares")),
            "{:?}",
            refused.lines
        );
    }

    /// What a start resolves refuses a name the way `/models` does, line for line, and resolves a door
    /// with no key anywhere: the missing key is the first turn's card, never a daemon that would not start.
    #[test]
    fn a_start_refuses_with_the_models_lines_and_asks_no_key() {
        let f = fleet_file("a_start_refuses");
        let start = start_choice("dense97", Some(&f)).unwrap_err();
        let models = models_choice_named("dense97", None, Some(&f)).unwrap_err();
        assert_eq!(start, models, "one resolution, one sentence");
        let (choice, _) =
            start_choice("deepseek/deepseek-flash", Some(&f)).expect("a pair resolves");
        let ModelChoice::Metered(pc) = choice else {
            panic!("a pair is a door");
        };
        assert_eq!(
            (pc.name.as_str(), pc.model.as_deref(), pc.api_key.as_deref()),
            ("deepseek", Some("deepseek-flash"), None),
            "the door and its model as written, and no key asked for"
        );
    }

    /// A key the reader does not know is reported when the choice is made, not swallowed into a
    /// profile that silently lacks it.
    #[test]
    fn a_misspelled_sampling_key_is_reported_on_the_switch() {
        let f = tmp_file(
            "a_misspelled_key_on_switch",
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\ntemperatuer = 0.7\n",
        );
        let (_, notes) = models_choice("dense78", None, None, Some(&f)).expect("resolving");
        assert!(notes.iter().any(|n| n.contains("temperatuer")), "{notes:?}");
    }

    /// A scratch directory that removes itself however the test ends. The file it holds is what
    /// says a provider is authenticated, so a copy left by a panic answers the next run.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let d = std::env::temp_dir().join(format!(
                "letibot-slash-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&d).expect("scratch");
            Scratch(d)
        }

        fn file(&self) -> std::path::PathBuf {
            self.0.join("providers.toml")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp_file(tag: &str, body: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("letibot-slash-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&d).expect("scratch");
        let f = d.join("providers.toml");
        std::fs::write(&f, body).expect("write");
        f
    }

    fn fleet_file(tag: &str) -> std::path::PathBuf {
        tmp_file(
            tag,
            "[model.qwen]\neffort = \"low\"\n\n\
             [model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\n\
             model = \"qwen-3.8-27b\"\ntemperature = 0.7\ntop_p = 0.8\ntop_k = 20\n\
             min_p = 0\npresence_penalty = 1.5\nmax_tokens = 2048\n\
             thinking_budget_tokens = 1024\n",
        )
    }

    /// `/supervise` is one word: a bare `/supervise` turns it on rather than printing usage
    /// because asking somebody to say `on` after a verb with one obvious direction is the ceremony
    /// that makes a feature go unused. `status` reports without changing anything.
    #[test]
    fn supervise_takes_no_arguments_in_the_case_that_matters() {
        use super::{GateVerb, Slash};
        assert_eq!(
            Slash::parse("supervise"),
            Slash::Supervise {
                want: Some(true),
                at: None
            }
        );
        assert_eq!(
            Slash::parse("supervise on"),
            Slash::Supervise {
                want: Some(true),
                at: None
            }
        );
        assert_eq!(
            Slash::parse("supervise off"),
            Slash::Supervise {
                want: Some(false),
                at: None
            }
        );
        assert_eq!(
            Slash::parse("supervise status"),
            Slash::Supervise {
                want: None,
                at: None
            }
        );
        // An address is the one-off override, and anything with a colon is one.
        assert_eq!(
            Slash::parse("supervise 192.168.1.76:8090"),
            Slash::Supervise {
                want: Some(true),
                at: Some("192.168.1.76:8090".into())
            }
        );
        // A typo is named, never silently treated as `on`: turning a guard on by
        // accident and turning it on deliberately must not be the same keystroke.
        assert!(matches!(Slash::parse("supervise yesss"), Slash::Help(_)));

        // And the labelling verb still parses beside it.
        assert_eq!(
            Slash::parse("gate ok adj-7 looks right"),
            Slash::Gate(GateVerb::Rule {
                request_id: "adj-7".into(),
                kind: "upheld",
                note: "looks right".into()
            })
        );
    }
    use super::*;

    #[test]
    fn the_verbs_parse_with_their_flags_and_unknowns_say_so() {
        match Slash::parse(
            "flowy login lab2x1-leticode --token abc --addr http://n:8787 --new-reader",
        ) {
            Slash::FlowyLogin {
                seat,
                addr,
                token,
                new_reader,
                ..
            } => {
                assert_eq!(seat.as_deref(), Some("lab2x1-leticode"));
                assert_eq!(addr.as_deref(), Some("http://n:8787"));
                assert_eq!(token.as_deref(), Some("abc"));
                assert!(new_reader);
            }
            _ => panic!(),
        }
        assert!(matches!(Slash::parse("flowy"), Slash::FlowyStatus));
        assert!(matches!(Slash::parse("flowy logout"), Slash::FlowyLogout));
        match Slash::parse("models deepseek/deepseek-reasoner --key k1") {
            Slash::ModelsSet {
                provider,
                model,
                key,
                when,
                subagents,
                ..
            } => {
                assert_eq!(provider, "deepseek");
                assert_eq!(model.as_deref(), Some("deepseek-reasoner"));
                assert_eq!(key.as_deref(), Some("k1"));
                assert_eq!(when, ModelsWhen::Unasked);
                assert!(!subagents, "a plain line is this conversation's");
            }
            _ => panic!(),
        }
        // The scope flag is a word of its own: the name, the key and the moment keep their meaning
        // whichever side of it they stand on, and a bare `/models --subagents` is still the listing.
        for (line, want_when, want_key) in [
            ("models deepseek --subagents", ModelsWhen::Unasked, None),
            ("models --subagents deepseek", ModelsWhen::Unasked, None),
            ("models deepseek --subagents now", ModelsWhen::Now, None),
            (
                "models deepseek --subagents when --key k1",
                ModelsWhen::Ask,
                Some("k1"),
            ),
            (
                "models dense78 --key k1 --subagents",
                ModelsWhen::Unasked,
                Some("k1"),
            ),
        ] {
            match Slash::parse(line) {
                Slash::ModelsSet {
                    provider,
                    key,
                    when,
                    subagents,
                    ..
                } => {
                    assert!(subagents, "{line}: the scope is what the flag named");
                    assert!(!provider.is_empty(), "{line}");
                    assert_eq!(key.as_deref(), want_key, "{line}");
                    assert_eq!(when, want_when, "{line}");
                }
                other => panic!("{line}: {other:?}"),
            }
        }
        assert!(matches!(Slash::parse("models --subagents"), Slash::Models));
        assert!(matches!(Slash::parse("models"), Slash::Models));
        // The when-word is a whole word after the name, never the key's value and never a model's.
        for (line, when) in [
            ("models deepseek/deepseek-flash when", ModelsWhen::Ask),
            ("models deepseek now --key k1", ModelsWhen::Now),
            ("models deepseek --key next-round", ModelsWhen::Unasked),
            ("models when", ModelsWhen::Unasked),
            ("models fleet/now", ModelsWhen::Unasked),
            // The line a parent's `task_model` leaves when the moment it named is the turn's end:
            // spelled, so the stalled round's pickup cannot read it as one with no moment to keep.
            (
                "models deepseek/deepseek-flash turn-end",
                ModelsWhen::TurnEnd,
            ),
        ] {
            assert!(
                matches!(
                    Slash::parse(line),
                    Slash::ModelsSet { when: w, .. } if w == when
                ),
                "{line}"
            );
        }
        assert!(matches!(Slash::parse("flowy dance"), Slash::Help(_)));
    }

    /// `models cancel` is the pending switch's own verb, and ONLY the two words: a moment after a
    /// name is a switch, `cancel` with anything else on the line is a provider nobody has, and the
    /// scope flag means the line speaks of children rather than of this conversation's wait.
    #[test]
    fn models_cancel_is_the_two_words_and_nothing_longer() {
        assert_eq!(Slash::parse("models cancel"), Slash::ModelsCancel);
        assert_eq!(Slash::parse("model cancel"), Slash::ModelsCancel);
        for line in [
            "models cancel --subagents",
            "models cancel now",
            "models cancel --key k",
            "models deepseek cancel",
        ] {
            assert!(
                !matches!(Slash::parse(line), Slash::ModelsCancel),
                "{line} is not the cancel"
            );
        }
        // The longer line keeps the meaning it had before the verb existed: a provider named
        // `cancel`, which the door refuses by name.
        match Slash::parse("models cancel --subagents") {
            Slash::ModelsSet {
                provider,
                subagents,
                ..
            } => {
                assert_eq!(provider, "cancel");
                assert!(subagents);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mcp_parses_its_three_verbs_and_unknowns_answer() {
        use crate::mcp::Verb;
        assert_eq!(Slash::parse("mcp"), Slash::Mcp(Verb::List));
        assert_eq!(Slash::parse("mcp reload"), Slash::Mcp(Verb::Reload));
        assert_eq!(
            Slash::parse("mcp restart github"),
            Slash::Mcp(Verb::Restart("github".into()))
        );
        assert!(matches!(Slash::parse("mcp restart"), Slash::Help(_)));
        assert!(matches!(Slash::parse("mcp dance"), Slash::Help(_)));
        assert!(Slash::parse("mcp").lists());
        let reply = unknown_verb(None, None, "s", "nonesuch", "");
        assert!(!reply.ok);
        assert_eq!(
            reply.lines,
            ["unknown command `/nonesuch` - /help lists them"]
        );
    }

    /// `/job` with no argument is the listing, not a refusal, and `--offset` is not mistaken for
    /// a job id: a flag alone must still list.
    #[test]
    fn job_parses_bare_with_an_id_and_with_an_offset() {
        assert!(matches!(
            Slash::parse("job"),
            Slash::Job {
                job: None,
                offset: 0
            }
        ));
        assert!(matches!(
            Slash::parse("jobs"),
            Slash::Job {
                job: None,
                offset: 0
            }
        ));
        match Slash::parse("job j-3 --offset 4096") {
            Slash::Job { job, offset } => {
                assert_eq!(job.as_deref(), Some("j-3"));
                assert_eq!(offset, 4096);
            }
            _ => panic!(),
        }
        assert!(matches!(
            Slash::parse("job --offset 10"),
            Slash::Job {
                job: None,
                offset: 10
            }
        ));
    }

    /// `/job kill ID` is the pane's `x`, and a kill with no id is a refusal, not a listing.
    #[test]
    fn job_kill_names_its_job() {
        match Slash::parse("job kill j58984") {
            Slash::JobKill(j) => assert_eq!(j, "j58984"),
            _ => panic!(),
        }
        assert!(matches!(Slash::parse("job kill"), Slash::Help(_)));
    }

    #[test]
    fn monitor_retire_takes_a_name_and_anything_else_says_how() {
        assert!(matches!(
            Slash::parse("monitor retire tick"),
            Slash::MonitorRetire(n) if n == "tick"
        ));
        assert!(matches!(Slash::parse("monitor retire"), Slash::Help(_)));
        assert!(matches!(Slash::parse("monitor"), Slash::Help(_)));
    }

    /// `/tools` is the listing, not the fold. The fold kept ctrl-t and `/t`.
    #[test]
    fn tools_is_a_daemon_verb_now() {
        assert!(matches!(Slash::parse("tools"), Slash::Tools));
        assert!(matches!(Slash::parse("boundary"), Slash::Boundary));
    }

    /// One verb, one effect: `/models` switches this conversation, `/default-model` says what a
    /// new one starts on.
    #[test]
    fn models_switches_the_session_and_default_model_is_its_own_verb() {
        match Slash::parse("models deepseek/deepseek-flash") {
            Slash::ModelsSet {
                provider,
                model,
                key,
                when,
                subagents,
                ..
            } => {
                assert_eq!(provider, "deepseek");
                assert_eq!(model.as_deref(), Some("deepseek-flash"));
                assert!(key.is_none());
                assert_eq!(when, ModelsWhen::Unasked);
                assert!(
                    !subagents,
                    "this conversation is the scope when the line names none"
                );
            }
            other => panic!("{other:?}"),
        }
        // All three spellings reach the standing choice, because all three are what somebody
        // reaches for.
        for line in ["default-model", "default_model", "default"] {
            assert!(
                matches!(Slash::parse(line), Slash::DefaultModel(None)),
                "{line}"
            );
        }
        assert!(matches!(
            Slash::parse("default-model deepseek/deepseek-flash"),
            Slash::DefaultModel(Some(ref m)) if m == "deepseek/deepseek-flash"
        ));
    }

    /// A running turn takes a `/models` line only when acting on it cannot re-seat the conversation
    /// under itself. A `--subagents` line never can - it tells the children and leaves this session's
    /// engine, vocabulary and history alone - so it is taken whatever the target is. Left out, a fleet
    /// model as a children's target waited for the turn to end, and the moment the operator asked for
    /// was dropped on the way (`Sessions::slash` owes no moment between turns).
    #[test]
    fn a_running_turn_takes_the_childrens_scope_whatever_the_target_is() {
        // The fleet is a FIXTURE: a name that is one only on the operator's box would make this a test
        // of that box's `providers.toml`.
        let dir = std::env::temp_dir().join(format!(
            "letibot-mid-turn-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        let file = dir.join("providers.toml");
        std::fs::write(
            &file,
            "[model.\"dense78\"]\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
        )
        .expect("the fixture's fleet");
        let ok = |line: &str, foreign: bool| mid_turn_switch_ok_in(line, foreign, Some(&file));
        // A fleet model: refused for THIS conversation (a fleet switch re-seats it) and taken for
        // the children, whose switch is a line in their queues.
        assert!(!ok("models dense78", false));
        assert!(ok("models dense78 --subagents", false));
        // The same for `local`, which a session on another model's weights cannot take.
        assert!(!ok("models local", true));
        assert!(ok("models local --subagents", true));
        // A metered door is the plain case, in both scopes.
        assert!(ok("models deepseek/deepseek-flash", false));
        assert!(ok("models deepseek/deepseek-flash --subagents", false));
        // And it is the SCOPE that decides: a line that is not a model switch is still not one.
        assert!(!ok("compact", false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Switching a session writes no standing choice into the operator's `providers.toml`.
    #[test]
    fn switching_a_session_leaves_providers_toml_alone() {
        let d = std::env::temp_dir().join(format!(
            "letibot-split-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&d).expect("scratch");
        let f = d.join("providers.toml");
        let (choice, notes) =
            models_choice("grok", None, Some("xai-test"), Some(&f)).expect("choosing");
        assert!(
            matches!(choice, ModelChoice::Metered(_)),
            "the session switches: {choice:?}"
        );
        assert!(
            notes.join("\n").contains("stored the grok key"),
            "{notes:?}"
        );
        let on_disk = std::fs::read_to_string(&f).unwrap_or_default();
        assert!(
            on_disk.contains("xai-test"),
            "the key is written: {on_disk}"
        );
        assert!(
            !letibot_config_ref::strip(&on_disk).contains("[default]"),
            "and the standing choice is not: {on_disk}"
        );

        // `/default-model` is what writes it, and it reports before it is set.
        let before = default_model(None, Some(&f));
        assert!(
            before.lines[0].contains("no standing choice"),
            "{:?}",
            before.lines
        );
        let set = default_model(Some("grok"), Some(&f));
        assert!(set.ok, "{:?}", set.lines);
        assert!(
            set.lines[0].contains("new sessions start on grok/"),
            "{:?}",
            set.lines
        );
        assert!(
            set.lines[1].contains("This conversation is unchanged"),
            "{:?}",
            set.lines
        );
        assert!(std::fs::read_to_string(&f).unwrap().contains("[default]"));

        // And a default nothing can authenticate is refused rather than left for the next daemon
        // to discover at its first turn.
        let bad = default_model(Some("glm"), Some(&f));
        assert!(!bad.ok);
        assert!(
            bad.lines.last().unwrap().contains("Nothing was written"),
            "{:?}",
            bad.lines
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `/default-model` with no argument says a file it could not read. One sentence for every
    /// case - "no standing choice in <path>" - was a lie when the file was there and the parser
    /// choked: an operator fixing a typo was told they had never written a choice at all.
    #[test]
    fn default_model_reports_a_file_it_could_not_read() {
        // Malformed, but carrying a valid-looking [default]: the fault must surface even though
        // the eye finds a choice in the file.
        let f = tmp_file(
            "unreadable_default",
            "[default]\nmodel = \"deepseek-flash\"\nprovider = \"deepseek\"\nthis line has no equals sign\n",
        );
        let said = default_model(None, Some(&f));
        assert!(
            said.lines[0].contains(f.display().to_string().as_str())
                && said.lines[0].contains("expected `key = value`"),
            "the file and the parser's own message: {:?}",
            said.lines
        );
        assert!(
            !said.lines[0].contains("no standing choice"),
            "the absence sentence must not be printed for a fault: {:?}",
            said.lines
        );
        // The hint line is unchanged: the verb still works the moment the file is fixed.
        assert!(
            said.lines[1].contains("/default-model PROVIDER[/MODEL]"),
            "{:?}",
            said.lines
        );

        // And `provider = "local"` keeps the old sentence: a real choice, not a fault, so the
        // operator who meant it is not complained at.
        let g = tmp_file(
            "local_is_a_choice_report",
            "[default]\nprovider = \"local\"\n",
        );
        let silent = default_model(None, Some(&g));
        assert!(
            silent.lines[0].contains("no standing choice"),
            "{:?}",
            silent.lines
        );
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
        let _ = std::fs::remove_dir_all(g.parent().unwrap());
    }

    #[test]
    fn a_model_choice_stores_the_key_or_says_what_is_missing() {
        let scratch = Scratch::new("model_choice_key");
        let f = scratch.file();
        // No key anywhere for grok (the env is not set in this test): refused, with the command.
        // (If the developer's shell exports XAI_API_KEY this arm is skipped.)
        if std::env::var("XAI_API_KEY").is_err() && std::env::var("GROK_API_KEY").is_err() {
            let err = models_choice("grok", Some("grok-4-fast"), None, Some(&f)).unwrap_err();
            assert!(
                err.iter()
                    .any(|l| l.contains("/models grok/grok-4-fast --key PASTE")),
                "{err:?}"
            );
        }
        let (choice, notes) =
            models_choice("grok", Some("grok-4-fast"), Some("xai-test"), Some(&f)).unwrap();
        assert!(
            matches!(&choice, ModelChoice::Metered(pc) if pc.name == "grok"),
            "{choice:?}"
        );
        assert!(
            notes.iter().any(|n| n.contains("stored the grok key")),
            "{notes:?}"
        );
        // And no standing choice. This writes none, which keeps the two verbs apart:
        // switching a session is not a statement about every
        // session this box opens afterwards.
        assert!(
            !notes.iter().any(|n| n.contains("standing choice")),
            "{notes:?}"
        );
        assert!(
            letibot_provider::keys::default_choice(Some(&f))
                .unwrap()
                .is_none()
        );
        let (local, _) = models_choice("local", None, None, Some(&f)).unwrap();
        assert_eq!(local, ModelChoice::OwnServer);
        // A name no preset claims names EVERY one this build knows, so a reader who typed the
        // wrong word is shown the right ones. Read from `ALL`, because a provider added to the
        // table must appear in the sentence without this test being edited.
        let unknown = models_choice("nonesuch", None, None, Some(&f)).unwrap_err()[0].clone();
        for p in letibot_provider::presets::ALL {
            assert!(
                unknown.contains(p.name),
                "`{}` is missing from: {unknown}",
                p.name
            );
        }
    }

    /// The cap rides a line that moves this session onto Claude Code, and any other line is refused
    /// rather than read without it.
    #[test]
    fn a_turn_cap_is_read_on_a_claude_line_and_refused_elsewhere() {
        let cap = |line: &str| match Slash::parse(line) {
            Slash::ModelsSet { max_turns, .. } => max_turns,
            other => panic!("{line}: {other:?}"),
        };
        assert_eq!(
            cap("models claude:opus5.5 max_turns=40"),
            Some(TurnCap::Turns(40))
        );
        assert_eq!(
            cap("models claude max_turns=none turn-end"),
            Some(TurnCap::None)
        );
        assert_eq!(cap("models claude/opus5.5"), None);
        for line in [
            "models claude max_turns=0",
            "models claude max_turns=many",
            "models deepseek/deepseek-flash max_turns=40",
            "models claude max_turns=40 --subagents",
        ] {
            assert!(matches!(Slash::parse(line), Slash::Help(_)), "{line}");
        }
    }

    /// An engine change waits for the turn's end; the children's scope is not one.
    #[test]
    fn a_running_turn_leaves_a_claude_line_in_the_queue() {
        assert!(!mid_turn_switch_ok_in("models claude:opus5.5", false, None));
        assert!(!mid_turn_switch_ok_in(
            "models claude/opus5.5 now",
            false,
            None
        ));
        assert!(mid_turn_switch_ok_in(
            "models claude --subagents",
            false,
            None
        ));
    }

    /// A box with `claude` lists Claude Code and each of its models in bare `/models`, each with the
    /// line that switches to it; with none on PATH the listing has no such line.
    #[test]
    fn the_models_listing_names_claude_code_and_its_models() {
        let mut env = letibot_testenv::EnvGuard::lock();
        let bin =
            std::env::temp_dir().join(format!("letibot-claude-listing-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("claude");
        letibot_tools::testing::write_stub(&fake, "#!/bin/sh\nexit 1\n");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(bin.clone()).chain(std::env::split_paths(&path));
        env.set("PATH", std::env::join_paths(dirs).expect("a PATH"));
        env.remove(letibot_paths::NO_CLAUDE_CODE);
        let l = models_listing("local — x").join("\n");
        let _ = std::fs::remove_dir_all(&bin);
        for name in [
            "claude",
            "claude/opus5.6",
            "claude/opus5.5",
            "claude/sonnet5.6",
            "claude/haiku5.5",
            "claude/fable5.2",
        ] {
            assert!(l.contains(&format!("/models {name}")), "{name}: {l}");
        }
        assert!(l.contains(crate::claude_engine::FACTS), "{l}");
        // No `claude` to run: none of it is offered. The rest of PATH stays, since the tests beside
        // this one in the process run `git` from it.
        let without = std::env::split_paths(&path).filter(|d| !d.join("claude").exists());
        env.set("PATH", std::env::join_paths(without).expect("a PATH"));
        let l = models_listing("local — x").join("\n");
        assert!(!l.contains("/models claude"), "{l}");
    }

    #[test]
    fn the_models_listing_names_every_provider_and_how_to_authenticate() {
        let l = models_listing("local — x").join("\n");
        for p in ["deepseek", "glm", "grok"] {
            assert!(l.contains(&format!("/models {p}/MODEL")), "{l}");
        }
        assert!(l.contains("/models local"));
    }
}

/// The supervised-labelling loop, served from the store and not through the live gate, for the
/// deadlock `answers` is shaped around. `counts` and `recent` are whole-corpus questions: they
/// sweep every project file read-only and name the ones they could not read.
pub fn gate(at: Option<&crate::config::StoreAt>, verb: &GateVerb) -> SlashReply {
    let Some(at) = at else {
        return SlashReply {
            lines: vec![
                "no session store is configured (`--store`), so no decision has ever been \
                 recorded and there is nothing to rule on. This is not an empty corpus — \
                 it is no corpus."
                    .into(),
            ],
            ok: false,
        };
    };
    // The store has to be there before a sweep can answer: a data directory that is not split
    // yet is the migration's refusal, not an empty corpus.
    if let Err(e) = at.open_existing() {
        return SlashReply {
            lines: vec![e.to_string()],
            ok: false,
        };
    }

    match verb {
        GateVerb::Counts => {
            let (c, unreadable) = crate::corpus::sweep_counts(at);
            let mut lines = vec![
                format!("{} decisions recorded", c.total),
                // Who decided and what it was measured against are independent, and one
                // number for both is how a session where the operator personally answered
                // four hundred calls read as "0 ruled on".
                format!("  {} you answered yourself", c.decided_by_operator),
                format!("  {} where an oracle was actually consulted", c.measured),
                format!(
                    "  {} where you and the model differ — the rows a fine-tune is for",
                    c.disagreements
                ),
                format!("  {} decided by a model, not by a rule", c.model_decided),
                format!(
                    "  {} decided by a rule or a mode with nobody asked",
                    c.total.saturating_sub(c.decided_by_operator)
                ),
                // The two columns nothing writes, named here rather than left for a reader to discover
                // `p_allow` has no producer because the oracle answers with a hard label, and
                // `oracle_model` is empty because the model is already named in full on `verdict_by`.
                "  p_allow and oracle_model are NULL on every row: neither has a \
                     producer — see `CorpusRow` in `letibot-tools`. A reader must not \
                     read their NULL as a measurement."
                    .to_string(),
            ];
            lines.extend(unreadable_line(&unreadable));
            SlashReply { lines, ok: true }
        }

        GateVerb::Recent {
            limit,
            only_unlabelled,
        } => {
            // `corpus(only_labelled)` narrows the other way, so the unlabelled queue is filtered
            // here rather than by asking for a set that excludes itself.
            let per_file = if *only_unlabelled { limit * 8 } else { *limit };
            let take = if *only_unlabelled { per_file } else { *limit };
            let (rows, unreadable) = crate::corpus::sweep_recent(at, per_file, take);
            let mut lines = Vec::new();
            // "Unruled" is not "nobody answered it": a call the operator was put in front of already
            // carries their judgement in `verdict_by`, and listing it as work would ask the same
            // question twice.
            for r in rows
                .iter()
                .filter(|r| !*only_unlabelled || (!r.asked && r.operator_kind.is_none()))
                .take(*limit)
            {
                let label = match (&r.operator_kind, r.asked) {
                    (Some(k), _) => format!("[{k}]"),
                    // An unruled decision the operator was never shown is the one auto mode
                    // produces, and the one worth ruling on - marked apart from one they answered
                    // live, which already carries their judgement.
                    (None, false) => "[UNRULED]".to_string(),
                    (None, true) => "[answered live]".to_string(),
                };
                lines.push(format!(
                    "{label} {} · {} · {} → {}",
                    r.request_id, r.tool, r.action, r.effect
                ));
                if let Some(v) = &r.model_verdict {
                    lines.push(format!("        {v}"));
                }
            }
            if lines.is_empty() {
                lines.push(if *only_unlabelled {
                    "nothing unruled — every decision was either answered by you or \
                     already ruled on"
                        .into()
                } else {
                    "no decisions recorded".into()
                });
            } else {
                lines.push("`/gate ok|grant|revoke REQUEST-ID [note]`".into());
                lines.push(
                    "`/gate reopen [SEAT]` lifts this session's refusal circuit breaker: the seat \
                     that started it names itself, a person at a head names nobody"
                        .into(),
                );
            }
            lines.extend(unreadable_line(&unreadable));
            SlashReply { lines, ok: true }
        }

        GateVerb::Rule {
            request_id,
            kind,
            note,
        } => {
            let store = match at.open_existing() {
                Ok(s) => s,
                Err(e) => {
                    return SlashReply {
                        lines: vec![e.to_string()],
                        ok: false,
                    };
                }
            };
            match store.record_operator_ruling(request_id, kind, note) {
                Ok(true) => SlashReply {
                    lines: vec![format!("{request_id}: {kind}")],
                    ok: true,
                },
                // Two reasons this returns false and they are different facts, so both are named
                // rather than collapsed into "not found".
                Ok(false) => SlashReply {
                    lines: vec![format!(
                        "{request_id} was not ruled: either no decision by that id is in \
                         this store, or it already carries a ruling — the first one \
                         stands, because the session acted on it. `/gate recent` shows \
                         which."
                    )],
                    ok: false,
                },
                Err(e) => SlashReply {
                    lines: vec![e.to_string()],
                    ok: false,
                },
            }
        }
        // An open breaker is a fact in the session's running gate, not a row in the corpus, so
        // this door cannot answer it. `Sessions` routes the verb there before calling; the sentence
        // is what a caller that asked the corpus alone gets instead of silence.
        GateVerb::Reopen { .. } => SlashReply::refused(vec![
            "`/gate reopen` lifts a breaker in the session's running gate, not a ruling in the \
             corpus."
                .into(),
        ]),
    }
}

/// `/gate grant ID`, second half: the label is not the answer when the session is still here. The
/// row names the call refused without an answer, so the grant goes in for THAT call - same tool,
/// same arguments, once - and the session is told. `ruled` unchanged means the first ruling stands.
pub fn grant_and_tell(
    at: Option<&crate::config::StoreAt>,
    ruled: SlashReply,
    request_id: &str,
    tell: impl FnOnce(&str, String) -> bool,
) -> SlashReply {
    if !ruled.ok {
        return ruled;
    }
    let Some(at) = at else {
        return ruled;
    };
    let store = match at.open_existing() {
        Ok(s) => s,
        Err(e) => return SlashReply::refused(vec![e.to_string()]),
    };
    let row = match store.adjudication(request_id) {
        Ok(Some(row)) => row,
        // Labelled, and this file has no row to key a call by: the row may be another project's,
        // which is a fact about the sweep and not about the ruling.
        Ok(None) => return ruled,
        Err(e) => return SlashReply::refused(vec![e.to_string()]),
    };
    let arguments: serde_json::Value = match serde_json::from_str(&row.arguments_json) {
        Ok(v) => v,
        Err(e) => {
            return SlashReply::ok(vec![format!(
                "{request_id}: granted as a label only — the row's arguments could not be read \
                 back ({e}), so no call can be matched to it"
            )]);
        }
    };
    // Recorded before the telling, so a session woken by the telling finds the grant when its
    // gate is asked. A grant nothing uses closes with its own window.
    let keep = letibot_tools::late_grant::grant(
        &row.session_id,
        &row.tool,
        &arguments,
        request_id,
        letibot_tools::late_grant::now_ms(),
    );
    let text = late_grant_notice(&row, &keep);
    match tell(&row.session_id, text) {
        true => SlashReply::ok(vec![format!(
            "{request_id}: granted once for {}, and it was told",
            row.session_id
        )]),
        // The row keeps the label, which is the whole of what a session nobody holds can be
        // given: `/gate recent` still shows the decision the operator disagreed with.
        false => SlashReply::ok(vec![format!(
            "{request_id}: labelled only — session {} is not open here, so there was nobody to \
             tell and the label is all this reaches",
            row.session_id
        )]),
    }
}

/// What the session is told when the operator grants a call late. Three facts and no more: which
/// call, once, and that a variant is a new question - the model acts on this sentence without a
/// person to ask again.
pub fn late_grant_notice(
    row: &letibot_tokencore::store::StoredAdjudication,
    keep: &letibot_tools::late_grant::LateGrant,
) -> String {
    let refused = match row
        .verdict_by
        .as_deref()
        .is_some_and(|b| b.contains("timeout"))
        || row.verdict.as_deref() == Some("timeout")
    {
        true => "timed out",
        false => "was refused",
    };
    format!(
        "[gate] The operator granted your `{}` call, the row `{}` — the one that {refused}. That \
         exact call, same tool and same arguments, is allowed ONCE in this session, until it is \
         used or {} minutes pass. Run it again if you still want it; anything else is a new \
         question.",
        row.tool,
        row.request_id,
        keep.until_ms
            .saturating_sub(letibot_tools::late_grant::now_ms())
            / 60_000,
    )
}

/// The sweep's other half, for this verb's answer: the project files it could not read, named.
fn unreadable_line(files: &[String]) -> Vec<String> {
    match files.is_empty() {
        true => Vec::new(),
        false => vec![format!(
            "\n{} project file(s) could not be read, and nothing in them was counted: {}. \
             The corpus is one file per project, and a file that will not open is named \
             rather than read as empty.",
            files.len(),
            files.join(", ")
        )],
    }
}

#[cfg(test)]
mod the_verb_table_is_the_parser {
    use super::*;

    /// The six `/queue` sub-verbs are the daemon's, and the rest of `/queue` is the head's.
    #[test]
    fn the_queue_sub_verbs_are_the_persons_and_nothing_else() {
        assert_eq!(
            Slash::parse("queue restart s-1-sub-2"),
            Slash::Queue(QueueVerb::Restart {
                entry: "s-1-sub-2".into()
            })
        );
        assert_eq!(
            Slash::parse("queue approve s-1-sub-2"),
            Slash::Queue(QueueVerb::Approve {
                entry: "s-1-sub-2".into()
            })
        );
        assert_eq!(
            Slash::parse("queue rm s-1-sub-2"),
            Slash::Queue(QueueVerb::Rm {
                entry: "s-1-sub-2".into()
            })
        );
        // The person's own words, whole - and empty is a real value, not a missing one.
        assert_eq!(
            Slash::parse("queue veto s-1-sub-2 it lands nothing, put the work in a commit"),
            Slash::Queue(QueueVerb::Veto {
                entry: "s-1-sub-2".into(),
                why: "it lands nothing, put the work in a commit".into()
            })
        );
        assert_eq!(
            Slash::parse("queue veto s-1-sub-2"),
            Slash::Queue(QueueVerb::Veto {
                entry: "s-1-sub-2".into(),
                why: String::new()
            })
        );
        // `reset` and `clean` take an id or nothing, and nothing is the whole queue. Both
        // spellings are asserted
        assert_eq!(
            Slash::parse("queue reset"),
            Slash::Queue(QueueVerb::Reset { entry: None })
        );
        assert_eq!(
            Slash::parse("queue reset s-1-sub-2"),
            Slash::Queue(QueueVerb::Reset {
                entry: Some("s-1-sub-2".into())
            })
        );
        assert_eq!(
            Slash::parse("queue clean"),
            Slash::Queue(QueueVerb::Clean { entry: None })
        );
        assert_eq!(
            Slash::parse("queue clean s-1-sub-2"),
            Slash::Queue(QueueVerb::Clean {
                entry: Some("s-1-sub-2".into())
            })
        );
        // `regate`: nothing is the project's target in the session's repository; a word is a
        // target; a path first is another repository.
        assert_eq!(
            Slash::parse("queue regate"),
            Slash::Queue(QueueVerb::Regate {
                repository: None,
                target: None
            })
        );
        assert_eq!(
            Slash::parse("queue regate feat/memory-engine"),
            Slash::Queue(QueueVerb::Regate {
                repository: None,
                target: Some("feat/memory-engine".into())
            })
        );
        assert_eq!(
            Slash::parse("queue regate /home/x/pg-noop main"),
            Slash::Queue(QueueVerb::Regate {
                repository: Some("/home/x/pg-noop".into()),
                target: Some("main".into())
            })
        );
        // A sub-verb with no id is refused with the grammar, and so is one that is not a
        // sub-verb at all - each naming the thing it is about rather than a generic *not a verb*.
        for line in ["queue restart", "queue approve", "queue veto", "queue rm"] {
            match Slash::parse(line) {
                Slash::Help(why) => assert!(
                    why.contains("ENTRY-ID"),
                    "`/{line}` names the argument it is missing: {why}"
                ),
                other => panic!("`/{line}` is not a daemon act: {other:?}"),
            }
        }
        match Slash::parse("queue") {
            Slash::Help(why) => assert!(
                why.contains("merge-queue pane") && why.contains("approve"),
                "a bare `/queue` is the head's, and the refusal says so: {why}"
            ),
            other => panic!("a bare `/queue` is not a daemon act: {other:?}"),
        }
        match Slash::parse("queue stop x") {
            Slash::Help(why) => assert!(
                why.contains("approve ENTRY-ID") && why.contains("veto ENTRY-ID"),
                "an unknown sub-verb is refused with the sub-verbs that exist: {why}"
            ),
            other => panic!("`/queue stop x` is not a daemon act: {other:?}"),
        }
        // And the sweeps are named there too: a person who typed `stop` is one typo from `reset`
        // and the sentence that answers a wrong sub-verb is where they find the right one.
        match Slash::parse("queue stop x") {
            Slash::Help(why) => {
                assert!(why.contains("reset [ENTRY-ID]"), "{why}");
                assert!(why.contains("clean [ENTRY-ID]"), "{why}");
            }
            other => panic!("`/queue stop x` is not a daemon act: {other:?}"),
        }
    }

    /// A scope names where a `/queue` verb acts: nothing is the session's own repository, `all` is
    /// every one, a path is that one - and a scope with no verb is the head's pane, so the daemon
    /// refuses it with the grammar.
    #[test]
    fn a_queue_verb_takes_a_scope_first() {
        assert_eq!(
            Slash::parse("queue all clean"),
            Slash::QueueIn {
                scope: QueueScope::All,
                verb: QueueVerb::Clean { entry: None }
            }
        );
        assert_eq!(
            Slash::parse("queue /home/x/pg-noop approve r-1"),
            Slash::QueueIn {
                scope: QueueScope::Repo("/home/x/pg-noop".into()),
                verb: QueueVerb::Approve {
                    entry: "r-1".into()
                }
            }
        );
        assert_eq!(
            Slash::parse("queue all veto r-1 not this one"),
            Slash::QueueIn {
                scope: QueueScope::All,
                verb: QueueVerb::Veto {
                    entry: "r-1".into(),
                    why: "not this one".into()
                }
            }
        );
        assert!(matches!(Slash::parse("queue all"), Slash::Help(_)));
        assert!(matches!(
            Slash::parse("queue all all clean"),
            Slash::Help(_)
        ));
        // The path-first `regate` keeps its meaning.
        assert_eq!(
            Slash::parse("queue regate /home/x/pg-noop main"),
            Slash::Queue(QueueVerb::Regate {
                repository: Some("/home/x/pg-noop".into()),
                target: Some("main".into())
            })
        );
    }

    /// `/subagents` has three shapes and no others: the report, a number, and the config's back. A
    /// zero is refused at the parse, because a cap of zero is a spawn that queues for ever.
    #[test]
    fn subagents_reads_a_report_a_number_and_the_default() {
        assert_eq!(Slash::parse("subagents"), Slash::Subagents(CapWant::Report));
        assert_eq!(
            Slash::parse("subagents status"),
            Slash::Subagents(CapWant::Report)
        );
        assert_eq!(
            Slash::parse("subagents 3"),
            Slash::Subagents(CapWant::Set(3))
        );
        assert_eq!(
            Slash::parse("subagents default"),
            Slash::Subagents(CapWant::Default)
        );
        assert_eq!(
            Slash::parse("subagents clear"),
            Slash::Subagents(CapWant::Default)
        );
        for line in ["subagents 0", "subagents many"] {
            assert!(
                matches!(Slash::parse(line), Slash::Help(_)),
                "{line} is not a number of children: {:?}",
                Slash::parse(line)
            );
        }
    }

    /// Every arm's first word is in [`VERBS`], and every name there has an arm. The list is
    /// what a head offers and the `match` is what runs, and the failure mode of the two
    /// drifting apart is not a crash
    #[test]
    fn the_table_and_the_parser_agree() {
        let src = include_str!("slash.rs");
        // The `match words.first` block, by brace balance from `pub fn parse`.
        let start = src
            .find("    pub fn parse(line: &str) -> Slash {")
            .expect("the parser");
        let mut depth = 0usize;
        let mut end = start;
        for (i, c) in src[start..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        // The verb-deciding arms sit two braces deep: the fn, then the `match`.
        let mut arms: Vec<&str> = Vec::new();
        let mut d = 0i32;
        for line in src[start..end].split('\n') {
            let t = line.trim();
            if d == 2
                && let Some(rest) = t.strip_prefix("Some(\"")
                && let Some((name, _)) = rest.split_once('"')
            {
                arms.push(name);
            }
            d += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        }
        assert!(!arms.is_empty(), "no arms found — the parser moved");

        // Aliases collapsed to the spelling [`VERBS`] carries: the table is what a head OFFERS
        // and offering `/default` and `/default_model` beside `/default-model` teaches one verb
        // three times.
        fn canon(v: &str) -> &str {
            match v {
                "default" | "default_model" => "default-model",
                "model" => "models",
                "reconnect" => "retry",
                "supervised" => "supervise",
                other => other,
            }
        }
        for a in &arms {
            let c = canon(a);
            assert!(
                VERBS.contains(&c),
                "`/{a}` has an arm and is not in VERBS, so no head will ever offer it"
            );
        }
        for v in VERBS {
            assert!(
                arms.iter().any(|a| canon(a) == *v),
                "`/{v}` is offered and the parser has no arm for it — it would answer \
                 `is not a daemon verb` about a verb the head just completed"
            );
        }
    }

    #[test]
    fn effort_is_a_verb_that_reports_or_sets() {
        assert_eq!(Slash::parse("effort"), Slash::Effort(None));
        assert_eq!(
            Slash::parse("effort medium"),
            Slash::Effort(Some("medium".into()))
        );
    }

    /// `/prune` is one word, no arguments, and it lands on the session in front of you - the
    /// same shape `/clear` has, so anything after the verb is not part of it.
    #[test]
    fn prune_is_its_own_verb() {
        assert_eq!(Slash::parse("prune"), Slash::Prune);
        assert_eq!(Slash::parse("prune now"), Slash::Prune);
        assert_ne!(
            Slash::parse("pruned"),
            Slash::Prune,
            "a longer word is not the verb"
        );
    }

    #[test]
    fn fork_takes_a_message_number_or_a_row() {
        assert_eq!(Slash::parse("fork"), Slash::Fork(ForkPoint::List));
        assert_eq!(Slash::parse("fork 3"), Slash::Fork(ForkPoint::Message(3)));
        assert_eq!(
            Slash::parse("fork s-abc#t0.12"),
            Slash::Fork(ForkPoint::Row("s-abc#t0.12".into())),
            "a head names the row it drew, which no number can"
        );
        assert!(matches!(Slash::parse("fork 0"), Slash::Help(_)));
        assert!(matches!(Slash::parse("fork x"), Slash::Help(_)));
    }
}

/// `/gate grant` is the one ruling with something behind it besides the label: the row names a
/// call whose card nobody answered, and the session that asked is owed the answer. These drive
/// the whole of it against a real store, with the telling answered by a closure.
#[cfg(test)]
mod a_grant_reaches_the_session_it_was_made_for {
    use super::*;
    use letibot_tokencore::store::{NewAdjudication, Store};

    const ID: &str = "adj-s-late-slash-1-0001";
    /// The command the operator was watching: a message kept outside the workspace, then the
    /// commit and the tests that hung on this one card.
    const ARGS: &str = r#"{"command":"cat > /var/tmp/msg-tmuxsock.txt <<'EOF'\nhi\nEOF\ngit commit -am wip\ncargo test"}"#;

    fn rig(tag: &str, session: &str) -> (crate::config::StoreAt, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("letibot-late-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp dir");
        let path = dir.join("sessions.db");
        let store = Store::open(&path).expect("store");
        store
            .record_adjudication(&NewAdjudication {
                request_id: ID.into(),
                session_id: session.into(),
                turn_id: "t1".into(),
                action: "`bash` wants write access to `/var/tmp/msg-tmuxsock.txt`".into(),
                baseline: "a write outside the workspace".into(),
                tier: "may_approve".into(),
                trail_json: "{}".into(),
                tool: "bash".into(),
                arguments_json: ARGS.into(),
                mode: "supervised".into(),
                options_json: "[]".into(),
                verdict: Some("timeout".into()),
                verdict_by: Some("gate:timeout".into()),
                verdict_basis: Some("nobody answered within 300s".into()),
                effect: "refuse".into(),
                asked: true,
                ..Default::default()
            })
            .expect("a recorded decision");
        (crate::config::StoreAt::File(path), dir)
    }

    fn ruled(at: &crate::config::StoreAt) -> SlashReply {
        let reply = gate(
            Some(at),
            &GateVerb::Rule {
                request_id: ID.into(),
                kind: "granted",
                note: String::new(),
            },
        );
        assert!(reply.ok, "{:?}", reply.lines);
        reply
    }

    #[test]
    fn a_timed_out_call_gets_a_grant_keyed_to_that_exact_call_and_the_session_is_told() {
        let (at, dir) = rig("live", "s-late-slash-1");
        let reply = grant_and_tell(Some(&at), ruled(&at), ID, |session, text| {
            assert_eq!(session, "s-late-slash-1");
            assert!(text.contains("`bash`"), "which call: {text}");
            assert!(text.contains("timed out"), "why it was refused: {text}");
            assert!(text.contains("ONCE"), "what the grant is worth: {text}");
            assert!(
                text.contains("Run it again"),
                "what the model is to do next: {text}"
            );
            true
        });
        assert!(reply.ok);
        assert_eq!(
            reply.lines,
            ["adj-s-late-slash-1-0001: granted once for s-late-slash-1, and it was told"]
        );

        // The grant is keyed by the row's own call: this exact argument object, once.
        let args: serde_json::Value = serde_json::from_str(ARGS).expect("arguments");
        let now = letibot_tools::late_grant::now_ms();
        assert_eq!(
            letibot_tools::late_grant::take("s-late-slash-1", "bash", &args, now).map(|g| g.why),
            Some(ID.to_string())
        );
        assert_eq!(
            letibot_tools::late_grant::take("s-late-slash-1", "bash", &args, now),
            None,
            "one call's"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_variant_of_the_granted_call_is_a_new_question() {
        let (at, dir) = rig("variant", "s-late-slash-2");
        let _ = grant_and_tell(Some(&at), ruled(&at), ID, |_, _| true);
        let other =
            serde_json::json!({"command": "cat > /var/tmp/msg-tmuxsock.txt <<'EOF'\nbye\nEOF"});
        let now = letibot_tools::late_grant::now_ms();
        assert_eq!(
            letibot_tools::late_grant::take("s-late-slash-2", "bash", &other, now),
            None,
            "a different command is not the call the person answered"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_grant_on_a_row_of_a_closed_session_is_labelled_only_and_the_operator_is_told() {
        let (at, dir) = rig("gone", "s-late-slash-3");
        let reply = grant_and_tell(Some(&at), ruled(&at), ID, |_, _| false);
        assert!(reply.ok);
        let said = reply.lines.join("\n");
        assert!(said.contains("labelled only"), "{said}");
        assert!(said.contains("s-late-slash-3"), "which session: {said}");
        assert!(
            said.contains("not open here"),
            "why nobody was told: {said}"
        );
        // The label itself is on the row, which is all a session nobody holds can be given:
        // `/gate recent` still shows the decision the operator disagreed with.
        let store = at.open_existing().expect("store");
        let row = store.adjudication(ID).expect("read").expect("the row");
        assert_eq!(row.operator_kind.as_deref(), Some("granted"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_row_that_was_already_ruled_on_is_not_granted_a_second_time() {
        let (at, dir) = rig("ruled", "s-late-slash-4");
        // The first ruling stands, so the second answers with `/gate`'s own refusal and nothing
        // is told to anybody: a session told twice would retry a call already allowed.
        let _ = ruled(&at);
        let again = gate(
            Some(&at),
            &GateVerb::Rule {
                request_id: ID.into(),
                kind: "granted",
                note: String::new(),
            },
        );
        assert!(!again.ok, "the first ruling stands: {:?}", again.lines);
        let reply = grant_and_tell(Some(&at), again, ID, |_, _| {
            panic!("a row that was already ruled on tells nobody")
        });
        assert!(!reply.ok);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `/gate reopen`: the shape of the line, and the one seat the daemon hands a breaker to.
#[cfg(test)]
mod the_breaker_opens_for_the_seat_that_started_it {
    use super::*;
    use std::collections::BTreeMap;

    type Traces = BTreeMap<String, SessionTrace>;

    /// A stand-in for the store's two traces of who started a session: `id -> (starter, parent)`.
    fn traces(rows: &[(&str, Option<&str>, Option<&str>)]) -> Traces {
        rows.iter()
            .map(|(id, starter, parent)| {
                (
                    id.to_string(),
                    (starter.map(str::to_string), parent.map(str::to_string)),
                )
            })
            .collect()
    }

    /// The claim reads the store through one door, so a test hands it a map instead of a daemon.
    fn claim(rows: &Traces, session: &str, named: &str) -> Result<(), String> {
        reopen_claim(session, named, &|id: &str| -> SessionTrace {
            rows.get(id).cloned().unwrap_or((None, None))
        })
    }

    #[test]
    fn the_line_parses_with_the_seat_it_names_and_without_one() {
        assert_eq!(
            Slash::parse("gate reopen"),
            Slash::Gate(GateVerb::Reopen {
                seat: String::new()
            })
        );
        assert_eq!(
            Slash::parse("gate reopen lab2x1/cc-ab12"),
            Slash::Gate(GateVerb::Reopen {
                seat: "lab2x1/cc-ab12".into()
            })
        );
    }

    /// The seat that started the session is the one allowed to say "ask again" - by the row that
    /// names it as the starter, and by the parent edge alone when its own write has not landed.
    #[test]
    fn the_starting_seat_is_admitted_by_either_trace_the_store_keeps() {
        let written = traces(&[("s-one", Some("lab2x1/cc-ab12"), Some("cc-ab12"))]);
        assert!(
            claim(&written, "s-one", "lab2x1/cc-ab12").is_ok(),
            "the starter row"
        );
        // The same session a second before the bridge's write lands: only the parent edge is there,
        // and a seat refused for that lag is refused for a daemon's bookkeeping.
        let lagging = traces(&[("s-one", None, Some("cc-ab12"))]);
        assert!(
            claim(&lagging, "s-one", "lab2x1/cc-ab12").is_ok(),
            "the parent edge alone"
        );
    }

    /// A subagent records no starter of its own: its breaker is the seat that started its parent's
    /// to lift, which is what `leticode_breaker` promises a seat.
    #[test]
    fn a_childs_breaker_belongs_to_the_seat_that_started_its_parent() {
        let rows = traces(&[
            ("s-child", None, Some("s-parent")),
            ("s-parent", Some("lab2x1/cc-ab12"), Some("cc-ab12")),
        ]);
        assert!(claim(&rows, "s-child", "lab2x1/cc-ab12").is_ok());
        let err = claim(&rows, "s-child", "lab2x1/cc-other").expect_err("not this seat's breaker");
        assert!(
            err.contains("`lab2x1/cc-ab12`"),
            "who may, from above: {err}"
        );
    }

    /// Any other seat is refused, and the sentence names whose door it is and the operator's way.
    #[test]
    fn another_seat_is_refused_and_told_who_may() {
        let rows = traces(&[("s-one", Some("lab2x1/cc-ab12"), Some("cc-ab12"))]);
        let err =
            claim(&rows, "s-one", "lab2x1/cc-9999").expect_err("only the seat that started it");
        assert!(err.contains("`lab2x1/cc-ab12`"), "who may: {err}");
        assert!(err.contains("`lab2x1/cc-9999`"), "who asked: {err}");
        assert!(err.contains("/gate reopen"), "and the head's way: {err}");
    }

    /// The person at a head names nobody and needs no seat: their yes is its own authority.
    #[test]
    fn a_line_naming_nobody_is_the_operator_at_a_head() {
        let rows = traces(&[("s-one", Some("lab2x1/cc-ab12"), Some("cc-ab12"))]);
        assert!(claim(&rows, "s-one", "").is_ok());
        assert!(claim(&Traces::new(), "s-unknown", "").is_ok());
    }

    /// A session with no starter recorded anywhere above it is not a seat's to open from a line
    /// naming itself, and the refusal says that rather than naming a stranger.
    #[test]
    fn a_session_with_no_starter_recorded_says_that() {
        let rows = traces(&[
            ("s-child", None, Some("s-parent")),
            ("s-parent", None, None),
        ]);
        let err = claim(&rows, "s-child", "lab2x1/cc-ab12").expect_err("nothing here says who may");
        assert!(err.contains("no starter is recorded"), "{err}");
    }

    /// A parent edge that points back is the store's bug, not this call's loop: the walk ends and
    /// the caller is told nothing here says who may.
    #[test]
    fn a_cycle_in_the_parent_edge_ends_the_call() {
        let rows = traces(&[("s-a", None, Some("s-b")), ("s-b", None, Some("s-a"))]);
        let err = claim(&rows, "s-a", "lab2x1/cc-ab12").expect_err("the walk is bounded");
        assert!(err.contains("no starter is recorded"), "{err}");
    }
}
