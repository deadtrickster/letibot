//! Claude Code's background tasks as job rows: `task_started` opens one under Claude Code's own
//! task id, `task_notification` settles it, and `stop_task` on the process's stdin ends one alone.

use std::collections::HashMap;
use std::io::Write;
use std::process::ChildStdin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use letibot_sessionlog::protocol::JobEntry;
use letibot_tokencore::store::JobRecord;
use letibot_transcript::TranscriptItem;
use serde_json::{Value, json};

use super::agents::{AgentRow, Agents};

/// A process's stdin, shared by the turn, the reaper and a stop asked for between turns.
pub type Stdin = Arc<Mutex<Option<ChildStdin>>>;

/// How many ended rows the table keeps; the store has every one.
const ENDED_KEPT: usize = 50;
/// Calls remembered until the task they start names them.
const CALLS_KEPT: usize = 64;
/// The state of a task whose process ended before it did.
const PROCESS_ENDED: &str = "ended with Claude Code's process";
const STOP_ID: &str = "letibot-stop-task:";

/// One background task.
#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: String,
    /// `shell`, `subagent`, `monitor`, or Claude Code's own word for a kind not named here.
    pub kind: String,
    pub description: String,
    /// The command line, for a task that has one.
    pub command: String,
    /// `running`, then the status its notification gave.
    pub state: String,
    pub summary: String,
    /// Claude Code's own output file, named when the task ends.
    pub output: Option<String>,
    started: Instant,
    elapsed_ms: Option<u64>,
    process: u64,
}

impl TaskRow {
    fn started(v: &Value, call: Option<Call>, process: u64) -> Option<TaskRow> {
        let call = call.unwrap_or_default();
        let kind = match v["task_type"].as_str().unwrap_or("task") {
            // A `Monitor` is a shell task on the stream; only its call says which it is.
            "local_bash" if call.tool == "Monitor" => "monitor",
            "local_bash" => "shell",
            "local_agent" => "subagent",
            other if other.starts_with("monitor") => "monitor",
            "local_workflow" => "workflow",
            other => other,
        };
        Some(TaskRow {
            id: v["task_id"].as_str()?.to_string(),
            kind: kind.to_string(),
            description: v["description"].as_str().unwrap_or("").to_string(),
            command: call.command,
            state: "running".into(),
            summary: String::new(),
            output: None,
            started: Instant::now(),
            elapsed_ms: None,
            process,
        })
    }

    fn settle(&mut self, state: &str) {
        self.state = state.to_string();
        self.elapsed_ms = Some(self.started.elapsed().as_millis() as u64);
    }

    pub fn running(&self) -> bool {
        self.elapsed_ms.is_none()
    }

    /// The process that ran it: a turn of that one has heard what its stream said.
    pub fn process(&self) -> u64 {
        self.process
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
            .unwrap_or_else(|| self.started.elapsed().as_millis() as u64)
    }

    /// What the row says it runs. Never empty, which the wire's `command` promises.
    pub fn what(&self) -> String {
        match (self.description.is_empty(), self.command.is_empty()) {
            (false, false) => format!("{}: {}", self.description, self.command),
            (false, true) => self.description.clone(),
            (true, false) => self.command.clone(),
            (true, true) => format!("a {}", self.kind),
        }
    }

    pub fn how(&self) -> String {
        format!("Claude Code {}", self.kind)
    }

    pub fn produced(&self) -> u64 {
        self.output
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or(0, |m| m.len())
    }

    pub fn entry(&self) -> JobEntry {
        JobEntry {
            id: self.id.clone(),
            command: crate::Harness::one_line(&self.what(), 120),
            slug: String::new(),
            child: String::new(),
            how: self.how(),
            state: self.state.clone(),
            running: self.running(),
            never_ran: false,
            redirect: self.output.clone(),
            produced: self.produced(),
            cgroup: String::new(),
            elapsed_ms: self.elapsed_ms(),
        }
    }

