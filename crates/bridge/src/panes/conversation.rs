//! The followed session's transcript as a pane draws it: user prompts, assistant prose, and one
//! run per stretch of tool calls and reasoning, instead of one raw row per call.

use letibot_sessionlog::display_target;
use serde_json::{Value, json};

/// How many conversation entries one board keeps; a pane scrolls its own window over them.
pub const KEEP: usize = 120;
/// How many call details a run publishes - enough for the live tail to expand, never a wall.
pub const ITEM_CAP: usize = 8;
/// How much of one call's argument a row carries.
const ARG_CAP: usize = 120;
/// The column reasoning is measured at, as the TUI measures display lines.
const THINK_WIDTH: usize = 80;
/// Call details retained for matching a result to its call; results arrive right after calls.
const DETAIL_CAP: usize = 64;

/// The conversation accumulated for one followed session, row by row.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    entries: Vec<Entry>,
}

#[derive(Debug, Clone)]
enum Entry {
    User(String),
    Assistant(String),
    Tools(Run),
}

#[derive(Debug, Clone, Default)]
struct Run {
    calls: usize,
    by: Vec<(String, usize)>,
    thinking: usize,
    failed: usize,
    details: Vec<Call>,
    /// Ids already counted, so a result row never counts its own call a second time.
    counted: std::collections::HashSet<String>,
}

#[derive(Debug, Clone)]
struct Call {
    id: String,
    name: String,
    arg: String,
    outcome: String,
    why: String,
    settled: bool,
}

impl Conversation {
    pub fn reset(&mut self) {
        self.entries.clear();
    }

    /// Fold one batch of raw transcript rows, in order. Batches are contiguous slices of the same
    /// session, so an open run continues across them.
    pub fn apply(&mut self, rows: &[Value]) {
        for row in rows {
            self.apply_row(row);
        }
        if self.entries.len() > KEEP {
            let drop = self.entries.len() - KEEP;
            self.entries.drain(0..drop);
        }
    }

    /// The conversation as the board carries it: bounded entries, the newest run marked live.
    pub fn to_json(&self) -> Value {
        let last = self.entries.len().saturating_sub(1);
        let rows: Vec<Value> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, entry)| match entry {
                Entry::User(text) => json!({"kind": "user", "text": text}),
                Entry::Assistant(text) => json!({"kind": "assistant", "text": text}),
                Entry::Tools(run) => {
                    let mut by: Vec<&(String, usize)> = run.by.iter().collect();
                    by.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                    let mut out = json!({
                        "kind": "tools",
                        "calls": run.calls,
                        "by": by.iter().map(|(name, n)| json!({"name": name, "n": n})).collect::<Vec<_>>(),
                        "thinking": run.thinking,
                        "failed": run.failed,
                        "items": run
                            .details
                            .iter()
                            .skip(run.details.len().saturating_sub(ITEM_CAP))
                            .map(|c| {
                                let mut item = json!({
                                    "name": c.name,
                                    "arg": c.arg,
                                    "state": if c.outcome.is_empty() { "ok" } else { c.outcome.as_str() },
                                });
                                if !c.why.is_empty() {
                                    item["why"] = json!(c.why);
                                }
                                item
                            })
                            .collect::<Vec<_>>(),
                    });
                    if i == last {
                        out["live"] = json!(true);
                    }
                    out
                }
            })
            .collect();
        json!(rows)
    }

    fn apply_row(&mut self, row: &Value) {
        match row["kind"].as_str().unwrap_or_default() {
            "user" => {
                let text = row["text"].as_str().unwrap_or_default().trim();
                if !text.is_empty() {
                    self.entries.push(Entry::User(text.to_string()));
                }
            }
            "assistant" => {
                let text = row["text"].as_str().unwrap_or_default().trim();
                if !text.is_empty() {
                    self.entries.push(Entry::Assistant(text.to_string()));
                }
                if let Some(calls) = row["calls"].as_array() {
                    for call in calls {
                        self.add_call(
                            call["id"].as_str().unwrap_or_default().to_string(),
                            call["name"].as_str().unwrap_or_default().to_string(),
                            short_arg(call["arguments"].as_str().unwrap_or_default()),
                        );
                    }
                }
            }
            "reasoning" => {
                let text = row["text"].as_str().unwrap_or_default();
                self.run_mut().thinking += thinking_lines(text);
            }
            "tool_result" => {
                self.result(
                    row["call"].as_str().unwrap_or_default().to_string(),
                    row["name"].as_str().unwrap_or_default().to_string(),
                    row["outcome"].as_str().unwrap_or("ok").to_string(),
                    row["why"].as_str().unwrap_or_default().to_string(),
                );
            }
            _ => {}
        }
    }

    fn run_mut(&mut self) -> &mut Run {
        if !matches!(self.entries.last(), Some(Entry::Tools(_))) {
            self.entries.push(Entry::Tools(Run::default()));
        }
        match self.entries.last_mut() {
            Some(Entry::Tools(run)) => run,
            _ => unreachable!("the last entry is a tool run"),
        }
    }

    fn add_call(&mut self, id: String, name: String, arg: String) {
        let run = self.run_mut();
        if !id.is_empty() && !run.counted.insert(id.clone()) {
            return;
        }
        let name = if name.is_empty() {
            "tool".to_string()
        } else {
            name
        };
        run.calls += 1;
        bump(&mut run.by, &name);
        run.details.push(Call {
            id,
            name,
            arg,
            outcome: String::new(),
            why: String::new(),
            settled: false,
        });
        if run.details.len() > DETAIL_CAP {
            run.details.remove(0);
        }
    }

    fn result(&mut self, id: String, name: String, outcome: String, why: String) {
        let run = self.run_mut();
        let known = id.is_empty() || run.counted.contains(&id);
        if known {
            if let Some(call) = run.details.iter_mut().find(|c| c.id == id && !c.settled) {
                call.settled = true;
                call.outcome = outcome.clone();
                call.why = why;
                if failed_outcome(&outcome) {
                    run.failed += 1;
                }
            }
            return;
        }
        // A window that starts mid-turn opens on its first result: count that call from here.
        let name = if name.is_empty() {
            "tool".to_string()
        } else {
            name
        };
        run.counted.insert(id.clone());
        run.calls += 1;
        bump(&mut run.by, &name);
        if failed_outcome(&outcome) {
            run.failed += 1;
        }
        run.details.push(Call {
            id,
            name,
            arg: String::new(),
            outcome,
            why,
            settled: true,
        });
        if run.details.len() > DETAIL_CAP {
            run.details.remove(0);
        }
    }
}

