//! The head frame format: ATTACH, RESYNC, snapshot, event envelope, `expected_seq`,
//! `client_request_id`. Plain serde types over one NDJSON codec, so a remote head is a
//! different transport, not a protocol. A stale `expected_seq` is rejected with both numbers.

use serde::{Deserialize, Serialize};

use crate::event::Envelope;
use crate::registry::{SessionBrief, SessionWiring};
use crate::scrub::ScrubReport;
use crate::view::Snapshot;

/// Bumped when a frame's meaning changes in a way the other side cannot parse: a new variant is a
/// deserialisation fault in the middle of a turn. The daemon accepts a differing head and says so,
/// translates for an older one (`compat::SINCE`), and refuses by name only below `OLDEST_HEAD`.
/// 100 is the board row's `priority` and `raised_by`; 101 is the seatless session listing.
pub const PROTOCOL_VERSION: u32 = 101;

/// The first version whose daemons read [`ClientFrame::SessionBriefs`] as a connection's first
/// frame and answer [`ServerFrame::SessionBriefs`] without seating a head. New variants on both
/// halves, so a reader that is answered with a closed socket asked an older daemon, which cannot
/// parse the frame at all: it says nothing and hangs up, and the reader falls back to attaching.
pub const SESSION_BRIEFS_SINCE: u32 = 101;

/// The first version whose daemons send `NoticeKind::Offer`: the line a round offered the model,
/// with its card in `facts`. A head below it is sent the line as the harness's own `User` row.
pub const OFFER_NOTICE_SINCE: u32 = 99;

/// The first version whose board rows may carry `priority` and `raised_by`: how much the row
/// matters (0 urgent .. 3 low, absent means normal) and the SEAT that raised it on a board that is
/// not its own. Additive on both halves and left out of the bytes when unset, so a plain row is
/// exactly the bytes a head below this already parses. The number moves because a row that DOES
/// carry them is a row whose bytes changed, and a head below it draws that row with the ordering
/// and the raiser missing.
pub const TODO_PRIORITY_SINCE: u32 = 100;

/// The first version whose daemons push [`ServerFrame::RoomChatMarkMoved`]: a pin or a reaction
/// that moved on a line the operator's room view draws, applied in place instead of waiting for
/// the next poll. Additive: a head below it is sent no push (the pump drops it) and reads a
/// room's marks with the room's own `marks` request.
pub const ROOM_MARKS_SINCE: u32 = 98;

/// The first version whose daemons answer [`ClientFrame::GetSelection`] and
/// [`ClientFrame::SetSelection`], and whose heads read [`ServerFrame::Selection`]: the selection
/// every head of a session shares. New variants on both halves, so neither side sends one to a
/// peer below it.
pub const SELECTION_SINCE: u32 = 96;

/// The first version whose rows may name a picture by blob id instead of carrying it: a tool
/// result's `Media` with `blob` set and `data_ref` empty, a prompt part whose `data_ref` is
/// `blob:<id>`, and a tool result's `blobs`. A head below it is sent the bytes inline from the
/// store (`compat`), or the picture's summary line when they are not here.
pub const BLOB_MEDIA_SINCE: u32 = 97;

/// The first version whose daemons read [`ClientFrame::HeadVisibility`]: a head's own word about
/// whether a person is LOOKING at it, which is what decides the queue a session's model requests
/// join. Additive: a head older than it sends nothing, and the daemon falls back to what it
/// believed before - a terminal's head counts as looked at while it is attached, which is the rule
/// every build up to this one ran by. Nothing is translated for an older head: it never sends the
/// frame, and the daemon sends nothing back.
pub const HEAD_VISIBILITY_SINCE: u32 = 95;

/// The first version whose snapshots carry [`Snapshot::open_secrets`]: the value asks (a `sudo`
/// password, an `ssh` passphrase, a `letibot-secret` by name) open right now, so a head that
/// attaches after one was raised can dock its card. Additive and `serde(default)`: an older head
/// ignores the field and draws no card.
pub const OPEN_SECRETS_SINCE: u32 = 92;

/// The first version whose daemons read [`ClientFrame::ReseatSession`]'s `at_compaction`: a head
/// choosing to re-seat at the next compaction rather than now. Additive and `serde(default)`, so
/// an older daemon parses the frame as a re-seat now.
pub const RESEAT_AT_COMPACTION_SINCE: u32 = 91;

/// The first version whose heads read [`crate::event::SessionEvent::DoorQueue`]: the door said how
/// many requests it is holding for a slot, which is the difference between a self-hosted model
/// that is busy and one that has stopped answering. A whole variant like the wait it enriches, so
/// a head older than it is sent none and draws the wait row as it drew it before.
pub const DOOR_QUEUE_SINCE: u32 = 90;

/// The first version whose heads read [`crate::event::SessionEvent::FirstByte`]: the prompt is out
/// on a door and nothing has come back, with the facts a reader needs to tell a cold prefill from
/// a hang. A whole variant, so a head older than it cannot parse the frame; it skips the frame and
/// draws the turn's own words (`Responding`), exactly as it did before, which is why there is
/// nothing to translate.
pub const FIRST_BYTE_SINCE: u32 = 89;

/// The first version whose daemons answer [`ClientFrame::ListQueuedPrompts`] and read
/// [`ClientFrame::WithdrawPrompt`]: the queue routes' door. An older daemon fails either frame
/// and answers `Bye`, so a head asks only of one at this version or past.
pub const QUEUE_READ_SINCE: u32 = 93;

/// The first version whose daemons read [`ClientFrame::ModeConfirm`]'s `seat`: who is asking. A
/// daemon below it parses the frame and drops the field in silence, which costs the asker nothing
/// but its restore - the head confirm still runs - so a head sends it to either and needs no
/// negotiation of its own.
pub const MODE_CONFIRM_SEAT_SINCE: u32 = 88;

/// The first version whose daemons read [`ClientFrame::ModeWithdraw`]: an asker taking back the
/// confirmation it asked for once it stops waiting. A daemon below it fails the frame and answers
/// `Bye`, which ends the connection the asker was holding, so a head sends it only to a daemon at
/// this version or past; below, the ask stays open until somebody answers it.
pub const MODE_WITHDRAW_SINCE: u32 = 87;

/// The first version whose heads read [`crate::SessionEvent::TurnEnded`]. An older head is sent
/// none, and gets the prompt's end as a `TurnFinished` with `ends_turn` instead.
pub const TURN_ENDED_SINCE: u32 = 76;

/// The first version whose daemons read [`ClientFrame::Prompt`]'s `from`. It arrived under 74
/// without a bump, so a 74 daemon may still store a peer's line as the operator's.
pub const PROMPT_FROM_SINCE: u32 = 74;

/// The first version whose daemons read [`ClientFrame::DriverTodos`]: a daemon below it fails the
/// frame and answers `Bye`, which ends the connection a package's head was holding.
pub const DRIVER_TODOS_SINCE: u32 = 77;

/// The first version whose daemons read `Prompt.delivery`: before it, a queued prompt steers. It
/// arrived under 76 without a bump, so a head asks for [`FEATURE_QUEUE_PROMPT`] and queues only
/// when the daemon echoed it in [`ServerFrame::Features`].
pub const QUEUE_PROMPT_SINCE: u32 = 79;

/// The first version whose daemons read [`ClientFrame::PollUsage`]. A head sends it only to a
/// daemon that echoed [`FEATURE_USAGE_POLL`].
pub const USAGE_POLL_SINCE: u32 = 80;

/// The first version whose daemons admit the `chat` head kind in `peer::Role::of`. An older
/// daemon reads `chat` as `Role::Peer` and signs the person's words as a peer's, so a head that
/// types as a person sends nothing to a daemon below this, and says why instead.
pub const CHAT_HEAD_SINCE: u32 = 94;

/// The first version whose daemons read [`ClientFrame::Search`] and answer
/// [`ServerFrame::Searched`]. A head only ever RECEIVES the answer to its own ask, so nothing here
/// needs translating for an older head: an older head cannot ask.
pub const SEARCH_SINCE: u32 = 81;

/// The first version whose [`crate::SessionEvent::CompactionProgress`] carries a `tail`: the end of
/// what a summary turn has written, which is what the status row's `written` counter opens. It is
/// additive and `serde(default)`, so a head older than it parses the event and drops the field -
/// there is nothing to translate, and the row is here because a bump is never free.
pub const SUMMARY_TAIL_SINCE: u32 = 82;

/// The first version whose [`crate::SessionEvent::CompactionProgress`] carries `progress`: the
/// server's own prefill frame, whose `total` a head's bar divides by where it divided by the
/// ledger's `prompt_tokens`. Additive and `serde(default)`, so an older head parses the event.
pub const COMPACTION_PREFILL_SINCE: u32 = 83;

/// The first version whose heads read [`crate::SessionEvent::OperatorShellStarted`]: the daemon's
/// word that the operator's own `!` command is running, with the job a promote moves. A head older
/// than it skips the frame and draws the line `queued`, as it drew it before.
pub const OPERATOR_SHELL_STARTED_SINCE: u32 = 84;

/// The first version whose [`crate::SessionEvent::CompactionProgress`] carries `model_prompt`: the
/// half's prompt in the MODEL's tokens, and whether the provider reported it or the daemon scaled
/// the ledger to get it. Additive and `serde(default)`, so an older head parses the event - and a
/// newer head reading an older daemon's frame shows the ledger's count with ITS unit named, because
/// a bare `tok` on that figure is the other unit's name and 3x the size on a door with another
/// tokenizer.
pub const FOLD_PROMPT_SIZE_SINCE: u32 = 85;

/// The first version whose daemons read [`ClientFrame::InterruptShell`]: a head's Esc on the
/// operator's own `!` run, which the daemon answers with the interrupt character on the run's
/// terminal and SIGINT to its processes. A daemon below it fails the frame and ends the
/// connection, so a head sends it only to a daemon at or past this number; below, `/job kill`
/// is the way.
pub const OPERATOR_SHELL_INTERRUPT_SINCE: u32 = 86;

/// The names an operator may run through the head-run door: read-only and bounded, which admits
/// `web_fetch` and not a tool that writes.
pub const HEAD_RUN_TOOLS: [&str; 3] = ["web_search", "web_fetch", "read"];

/// The `key` [`HEAD_RUN_TOOLS`] travels under. Named here so the daemon that publishes the
/// row and the head that reads it cannot spell it two ways.
pub const HEAD_RUN_TOOLS_KEY: &str = "head-run.tools";

/// The verbs the DAEMON answers, published as a settings row because the namespace has two
/// owners: the head offers its own, and asks the daemon for the rest.
pub const DAEMON_VERBS_KEY: &str = "daemon.verbs";

/// The project's and the user's Markdown command files, published so a head completes and lists
/// them: `value` is the names comma-joined, and `choices[i]` is the description of the i-th name.
pub const DAEMON_COMMANDS_KEY: &str = "daemon.commands";

/// The `model` row's key, and the code the registry publishes when that row MOVES: the rows
/// answer a request, so a head that did not make the switch would otherwise keep the old name.
pub const MODEL_KEY: &str = "model";
/// The permission mode of the engine that runs the turns, when that is not letibot's own: what a
/// card the engine raises is decided under. Absent for a letibot-engine session.
pub const ENGINE_MODE_KEY: &str = "engine.mode";
/// Which engine runs the turns: `letibot`, `claude` or `codex`. Only `letibot` answers through a
/// door this box may have to reach; another engine is its own login, with nothing to probe.
pub const ENGINE_KEY: &str = "engine";
pub const MODEL_SET: &str = "model_set";

/// Which providers this box holds a key for, so a model picker greens only rows that can be
/// taken. Only the daemon can answer: the key may be in a file the head never reads.
pub const MODEL_KEYS_KEY: &str = "models.keys";

/// The picker rows that need no credential at all: `local` and every local model declared in
/// `providers.toml`. A second row rather than widening the first.
pub const MODEL_KEYLESS_KEY: &str = "models.keyless";

