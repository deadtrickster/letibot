//! `letibot-mcp head-api`: an OpenAI-compatible endpoint that makes LibreChat another head of a
//! letibot session.
//!
//! ```text
//!   LibreChat ──POST /v1/chat/completions, Bearer <token>──▶ this ──unix socket──▶ the session's daemon
//! ```
//!
//! Every completion is an EPHEMERAL HEAD: it attaches over the head protocol, sends the user's
//! line as a `Prompt` frame (queued if a turn is running), renders the session's own events as
//! OpenAI SSE, answers cards with the head's `Answer`/`AnswerQuestion` frames, sends `/stop` as
//! an `Interrupt`, and detaches when the turn ends or the client goes away - never interrupting
//! on a disconnect. Nothing here is a second path into a session: the daemon, the record, the
//! permissions and the seat ownership are the ones every head meets.
//!
//! Auth is a bearer token file (0600) with one `<label> <token>` per line. The label is the
//! source recorded on the head this request attaches as (`librechat:<label>`), and the words stay
//! the operator's (`Voice::Operator`) - a LibreChat account is an operator's own head, not an
//! agent. `allow_always` is shown on a permission card but never answered here: a durable rule is
//! the operator's at a TUI head, so this server refuses that option and leaves the card open.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{DecisionOption, Envelope, OptionKind, SessionEvent};
use letibot_sessionlog::protocol::{Ack, Caps, FEATURE_QUEUE_PROMPT, PromptDelivery, ServerFrame};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::view::OpenDecision;
use letibot_transcript::{ToolOutcome, TranscriptItem, UserPart};
use serde_json::{Value, json};

/// The most bytes one completion body may be. LibreChat resends the whole history on every
/// message and this server ignores all of it but the last user line; the bound is memory, not
/// meaning.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

pub const PATH_MODELS: &str = "/v1/models";
pub const PATH_CHAT: &str = "/v1/chat/completions";

/// The identity prefix each token's label is recorded under.
pub const IDENTITY_PREFIX: &str = "librechat";

/// The head kind this server attaches as: `remote` is the protocol's word for a program holding a
/// head, and it is the operator role on the socket (`Role::of`).
pub const HEAD_KIND: &str = "remote";

/// How often a quiet stream sends a comment so a vanished client is noticed before the turn ends.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// How long one completion stream follows a turn. A session turn can run for a long time; past
/// this the stream ends as a timeout and the head detaches, never interrupting.
pub const TURN_PATIENCE: Duration = Duration::from_secs(30 * 60);

/// How long `/stop` waits for the turn's terminal event.
pub const STOP_PATIENCE: Duration = Duration::from_secs(60);

/// One bearer token and the label that names its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub label: String,
    pub token: String,
}

/// Where `letibot-mcp head-api` binds and where its bearer tokens come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub listen: Option<SocketAddr>,
    pub token_file: Option<PathBuf>,
}

/// `head-api --listen ADDR:PORT --token-file PATH`. The flag parser is `web`'s: the two servers
/// take the same two flags, so a spelling cannot drift.
pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let o = crate::web::parse_args(args)?;
    Ok(Options {
        listen: o.listen,
        token_file: o.token_file,
    })
}

/// Parse the token file: one `<label> <token>` per line, `#` comments and blank lines skipped.
/// Every message names the line and never the token.
pub fn read_tokens(path: &Path) -> Result<Vec<Token>, String> {
    let text = crate::web::token_file_text(path)?;
    let mut out: Vec<Token> = Vec::new();
    for (at, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = at + 1;
        let words: Vec<&str> = line.split_whitespace().collect();
        let pair: Option<(&str, &str)> = match words.as_slice() {
            [label, token] => Some((label, token)),
            // `label:token` is one field: a colon is the other spelling of the separator.
            [one] => one.split_once(':'),
            _ => None,
        };
        let Some((first, second)) = pair else {
            return Err(format!(
                "{}:{n}: a token line is `<label> <token>` (one label, one token, no spaces)",
                path.display()
            ));
        };
        let label = first.trim_end_matches(':').to_string();
        if label.is_empty() || label.chars().any(char::is_control) {
            return Err(format!(
                "{}:{n}: the label is empty or has a control character",
                path.display()
            ));
        }
        if out.iter().any(|t| t.token == second) {
            return Err(format!(
                "{}:{n}: this token appears twice; one token has one label and one source",
                path.display()
            ));
        }
        out.push(Token {
            label,
            token: second.to_string(),
        });
    }
    if out.is_empty() {
        return Err(format!(
            "{}: no tokens; write one `<label> <token>` per line",
            path.display()
        ));
    }
    Ok(out)
}

/// One attached head and the snapshot the attach answered with.
struct Live {
    client: HeadClient,
    rx: Receiver<Inbound>,
    open: Vec<OpenDecision>,
    turn_running: bool,
    detached: bool,
}

