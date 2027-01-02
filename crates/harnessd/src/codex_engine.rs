//! Codex as a session's engine: one long-lived `codex app-server` in JSON-RPC-over-stdio
//! mode per session, its notifications mapped to this session's rows and events. Codex runs
//! its own tools against the operator's ChatGPT plan, so nothing here executes a call;
//! letibot keeps the record, the heads, Stop and the cards. The design and the live wire
//! captures this mapper is built from: `~/letibot-build/design/codex-engine.md`.
//!
//! Unlike Claude Code, Codex invents its own thread id: `thread/start` answers with it and
//! letibot stores it on the session's choice word (`codex#<uuid>`), because nothing derives
//! it from the letibot session id.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_sessionlog::protocol::CODEX;
use letibot_transcript::{TranscriptItem, UserPart};
use serde_json::{Value, json};

/// What a `/models` word may name Codex by, and the picker's line for it.
pub const FACTS: &str =
    "Codex (`codex app-server`): runs its own tools, on the operator's ChatGPT plan";

/// The environment a `codex` child must not inherit: with an API key present Codex bills
/// the key ahead of the operator's ChatGPT login, which is the whole point of the engine
/// being the plan. The others aim its requests at another endpoint or account.
pub const BILLING_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
];

/// The environment a child inherits: the daemon's own without the billing variables.
pub fn child_env(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    inherited
        .into_iter()
        .filter(|(k, _)| !k.to_str().is_some_and(|k| BILLING_ENV.contains(&k)))
        .collect()
}

/// The sandbox a Codex session starts in: the `codex exec` default, and the lead's pick -
/// every write and escalation asks, and the ask is a letibot card.
pub const DEFAULT_SANDBOX: &str = "read-only";
/// The sandbox a session in a worktree runs in: Codex writes inside that tree and its scratch
/// and nowhere else, so a package can edit and commit without reaching the operator's home.
pub const WORKSPACE_WRITE: &str = "workspace-write";
/// The approval policy a Codex session starts under: Codex asks its host, the host is letibot.
pub const DEFAULT_APPROVAL: &str = "on-request";

/// The sandbox a session runs in and the dotted config keys that scope it. A session in a
/// worktree gets `workspace-write` limited to that tree, its scratch and its repository's common
/// git dir (without which `git commit` writes read-only); one with no worktree stays
/// `read-only`, and neither ever widens to the whole home.
pub fn sandbox_policy(
    worktree: Option<&Path>,
    scratch: Option<&Path>,
) -> (String, Vec<(String, Value)>) {
    let Some(tree) = worktree else {
        return (DEFAULT_SANDBOX.to_string(), Vec::new());
    };
    let mut roots = vec![tree.display().to_string()];
    if let Some(scratch) = scratch {
        let path = scratch.display().to_string();
        if !roots.contains(&path) {
            roots.push(path);
        }
    }
    for grant in letibot_tools::exec::seat::worktree_git_grants(tree) {
        let path = grant.path().display().to_string();
        if !roots.contains(&path) {
            roots.push(path);
        }
    }
    (
        WORKSPACE_WRITE.to_string(),
        vec![(
            "sandbox_workspace_write.writable_roots".to_string(),
            json!(roots),
        )],
    )
}

/// One row a picker lists for Codex: the word `/models` switches by and the line beside it.
/// No label, because `codex/<id>` is what a person reads and the facts name the default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub facts: String,
}

/// One model Codex's own `model/list` names: the id a `codex/<id>` word switches by, what the
/// picker draws it as, and whether Codex calls it this plan's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub display: String,
    pub default: bool,
}

/// The `codex` executable on PATH, when this box can run the engine at all. Codex is only
/// usable where the operator installed it (`scripts/install-codex.sh`) and logged in.
fn on_path() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p).find_map(|d| {
            use std::os::unix::fs::PermissionsExt;
            let p = d.join("codex");
            std::fs::metadata(&p)
                .ok()
                .filter(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .map(|_| p)
        })
    })
}

/// The box-wide availability check: a `codex` on PATH.
pub fn available() -> bool {
    on_path().is_some()
}

/// The last catalogue a listing asked for, keyed by the program and home it was asked of: the
/// picker draws its row on every settings publish, and a spawn per draw is not a listing.
struct Catalogue {
    /// The (program, home) a standalone listing asked, when one did: what makes
    /// [`refresh_models`] ask each once. `None` until then.
    asked: Option<(PathBuf, PathBuf)>,
    models: Vec<Model>,
}

fn catalogue() -> &'static Mutex<Option<Catalogue>> {
    static C: OnceLock<Mutex<Option<Catalogue>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// What one `model/list` answer names: the visible models, in the order Codex listed them.
/// Unknown fields are ignored, and a model with no id at all is nothing; the default flag is
/// `isDefault` on the wire, with the snake spelling taken too because the protocol is young.
pub fn parse_models(result: &Value) -> Vec<Model> {
    result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            if m["hidden"].as_bool() == Some(true) {
                return None;
            }
            let id = m["id"]
                .as_str()
                .or_else(|| m["model"].as_str())?
                .trim()
                .to_string();
            if id.is_empty() {
                return None;
            }
            let display = m["displayName"]
                .as_str()
                .or_else(|| m["display_name"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_string();
            let default = m["isDefault"]
                .as_bool()
                .or_else(|| m["is_default"].as_bool())
                .unwrap_or(false);
            Some(Model {
                id,
                display,
                default,
            })
        })
        .collect()
}