/// The doors the operator hosts (`hosting = "self"`), comma-joined: a picker groups their rows
/// with the keyless ones as self-hosted. A door with a key can still be one of ours.
pub const MODEL_SELF_KEY: &str = "models.self";

/// The self-hosted doors whose server does not accept a connection now, comma-joined. Their rows
/// are still listed, marked unavailable, so a down box reads as down and not as missing.
pub const MODEL_DOWN_KEY: &str = "models.down";

/// One line of facts per [`MODEL_KEY`] choice, in the same order: the window and the price this
/// box's catalogue carries for it. A second row, like the one above, because the `model` row's
/// `choices` have to stay typeable and these are not things a person types.
pub const MODEL_FACTS_KEY: &str = "models.facts";

/// One label per [`MODEL_KEY`] choice, in the same order, empty where the choice is its own label:
/// `Claude Code · opus5.5` for a `claude/opus5.5` row. A picker draws it in place of the name and
/// switches by the name; absent on a daemon older than the row.
pub const MODEL_LABELS_KEY: &str = "models.labels";

/// What a person reads for the Claude Code engine.
pub const CLAUDE_CODE: &str = "Claude Code";

/// What a person reads for the Codex engine.
pub const CODEX: &str = "Codex";

/// A model's spelling as a person reads it: `claude/opus5.5#<session>` is `Claude Code · opus5.5`,
/// `codex/gpt-5.3-codex#<thread>` is `Codex · gpt-5.3-codex`, and any other door's is itself.
/// `claude/claude-…` with no session is the metered API's.
pub fn model_shown(spelling: &str) -> String {
    let (word, session) = match spelling.split_once('#') {
        Some((w, _)) => (w, true),
        None => (spelling, false),
    };
    match word.split_once('/') {
        None if word == "claude" => CLAUDE_CODE.to_string(),
        None if word == "codex" => CODEX.to_string(),
        Some(("claude", m)) if session || !m.starts_with("claude-") => {
            format!("{CLAUDE_CODE} · {m}")
        }
        Some(("codex", m)) => format!("{CODEX} · {m}"),
        _ => spelling.to_string(),
    }
}

/// A Claude Code or Codex spelling without the session or thread it resumes, which is the word
/// a picker lists; any other door's spelling is itself.
pub fn model_word(spelling: &str) -> &str {
    match spelling.split_once('#') {
        Some((w, _)) if w == "claude" || w.starts_with("claude/") => w,
        Some((w, _)) if w == "codex" || w.starts_with("codex/") => w,
        _ => spelling,
    }
}

/// One `<door> <catalogue>` per preset: two doors that serve one catalogue (`deepseek` and
/// `deepseek-anthropic`) carry the same models, and a card that drew both would list each of them
/// twice. Space-separated, one choice each, in the preset table's own order.
pub const MODEL_DOORS_KEY: &str = "models.doors";

/// The session's plan usage from its preset's usage endpoint, `5h 44% · resets 07:07` in the
/// daemon's local time; `choices[0]` is the door it was read for, `[1]` the thresholds reached,
/// `[2]` the read time in Unix millis and `[3]` the poll period in millis. The value carries the
/// age as of the publish. Absent until a first reading.
pub const MODEL_USAGE_KEY: &str = "models.usage";

/// One `<door> <level> <words>` choice per door the daemon knows anything of: its newest usage
/// reading, `limited until 21:00`, or `no balance (1113) - will refuse`, written in the daemon's
/// local time with the reading's age when stale. `level` is thresholds reached, as for
/// [`MODEL_USAGE_KEY`]. Built when the rows are read, so a picker's `Settings` gets it fresh.
pub const MODEL_LIMITS_KEY: &str = "models.limits";

/// One `<door> <level> <words>` choice per door this daemon can name, for a door whose price moves
/// with the hour: `deepseek 1 PEAK until 18:30`, `deepseek 0 off-peak -50% until 02:30`, or
/// `glm 3 flat` for one that publishes no windows. `level` is `1` for the expensive window (a
/// warning), `2` for a record this tree will not trust, `0` for a discounted window and `3` for
/// `flat` - the same shape and the same register as [`MODEL_LIMITS_KEY`], because a head paints
/// both the same way, with `3` the one state a card says once per door rather than beside every
/// model. The hours are the provider's published pricing, dated; the instant is this box's time.
pub const MODEL_PRICE_KEY: &str = "models.price";

/// The switch names the store's sessions were last moved to, newest activity first, comma-joined
/// and at most five: what the card draws above the providers. Only the daemon can read it.
pub const MODEL_RECENT_KEY: &str = "models.recent";

/// The switch waiting for its moment while a turn is in flight: the value is the target, in
/// `model`'s spelling, and `choices[0]` is when it takes - `turn-end`, `next-round` or `now`.
/// Absent with nothing pending; a head re-reads this and never parses the warning's sentence.
pub const MODELS_PENDING_KEY: &str = "models.pending";

/// What THIS session's subagents run on: the value is the model in `/models`' spelling, or the word
/// `inherit` when the session has chosen none and the tree's `[subagents] model` decides, and
/// `source` says which. A row of this session's own, like `models.pending`, because the choice is
/// the session's and not the box's - `/default-model` is the other scope and a head draws both.
pub const SUBAGENT_MODEL_KEY: &str = "subagents.model";

/// The settings row `/remote-control` writes: `on` or `off` for this session's exposure to the
/// head API (LibreChat). A row rather than a wire variant, because it is a setting a head draws
/// and the rows are already pushed to every head when one moves.
pub const REMOTE_CONTROL_KEY: &str = "remote_control";

/// The settings row `/priority` writes: the operator's own word about which queue this session's
/// model requests join - `interactive`, `background`, or `auto` for the rule (a head that says a
/// person is looking, or one that said it within the grace). A row rather than a wire variant for
/// `remote_control`'s reason: a head draws it, and the rows are pushed to every head when one
/// moves. Absent is `auto`, which is what a daemon older than the verb answers.
pub const PRIORITY_KEY: &str = "priority";

/// The settings row that says what this session's NEXT model request claims - `interactive` or
/// `batch` - which under `auto` is the reading of who is looking, not the setting. A head draws one
/// and answers with the other: `/priority auto` with a focused terminal is a session that goes
/// first, and a person asking "what is this session doing" wants the fact, not the rule.
pub const PRIORITY_EFFECTIVE_KEY: &str = "priority.effective";

/// How many subagents THIS session's tree runs at once, as the number in force: the value is the
/// count, and `source` says whether it is this session's `/subagents` or the config's own. A row of
/// the session's own like [`SUBAGENT_MODEL_KEY`], because the cap is the session's rather than the
/// box's - `[subagents] daemon_max_running` is the other scope and no verb here moves it.
pub const SUBAGENT_CAP_KEY: &str = "subagents.max_running";

/// The window this session's wall is judged against, in the units the header's count is in - the
/// provider's own on a metered door, the ledger's on a local one. The head draws the context size
/// AGAINST it, and cannot derive it: `--context-window`, a provider block's `window` and a `/props`
/// answer are all the daemon's to read.
pub const CONTEXT_WINDOW_KEY: &str = "context.window";

/// The count at which the header's context size turns: the window less the reserve every round is
/// decided by (`Config::round_reserve`). The number and the compaction read ONE arithmetic, so the
/// screen cannot warn about a wall the daemon would not act on.
pub const CONTEXT_MARK_KEY: &str = "context.mark";

/// Whether the context count the header shows is an estimate rather than a measured count:
/// `yes` when the ledger counts bytes with no vocabulary loaded or no round has measured the
/// answering model yet, `no` when a round or the provider measured it. A head marks the meter
/// as estimated while this says `yes`.
pub const CONTEXT_ESTIMATED_KEY: &str = "context.estimated";

/// One door-tool as the daemon describes it to a head: which field a bare line goes into, and
/// what that field is, so a head can turn `/web_search` into a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadRunTool {
    /// The name the door takes. This spelling and no other: a head offers `/web_search`
    /// because the daemon said `web_search`.
    pub name: String,
    /// Where a bare line goes (`query`, `url`, `path`). Empty when the tool has no single
    /// obvious field, which is the case where the head must ask for JSON.
    pub field: String,
    /// What that field is: `path`, `url` or `text`. Drives the head's Tab, so a `path`
    /// completes filenames because the daemon said so and not because the head knows what
    /// `read` does. Empty when [`Self::field`] is.
    pub kind: String,
    /// The fields that have defaults, as the model would receive them: a head filling a bare
    /// line must send the same object a model's call would, or the same tool answers two
    /// different questions depending on who asked.
    #[serde(default)]
    pub defaults: std::collections::BTreeMap<String, String>,
    /// Why there is no bare form, when there is none: the head says it in the sentence that
    /// refuses rather than leaving the operator to guess. Empty when [`Self::field`] is set.
    #[serde(default)]
    pub why_json: String,
}

/// The three kinds [`HeadRunTool::kind`] can take, and the vocabulary is closed on purpose: a
/// head branches on it, so a fourth value means a head rebuilt.
pub const HEAD_RUN_KIND_PATH: &str = "path";
pub const HEAD_RUN_KIND_URL: &str = "url";
pub const HEAD_RUN_KIND_TEXT: &str = "text";

/// The verb a person types for a door tool: hyphens and no shift. The wire keeps the tool's own
/// underscored name, and the mapping between them is textual.
pub fn head_run_verb(tool: &str) -> String {
    tool.replace('_', "-")
}

/// The tool a typed verb names, or `None`. Accepts both spellings and folds case: an
/// operator who types what the daemon calls it should not be told they are wrong, and a
/// slash verb is typed by a hand.
pub fn head_run_tool<'a>(typed: &str, list: &'a [&'a str]) -> Option<&'a str> {
    let want = typed.trim().replace('_', "-").to_ascii_lowercase();
    list.iter()
        .copied()
        .find(|t| head_run_verb(t).to_ascii_lowercase() == want)
}

/// The command a `!` line carries, or `None` when it carries nothing: a submitted line starting
/// with `!` is the operator's own shell command.
pub fn operator_shell_command(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('!')?;
    let cmd = rest.trim();
    (!cmd.is_empty()).then_some(cmd)
}

/// The sentence to show when a `!` line is more than one line, or `None` when it may be parsed:
/// the composer is one line, so a paste is refused with a reason rather than run.
pub fn operator_line_refusal(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    if !first.trim_start().starts_with('!') {
        return None;
    }
    let rest = lines.count();
    (rest > 0).then(|| {
        format!(
            "that is {} lines and its first one starts with `!`, so running it would run every \
             line of the pasted block as its own shell command. Nothing was run. A `!` line is \
             ONE line: send the command on its own.",
            rest + 1
        )
    })
}

#[cfg(test)]
mod operator_line_tests {
    use super::{operator_line_refusal, operator_shell_command};

    /// A pasted block is not a command. The parse says yes (correctly, which is why a check
    /// sits in front of it) and the refusal is what stops five lines of a copied notice from
    /// becoming five shell commands.
    #[test]
    fn a_pasted_block_that_starts_with_a_bang_is_refused_and_nothing_runs() {
        let notice = "! sudo apt install mc\nusage: sudo …\nit.\nso\n/proc";
        // The parse still says it is a `!` line - which is why the refusal has to exist.
        assert!(
            operator_shell_command(notice).is_some(),
            "the parse is right: this IS a `!` line"
        );
        let why = operator_line_refusal(notice).expect("a 5-line block must be refused");
        assert!(why.contains("5 lines"), "{why}");
        assert!(why.contains("Nothing was run"), "{why}");
        assert!(why.contains("ONE line"), "{why}");
    }

    /// One line is a command, and every ordinary paste is a prompt: neither is touched.
    #[test]
    fn one_line_and_prompt_pastes_pass_through() {
        assert_eq!(operator_line_refusal("! sudo apt install mc"), None);
        assert_eq!(operator_line_refusal("!ls"), None);
        assert_eq!(operator_line_refusal("!term mc"), None);
        // A pasted stack trace, a pasted diff, a pasted paragraph: all prompts.
        assert_eq!(
            operator_line_refusal("thread 'main' panicked\nat src/main.rs:12\nnote: run with"),
            None
        );
        assert_eq!(operator_line_refusal("explain this:\n    fn f() {}"), None);
        // A `!` that is not the first character of the line is not a `!` line at all.
        assert_eq!(operator_line_refusal("look at `!send`\nand this"), None);
    }
}

/// The command a `!term` line carries, or `None` when it is not one. Beside
/// [`operator_shell_command`] so the composer and the daemon share one parse.
pub fn term_command(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("!term")?;
    // A word boundary, not a prefix: the character after the verb must be whitespace or the
    // end of the line, or this is not the verb at all.
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim())
}