impl Live {
    fn detach(&mut self) {
        if !self.detached {
            self.detached = true;
            let _ = self.client.detach();
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Attach as a head that may prompt and decide, with the full snapshot: the open cards, the
/// running turn and the session's own name come back in `Hello`.
fn attach_live(socket: &Path, session: &str, identity: &str) -> Result<Live, String> {
    let caps = Caps {
        can_decide: true,
        row_bodies: true,
        features: vec![FEATURE_QUEUE_PROMPT.to_string()],
        ..Caps::default()
    };
    let (client, hello, reader) = HeadClient::attach(socket, session, 0, HEAD_KIND, identity, caps)
        .map_err(|e| format!("could not attach to {session}: {e}"))?;
    let ServerFrame::Hello { snapshot, .. } = hello else {
        return Err(format!(
            "attach to {session} answered {hello:?}, not a Hello"
        ));
    };
    let (open, turn_running) = match snapshot {
        Some(s) => (
            s.open_decisions.clone(),
            s.turn.as_ref().is_some_and(|t| t.state.is_running()),
        ),
        None => (Vec::new(), false),
    };
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("head-api-pump".into())
        .spawn(move || pump(reader, tx))
        .map_err(|e| format!("no thread to read {session}'s frames: {e}"))?;
    Ok(Live {
        client,
        rx,
        open,
        turn_running,
        detached: false,
    })
}

/// A card waiting for an answer, as this server remembers it across requests and as it renders
/// it to a chat client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardOption {
    pub option_id: String,
    pub label: String,
    /// The wire's `OptionKind`: `allow_once`, `allow_session`, `allow_always`, `reject_once`,
    /// `reject_always`.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCard {
    pub req_id: String,
    /// `permission` or `question`.
    pub kind: String,
    pub summary: String,
    pub target: String,
    pub options: Vec<CardOption>,
    pub choices: Vec<String>,
    pub options_note: String,
    pub because: String,
}

fn kind_word(k: OptionKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn card_from_event(e: &SessionEvent) -> Option<PendingCard> {
    let SessionEvent::DecisionRequested {
        req_id,
        kind,
        summary,
        target,
        options,
        choices,
        options_note,
        because,
        ..
    } = e
    else {
        return None;
    };
    Some(PendingCard {
        req_id: req_id.clone(),
        kind: kind.clone(),
        summary: summary.clone(),
        target: target.clone(),
        options: options
            .iter()
            .map(|o: &DecisionOption| CardOption {
                option_id: o.option_id.clone(),
                label: o.label.clone(),
                kind: kind_word(o.kind),
            })
            .collect(),
        choices: choices.clone(),
        options_note: options_note.clone(),
        because: because.clone(),
    })
}

fn card_from_open(d: &OpenDecision) -> PendingCard {
    PendingCard {
        req_id: d.req_id.clone(),
        kind: d.kind.clone(),
        summary: d.summary.clone(),
        target: d.target.clone(),
        options: d
            .options
            .iter()
            .map(|o| CardOption {
                option_id: o.option_id.clone(),
                label: o.label.clone(),
                kind: kind_word(o.kind),
            })
            .collect(),
        choices: d.choices.clone(),
        options_note: d.options_note.clone(),
        because: d.because.clone(),
    }
}

fn is_allow_always(o: &CardOption) -> bool {
    o.option_id == "allow_always" || o.kind == "allow_always"
}

/// The markdown block a card becomes in the chat: a permission's numbered ladder, or a question's
/// numbered choices with the head's own `Reply…` row named last.
pub fn describe_card(card: &PendingCard) -> String {
    let mut s = String::new();
    if card.kind == "question" {
        s.push_str("**The session asks a question**\n");
        s.push_str(card.summary.trim());
        s.push('\n');
        if !card.because.trim().is_empty() {
            s.push_str(&format!("_{}_\n", card.because.trim()));
        }
        if !card.choices.is_empty() {
            for (i, choice) in card.choices.iter().enumerate() {
                s.push_str(&format!("{}. {}\n", i + 1, choice.trim()));
            }
            s.push_str(
                "\nReply with an option number or its label, or reply in your own words (Reply…).\n",
            );
        } else {
            s.push_str("\nReply with your answer.\n");
        }
    } else {
        s.push_str("**The session needs permission**\n");
        if !card.summary.trim().is_empty() {
            s.push_str(card.summary.trim());
            s.push('\n');
        }
        if !card.target.trim().is_empty() {
            s.push_str(&format!("`{}`\n", card.target.trim()));
        }
        for (i, o) in card.options.iter().enumerate() {
            if is_allow_always(o) {
                s.push_str(&format!(
                    "{}. {} _(shown; only answerable from a TUI head)_\n",
                    i + 1,
                    o.label.trim()
                ));
            } else {
                s.push_str(&format!("{}. {}\n", i + 1, o.label.trim()));
            }
        }
        if !card.options_note.trim().is_empty() {
            s.push_str(&format!("_{}_\n", card.options_note.trim()));
        }
        s.push_str("\nReply with an option number or its label.\n");
    }
    s
}

/// What one user message does to an open card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardMove {
    Permission {
        index: usize,
        option_id: String,
    },
    /// The API refuses this rung: it is the operator's own at a TUI head, never a program's.
    AllowAlwaysRefused {
        label: String,
    },
    Question(QuestionAnswer),
    /// A permission card and text that names no option of its ladder.
    NoAnswer,
}

/// Read the next user message against an open card: a 1-based number or an exact label chooses,
/// for a question anything else is the `Reply…` free answer, and for a permission anything else
/// answers nothing.
pub fn card_move(text: &str, card: &PendingCard) -> CardMove {
    let t = text.trim();
    if card.kind == "question" {
        if let Ok(n) = t.parse::<usize>()
            && (1..=card.choices.len()).contains(&n)
        {
            return CardMove::Question(QuestionAnswer::choosing(n - 1));
        }
        if let Some(i) = card
            .choices
            .iter()
            .position(|c| c.trim().eq_ignore_ascii_case(t))
        {
            return CardMove::Question(QuestionAnswer::choosing(i));
        }
        return CardMove::Question(QuestionAnswer::free(t));
    }
    let picked = match t.parse::<usize>() {
        Ok(n) if (1..=card.options.len()).contains(&n) => Some(n - 1),
        _ => card.options.iter().position(|o| {
            o.label.trim().eq_ignore_ascii_case(t) || o.option_id.eq_ignore_ascii_case(t)
        }),
    };
    let Some(index) = picked else {
        return CardMove::NoAnswer;
    };
    let opt = &card.options[index];
    if is_allow_always(opt) {
        return CardMove::AllowAlwaysRefused {
            label: opt.label.clone(),
        };
    }
    CardMove::Permission {
        index,
        option_id: opt.option_id.clone(),
    }
}

/// What the server answers with.
pub struct Server {
    pub tokens: Vec<Token>,
    pub store: PathBuf,
    pub rundir: PathBuf,
    pub host: String,
    /// The card this server last streamed for a session, by session id. Adopted again from the
    /// snapshot when the daemon still holds it open, so a restart of this server does not lose it.
    pending: std::sync::Mutex<HashMap<String, PendingCard>>,
}

impl Server {
    pub fn new(tokens: Vec<Token>, store: PathBuf, rundir: PathBuf, host: String) -> Server {
        Server {
            tokens,
            store,
            rundir,
            host,
            pending: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The label of the token `given` equals, in constant time per entry.
    pub fn authorize(&self, given: &str) -> Option<&str> {
        if given.is_empty() {
            return None;
        }
        let mut found: Option<&str> = None;
        for t in &self.tokens {
            if crate::browser::same(given.as_bytes(), t.token.as_bytes()) {
                found = Some(t.label.as_str());
            }
        }
        found
    }

    fn pending_for(&self, session: &str, open: &[OpenDecision]) -> Option<PendingCard> {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(card) = g.get(session) {
            if open.iter().any(|d| d.req_id == card.req_id) {
                return Some(card.clone());
            }
            g.remove(session);
        }
        if let Some(d) = open.first() {
            let card = card_from_open(d);
            g.insert(session.to_string(), card.clone());
            return Some(card);
        }
        None
    }

    fn set_pending(&self, session: &str, card: PendingCard) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.to_string(), card);
    }

    fn clear_pending(&self, session: &str, req_id: &str) {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if g.get(session).is_some_and(|c| c.req_id == req_id) {
            g.remove(session);
        }
    }
}

/// One exposed session as `/v1/models` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    pub session_id: String,
    pub model_id: String,
    pub title: String,
    pub workspace: String,
    pub socket: PathBuf,
    pub created_ms: i64,
}

/// The sessions of this box's daemons with `/remote-control` on and a daemon answering on the
/// socket their workspace hashes to.
pub fn exposed(store_path: &Path, rundir: &Path, host: &str) -> Result<Vec<Exposed>, String> {
    if !crate::store::exists(store_path) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(store_path, "session", None)?;
    let rows = store
        .remote_control_sessions()
        .map_err(|e| format!("{}: {e}", store_path.display()))?;
    let mut out = Vec::new();
    for s in rows {
        let socket =
            crate::daemon::socket_in(rundir, &crate::daemon::key(Path::new(&s.workspace_root)));
        if !crate::daemon::is_up(&socket) {
            continue;
        }
        let title = s.title.clone().unwrap_or_default();
        let name = if title.trim().is_empty() {
            letibot_sessionlog::registry::short_id(&s.id)
        } else {
            title.trim().to_string()
        };
        out.push(Exposed {
            model_id: format!("{name}@{host}"),
            session_id: s.id.clone(),
            title,
            workspace: s.workspace_root.clone(),
            socket,
            created_ms: s.created_ms,
        });
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.created_ms));
    Ok(out)
}

