//! Claude Code's own subagents, read off its stream: one row per `Agent` call, foreground or
//! background, with what it was asked, the model answering it, its tokens and how it ended.

use std::collections::HashMap;

use letibot_claude::{Event, LineReader};
use letibot_transcript::TranscriptItem;
use serde_json::Value;

use super::Choice;
use super::tasks::News;

/// How many ended agents are remembered; the store has every one.
const ENDED_KEPT: usize = 50;

/// One subagent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentRow {
    /// The `Agent` call that started it, which names its child session.
    pub call: String,
    /// Claude Code's task id, which its permission asks and a stop name it by. Empty until said.
    pub task: String,
    pub description: String,
    /// The `subagent_type` it was started as.
    pub role: String,
    pub prompt: String,
    /// The model answering it as this engine spells one, `claude/haiku5.5`. Empty until it speaks.
    pub model: String,
    /// `opening`, `running`, `done` or `failed`: the words every subagent row uses.
    pub state: String,
    /// The last thing it did, or why it ended.
    pub said: String,
    pub answer: Option<String>,
    /// Claude Code's own count of the agent's context.
    pub tokens: u64,
    background: bool,
    pub(super) process: u64,
}

impl AgentRow {
    pub fn running(&self) -> bool {
        matches!(self.state.as_str(), "opening" | "running")
    }

    fn end(&mut self, status: &str, said: &str) {
        let first = said.lines().next().unwrap_or("").trim();
        if status == "completed" {
            self.state = "done".into();
            self.answer = Some(first.to_string());
            self.said = first.to_string();
        } else {
            self.state = "failed".into();
            self.said = match first {
                "" => status.to_string(),
                _ => format!("{status}: {first}"),
            };
        }
    }
}

/// One session's subagents, oldest first.
#[derive(Default)]
pub struct Agents {
    rows: Vec<AgentRow>,
    readers: HashMap<String, LineReader>,
}

impl Agents {
    pub fn rows(&self) -> &[AgentRow] {
        &self.rows
    }

    /// What one stream-json line of process `process` says about the agents.
    pub fn see(&mut self, process: u64, v: &Value) -> Vec<News> {
        match v["type"].as_str() {
            Some("assistant" | "user") => self.message(process, v),
            Some("system") => self.system(process, v).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Process `process` ended, and every agent it still ran with it.
    pub fn process_ended(&mut self, process: u64) -> Vec<News> {
        self.rows
            .iter_mut()
            .filter(|r| r.process == process && r.running())
            .map(|r| {
                r.end("ended with Claude Code's process", "");
                News::Agent(r.clone())
            })
            .collect()
    }

    fn message(&mut self, process: u64, v: &Value) -> Vec<News> {
        let mut news = self.child_rows(process, v);
        for b in v["message"]["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("tool_use") if matches!(b["name"].as_str(), Some("Agent" | "Task")) => {
                    let Some(call) = b["id"].as_str() else {
                        continue;
                    };
                    let input = &b["input"];
                    let r = self.open(process, call);
                    fill(&mut r.description, &input["description"]);
                    fill(&mut r.role, &input["subagent_type"]);
                    fill(&mut r.prompt, &input["prompt"]);
                    news.push(News::Agent(r.clone()));
                }
                // A Claude Code that sends no notification for a foreground agent ends it here. A
                // background one answers its call at once, with its launch.
                Some("tool_result") => {
                    let said = result_text(&b["content"]);
                    let Some(r) = self.rows.iter_mut().find(|r| {
                        r.running()
                            && !r.background
                            && b["tool_use_id"] == r.call.as_str()
                            && !(r.task.is_empty() && said.contains("launched"))
                    }) else {
                        continue;
                    };
                    let failed = b["is_error"] == true;
                    r.end(if failed { "failed" } else { "completed" }, &said);
                    news.push(News::Agent(r.clone()));
                }
                _ => {}
            }
        }
        news
    }

