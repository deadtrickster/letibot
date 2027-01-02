//! The identifiers a session needs after a fold, read from tool results and job notices by the
//! harness, never by a model: a record copies a branch or a sha by hand and can get it wrong, and a
//! session that reads the wrong one repeats it. Rendered under the record, merged across folds.

use std::collections::HashMap;

use letibot_transcript::{Speaker, ToolOutcome, TranscriptItem, UserPart};

/// The section's heading in the new base. A later fold finds the section by it.
pub const FACTS_HEADER: &str = "## Facts the harness recorded";

/// The line under the heading, so a reader knows why these spellings outrank the record's.
const FACTS_LEAD: &str = "Copied from tool results and job notices by the harness, not written by a model: these \
     spellings are exact. Where the record above disagrees, these are right.";

/// The cap on the rendered facts block, in characters: it rides a prompt, so it is bounded, and
/// what a tight cap drops is the oldest row rather than the newest.
pub const FACTS_CAP_CHARS: usize = 6_000;

/// One row's longest text: a reason or a subject past this is a log, not a fact.
const ROW_CHARS: usize = 240;
/// A refusal row carries its command and its reason, so it gets more.
const REFUSAL_CHARS: usize = 500;

/// The four lists, in the order they are rendered.
const SECTIONS: [&str; 4] = [
    "### Commits, newest first",
    "### Jobs, newest first",
    "### Refused or failed calls, newest first",
    "### Files changed, newest first",
];
const COMMITS: usize = 0;
const JOBS: usize = 1;
const REFUSALS: usize = 2;
const FILES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    key: String,
    text: String,
}

/// What the harness can say exactly about a session: where it works, what it committed, which
/// jobs ended and how, what was refused, which files it changed. Rows are oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFacts {
    pub worktree: Option<String>,
    pub branch: Option<String>,
    /// HEAD before the session's first commit, with its subject.
    pub base: Option<String>,
    lists: [Vec<Row>; 4],
    /// Rows an earlier render cut, per list: a later render still says they existed.
    cut: [usize; 4],
    /// Denials whose reason the item did not carry, by request id, for the caller's store.
    unexplained: Vec<String>,
}

impl SessionFacts {
    /// The facts of `items`, with any section an earlier fold wrote into them carried forward.
    /// `root` is the session's workspace, stripped from paths so they read as the record's do.
    pub fn of(items: &[TranscriptItem], root: Option<&str>) -> SessionFacts {
        let mut facts = SessionFacts {
            worktree: root.map(str::to_string),
            ..SessionFacts::default()
        };
        let mut calls: HashMap<&str, (&str, serde_json::Value)> = HashMap::new();
        for item in items {
            match item {
                TranscriptItem::System { text, .. } => {
                    if let Some(earlier) = SessionFacts::carried(text) {
                        let mine = std::mem::take(&mut facts);
                        facts = earlier;
                        facts.merge(mine);
                    }
                }
                TranscriptItem::Assistant { tool_calls, .. } => {
                    for call in tool_calls {
                        let args = serde_json::from_str(&call.arguments)
                            .unwrap_or(serde_json::Value::Null);
                        calls.insert(call.id.as_str(), (call.name.as_str(), args));
                    }
                }
                TranscriptItem::ToolResult {
                    call_id,
                    name,
                    outcome,
                    payload,
                    edits,
                    ..
                } => {
                    let args = calls
                        .get(call_id.as_str())
                        .map(|(_, a)| a)
                        .unwrap_or(&serde_json::Value::Null);
                    facts.read_result(name, args, outcome, payload, edits, root);
                }
                TranscriptItem::User {
                    parts,
                    speaker: Speaker::Agent,
                } => {
                    for part in parts {
                        if let UserPart::Text { text } = part {
                            facts.read_job_notice(text);
                        }
                    }
                }
                _ => {}
            }
        }
        facts
    }