/// A model id names an exposed session by its current display id, its id, or the short id an
/// untitled conversation was listed under before its first turn gave it a title: a chat a client
/// started under `…abcd@box` keeps resolving after the session is auto-titled.
fn names(model: &str, row: &Exposed, host: &str) -> bool {
    if model == row.model_id || model == row.session_id {
        return true;
    }
    let (name, boxname) = match model.rsplit_once('@') {
        Some((n, b)) => (n, Some(b)),
        None => (model, None),
    };
    if let Some(b) = boxname
        && b != host
    {
        return false;
    }
    let short = letibot_sessionlog::registry::short_id(&row.session_id);
    let title = row.title.trim();
    name == row.session_id || name == short || (!title.is_empty() && name == title)
}

fn resolve_exposed(server: &Server, model: &str) -> Result<Option<Exposed>, String> {
    let rows = exposed(&server.store, &server.rundir, &server.host)?;
    Ok(rows.into_iter().find(|r| names(model, r, &server.host)))
}

// ---------------------------------------------------------------------------
// the OpenAI wire
// ---------------------------------------------------------------------------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut raw = vec![0u8; bytes];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .is_ok();
    if !ok {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        return format!("{n:016x}");
    }
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

fn openai_error(stream: &mut TcpStream, status: u16, why: &str) {
    let body = json!({
        "error": {
            "message": why,
            "type": "invalid_request_error",
        }
    });
    crate::browser::http::json(stream, status, None, &body);
}