fn bump(by: &mut Vec<(String, usize)>, name: &str) {
    if let Some((_, n)) = by.iter_mut().find(|(n, _)| n == name) {
        *n += 1;
    } else {
        by.push((name.to_string(), 1));
    }
}

fn failed_outcome(outcome: &str) -> bool {
    !matches!(outcome, "ok" | "backgrounded" | "")
}

/// One call's short argument: a bash command is its command string, never its JSON wrapper.
pub fn short_arg(arguments: &str) -> String {
    let raw = arguments.trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(value) = serde_json::from_str::<Value>(raw) {
        if let Some(text) = picked(&value) {
            return one_line(&text);
        }
        let label = display_target(raw);
        return if looks_like_json(&label) {
            String::new()
        } else {
            one_line(&label)
        };
    }
    if let Some(text) = salvaged(raw) {
        return one_line(&text);
    }
    if looks_like_json(raw) {
        return String::new();
    }
    one_line(raw)
}

fn picked(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        if let Ok(inner) = serde_json::from_str::<Value>(text)
            && let Some(found) = picked(&inner)
        {
            return Some(found);
        }
        return Some(text.to_string());
    }
    let object = value.as_object()?;
    for key in [
        "command",
        "cmd",
        "path",
        "file_path",
        "file",
        "pattern",
        "query",
        "url",
        "description",
    ] {
        if let Some(text) = object.get(key).and_then(Value::as_str) {
            return Some(text.to_string());
        }
    }
    None
}

fn looks_like_json(text: &str) -> bool {
    matches!(text.trim_start().chars().next(), Some('{') | Some('['))
}

/// A row cut at the transcript cap can end mid-JSON; the command is still before the cut.
fn salvaged(raw: &str) -> Option<String> {
    for key in [
        "command",
        "cmd",
        "path",
        "file_path",
        "file",
        "pattern",
        "query",
        "url",
        "description",
    ] {
        let needle = format!("\"{key}\"");
        let Some(at) = raw.find(&needle) else {
            continue;
        };
        let rest = raw[at + needle.len()..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        return Some(unescape_to_quote(rest));
    }
    None
}

fn unescape_to_quote(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') | Some('t') | Some('r') => out.push(' '),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            _ => out.push(c),
        }
    }
    out
}

/// Whitespace flattened to one line and cut at [`ARG_CAP`], which is what a row can show.
fn one_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() <= ARG_CAP {
        return flat;
    }
    let mut cut: String = flat.chars().take(ARG_CAP - 1).collect();
    cut.push('…');
    cut
}

/// How many display lines a reasoning block is, wrapped at [`THINK_WIDTH`].
pub fn thinking_lines(text: &str) -> usize {
    let text = text.replace('\r', "");
    text.lines()
        .map(|line| line.chars().count().div_ceil(THINK_WIDTH).max(1))
        .sum::<usize>()
        .max(1)
}
