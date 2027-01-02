//! A turn under the Codex engine: the turn's words go to the session's `codex app-server` as a
//! `turn/start`, and what streams back over its notifications becomes this session's rows, events
//! and metrics. Codex runs the tools; the rows, the window and Stop stay letibot's.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_sessionlog::SessionEvent;
use letibot_turn::{DeltaTarget, EventSink, FinishReason, TurnEvent, TurnMetrics};

use super::claude_turn::{
    carry, refused_row, tool_finished, trailing_parts, trailing_rows, trailing_start,
};
use super::*;
use crate::claude_engine::Engine;
use crate::codex_engine::{
    self, Choice, Finish, In, Launch, Out, Proc, mid_turn_exit, parse_in, refused_pictures,
    thread_id_of, turn_input,
};
use crate::harness::turns::CapturingSink;

/// How often the drive loop looks at the stop flag and the clock between lines.
const POLL: Duration = Duration::from_millis(100);
/// How long the handshake (initialize, thread start or resume) may take: the first one pays for
/// a cold Codex home, which is slower than a turn's first line.
const HANDSHAKE_PATIENCE: Duration = Duration::from_secs(60);
/// How long a turn that was sent may stay unopened before the turn is given up on. Once Codex
/// has answered `turn/start` its turn is open and waits on the operator's Stop, not on a clock.
const OPEN_PATIENCE: Duration = Duration::from_secs(120);

/// One app-server per session, kept between turns: the thread and its context live in the
/// process, and a re-spawn pays the handshake again. A turn takes its process out and puts it
/// back; the reaper (`release`) takes it out for good.
fn procs() -> &'static Mutex<HashMap<String, Proc>> {
    static P: OnceLock<Mutex<HashMap<String, Proc>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Sessions whose switch onto Codex still owes it the conversation, in this process: the row's
/// column is the fact a restart reads, and this set is what a store-less session keeps.
fn carry_owed() -> &'static Mutex<HashSet<String>> {
    static OWED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    OWED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Close a session's app-server: the engine was switched away, or the session closed. The thread
/// it was running stays on disk under CODEX_HOME, named by this session's stored choice, so a
/// later turn resumes it in a new process.
pub(crate) fn release(session: &str) {
    let gone = procs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
    drop(gone);
}

/// What a turn keeps while it draws Codex's notifications.
struct Drawn {
    appended: Vec<TranscriptItem>,
    answer: String,
    calls: usize,
    /// Calls drawn as running: Codex runs them, and a head counts a call busy until it ends.
    running: HashSet<String>,
}

impl Harness {
    /// `/models codex[/model][#thread]`: this session's turns move to Codex.
    pub(crate) fn run_on_codex(
        &mut self,
        mut choice: Choice,
        mut lines: Vec<String>,
    ) -> crate::slash::SlashReply {
        // Not both engines at once: Claude Code's process closes when its turns end here, and
        // the app-server of a previous thread closes with the switch too.
        crate::harness::claude_turn::release(&self.cfg.session_id);
        release(&self.cfg.session_id);
        // Another model for the same conversation: the word names no thread, so the one being
        // resumed is kept.
        if self.cfg.engine == Engine::Codex && choice.thread.is_none() {
            choice.thread = self.cfg.codex.thread.clone();
        }
        self.cfg.engine = Engine::Codex;
        self.cfg.codex = choice;
        self.codex_window = None;
        if let Some(store) = &self.store {
            let _ = store.set_window(&self.cfg.session_id, None);
        }
        // Codex judges its own calls: a shadow would watch a loop it cannot see.
        self.shadow = crate::shadow::Slot::Off;
        if let Err(why) = self.persist_provider_choice() {
            lines.push(why);
        }
        // Codex opens with no memory of this conversation unless a thread of its own is being
        // resumed. Say here what the first turn will do about it, and mark it owed so that turn
        // says it once.
        if let Some(said) = self.codex_carry_mark() {
            lines.push(said.into());
        }
        self.publish_settings();
        let (sandbox, _) = self.codex_sandbox();
        lines.push(format!(
            "turns now run on Codex (`codex app-server`, sandbox {}, approvals {}): it runs \
             its own tools; letibot keeps the rows, the cards and Stop",
            sandbox,
            crate::codex_engine::DEFAULT_APPROVAL
        ));
        crate::slash::SlashReply { lines, ok: true }
    }