/// The text of one OpenAI message content field: a string, or the text parts of an array.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .map(|p| p.get("text").and_then(Value::as_str).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Only the last user message: LibreChat resends the history every request, and the session keeps
/// its own conversation, so the history is ignored.
pub fn last_user_message(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    let last = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))?;
    let text = content_text(last.get("content").unwrap_or(&Value::Null));
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

struct Emitter<'a> {
    stream: &'a mut TcpStream,
    streaming: bool,
    opened: bool,
    id: String,
    created: u64,
    model: String,
    content: String,
    reasoning: String,
    gone: bool,
}

impl<'a> Emitter<'a> {
    fn new(stream: &'a mut TcpStream, streaming: bool, model: &str) -> Emitter<'a> {
        Emitter {
            stream,
            streaming,
            opened: false,
            id: format!("chatcmpl-{}", random_hex(12)),
            created: now_secs(),
            model: model.to_string(),
            content: String::new(),
            reasoning: String::new(),
            gone: false,
        }
    }

    fn open(&mut self) -> bool {
        if self.opened {
            return !self.gone;
        }
        self.opened = true;
        if !self.streaming {
            return true;
        }
        let ok = write!(
            self.stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        )
        .and_then(|_| self.stream.flush())
        .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    fn chunk(&mut self, delta: Value, finish_reason: Option<&str>) -> bool {
        if !self.streaming || self.gone {
            return !self.gone;
        }
        if !self.open() {
            return false;
        }
        let chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        let ok = write!(self.stream, "data: {chunk}\n\n")
            .and_then(|_| self.stream.flush())
            .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    fn content(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return !self.gone;
        }
        self.content.push_str(text);
        self.chunk(json!({ "content": text }), None)
    }

    fn reasoning(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return !self.gone;
        }
        self.reasoning.push_str(text);
        self.chunk(json!({ "reasoning_content": text }), None)
    }

    fn heartbeat(&mut self) -> bool {
        if !self.streaming || !self.opened || self.gone {
            return !self.gone;
        }
        let ok = write!(self.stream, ": keepalive\n\n")
            .and_then(|_| self.stream.flush())
            .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    /// Finish the stream (SSE tail + `[DONE]`) or answer the JSON body, and give the body back
    /// for the non-streaming caller to write.
    fn conclude(&mut self, finish_reason: &str) -> Option<Value> {
        if self.streaming {
            if !self.gone {
                let _ = self.open();
            }
            if !self.gone && self.opened {
                let _ = self.chunk(json!({}), Some(finish_reason));
                let _ = write!(self.stream, "data: [DONE]\n\n");
                let _ = self.stream.flush();
            }
            None
        } else {
            let mut message = json!({ "role": "assistant", "content": self.content });
            if !self.reasoning.is_empty() {
                message["reasoning_content"] = json!(self.reasoning);
            }
            Some(json!({
                "id": self.id,
                "object": "chat.completion",
                "created": self.created,
                "model": self.model,
                "choices": [{
                    "index": 0,
                    "message": message,
                    "finish_reason": finish_reason,
                }],
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// the server
// ---------------------------------------------------------------------------

/// Accept forever, one thread per connection: an OpenAI-compatible HTTP server whose every
/// completion is a head of a session.
pub fn serve(listener: TcpListener, server: Arc<Server>) {
    for stream in listener.incoming().flatten() {
        let server = server.clone();
        let _ = std::thread::Builder::new()
            .name("head-api-conn".into())
            .spawn(move || {
                let mut stream = stream;
                handle(&mut stream, &server);
            });
    }
}

fn handle(stream: &mut TcpStream, server: &Server) {
    let req = match crate::browser::http::read_request(stream, MAX_BODY) {
        Ok(r) => r,
        Err(r) => return openai_error(stream, r.status, &r.why),
    };
    let given = crate::web::bearer(req.header("authorization")).unwrap_or_default();
    let Some(label) = server.authorize(given) else {
        return openai_error(
            stream,
            401,
            if given.is_empty() {
                "no bearer token: send `Authorization: Bearer <token>`"
            } else {
                "the bearer token is not this server's"
            },
        );
    };
    let label = label.to_string();
    let path = req.path.split('?').next().unwrap_or("");
    match (req.method.as_str(), path) {
        ("GET", PATH_MODELS) => models_route(stream, server),
        ("POST", PATH_CHAT) => chat_route(stream, server, &label, &req.body),
        (_, PATH_MODELS | PATH_CHAT) => openai_error(stream, 405, "wrong method"),
        _ => openai_error(stream, 404, &format!("no route {}", req.path)),
    }
}

fn models_route(stream: &mut TcpStream, server: &Server) {
    match exposed(&server.store, &server.rundir, &server.host) {
        Ok(rows) => {
            let data: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "id": r.model_id,
                        "object": "model",
                        "created": r.created_ms / 1000,
                        "owned_by": "letibot",
                        "session_id": r.session_id,
                    })
                })
                .collect();
            crate::browser::http::json(
                stream,
                200,
                None,
                &json!({ "object": "list", "data": data }),
            );
        }
        Err(why) => openai_error(stream, 500, &why),
    }
}

fn chat_route(stream: &mut TcpStream, server: &Server, label: &str, body: &[u8]) {
    let v: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return openai_error(stream, 400, &format!("the body is not JSON: {e}")),
    };
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let streaming = v.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let Some(text) = last_user_message(&v) else {
        return openai_error(
            stream,
            400,
            "no user message: send `messages` with at least one role `user` and non-empty content",
        );
    };
    let row = match resolve_exposed(server, &model) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return openai_error(
                stream,
                404,
                &format!(
                    "no exposed session `{model}`; `GET /v1/models` lists the sessions with \
                     `/remote-control on`"
                ),
            );
        }
        Err(why) => return openai_error(stream, 500, &why),
    };
    let identity = format!("{IDENTITY_PREFIX}:{label}");
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };

