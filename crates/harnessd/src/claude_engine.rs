//! Claude Code as a session's engine: one long-lived `claude -p` in stream-json mode per session,
//! its output mapped to this session's rows and events. Claude Code runs its own tools, so nothing
//! here executes a call; letibot keeps the record, the heads, Stop and the cards.
//!
//! [`Mapper`] is the pure half: one stream-json line in, what it means out. Message lines go
//! through the importer's [`LineReader`], so a live row and a row read back from Claude Code's own
//! transcript are the same row. [`Proc`] is the process, [`reap_verdict`] its idle rule, and the
//! card builders turn a `can_use_tool` ask into this session's own card and an answer back.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_claude::{Event, LineReader};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::event::{DecisionOption, OnTimeout, OptionKind};
use letibot_sessionlog::hub::Reply;
use letibot_tools::builtins::grep::FILE_CEILING;
use letibot_tools::edit_preview::preview;
use letibot_transcript::{ToolEditExcerpt, TranscriptItem, UserPart, blob, media};
use letibot_turn::DeltaTarget;
use serde_json::{Value, json};

/// Which engine a session's turns run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    /// letibot's own round loop against the configured model door.
    #[default]
    Letibot,
    /// A `claude -p` process this daemon owns.
    Claude,
}

impl Engine {
    pub fn parse(word: &str) -> Result<Engine, String> {
        match word {
            "letibot" => Ok(Engine::Letibot),
            "claude" => Ok(Engine::Claude),
            other => Err(format!(
                "--engine {other}: the engines are `letibot` and `claude`"
            )),
        }
    }
}

/// The picker's line for Claude Code.
pub const FACTS: &str =
    "Claude Code (`claude -p`): runs its own tools, on the operator's Claude plan";

/// What a session may never run, as Claude Code rule patterns: under `-p` auto mode these ran
/// without an ask. Refused by rule before the classifier sees them.
pub const DENY: &[&str] = &[
    "Bash(git push --force:*)",
    "Bash(git push -f:*)",
    "Bash(git push --force-with-lease:*)",
    "Bash(curl * | sh)",
    "Bash(* | sh)",
    "Bash(* | bash)",
];

/// Claude Code's own `--effort` levels. Not letibot's scale: it has no `off`, and `xhigh` is a level
/// of its own.
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// An effort word as `--effort` takes it; `default` is `None`, the model's own level.
pub fn effort(word: &str) -> Result<Option<String>, String> {
    let w = word.trim().to_ascii_lowercase();
    match w.as_str() {
        "default" => Ok(None),
        w if EFFORTS.contains(&w) => Ok(Some(w.to_string())),
        _ => Err(format!(
            "`{word}` is not an effort Claude Code takes; they are default, {}",
            EFFORTS.join(", ")
        )),
    }
}

/// Claude Code's `--permission-mode` for a letibot approval point. Asks become this session's
/// cards. Bypass only where the point's boundary is structural (a VM); a consented allow-all on this
/// box runs auto mode with the deny list, and an unknown point asks.
pub fn permission_mode(mode: &letibot_tools::mode::Mode) -> &'static str {
    use letibot_tools::mode::Boundary;
    match mode.name {
        "read-only" => "plan",
        "always-ask" => "default",
        "writes allowed" => "acceptEdits",
        "automode" | "automode-edits" => "auto",
        _ if mode.boundary == Boundary::Structural => "bypassPermissions",
        n if n.starts_with("allow-all") => "auto",
        _ => "default",
    }
}

/// A `/models` word or a stored choice naming Claude Code: `claude[/model][#session-uuid]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    /// Claude Code's own `--model`; `None` is its default.
    pub model: Option<String>,
    /// An existing Claude Code session to resume under its own id, rather than one derived from
    /// the letibot session's id: how a terminal session is handed over.
    pub session: Option<String>,
}

impl Choice {
    pub fn parse(word: &str) -> Option<Choice> {
        let (head, session) = match word.split_once('#') {
            Some((h, s)) => (h, Some(s.trim().to_ascii_lowercase())),
            None => (word, None),
        };
        if session
            .as_deref()
            .is_some_and(|s| !letibot_claude::is_session_id(s))
        {
            return None;
        }
        let model = match head.split_once('/') {
            Some(("claude", m)) => Some(m.trim().to_string()).filter(|m| !m.is_empty()),
            None if head == "claude" => None,
            _ => return None,
        };
        Some(Choice { model, session })
    }

    pub fn name(&self) -> String {
        let mut s = match &self.model {
            Some(m) => format!("claude/{m}"),
            None => "claude".to_string(),
        };
        if let Some(id) = &self.session {
            s.push('#');
            s.push_str(id);
        }
        s
    }
}

/// Whether this box can run the engine: a `claude` on `PATH`. Read at each ask, so the answer is
/// the `PATH` the process would be started with.
pub fn available() -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(d.join("claude"))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

/// The points a Claude Code child may be held at: the ones where a model or nobody answers, since
/// Claude Code answers its own calls in its auto mode.
const CHILD_POINTS: &[&str] = &["automode", "automode-edits", "allow-all"];

/// What a session on this engine would be seated as, for [`seat_refusal`].
#[derive(Debug, Clone, Copy)]
pub struct Seat<'a> {
    /// 0 for a root, 1 for a root's child.
    pub depth: u32,
    /// Its access was narrowed (`access`, a role's, or an inherited downgrade).
    pub narrowed: bool,
    /// Its tools run on this box, outside any VM.
    pub here: bool,
    /// The approval point it is held at.
    pub point: &'a str,
}