/// What a `!term` line asks for: attach to the session's pane, end one, or run a line in a new
/// one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermLine<'a> {
    /// The verb with nothing after it, or a pane's number: the pane this session already has.
    Attach(Option<u32>),
    /// The verb with `close` after it, and optionally a number: end that pane.
    Close(Option<u32>),
    /// The verb with a command: run it in a new pane.
    Run(&'a str),
}

/// The three readings of a `!term` line - see [`TermLine`]. `None` for a line that is not the
/// verb at all, so a caller can tell *not this verb* from *this verb, and what it asks for*.
pub fn term_line(line: &str) -> Option<TermLine<'_>> {
    let command = term_command(line)?;
    Some(match command {
        // The bare verb is an attach and never a request for the operator's `$SHELL` -
        // `term_command`'s own docs say why. An operator who wants their shell types
        // `!term bash`.
        "" => TermLine::Attach(None),
        "close" => TermLine::Close(None),
        n if pane_number(n).is_some() => TermLine::Attach(pane_number(n)),
        command => match command
            .strip_prefix("close ")
            .and_then(|n| pane_number(n.trim()))
        {
            Some(n) => TermLine::Close(Some(n)),
            None => TermLine::Run(command),
        },
    })
}

/// A pane's number as a person types it: digits and nothing else, and not zero.
fn pane_number(word: &str) -> Option<u32> {
    if word.is_empty() || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    word.parse().ok().filter(|n| *n > 0)
}

/// The line a `!send` line carries, or `None` when it is not one. Beside [`term_command`] for the
/// same reason: one parse, so the composer and the daemon agree.
pub fn send_line(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("!send")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim())
}

/// How a daemon's protocol version compares with this build's, as the one sentence a head says,
/// and `None` when they are the same: a silent skew looks like a bug in the other half.
pub fn protocol_skew(daemon: u32, head: u32) -> Option<String> {
    if daemon == head {
        return None;
    }
    Some(if daemon > head {
        format!(
            "this daemon speaks protocol {daemon} and this head speaks {head}: the daemon \
             is from a NEWER build. Frames it sends that this build does not know are \
             reported as they arrive, counted on /status, and skipped — the connection \
             stays up and the rest of the stream is unaffected. Restarting the daemon so \
             both halves are the same build is the way to stop seeing them."
        )
    } else {
        format!(
            "this daemon speaks protocol {daemon} and this head speaks {head}: the daemon \
             is from an OLDER build. Everything this head reads is fine; what is not safe \
             is what it sends — a command the daemon has never heard of fails its reader, \
             and it answers by saying goodbye and closing the socket. The session can end \
             on the next command the two do not share. Restarting the daemon is the way to \
             make them the same build."
        )
    })
}

/// Which half of the oracle's exchange a head is asking for: a head draws a decision card and may
/// want the bytes that justified it, but not the whole brief.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    /// The bytes the oracle was shown (`adjudication.shown`).
    Brief,
    /// The bytes it answered with (`adjudication.oracle_reply`).
    Reply,
}

/// One setting, as the daemon resolved it for this session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingRow {
    /// `mode`, `oracle.budget`, `spill`, ... - the flag's own name where there is
    /// one, so an operator can find it in `harnessd --help`.
    pub key: String,
    /// The value, rendered. A path is a path, a duration is `2.5s`, a list is
    /// comma-joined; a secret is never here.
    pub value: String,
    /// Where it came from: `flag`, `default`, `project store`, `permission.json`,
    /// `providers.toml`, `store` (a resumed session's own row) - or empty when
    /// the daemon does not track it, which is said rather than guessed.
    pub source: String,
    /// Whether this can change in the running session, and by what: the slash
    /// verb (`/mode NAME`, `/supervise on|off`), or empty for a setting that
    /// takes a restart.
    pub editable: String,
    /// The values this setting can take, from whoever owns them. Empty for a setting with no
    /// closed set. A list of what a thing may be belongs with the thing: a copy at the other
    /// end drifts, and the pane then cannot reach a value the daemon already stands at.
    #[serde(default)]
    pub choices: Vec<String>,
    /// The door's tools, described: populated on the one row whose key is [`HEAD_RUN_TOOLS_KEY`] and
    /// empty everywhere else. A typed field rather than a JSON blob.
    #[serde(default)]
    pub tools: Vec<HeadRunTool>,
}

/// A `Caps.features` string: this head can render a question with model-provided options, let a
/// person attach a note to a choice, and let them type their own.
pub const FEATURE_QUESTION_ANSWERS: &str = "question_answers_v1";

/// A `Caps.features` string: this head can send a prompt on the queue lane. A daemon that did not
/// echo it in [`ServerFrame::Features`] steers every prompt, so the head must not promise a queue.
pub const FEATURE_QUEUE_PROMPT: &str = "queue_prompt_v1";

/// A `Caps.features` string: this head sends [`ClientFrame::PollUsage`] when its model picker
/// opens. A daemon that did not echo it has no such frame.
pub const FEATURE_USAGE_POLL: &str = "usage_poll_v1";

/// A `Caps.features` string: a steered prompt that arrives before the round's first output cuts the
/// request and is asked with it. A daemon that did not echo it holds the line for the next step
/// boundary, so the head must keep saying `queued`.
pub const FEATURE_PREFILL_STEER: &str = "prefill_steer_v1";

/// A `Caps.features` string a chat head declares when the person it relays holds an owner's
/// token. A chat head's always-allow glob without it may narrow the rule derived from the call and
/// never widen it. It is a claim the daemon reads, never one it echoes.
pub const FEATURE_OWNER_TOKEN: &str = "owner_token_v1";

/// The features this build's daemon understands, and therefore the only ones it echoes. A feature
/// is a name two builds agree on, which is why the list is here and not read from a head.
pub const DAEMON_FEATURES: [&str; 3] = [
    FEATURE_QUEUE_PROMPT,
    FEATURE_USAGE_POLL,
    FEATURE_PREFILL_STEER,
];

/// The subset of a head's declared features this daemon accepted.
pub fn accepted_features(asked: &[String]) -> Vec<String> {
    let mut out: Vec<String> = asked
        .iter()
        .filter(|f| DAEMON_FEATURES.contains(&f.as_str()))
        .cloned()
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What a head can do and what it wants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caps {
    /// How many events the daemon will buffer for this head before demoting it to
    /// resync. The head asks, the daemon clamps. A head that renders slowly can ask
    /// for a bigger queue instead of resyncing constantly.
    pub queue: usize,
    /// Whether this head is willing to answer decisions. A read-only head must say so, or a
    /// question routed to it waits for its deadline and then times out - which is a real
    /// answer given for a fake reason.
    pub can_decide: bool,
    /// Free-form feature names, for forward compatibility.
    #[serde(default)]
    pub features: Vec<String>,
    /// This head draws a row from its own `TranscriptAppended`, so a body that rode one need
    /// not be sent again as `TranscriptContent`. Absent is a head built before the field: it reads
    /// nothing off an announcement, and the daemon keeps sending it the second event.
    #[serde(default)]
    pub row_bodies: bool,
}

impl Caps {
    /// The caps of a head that draws rows: the defaults, plus reading a body off its announcement
    /// and the queue lane, which a daemon accepts only if it echoes it back in
    /// [`ServerFrame::Features`].
    pub fn drawing_rows() -> Caps {
        Caps {
            row_bodies: true,
            features: vec![
                FEATURE_QUEUE_PROMPT.to_string(),
                FEATURE_USAGE_POLL.to_string(),
                FEATURE_PREFILL_STEER.to_string(),
            ],
            ..Caps::default()
        }
    }
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            queue: 1024,
            can_decide: true,
            features: Vec::new(),
            row_bodies: false,
        }
    }
}

/// One background job as the DAEMON sees it: the daemon decides which jobs are listed, what the
/// command reads as, and what the state word is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobEntry {
    /// `j12`, the handle `job_output` and `/job ID` take.
    pub id: String,
    /// One line, already shortened by the daemon. Never empty: the daemon has the
    /// process table, so there is no "not in this head's window" case here.
    pub command: String,
    /// The name the caller gave this job, or empty when nobody said one. `j57` is a counter, so the
    /// name is what makes a row ring a bell.
    #[serde(default)]
    pub slug: String,
    /// Which of this session's RUNNING children holds the job, spelled the way the parent calls it
    /// by — its slug, else its id. Empty is the session's own job, which is every row a daemon
    /// built before child rows existed: an old head reads such a row as its own, and that is what
    /// it was.
    ///
    /// The tag is for reading. A child's handle named to `job_output` or `job_kill` is resolved in
    /// the CALLER's own table, so the parent cannot act on a row it can see.
    #[serde(default)]
    pub child: String,
    /// `asked`, `promoted`, `promoted by NAME`.
    pub how: String,
    /// The process's own word - `exited 0`, `killed by job_kill`, `running`.
    /// Deliberately not "ok"/"error": a non-zero exit is the command's answer.
    pub state: String,
    pub running: bool,
    /// Whether anything was ever executed for this job: a job that never ran has no duration,
    /// and a row that claimed one denied it in the same line.
    #[serde(default)]
    pub never_ran: bool,
    /// Where this job's output goes when it does not go to its window: the daemon decides, and a head
    /// shows the path rather than pretending the window is empty.
    #[serde(default)]
    pub redirect: Option<String>,
    pub produced: u64,
    /// What the job's cgroup holds right now, in the daemon's words: `75 processes, 17.0 GiB now of
    /// a 32.0 GiB cap, 591 OOM kills`. Empty for an older daemon, for a host with no cgroup, and for
    /// a job whose scope is gone. It is the answer `ps` cannot give a seat in another PID namespace,
    /// so a caller reading this never has to guess whether a job is alive.
    #[serde(default)]
    pub cgroup: String,
    pub elapsed_ms: u64,
}

/// One monitor as the daemon's table has it: a watch the model armed, live or ended, so a head
/// can show what is watching.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorEntry {
    /// The model's name for it, which `monitor`'s `renew` and `retire` take.
    pub name: String,
    /// What it watches, in the daemon's words (`Watch::describe`).
    pub watching: String,
    /// Which scope reaps it.
    pub owner: String,
    /// Who armed it: `turn 12`.
    pub declared_by: String,
    /// Which of this session's RUNNING children armed it — slug, else id. Empty is the session's
    /// own. See [`JobEntry::child`].
    #[serde(default)]
    pub child: String,
    /// Continuous rather than one-shot.
    pub repeat: bool,
    /// Still watching; an ended one carries `ended`.
    pub live: bool,
    /// When its time runs out, unix milliseconds; `0` for an ended one.
    pub ends_at_ms: u64,
    /// How many times it has fired.
    pub fired: u32,
    /// How it ended (`Fired::word`), empty while live.
    pub ended: String,
}