    if text == "/stop" {
        return stop_route(stream, &row, &mut live, streaming);
    }

    let card = server.pending_for(&row.session_id, &live.open);
    if let Some(card) = card {
        return card_route(stream, server, &row, &mut live, streaming, &card, &text);
    }

    // A normal message: the last user message only, queued if a turn is running.
    let client_request_id =
        match live
            .client
            .prompt_delivered(0, &text, Vec::new(), None, None, PromptDelivery::Queue)
        {
            Ok(id) => id,
            Err(e) => return openai_error(stream, 502, &format!("could not send the prompt: {e}")),
        };
    let outcome = {
        let mut emitter = Emitter::new(stream, streaming, &row.model_id);
        let wait = WaitFor::PromptRow {
            text: text.clone(),
            client_request_id: Some(client_request_id),
        };
        let end = follow_turn(&mut emitter, &mut live, server, &row.session_id, wait);
        match end {
            FollowEnd::Card(card) => server.set_pending(&row.session_id, card),
            FollowEnd::Ended | FollowEnd::ClientGone => {}
            FollowEnd::Failed(why) => {
                let said = format!("⚠ {why}");
                let _ = emitter.content(&said);
            }
            FollowEnd::Timeout => {
                let said = "⚠ no turn end before the stream's deadline; the session still has \
                            the message - this head detached without interrupting it";
                let _ = emitter.content(said);
            }
        }
        emitter.conclude("stop")
    };
    live.detach();
    if let Some(body) = outcome {
        crate::browser::http::json(stream, 200, None, &body);
    }
}

fn stop_route(stream: &mut TcpStream, row: &Exposed, live: &mut Live, streaming: bool) {
    if !live.turn_running {
        let body = {
            let mut e = Emitter::new(stream, streaming, &row.model_id);
            let _ = e.content("nothing is running in this session, so there is nothing to stop");
            e.conclude("stop")
        };
        if let Some(body) = body {
            crate::browser::http::json(stream, 200, None, &body);
        }
        return;
    }
    if let Err(e) = live.client.interrupt(0, "librechat /stop") {
        return openai_error(stream, 502, &format!("could not send the interrupt: {e}"));
    }
    let deadline = Instant::now() + STOP_PATIENCE;
    let mut stopped = false;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(Inbound::Frame(ServerFrame::Event(env))) => {
                let _ = live.client.ack(Ack {
                    seq: env.seq,
                    rendered: 1,
                    filtered: 0,
                });
                match &env.event {
                    SessionEvent::TurnInterrupted { .. }
                    | SessionEvent::TurnEnded { .. }
                    | SessionEvent::TurnFailed { .. } => {
                        stopped = true;
                        break;
                    }
                    _ => {}
                }
            }
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                let body = {
                    let mut e = Emitter::new(stream, streaming, &row.model_id);
                    let _ = e.content(&format!("the stop was refused: {reason}"));
                    e.conclude("stop")
                };
                if let Some(body) = body {
                    crate::browser::http::json(stream, 200, None, &body);
                }
                return;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let body = {
        let mut e = Emitter::new(stream, streaming, &row.model_id);
        let _ = e.content(if stopped {
            "stopped"
        } else {
            "the stop was sent; the turn has not reported its end yet"
        });
        e.conclude("stop")
    };
    if let Some(body) = body {
        crate::browser::http::json(stream, 200, None, &body);
    }
}