/// Why a session cannot run on Claude Code, or `None`. Claude Code runs its own tools on this box
/// with the network and the operator's login, so a seat that has neither must not reach it: a
/// child of a child, a narrowed one, one in a VM or elsewhere, a child held where a person answers.
pub fn seat_refusal(seat: Seat<'_>) -> Option<String> {
    let why = if seat.depth > 1 {
        "its parent is itself a subagent, a tight seat with no network and no secrets, and Claude \
         Code would run with both"
            .to_string()
    } else if seat.narrowed {
        "its access is narrowed, and Claude Code runs every tool it has".to_string()
    } else if !seat.here {
        "its tools are placed in a VM or on another machine, and Claude Code runs its tools on \
         this box"
            .to_string()
    } else if seat.depth == 1 && !CHILD_POINTS.contains(&seat.point.split(' ').next().unwrap_or(""))
    {
        format!(
            "it is held at `{}`, where a person answers, and Claude Code answers its own calls in \
             auto mode; a Claude Code child needs a parent at automode or allow-all",
            seat.point
        )
    } else if !available() {
        "this box has no `claude` on PATH".to_string()
    } else {
        return None;
    };
    Some(format!("not on Claude Code: {why}"))
}

/// What one stream-json line means for the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A model call of the main conversation began: a turn is under way.
    TurnOpened,
    /// A piece of text, thought or call arguments still being written.
    Delta(DeltaTarget, String),
    /// A row of the main conversation.
    Row(TranscriptItem),
    /// A row of a subagent's conversation, under the `Agent` call that started it.
    Child {
        parent: String,
        item: TranscriptItem,
    },
    /// Background work opened or settled: a background agent, a shell, a monitor.
    Task { id: String, open: bool },
    /// A background agent settled: its `Agent` call, and the summary Claude Code gave it.
    AgentDone { call: String, summary: String },
    /// A permission ask: Claude Code waits on stdin for the answer.
    Approval(Ask),
    /// Claude Code named the model answering: its real context window, from the stream.
    Model { model: String, window: u64 },
    /// The permission mode Claude Code says it runs at: at `init`, and when it moves by itself.
    Mode(String),
    /// Claude Code says whether it is idle. A background agent keeps it from idle, a shell does not.
    State { idle: bool },
    /// One answer's end. Words queued behind it are answered next, before Claude Code is idle.
    Finished(Finish),
}

/// One `can_use_tool` ask.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub request_id: String,
    pub tool: String,
    pub input: Value,
    pub tool_use_id: String,
    pub description: String,
    /// Claude Code's own rules for "allow always", answered back on that choice.
    pub suggestions: Value,
    /// What was said to the questions of an `AskUserQuestion` before the one now asked, in order;
    /// `None` is one the operator chose not to answer.
    pub answered: Vec<Option<String>>,
}

/// The `result` line: how the turn ended and what it cost, in Claude Code's own counts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Finish {
    pub subtype: String,
    pub is_error: bool,
    pub text: String,
    pub cost_usd: Option<f64>,
    pub input_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output_tokens: u64,
    pub duration_ms: u64,
}

impl Finish {
    /// This answer and the one that ran on from it, as one ending: the counts add up, and the last
    /// one says how it ended. The cost is a running total already.
    pub fn then(self, next: Finish) -> Finish {
        Finish {
            cost_usd: next.cost_usd.or(self.cost_usd),
            input_tokens: self.input_tokens + next.input_tokens,
            cache_read: self.cache_read + next.cache_read,
            cache_write: self.cache_write + next.cache_write,
            output_tokens: self.output_tokens + next.output_tokens,
            duration_ms: self.duration_ms + next.duration_ms,
            ..next
        }
    }
}

/// The line-by-line reader. One per session process: a result names its call by id, and the call
/// was on an earlier line.
pub struct Mapper {
    sid: String,
    main: LineReader,
    children: HashMap<String, LineReader>,
    /// Background agents by task id, to their `Agent` call: the notification that ends one names
    /// the task, and only its start says it was an agent.
    agents: HashMap<String, String>,
    /// The model Claude Code named at `init`, to match the `modelUsage` entry a `result` carries.
    model: Option<String>,
}

impl Mapper {
    pub fn new(claude_id: &str) -> Mapper {
        Mapper {
            sid: claude_id.to_string(),
            main: LineReader::new(),
            children: HashMap::new(),
            agents: HashMap::new(),
            model: None,
        }
    }