    /// The sandbox this session's Codex runs in and the config that scopes it: a linked worktree
    /// gets `workspace-write` on that tree and its scratch; a session with no worktree stays
    /// `read-only`. Neither ever widens to the whole home.
    fn codex_sandbox(&self) -> (String, Vec<(String, serde_json::Value)>) {
        let worktree = self.cfg.workspace.join(".git").is_file();
        crate::codex_engine::sandbox_policy(
            worktree.then_some(self.cfg.workspace.as_path()),
            Some(self.cfg.model_scratch().as_path()),
        )
    }

    /// Answer one Codex server request through this session's gate. A command maps to the
    /// `bash` call the gate already judges and a patch to a `write`; the session's mode decides
    /// as it always does (automode's judge, allow-all admits, a card at writes-allowed). The
    /// gate's own sentence is the refusal Codex is told.
    #[allow(clippy::too_many_arguments)]
    fn codex_answer(
        &mut self,
        proc: &mut Proc,
        id: &serde_json::Value,
        method: &str,
        params: &serde_json::Value,
        turn_id: &str,
        known_paths: &[String],
    ) {
        if method == "mcpServer/elicitation/request" {
            self.codex_mcp_elicitation(proc, id, params, turn_id);
            return;
        }
        let Some(kind) = codex_engine::approval_kind(method) else {
            let why = format!("letibot has no gate for Codex's `{method}` request");
            let _ = proc.write(&codex_engine::error_line(id, &why));
            self.hub.warn(
                "codex_approval",
                format!("Codex asked `{method}` and letibot declined it: {why}"),
            );
            return;
        };
        let call_id = codex_engine::approval_call_id(params);
        let backend = self.runtime.backend.clone();
        let (name, access, args, scripts) = match kind {
            codex_engine::ApprovalKind::Command => {
                let Some(command) = codex_engine::approval_command(params) else {
                    let answer = Err("the approval request named no command".to_string());
                    let _ = proc.write(&codex_engine::approval_response_line(id, method, &answer));
                    return;
                };
                let scripts = letibot_tools::runtime::scripts_for(
                    &command,
                    backend.home_path().as_deref(),
                    |path| backend.read(path).map_err(|e| e.to_string()),
                );
                (
                    "bash",
                    letibot_tools::schema::Access::Exec,
                    serde_json::json!({ "command": command }),
                    scripts,
                )
            }
            codex_engine::ApprovalKind::Patch => {
                let path = codex_engine::approval_paths(params, &self.cfg.workspace, known_paths)
                    .into_iter()
                    .next();
                let args = match path {
                    Some(p) => serde_json::json!({ "path": p }),
                    None => serde_json::json!({}),
                };
                (
                    "write",
                    letibot_tools::schema::Access::Write,
                    args,
                    Vec::new(),
                )
            }
        };
        let answer = self.codex_gate(name, access, &args, &scripts, turn_id, &call_id);
        let _ = proc.write(&codex_engine::approval_response_line(id, method, &answer));
    }