/// One standing note as the harness builds the section: the path, the abstract and the form. The
/// digest goes in the prompt, the offer's score decides what is offered, and a note injected
/// verbatim spends the budget the rest are indexed against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteEntry {
    /// The file, as the index names it: the absolute path the section's heading
    /// carries, so a `read` of it and this row are the same file.
    pub path: String,
    /// The index's line for this note. `None` for a file with no prose at all - one
    /// that is nothing but headings - which is the one case the derivation refuses.
    #[serde(rename = "abstract")]
    pub abstract_line: Option<String>,
    /// `true` when that line is the author's own marker, `false` when the harness derived it from the
    /// note's first sentence.
    pub abstract_written: bool,
    /// Verbatim or indexed, right now - see the struct's own doc.
    pub form: NoteForm,
}

/// One skill, as the `/skills` pane draws it: the name, the one line and where it was found. No
/// body: the pane lists what can be handed over, and a body travels when somebody presses
/// Enter ([`ClientFrame::LoadSkill`]), because a corpus of every body is not a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRow {
    /// The name `skill`'s index and `LoadSkill` take.
    pub name: String,
    /// Where it was found, in the words the index uses: `this project`, `the operator's`,
    /// `installed from ...`, `this build`, `the fabric`.
    pub source: String,
    pub description: String,
    /// Its `SKILL.md` on the daemon's box, when it is a file: what Enter opens in the editor.
    #[serde(default)]
    pub path: Option<String>,
}

/// Which of the two forms the section carries a note in: verbatim when it fits what is left of
/// the budget, or as an index row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteForm {
    /// The file fits what was left of the budget and is injected whole.
    Verbatim,
    /// It did not fit: the section carries its index instead of its text.
    Indexed,
}

/// What a head wants back from a peek: the scrub of a replay, or the rows of a session.
/// [`PeekShape::Events`] is the default, so a head that does not say gets what it always did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeekShape {
    /// The retained scrollback, scrubbed exactly as a replay is. The default, and what a head that
    /// does not ask for anything else keeps getting.
    #[default]
    Events,
    /// The session's own rows, as a [`Snapshot`] - the same thing an attach answers with, and
    /// needing no scrub because a view is already the durable half of a session's frame stream.
    Rows,
}

/// One file the operator attached to a prompt, as a chip in the composer. The head sends a PATH
/// and not the bytes: both processes are on one box, and the daemon reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Which of the two a chip said it was.
    pub kind: AttachmentKind,
    /// The absolute path, because the daemon's working directory is its own and a
    /// relative path would name a different file. The head resolves it before sending for
    /// the same reason: what it stat'ed to build `bytes_len` is what the daemon will read.
    pub path: String,
    /// `image/png`, or the head's guess for anything else (`text/plain`, `text/csv`), empty
    /// when the head had nothing to guess from. Advisory: the daemon trusts the bytes.
    #[serde(default)]
    pub media_type: String,
    /// The file's size when the head made the chip. A fact about the file, not about what is
    /// sent - the daemon re-reads it, and a file that grew is the daemon's to describe.
    #[serde(default)]
    pub bytes_len: u64,
    /// The file's own name, for a refusal that can be read: `report.csv`.
    #[serde(default)]
    pub name: String,
}

/// Image or file: an image is handed to the model and a file is either inlined or named by its
/// path, and which one a chip is decides what the operator's screen said it was. A daemon still
/// sniffs before it believes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    File,
}

/// What the operator pointed at in an editor, carried beside the words so the model can see the code
/// without a head having pasted it into them. The DAEMON renders this (`harnessd::editor_context`), so
/// a head and the daemon's own spelling of the block can never disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorContext {
    /// `rano`, `browser` or `acp`: who captured it, said on the block's first line.
    pub origin: String,
    /// What was pointed at, in the order it was attached.
    #[serde(default)]
    pub refs: Vec<ContextRef>,
    /// The other files open in the editor, names only.
    #[serde(default)]
    pub open: Vec<OpenBuffer>,
    /// Set for a quick ask: the preset and the shape of answer asked for.
    #[serde(default)]
    pub ask: Option<ContextAsk>,
    /// What became of the marks an earlier reply suggested.
    #[serde(default)]
    pub outcomes: Vec<MarkOutcome>,
    /// Text the head captured and fenced itself, said as sent in the context row: a browser page.
    /// Never the operator's words, which is why it is not in the prompt's `text`.
    #[serde(default)]
    pub captured: String,
}

/// One place: a file with a range, a whole file, or a page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextRef {
    /// An absolute path, or the URL a browser captured.
    pub file: String,
    /// The lines pointed at. `None` is the whole file or page.
    #[serde(default)]
    pub range: Option<ContextRange>,
    /// Where the caret was, 1-based as rano's `SendEvent` spells it.
    #[serde(default)]
    pub cursor: Option<ContextPos>,
    /// The selection as the editor has it, empty for a bare place.
    #[serde(default)]
    pub text: String,
    /// The buffer differs from the file on disk, so the text sent is the one the model cannot read.
    #[serde(default)]
    pub unsaved: bool,
    /// The language of the fenced block, read off the path by the head that sent it.
    #[serde(default)]
    pub lang: String,
    /// A browser page's title, empty for a file.
    #[serde(default)]
    pub title: String,
}

/// A span of a [`ContextRef`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextRange {
    pub start: ContextPos,
    pub end: ContextPos,
}

/// A place in a buffer: lines and columns 1-based, columns counted in CHARACTERS, as rano's
/// `SendEvent` counts them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPos {
    pub line: u32,
    pub column: u32,
}

/// One of the editor's other buffers: a name and two facts, never its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenBuffer {
    pub file: String,
    #[serde(default)]
    pub unsaved: bool,
    #[serde(default)]
    pub visible: bool,
}

/// A quick ask: the preset the operator pressed and the shape of answer wanted back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextAsk {
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub answer: AnswerMode,
}

/// What a quick ask wants: an answer in the conversation, a note to keep, or a suggested edit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerMode {
    #[default]
    Chat,
    Notes,
    Suggest,
}

/// What the operator did with a mark a reply suggested: `accepted`, `rejected` or `reverted`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkOutcome {
    pub label: String,
    #[serde(default)]
    pub outcome: String,
}

/// When a prompt sent mid-turn reaches the model: opencode's `delivery: steer|queue`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    #[default]
    Steer,
    Queue,
}

/// One row of the session's command queue, as [`ClientFrame::ListQueuedPrompts`] answers it.
/// A prompt the running turn or the worker has already taken is not here: the queue is what
/// has not started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    /// The id its sender gave it: the handle [`ClientFrame::WithdrawPrompt`] names.
    pub id: String,
    /// The head that queued it; it may have detached since.
    pub head_id: String,
    pub identity: String,
    pub text: String,
    /// The ms since the epoch it joined the queue.
    pub enqueued_ms: u64,
    /// Its lane: `Steer` joins a running turn at its next step boundary, `Queue` waits for
    /// that turn's end and opens one of its own.
    pub delivery: PromptDelivery,
}