    pub fn line(&mut self, raw: &str) -> Vec<Out> {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        match v["type"].as_str().unwrap_or("") {
            "stream_event" => stream_event(&v).into_iter().collect(),
            "assistant" | "user" => self.message(raw, &v),
            "control_request" => approval(&v).map(Out::Approval).into_iter().collect(),
            "result" => self.result(&v),
            "system" => {
                let model = self.init_model(&v);
                let done = self.agent_done(&v);
                let mode = v["permissionMode"].as_str().map(|m| Out::Mode(m.into()));
                let state = (v["subtype"] == "session_state_changed").then(|| Out::State {
                    idle: v["state"] == "idle",
                });
                model
                    .into_iter()
                    .chain(mode)
                    .chain(state)
                    .chain(task(&v))
                    .chain(done)
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// A background agent's own notification, which is the only place its end is said.
    fn agent_done(&mut self, v: &Value) -> Option<Out> {
        let task_id = v["task_id"].as_str()?;
        match v["subtype"].as_str()? {
            "task_started" if v["task_type"] == "local_agent" => {
                let call = v["tool_use_id"].as_str()?;
                self.agents.insert(task_id.to_string(), call.to_string());
                None
            }
            "task_notification" => {
                let call = self.agents.remove(task_id)?;
                let summary = v["summary"]
                    .as_str()
                    .or(v["description"].as_str())
                    .unwrap_or("finished")
                    .to_string();
                Some(Out::AgentDone { call, summary })
            }
            _ => None,
        }
    }

    /// The model and context window a `system` `init` line names.
    fn init_model(&mut self, v: &Value) -> Option<Out> {
        if v["subtype"] != "init" {
            return None;
        }
        let model = v["model"].as_str()?;
        let window = v["contextWindow"]
            .as_u64()
            .filter(|w| *w > 0)
            .unwrap_or_else(|| model_window(model));
        self.model = Some(model.to_string());
        Some(Out::Model {
            model: model.to_string(),
            window,
        })
    }

    /// A `result` line: its model's window and the turn's ending.
    fn result(&mut self, v: &Value) -> Vec<Out> {
        let mut out = Vec::new();
        if let Some((model, window)) = self.result_model(v) {
            self.model = Some(model.clone());
            out.push(Out::Model { model, window });
        }
        out.push(Out::Finished(finish(v)));
        out
    }

    /// The model and window a `result` reports in `modelUsage`; the one named at `init` wins.
    fn result_model(&self, v: &Value) -> Option<(String, u64)> {
        let usage = v
            .get("modelUsage")
            .or_else(|| v.get("model_usage_since_last_result"))
            .and_then(Value::as_object)?;
        let entry = self
            .model
            .as_deref()
            .and_then(|m| usage.get_key_value(m))
            .or_else(|| {
                usage
                    .iter()
                    .find(|(_, u)| u["contextWindow"].as_u64().is_some_and(|w| w > 0))
            })
            .or_else(|| usage.iter().next())?;
        let (model, u) = entry;
        let window = u["contextWindow"]
            .as_u64()
            .filter(|w| *w > 0)
            .unwrap_or_else(|| model_window(model));
        Some((model.clone(), window))
    }

    fn message(&mut self, raw: &str, v: &Value) -> Vec<Out> {
        let parent = v["parent_tool_use_id"].as_str().map(str::to_string);
        let reader = match &parent {
            None => &mut self.main,
            Some(p) => self.children.entry(p.clone()).or_default(),
        };
        let mut rows = Vec::new();
        reader.line(&self.sid, 0, raw, &mut |e| {
            if let Event::Row(r) = e {
                rows.push(r.item);
            }
        });
        rows.into_iter()
            .map(|item| match &parent {
                None => Out::Row(item),
                Some(p) => Out::Child {
                    parent: p.clone(),
                    item,
                },
            })
            .collect()
    }
}

/// A partial message's delta, or the start of a main-conversation model call. A subagent's
/// partials are not drawn as the main answer.
fn stream_event(v: &Value) -> Option<Out> {
    if !v["parent_tool_use_id"].is_null() {
        return None;
    }
    let e = &v["event"];
    match e["type"].as_str()? {
        "message_start" => return Some(Out::TurnOpened),
        "content_block_delta" => {}
        _ => return None,
    }
    let d = &e["delta"];
    let (target, text) = match d["type"].as_str()? {
        "text_delta" => (DeltaTarget::Text, d["text"].as_str()?),
        "thinking_delta" => (DeltaTarget::Reasoning, d["thinking"].as_str()?),
        "input_json_delta" => (DeltaTarget::ToolCall, d["partial_json"].as_str()?),
        _ => return None,
    };
    (!text.is_empty()).then(|| Out::Delta(target, text.to_string()))
}

/// `task_started` opens background work and `task_notification` settles it. A task a subagent owns
/// is the subagent's, and its notification is not the session's.
fn task(v: &Value) -> Option<Out> {
    if v["owned_by_subagent"].as_bool() == Some(true) {
        return None;
    }
    let id = v["task_id"].as_str()?.to_string();
    match v["subtype"].as_str()? {
        // A foreground call is a task too; only work that outlives the turn counts.
        "task_started" if v["is_backgrounded"].as_bool() != Some(false) => {
            Some(Out::Task { id, open: true })
        }
        "task_notification" => Some(Out::Task { id, open: false }),
        _ => None,
    }
}

fn approval(v: &Value) -> Option<Ask> {
    let r = &v["request"];
    if r["subtype"] != "can_use_tool" {
        return None;
    }
    Some(Ask {
        request_id: v["request_id"].as_str()?.to_string(),
        tool: r["tool_name"].as_str().unwrap_or("tool").to_string(),
        input: r["input"].clone(),
        tool_use_id: r["tool_use_id"].as_str().unwrap_or("").to_string(),
        description: r["description"].as_str().unwrap_or("").to_string(),
        suggestions: r["permission_suggestions"].clone(),
        answered: Vec::new(),
    })
}

/// Claude Code's context window for a model when its stream carried no `contextWindow` field.
/// The result's own `modelUsage.<model>.contextWindow` wins; this table answers for an init line
/// or an older CLI: the 1M-context Opus 5 models, and 200k for every other model it runs.
pub fn model_window(model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("[1m]") || m.starts_with("claude-opus-5") {
        1_000_000
    } else {
        200_000
    }
}

/// Claude Code reports `total_cost_usd` as a lifetime total over the whole Claude Code session,
/// not one turn's bill. On a transcript this daemon resumed or forked, the first total it sees is
/// the baseline; on a fresh session the first total is what this daemon spent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spend {
    fresh: bool,
    baseline: Option<f64>,
    latest: Option<f64>,
}

impl Spend {
    pub fn new(carries_history: bool) -> Spend {
        Spend {
            fresh: !carries_history,
            baseline: None,
            latest: None,
        }
    }

    /// One result's cumulative total: the micro-USD this daemon spent on it, and the lifetime total.
    pub fn observe(&mut self, total_usd: f64) -> (u64, u64) {
        let micros = |usd: f64| (usd.max(0.0) * 1_000_000.0).round() as u64;
        let lifetime = micros(total_usd);
        let delta = match self.latest {
            Some(last) => total_usd - last,
            None if self.fresh => total_usd,
            None => {
                self.baseline = Some(total_usd);
                0.0
            }
        };
        self.latest = Some(total_usd);
        (micros(delta), lifetime)
    }

    /// The first cumulative total this daemon saw, once it has seen one.
    pub fn baseline(&self) -> Option<f64> {
        self.baseline
    }
}

fn finish(v: &Value) -> Finish {
    let u = &v["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    Finish {
        subtype: v["subtype"].as_str().unwrap_or("").to_string(),
        is_error: v["is_error"].as_bool().unwrap_or(false),
        text: v["result"].as_str().unwrap_or("").to_string(),
        cost_usd: v["total_cost_usd"].as_f64(),
        input_tokens: n("input_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
        output_tokens: n("output_tokens"),
        duration_ms: v["duration_ms"].as_u64().unwrap_or(0),
    }
}

/// The opening line on the context rows the daemon put before the words: context, never the
/// operator's own say-so.
pub const CONTEXT_MARK: &str = "[letibot context, not the operator's words]";

/// The biggest picture sent. Claude Code scales a picture down itself before its request, and was
/// checked to take one of this size; past it nothing says what it does.
pub const MAX_PICTURE_BYTES: u64 = 20 * 1024 * 1024;

/// The picture types the Messages API takes.
const PICTURE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// A picture as Claude Code's `image` block carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub media_type: String,
    pub base64: String,
}

/// The pictures among `parts`, in order, and one line for each that cannot be sent, saying why.
pub fn pictures<'a>(parts: impl Iterator<Item = &'a UserPart>) -> (Vec<Picture>, Vec<String>) {
    let (mut sent, mut refused) = (Vec::new(), Vec::new());
    let images = parts.filter_map(|p| match p {
        UserPart::Image {
            media_type,
            data_ref,
        } => Some((media_type, data_ref)),
        _ => None,
    });
    for (i, (media_type, data_ref)) in images.enumerate() {
        match picture(media_type, data_ref) {
            Ok(p) => sent.push(p),
            Err(why) => refused.push(format!(
                "[picture {} was not sent to Claude Code: {why}]",
                i + 1
            )),
        }
    }
    (sent, refused)
}

fn picture(media_type: &str, data_ref: &str) -> Result<Picture, String> {
    if !PICTURE_TYPES.contains(&media_type) {
        return Err(format!(
            "it takes png, jpeg, gif and webp, not {media_type}"
        ));
    }
    let gone = || "its bytes are not on this box any more".to_string();
    let id = blob::data_ref_blob(data_ref);
    // The size first: a picture that is refused is never read into memory.
    let bytes = match id {
        Some(id) => blob::path_of(id)
            .and_then(|p| std::fs::metadata(p).ok())
            .ok_or_else(gone)?
            .len(),
        None => {
            let payload = media::wire_payload(data_ref).trim_end_matches('=');
            payload.len() as u64 * 3 / 4
        }
    };
    if bytes > MAX_PICTURE_BYTES {
        return Err(format!(
            "{:.1} MiB, and it takes up to {} MiB",
            bytes as f64 / (1024.0 * 1024.0),
            MAX_PICTURE_BYTES / (1024 * 1024)
        ));
    }
    let base64 = match id {
        Some(id) => blob::base64_of(id).ok_or_else(gone)?,
        None => media::wire_payload(data_ref).to_string(),
    };
    if base64.is_empty() {
        return Err("it is empty".into());
    }
    Ok(Picture {
        media_type: media_type.to_string(),
        base64,
    })
}

/// The user line a prompt is written as: the context rows as one marked block, then the words, in
/// one message, so Claude Code reads them as one turn.
pub fn user_message(context: &[String], words: &str) -> String {
    user_message_with(context, words, &[])
}

/// [`user_message`] with pictures after the words, in order: the words name them by their chips.
pub fn user_message_with(context: &[String], words: &str, pictures: &[Picture]) -> String {
    let mut blocks = Vec::new();
    let context: Vec<&str> = context
        .iter()
        .map(String::as_str)
        .filter(|c| !c.trim().is_empty())
        .collect();
    if !context.is_empty() {
        blocks.push(
            json!({"type": "text", "text": format!("{CONTEXT_MARK}\n{}", context.join("\n\n"))}),
        );
    }
    if !words.trim().is_empty() || (blocks.is_empty() && pictures.is_empty()) {
        blocks.push(json!({"type": "text", "text": words}));
    }
    blocks.extend(pictures.iter().map(|p| {
        json!({"type": "image", "source":
            {"type": "base64", "media_type": p.media_type, "data": p.base64}})
    }));
    json!({"type": "user", "message": {"role": "user", "content": blocks}}).to_string()
}

/// A plain prompt, as one text.
pub fn user_line(text: &str) -> String {
    user_message(&[], text)
}

/// Stop: ends the turn in flight. Claude Code also stops background agents on it.
pub fn interrupt_line(request_id: &str) -> String {
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "interrupt"}})
    .to_string()
}