    pub fn record(&self) -> JobRecord {
        JobRecord {
            handle: self.id.clone(),
            command: self.what(),
            how: self.how(),
            state: self.state.clone(),
            produced: self.produced(),
            elapsed_ms: self.elapsed_ms(),
            redirect: self.output.clone(),
        }
    }
}

/// The call that started a task: the only place its tool and command are said.
#[derive(Debug, Clone, Default)]
struct Call {
    id: String,
    tool: String,
    command: String,
}

/// What moved in the table.
pub enum News {
    Started(TaskRow),
    Settled(TaskRow),
    /// Claude Code refused a stop: the task's id and its words.
    StopRefused(String, String),
    /// A subagent started, moved or ended.
    Agent(AgentRow),
    /// A row of a subagent's own conversation.
    AgentItem(AgentRow, Box<TranscriptItem>),
}

/// Told of every move, outside the table's lock.
pub type Told = Arc<dyn Fn(&News) + Send + Sync>;

#[derive(Default)]
struct Inner {
    rows: Vec<TaskRow>,
    /// Foreground tasks, which are no job unless Claude Code moves them to the background.
    foreground: HashMap<String, TaskRow>,
    /// Ended tasks the model has not been told about: see [`Tasks::untold`].
    untold: Vec<TaskRow>,
    calls: Vec<Call>,
    agents: Agents,
    stdin: Option<Stdin>,
    process: u64,
    asks: u64,
    told: Option<Told>,
}

/// One session's background tasks, across the processes that ran them.
#[derive(Default)]
pub struct Tasks {
    inner: Mutex<Inner>,
}

impl Tasks {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Who hears of a move from now on: the harness that has the session open.
    pub fn tell(&self, told: Told) {
        self.lock().told = Some(told);
    }

    /// A new process speaks for this session; the number is what its lines are read under.
    pub fn attach(&self, stdin: Stdin) -> u64 {
        let mut g = self.lock();
        g.process += 1;
        g.stdin = Some(stdin);
        g.foreground.clear();
        g.calls.clear();
        g.process
    }

    pub fn rows(&self) -> Vec<TaskRow> {
        self.lock().rows.clone()
    }

    pub fn get(&self, id: &str) -> Option<TaskRow> {
        self.lock().rows.iter().find(|r| r.id == id).cloned()
    }

    /// Claude Code's subagents, foreground ones too, oldest first.
    pub fn agents(&self) -> Vec<AgentRow> {
        self.lock().agents.rows().to_vec()
    }

    /// The subagent Claude Code names by this task id.
    pub fn agent(&self, task: &str) -> Option<AgentRow> {
        let g = self.lock();
        g.agents
            .rows()
            .iter()
            .find(|a| !task.is_empty() && a.task == task)
            .cloned()
    }

    /// One stream-json line of process `process`. Returns whether a task went to the background
    /// or ended, by id.
    pub fn see(&self, process: u64, v: &Value) -> Option<(String, bool)> {
        let agents = self.lock().agents.see(process, v);
        for news in &agents {
            self.say(news);
        }
        let news = self.read(process, v)?;
        self.say(&news);
        match news {
            News::Started(r) => Some((r.id, true)),
            News::Settled(r) => Some((r.id, false)),
            News::StopRefused(..) | News::Agent(_) | News::AgentItem(..) => None,
        }
    }