    fn read_result(
        &mut self,
        tool: &str,
        args: &serde_json::Value,
        outcome: &ToolOutcome,
        payload: &str,
        edits: &[letibot_transcript::ToolEditExcerpt],
        root: Option<&str>,
    ) {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        match outcome {
            ToolOutcome::Ok => {
                if tool == "bash" {
                    self.read_git(command, payload);
                }
                for e in edits {
                    self.file_changed(&relative(&e.path, root));
                }
                if edits.is_empty()
                    && matches!(tool, "edit" | "write")
                    && let Some(path) = path_arg(args)
                {
                    self.file_changed(&relative(path, root));
                }
            }
            ToolOutcome::Failed { .. } | ToolOutcome::Denied { .. } | ToolOutcome::Timeout => {
                let subject = match path_arg(args) {
                    Some(p) => relative(p, root),
                    None if !command.is_empty() => clip(first_line(command), 300),
                    None => String::new(),
                };
                let reason = match outcome {
                    ToolOutcome::Failed { reason } => {
                        format!("{}{}", first_line(reason), cap_of(payload))
                    }
                    ToolOutcome::Denied { req_id } => match basis_of(payload) {
                        Some(basis) => format!("denied: {basis}"),
                        None => {
                            self.unexplained.push(req_id.clone());
                            format!("denied ({req_id})")
                        }
                    },
                    _ => "timed out".to_string(),
                };
                let text = if subject.is_empty() {
                    format!("`{tool}`: {reason}")
                } else {
                    format!("`{tool}` `{subject}`: {reason}")
                };
                let text = clip(&text, REFUSAL_CHARS);
                self.put(REFUSALS, text.clone(), text);
            }
            _ => {}
        }
    }

    /// Branch and base from the first `git status --branch` and `git log`, commits from `git
    /// commit`'s own line or the `git log` the same command ran after it.
    fn read_git(&mut self, command: &str, payload: &str) {
        let committing = command.contains("git commit");
        if self.branch.is_none() && command.contains("git status") {
            self.branch = payload.lines().find_map(branch_line);
        }
        if self.base.is_none()
            && !committing
            && self.lists[COMMITS].is_empty()
            && command.contains("git log")
            && let Some((sha, subject)) = payload.lines().find_map(oneline)
        {
            self.base = Some(format!("`{sha}` {}", clip(subject, 120)));
        }
        if !committing {
            return;
        }
        let made = payload
            .lines()
            .find_map(commit_line)
            .or_else(|| payload.lines().find_map(oneline));
        let Some((sha, subject)) = made else {
            return;
        };
        let stat = payload
            .lines()
            .map(str::trim)
            .find(|l| l.contains(" changed") && l.contains("file"))
            .map(|l| format!(" - {l}"))
            .unwrap_or_default();
        let text = clip(&format!("`{sha}` {subject}{stat}"), ROW_CHARS);
        self.put(COMMITS, sha.to_string(), text);
    }