/// Moves a running process to another `--permission-mode`: the session's point changed.
pub fn set_mode_line(request_id: &str, mode: &str) -> String {
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "set_permission_mode", "mode": mode}})
    .to_string()
}

/// The answer to a `can_use_tool` ask. An allow echoes the input as asked: an empty
/// `updatedInput` would replace it.
pub fn approval_line(request_id: &str, allow: bool, input: &Value, message: &str) -> String {
    let answer = if allow {
        json!({"behavior": "allow", "updatedInput": input})
    } else {
        json!({"behavior": "deny", "message": message})
    };
    control_response(request_id, answer)
}

fn control_response(request_id: &str, answer: Value) -> String {
    json!({"type": "control_response",
           "response": {"subtype": "success", "request_id": request_id, "response": answer}})
    .to_string()
}

/// How long a permission ask waits for a person before it is denied. A question and a plan wait.
pub const ASK_PATIENCE: Duration = Duration::from_secs(10 * 60);

/// What kind of card an ask is: a gate, or the model asking the operator something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    Permission,
    Question,
    Plan,
}

impl Ask {
    pub fn kind(&self) -> AskKind {
        match self.tool.as_str() {
            "AskUserQuestion" => AskKind::Question,
            "ExitPlanMode" => AskKind::Plan,
            _ => AskKind::Permission,
        }
    }