/// Head → daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum ClientFrame {
    /// `since_seq = 0` means "I have seen nothing" and gets a snapshot. Any other value is a
    /// resume: the gap is delivered, or `RESYNC` is answered, and resync is a normal outcome,
    /// never an error.
    Attach {
        protocol_version: u32,
        session_id: String,
        since_seq: u64,
        /// `tui`, `remote`, `flowy`, `acp`.
        kind: String,
        identity: String,
        #[serde(default)]
        caps: Caps,
    },
    /// The read mark. Sent AFTER the head has written the batch out, never on receipt: a crash
    /// then costs a duplicate, never a silence.
    Ack(Ack),
    /// The head gave up on its own state and wants a fresh snapshot. Also what a
    /// head sends after it receives [`ServerFrame::Resync`].
    Resync,
    /// This head's own word about whether a person can SEE the conversation right now: terminal
    /// focus for a TUI, `document.visibilitychange` for a chat page. It decides the queue a
    /// session's model requests join and nothing else - nothing is written to the log, nothing is
    /// announced, and the frame is cheap enough to send on every change. A head that never sends it
    /// is believed to be looked at while it is attached, which is the rule every build up to 95 ran
    /// by.
    HeadVisibility {
        /// True while the person's window holds this session and is the window they are looking at.
        visible: bool,
    },
    /// A user message. If a turn is running this is queued as a follow-up user item rather than
    /// rejected, and the queuing is announced. `attachments` is defaulted, because a head built
    /// before the field sends a prompt with nothing attached and must keep parsing.
    Prompt {
        client_request_id: String,
        expected_seq: u64,
        text: String,
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// What the operator pointed at in an editor, rendered by the daemon after their words. A
        /// version-70 daemon parses the frame and drops it, which is what the version bump is for.
        #[serde(default)]
        context: Option<EditorContext>,
        /// The agent that sent it, by its handle (`cc@rano`), when it was not the operator typing.
        /// Absent is the operator, which is every head that is a person's.
        #[serde(default)]
        from: Option<String>,
        /// Steer joins the running turn at its next step boundary; queue waits for the turn to end
        /// and opens a turn of its own. Defaulted so an older head's prompt steers, as it always did.
        #[serde(default)]
        delivery: PromptDelivery,
    },
    /// Take back what this head queued: every prompt from it the running turn has not consumed, plus
    /// the operator's held run.
    WithdrawPrompts {
        client_request_id: String,
        expected_seq: u64,
    },
    /// Take ONE named row back off the queue before its turn starts. `target` is a queued
    /// prompt's `client_request_id`. Unlike [`Self::WithdrawPrompts`] this is not the queuing
    /// head's own act - that head may be gone, which is why the row is named rather than
    /// taken by owner. A row the worker has already taken answers `Rejected`.
    WithdrawPrompt {
        client_request_id: String,
        expected_seq: u64,
        target: String,
    },
    /// The operator's todos, from a head that owns them: one list with two authors, and this is
    /// the half the head is the source of truth for.
    SetOperatorTodos {
        client_request_id: String,
        expected_seq: u64,
        /// Absent means the empty half, which is the only reading that works: a head whose operator has
        /// no rows has an empty list, and its encoder omits it.
        #[serde(default)]
        items: Vec<crate::event::TodoEntry>,
        /// The state moves the operator asked for on rows that are NOT theirs: a model row that waits on
        /// a person, set aside or lifted again.
        #[serde(default)]
        moved: Vec<crate::event::TodoState>,
    },
    /// An agent head driving the session writes rows under its own handle: an upsert in `rows`
    /// order, so a row it names again moves to that place. Refused from a head that may not decide.
    DriverTodos {
        client_request_id: String,
        expected_seq: u64,
        /// The driver's handle (`cc@rano`); empty reads as the head's identity.
        #[serde(default)]
        from: String,
        #[serde(default)]
        rows: Vec<crate::event::TodoState>,
    },
    /// Stop the daemon, not just this head: the same bell `SIGTERM` rings, so there is one shutdown
    /// sequence and a shared session's other heads learn of it.
    Stop {
        client_request_id: String,
        expected_seq: u64,
        /// Who asked, for the announcement. The head's identity, not a name it
        /// invents.
        who: String,
    },
    /// Close THIS session here and let go of it: what a migration sends before carrying the rows to
    /// another store, and what a bridge's stop sends so a placement settles now instead of at the
    /// daemon's end. Not [`ClientFrame::Stop`], which ends the daemon.
    CloseSession {
        client_request_id: String,
        expected_seq: u64,
        /// Who asked, for the announcement on the session's log - the head's identity.
        who: String,
        /// Why, in the announcer's own words: the two callers mean different things by it, and a
        /// head reading the log is owed the one that is true. Defaulted, so a 56 head and a daemon
        /// built before it still parse each other's frames.
        #[serde(default)]
        reason: String,
        /// A session to close that is NOT the one this connection is in: a head's `/close ID`, an
        /// act on a row it is looking at rather than on where it stands. Empty is this
        /// connection's own session, which is every caller before that verb, so it is defaulted.
        #[serde(default)]
        session_id: String,
    },
    /// Idempotent, issuable by any attached head, announced with the issuer.
    Interrupt {
        client_request_id: String,
        expected_seq: u64,
        reason: String,
    },
    /// A head asked to move the running command to the background (Ctrl+O). The
    /// daemon's exec backend honours it mid-turn; between turns it is announced as
    /// idle.
    Promote {
        client_request_id: String,
        expected_seq: u64,
    },
    /// Compact this session: one summary turn over the history as it stands, then the history is
    /// replaced by that summary through a transcript fork. The frame only asks; the summary turn
    /// streams like any turn and the forked transcript's first item says what replaced what.
    CompactSession {
        client_request_id: String,
        expected_seq: u64,
    },
    /// Rebuild this conversation's prompt from the tools the daemon seats now, forking it onto the
    /// new prefix. A turn, queued like a compaction.
    ReseatSession {
        client_request_id: String,
        expected_seq: u64,
        /// Summarise the conversation as well, rather than carrying it: a re-seat changes message zero and
        /// should not cost the conversation.
        #[serde(default)]
        summarise: bool,
        /// Wait for the next compaction to rebuild the prompt instead of re-seating now.
        #[serde(default)]
        at_compaction: bool,
    },
    /// Move this session's project to a named point (`allow-all`, `writes-allowed`, an opencode
    /// name). The daemon persists it in the mode store, so it applies to the project from here on
    /// without a restart.
    Mode {
        client_request_id: String,
        expected_seq: u64,
        name: String,
        /// The operator confirmed an unconfined `allow-all`. Read only for that point, and only when the
        /// session has no confinement, where it is the whole of the consent.
        #[serde(default)]
        consented: bool,
    },
    /// Ask a PERSON to confirm the point that needs one. [`ClientFrame::Mode`] sets a point; this only
    /// asks, because a head that is a program cannot consent.
    ModeConfirm {
        client_request_id: String,
        expected_seq: u64,
        name: String,
        /// Who is asking, in the seat's own spelling (`<host>/cc-<conversation>`) - empty for a head
        /// that is not a seat. The seat that STARTED this session may put back an `allow-all`
        /// the operator confirmed on it before, and this is the only way the daemon learns whose ask
        /// it is, because every bridge head attaches under one identity. A claim, not proof: the
        /// daemon checks it against the session's own row and the confirm it has on record, so a
        /// bridge that names a seat that never started the session gets the head confirm it would
        /// have got anyway. Defaulted, so a version-87 daemon ignores it and asks a person.
        #[serde(default)]
        seat: String,
    },
    /// A person's answer to a [`ClientFrame::ModeConfirm`]: `yes` is a consent and nothing else.
    ModeConsent {
        client_request_id: String,
        expected_seq: u64,
        /// The `req_id` [`ServerFrame::ModeConfirm`] carried. An id that is no longer open is
        /// refused, the way an answer to a closed decision is: a consent to a question asked ten
        /// minutes ago is input arriving from nowhere.
        req_id: String,
        yes: bool,
    },
    /// The asker takes its [`ClientFrame::ModeConfirm`] back, because it has stopped waiting for
    /// the answer. Not [`ClientFrame::ModeConsent`] with `no`: that is a PERSON refusing, and the
    /// asker never learns the `req_id` anyway - the card goes to everybody but the head that asked.
    /// `ask` is the asker's own `client_request_id` for the ask, and the daemon closes that ask as
    /// taken back: the card comes down, a late answer on it settles nothing, and an ask still queued
    /// behind a running turn is taken off before it reaches a card.
    ModeWithdraw {
        client_request_id: String,
        expected_seq: u64,
        ask: String,
    },
    /// A slash command the head does not handle, handed to the daemon as the line the operator typed
    /// without the leading `/`. One frame for every such verb.
    Slash {
        client_request_id: String,
        expected_seq: u64,
        line: String,
    },
    /// An operator's mark: `/fb`, `/fb+`, `/fb-`, alt-g / alt-b. Answered on the connection thread
    /// and never queued, because the worker can be pinned for tens of seconds and a mark that
    /// waits behind a review pass lands on the wrong turn.
    Feedback {
        /// The head's clock at the key press, in ms - not the daemon's receipt time.
        at_ms: u64,
        /// `good`, `bad` or `note`.
        polarity: String,
        /// The operator's own words, `#tags` inside. Empty for a bare key.
        #[serde(default)]
        note: String,
        /// The row the operator was reading back, when they were; `None` is "now".
        #[serde(default)]
        item_id: Option<String>,
    },
    /// A program wants a secret: sent by the helper the session's shell runs as `SUDO_ASKPASS`,
    /// `SSH_ASKPASS` or `GIT_ASKPASS` (one binary, by path), or by `letibot-secret ask`, attached
    /// as a connection of its own kind.
    Askpass {
        prompt: String,
        command: String,
        /// `letibot-secret --for`: what will use the value.
        #[serde(default)]
        for_what: String,
        /// The name the value may be kept under. With no key there is no cache and no merge.
        #[serde(default)]
        key: Option<String>,
        /// How long the asker allows the value to be kept, in ms.
        #[serde(default)]
        keep_ms: Option<u64>,
        /// The machine(s) it is going to, as the asker spelled them.
        #[serde(default)]
        host: String,
        /// The session to ask in. Empty on a connection that is already seated in one; named on
        /// the askpass-only socket, which is reached through a forward and holds no session.
        #[serde(default)]
        session: String,
    },
    /// A head's answer to a `SecretRequested`: the value, or `None` for a refusal. Never logged,
    /// never persisted, never in a `CommandIssued`.
    Secret {
        req_id: String,
        secret: Option<String>,
        /// How long the person chose to keep it, in ms: `None` is this command only.
        #[serde(default)]
        keep_ms: Option<u64>,
    },
    /// A head's own screen as it drew it: the answer to `ScreenRequested`, the exact rows this head
    /// last rendered.
    Screen {
        req_id: String,
        cols: usize,
        rows_n: usize,
        /// One string per row, escape codes included. Defaulted because a screen with no rows is
        /// degenerate but not impossible, and a head whose encoder omits NIL would otherwise send
        /// no `rows` at all and lose its socket over a frame that still answers the question.
        #[serde(default)]
        rows: Vec<String>,
    },
    /// Answer an open permission: grant or deny, by option id. A question's answer is
    /// [`ClientFrame::AnswerQuestion`].
    Answer {
        client_request_id: String,
        req_id: String,
        option_id: String,
        /// The operator's own glob, when they answer *always allow* and want it to cover more than this
        /// one call. Without it the rule is derived from the call itself.
        #[serde(default)]
        pattern: Option<String>,
        /// What the operator wants the model told, for `deny_and_tell`. Ignored on the other
        /// options for `pattern`'s reason: a note attached to an `allow_once` would be a sentence
        /// nobody reads, and attaching it silently is worse than dropping it.
        #[serde(default)]
        note: Option<String>,
    },
    /// Answer an open question: a choice, a note on that choice, a typed reply, both, or an
    /// abstention. There is no vocabulary here for a permission: that is `ClientFrame::Answer`.
    AnswerQuestion {
        client_request_id: String,
        req_id: String,
        answer: crate::question::QuestionAnswer,
    },
    /// Answer the question a todo row is waiting on: the row's `operator` edge. `content` is the
    /// row's exact words, which is the board's one key.
    AnswerTodo {
        client_request_id: String,
        content: String,
        question: String,
        answer: crate::question::QuestionAnswer,
    },
    /// What sessions does this daemon hold? Answered with [`ServerFrame::Sessions`]. Read-only and
    /// unserialised: a list is a question about the daemon, not a change to it.
    ListSessions,
    /// What sessions does this daemon hold, asked WITHOUT seating a head. Sent as a connection's
    /// FIRST frame and answered with [`ServerFrame::SessionBriefs`]; nothing else is served on the
    /// connection. A listing of the box's sessions is a read about the daemons, not a head
    /// arriving in somebody's session: an attach records the act, builds a snapshot, and makes a
    /// head present, which is what decides a session's interactive priority and its idle clock. A
    /// daemon before [`SESSION_BRIEFS_SINCE`] cannot parse the frame and hangs up, which is how the
    /// reader learns to ask the old way.
    SessionBriefs,
    /// What is this session's todo list? Answered with [`ServerFrame::Todos`], the bootstrap read,
    /// because a snapshot does not carry the board.
    ListTodos,
    /// The standing-notes pane's bootstrap read: what the harness reads into this session's prompt
    /// right now, and which of those notes is over the budget.
    ListNotes,
    /// The skills pane's bootstrap read: what can be handed to this session, one row each.
    /// Answered with [`ServerFrame::Skills`], read-only and unserialised like
    /// [`ClientFrame::ListNotes`].
    ListSkills,
    /// The operator hands this session one skill's body: `/skills NAME`, and the pane's Enter. The
    /// daemon loads it, writes the operator's message and answers.
    LoadSkill {
        client_request_id: String,
        expected_seq: u64,
        /// The skill's name, as [`ServerFrame::Skills`] listed it.
        name: String,
        #[serde(default)]
        then: String,
    },
    /// This session's background jobs, from the daemon's process table. Read-only and unserialised
    /// like [`ClientFrame::ListTodos`], and deliberately not pushed.
    ListJobs,
    /// What the session has queued right now, in the order it will run. Read-only and
    /// unserialised like [`ClientFrame::ListTodos`]; answered with
    /// [`ServerFrame::QueuedPrompts`].
    ListQueuedPrompts,
    /// The review queue and the merge queue, whole. Answered with [`ServerFrame::Queues`], and the
    /// bootstrap read, so a head never draws a queue it has not been told about.
    ListMergeQueue,
    /// The session's shared selection: answered with [`ServerFrame::Selection`] to this head only.
    GetSelection,
    /// Replace the session's shared selection. The JSON is the heads' own (`TSelection` plus
    /// `attached`) and opaque to the daemon; `None` clears it. `base_rev` is optimistic: a stale
    /// one is answered to this head alone with `stale` and what is stored. Every write that lands
    /// is fanned out to every head of the session.
    SetSelection {
        client_request_id: String,
        #[serde(default)]
        base_rev: Option<u64>,
        #[serde(default)]
        selection: Option<String>,
    },
    /// A chat request as the operator, through the daemon's operator seat on the host coordinator.
    /// `op` is a room `Request` as JSON; the answer is [`ServerFrame::RoomChat`]. Refused on a
    /// connection from a tool call (`peer::door`), so a model cannot speak as the operator.
    RoomChat {
        client_request_id: String,
        op: serde_json::Value,
    },
    /// The daemon's GitHub reviewer seat: `op` is one verb - `attach` with a scope, `pause`,
    /// `resume`, `poll`, or `list` - and the answer is [`ServerFrame::Github`] carrying the snapshot
    /// the seat's pane would be drawn from. The seat is the DAEMON's, so `letibot attach github
    /// <scope>` asks here rather than polling in its own process.
    Github {
        client_request_id: String,
        op: serde_json::Value,
    },
    /// Make a new session in this daemon. It does not switch to it: the head sends
    /// [`ClientFrame::Switch`] once it has seen the id, because a head that wants a session ready
    /// for later should not have to leave the one it is in.
    NewSession {
        client_request_id: String,
        /// A human name, or empty. A title is set ONCE; a daemon may name an unnamed session from
        /// the message that opened it, and after that only a deliberate rename changes it. What
        /// must not happen is a row that renames itself as the conversation goes on.
        title: String,
        /// The tree this session is about, from the head that asked. Empty means wherever the daemon is,
        /// and it is here because the daemon's working directory is not the head's.
        workspace: String,
        /// The id the caller already wrote down, when it has: a package's owner row and the branch
        /// `pk/<sid8>/<name>` are named by it, and both exist before the session does. `None` lets
        /// the daemon mint one, which is what every head that has nothing recorded sends.
        #[serde(default)]
        id: Option<String>,
        /// The session that ASKED for this one, when the head knows it: a bridge makes a worker for
        /// the conversation it serves. `None` is a session nobody asked for by id - the operator's
        /// own - and stays a root. An older daemon drops it, which is what it did for all of them.
        #[serde(default)]
        parent_session_id: Option<String>,
    },
    /// Bring a session that is in the store but not in this daemon back to life. Separate from
    /// [`ClientFrame::NewSession`] because this one NAMES an existing session.
    ResumeSession {
        client_request_id: String,
        session_id: String,
    },
    /// Name a session, or clear its name with an empty title. It carries a `session_id` rather
    /// than acting on the current one: renaming is wanted from a picker, where the session you are
    /// looking at is usually not the one you are in.
    RenameSession {
        client_request_id: String,
        session_id: String,
        title: String,
    },
    /// Put a session out of sight, or bring it back. A LIVE session is closed here first: an
    /// archived conversation is not one to keep typing into, and the row is what the next daemon's
    /// listing reads. Nothing is deleted - the rows stay and an `--session ID` opens it again.
    /// Answered with [`ServerFrame::Sessions`], like a rename, so every head's picker is current.
    ArchiveSession {
        client_request_id: String,
        session_id: String,
        /// Why, in the archiver's own words. Defaulted and short: a row that carries no reason is
        /// an archive nobody explained rather than a refusal, and an older head's frame parses.
        #[serde(default)]
        reason: String,
    },
    /// The other direction: back in the list. Opening it by id does this too, and that is the
    /// common way; this is the door for a head with a list in front of it.
    UnarchiveSession {
        client_request_id: String,
        session_id: String,
    },
    /// Move this connection to another session: the head detaches from the session it is in and
    /// attaches to the named one on the same socket.
    Switch {
        session_id: String,
        /// As `Attach`: `0` takes a snapshot, anything else resumes. A head coming back to a session
        /// it was watching sends the seq it had.
        since_seq: u64,
    },
    /// Read another session's retained scrollback WITHOUT moving there: a subagent row's Enter shows
    /// what that child produced while the head stays where it is.
    Peek {
        session_id: String,
        /// What to read back. Absent is [`PeekShape::Events`], which is what every caller already
        /// gets, so this is additive in both directions: an older daemon ignores it and an older
        /// head never sends it.
        #[serde(default)]
        shape: PeekShape,
    },
    /// The daemon answers from its caches or its store: its two in-memory rings are tuned for the
    /// normal case, and a request that misses falls through rather than failing.
    FetchRow {
        session_id: String,
        /// The row's position in the session, oldest first. Not an index into the daemon's window
        /// and not an item id - see the doc above for why the head can only express this one.
        row: usize,
        /// Byte offset into the body. Clamped to its length rather than refused: a head
        /// paging towards the end does not know where the end is, and asking past it is
        /// the ordinary way to find out.
        at: usize,
        /// How many bytes to send. Capped by the daemon, like `read`'s own windows: one request
        /// must not be able to return a megabyte because a head asked for one.
        len: usize,
    },
    /// A page of the session's rows by ordinal. A head holds a window of the conversation and a
    /// reader can scroll above it, so what it needs is the rows behind its own copy rather than a
    /// window inside one row's body: the whole row, block and all.
    FetchRows {
        session_id: String,
        /// The first ordinal wanted, oldest first: the same numbering [`ClientFrame::FetchRow`]
        /// takes, so a head names a position and never a tier of the daemon's cache.
        from: usize,
        /// How many rows. Capped by the daemon for `len`'s reason: one request must not be able
        /// to pull a whole conversation.
        count: usize,
        /// The transcript `from` numbers, when it is not the one the session speaks. A fork leaves
        /// the rows it did not carry on the reader's screen as history, and a reader scrolling above
        /// them is reaching into the transcript the fork replaced: those rows are still in the store
        /// under their own ids, and nothing else can name them. `null` is the current transcript, so an
        /// older daemon answers the usual question and a head that never asks this sends `null`.
        #[serde(default)]
        transcript: Option<String>,
    },
    /// Search conversation ROWS: one session's, or the project's sessions'. The query is
    /// `letibot_transcript::search`'s one syntax, so the head's own find bar, this request and
    /// the session list's filter cannot spell a tier differently.
    Search {
        /// The query as it was typed, role tokens and all.
        query: String,
        /// The conversation to read. Absent is the project's sessions, which is the only scope a
        /// `from`/`count` page is paged in - a session's own search is bounded by its own rows.
        #[serde(default)]
        session: Option<String>,
        /// Take the sessions that are not the operator's own as well: subagents, packages, the
        /// review queue's and the shadows. Ignored when `session` names one.
        #[serde(default)]
        all: bool,
        /// The first hit of the page wanted, so a head pages rather than asking for everything.
        #[serde(default)]
        from: usize,
        /// How many hits. Capped by the daemon: an answer is a screen, not a project's history.
        #[serde(default = "search_page")]
        count: usize,
    },
    /// A call the OPERATOR ran themselves: the daemon checks `name` against [`HEAD_RUN_TOOLS`] and
    /// records the admission as the operator's, so the row says a person ran it.
    OperatorCall {
        client_request_id: String,
        expected_seq: u64,
        /// The head's handle for this call. Unique within the session, and the key the
        /// result comes back on.
        call_id: String,
        /// One of [`HEAD_RUN_TOOLS`]. The daemon refuses anything else by name.
        name: String,
        /// The call's arguments as JSON, the same shape a model's call carries, because the row it
        /// becomes is the same row. The bare form is built by the head.
        arguments: String,
        /// Whether the DAEMON runs it. Both shapes are legitimate: `false` means the head has the tool
        /// and runs it, then reports the result.
        #[serde(default)]
        execute: bool,
    },
    /// What the operator's call produced. Appends a `ToolResult` whose origin says a person ran it,
    /// so the model sees the operator's own work as the operator's.
    OperatorResult {
        call_id: String,
        outcome: letibot_transcript::ToolOutcome,
        payload: String,
    },
    /// The operator's own shell line: a `!` command, run by the DAEMON, in this session's workspace.
    /// A frame of its own rather than a widened [`ClientFrame::RunTool`], because the daemon mints
    /// the call and the head has no say in its arguments.
    OperatorShell {
        client_request_id: String,
        expected_seq: u64,
        /// The line as submitted, `!` first. The command is everything after that bang, trimmed -
        /// one rule, applied at the execution site, so the head never sends a different spelling
        /// than the one the operator typed.
        line: String,
    },
    /// Ask the model to propose `!` completions for a prefix, when the head's own history completion
    /// has no match: the head has no HTTP client and no key.
    SuggestShell {
        client_request_id: String,
        expected_seq: u64,
        prefix: String,
    },
    /// Ask for the bytes that justified one decision: a locator, not a payload. The brief and the
    /// reply are on the corpus row and on no frame, so without this a head can only show a
    /// sentence about them. Answered with [`ServerFrame::Diagnostic`].
    FetchDiagnostic {
        request_id: String,
        kind: DiagnosticKind,
    },
    /// List the settings this session runs under. Answered with
    /// [`ServerFrame::Settings`]; never moves the connection.
    Settings,
    /// The model picker opened: poll each keyed door's usage endpoint that holds no fresh
    /// reading, debounced per door, and push the settings when the readings land. No answer.
    PollUsage,
    /// Ask for a window of one background job's output, for a head's jobs pane. A command, so it
    /// reaches the worker that owns the exec host.
    ReadJobOutput {
        client_request_id: String,
        job: String,
        offset: u64,
    },
    /// A clean goodbye. Not required: TCP close is detach too, and detach is never abort.
    Detach,
    /// `!term <command>`: open a pane and run a program that owns the screen in it. The line is the
    /// operator's own, verb included, and the parse is [`term_command`]'s.
    TermOpen {
        line: String,
        cols: usize,
        rows: usize,
    },
    /// The operator's keys, verbatim: the down direction of the pane's byte stream. Bytes and not
    /// keycodes, because the pane is a terminal.
    TermInput { pane: u32, bytes: Vec<u8> },
    /// The pane's rectangle moved. The head's fact, sent down because the daemon has no screen: it
    /// sets the pty's size, and the kernel raises `SIGWINCH` in the program.
    TermResize { pane: u32, cols: usize, rows: usize },
    /// Is something running in this session's pane, and what? A head that has detached or switched
    /// must still know the program is there, and say so.
    TermStatus,
    /// The operator's answer to a command that asked them something: the daemon raised a
    /// `PromptRequested` for a run of their own that is blocked reading.
    PromptAnswer {
        /// The request this answers, as `PromptRequested` named it.
        req_id: String,
        /// The line, verbatim. Empty is a bare Enter.
        line: String,
    },
    /// One line to the running command, on demand: the manual floor under the prompt card, whose
    /// detection is a heuristic and has misses.
    SendLine {
        /// The line to write, verbatim. Empty is a bare Enter.
        line: String,
    },
    /// Stop the operator's own `!` run: what Esc at a head is while the run is in flight. Off the
    /// queue like `SendLine`, since the run's own thread is the one that has to see it. The
    /// daemon puts the interrupt character down the run's terminal and SIGINTs what is in its
    /// cgroup, then SIGKILLs what is left after a grace; the run's rows say how it ended. A `job`
    /// that is not the run in flight is refused by name on the hub (`nothing_to_interrupt`).
    InterruptShell {
        /// The job [`crate::SessionEvent::OperatorShellStarted`] named, so an Esc aimed at a run
        /// that has ended cannot stop the next one. Empty names whatever is in flight.
        job: String,
    },
    /// End the pane: the daemon ends its scope, which kills the program and everything it started.
    /// Not the way out, which is a detach: this is the kill.
    TermClose { pane: u32 },
    /// Open a plugin's pane: the head opened it, so the daemon runs the pane's look now and answers
    /// with [`crate::SessionEvent::PluginPane`].
    PaneOpen {
        /// `<layer name>/<hook name>` - see [`crate::SessionEvent::PluginPane`].
        pane: String,
        /// The pane's drawable rectangle, chrome excluded. Defaulted: an older head sends neither, and
        /// `0` asks the host for its own default rather than drawing into nothing.
        #[serde(default)]
        w: u32,
        #[serde(default)]
        h: u32,
    },
    /// The head closed a plugin's pane: stop refreshing it and forget its state, because the daemon
    /// keeps a pane on its clock for as long as it is open.
    PaneClose {
        /// `<layer name>/<hook name>`.
        pane: String,
    },
    /// One key of one stop, back to the pane that drew it: the `event` word the stop's action named,
    /// or `"look"` to re-run the look now.
    PaneAction {
        /// `<layer name>/<hook name>`.
        pane: String,
        /// The stop's id, as the plugin wrote it; `""` when the stop had none (a markdown item).
        item: String,
        /// The action word.
        action: String,
    },
}