    /// `[job] ... ended:` notices: one row per job, keyed by its handle.
    fn read_job_notice(&mut self, text: &str) {
        if !text.contains("[job] ") {
            return;
        }
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let Some(rest) = line.trim_start().strip_prefix("- `") else {
                continue;
            };
            let Some((label, ending)) = rest.split_once('`') else {
                continue;
            };
            let ending = ending.trim();
            if ending.is_empty() {
                continue;
            }
            let (name, handle) = match label.rsplit_once(" · ") {
                Some((name, handle)) => (name.trim(), handle.trim()),
                None => ("", label.trim()),
            };
            let mut row = if name.is_empty() {
                format!("`{handle}`: {ending}")
            } else {
                format!("`{handle}` {name}: {ending}")
            };
            if let Some(memory) = lines
                .get(i + 1)
                .map(|l| l.trim())
                .filter(|l| l.starts_with("memory:"))
            {
                row.push_str(&format!("; {memory}"));
            }
            self.put(JOBS, handle.to_string(), clip(&row, ROW_CHARS));
        }
    }

    fn file_changed(&mut self, path: &str) {
        if !path.is_empty() {
            self.put(FILES, path.to_string(), format!("`{path}`"));
        }
    }

    /// A newer row for a key replaces the older one and moves to the newest place.
    fn put(&mut self, list: usize, key: String, text: String) {
        let rows = &mut self.lists[list];
        rows.retain(|r| r.key != key);
        rows.push(Row { key, text });
    }

    /// A job the store knows that no notice in the items named: what it ran and how it stands.
    pub fn add_job(&mut self, handle: &str, state: &str, command: &str) {
        if self.lists[JOBS].iter().any(|r| r.key == handle) {
            return;
        }
        let text = clip(
            &format!("`{handle}`: {state} (`{}`)", first_line(command)),
            ROW_CHARS,
        );
        self.put(JOBS, handle.to_string(), text);
    }

    /// The denials whose reason the store has to supply.
    pub fn unexplained_denials(&self) -> &[String] {
        &self.unexplained
    }

    /// Fill in a denial's reason from its adjudication row.
    pub fn explain_denial(&mut self, req_id: &str, basis: &str) {
        let stub = format!("denied ({req_id})");
        let basis = clip(first_line(basis), 160);
        for row in &mut self.lists[REFUSALS] {
            if row.text.ends_with(&stub) {
                let text = row.text.replace(&stub, &format!("denied: {basis}"));
                row.text = clip(&text, ROW_CHARS);
                row.key = row.text.clone();
            }
        }
        self.unexplained.retain(|r| r != req_id);
    }

    /// Fold `newer` into `self`: first-seen scalars stay, rows merge by key, cut counts add.
    pub fn merge(&mut self, newer: SessionFacts) {
        self.worktree = self.worktree.take().or(newer.worktree);
        self.branch = self.branch.take().or(newer.branch);
        self.base = self.base.take().or(newer.base);
        for (i, rows) in newer.lists.into_iter().enumerate() {
            for row in rows {
                self.put(i, row.key, row.text);
            }
            self.cut[i] += newer.cut[i];
        }
        for r in newer.unexplained {
            if !self.unexplained.contains(&r) {
                self.unexplained.push(r);
            }
        }
    }

    /// Nothing worth a section: no scalar beyond the worktree and no row.
    pub fn is_empty(&self) -> bool {
        self.branch.is_none() && self.base.is_none() && self.lists.iter().all(Vec::is_empty)
    }

    /// The section, within `cap` characters. Lists take turns a row at a time, newest first, so
    /// a long list cannot starve the others. A list that lost rows says how many.
    pub fn render(&self, cap: usize) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut head = format!("{FACTS_HEADER}\n\n{FACTS_LEAD}");
        for (name, value) in [
            ("worktree", self.worktree.as_ref().map(|w| format!("`{w}`"))),
            ("branch", self.branch.as_ref().map(|b| format!("`{b}`"))),
            ("base", self.base.clone()),
        ] {
            if let Some(v) = value {
                head.push_str(&format!("\n- {name}: {v}"));
            }
        }
        let mut used = head.len();
        let mut taken = [0usize; 4];
        // What each list's heading and cut line would cost, reserved up front so the cut is
        // always stated.
        for (i, rows) in self.lists.iter().enumerate() {
            if !rows.is_empty() || self.cut[i] > 0 {
                used += SECTIONS[i].len() + 2 + "\n- 9999 older rows not shown".len();
            }
        }
        loop {
            let mut moved = false;
            for (i, rows) in self.lists.iter().enumerate() {
                if taken[i] >= rows.len() {
                    continue;
                }
                let row = &rows[rows.len() - 1 - taken[i]];
                let cost = row.text.len() + 3;
                if used + cost > cap {
                    continue;
                }
                used += cost;
                taken[i] += 1;
                moved = true;
            }
            if !moved {
                break;
            }
        }
        let mut out = head;
        for (i, rows) in self.lists.iter().enumerate() {
            let dropped = rows.len() - taken[i] + self.cut[i];
            if taken[i] == 0 && dropped == 0 {
                continue;
            }
            out.push_str(&format!("\n\n{}", SECTIONS[i]));
            for row in rows.iter().rev().take(taken[i]) {
                out.push_str(&format!("\n- {}", row.text));
            }
            if dropped > 0 {
                out.push_str(&format!("\n- {dropped} older rows not shown"));
            }
        }
        out
    }

    /// The section an earlier fold wrote into `text`, read back into rows. `None` when `text`
    /// holds none.
    pub fn carried(text: &str) -> Option<SessionFacts> {
        // The last one: a record that copied the heading sits above the harness's own section.
        let at = text.rfind(FACTS_HEADER)?;
        let body = &text[at + FACTS_HEADER.len()..];
        let mut facts = SessionFacts::default();
        let mut list: Option<usize> = None;
        for line in body.lines() {
            if line.starts_with("## ") {
                break;
            }
            if let Some(i) = SECTIONS.iter().position(|s| *s == line) {
                list = Some(i);
                continue;
            }
            let Some(row) = line.strip_prefix("- ") else {
                continue;
            };
            match list {
                None => {
                    let unquote = |v: &str| v.trim().trim_matches('`').to_string();
                    if let Some(v) = row.strip_prefix("worktree: ") {
                        facts.worktree = Some(unquote(v));
                    } else if let Some(v) = row.strip_prefix("branch: ") {
                        facts.branch = Some(unquote(v));
                    } else if let Some(v) = row.strip_prefix("base: ") {
                        facts.base = Some(v.to_string());
                    }
                }
                Some(i) => {
                    if let Some(n) = row
                        .strip_suffix(" older rows not shown")
                        .and_then(|n| n.parse::<usize>().ok())
                    {
                        facts.cut[i] += n;
                        continue;
                    }
                    let key = match i {
                        REFUSALS => row.to_string(),
                        _ => row
                            .strip_prefix('`')
                            .and_then(|r| r.split_once('`'))
                            .map(|(k, _)| k.to_string())
                            .unwrap_or_else(|| row.to_string()),
                    };
                    facts.lists[i].push(Row {
                        key,
                        text: row.to_string(),
                    });
                }
            }
        }
        // Rendered newest first, held oldest first.
        for rows in &mut facts.lists {
            rows.reverse();
        }
        Some(facts)
    }
}