    /// The card's id on this session's hub. Each further question of a set is a card of its own.
    pub fn req_id(&self) -> String {
        match self.answered.len() {
            0 => format!("cc-{}", self.request_id),
            n => format!("cc-{}-q{}", self.request_id, n + 1),
        }
    }

    /// The questions of an `AskUserQuestion`.
    fn questions(&self) -> &[Value] {
        self.input["questions"]
            .as_array()
            .map_or(&[], Vec::as_slice)
    }

    /// The question now asked, as the card words it: its place in the set, and whether it takes
    /// several labels, since the card itself offers one row or free words.
    fn question_summary(&self) -> String {
        let (n, of) = (self.answered.len(), self.questions().len());
        let q = &self.input["questions"][n];
        let mut notes = Vec::new();
        if of > 1 {
            notes.push(format!("question {} of {of}", n + 1));
        }
        if q["multiSelect"] == true {
            notes.push("pick any: one row, or type several separated by commas".to_string());
        }
        let text = q["question"].as_str().unwrap_or("Claude Code asks");
        match notes.is_empty() {
            true => text.to_string(),
            false => format!("{text} ({})", notes.join("; ")),
        }
    }

    /// What `reply` says to question `n`, in the words Claude Code is given; `None` is no answer.
    fn said_to(
        &self,
        n: usize,
        reply: &letibot_sessionlog::question::QuestionAnswer,
    ) -> Option<String> {
        let q = &self.input["questions"][n];
        if reply.abstain {
            return None;
        }
        let label = |i: usize| q["options"][i]["label"].as_str().map(str::to_string);
        match (reply.option.and_then(label), &reply.free, &reply.note) {
            (Some(p), _, Some(note)) => Some(format!("{p} ({note})")),
            (Some(p), _, None) => Some(p),
            (None, Some(f), _) if q["multiSelect"] == true => Some(picked_labels(q, f)),
            (None, Some(f), _) => Some(f.clone()),
            _ => None,
        }
    }

    /// Take the answer to a question that is not the set's last: the next card is then this ask's.
    /// `false` when `reply` settles the ask, and [`Ask::answer_line`] writes it.
    pub fn next_question(&mut self, reply: &Reply) -> bool {
        let Reply::Question(q) = reply else {
            return false;
        };
        let n = self.answered.len();
        if self.kind() != AskKind::Question || n + 1 >= self.questions().len() {
            return false;
        }
        self.answered.push(self.said_to(n, q));
        true
    }

    /// The one thing being decided: the command, the path, else the input itself.
    fn target(&self) -> String {
        for k in ["command", "file_path", "path", "url", "pattern"] {
            if let Some(s) = self.input[k].as_str() {
                return s.to_string();
            }
        }
        self.input.to_string().chars().take(400).collect()
    }