/// How long a model listing may take: one short-lived app-server per (program, home), and a
/// server that says nothing is a box with no catalogue rather than a picker that hangs.
const MODELS_PATIENCE: Duration = Duration::from_secs(10);

/// Ask one short-lived `codex app-server` for the box's model catalogue (`model/list`, design
/// §b.3). `home` is the Codex home to ask from, and the billing variables are stripped as for
/// a session, so an API key on the daemon cannot reroute the listing.
pub fn query_models(program: &Path, home: &Path) -> Result<Vec<Model>, String> {
    std::fs::create_dir_all(home)
        .map_err(|e| format!("could not create `{}`: {e}", home.display()))?;
    let mut cmd = Command::new(program);
    cmd.args(["app-server", "--listen", "stdio://"])
        .env_clear()
        .envs(child_env(std::env::vars_os()))
        .env("CODEX_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start `{}`: {e}", program.display()))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("codex-models".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| format!("could not read the listing: {e}"))?;
    let outcome = (|| -> Result<Vec<Model>, String> {
        let write = |stdin: &mut std::process::ChildStdin, line: &str| -> Result<(), String> {
            stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush())
                .map_err(|e| format!("could not ask `model/list`: {e}"))
        };
        write(
            &mut stdin,
            &request_line(
                "letibot-models-init",
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "letibot",
                        "title": "letibot",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": true },
                }),
            ),
        )?;
        let deadline = Instant::now() + MODELS_PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!(
                    "Codex did not list its models within {}s",
                    MODELS_PATIENCE.as_secs()
                ));
            }
            match rx.recv_timeout(left) {
                Ok(raw) => match parse_in(&raw) {
                    Some(In::Response { id, error, .. }) if id == "letibot-models-init" => {
                        if let Some(message) = error {
                            return Err(format!("Codex refused `initialize`: {message}"));
                        }
                        write(
                            &mut stdin,
                            &request_line("letibot-models-list", "model/list", json!({})),
                        )?;
                    }
                    Some(In::Response { id, result, error }) if id == "letibot-models-list" => {
                        if let Some(message) = error {
                            return Err(format!("Codex refused `model/list`: {message}"));
                        }
                        return Ok(parse_models(&result));
                    }
                    // The listing is not a session: a request it raises is declined by name,
                    // and every notification is just the server breathing.
                    Some(In::Request { id, .. }) => {
                        let _ = write(
                            &mut stdin,
                            &error_line(&id, "letibot is only listing models"),
                        );
                    }
                    _ => {}
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "Codex did not list its models within {}s",
                        MODELS_PATIENCE.as_secs()
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Codex exited before it listed its models".into());
                }
            }
        }
    })();
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

/// The models the last [`refresh_models`] learned for this box: empty before it has answered.
pub fn models() -> Vec<Model> {
    catalogue()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|c| c.models.clone())
        .unwrap_or_default()
}

/// Ask the box's Codex for its catalogue, once per (program, home), and keep the answer for
/// the picker. `home` is the session's own Codex home; `None` asks from a scratch home of its
/// own, so a listing never reads the operator's `~/.codex` and still gets Codex's built-in
/// catalogue (the same default model the plan names). `true` when the rows changed. A running
/// Codex session answers the same RPC on its own app-server ([`remember_models`]), and that is
/// what a daemon's picker reads; this door is for a listing with no session open.
pub fn refresh_models(home: Option<&Path>) -> bool {
    let Some(program) = on_path() else {
        return false;
    };
    let (home, scratch) = match home {
        Some(h) => (h.to_path_buf(), false),
        None => (
            std::env::temp_dir().join(format!("letibot-codex-catalogue-{}", std::process::id())),
            true,
        ),
    };
    {
        let g = catalogue().lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|c| {
            c.asked
                .as_ref()
                .is_some_and(|(p, h)| *p == program && *h == home)
        }) {
            return false;
        }
    }
    let queried = query_models(&program, &home);
    if scratch {
        let _ = std::fs::remove_dir_all(&home);
    }
    let mut g = catalogue().lock().unwrap_or_else(|e| e.into_inner());
    let c = g.get_or_insert_with(|| Catalogue {
        asked: None,
        models: Vec::new(),
    });
    c.asked = Some((program, home));
    match queried {
        Ok(models) => {
            let changed = c.models != models;
            c.models = models;
            changed
        }
        // A box whose app-server will not list models keeps whatever a session already told
        // the picker: a failed listing is not a reason to forget a good catalogue.
        Err(_) => false,
    }
}