fn path_arg(args: &serde_json::Value) -> Option<&str> {
    ["path", "file_path", "file"]
        .iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
        .filter(|p| !p.trim().is_empty())
}

fn relative(path: &str, root: Option<&str>) -> String {
    let path = path.trim();
    match root.map(|r| r.trim_end_matches('/')) {
        Some(r) if !r.is_empty() => path
            .strip_prefix(r)
            .and_then(|p| p.strip_prefix('/'))
            .unwrap_or(path)
            .to_string(),
        _ => path.to_string(),
    }
}

fn first_line(s: &str) -> &str {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

fn clip(s: &str, chars: usize) -> String {
    match s.char_indices().nth(chars) {
        Some((at, _)) => format!("{}...", s[..at].trim_end()),
        None => s.to_string(),
    }
}

/// A memory-cap kill's peak and the retry the harness named, which a reason line leaves out.
fn cap_of(payload: &str) -> String {
    let mut out = String::new();
    if let Some(peak) = payload
        .lines()
        .find(|l| l.starts_with("[the kernel killed"))
        .and_then(|l| l.split_once("peak "))
    {
        out.push_str(&format!(" (peak {})", peak.1.trim_end_matches(']')));
    }
    if let Some(at) = payload.find("Run it again with memory:") {
        let hint = first_line(&payload[at..]);
        let hint = hint.split_once(". ").map_or(hint, |(h, _)| h);
        out.push_str(&format!(
            "; the harness said: {}",
            hint.trim_end_matches('.')
        ));
    }
    out
}

/// The `basis:` line of a refusal's text, which says why rather than who.
fn basis_of(payload: &str) -> Option<String> {
    payload
        .lines()
        .find_map(|l| l.trim().strip_prefix("basis: "))
        .map(|b| clip(b, 160))
}

/// `## branch...origin/branch [ahead 1]` from `git status --branch`.
fn branch_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("## ")?;
    if rest.starts_with("HEAD ") || rest.starts_with("No commits yet") {
        return None;
    }
    let name = rest.split("...").next()?.split_whitespace().next()?;
    (!name.is_empty()).then(|| name.to_string())
}

fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<sha> <subject>`, as `git log --oneline` prints it.
fn oneline(line: &str) -> Option<(&str, &str)> {
    let (sha, subject) = line.trim_end().split_once(' ')?;
    (is_sha(sha) && !subject.trim().is_empty()).then_some((sha, subject.trim()))
}

/// `[<branch> <sha>] <subject>`, as `git commit` prints it.
fn commit_line(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('[')?;
    let (inside, subject) = rest.split_once("] ")?;
    let sha = inside.rsplit(' ').next()?;
    is_sha(sha).then_some((sha, subject.trim()))
}

#[cfg(test)]
mod tests;