    /// What an `Edit`, `Write` or `MultiEdit` would change, read from the file as it is now, by the
    /// preview letibot's own cards are drawn from. Empty for any other tool, and for a file that is
    /// not a plain one of a size the tools open.
    pub fn edits(&self, cwd: &Path) -> Vec<ToolEditExcerpt> {
        let Some(path) = self.input["file_path"].as_str() else {
            return Vec::new();
        };
        let file = cwd.join(path);
        let read = |_: &str| match std::fs::metadata(&file) {
            Ok(m) if m.is_file() && m.len() <= FILE_CEILING => {
                std::fs::read(&file).map(Some).map_err(|e| e.to_string())
            }
            Ok(_) => Err("not a file a card can draw".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        };
        let shown = file
            .strip_prefix(cwd)
            .unwrap_or(&file)
            .display()
            .to_string();
        let mut args = self.input.clone();
        args["path"] = json!(shown);
        let tool = match self.tool.as_str() {
            "Write" => "write",
            // Claude Code makes a file with an edit that replaces nothing.
            "Edit" if self.input["old_string"] == "" => {
                args["content"] = self.input["new_string"].clone();
                "write"
            }
            "Edit" | "MultiEdit" => "edit",
            _ => return Vec::new(),
        };
        preview(tool, &args, read).into_iter().collect()
    }

    /// This ask as the session's own card.
    pub fn card(&self, now_ms: u64) -> SessionEvent {
        let (kind, summary, choices, options, deadline, on_timeout, target) = match self.kind() {
            AskKind::Permission => (
                "permission",
                format!("Claude Code asks to run {}", self.tool),
                Vec::new(),
                vec![
                    option("allow_once", "Allow once", OptionKind::AllowOnce),
                    option(
                        "allow_session",
                        "Allow for this session",
                        OptionKind::AllowSession,
                    ),
                    option("reject_once", "Deny", OptionKind::RejectOnce),
                ],
                Some(now_ms + ASK_PATIENCE.as_millis() as u64),
                OnTimeout::Deny,
                self.target(),
            ),
            AskKind::Question => {
                let q = &self.input["questions"][self.answered.len()];
                let choices = q["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| o["label"].as_str().map(str::to_string))
                    .collect();
                (
                    "question",
                    self.question_summary(),
                    choices,
                    Vec::new(),
                    None,
                    OnTimeout::Ask,
                    String::new(),
                )
            }
            AskKind::Plan => (
                "question",
                "Claude Code's plan is ready. Start on it?".to_string(),
                vec!["Yes, start".to_string(), "No, keep planning".to_string()],
                Vec::new(),
                None,
                OnTimeout::Ask,
                self.input["plan"].as_str().unwrap_or("").to_string(),
            ),
        };
        SessionEvent::DecisionRequested {
            req_id: self.req_id(),
            subagent: None,
            kind: kind.into(),
            call_id: Some(self.tool_use_id.clone()).filter(|c| !c.is_empty()),
            access: String::new(),
            summary,
            target,
            write_targets: Vec::new(),
            edits: Vec::new(),
            detail: self.description.clone(),
            options,
            options_note: String::new(),
            choices,
            because: String::new(),
            advice: None,
            shadow: None,
            deadline,
            on_timeout,
        }
    }

    /// The `control_response` line a person's answer on the card becomes.
    pub fn answer_line(&self, reply: &Reply) -> String {
        let deny = |why: &str| json!({"behavior": "deny", "message": why});
        let answer = match (self.kind(), reply) {
            (
                AskKind::Permission,
                Reply::Permission {
                    option_id, note, ..
                },
            ) => match option_id.as_str() {
                "allow_once" => json!({"behavior": "allow", "updatedInput": self.input}),
                "allow_session" => {
                    let mut a = json!({"behavior": "allow", "updatedInput": self.input});
                    if self.suggestions.is_array() {
                        a["updatedPermissions"] = self.suggestions.clone();
                    }
                    a
                }
                _ => deny(note.as_deref().unwrap_or("the operator denied it")),
            },
            (AskKind::Question, Reply::Question(q)) => {
                let mut said = self.answered.clone();
                said.push(self.said_to(said.len(), q));
                if said.iter().all(Option::is_none) {
                    deny("the operator chose not to answer; state your assumption and stop")
                } else {
                    let answers: serde_json::Map<String, Value> = said
                        .into_iter()
                        .zip(self.questions())
                        .map(|(said, q)| {
                            let text = q["question"].as_str().unwrap_or("").to_string();
                            (text, json!(said.as_deref().unwrap_or(NOT_ANSWERED)))
                        })
                        .collect();
                    let mut input = self.input.clone();
                    input["answers"] = Value::Object(answers);
                    json!({"behavior": "allow", "updatedInput": input})
                }
            }
            (AskKind::Plan, Reply::Question(q)) => match q.option {
                Some(0) => json!({"behavior": "allow", "updatedInput": self.input}),
                _ => deny(
                    q.free
                        .as_deref()
                        .unwrap_or("the operator wants more planning"),
                ),
            },
            _ => deny("the answer did not fit the card"),
        };
        control_response(&self.request_id, answer)
    }

    /// The deny line an ask nobody answered in time gets.
    pub fn timed_out_line(&self) -> String {
        approval_line(
            &self.request_id,
            false,
            &self.input,
            "no answer from the operator in 10 minutes",
        )
    }
}

/// What Claude Code reads for one question of a set the operator chose not to answer.
const NOT_ANSWERED: &str = "(the operator chose not to answer this one; state your assumption)";

/// Typed words as a multiple choice's answer: when every piece between commas is an offered label,
/// the labels as offered, joined as Claude Code joins them; anything else is the person's own words.
fn picked_labels(question: &Value, typed: &str) -> String {
    let offered: Vec<&str> = question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["label"].as_str())
        .collect();
    let picked: Option<Vec<&str>> = typed
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(|w| {
            offered
                .iter()
                .copied()
                .find(|l| l.trim().eq_ignore_ascii_case(w))
        })
        .collect();
    match picked {
        Some(labels) if !labels.is_empty() => labels.join(", "),
        _ => typed.to_string(),
    }
}

fn option(id: &str, label: &str, kind: OptionKind) -> DecisionOption {
    DecisionOption {
        option_id: id.into(),
        label: label.into(),
        kind,
    }
}

/// The Claude Code session id a letibot session maps to: the id itself when it is a uuid, else a
/// uuid derived from it, so a daemon restart finds the same transcript to resume.
pub fn claude_id(session_id: &str) -> String {
    if letibot_claude::is_session_id(session_id) && session_id.len() == 36 {
        return session_id.to_ascii_lowercase();
    }
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("letibot-session:{session_id}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}

/// How a session's process is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub claude_id: String,
    pub resume: bool,
    pub mode: String,
    pub model: Option<String>,
    /// One of [`EFFORTS`]; `None` passes no flag.
    pub effort: Option<String>,
    pub deny: Vec<String>,
    /// Anything else the operator passes through (`--claude-arg`), such as the channel flag.
    pub extra: Vec<String>,
    /// The command the `PreToolUse` hook runs on every Bash call: refuses an `rm` of a path
    /// outside the working folder. `None` runs no hook.
    pub rm_guard: Option<String>,
    /// The letibot session this process is the engine of. Its bridge speaks as that session's
    /// seat (`$LETIBOT_ROOM_SESSION`), so the rooms see one seat and letibot delivers its mail.
    pub session: String,
    /// The label that seat is drawn by (`$LETIBOT_ROOM_NAME`), when the operator named one.
    pub room_name: Option<String>,
}

/// The variable that tells the bridge inside `claude -p` which letibot session's seat it speaks as.
pub const ROOM_SESSION_ENV: &str = "LETIBOT_ROOM_SESSION";

impl Launch {
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        a.push(self.mode.clone());
        a.push(
            if self.resume {
                "--resume"
            } else {
                "--session-id"
            }
            .to_string(),
        );
        a.push(self.claude_id.clone());
        if let Some(m) = &self.model {
            a.push("--model".into());
            a.push(m.clone());
        }
        if let Some(e) = &self.effort {
            a.push("--effort".into());
            a.push(e.clone());
        }
        if !self.deny.is_empty() {
            a.push("--disallowedTools".into());
            a.extend(self.deny.iter().cloned());
        }
        if let Some(guard) = &self.rm_guard {
            a.push("--settings".into());
            a.push(
                json!({"hooks": {"PreToolUse": [{"matcher": "Bash",
                    "hooks": [{"type": "command", "command": guard}]}]}})
                .to_string(),
            );
        }
        a.extend(self.extra.iter().cloned());
        a
    }
}

/// The flag `harnessd` takes to run as the `PreToolUse` rm guard.
pub const RM_GUARD_FLAG: &str = "--claude-rm-guard";

/// Why `command`, run in `cwd`, removes something outside `cwd`, or `None` when it does not. A
/// path made at runtime (`$`, a backquote) cannot be judged here and is refused.
pub fn rm_outside(command: &str, cwd: &Path, home: &Path) -> Option<String> {
    let root = normalize(cwd);
    let segments = command.split(['\n', ';', '|', '&', '(', ')']);
    for seg in segments {
        let words: Vec<String> = seg
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']).to_string())
            .collect();
        let mut i = 0;
        while i < words.len() && (words[i].contains('=') || words[i] == "sudo" || words[i] == "env")
        {
            i += 1;
        }
        let Some(first) = words.get(i) else { continue };
        if Path::new(first).file_name().and_then(|f| f.to_str()) != Some("rm") {
            continue;
        }
        for arg in &words[i + 1..] {
            if arg.starts_with('-') || arg.is_empty() {
                continue;
            }
            if arg.contains('$') || arg.contains('`') {
                return Some(format!(
                    "`rm {arg}`: a path made at runtime cannot be checked against the working \
                     folder; spell it out"
                ));
            }
            let p = if let Some(rest) = arg.strip_prefix("~") {
                home.join(rest.trim_start_matches('/'))
            } else if Path::new(arg).is_absolute() {
                Path::new(arg).to_path_buf()
            } else {
                cwd.join(arg)
            };
            let p = std::fs::canonicalize(&p).unwrap_or_else(|_| normalize(&p));
            if !p.starts_with(&root) || p == root {
                return Some(format!(
                    "`rm {arg}` removes `{}`, which is not inside the working folder `{}`",
                    p.display(),
                    root.display()
                ));
            }
        }
    }
    None
}

/// `..` and `.` taken out without touching the filesystem, after following what exists.
fn normalize(p: &Path) -> std::path::PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The hook itself: Claude Code's `PreToolUse` JSON on stdin; exit 2 with the reason on stderr
/// refuses the call and tells the model why, exit 0 lets it run.
pub fn rm_guard_main() -> i32 {
    use std::io::Read;
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return 0;
    }
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return 0;
    };
    let Some(command) = v["tool_input"]["command"].as_str() else {
        return 0;
    };
    let cwd = v["cwd"]
        .as_str()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let home: std::path::PathBuf = std::env::var_os("HOME").map(Into::into).unwrap_or_default();
    match rm_outside(command, &cwd, &home) {
        Some(why) => {
            eprintln!("refused by letibot: {why}");
            2
        }
        None => 0,
    }
}