#[allow(clippy::too_many_arguments)]
fn card_route(
    stream: &mut TcpStream,
    server: &Server,
    row: &Exposed,
    live: &mut Live,
    streaming: bool,
    card: &PendingCard,
    text: &str,
) {
    match card_move(text, card) {
        CardMove::AllowAlwaysRefused { label } => {
            // Shown on the card, never answered from this head: a durable rule is the operator's
            // at a TUI head. The frame is not sent and the card stays open.
            let body = {
                let mut e = Emitter::new(stream, streaming, &row.model_id);
                let _ = e.content(&format!(
                    "`{label}` (allow_always) can only be answered from a TUI head. The card is \
                     still open: answer it from `leticode` or choose another option here."
                ));
                e.conclude("stop")
            };
            if let Some(body) = body {
                crate::browser::http::json(stream, 200, None, &body);
            }
        }
        CardMove::NoAnswer => {
            let body = {
                let mut e = Emitter::new(stream, streaming, &row.model_id);
                let _ = e.content(&format!(
                    "This session is waiting on a permission card, and that reply is not one of \
                     its options.\n\n{}",
                    describe_card(card)
                ));
                e.conclude("stop")
            };
            if let Some(body) = body {
                crate::browser::http::json(stream, 200, None, &body);
            }
        }
        CardMove::Permission { option_id, .. } => {
            if let Err(e) = live
                .client
                .answer_with(&card.req_id, &option_id, None, None)
            {
                return openai_error(stream, 502, &format!("could not answer the card: {e}"));
            }
            server.clear_pending(&row.session_id, &card.req_id);
            finish_after_answer(stream, server, row, live, streaming);
        }
        CardMove::Question(answer) => {
            if let Err(e) = live.client.answer_question(&card.req_id, answer) {
                return openai_error(stream, 502, &format!("could not answer the card: {e}"));
            }
            server.clear_pending(&row.session_id, &card.req_id);
            finish_after_answer(stream, server, row, live, streaming);
        }
    }
}

fn finish_after_answer(
    stream: &mut TcpStream,
    server: &Server,
    row: &Exposed,
    live: &mut Live,
    streaming: bool,
) {
    let body = {
        let mut emitter = Emitter::new(stream, streaming, &row.model_id);
        let end = follow_turn(&mut emitter, live, server, &row.session_id, WaitFor::None);
        match end {
            FollowEnd::Card(card) => {
                server.set_pending(&row.session_id, card);
            }
            FollowEnd::Failed(why) => {
                let said = format!("⚠ {why}");
                let _ = emitter.content(&said);
            }
            FollowEnd::Timeout => {
                let said = "⚠ the answer was sent, and the turn has not ended within the \
                            stream's deadline; this head detached without interrupting it";
                let _ = emitter.content(said);
            }
            FollowEnd::Ended | FollowEnd::ClientGone => {}
        }
        emitter.conclude("stop")
    };
    live.detach();
    if let Some(body) = body {
        crate::browser::http::json(stream, 200, None, &body);
    }
}

enum WaitFor {
    /// Wait until the prompt's own user row is appended before streaming the turn's events.
    PromptRow {
        text: String,
        client_request_id: Option<String>,
    },
    /// The turn is already continuing (a card was answered): stream its events at once.
    None,
}

enum FollowEnd {
    Ended,
    Card(PendingCard),
    Failed(String),
    Timeout,
    ClientGone,
}