/// Keep a catalogue a running Codex session's `model/list` answered, for the picker. `true`
/// when the rows changed. An answer with no models is nothing, not a wipe.
pub fn remember_models(result: &Value) -> bool {
    let models = parse_models(result);
    if models.is_empty() {
        return false;
    }
    let mut g = catalogue().lock().unwrap_or_else(|e| e.into_inner());
    let c = g.get_or_insert_with(|| Catalogue {
        asked: None,
        models: Vec::new(),
    });
    let changed = c.models != models;
    c.models = models;
    changed
}

/// Drop the cached catalogue; a test's own fixture only, so no listing outlives its fake.
#[cfg(test)]
pub(crate) fn forget_catalogue() {
    *catalogue().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The picker's rows for Codex: the engine on Codex's own default first, then one row per
/// model the box's `model/list` named, the default one marked in its facts. Empty where
/// `codex` is not on PATH; the plain engine row alone until a catalogue has answered.
pub fn entries() -> Vec<Entry> {
    if !available() {
        return Vec::new();
    }
    let mut out = vec![Entry {
        name: "codex".into(),
        facts: FACTS.to_string(),
    }];
    for m in models() {
        let facts = match m.default {
            true => format!("{FACTS} · {} is the default on this plan", m.display),
            false => FACTS.to_string(),
        };
        out.push(Entry {
            name: format!("codex/{}", m.id),
            facts,
        });
    }
    out
}

/// A `/models` word or a stored choice naming Codex: `codex[/model]`, each with an optional
/// `#<thread-uuid>`. The thread id is Codex's own (UUIDv7 from `thread/start`), and storing
/// it in the choice word is what lets a daemon restart resume the same Codex thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    /// Codex's own model id; `None` is Codex's default for the plan.
    pub model: Option<String>,
    /// The Codex thread this session's conversation runs in, as `thread/start` named it.
    pub thread: Option<String>,
}

impl Choice {
    /// The engine word and the model word a choice's head splits into, with the thread off.
    fn split(word: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
        let (head, thread) = match word.split_once('#') {
            Some((h, t)) => (h, Some(t.trim())),
            None => (word, None),
        };
        if thread.is_some_and(|t| !letibot_claude::is_session_id(t)) {
            return None;
        }
        let (engine, model) = match head.split_once('/').or_else(|| head.split_once(':')) {
            Some((e, m)) => (e, Some(m.trim())),
            None => (head, None),
        };
        Some((engine, model, thread))
    }

    /// Whether the word is Codex's shape at all - `codex`, `codex/…` - whatever it names.
    /// The provider resolver has no door named `codex`, so every door asks this first.
    pub fn names(word: &str) -> bool {
        Self::split(word.trim()).is_some_and(|(engine, _, _)| engine == "codex")
    }

    pub fn parse(word: &str) -> Option<Choice> {
        let (engine, model, thread) = Self::split(word.trim())?;
        if engine != "codex" {
            return None;
        }
        let model = model.filter(|m| !m.is_empty()).map(str::to_string);
        Some(Choice {
            model,
            thread: thread.map(str::to_ascii_lowercase),
        })
    }

    /// What a person reads: `Codex · gpt-5.3-codex`, never the thread it resumes.
    pub fn shown(&self) -> String {
        match &self.model {
            Some(m) => format!("{CODEX} · {m}"),
            None => CODEX.to_string(),
        }
    }

    /// The word a picker lists and `/models` switches by, without the thread.
    pub fn word(&self) -> String {
        match &self.model {
            Some(m) => format!("codex/{m}"),
            None => "codex".to_string(),
        }
    }