/// Whether Claude Code already holds a transcript under this id on this box.
pub fn has_transcript(claude_id: &str) -> bool {
    letibot_claude::default_projects_dir()
        .and_then(|d| letibot_claude::Source::open(&d).ok())
        .is_some_and(|s| s.locate(claude_id).is_ok())
}

/// How long a quiet process with nothing running is kept, and how long one with background work
/// open may go silent before it is closed anyway.
pub const IDLE: Duration = Duration::from_secs(10 * 60);
pub const SILENCE_CAP: Duration = Duration::from_secs(30 * 60);

/// Why the reaper closes a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reap {
    Idle,
    Silent,
}

/// The reaper's rule: never during a turn; an idle process with no background work after
/// [`IDLE`]; one with background work open only after [`SILENCE_CAP`] of silence.
pub fn reap_verdict(in_turn: bool, open_tasks: usize, quiet: Duration) -> Option<Reap> {
    if in_turn {
        return None;
    }
    match open_tasks {
        0 if quiet >= IDLE => Some(Reap::Idle),
        n if n > 0 && quiet >= SILENCE_CAP => Some(Reap::Silent),
        _ => None,
    }
}

/// What the process's reader and reaper share with the turn.
#[derive(Debug)]
pub struct Live {
    pub in_turn: bool,
    pub open_tasks: HashSet<String>,
    pub last_line: Instant,
    /// Lines on the channel no turn has read yet: a wake with none has nothing of Claude Code's.
    pub unread: usize,
    /// The id Claude Code says it runs under (`system` `init`): a fork's is not the one asked for.
    pub session: Option<String>,
}

/// Rung by the reader when Claude Code speaks while no turn is open: a background completion.
pub type Ring = Arc<dyn Fn() + Send + Sync>;
/// Said on the session when the reaper ends a process with background work still open.
pub type Say = Arc<dyn Fn(String) + Send + Sync>;