/// One live pane of a session, as [`ServerFrame::TermStatus`] lists it: its number and what is
/// running in it, verb stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneBrief {
    pub pane: u32,
    pub command: String,
}

/// The read mark, as a type. `seq` is the last seq this head CONSUMED, whether or not it
/// rendered it, and it is produced by the cursor rather than by a reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub seq: u64,
    /// How many of those the head actually displayed.
    pub rendered: u64,
    /// How many it suppressed. *Busy, and none of it was for me* is a different fact from *quiet*,
    /// and this field is the difference. Not `Option`: a head that filters nothing reports zero.
    pub filtered: u64,
}

/// One conversation row a [`ClientFrame::Search`] matched, as a list row draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session: String,
    pub title: String,
    /// The session's folder, so a hit from another conversation says where it came from.
    pub folder: String,
    /// When the ROW was written.
    pub at_ms: u64,
    /// `mine`, `agent` or `tool` - `letibot_transcript::search::Role`'s word.
    pub role: String,
    /// The tool whose words matched, when the role is `tool`.
    #[serde(default)]
    pub tool: String,
    /// The row's ordinal in its own transcript, so a head that opens the session pages to it.
    pub row: usize,
    pub item_id: String,
    /// One line around the match, cut by the daemon: an answer is drawn, not scrolled.
    pub excerpt: String,
}