    /// The stored spelling, thread included: what a restart resumes from.
    pub fn name(&self) -> String {
        let mut s = self.word();
        if let Some(id) = &self.thread {
            s.push('#');
            s.push_str(id);
        }
        s
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC framing
// ---------------------------------------------------------------------------

/// One message read off the app-server's stdout. A server→client request carries BOTH an
/// `id` and a `method`; the first one a probe saw had `"id":0`, so the two id spaces are
/// kept apart structurally: letibot's own request ids are the strings [`request_line`]
/// writes, and anything with a `method` is read by its method, never by its id.
#[derive(Debug, Clone, PartialEq)]
pub enum In {
    /// The answer to one of letibot's requests: `result` on success, `error` when the
    /// server refused the call.
    Response {
        id: String,
        result: Value,
        error: Option<String>,
    },
    /// A notification: one-way, no id.
    Notification { method: String, params: Value },
    /// A request from Codex: an approval, a question. It must be answered by this id.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

/// One stdout line as the message it is, or `None` for a line that is not JSON-RPC.
pub fn parse_in(raw: &str) -> Option<In> {
    let v = serde_json::from_str::<Value>(raw).ok()?;
    let method = v["method"].as_str().map(str::to_string);
    match method {
        Some(method) => Some(if v.get("id").is_some() {
            In::Request {
                id: v["id"].clone(),
                method,
                params: v["params"].clone(),
            }
        } else {
            In::Notification {
                method,
                params: v["params"].clone(),
            }
        }),
        None => {
            // A response carries our string id back; a numeric one is not ours and means
            // nothing here (it would answer a request letibot never sent).
            let id = v["id"].as_str()?.to_string();
            Some(In::Response {
                id,
                result: v["result"].clone(),
                error: v["error"]["message"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| v["error"].as_str().map(str::to_string)),
            })
        }
    }
}

/// A request line. `id` is a string on purpose: Codex's own request ids are numbers, and
/// a string can never collide with one.
pub fn request_line(id: &str, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// The answer to a server→client request, under the id it came with.
pub fn response_line(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

/// A JSON-RPC error answer to a server request: Codex tells its model the call failed.
pub fn error_line(id: &Value, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32001, "message": message}}).to_string()
}

/// The two approval families Codex asks its host about: a command to run and a patch to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalKind {
    Command,
    Patch,
}

/// What one approval request's method name asks for. Both the current v2 names and the legacy
/// v1 ones map onto the same gate; anything else is not an approval letibot knows how to route.
pub fn approval_kind(method: &str) -> Option<ApprovalKind> {
    match method {
        "execCommandApproval" | "item/commandExecution/requestApproval" => {
            Some(ApprovalKind::Command)
        }
        "applyPatchApproval" | "item/fileChange/requestApproval" => Some(ApprovalKind::Patch),
        _ => None,
    }
}

/// The command one approval request asks about: a string on v2, an argv on v1.
pub fn approval_command(params: &Value) -> Option<String> {
    if let Some(command) = params["command"].as_str().filter(|c| !c.trim().is_empty()) {
        return Some(command.to_string());
    }
    let argv: Vec<String> = params["command"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    (!argv.is_empty()).then(|| letibot_tools::command_of_argv(&argv))
}

/// The paths one patch approval touches: the legacy `fileChanges` keys, the `grantRoot` a v2
/// request names, and whichever paths the fileChange item already reported. The first path
/// outside the session's workspace comes first, so the gate judges the reach it really asks for.
pub fn approval_paths(params: &Value, workspace: &Path, known: &[String]) -> Vec<String> {
    let mut paths: Vec<String> = params["fileChanges"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys().cloned())
        .collect();
    if let Some(root) = params["grantRoot"]
        .as_str()
        .filter(|r| !r.trim().is_empty())
    {
        paths.push(root.to_string());
    }
    paths.extend(known.iter().cloned());
    paths.sort();
    paths.dedup();
    let ws = workspace.display().to_string();
    let outside = |p: &String| p.starts_with('/') && !p.starts_with(&ws);
    // `false` sorts first: the paths asking outside the workspace lead.
    paths.sort_by_key(|p| !outside(p));
    paths
}

/// The file paths a `fileChange` item or `patchUpdated` notification names, keyed by its item
/// id. A v2 fileChange approval carries no paths; this is where the turn keeps them for it.
pub fn file_change_paths(method: &str, params: &Value) -> Option<(String, Vec<String>)> {
    let (id, changes) = match method {
        "item/started" | "item/completed" if params["item"]["type"] == "fileChange" => {
            (params["item"]["id"].as_str()?, &params["item"]["changes"])
        }
        "item/fileChange/patchUpdated" => (params["itemId"].as_str()?, &params["changes"]),
        _ => return None,
    };
    let paths: Vec<String> = changes
        .as_array()?
        .iter()
        .filter_map(|c| c["path"].as_str())
        .filter(|p| !p.trim().is_empty())
        .map(str::to_string)
        .collect();
    (!paths.is_empty()).then(|| (id.to_string(), paths))
}

/// A command or patch approval's call id, as the gate's record names it.
pub fn approval_call_id(params: &Value) -> String {
    for key in ["itemId", "callId", "approvalId"] {
        if let Some(id) = params[key].as_str().filter(|s| !s.trim().is_empty()) {
            return id.to_string();
        }
    }
    "codex-approval".to_string()
}

/// The server, tool and arguments of an MCP tool approval elicitation, when the request is one.
/// Codex carries the approval in `_meta.codex_approval_kind = "mcp_tool_call"`; any other
/// elicitation is the server's own question and is not a permission letibot routes.
pub fn mcp_tool_approval(params: &Value) -> Option<(String, String, Value)> {
    let meta = params.get("_meta")?;
    if meta.get("codex_approval_kind").and_then(Value::as_str) != Some("mcp_tool_call") {
        return None;
    }
    let server = params["serverName"].as_str()?.to_string();
    let tool = meta.get("tool_name")?.as_str()?.to_string();
    let tool_params = meta.get("tool_params").cloned().unwrap_or(Value::Null);
    Some((server, tool, tool_params))
}

/// The answer to an `mcpServer/elicitation/request`: accept or decline, with a refusal's reason
/// in `_meta`.
pub fn mcp_elicitation_response_line(id: &Value, answer: &Result<(), String>) -> String {
    let mut result = json!({
        "action": if answer.is_ok() { "accept" } else { "decline" },
        "content": null,
        "_meta": null,
    });
    if let Err(reason) = answer {
        result["_meta"] = json!({"reason": reason});
    }
    response_line(id, result)
}

/// What the gate said, as the answer Codex receives. Legacy v1 responses carry a refusal's
/// reason in `ReviewDecision::Denied`; v2 decisions have no reason field, so a refusal there is
/// `decline` and the reason is still sent under `reason` for a host that reads it.
pub fn approval_response_line(id: &Value, method: &str, answer: &Result<(), String>) -> String {
    let legacy = matches!(method, "execCommandApproval" | "applyPatchApproval");
    if legacy {
        let decision = match answer {
            Ok(()) => json!("approved"),
            Err(reason) => json!({"denied": {"rejection": reason}}),
        };
        return response_line(id, json!({"decision": decision}));
    }
    let mut result = json!({"decision": if answer.is_ok() { "accept" } else { "decline" }});
    if let Err(reason) = answer {
        result["reason"] = json!(reason);
    }
    response_line(id, result)
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

/// What one app-server message means for the session.
#[derive(Debug, Clone, PartialEq)]
// `Row` carries a whole TranscriptItem once per completed item; the claude twin
// (`claude_engine::Out`) carries it by value too, and boxing taxes every match.
#[allow(clippy::large_enum_variant)]
pub enum Out {
    /// `thread/start` / `thread/resume` answered, or `thread/started` arrived: Codex named
    /// the thread this session's conversation runs in.
    Thread { id: String },
    /// `turn/started`: a turn is under way.
    TurnOpened,
    /// A piece of the answer still being written (`item/agentMessage/delta`).
    Delta(String),
    /// A completed item as a row of the main conversation.
    Row(TranscriptItem),
    /// `thread/tokenUsage/updated`: Codex's own counts, and its view of the context window.
    Usage(Usage),
    /// `turn/completed`: the turn's ending, with Codex's status.
    Finished(Finish),
    /// A `warning` / `error` notification or an `error` item: said, never fatal by itself.
    Warn(String),
}

/// `tokenUsage` as the wire carries it: camelCase, a `total` and a `last` of one shape.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub cached_input: u64,
    pub cache_write_input: u64,
    pub output: u64,
    pub reasoning_output: u64,
    /// `modelContextWindow`, when the notification carried it.
    pub context_window: u64,
}

impl Usage {
    /// One `tokenUsage` object (`total` / `last` share the shape) without the window.
    pub fn of(v: &Value) -> Usage {
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        Usage {
            input: n("inputTokens"),
            cached_input: n("cachedInputTokens"),
            cache_write_input: n("cacheWriteInputTokens"),
            output: n("outputTokens"),
            reasoning_output: n("reasoningOutputTokens"),
            context_window: 0,
        }
    }
}

/// The `turn/completed` ending. Codex's statuses, verbatim: `completed`, `interrupted`,
/// `failed`. There is no USD cost anywhere on this protocol - the footer shows tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct Finish {
    pub status: String,
    /// `turn.error.message`, when it failed; empty otherwise.
    pub error: String,
    pub usage: Option<Usage>,
    pub duration_ms: u64,
}

impl Finish {
    pub fn completed(&self) -> bool {
        self.status == "completed"
    }
    pub fn interrupted(&self) -> bool {
        self.status == "interrupted"
    }
}

/// What one app-server notification means. Unknown methods are nothing, not an error: the
/// protocol grows, and a session must not die on a notification this build has not met.
pub fn map_notification(method: &str, params: &Value) -> Vec<Out> {
    match method {
        "turn/started" => vec![Out::TurnOpened],
        "item/agentMessage/delta" => params["delta"]
            .as_str()
            .filter(|d| !d.is_empty())
            .map(|d| Out::Delta(d.to_string()))
            .into_iter()
            .collect(),
        "item/completed" => {
            let item = &params["item"];
            match item["type"].as_str().unwrap_or("") {
                "error" => item["message"]
                    .as_str()
                    .map(|m| Out::Warn(m.to_string()))
                    .into_iter()
                    .collect(),
                _ => item_rows(item).into_iter().map(Out::Row).collect(),
            }
        }
        "thread/tokenUsage/updated" => {
            let u = &params["tokenUsage"];
            let mut usage = Usage::of(&u["last"]);
            usage.context_window = u["modelContextWindow"].as_u64().unwrap_or(0);
            vec![Out::Usage(usage)]
        }
        "turn/completed" => {
            let turn = &params["turn"];
            let n = |k: &str| turn[k].as_u64().unwrap_or(0);
            vec![Out::Finished(Finish {
                status: turn["status"].as_str().unwrap_or("").to_string(),
                error: turn["error"]["message"].as_str().unwrap_or("").to_string(),
                usage: None,
                duration_ms: n("durationMs"),
            })]
        }
        "thread/started" => vec![Out::Thread {
            id: params["thread"]["id"].as_str().unwrap_or("").to_string(),
        }],
        "warning" | "configWarning" => params["message"]
            .as_str()
            .map(|m| Out::Warn(m.to_string()))
            .into_iter()
            .collect(),
        "error" => params["error"]["message"]
            .as_str()
            .or_else(|| params["message"].as_str())
            .map(|m| Out::Warn(m.to_string()))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// The thread id a `thread/start` / `thread/resume` response names.
pub fn thread_id_of(result: &Value) -> Option<String> {
    result["thread"]["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A completed item as rows of the main conversation. Codex has no separate tool-result
/// item: the output rides on the completed item, so a call is a call row and a result row
/// at once, paired by the item id. `userMessage` is letibot's own words echoed back and
/// is left out; `error` items are warnings, which the caller reads off the notification.
pub fn item_rows(item: &Value) -> Vec<TranscriptItem> {
    match item["type"].as_str().unwrap_or("") {
        "agentMessage" => {
            let text = item["text"].as_str().unwrap_or("");
            (!text.is_empty())
                .then(|| TranscriptItem::Assistant {
                    text: text.to_string(),
                    tool_calls: vec![],
                    truncated: false,
                })
                .into_iter()
                .collect()
        }
        "commandExecution" => {
            let id = item["id"].as_str().unwrap_or("call").to_string();
            let command = item["command"].as_str().unwrap_or("").to_string();
            let mut rows = vec![TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: id.clone(),
                    name: "shell".into(),
                    arguments: json!({"command": command}).to_string(),
                }],
                truncated: false,
            }];
            rows.push(TranscriptItem::ToolResult {
                call_id: id,
                name: "shell".into(),
                outcome: command_outcome(item),
                payload: item["aggregatedOutput"].as_str().unwrap_or("").to_string(),
                edits: vec![],
                origin: None,
                media: None,
                blobs: vec![],
                ran_ms: item["durationMs"].as_u64(),
                decision: None,
            });
            rows
        }
        "mcpToolCall" => {
            let id = item["id"].as_str().unwrap_or("call").to_string();
            let server = item["server"].as_str().unwrap_or("mcp");
            let tool = item["tool"].as_str().unwrap_or("tool");
            let name = format!("mcp__{server}__{tool}");
            let mut rows = vec![TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    // `arguments` is the raw JSON text as the model emitted it; Codex hands
                    // it over parsed, so a value goes back to text and a string is text already.
                    arguments: match &item["arguments"] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                }],
                truncated: false,
            }];
            let (outcome, payload) = mcp_outcome(item);
            rows.push(TranscriptItem::ToolResult {
                call_id: id,
                name,
                outcome,
                payload,
                edits: vec![],
                origin: None,
                media: None,
                blobs: vec![],
                ran_ms: None,
                decision: None,
            });
            rows
        }
        // `reasoning` is Codex's draft, not its answer: its summary rides the transcript
        // as a thought so a switch onto another engine can still see what was weighed.
        "reasoning" => {
            let text = item["summary"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(item["content"].as_array().into_iter().flatten())
                .filter_map(|s| s.as_str())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty())
                .then(|| TranscriptItem::Reasoning {
                    text,
                    field: letibot_transcript::ReasoningField::ReasoningContent,
                    truncated: false,
                })
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

/// A `commandExecution` item's outcome: Codex's `status` and exit code, as our outcome.
fn command_outcome(item: &Value) -> letibot_transcript::ToolOutcome {
    use letibot_transcript::ToolOutcome;
    match item["status"].as_str().unwrap_or("") {
        "completed" => ToolOutcome::Ok,
        "failed" => match item["exitCode"].as_i64() {
            Some(code) => ToolOutcome::Failed {
                reason: format!("exit code {code}"),
            },
            None => ToolOutcome::Failed {
                reason: "the command failed".into(),
            },
        },
        // Denied by Codex's own gate (an approval the host declined).
        "declined" | "denied" => ToolOutcome::Denied {
            req_id: item["id"].as_str().unwrap_or("").to_string(),
        },
        _ => ToolOutcome::Ok,
    }
}

/// An `mcpToolCall` item's outcome and payload: the result's text blocks joined, or the
/// error's message.
fn mcp_outcome(item: &Value) -> (letibot_transcript::ToolOutcome, String) {
    use letibot_transcript::ToolOutcome;
    if let Some(err) = item["error"].as_str().filter(|e| !e.is_empty()) {
        return (
            ToolOutcome::Failed {
                reason: err.to_string(),
            },
            String::new(),
        );
    }
    let payload = item["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    match item["status"].as_str().unwrap_or("") {
        "failed" => (
            ToolOutcome::Failed {
                reason: if payload.is_empty() {
                    "the tool failed".into()
                } else {
                    payload.clone()
                },
            },
            payload,
        ),
        _ => (ToolOutcome::Ok, payload),
    }
}

/// The words of a `turn/start` input: one text block per context block, then the words,
/// the same shape the claude engine sends its user message. Codex takes
/// `{"type":"text","text":…,"text_elements":[]}` items.
pub fn turn_input(context: &[String], words: &str) -> Vec<Value> {
    let mut blocks: Vec<Value> = context
        .iter()
        .map(String::as_str)
        .filter(|c| !c.trim().is_empty())
        .map(|c| json!({"type": "text", "text": c, "text_elements": []}))
        .collect();
    if !words.trim().is_empty() || blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": words, "text_elements": []}));
    }
    blocks
}

/// The pictures among `parts`, refused whole: Codex's `localImage` input is not wired
/// yet, and a turn that quietly drops a picture is worse than one that says it did.
pub fn refused_pictures<'a>(parts: impl Iterator<Item = &'a UserPart>) -> Vec<String> {
    parts
        .filter(|p| matches!(p, UserPart::Image { .. }))
        .enumerate()
        .map(|(i, _)| {
            format!(
                "[picture {} was not sent to Codex: image input is not wired on this \
                 engine yet]",
                i + 1
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Launch and process
// ---------------------------------------------------------------------------

/// How a session's app-server is started and what its thread runs at.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    /// The Codex home this process runs on: one shared per box, because the ChatGPT
    /// login's refresh token must not be forked by a copied `auth.json`.
    pub codex_home: PathBuf,
    /// `thread/start.model`; `None` is Codex's own default for the plan.
    pub model: Option<String>,
    pub sandbox: String,
    pub approval_policy: String,
    /// Per-thread dotted-key overrides (`mcp_servers.leticode.command`, …), verified live
    /// as the way to give a session its MCP servers without touching the shared config.
    pub config: Vec<(String, Value)>,
    /// The thread to `thread/resume` instead of starting one: after a daemon restart, or
    /// after a rollout was written to carry the conversation onto the engine.
    pub resume_thread: Option<String>,
    /// The letibot session this process is the engine of, so the bridge inside its MCP
    /// server speaks as that session's seat.
    pub session: String,
    /// Anything else the operator passes through to `codex app-server`.
    pub extra: Vec<String>,
}

impl Launch {
    /// The app-server's argv: stdio transport, one process per session. Everything else
    /// - thread, model, approvals - is RPC, not argv.
    pub fn args(&self) -> Vec<String> {
        let mut a = ["app-server", "--listen", "stdio://"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        a.extend(self.extra.iter().cloned());
        a
    }

    /// The `thread/start` params for this launch, at `cwd`.
    pub fn thread_params(&self, cwd: &Path) -> Value {
        let mut params = json!({
            "cwd": cwd.display().to_string(),
            "approvalPolicy": self.approval_policy,
            // 0.180 defaults eligible workspace-write threads to its own auto-reviewer; letibot
            // is the gate, so approval requests are routed to this host.
            "approvalsReviewer": "user",
            "sandbox": self.sandbox,
        });
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        if !self.config.is_empty() {
            let mut cfg = serde_json::Map::new();
            for (k, v) in &self.config {
                cfg.insert(k.clone(), v.clone());
            }
            params["config"] = Value::Object(cfg);
        }
        params
    }

    /// The `thread/resume` params for a stored thread: the same cwd, sandbox, approval and
    /// config the thread would start with, so a resumed session keeps its boundary.
    pub fn resume_params(&self, id: &str, cwd: &Path) -> Value {
        let mut params = self.thread_params(cwd);
        params["threadId"] = json!(id);
        params
    }
}

/// What the reader thread and the turn share.
#[derive(Debug)]
pub struct Live {
    pub in_turn: bool,
    pub last_line: Instant,
    /// Lines on the channel no turn has read yet.
    pub unread: usize,
}

/// The variable that tells the bridge inside Codex's MCP server which session it speaks as.
pub const ROOM_SESSION_ENV: &str = "LETIBOT_ROOM_SESSION";

/// The session's MCP servers as `thread/start` config: dotted keys per server, so a thread
/// gets its tools without any shared `config.toml`. The letibot bridge leads, named for this
/// session - its tools must speak as this seat - and a server whose shape Codex's config
/// cannot hold is left out with its reason: a TLS pin (`ca_file`), or a name with a dot,
/// which would split the dotted key.
pub fn mcp_thread_config(
    session: &str,
    servers: &[letibot_mcp_client::ServerSpec],
) -> (Vec<(String, Value)>, Vec<String>) {
    use letibot_mcp_client::Transport;
    let bridge = crate::claude_engine::home::BRIDGE;
    let mut out = Vec::new();
    let mut left_out = Vec::new();
    if servers.iter().any(|s| s.name == bridge.0) {
        left_out.push(format!(
            "`{}`: the session defines that name, so the letibot bridge steps aside",
            bridge.0
        ));
    } else {
        out.push((format!("mcp_servers.{}.command", bridge.0), json!(bridge.1)));
        out.push((
            format!("mcp_servers.{}.env.{ROOM_SESSION_ENV}", bridge.0),
            json!(session),
        ));
    }
    for s in servers {
        if s.name.is_empty() || s.name.contains('.') {
            left_out.push(format!(
                "`{}`: its name is not a key Codex's config can hold",
                s.name
            ));
            continue;
        }
        let p = format!("mcp_servers.{}.", s.name);
        match &s.transport {
            Transport::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                out.push((format!("{p}command"), json!(command)));
                if !args.is_empty() {
                    out.push((format!("{p}args"), json!(args)));
                }
                for (k, v) in env {
                    out.push((format!("{p}env.{k}"), json!(v)));
                }
                if let Some(cwd) = cwd {
                    out.push((format!("{p}cwd"), json!(cwd.display().to_string())));
                }
            }
            Transport::Http {
                ca_file: Some(_), ..
            } => {
                left_out.push(format!(
                    "`{}`: its `ca_file` is a pin Codex has no setting for",
                    s.name
                ));
                continue;
            }
            Transport::Http { url, headers, .. } => {
                out.push((format!("{p}url"), json!(url)));
                for (k, v) in headers {
                    out.push((format!("{p}http_headers.{k}"), json!(v)));
                }
            }
        }
        // The spec's per-call timeout, under the one name Codex has for it.
        out.push((
            format!("{p}tool_timeout_sec"),
            json!(s.timeout.as_secs().max(1)),
        ));
    }
    (out, left_out)
}

/// One session's `codex app-server`, its stdin, and its stdout as lines on a channel.
pub struct Proc {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<std::process::ChildStdin>>>,
    pub lines: Receiver<String>,
    pub live: Arc<Mutex<Live>>,
    stderr: Arc<crate::claude_engine::StderrTail>,
    /// The thread Codex named, once `thread/start` answered.
    pub thread: Option<String>,
    /// The turn in flight, from `turn/started` or the `turn/start` reply.
    pub turn: Option<String>,
    /// Whether the `initialize` handshake has been answered.
    pub initialized: bool,
    asks: u64,
}

impl Proc {
    /// Start the session's app-server in `cwd`, with the daemon's environment minus the
    /// billing variables and with `CODEX_HOME` pointed at the shared home.
    pub fn spawn(cwd: &Path, launch: &Launch) -> std::io::Result<Proc> {
        Self::start(Path::new("codex"), cwd, launch, std::env::vars_os())
    }

    /// [`Proc::spawn`] with the program and the inherited environment named: a test's
    /// stand-in for the CLI and for what the daemon would have passed on.
    pub(crate) fn start(
        program: &Path,
        cwd: &Path,
        launch: &Launch,
        inherited: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> std::io::Result<Proc> {
        std::fs::create_dir_all(&launch.codex_home)?;
        let mut cmd = Command::new(program);
        cmd.args(launch.args())
            .env_clear()
            .envs(child_env(inherited))
            .env("CODEX_HOME", &launch.codex_home)
            .env(ROOM_SESSION_ENV, &launch.session);
        let mut child = cmd
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let err = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("no stderr"))?;
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let live = Arc::new(Mutex::new(Live {
            in_turn: false,
            last_line: Instant::now(),
            unread: 0,
        }));
        let (tx, lines): (Sender<String>, Receiver<String>) = mpsc::channel();
        let reader_live = live.clone();
        std::thread::Builder::new()
            .name("codex-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let mut l = reader_live.lock().unwrap_or_else(|e| e.into_inner());
                    l.last_line = Instant::now();
                    l.unread += 1;
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })?;
        let stderr = Arc::new(crate::claude_engine::StderrTail::default());
        {
            let stderr = stderr.clone();
            std::thread::Builder::new()
                .name("codex-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(err).lines() {
                        let Ok(line) = line else { break };
                        stderr.keep(line);
                    }
                    stderr.end();
                })?;
        }
        Ok(Proc {
            child: Arc::new(Mutex::new(child)),
            stdin,
            lines,
            live,
            stderr,
            thread: None,
            turn: None,
            initialized: false,
            asks: 0,
        })
    }

    fn next_id(&mut self, kind: &str) -> String {
        self.asks += 1;
        format!("letibot-{kind}-{}", self.asks)
    }

    /// Write one JSON-RPC request, returning the id it went out under.
    pub fn request(&mut self, method: &str, params: Value) -> std::io::Result<String> {
        let id = self.next_id(method);
        self.write(&request_line(&id, method, params))?;
        Ok(id)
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

    /// The child's last stderr lines, with any that may hold a credential left out.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    /// Wait up to `patience` for the process to end and its stderr to be read whole.
    pub fn wait_exit(&mut self, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        loop {
            let running = matches!(
                self.child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_wait(),
                Ok(None)
            );
            if !running && self.stderr.ended() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Running, with its stdin still open.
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

    /// Stop: `turn/interrupt` for the thread's turn in flight. Codex answers the request
    /// and ends the turn with `status: "interrupted"`.
    pub fn interrupt(&mut self) -> std::io::Result<()> {
        let mut params = json!({});
        if let Some(t) = &self.thread {
            params["threadId"] = json!(t);
        }
        if let Some(t) = &self.turn {
            params["turnId"] = json!(t);
        }
        let id = self.next_id("interrupt");
        self.write(&request_line(&id, "turn/interrupt", params))
    }

    /// A line was taken off the channel.
    pub fn took_a_line(&self) {
        let mut l = self.live.lock().unwrap_or_else(|e| e.into_inner());
        l.unread = l.unread.saturating_sub(1);
    }

    pub fn set_in_turn(&self, on: bool) {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).in_turn = on;
    }

    /// Close stdin: the app-server winds down with it.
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

/// What the turn says when the process dies under it.
pub fn mid_turn_exit(tail: &[String]) -> String {
    let mut said = "`codex app-server` exited in the middle of the turn".to_string();
    if !tail.is_empty() {
        said.push_str("; its last lines on stderr:\n");
        said.push_str(&tail.join("\n"));
    }
    said
}

#[cfg(test)]
mod tests;
