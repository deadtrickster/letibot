//! Carrying a conversation out of this head and into Codex: a rollout JSONL `codex resume <uuid>`
//! opens under `<CODEX_HOME>/sessions/YYYY/MM/DD/`, plus a Markdown copy a person can read.

use std::fmt;
use std::path::{Path, PathBuf};

use letibot_claude::handover::{iso_ts, markdown_for};
use letibot_transcript::{Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart};
use serde_json::{Value, json};

use crate::{ImportError, Result};

/// What every rollout a handover writes carries, and where it came from.
#[derive(Debug, Clone)]
pub struct Meta {
    /// A fresh uuid for a handover: `codex resume <uuid>` finds the file by it.
    pub session_id: String,
    pub cwd: String,
    pub git_branch: Option<String>,
    /// `letibot-<version>`: the writer, never claimed to be a Codex release.
    pub version: String,
}

impl Meta {
    /// A handover's metadata: a fresh id, and the directory the conversation happened in.
    pub fn fresh(cwd: &Path, git_branch: Option<String>) -> Meta {
        Meta {
            session_id: letibot_claude::handover::new_session_id(),
            cwd: cwd.to_string_lossy().to_string(),
            git_branch,
            version: format!("letibot-{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// What a handover wrote, and what it could not.
#[derive(Debug, Clone)]
pub struct Written {
    pub rollout: PathBuf,
    pub markdown: PathBuf,
    pub session_id: String,
    pub lines: u64,
    pub skipped: Skipped,
}

/// The rows that are not in the handover, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    /// The session's own system prompt: Codex composes its own instructions.
    pub system: u64,
    /// Rows with nothing to say.
    pub marks: u64,
    /// Rows with no words in them (an assistant row with no text and no call).
    pub empty: u64,
    /// Rows whose time the source never recorded: their line carries the rollout's own time,
    /// because Codex's reader skips a line with no timestamp.
    pub no_time: u64,
}

impl Skipped {
    pub fn total(&self) -> u64 {
        self.system + self.marks + self.empty
    }

    /// The sentence the finish line carries.
    pub fn said(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.system > 0 {
            parts.push(format!(
                "{} system row(s) are not in it — Codex composes its own instructions",
                self.system
            ));
        }
        if self.marks > 0 {
            parts.push(format!(
                "{} marker row(s) are not in it — a compaction marker is structure, not words",
                self.marks
            ));
        }
        if self.empty > 0 {
            parts.push(format!("{} row(s) had nothing to say", self.empty));
        }
        if self.no_time > 0 {
            parts.push(format!(
                "{} line(s) carry the handover's own time instead of the row's, because the row \
                 had no recorded time and codex reads only lines with a timestamp",
                self.no_time
            ));
        }
        if parts.is_empty() {
            return "every row was carried".to_string();
        }
        format!("what is NOT in it: {}", parts.join("; "))
    }
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.said())
    }
}

/// Write a whole conversation as a rollout `codex resume <uuid>` opens in `codex_home`, plus a
/// Markdown copy a person can read. `items` is `(ts_ms, item)` in conversation order, `0` meaning
/// no recorded time.
pub fn write_handover(
    items: &[(u64, TranscriptItem)],
    meta: &Meta,
    codex_home: &Path,
) -> Result<Written> {
    let now = now_ms();
    let iso_now = iso_ts(now);
    // `<home>/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<uuid>.jsonl`, the tree `codex resume`
    // finds the conversation by uuid in.
    let stamp = iso_now[..19].replace(':', "-");
    let dir = codex_home
        .join("sessions")
        .join(&stamp[0..4])
        .join(&stamp[5..7])
        .join(&stamp[8..10]);
    std::fs::create_dir_all(&dir).map_err(|e| ImportError::Io {
        path: dir.clone(),
        err: e.to_string(),
    })?;
    let rollout = dir.join(format!("rollout-{stamp}-{}.jsonl", meta.session_id));
    // Beside `sessions/`, not in it: Codex scans that tree for its own rollouts.
    let markdown = codex_home.join(format!("{}.md", meta.session_id));

    let mut skipped = Skipped::default();
    let mut out = String::new();
    let mut md = String::new();
    let mut lines = 0u64;
    let mut n = 0u64;

    let mut payload = json!({
        "session_id": meta.session_id,
        "id": meta.session_id,
        "timestamp": iso_now,
        "cwd": meta.cwd,
        "originator": "letibot",
        "cli_version": meta.version,
        "source": "exec",
    });
    if let Some(b) = meta.git_branch.as_deref().filter(|b| !b.is_empty()) {
        payload["git"] = json!({ "branch": b });
    }
    push_line(
        json!({"timestamp": iso_now, "type": "session_meta", "payload": payload}),
        &mut out,
        &mut lines,
    );

    md.push_str(&markdown_header(meta));
    for (ts_ms, item) in items {
        let payloads = payloads_for(item, &mut skipped, &mut n);
        if payloads.is_empty() {
            // A row the model never saw reaches neither record; one it did see was not carried
            // and the Markdown still says what it was.
            if item.reaches_model() {
                md.push_str(&markdown_for(item));
            }
            continue;
        }
        // Codex's reader skips a line with no timestamp, so a row whose time the source never
        // recorded carries the handover's own - and the report says whose it is.
        let when = if *ts_ms > 0 {
            iso_ts(*ts_ms)
        } else {
            skipped.no_time += 1;
            iso_now.clone()
        };
        for payload in payloads {
            push_line(
                json!({"timestamp": when, "type": "response_item", "payload": payload}),
                &mut out,
                &mut lines,
            );
        }
        md.push_str(&markdown_for(item));
    }

    std::fs::write(&rollout, out.as_bytes()).map_err(|e| ImportError::Io {
        path: rollout.clone(),
        err: e.to_string(),
    })?;
    std::fs::write(&markdown, md.as_bytes()).map_err(|e| ImportError::Io {
        path: markdown.clone(),
        err: e.to_string(),
    })?;
    Ok(Written {
        rollout,
        markdown,
        session_id: meta.session_id.clone(),
        lines,
        skipped,
    })
}

fn push_line(line: Value, out: &mut String, lines: &mut u64) {
    out.push_str(&line.to_string());
    out.push('\n');
    *lines += 1;
}

fn markdown_header(meta: &Meta) -> String {
    format!(
        "# A letibot conversation, handed to Codex\n\n\
         - session: `{}`\n\
         - directory: `{}`\n\
         - branch: {}\n\
         - written by: {}\n\n\
         > This file is the readable half. The rollout beside it (`sessions/`) is the one\n\
         > `codex resume {}` opens; its line format is internal to Codex, so this text is what\n\
         > survives a release that moves it. A resume restores the conversation, not the\n\
         > launch flags — sandbox, approvals and model have to be passed again.\n\n---\n\n",
        meta.session_id,
        meta.cwd,
        meta.git_branch.as_deref().unwrap_or("(none recorded)"),
        meta.version,
        meta.session_id
    )
}

/// The response items one row becomes, or none when the row is one this writer will not fake.
fn payloads_for(item: &TranscriptItem, skipped: &mut Skipped, n: &mut u64) -> Vec<Value> {
    match item {
        TranscriptItem::User { parts, speaker } => {
            let mut blocks: Vec<Value> = Vec::new();
            for p in parts {
                let text = match p {
                    UserPart::Text { text } => text.clone(),
                    // Codex's rollout has nowhere to put the bytes this writer does not inline;
                    // the sentence says what was there so the conversation still reads.
                    UserPart::Image { .. } => "[an image]".to_string(),
                    UserPart::Document { filename, .. } => format!("[a document: {filename}]"),
                    UserPart::FileRef { path, .. } => format!("[a file: {path}]"),
                };
                if text.trim().is_empty() {
                    continue;
                }
                blocks.push(json!({"type": "input_text", "text": text}));
            }
            if blocks.is_empty() {
                skipped.empty += 1;
                return Vec::new();
            }
            vec![json!({
                "type": "message",
                "id": fresh_id("msg", n),
                "role": "user",
                "content": blocks,
                // The speaker rides the provenance Codex records per content item; this crate's
                // reader is what maps it back.
                "internal_chat_message_metadata_passthrough": {
                    "content_item_kinds": ["user.text"],
                    "content_item_metadata": [{"provenance": provenance(speaker)}],
                },
            })]
        }
        TranscriptItem::Notice { text, .. } => {
            if text.trim().is_empty() {
                skipped.empty += 1;
                return Vec::new();
            }
            vec![json!({
                "type": "message",
                "id": fresh_id("msg", n),
                "role": "user",
                "content": [{"type": "input_text", "text": text}],
                "internal_chat_message_metadata_passthrough": {
                    "content_item_kinds": ["user.text"],
                    "content_item_metadata": [{"provenance": {"type": "letibot_agent"}}],
                },
            })]
        }
        TranscriptItem::Reasoning { text, .. } => {
            if text.trim().is_empty() {
                skipped.empty += 1;
                return Vec::new();
            }
            vec![json!({
                "type": "reasoning",
                "id": fresh_id("rs", n),
                "summary": [{
                    "type": "summary_text",
                    "text": letibot_claude::first_line_of(text),
                }],
                "content": [{"type": "reasoning_text", "text": text}],
            })]
        }
        TranscriptItem::Assistant {
            text, tool_calls, ..
        } => {
            let mut out: Vec<Value> = Vec::new();
            if !text.trim().is_empty() {
                out.push(json!({
                    "type": "message",
                    "status": "completed",
                    "id": fresh_id("msg", n),
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }));
            }
            for c in tool_calls {
                let (name, arguments) = codex_call(c);
                out.push(json!({
                    "type": "function_call",
                    "status": "completed",
                    "id": fresh_id("fc", n),
                    "name": name,
                    "arguments": arguments,
                    "call_id": c.id,
                }));
            }
            if out.is_empty() {
                skipped.empty += 1;
            }
            out
        }
        TranscriptItem::ToolResult {
            call_id,
            outcome,
            payload,
            ..
        } => {
            let mut output = payload.clone();
            // Codex derives a failure from the exit-code line its tool prints; any other outcome
            // is said in the payload, because the rollout has no field for it.
            if !matches!(outcome, ToolOutcome::Ok | ToolOutcome::Abstained { .. })
                && !output
                    .lines()
                    .any(|l| l.trim().starts_with("Process exited with code "))
            {
                let note = match outcome {
                    ToolOutcome::Failed { reason } => format!("[this call failed: {reason}]"),
                    ToolOutcome::Denied { req_id } => format!("[this call was denied: {req_id}]"),
                    ToolOutcome::Timeout => "[this call timed out]".to_string(),
                    ToolOutcome::NotRun { why } => format!("[this call did not run: {why}]"),
                    ToolOutcome::Backgrounded { handle, .. } => {
                        format!("[this call was moved to the background as `{handle}`]")
                    }
                    _ => String::new(),
                };
                if !note.is_empty() {
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str(&note);
                }
            }
            vec![json!({
                "type": "function_call_output",
                "id": fresh_id("fco", n),
                "call_id": call_id,
                "output": output,
            })]
        }
        TranscriptItem::System { .. } => {
            skipped.system += 1;
            Vec::new()
        }
        TranscriptItem::Offer { .. } | TranscriptItem::SegmentMark { .. } => {
            skipped.marks += 1;
            Vec::new()
        }
    }
}

fn provenance(speaker: &Speaker) -> Value {
    match speaker {
        Speaker::Operator => json!({"type": "user"}),
        Speaker::Agent => json!({"type": "letibot_agent"}),
        Speaker::Peer { from } => json!({"type": "peer", "from": from}),
    }
}

/// This head's `shell` is Codex's own `exec_command`, with the command under `cmd` the way Codex
/// spells it. Any other call keeps its name and the arguments the model emitted.
fn codex_call(c: &ToolCall) -> (String, String) {
    if c.name == "shell" {
        let cmd = serde_json::from_str::<Value>(&c.arguments)
            .ok()
            .and_then(|v| {
                v.get("command")
                    .or_else(|| v.get("cmd"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        if let Some(cmd) = cmd {
            return ("exec_command".to_string(), json!({"cmd": cmd}).to_string());
        }
    }
    (c.name.clone(), c.arguments.clone())
}

fn fresh_id(prefix: &str, n: &mut u64) -> String {
    *n += 1;
    let k = *n;
    format!("{prefix}_{k}")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