/// What a [`SessionSource`](crate::registry::SessionSource) found for one
/// [`ClientFrame::Search`]. The frame is built from this, so a source answers with what the wire
/// carries and nothing else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchAnswer {
    pub hits: Vec<SearchHit>,
    /// The scan stopped with more to find.
    pub more: bool,
    pub scanned: usize,
    pub sessions: usize,
}

/// How many hits one [`ClientFrame::Search`] asks for when it names no count: a screen and a
/// half, which is what a person scrolling a result list reads before typing again.
pub fn search_page() -> usize {
    40
}

/// Daemon → head.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // the wire's own enum; a boxed variant changes every head and daemon match site
pub enum ServerFrame {
    /// The answer to ATTACH: always first, and once per attachment. Once per attachment rather than
    /// once per connection, because [`ClientFrame::Switch`] answers with one too.
    Hello {
        protocol_version: u32,
        session_id: String,
        head_id: String,
        /// Events that fell off the back of the scrollback and this head will never see. Present
        /// and zero: the disclosure is the field, not its absence.
        dropped: u64,
        /// `Some` for a snapshot attach or a demoted resume; `None` for a resume served from the
        /// scrollback, whose gap follows as `Event` frames. Boxed because it is large.
        snapshot: Option<Box<Snapshot>>,
        /// For a resume: the seq the gap starts after.
        resumed_from: Option<u64>,
        /// What the replay scrub stripped on the way here. The daemon's half of
        /// "report what was filtered": zero here on a live-only attach, nonzero
        /// whenever a decision had already settled.
        scrubbed: ScrubReport,
        /// What this session is talking to. `TurnStarted { model }` was the only one of these that ever
        /// reached a head, and only when a turn started.
        wiring: SessionWiring,
        /// Every session this daemon holds, so a picker is populated by the attach
        /// itself and not by a second round trip. Includes the one just joined.
        sessions: Vec<SessionBrief>,
    },
    /// What the daemon accepted of the head's `Caps.features`, sent once per attach after `Hello`
    /// to a head at [`QUEUE_PROMPT_SINCE`] or later. A head must not use a feature missing here:
    /// a daemon that predates its field drops the field in silence.
    Features { accepted: Vec<String> },
    /// The password for the `Askpass` this connection sent, or `None`, and when it is `None` which of
    /// the three facts that was: nobody asked, the ask failed, or a person refused.
    Secret {
        secret: Option<String>,
        /// Why there was no password, in the daemon's own words, or `None` when one was given.
        #[serde(default)]
        why: Option<String>,
    },
    /// The answer to [`ClientFrame::ListSessions`] and to [`ClientFrame::NewSession`]. `NewSession`
    /// is answered with the whole list rather than with the new id alone.
    Sessions {
        sessions: Vec<SessionBrief>,
        /// The session this connection is in right now.
        current: String,
        /// The id `NewSession` created, when that is what this is answering.
        /// `None` for a plain list - present and null, not omitted.
        created: Option<String>,
        /// The sessions put out of sight, which `sessions` leaves out on purpose: a head draws
        /// them as a group of their own rather than as rows of the list. Defaulted, so a daemon
        /// that predates archives says nothing and every row it sends reads as in the list.
        #[serde(default)]
        archived: Vec<SessionBrief>,
    },
    /// The answer to a pre-attach [`ClientFrame::SessionBriefs`]: the list a `Hello` carries, and
    /// the daemon's own protocol so a reader can call out a build that has been replaced. No head
    /// was seated to answer it, so nothing was recorded as an operator's attach.
    SessionBriefs {
        sessions: Vec<SessionBrief>,
        protocol_version: u32,
    },
    /// The answer to [`ClientFrame::ListTodos`], for the session the connection
    /// is in. The whole list as of now - later changes arrive as
    /// [`crate::SessionEvent::TodosUpdated`].
    Todos {
        session_id: String,
        todos: Vec<crate::event::TodoEntry>,
        /// The boards the daemon's store holds for Claude Code seats (`docs/seat-todo.md`), read
        /// with the session's because the pane draws both and asks once. Defaulted, so a daemon
        /// that predates them says nothing and an older head drops the field it does not know.
        #[serde(default)]
        seats: Vec<crate::event::SeatBoard>,
    },
    /// The answer to [`ClientFrame::Settings`], and pushed to every head attached to the session
    /// whenever one of the rows changes: a head draws these, so an unasked frame means what an
    /// answer means, and no protocol version moves for it.
    Settings { rows: Vec<SettingRow> },
    /// The answer to [`ClientFrame::ListJobs`]: the whole list as of now. Later
    /// changes arrive as [`crate::SessionEvent::JobSettled`], the way todos work.
    Jobs {
        session_id: String,
        jobs: Vec<JobEntry>,
        /// The session's monitors, live and ended - the monitors pane's rows and the composer
        /// edge's count, on the frame that already answers *what is this session running*.
        /// Defaulted, so an older daemon saying nothing reads as none.
        #[serde(default)]
        monitors: Vec<MonitorEntry>,
        /// The session's head seq when the list was built. A head that has seen a job event
        /// past it discards the list and asks again. 0 is a daemon that does not stamp.
        #[serde(default)]
        seq: u64,
    },
    /// The answer to [`ClientFrame::ListQueuedPrompts`]: every prompt still waiting in the
    /// session's queue, in the order it will run. A row whose turn has started is not here.
    QueuedPrompts {
        session_id: String,
        queued: Vec<QueuedPrompt>,
    },
    /// The session's shared selection: the answer to [`ClientFrame::GetSelection`], and the fan-out
    /// of every [`ClientFrame::SetSelection`] that landed. Not the record: nothing is logged.
    Selection {
        session_id: String,
        rev: u64,
        /// The heads' JSON, or `None` when there is none.
        #[serde(default)]
        selection: Option<String>,
        /// The identity of the head that wrote it, empty before any write.
        #[serde(default)]
        by: String,
        /// The write this answers, when it answers one.
        #[serde(default)]
        client_request_id: Option<String>,
        /// The write named a rev the store had moved past; this is what is stored.
        #[serde(default)]
        stale: bool,
    },
    /// The answer to [`ClientFrame::ListNotes`]: the standing notes, one row each, in the order the
    /// section carries them, because that order is what the prompt shows.
    StandingNotes {
        session_id: String,
        notes: Vec<NoteEntry>,
        /// The project's notes directory, which the pane watches even while it is empty.
        /// Defaulted, so an older daemon's frame reads as none.
        #[serde(default)]
        dir: Option<String>,
    },
    /// The answer to [`ClientFrame::ListSkills`]: what this session can be handed, in the order the
    /// index lists it, and never a body - a listing of bodies is not a listing. An empty list is an
    /// answer.
    Skills {
        session_id: String,
        skills: Vec<SkillRow>,
    },
    /// The answer to [`ClientFrame::ListMergeQueue`]: both queues as of now, every state, with each
    /// repository's lease and heartbeat.
    Queues {
        snapshot: crate::event::QueueSnapshot,
    },
    /// The answer to [`ClientFrame::RoomChat`]: the room `Response` as JSON, or `{"error": "..."}`
    /// when the coordinator is unreachable or the request is not a chat request.
    RoomChat {
        client_request_id: String,
        reply: serde_json::Value,
    },
    /// The answer to [`ClientFrame::Github`]: the seat's snapshot as its pane is drawn from it, or
    /// `{"error": "..."}` when the daemon holds no seat or the verb was not one it knows.
    Github {
        client_request_id: String,
        reply: serde_json::Value,
    },
    /// A chat message the coordinator pushed to the operator's seat, straight to every head that has
    /// chatted: the room `Message` as JSON and whether it names this reader. Unsolicited, so a head
    /// that merges it must recognise a `seq` its own poll already brought.
    RoomChatPushed {
        message: serde_json::Value,
        names_you: bool,
    },
    /// A pin or a reaction moved on a line the operator's room view draws: the room `Marks` as JSON
    /// ([`ROOM_MARKS_SINCE`]). Unsolicited, and the line's marks as they stand now, so a head
    /// applies it in place and needs no read.
    RoomChatMarkMoved {
        room: String,
        seq: u64,
        marks: serde_json::Value,
    },
    Peeked {
        session_id: String,
        dropped: u64,
        events: Vec<Envelope>,
        /// The session's rows, when the head asked for [`PeekShape::Rows`]. `Some` exactly when the
        /// request said `Rows`, so a head can tell which answer it asked for.
        #[serde(default)]
        snapshot: Option<Box<Snapshot>>,
    },
    /// A confirmation a head asked for, put in front of the heads that may answer it: the other
    /// half of [`ClientFrame::ModeConfirm`], and the only frame that asks a person.
    ModeConfirm {
        session_id: String,
        /// The daemon's own id for this request, which is also the name a [`Reply`] and the
        /// settle frame are correlated by.
        req_id: String,
        /// The point being confirmed, spelled as the requester spelled it (`allow-all`).
        name: String,
        /// Who asked, so the card can say so and the person can put it down to a machine rather
        /// than to their own keystroke.
        asked_by: String,
    },
    /// How a confirmation ended. To every head of the session, because the head that asked reads it
    /// as the answer and the rest must stop offering the card.
    ModeSettled {
        session_id: String,
        req_id: String,
        /// The asking head's own request id, so the head that asked can correlate the answer
        /// without having been told the `req_id` first, and everyone else reads `""`.
        #[serde(default)]
        client_request_id: String,
        name: String,
        applied: bool,
        /// `yes`, `no`, `nobody`, or `withdrawn`. Not the identity: a caller that needs *which*
        /// person said yes reads the session log. `nobody` is a point that needed no answer or an
        /// ask a newer one superseded; `withdrawn` is one the asker took back before anybody
        /// answered ([`ClientFrame::ModeWithdraw`]), which is a refusal and never a settlement.
        answer: String,
        said: String,
    },
    /// The answer to [`ClientFrame::FetchRows`], in ordinal order starting at `from`. Fewer rows
    /// than were asked for means the walk stopped - the session begins above `from`, or nothing
    /// could answer the next row - and a head must not read that as a shorter conversation.
    RowsFetched {
        session_id: String,
        /// The ordinal `rows[0]` occupies, echoed so a head places the page without counting.
        from: usize,
        rows: Vec<crate::view::SnapshotItem>,
        /// The transcript the page is a page OF, echoed from the ask. `null` is the session's own,
        /// which is what every daemon that predates the field answers: a head that asked about an
        /// earlier transcript must read a page it cannot place as *nothing came back* rather than
        /// splice another transcript's rows where the history goes.
        #[serde(default)]
        transcript: Option<String>,
    },
    /// The answer to [`ClientFrame::Search`]: the hits of one page, newest row first, and whether
    /// another page exists. `why` is a daemon that cannot search at all - one with no store - and
    /// is the sentence a head draws instead of a count of zero.
    Searched {
        /// The query, echoed: two searches in flight must not answer each other's question.
        query: String,
        #[serde(default)]
        session: Option<String>,
        #[serde(default)]
        from: usize,
        hits: Vec<SearchHit>,
        /// The scan stopped with more to find. A head asks again at `from + hits.len()`.
        #[serde(default)]
        more: bool,
        /// Rows looked at, so the answer says what it cost.
        #[serde(default)]
        scanned: usize,
        /// Sessions opened.
        #[serde(default)]
        sessions: usize,
        /// The sentence a daemon that cannot search says instead of an empty answer. Present and
        /// null on a daemon that could: an absent field and a field with no complaint are two
        /// facts, and a head must not read one as the other.
        why: Option<String>,
    },
    /// The answer to [`ClientFrame::FetchRow`]: a window of one row's body. `total` is the whole
    /// body's length, so a head knows what it has not been sent.
    RowFetched {
        session_id: String,
        /// The session ordinal that was asked for, echoed so the answer names its row.
        row: usize,
        /// Byte offset this window actually starts at.
        at: usize,
        /// The window itself, starting on a character boundary - a head cannot render half a glyph
        /// and the daemon is the side that knows the encoding.
        body: Option<String>,
        /// The whole body's length in bytes, so a head can say what is on either side.
        total: usize,
    },
    /// The bytes a head asked for, or that there are none: the answer to
    /// [`ClientFrame::FetchDiagnostic`]. `body: None` is *not recorded*, not *empty*.
    Diagnostic {
        request_id: String,
        kind: DiagnosticKind,
        body: Option<String>,
        /// Bytes the field holds, or 0 when there is none. Present rather than inferred, because a
        /// length computed from `body` cannot tell *empty* from *absent* either.
        total: usize,
    },
    /// The model's proposed `!` completions: the answer to [`ClientFrame::SuggestShell`]. `lines`
    /// are candidate shell lines, `!` first, and an empty list is a completed answer.
    ShellSuggestions {
        client_request_id: String,
        prefix: String,
        lines: Vec<String>,
    },
    /// One appended event, in seq order, with no gaps between consecutive frames.
    Event(Envelope),
    /// The head's queue overflowed, or its resume gap was too large. Not an error: the head
    /// resets to the enclosed snapshot and carries on from `snapshot.seq + 1`.
    Resync {
        reason: String,
        dropped: u64,
        snapshot: Box<Snapshot>,
        scrubbed: ScrubReport,
    },
    /// A command was serialized and applied.
    Accepted {
        client_request_id: String,
        /// The seq at which its effect is visible.
        seq: u64,
        note: String,
    },
    /// A command was refused. Both numbers travel so the head can say what it was
    /// looking at when it acted.
    Rejected {
        client_request_id: String,
        reason: String,
        expected_seq: u64,
        actual_seq: u64,
    },
    /// The daemon is going away. Detach is not abort; this is the case that is.
    Bye { reason: String },
    /// What this session's panes are running, or nothing: the answer to
    /// [`ClientFrame::TermStatus`]. An empty list is not a refusal, it is no pane.
    TermStatus { panes: Vec<PaneBrief> },
    /// The pane you asked to attach to, and what is running in it: the answer to a
    /// [`ClientFrame::TermOpen`] whose line is the bare verb.
    TermAttached {
        pane: u32,
        command: String,
        opened: bool,
    },
    /// A pane's program wrote these bytes: the up direction of the pane's byte stream. Raw, because
    /// the head's half of this pair is a terminal emulator.
    TermOutput { pane: u32, bytes: Vec<u8> },
    /// The pane is over, and this is why. Written once per pane, and it answers a
    /// [`ClientFrame::TermOpen`] as much as it ends one.
    TermEnded { pane: Option<u32>, reason: String },
}