/// One session's `claude -p`, its stdin, and its stdout as lines on a channel.
pub struct Proc {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pub lines: Receiver<String>,
    pub mapper: Mapper,
    pub claude_id: String,
    pub live: Arc<Mutex<Live>>,
    /// The `--permission-mode` the process runs at now.
    pub mode: String,
    /// The `--effort` it was started with; only a new process runs at another.
    pub effort: Option<String>,
    /// It reports its state, so a `result` alone does not end the turn. An older one never does.
    pub tells_state: bool,
    asks: u64,
}

impl Proc {
    pub fn spawn(cwd: &Path, launch: &Launch, ring: Ring, say: Say) -> std::io::Result<Proc> {
        let mut cmd = Command::new("claude");
        cmd.args(launch.args())
            .env(ROOM_SESSION_ENV, &launch.session)
            .env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1")
            .env_remove("LETIBOT_ROOM_NAME");
        if let Some(name) = &launch.room_name {
            cmd.env("LETIBOT_ROOM_NAME", name);
        }
        let mut child = cmd
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let live = Arc::new(Mutex::new(Live {
            in_turn: false,
            open_tasks: HashSet::new(),
            last_line: Instant::now(),
            unread: 0,
            session: None,
        }));
        let (tx, lines) = mpsc::channel();
        let reader_live = live.clone();
        std::thread::Builder::new()
            .name("claude-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let idle = {
                        let mut l = reader_live.lock().unwrap_or_else(|e| e.into_inner());
                        l.last_line = Instant::now();
                        l.unread += 1;
                        let system = serde_json::from_str::<Value>(&line)
                            .ok()
                            .filter(|v| v["type"] == "system");
                        if let Some(v) = &system
                            && v["subtype"] == "init"
                            && let Some(id) = v["session_id"].as_str()
                        {
                            l.session = Some(id.to_string());
                        }
                        if let Some(Out::Task { id, open }) = system.as_ref().and_then(task) {
                            if open {
                                l.open_tasks.insert(id);
                            } else {
                                l.open_tasks.remove(&id);
                            }
                        }
                        !l.in_turn
                    };
                    if tx.send(line).is_err() {
                        break;
                    }
                    if idle {
                        ring();
                    }
                }
            })?;
        let child = Arc::new(Mutex::new(child));
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let (reap_child, reap_stdin, reap_live) = (child.clone(), stdin.clone(), live.clone());
        std::thread::Builder::new()
            .name("claude-reaper".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(30));
                    let running = matches!(
                        reap_child
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .try_wait(),
                        Ok(None)
                    );
                    if !running {
                        break;
                    }
                    let verdict = {
                        let l = reap_live.lock().unwrap_or_else(|e| e.into_inner());
                        reap_verdict(l.in_turn, l.open_tasks.len(), l.last_line.elapsed())
                    };
                    if let Some(why) = verdict {
                        // EOF is how print mode is told to wind down; the next prompt resumes.
                        reap_stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if why == Reap::Silent {
                            say(format!(
                                "Claude Code's process was closed after {} minutes of silence \
                                 with background work still open; the next prompt resumes it",
                                SILENCE_CAP.as_secs() / 60
                            ));
                        }
                        break;
                    }
                }
            })?;
        Ok(Proc {
            child,
            stdin,
            lines,
            mapper: Mapper::new(&launch.claude_id),
            claude_id: launch.claude_id.clone(),
            live,
            mode: launch.mode.clone(),
            effort: launch.effort.clone(),
            tells_state: false,
            asks: 0,
        })
    }

    /// Running, with its stdin still open: a process the reaper closed is not one to write to.
    pub fn usable(&self) -> bool {
        let running = matches!(
            self.child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_wait(),
            Ok(None)
        );
        running
            && self
                .stdin
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    pub fn write(&mut self, line: &str) -> std::io::Result<()> {
        let mut g = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let stdin = g
            .as_mut()
            .ok_or_else(|| std::io::Error::other("stdin closed"))?;
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    pub fn interrupt(&mut self) -> std::io::Result<()> {
        self.asks += 1;
        let id = format!("letibot-int-{}", self.asks);
        self.write(&interrupt_line(&id))
    }

    /// Moves the process to `mode` when it runs at another one.
    pub fn set_mode(&mut self, mode: &str) -> std::io::Result<()> {
        if self.mode == mode {
            return Ok(());
        }
        self.asks += 1;
        let id = format!("letibot-mode-{}", self.asks);
        self.write(&set_mode_line(&id, mode))?;
        self.mode = mode.to_string();
        Ok(())
    }

    /// Claude Code leaves plan mode by itself when its plan is approved; [`Proc::set_mode`] would
    /// otherwise skip the way back. Only that move is followed: one it makes into plan is its own
    /// working state, and following it would end it at the next prompt.
    pub fn mode_reported(&mut self, mode: &str) {
        if self.mode == "plan" {
            self.mode = mode.to_string();
        }
    }

    /// A line was taken off the channel.
    pub fn took_a_line(&self) {
        let mut l = self.live.lock().unwrap_or_else(|e| e.into_inner());
        l.unread = l.unread.saturating_sub(1);
    }

    /// Claude Code has written something no turn has read.
    pub fn has_unread(&self) -> bool {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).unread > 0
    }

    pub fn set_in_turn(&self, on: bool) {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).in_turn = on;
    }

    pub fn open_tasks(&self) -> usize {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open_tasks
            .len()
    }

    /// Close stdin and give the process a moment to finish its transcript before it is killed.
    pub fn close(&mut self) {
        self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let running = matches!(
                self.child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_wait(),
                Ok(None)
            );
            if !running {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.close();
        let mut c = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[cfg(test)]
mod tests;