    /// One ask through the session's own gate: the ladder, adjudicator and cards a letibot tool
    /// call meets; a refusal's sentence is what the answer carries.
    fn codex_gate(
        &mut self,
        name: &str,
        access: letibot_tools::schema::Access,
        args: &serde_json::Value,
        scripts: &[letibot_tools::runtime::ScriptSource],
        turn_id: &str,
        call_id: &str,
    ) -> Result<(), String> {
        let workspace = self.cfg.workspace.display().to_string();
        let call = letibot_tools::GateCall {
            name,
            access,
            args,
            turn_id,
            call_id,
            workspace: &workspace,
            target_exists: None,
            scripts,
            preview: &[],
        };
        let decision = self
            .runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&call);
        match decision {
            letibot_tools::GateDecision::Admit => Ok(()),
            letibot_tools::GateDecision::Refuse { outcome, tell } => {
                Err(if tell.trim().is_empty() {
                    match outcome {
                        letibot_transcript::ToolOutcome::NotRun { why } => why,
                        letibot_transcript::ToolOutcome::Failed { reason }
                        | letibot_transcript::ToolOutcome::Abstained { reason } => reason,
                        letibot_transcript::ToolOutcome::Denied { req_id } => {
                            format!("denied by the gate ({req_id})")
                        }
                        _ => "the gate refused this call".to_string(),
                    }
                } else {
                    tell
                })
            }
        }
    }

    /// One `mcpServer/elicitation/request`: an MCP tool approval goes through the gate as the
    /// session's `mcp_call`; any other elicitation is declined.
    fn codex_mcp_elicitation(
        &mut self,
        proc: &mut Proc,
        id: &serde_json::Value,
        params: &serde_json::Value,
        turn_id: &str,
    ) {
        let Some((server, tool, tool_params)) = codex_engine::mcp_tool_approval(params) else {
            let why = "letibot declines an MCP elicitation that is not a tool approval".to_string();
            let _ = proc.write(&codex_engine::mcp_elicitation_response_line(
                id,
                &Err(why.clone()),
            ));
            self.hub.warn("codex_mcp_elicitation", why);
            return;
        };
        let (tables, _, _) = crate::mcp::servers(&self.cfg);
        let (specs, _) = crate::mcp::specs(&tables);
        let access = specs
            .iter()
            .find(|s| s.name == server)
            .map(|s| match &s.transport {
                letibot_mcp_client::Transport::Stdio { .. } => letibot_tools::schema::Access::Exec,
                letibot_mcp_client::Transport::Http { .. } => {
                    letibot_tools::schema::Access::Network
                }
            })
            .unwrap_or(letibot_tools::schema::Access::Exec);
        let args = serde_json::json!({
            "tool": letibot_tools::builtins::external::mcp::catalog_name(&server, &tool),
            "arguments": tool_params,
        });
        let call_id = format!("mcp-{server}-{tool}");
        let answer = self.codex_gate(
            letibot_tools::builtins::external::mcp::CALL,
            access,
            &args,
            &[],
            turn_id,
            &call_id,
        );
        let _ = proc.write(&codex_engine::mcp_elicitation_response_line(id, &answer));
    }

    /// Mark this session's switch owed, and say what the first turn will do about it. `None` when
    /// there is nothing to tell: no conversation yet, or the thread being resumed is the one Codex
    /// already holds this conversation in.
    fn codex_carry_mark(&self) -> Option<&'static str> {
        if self.cfg.codex.thread.is_some() {
            return None;
        }
        // The session prompt is seated with, not said: a conversation is what came after it.
        if !self
            .items()
            .iter()
            .any(|i| !matches!(i, TranscriptItem::System { .. }))
        {
            return None;
        }
        carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.cfg.session_id.clone());
        if let Some(store) = &self.store
            && let Err(why) = store.set_codex_carry_at(
                &self.cfg.session_id,
                Some(letibot_sessionlog::event::now_ms() as i64),
            )
        {
            self.hub.warn(
                "codex_carry_unrecorded",
                format!(
                    "the switch onto Codex could not write that this session's conversation is \
                     still owed to it ({why}). The next turn of this run carries it; a restart \
                     before that turn loses the carry and Codex starts without the conversation."
                ),
            );
        }
        Some("the conversation so far goes with the first turn on the engine")
    }

    /// The conversation to carry, or `None` when nothing is owed or the rows before this turn
    /// hold no words. The mark is cleared on every answer but one: a turn with nothing to say owes
    /// nothing either.
    fn codex_carry_block(&self) -> Option<String> {
        if !self.codex_carry_owed() {
            return None;
        }
        // The trailing rows are this turn's own words: they go after the block, not inside it.
        let end = trailing_start(self.items());
        let facts = self.harness_facts();
        let block = carry::block_for(
            carry::CODEX_HEAD,
            carry::FOOT,
            &self.items()[..end],
            &facts,
            carry::BUDGET_CHARS,
        );
        if block.is_none() {
            self.codex_carry_paid();
        }
        block
    }

    /// Whether this session moved onto Codex with a conversation its thread has not been told.
    fn codex_carry_owed(&self) -> bool {
        let in_memory = carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&self.cfg.session_id);
        let in_the_row = self
            .store
            .as_ref()
            .and_then(|s| s.codex_carry_at(&self.cfg.session_id).ok())
            .flatten()
            .is_some();
        in_memory || in_the_row
    }

    /// The conversation has been said, or there was nothing to say.
    fn codex_carry_paid(&self) {
        carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.cfg.session_id);
        if let Some(store) = &self.store {
            let _ = store.set_codex_carry_at(&self.cfg.session_id, None);
        }
    }

    /// The Codex home this session runs on: the configured one, else `$HOME/.codex`. One home
    /// for the box, because the ChatGPT login's refresh token must not be forked by a copy.
    pub(crate) fn codex_home(&self) -> Option<std::path::PathBuf> {
        match (&self.cfg.codex_home, std::env::var_os("HOME")) {
            (Some(home), _) => Some(home.clone()),
            (None, Some(home)) => Some(std::path::PathBuf::from(home).join(".codex")),
            (None, None) => None,
        }
    }

    /// How this session starts its app-server: the shared Codex home, the thread to resume if
    /// it has one.
    fn codex_launch(&self) -> Result<Launch, HarnessError> {
        let Some(codex_home) = self.codex_home() else {
            return Err(HarnessError::Setup(
                "Codex needs CODEX_HOME: set `codex_home` or run with a $HOME".into(),
            ));
        };
        // The session's MCP servers ride the thread's config: Codex reads none of our
        // files, and the bridge it starts must know whose seat it speaks as. Servers
        // Codex's config shape cannot hold are said, not quietly dropped.
        let (servers, _) = crate::mcp::specs(&crate::mcp::servers(&self.cfg).0);
        let (mut config, left_out) =
            crate::codex_engine::mcp_thread_config(&self.cfg.session_id, &servers);
        if !left_out.is_empty() {
            self.hub.warn(
                "codex",
                format!("Codex runs this session without {}", left_out.join("; ")),
            );
        }
        let (sandbox, sandbox_config) = self.codex_sandbox();
        config.extend(sandbox_config);
        Ok(Launch {
            codex_home,
            model: self.cfg.codex.model.clone(),
            sandbox,
            approval_policy: crate::codex_engine::DEFAULT_APPROVAL.to_string(),
            config,
            resume_thread: self.cfg.codex.thread.clone(),
            session: self.cfg.session_id.clone(),
            extra: Vec::new(),
        })
    }

    /// This session's app-server: the one it holds if it is still live, else a new one through
    /// the handshake, with its thread named and that name stored before anything else can lose
    /// it - a thread Codex started is a fact the session row must know even if the turn dies.
    fn codex_take(&mut self) -> Result<Proc, HarnessError> {
        let session = self.cfg.session_id.clone();
        let held = procs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session);
        if let Some(proc) = held.filter(|p| p.usable() && p.initialized) {
            return Ok(proc);
        }
        let launch = self.codex_launch()?;
        let mut proc = Proc::spawn(&self.cfg.workspace, &launch)
            .map_err(|e| HarnessError::Setup(format!("could not start `codex app-server`: {e}")))?;
        let init = proc
            .request(
                "initialize",
                serde_json::json!({
                    "clientInfo": {
                        "name": "letibot",
                        "title": "letibot",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": true },
                }),
            )
            .map_err(|e| HarnessError::Setup(format!("Codex stopped reading its input: {e}")))?;
        match self.codex_await(&mut proc, &init) {
            Ok(_) => proc.initialized = true,
            Err(why) => {
                proc.close();
                return Err(why);
            }
        }
        let (method, params) = match &proc.thread.clone().or_else(|| launch.resume_thread.clone()) {
            Some(id) => (
                "thread/resume",
                launch.resume_params(id, &self.cfg.workspace),
            ),
            None => ("thread/start", launch.thread_params(&self.cfg.workspace)),
        };
        let asked = match proc.request(method, params) {
            Ok(id) => id,
            Err(e) => {
                proc.close();
                return Err(HarnessError::Setup(format!(
                    "Codex stopped reading its input: {e}"
                )));
            }
        };
        match self.codex_await(&mut proc, &asked) {
            Ok(result) => {
                let id = thread_id_of(&result).or_else(|| proc.thread.clone());
                let Some(id) = id else {
                    proc.close();
                    return Err(HarnessError::Setup(format!(
                        "`{method}` answered without a thread id"
                    )));
                };
                proc.thread = Some(id.clone());
                if self.cfg.codex.thread.as_deref() != Some(id.as_str()) {
                    self.cfg.codex.thread = Some(id);
                    // Named before the first turn: a thread nobody stored is a conversation
                    // nothing can resume after a crash.
                    if let Err(why) = self.persist_provider_choice() {
                        self.hub.warn("codex_thread", why);
                    }
                    self.publish_settings_quietly();
                }
            }
            Err(why) => {
                proc.close();
                return Err(if launch.resume_thread.is_some() {
                    HarnessError::Setup(format!(
                        "Codex could not resume thread {}: {why}",
                        launch.resume_thread.as_deref().unwrap_or("")
                    ))
                } else {
                    why
                });
            }
        }
        // The box's model catalogue, asked over the app-server already open: the picker draws
        // `codex/<model>` from the answer the first time one arrives, and no extra process is
        // spawned for a listing.
        let _ = proc.request("model/list", serde_json::json!({}));
        Ok(proc)
    }

    /// One request's answer, waiting through whatever the server says first: notifications and
    /// its own requests arrive before and between answers, and a handshake that cannot answer
    /// in `HANDSHAKE_PATIENCE` is a broken handshake.
    fn codex_await(
        &mut self,
        proc: &mut Proc,
        id: &str,
    ) -> Result<serde_json::Value, HarnessError> {
        let began = Instant::now();
        loop {
            if began.elapsed() >= HANDSHAKE_PATIENCE {
                return Err(HarnessError::Setup(format!(
                    "Codex did not answer `{id}` within {}s",
                    HANDSHAKE_PATIENCE.as_secs()
                )));
            }
            match proc.lines.recv_timeout(POLL) {
                Ok(raw) => {
                    proc.took_a_line();
                    match parse_in(&raw) {
                        Some(In::Response {
                            id: got,
                            result,
                            error,
                        }) if got == id => {
                            return match error {
                                Some(message) => {
                                    Err(HarnessError::Setup(format!("Codex refused: {message}")))
                                }
                                None => Ok(result),
                            };
                        }
                        // A `thread/started` for the thread we just asked for names it early.
                        Some(In::Notification { method, params }) => {
                            if method == "thread/started"
                                && let Some(id) = thread_id_of(&params)
                            {
                                proc.thread = Some(id);
                            }
                            for out in codex_engine::map_notification(&method, &params) {
                                if let Out::Warn(w) = out {
                                    self.hub.warn("codex", w);
                                }
                            }
                        }
                        // The `model/list` asked over this connection, answered while waiting on
                        // something else: kept for the picker, and the rows republished if new.
                        Some(In::Response {
                            id: got, result, ..
                        }) if got.starts_with("letibot-model/list-") => {
                            if codex_engine::remember_models(&result) {
                                self.publish_settings_quietly();
                            }
                        }
                        // An approval raised before a turn exists goes through the same gate.
                        Some(In::Request { id, method, params }) => {
                            self.codex_answer(proc, &id, &method, &params, "codex-handshake", &[])
                        }
                        Some(_) => {}
                        None => {}
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    proc.wait_exit(Duration::from_secs(2));
                    let said = mid_turn_exit(&proc.stderr_tail());
                    return Err(HarnessError::Setup(said));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// A turn opened by somebody's words, sent to Codex and drawn back as it lands.
    pub(crate) fn codex_rounds(&mut self) -> Result<Reply, HarnessError> {
        let refused = refused_pictures(trailing_parts(self.items()));
        self.codex_pictures_refused(&refused)?;
        let (mut context, words) = trailing_rows(self.items());
        if words.trim().is_empty() && context.is_empty() && refused.is_empty() {
            return Err(HarnessError::Setup(
                "a Codex turn needs words to send".into(),
            ));
        }
        // Codex cannot see the pictures yet; say so in the turn it reads, not only in the row.
        context.extend(refused);
        // The first turn after a switch says the conversation the thread never saw, ahead of the
        // words and in the same turn, so Codex reads one turn that has a past it was told.
        let carry = self.codex_carry_block();
        if let Some(block) = &carry {
            context.insert(0, block.clone());
        }
        let mut proc = self.codex_take()?;
        // A turn id from an earlier turn is not this one's: the response below names it.
        proc.turn = None;
        let mut params = serde_json::json!({
            "threadId": proc.thread.clone().unwrap_or_default(),
            "input": turn_input(&context, &words),
        });
        if let Some(model) = &self.cfg.codex.model {
            params["model"] = serde_json::json!(model);
        }
        let asked = match proc.request("turn/start", params) {
            Ok(id) => id,
            Err(e) => {
                let usable = proc.usable();
                if usable {
                    self.codex_put(proc);
                }
                return Err(HarnessError::Setup(format!(
                    "Codex stopped reading its input: {e}"
                )));
            }
        };
        let out = self.codex_drive(&mut proc, &asked);
        // Paid for once the turn opened: a refused `turn/start` sent nothing to Codex, so the
        // next turn still owes it.
        let opened = proc.turn.is_some();
        // The process comes back with whatever it is while it can still answer; a dead one is
        // dropped and the next turn starts a new one on the stored thread.
        if proc.usable() {
            self.codex_put(proc);
        }
        if carry.is_some() && (out.is_ok() || opened) {
            self.codex_carry_paid();
        }
        out
    }

    fn codex_put(&mut self, proc: Proc) {
        procs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.cfg.session_id.clone(), proc);
    }

    /// The pictures this turn cannot send, as one row beside the words: the operator sees it,
    /// and the row says what the engine was not given. A retry finds it already there.
    fn codex_pictures_refused(&mut self, refused: &[String]) -> Result<(), HarnessError> {
        let Some(row) = refused_row(refused) else {
            return Ok(());
        };
        if self.items()[trailing_start(self.items())..].contains(&row) {
            return Ok(());
        }
        let mut events = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, std::slice::from_ref(&row), &mut events)?;
        self.reconcile(&mut events, std::slice::from_ref(&row));
        self.persist()
    }

    /// Drive one Codex turn: read notifications until `turn/completed`, answer what the server
    /// asks through this session's gate, and interrupt once if the operator stopped.
    fn codex_drive(&mut self, proc: &mut Proc, asked: &str) -> Result<Reply, HarnessError> {
        proc.set_in_turn(true);
        let began = Instant::now();
        let turn_id = format!("t-{}", letibot_transcript::mint_call_id());
        let mut events = CapturingSink::new(self.hub.clone());
        let mut drawn = Drawn {
            appended: Vec::new(),
            answer: String::new(),
            calls: 0,
            running: HashSet::new(),
        };
        let mut opened = false;
        let mut stop_sent = false;
        let mut usage: Option<codex_engine::Usage> = None;
        let mut patch_paths: HashMap<String, Vec<String>> = HashMap::new();
        // Whether the `model/list` answer changed the picker's Codex rows this turn.
        let mut listed = false;
        let finish = 'drive: loop {
            if self.stopped.load(Ordering::SeqCst) && opened && !stop_sent {
                let _ = proc.interrupt();
                stop_sent = true;
            }
            match proc.lines.recv_timeout(POLL) {
                Ok(raw) => {
                    proc.took_a_line();
                    let Some(msg) = parse_in(&raw) else {
                        continue;
                    };
                    match msg {
                        In::Response { id, result, error } if id == asked => {
                            if let Some(t) = result["turn"]["id"].as_str() {
                                proc.turn = Some(t.to_string());
                            }
                            if let Some(message) = error {
                                // The turn never started: nothing of it is drawn, so fail clean.
                                proc.set_in_turn(false);
                                return Err(HarnessError::Setup(format!(
                                    "Codex could not start the turn: {message}"
                                )));
                            }
                            // Accepted: the turn is open from here, and Codex's own `turn/started`
                            // is one more line about a turn already open.
                            if !opened {
                                opened = true;
                                self.codex_turn_started(&mut events, &turn_id);
                            }
                        }
                        In::Request { id, method, params } => {
                            let item_id = params["itemId"].as_str().unwrap_or("");
                            let known = patch_paths.get(item_id).map(Vec::as_slice).unwrap_or(&[]);
                            self.codex_answer(proc, &id, &method, &params, &turn_id, known);
                        }
                        In::Notification { method, params } => {
                            if let Some((id, paths)) =
                                codex_engine::file_change_paths(&method, &params)
                            {
                                patch_paths.insert(id, paths);
                            }
                            if method == "turn/started" && params["turn"]["id"].is_string() {
                                proc.turn =
                                    Some(params["turn"]["id"].as_str().unwrap_or("").to_string());
                            }
                            for out in codex_engine::map_notification(&method, &params) {
                                if !opened
                                    && matches!(out, Out::TurnOpened | Out::Row(_) | Out::Delta(_))
                                {
                                    opened = true;
                                    self.codex_turn_started(&mut events, &turn_id);
                                }
                                match out {
                                    Out::TurnOpened => {}
                                    Out::Delta(text) => events.emit(TurnEvent::Delta {
                                        turn_id: turn_id.clone(),
                                        target: DeltaTarget::Text,
                                        text,
                                    }),
                                    Out::Row(item) => {
                                        self.codex_row_events(
                                            &item,
                                            &turn_id,
                                            &mut events,
                                            &mut drawn,
                                        );
                                        self.session.append_items(
                                            &self.engine,
                                            std::slice::from_ref(&item),
                                            &mut events,
                                        )?;
                                        drawn.appended.push(item);
                                    }
                                    Out::Usage(u) => {
                                        self.codex_window_reported(u.context_window);
                                        usage = Some(u);
                                    }
                                    Out::Finished(mut f) => {
                                        f.usage = usage;
                                        // Labeled: the `for` over this notification's outputs is
                                        // nearer, and the turn ends with the notification, not
                                        // with its last line.
                                        break 'drive f;
                                    }
                                    Out::Warn(w) => {
                                        self.hub.warn("codex", w);
                                    }
                                    Out::Thread { id } => {
                                        if proc.thread.is_none() {
                                            proc.thread = Some(id);
                                        }
                                    }
                                }
                            }
                        }
                        // The `model/list` asked at the handshake, answered during the turn: kept
                        // for the picker. Any other answer is one to a request we no longer hold
                        // (the old process's, say).
                        In::Response { id, result, .. }
                            if id.starts_with("letibot-model/list-") =>
                        {
                            if codex_engine::remember_models(&result) {
                                listed = true;
                            }
                        }
                        In::Response { .. } => {}
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !opened {
                        if self.stopped.load(Ordering::SeqCst) {
                            // Stopped before Codex opened the turn: nothing was drawn, and the
                            // turn ends as an interrupted one with no rows of its own.
                            break Finish {
                                status: "interrupted".into(),
                                error: String::new(),
                                usage: None,
                                duration_ms: began.elapsed().as_millis() as u64,
                            };
                        }
                        if began.elapsed() >= OPEN_PATIENCE {
                            proc.set_in_turn(false);
                            return Err(HarnessError::Setup(format!(
                                "Codex did not open the turn within {}s",
                                OPEN_PATIENCE.as_secs()
                            )));
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // Its stdout closed. Whatever it said on stderr names why.
                    proc.set_in_turn(false);
                    proc.wait_exit(Duration::from_secs(2));
                    let said = mid_turn_exit(&proc.stderr_tail());
                    self.hub.warn("codex_exit", said.clone());
                    // Rows drawn so far are real rows: keep them, then fail the turn.
                    for call_id in drawn.running.drain() {
                        self.hub.publish(tool_finished(
                            &turn_id,
                            &call_id,
                            letibot_transcript::ToolOutcome::Failed {
                                reason: "Codex's process ended".into(),
                            },
                            0,
                        ));
                    }
                    self.reconcile(&mut events, &drawn.appended);
                    let _ = self.persist();
                    return Err(HarnessError::Setup(said));
                }
            }
        };
        proc.set_in_turn(false);
        // A call with no result by the turn's end is not left drawn as running.
        for call_id in drawn.running.drain() {
            self.hub.publish(tool_finished(
                &turn_id,
                &call_id,
                letibot_transcript::ToolOutcome::Failed {
                    reason: "no result before the turn ended".into(),
                },
                0,
            ));
        }
        self.reconcile(&mut events, &drawn.appended);
        self.persist()?;
        if listed {
            self.publish_settings_quietly();
        }
        let stopped = finish.interrupted() || stop_sent;
        let metrics = codex_metrics(&turn_id, &finish, stopped, began);
        if !finish.completed() && !stopped {
            events.emit(TurnEvent::TurnFinished {
                turn_id,
                finish_reason: metrics.finish_reason,
                proposed_calls: false,
                metrics: Box::new(metrics),
            });
            return Err(HarnessError::Setup(format!(
                "Codex's turn failed: {}",
                if finish.error.is_empty() {
                    finish.status.as_str()
                } else {
                    finish.error.as_str()
                }
            )));
        }
        events.emit(TurnEvent::TurnFinished {
            turn_id,
            finish_reason: metrics.finish_reason,
            proposed_calls: false,
            metrics: Box::new(metrics.clone()),
        });
        Ok(Reply {
            text: drawn.answer,
            metrics: vec![metrics],
            rounds: 1,
            tool_calls: drawn.calls,
            truncated: false,
        })
    }

    fn codex_turn_started(&self, sink: &mut CapturingSink, turn_id: &str) {
        sink.emit(TurnEvent::TurnStarted {
            turn_id: turn_id.to_string(),
            model: self.cfg.codex.word(),
            ledger_head: String::new(),
            began_ms: Some(letibot_sessionlog::event::now_ms()),
        });
    }

    /// What a main row says beyond itself: calls proposed and finished. Codex draws no
    /// subagents of its own here - the `collabToolCall` agents are a later slice.
    fn codex_row_events(
        &self,
        item: &TranscriptItem,
        turn_id: &str,
        sink: &mut CapturingSink,
        drawn: &mut Drawn,
    ) {
        match item {
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => {
                for c in tool_calls {
                    drawn.calls += 1;
                    sink.emit(TurnEvent::ToolCallProposed {
                        turn_id: turn_id.to_string(),
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        args_digest: String::new(),
                        arguments: c.arguments.clone(),
                    });
                    drawn.running.insert(c.id.clone());
                    self.hub.publish(SessionEvent::ToolStarted {
                        turn_id: turn_id.to_string(),
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        access: String::new(),
                        holds: None,
                    });
                }
                if !text.is_empty() {
                    drawn.answer = text.clone();
                }
            }
            TranscriptItem::ToolResult {
                call_id,
                payload,
                outcome,
                ..
            } if drawn.running.remove(call_id) => {
                self.hub.publish(tool_finished(
                    turn_id,
                    call_id,
                    outcome.clone(),
                    payload.len() as u64,
                ));
            }
            _ => {}
        }
    }

    /// The window Codex reports as its context: the header measures against it, not letibot's
    /// own window, and the store keeps it for the head API.
    pub(crate) fn codex_window_reported(&mut self, window: u64) {
        if window == 0 || self.codex_window == Some(window) {
            return;
        }
        self.codex_window = Some(window);
        if let Some(store) = &self.store {
            let _ = store.set_window(&self.cfg.session_id, Some(window));
        }
        self.publish_settings_quietly();
    }
}

/// Codex's own counts for the turn. No ledger, no cost, no prefix check: the protocol carries
/// no USD anywhere, and this daemon builds no prompt to check a prefix against.
fn codex_metrics(turn_id: &str, f: &Finish, stopped: bool, began: Instant) -> TurnMetrics {
    let wall_ms = began.elapsed().as_millis() as u64;
    let u = f.usage.unwrap_or_default();
    let prompt = u.input + u.cached_input + u.cache_write_input;
    TurnMetrics {
        turn_id: turn_id.to_string(),
        model: "codex".into(),
        dialect_template_sha: String::new(),
        ledger_head_sent: String::new(),
        prompt_tokens: prompt,
        cached_tokens: u.cached_input,
        predicted_tokens: u.output,
        prompt_tokens_server: prompt,
        prompt_processed: u.input + u.cache_write_input,
        finish_reason: if stopped {
            FinishReason::Aborted
        } else {
            FinishReason::Eos
        },
        prompt_ms: 0.0,
        predicted_ms: f.duration_ms as f64,
        draft_n: 0,
        draft_n_accepted: 0,
        id_slot: -1,
        n_busy_slots: None,
        prefix_check: letibot_turn::prefix::PrefixCheck::FirstTurn,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::Metered,
            prompt_tokens: prompt,
            cached_tokens: u.cached_input,
            generated_tokens: u.output,
            wall_ms,
            micros_usd: None,
        },
        lifetime_cost_micros_usd: None,
        wall_ms,
        first_byte_ms: None,
    }
}