    /// The rows of an agent's own conversation.
    fn child_rows(&mut self, process: u64, v: &Value) -> Vec<News> {
        let Some(parent) = v["parent_tool_use_id"].as_str() else {
            return Vec::new();
        };
        // A continued agent speaks under the call that woke it; it is still the agent it was.
        let call = v["agent_id"]
            .as_str()
            .and_then(|id| self.rows.iter().find(|r| r.task == id))
            .map_or_else(|| parent.to_string(), |r| r.call.clone());
        let mut items = Vec::new();
        self.readers
            .entry(call.clone())
            .or_default()
            .line(&call, 0, &v.to_string(), &mut |e| {
                if let Event::Row(r) = e {
                    items.push(r.item);
                }
            });
        let model = v["message"]["model"].as_str().map(spelled);
        let r = self.at(process, &call);
        if let Some(model) = model {
            r.model = model;
        }
        let mut news = Vec::new();
        for item in items {
            // A stopped agent's last lines come after its end, and are not a new start.
            if r.running() {
                r.state = "running".into();
                r.said = row_line(&item);
            }
            news.push(News::AgentItem(r.clone(), Box::new(item)));
        }
        news
    }

    fn system(&mut self, process: u64, v: &Value) -> Option<News> {
        let id = v["task_id"].as_str()?;
        let known = self.rows.iter().position(|r| r.task == id);
        let r = match v["subtype"].as_str()? {
            "task_started" if v["task_type"] == "local_agent" => {
                let call = match known {
                    Some(i) => self.rows[i].call.clone(),
                    None => v["tool_use_id"].as_str()?.to_string(),
                };
                let r = self.open(process, &call);
                r.task = id.to_string();
                r.background = v["is_backgrounded"] != false;
                fill(&mut r.description, &v["description"]);
                fill(&mut r.role, &v["subagent_type"]);
                fill(&mut r.prompt, &v["prompt"]);
                r
            }
            "task_updated" if v["patch"]["is_backgrounded"] == true => {
                self.rows[known?].background = true;
                return None;
            }
            "task_progress" => {
                let r = &mut self.rows[known?];
                count(r, v);
                fill(&mut r.said, &v["description"]);
                r
            }
            "task_notification" => {
                let r = &mut self.rows[known?];
                count(r, v);
                r.end(
                    v["status"].as_str().unwrap_or("ended"),
                    v["summary"].as_str().unwrap_or(""),
                );
                r
            }
            _ => return None,
        };
        Some(News::Agent(r.clone()))
    }

    /// The row for `call`, started (again) by process `process`.
    fn open(&mut self, process: u64, call: &str) -> &mut AgentRow {
        let r = self.at(process, call);
        r.process = process;
        if !r.running() {
            r.state = "opening".into();
            r.answer = None;
        }
        r
    }

    fn at(&mut self, process: u64, call: &str) -> &mut AgentRow {
        let i = match self.rows.iter().position(|r| r.call == call) {
            Some(i) => i,
            None => {
                self.forget_the_oldest();
                self.rows.push(AgentRow {
                    call: call.to_string(),
                    state: "opening".into(),
                    process,
                    ..AgentRow::default()
                });
                self.rows.len() - 1
            }
        };
        &mut self.rows[i]
    }

    fn forget_the_oldest(&mut self) {
        if self.rows.iter().filter(|r| !r.running()).count() < ENDED_KEPT {
            return;
        }
        if let Some(i) = self.rows.iter().position(|r| !r.running()) {
            let gone = self.rows.remove(i);
            self.readers.remove(&gone.call);
        }
    }
}

/// A field the line does not carry leaves what the row already says.
fn fill(field: &mut String, v: &Value) {
    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
        *field = s.to_string();
    }
}

fn count(r: &mut AgentRow, v: &Value) {
    if let Some(n) = v["usage"]["total_tokens"].as_u64() {
        r.tokens = n;
    }
}

fn spelled(model: &str) -> String {
    Choice {
        model: Some(model.to_string()),
        session: None,
    }
    .name()
}

/// A result's text, which is a string or a list of text blocks.
fn result_text(v: &Value) -> String {
    match v.as_str() {
        Some(s) => s.to_string(),
        None => v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// One line saying what a child row is.
fn row_line(item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::Assistant {
            text, tool_calls, ..
        } => match tool_calls.first() {
            Some(c) => format!(
                "{} {}",
                c.name,
                c.arguments.chars().take(120).collect::<String>()
            ),
            None => text.lines().next().unwrap_or("").to_string(),
        },
        TranscriptItem::ToolResult { name, .. } => format!("{name} returned"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests;