/// Why a `Rejected` was sent, as a stable code a head can branch on.
pub const REJECT_STALE_SEQ: &str = "stale expected_seq";
/// The `note` on a prompt accepted with nothing unusual about it. A head has a reason to
/// recognise it: it tells the operator their line arrived.
pub const NOTE_PROMPT_QUEUED: &str = "queued as a user item";
/// The `note` on a `/compact` accepted with nothing unusual about it. Distinct from
/// [`NOTE_PROMPT_QUEUED`], because a compaction has its own progress to report.
pub const NOTE_COMPACT_QUEUED: &str = "queued after the running turn";
/// The `note` on a `Stop` this daemon is about to honour: the only `Accepted` a head treats as
/// more than bookkeeping.
pub const NOTE_STOPPING: &str = "stopping";
/// The `note` on a `CloseSession` this daemon accepted: one session is going and the daemon is
/// staying, which is its own word rather than a `Stop`.
pub const NOTE_SESSION_CLOSED: &str = "session closed";
pub const REJECT_UNKNOWN_DECISION: &str = "no such open decision";
/// An answer arrived after the decision's deadline had closed it: it settled nothing and
/// nothing ran. It begins [`REJECT_UNKNOWN_DECISION`] because the decision IS no longer open, and a
/// head that reads that as *do not put the card back* must read this so too; the rest says when.
pub const REJECT_EXPIRED_DECISION: &str = "no such open decision: expired";
pub const REJECT_READ_ONLY: &str = "this head declared can_decide: false";
/// A bridge seat answered a permission card of a session no package started. A seat may answer
/// cards only for the sessions it started; the operator's own sessions are theirs to decide.
pub const REJECT_NOT_A_PACKAGE: &str =
    "a bridge seat answers permission cards only for sessions it started";
/// A `Switch` or an `Attach` named a session this daemon does not hold. Refused by name rather
/// than answered with the default session: a typo that seats you in somebody else's conversation
/// looks exactly like a working attach to an empty one, and you find out by prompting into it.
pub const REJECT_UNKNOWN_SESSION: &str = "no such session";
/// A `ResumeSession` named a session that is in neither the daemon nor the store. Distinct from
/// [`REJECT_UNKNOWN_SESSION`], which is about a session that never existed.
pub const REJECT_NOT_IN_STORE: &str = "no such session in the store";
/// A `ResumeSession` named a session another live process holds open. The daemon asked cannot
/// write it and did not open it; the sentence after the code names the holder and the way in, and a
/// head must not turn the refusal into a wait. See `registry::held_elsewhere`.
pub const REJECT_HELD_ELSEWHERE: &str = "held by another daemon";

/// What a [`ServerFrame::Bye`] says about why it was said. One place writes these and one place
/// reads them back, because on the socket the four endings are indistinguishable - a frame and a
/// closed connection - and a head must do opposite things with them: a daemon going for good ends
/// the session's wait, and one handing its sessions to the next build is a pause the session
/// survives. Before this vocabulary existed every one of them said [`SHUTTING_DOWN`], so a bridge
/// told its holder that an idle package had failed each time its daemon took a new build.
pub mod bye {
    /// The daemon is going away and none of its sessions are coming back on its own.
    pub const SHUTTING_DOWN: &str = "daemon shutting down";
    /// The daemon is going so that the build installed on disk can take its sessions up. The build
    /// follows these words; [`updated`] writes them and [`handover`] reads the build back.
    pub const UPDATED: &str = "daemon updated to ";
    /// The daemon is restarting itself - a fresh scope, or the launcher's `--restart` - on the build
    /// it is already running. Said as itself and NOT as a handover: whoever restarts it is the
    /// holder's next call (`Registry::close_for_restart`), and a head that raced that restart by
    /// starting a daemon of its own would be the bridge placing a daemon the launcher was about to
    /// place. The word is still worth having: an idle package's holder reads `daemon restarting`
    /// where it used to read `daemon shutting down`.
    pub const RESTARTING: &str = "daemon restarting";
    /// This one session closed. The daemon stayed up and every other session kept its head.
    pub const SESSION_CLOSED: &str = "session closed";
    /// This one session was archived: put out of sight, rows intact, reopenable by id.
    pub const SESSION_ARCHIVED: &str = "session archived";

    /// The goodbye of a daemon handing its sessions to `build`. The same sentence the reopened
    /// session is told in its own transcript, so the holder and the package read one fact.
    pub fn updated(build: &str) -> String {
        format!("{UPDATED}{build}")
    }

    /// Whether this goodbye hands the session to another build: the daemon named the build it is
    /// leaving the sessions to, so a head keeps its seat, sits back in, and says one quiet line
    /// about that build instead of reporting an ending.
    ///
    /// Nothing else is one. A head may not invent a handover that was not said, so an older daemon's
    /// [`SHUTTING_DOWN`], a [`RESTARTING`] whose daemon the holder restarts itself, a socket that
    /// died with no goodbye at all, and a refusal that names another daemon are read as the ends
    /// they have always been read as.
    pub fn handover(reason: &str) -> Option<String> {
        let build = reason.strip_prefix(UPDATED)?;
        (!build.is_empty()).then(|| build.to_string())
    }

    /// Whether this goodbye is the SESSION ending rather than the daemon failing it: the holder of
    /// a session that finished, was closed or was archived is told nothing alarming, because
    /// nothing went wrong.
    pub fn ends_the_session(reason: &str) -> bool {
        reason == SESSION_CLOSED || reason == SESSION_ARCHIVED
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod wire_since;

#[cfg(test)]
mod skew_tests {
    use super::protocol_skew;

    /// The sentence says nothing when the two match, and the direction when they do not, because
    /// the two directions are different answers to a person asking whether their head is old.
    #[test]
    fn a_match_says_nothing_and_a_skew_names_its_direction() {
        assert_eq!(protocol_skew(22, 22), None);

        let newer = protocol_skew(24, 22).expect("a newer daemon is worth a sentence");
        assert!(newer.contains("24") && newer.contains("22"), "{newer}");
        assert!(newer.contains("NEWER"), "{newer}");
        assert!(
            newer.contains("skipped"),
            "it must say what the head will do about the frames: {newer}"
        );

        let older = protocol_skew(20, 22).expect("an older daemon is worth a sentence");
        assert!(older.contains("OLDER"), "{older}");
        assert!(
            older.contains("closing the socket"),
            "the older case is quiet until it is fatal, so it has to say so: {older}"
        );

        // Two situations, two sentences: a test that only checked `!= None` would pass on a
        // function that said the same wrong thing twice.
        assert_ne!(newer, older);
        // Neither of them tells anybody to leave. A skew is usually survivable, and exiting here
        // would be the failure that argument is against.
        for s in [newer, older] {
            assert!(!s.contains("quit"), "{s}");
        }
    }
}

#[cfg(test)]
mod the_door_verbs_transform {
    use super::*;

    /// The hyphen is a keyboard transform and the wire keeps the tool's name. Asserted against
    /// [`HEAD_RUN_TOOLS`] itself, so a new door verb says what its typed spelling is without
    /// anybody writing it down twice.
    #[test]
    fn every_door_tool_has_a_hyphened_verb_and_the_tool_keeps_its_own_name() {
        for tool in HEAD_RUN_TOOLS {
            let verb = head_run_verb(tool);
            assert!(!verb.contains('_'), "`/{verb}` still needs the shift key");
            // The wire is unmoved: the tool's own spelling answers, and the transform is
            // `_` to `-` and nothing else.
            assert_eq!(head_run_tool(&verb, &HEAD_RUN_TOOLS), Some(tool));
            assert_eq!(head_run_tool(tool, &HEAD_RUN_TOOLS), Some(tool));
        }
        assert_eq!(head_run_verb("web_search"), "web-search");
        assert_eq!(head_run_verb("read"), "read", "no underscore, no change");
    }

    /// Both spellings are one verb, and case does not matter: an operator who types what the
    /// daemon calls it should not be told they are wrong, and a slash verb is typed by a hand.
    #[test]
    fn the_underscore_spelling_is_accepted_and_resolves_to_the_same_tool() {
        for typed in [
            "web_fetch",
            "web-fetch",
            "Web-Fetch",
            "WEB_FETCH",
            " web_fetch ",
        ] {
            assert_eq!(
                head_run_tool(typed, &HEAD_RUN_TOOLS),
                Some("web_fetch"),
                "`{typed}`"
            );
        }
        // And a name that is not a door tool resolves to nothing, however it is spelled: the
        // transform must not turn an unknown word into a known one.
        for typed in ["bash", "write", "web-push", "re-ad", "read_"] {
            assert_eq!(head_run_tool(typed, &HEAD_RUN_TOOLS), None, "`{typed}`");
        }
    }

    /// `read_` and `read` are not the same word. The transform maps `_` to `-` on both sides of
    /// the comparison, so a trailing underscore becomes a trailing hyphen and no longer matches -
    /// which is right: accepting it would mean accepting anything one edit away from anything.
    #[test]
    fn the_transform_is_exact_and_not_fuzzy() {
        assert_eq!(head_run_tool("read-", &HEAD_RUN_TOOLS), None);
        assert_eq!(head_run_tool("re", &HEAD_RUN_TOOLS), None);
        assert_eq!(head_run_tool("", &HEAD_RUN_TOOLS), None);
    }
}