    fn read(&self, process: u64, v: &Value) -> Option<News> {
        let mut g = self.lock();
        match v["type"].as_str()? {
            "assistant" => {
                g.remember_calls(v);
                None
            }
            "control_response" => stop_refused(v),
            // A subagent's own background work is the subagent's.
            "system" if v["owned_by_subagent"] != true => match v["subtype"].as_str()? {
                "task_started" => {
                    let call = v["tool_use_id"].as_str().and_then(|id| g.take_call(id));
                    let row = TaskRow::started(v, call, process)?;
                    if v["is_backgrounded"] == false {
                        g.foreground.insert(row.id.clone(), row);
                        return None;
                    }
                    g.open(row.clone());
                    Some(News::Started(row))
                }
                "task_updated" if v["patch"]["is_backgrounded"] == true => {
                    let row = g.foreground.remove(v["task_id"].as_str()?)?;
                    g.open(row.clone());
                    Some(News::Started(row))
                }
                "task_notification" => {
                    let id = v["task_id"].as_str()?;
                    g.foreground.remove(id);
                    let row = g.rows.iter_mut().find(|r| r.id == id && r.running())?;
                    row.settle(v["status"].as_str().unwrap_or("ended"));
                    row.summary = v["summary"].as_str().unwrap_or("").to_string();
                    row.output = v["output_file"]
                        .as_str()
                        .filter(|p| !p.is_empty())
                        .map(str::to_string);
                    let row = row.clone();
                    file_untold(&mut g, row.clone());
                    Some(News::Settled(row))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Process `process` ended: what it still ran ended with it, and nothing will report it. The
    /// model is told by the wake, because the process that would have told it is gone.
    pub fn process_ended(&self, process: u64) {
        let gone: Vec<TaskRow> = self
            .lock()
            .rows
            .iter_mut()
            .filter(|r| r.process == process && r.running())
            .map(|r| {
                r.settle(PROCESS_ENDED);
                r.clone()
            })
            .collect();
        for row in gone {
            self.mark_untold(row.clone());
            self.say(&News::Settled(row));
        }
        let agents = self.lock().agents.process_ended(process);
        for news in &agents {
            self.say(news);
        }
    }

    /// Ask Claude Code to end one task, or one subagent whether or not it is in the background.
    /// The row settles on the task's own notification.
    pub fn stop(&self, id: &str) -> Result<(), String> {
        let (stdin, ask) = {
            let mut g = self.lock();
            let live = g.process;
            let task = g.rows.iter().find(|r| r.id == id);
            let agent = g.agents.rows().iter().find(|a| a.task == id);
            let (running, state, process) = match (task, agent) {
                (Some(r), _) => (r.running(), &r.state, r.process),
                (None, Some(a)) => (a.running(), &a.state, a.process),
                (None, None) => return Err(format!("no task `{id}` here")),
            };
            if !running {
                return Err(format!("`{id}` is not running: {state}"));
            }
            if process != live {
                return Err(format!("the process that ran `{id}` is gone"));
            }
            g.asks += 1;
            (g.stdin.clone(), g.asks)
        };
        let gone = || "Claude Code's process takes no more input".to_string();
        let stdin = stdin.ok_or_else(gone)?;
        let mut held = stdin.lock().unwrap_or_else(|e| e.into_inner());
        let pipe = held.as_mut().ok_or_else(gone)?;
        writeln!(pipe, "{}", stop_task_line(ask, id))
            .and_then(|()| pipe.flush())
            .map_err(|e| format!("Claude Code did not take the stop: {e}"))
    }

    fn say(&self, news: &News) {
        let told = self.lock().told.clone();
        if let Some(told) = told {
            told(news);
        }
    }

    /// The endings filed here, oldest first.
    pub fn untold(&self) -> Vec<TaskRow> {
        self.lock().untold.clone()
    }

    /// Whether an ending is owed to the model: the wake's door, beside the unread lines.
    pub fn has_untold(&self) -> bool {
        !self.lock().untold.is_empty()
    }

    /// Take every filed ending: the wake says them once, in one turn.
    pub fn take_untold(&self) -> Vec<TaskRow> {
        std::mem::take(&mut self.lock().untold)
    }

    /// A turn opened on `process`. Claude Code's conversation holds every notification its own
    /// process wrote, so a turn of that process has heard them; an ending from a process that has
    /// since died is in no conversation, and stays owed.
    pub fn clear_untold(&self, process: u64) {
        self.lock().untold.retain(|r| r.process != process);
    }

    /// File an ending. Marked before the news is said, so a wake the ring brings round cannot
    /// arrive first and find nothing to say.
    fn mark_untold(&self, row: TaskRow) {
        self.lock().file_untold(row);
    }
}

impl Inner {
    /// File an ending the model has not been told about: one row per id, and the oldest dropped.
    fn file_untold(&mut self, row: TaskRow) {
        self.untold.retain(|r| r.id != row.id);
        self.untold.push(row);
        let over = self.untold.len().saturating_sub(ENDED_KEPT);
        self.untold.drain(..over);
    }

    /// A resumed agent starts again under its old id: one row per id.
    fn open(&mut self, row: TaskRow) {
        self.rows.retain(|r| r.id != row.id);
        self.rows.push(row);
        let mut spare = self.rows.iter().filter(|r| !r.running()).count();
        self.rows.retain(|r| {
            if r.running() || spare <= ENDED_KEPT {
                return true;
            }
            spare -= 1;
            false
        });
    }

    fn remember_calls(&mut self, v: &Value) {
        for b in v["message"]["content"].as_array().into_iter().flatten() {
            let (Some(id), Some(tool)) = (b["id"].as_str(), b["name"].as_str()) else {
                continue;
            };
            if matches!(tool, "Bash" | "Monitor") {
                self.calls.push(Call {
                    id: id.to_string(),
                    tool: tool.to_string(),
                    command: b["input"]["command"].as_str().unwrap_or("").to_string(),
                });
            }
        }
        let over = self.calls.len().saturating_sub(CALLS_KEPT);
        self.calls.drain(..over);
    }

    fn take_call(&mut self, id: &str) -> Option<Call> {
        let at = self.calls.iter().position(|c| c.id == id)?;
        Some(self.calls.remove(at))
    }
}

/// The noun and verb one settled task is told under. The kinds are Claude Code's own; an unknown
/// one is a background task, which is true of every one of them.
fn settled_words(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "shell" => ("a background command you started in Claude Code", "ended"),
        "monitor" => ("a monitor you started in Claude Code", "ended"),
        "subagent" => ("a subagent you started in Claude Code", "finished"),
        "workflow" => ("a workflow you started in Claude Code", "ended"),
        _ => ("a background task you started in Claude Code", "ended"),
    }
}

/// The endings the model was never told about, as the sentence its wake hands it: the shape a
/// native job's notice has — `[job]`, the id, the state, how long, what it ran, where its output
/// is — and never the output itself, which is one read away.
pub fn settled_notice(rows: &[TaskRow]) -> String {
    let mut s = String::from("[job] ");
    match rows.len() {
        1 => {
            let (noun, verb) = settled_words(&rows[0].kind);
            s.push_str(&format!("{noun} has {verb}:\n"));
        }
        n => s.push_str(&format!(
            "{n} background tasks you started in Claude Code have ended:\n"
        )),
    }
    for r in rows {
        s.push_str(&format!(
            "  - `{}` {} after {} — {}\n",
            r.id,
            r.state,
            crate::restart::span(Duration::from_millis(r.elapsed_ms())),
            r.what(),
        ));
        if let Some(p) = &r.output {
            s.push_str(&format!("    output: {p}\n"));
        }
    }
    // The two endings that read alike and mean different things: one left a file, the other left
    // a command nobody can point at.
    if rows
        .iter()
        .any(|r| r.state == PROCESS_ENDED && r.output.is_none())
    {
        s.push_str(
            "The process that ran it is gone, so nothing names its output; the command may still \
             be running, and `ps` for it is how to find out.",
        );
    } else {
        s.push_str("Output: `BashOutput` with the id above, or the file named.");
    }
    s
}

fn stop_task_line(ask: u64, id: &str) -> String {
    json!({"type": "control_request", "request_id": format!("{STOP_ID}{ask}:{id}"),
           "request": {"subtype": "stop_task", "task_id": id}})
    .to_string()
}

fn stop_refused(v: &Value) -> Option<News> {
    let r = &v["response"];
    if r["subtype"] != "error" {
        return None;
    }
    let (_, id) = r["request_id"]
        .as_str()?
        .strip_prefix(STOP_ID)?
        .split_once(':')?;
    let why = r["error"].as_str().unwrap_or("it gave no reason");
    Some(News::StopRefused(id.to_string(), why.to_string()))
}

#[cfg(test)]
mod tests;
