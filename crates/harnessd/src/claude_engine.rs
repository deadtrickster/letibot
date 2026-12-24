//! Claude Code as a session's engine: one long-lived `claude -p` in stream-json mode per session,
//! its output mapped to this session's rows and events. Claude Code runs its own tools, so nothing
//! here executes a call; letibot keeps the record, the heads, Stop and the cards.
//!
//! [`Mapper`] is the pure half: one stream-json line in, what it means out. Message lines go
//! through the importer's [`LineReader`], so a live row and a row read back from Claude Code's own
//! transcript are the same row. [`Proc`] is the process.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};

use letibot_claude::{Event, LineReader};
use letibot_transcript::TranscriptItem;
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

/// What one stream-json line means for the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A piece of text, thought or call arguments still being written.
    Delta(DeltaTarget, String),
    /// A row of the main conversation.
    Row(TranscriptItem),
    /// A row of a subagent's conversation, under the `Agent` call that started it.
    Child {
        parent: String,
        item: TranscriptItem,
    },
    /// A permission ask: Claude Code waits on stdin for the answer.
    Approval {
        request_id: String,
        tool: String,
        input: Value,
        tool_use_id: String,
    },
    /// A turn's end.
    Finished(Finish),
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

/// The line-by-line reader. One per session process: a result names its call by id, and the call
/// was on an earlier line.
pub struct Mapper {
    sid: String,
    main: LineReader,
    children: HashMap<String, LineReader>,
}

impl Mapper {
    pub fn new(claude_id: &str) -> Mapper {
        Mapper {
            sid: claude_id.to_string(),
            main: LineReader::new(),
            children: HashMap::new(),
        }
    }

    pub fn line(&mut self, raw: &str) -> Vec<Out> {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        match v["type"].as_str().unwrap_or("") {
            "stream_event" => delta(&v).into_iter().collect(),
            "assistant" | "user" => self.message(raw, &v),
            "control_request" => approval(&v).into_iter().collect(),
            "result" => vec![Out::Finished(finish(&v))],
            _ => Vec::new(),
        }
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

/// A partial message's delta. A subagent's partials are not drawn as the main answer.
fn delta(v: &Value) -> Option<Out> {
    if !v["parent_tool_use_id"].is_null() {
        return None;
    }
    let e = &v["event"];
    if e["type"] != "content_block_delta" {
        return None;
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

fn approval(v: &Value) -> Option<Out> {
    let r = &v["request"];
    if r["subtype"] != "can_use_tool" {
        return None;
    }
    Some(Out::Approval {
        request_id: v["request_id"].as_str()?.to_string(),
        tool: r["tool_name"].as_str().unwrap_or("tool").to_string(),
        input: r["input"].clone(),
        tool_use_id: r["tool_use_id"].as_str().unwrap_or("").to_string(),
    })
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

/// The user line a prompt is written as.
pub fn user_line(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()
}

/// Stop: ends the turn in flight. Claude Code also stops background agents on it.
pub fn interrupt_line(request_id: &str) -> String {
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "interrupt"}})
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
    json!({"type": "control_response",
           "response": {"subtype": "success", "request_id": request_id, "response": answer}})
    .to_string()
}

/// The Claude Code session id a letibot session maps to: the id itself when it is a uuid, else a
/// uuid derived from it, so a daemon restart finds the same transcript to resume.
pub fn claude_id(session_id: &str) -> String {
    let is_uuid = session_id.len() == 36
        && session_id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    if is_uuid {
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

/// The command line for one session's process: a new session takes our id, a known one resumes.
pub fn args(claude_id: &str, resume: bool, mode: &str) -> Vec<String> {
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
        mode,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(if resume { "--resume" } else { "--session-id" }.to_string());
    a.push(claude_id.to_string());
    a
}

/// Whether Claude Code already holds a transcript under this id on this box.
pub fn has_transcript(claude_id: &str) -> bool {
    letibot_claude::default_projects_dir()
        .and_then(|d| letibot_claude::Source::open(&d).ok())
        .is_some_and(|s| s.locate(claude_id).is_ok())
}

/// One session's `claude -p`, its stdin, and its stdout as lines on a channel.
pub struct Proc {
    child: Child,
    stdin: ChildStdin,
    pub lines: Receiver<String>,
    pub mapper: Mapper,
    pub claude_id: String,
    asks: u64,
}

impl Proc {
    pub fn spawn(cwd: &Path, claude_id: &str, mode: &str) -> std::io::Result<Proc> {
        let resume = has_transcript(claude_id);
        let mut child = Command::new("claude")
            .args(args(claude_id, resume, mode))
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
        let (tx, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("claude-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Proc {
            child,
            stdin,
            lines,
            mapper: Mapper::new(claude_id),
            claude_id: claude_id.to_string(),
            asks: 0,
        })
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn write(&mut self, line: &str) -> std::io::Result<()> {
        self.stdin.write_all(line.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()
    }

    pub fn interrupt(&mut self) -> std::io::Result<()> {
        self.asks += 1;
        let id = format!("letibot-int-{}", self.asks);
        self.write(&interrupt_line(&id))
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests;