fn user_text(item: &TranscriptItem) -> Option<(String, bool)> {
    match item {
        TranscriptItem::User { parts, speaker } => Some((
            parts
                .iter()
                .filter_map(|p| match p {
                    UserPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
            speaker.is_operator(),
        )),
        _ => None,
    }
}

fn outcome_word(o: &ToolOutcome) -> &'static str {
    match o {
        ToolOutcome::Ok => "ok",
        ToolOutcome::Abstained { .. } => "abstained",
        ToolOutcome::Failed { .. } => "failed",
        ToolOutcome::Denied { .. } => "denied",
        ToolOutcome::Timeout => "timeout",
        ToolOutcome::NotRun { .. } => "not run",
        ToolOutcome::Backgrounded { .. } => "backgrounded",
    }
}

/// The one line a tool call becomes in the assistant's content: `> bash: cargo test -p x - ok, 412
/// passed`.
fn tool_line(name: &str, target: &str, outcome: &ToolOutcome, payload: &str) -> String {
    let short: String = payload
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    let head = if target.trim().is_empty() {
        format!("> {name}")
    } else {
        format!("> {name}: {}", target.trim())
    };
    if short.is_empty() {
        format!("{head} - {}", outcome_word(outcome))
    } else {
        format!("{head} - {}, {short}", outcome_word(outcome))
    }
}

/// Append a tool line to the content, keeping it on its own markdown line.
fn emit_tool_line(emitter: &mut Emitter<'_>, line: &str) -> bool {
    let prefix = if emitter.content.is_empty() || emitter.content.ends_with('\n') {
        String::new()
    } else {
        "\n".to_string()
    };
    emitter.content(&format!("{prefix}{line}\n"))
}

/// Follow the session's events until the turn ends or raises a card. `wait` says whether the
/// user's own row must be seen first (a prompt that may be waiting behind a running turn).
fn follow_turn(
    emitter: &mut Emitter<'_>,
    live: &mut Live,
    server: &Server,
    session_id: &str,
    wait: WaitFor,
) -> FollowEnd {
    let deadline = Instant::now() + TURN_PATIENCE;
    let mut taken = matches!(wait, WaitFor::None);
    let wait_text = match &wait {
        WaitFor::PromptRow { text, .. } => Some(text.clone()),
        WaitFor::None => None,
    };
    let mut calls: HashMap<String, (String, String)> = HashMap::new();
    let mut finished: HashMap<String, ToolOutcome> = HashMap::new();
    let mut emitted: HashSet<String> = HashSet::new();
    let mut round_text = 0usize;
    let mut round_reasoning = 0usize;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return if emitter.gone {
                FollowEnd::ClientGone
            } else {
                FollowEnd::Timeout
            };
        }
        let inbound = match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(i) => i,
            Err(RecvTimeoutError::Timeout) => {
                if emitter.gone || !emitter.heartbeat() {
                    return FollowEnd::ClientGone;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return FollowEnd::Failed("the head's event feed stopped".into());
            }
        };
        let frame = match inbound {
            Inbound::Frame(f) => f,
            Inbound::Unreadable(_) => continue,
        };
        match frame {
            ServerFrame::Event(Envelope { seq, event, .. }) => {
                let _ = live.client.ack(Ack {
                    seq,
                    rendered: 1,
                    filtered: 0,
                });
                // A card belongs to the session whoever's turn raised it: an open card is always
                // the thing a head is most owed, so it streams even before this prompt's row.
                if let Some(card) = card_from_event(&event) {
                    server.set_pending(session_id, card.clone());
                    let block = describe_card(&card);
                    if !emitter.content(&block) {
                        return FollowEnd::ClientGone;
                    }
                    return FollowEnd::Card(card);
                }
                let row: Option<&TranscriptItem> = match &event {
                    SessionEvent::TranscriptAppended {
                        item: Some(item), ..
                    } => Some(item.as_ref()),
                    SessionEvent::TranscriptContent { item, .. } => Some(item.as_ref()),
                    _ => None,
                };
                if !taken {
                    if let (Some(want), Some(row)) = (&wait_text, row)
                        && let Some((said, operator)) = user_text(row)
                        && operator
                        && said.trim() == want.trim()
                    {
                        taken = true;
                    }
                    continue;
                }
                match &event {
                    SessionEvent::Delta { target, text, .. } => {
                        use letibot_sessionlog::event::DeltaTarget;
                        match target {
                            DeltaTarget::Text => {
                                round_text += text.len();
                                if !emitter.content(text) {
                                    return FollowEnd::ClientGone;
                                }
                            }
                            DeltaTarget::Reasoning => {
                                round_reasoning += text.len();
                                if !emitter.reasoning(text) {
                                    return FollowEnd::ClientGone;
                                }
                            }
                            DeltaTarget::ToolCall => {}
                        }
                    }
                    SessionEvent::ToolCallProposed {
                        call_id,
                        name,
                        target,
                        ..
                    } => {
                        calls.insert(call_id.clone(), (name.clone(), target.clone()));
                    }
                    SessionEvent::ToolFinished {
                        call_id, outcome, ..
                    } => {
                        finished.insert(call_id.clone(), outcome.clone());
                    }
                    SessionEvent::TranscriptAppended { .. }
                    | SessionEvent::TranscriptContent { .. } => {
                        if let Some(row) = row {
                            match row {
                                TranscriptItem::Assistant { text, .. }
                                    if round_text == 0 && !text.trim().is_empty() =>
                                {
                                    round_text = text.len();
                                    if !emitter.content(text) {
                                        return FollowEnd::ClientGone;
                                    }
                                }
                                TranscriptItem::Reasoning { text, .. }
                                    if round_reasoning == 0 && !text.is_empty() =>
                                {
                                    round_reasoning = text.len();
                                    if !emitter.reasoning(text) {
                                        return FollowEnd::ClientGone;
                                    }
                                }
                                TranscriptItem::ToolResult {
                                    call_id,
                                    name,
                                    outcome,
                                    payload,
                                    ..
                                } if emitted.insert(call_id.clone()) => {
                                    let target = calls
                                        .get(call_id)
                                        .map(|c| c.1.as_str())
                                        .unwrap_or_default();
                                    let line = tool_line(name, target, outcome, payload);
                                    if !emit_tool_line(emitter, &line) {
                                        return FollowEnd::ClientGone;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    SessionEvent::TurnFinished { ends_turn, .. } => {
                        if *ends_turn {
                            flush_tool_lines(emitter, &calls, &finished, &mut emitted);
                            return FollowEnd::Ended;
                        }
                        round_text = 0;
                        round_reasoning = 0;
                    }
                    SessionEvent::TurnEnded { .. } => {
                        flush_tool_lines(emitter, &calls, &finished, &mut emitted);
                        return FollowEnd::Ended;
                    }
                    SessionEvent::TurnInterrupted { .. } => {
                        return FollowEnd::Ended;
                    }
                    SessionEvent::TurnFailed { error, .. } => {
                        return FollowEnd::Failed(error.clone());
                    }
                    _ => {}
                }
            }
            ServerFrame::Accepted { .. } => {}
            ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            } => {
                if let WaitFor::PromptRow {
                    client_request_id: Some(mine),
                    ..
                } = &wait
                    && mine == &client_request_id
                {
                    return FollowEnd::Failed(format!("the daemon refused the prompt: {reason}"));
                }
                if wait_text.is_none() {
                    return FollowEnd::Failed(format!("the daemon refused the answer: {reason}"));
                }
            }
            ServerFrame::Bye { reason } => {
                return FollowEnd::Failed(format!("the daemon went away: {reason}"));
            }
            _ => {}
        }
    }
}

/// Emit the lines of calls that finished without a tool result row this head could see.
fn flush_tool_lines(
    emitter: &mut Emitter<'_>,
    calls: &HashMap<String, (String, String)>,
    finished: &HashMap<String, ToolOutcome>,
    emitted: &mut HashSet<String>,
) {
    for (call_id, outcome) in finished {
        if emitted.insert(call_id.clone()) {
            let (name, target) = calls
                .get(call_id)
                .cloned()
                .unwrap_or_else(|| (String::new(), String::new()));
            if name.is_empty() {
                continue;
            }
            let line = tool_line(&name, &target, outcome, "");
            let _ = emit_tool_line(emitter, &line);
        }
    }
}

/// Run the mode and return the exit code. The address is bound exactly as given, and the token
/// file's mode is checked before the listener opens.
pub fn run(options: Options) -> i32 {
    let Some(addr) = options.listen else {
        eprintln!("letibot-mcp head-api: --listen ADDR:PORT is required; this server is HTTP only");
        return 2;
    };
    let path = options.token_file.unwrap_or_default();
    let tokens = match read_tokens(&path) {
        Ok(t) => t,
        Err(why) => {
            eprintln!("letibot-mcp head-api: {why}");
            return 2;
        }
    };
    let store = match crate::daemon::default_store() {
        Ok(s) => s,
        Err(why) => {
            eprintln!("letibot-mcp head-api: {why}");
            return 2;
        }
    };
    let rundir = crate::daemon::rundir();
    let host = letibot_room::id::seat_host(&crate::channel::data_dir());
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("letibot-mcp head-api: cannot bind {addr}: {e}");
            return 1;
        }
    };
    let bound = listener.local_addr().unwrap_or(addr);
    eprintln!(
        "letibot-mcp head-api: serving OpenAI-compatible /v1 on http://{bound}; {} token(s) from {}; \
         store {}; box {host}",
        tokens.len(),
        path.display(),
        store.display()
    );
    serve(listener, Arc::new(Server::new(tokens, store, rundir, host)));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(kind: &str) -> PendingCard {
        PendingCard {
            req_id: "r1".into(),
            kind: kind.into(),
            summary: "which database?".into(),
            target: String::new(),
            options: vec![
                CardOption {
                    option_id: "allow_once".into(),
                    label: "Allow this one".into(),
                    kind: "allow_once".into(),
                },
                CardOption {
                    option_id: "allow_always".into(),
                    label: "Always allow `read`".into(),
                    kind: "allow_always".into(),
                },
                CardOption {
                    option_id: "deny".into(),
                    label: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
            choices: vec!["postgres".into(), "sqlite".into()],
            options_note: String::new(),
            because: "the schema depends on it".into(),
        }
    }

    #[test]
    fn a_token_file_is_one_label_and_one_token_per_line() {
        let dir = std::env::temp_dir().join(format!("head-api-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        std::fs::write(&path, "# comment\nalice s3cret-one\nphone:s3cret-two\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = read_tokens(&path).expect("two tokens");
        assert_eq!(tokens[0].label, "alice");
        assert_eq!(tokens[1].label, "phone");
        assert_eq!(tokens[0].token, "s3cret-one");
        let server = Server::new(
            tokens,
            PathBuf::from("/nowhere.db"),
            PathBuf::from("/nowhere"),
            "box".into(),
        );
        assert_eq!(server.authorize("s3cret-two"), Some("phone"));
        assert_eq!(server.authorize("not-a-token"), None);
        assert_eq!(server.authorize(""), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_question_card_takes_a_number_a_label_or_its_own_reply_row() {
        let c = card("question");
        assert_eq!(
            card_move("2", &c),
            CardMove::Question(QuestionAnswer::choosing(1))
        );
        assert_eq!(
            card_move("sqlite", &c),
            CardMove::Question(QuestionAnswer::choosing(1))
        );
        // R616's Reply… row: anything else is the person's own words, even a substring.
        assert_eq!(
            card_move("neither, use a file", &c),
            CardMove::Question(QuestionAnswer::free("neither, use a file"))
        );
        let block = describe_card(&c);
        assert!(
            block.contains("1. postgres") && block.contains("2. sqlite"),
            "{block}"
        );
        assert!(block.contains("Reply…"), "{block}");
    }

    #[test]
    fn allow_always_is_shown_and_never_answered_from_this_api() {
        let c = card("permission");
        let block = describe_card(&c);
        assert!(block.contains("Always allow"), "{block}");
        assert!(block.contains("only answerable from a TUI head"), "{block}");
        assert_eq!(
            card_move("2", &c),
            CardMove::AllowAlwaysRefused {
                label: "Always allow `read`".into()
            }
        );
        assert_eq!(
            card_move("Always allow `read`", &c),
            CardMove::AllowAlwaysRefused {
                label: "Always allow `read`".into()
            }
        );
        assert!(matches!(
            card_move("1", &c),
            CardMove::Permission { option_id, .. } if option_id == "allow_once"
        ));
        assert_eq!(card_move("not an option", &c), CardMove::NoAnswer);
    }
}
