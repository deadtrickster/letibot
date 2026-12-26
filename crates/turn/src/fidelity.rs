//! What a record kept, and what it dropped: compaction's fidelity gate, checkable without a
//! model. Facts are read from structure (`docs/compaction.md`) - tool names and arguments,
//! then plan rows compared by words. It claims what is missing, not whether the record is good.

use letibot_transcript::{TranscriptItem, UserPart};

/// The most facts of one class this reads from one conversation. A conversation longer than this
/// is measured on its first `MAX_FACTS` distinct facts of that class - a partial count rather than
/// an unbounded walk, since the walk happens on a turn's own thread.
pub const MAX_FACTS: usize = 400;

/// How many missing names a re-ask spells out before it says how many more there are.
pub const SHOWN: usize = 12;

/// The share of each level a record has to name, in per cent. A plan row is prose compared by its
/// words, so its bar is lower. Commands are counted, not gated, or every record becomes a log of
/// what ran.
pub const FILES_FLOOR: usize = 80;
pub const COMMANDS_FLOOR: usize = 0;
pub const DECISIONS_FLOOR: usize = 50;

/// The words of a plan row that must appear for the row to count as carried: half of its words of
/// four characters or more, which lets *"decide the budget"* stand for *"decided about the budget"*
/// and does not let silence stand for either.
const ROW_WORDS_FLOOR: usize = 50;

/// The names of the levels, in the order they are reported.
pub const LEVELS: [&str; 3] = ["files", "commands", "decisions"];

/// What one class of fact came to: how many the conversation held, how many the record names, and
/// which ones it does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    pub name: &'static str,
    pub total: usize,
    pub kept: usize,
    /// The facts this record does not name, in conversation order. The gap a re-ask is written
    /// from, and what a report shows when it says the record dropped something.
    pub missing: Vec<String>,
}

impl Level {
    /// The share this record names, in per cent, or `100` for a level the conversation never had -
    /// a record cannot drop what was never there.
    pub fn per_cent(&self) -> usize {
        if self.total == 0 {
            return 100;
        }
        self.kept * 100 / self.total
    }

    /// Is this level within its floor?
    pub fn passes(&self) -> bool {
        self.per_cent() >= floor_of(self.name)
    }

    /// `files 3 of 47`.
    pub fn line(&self) -> String {
        format!("{} {} of {}", self.name, self.kept, self.total)
    }
}

fn floor_of(name: &str) -> usize {
    match name {
        "files" => FILES_FLOOR,
        "commands" => COMMANDS_FLOOR,
        _ => DECISIONS_FLOOR,
    }
}

/// What a conversation held, as three lists of exact strings. Built once, before the summary turn,
/// because the turn appends its instruction and its answer to the session it is summarising.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Paths named by a call's arguments, and files the operator attached.
    pub files: Vec<String>,
    /// Commands the conversation ran, each by its first line.
    pub commands: Vec<String>,
    /// The plan rows it wrote: what it said it decided to do.
    pub decisions: Vec<String>,
    /// Every word the conversation held, lower case: what an identifier in the record is checked
    /// against, so a record that invents a branch or a sha is sent back.
    pub held: String,
}

impl Facts {
    /// The facts of a conversation, read off its tool calls and its attachments. A call whose
    /// arguments are not JSON contributes nothing: a fact this cannot name would be a gap the
    /// model is told to close and cannot.
    pub fn of(items: &[TranscriptItem]) -> Facts {
        let mut facts = Facts::default();
        for item in items {
            facts.hold_item(item);
            match item {
                TranscriptItem::Assistant { tool_calls, .. } => {
                    for call in tool_calls {
                        let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                        else {
                            continue;
                        };
                        match call.name.as_str() {
                            // Every tool that names a file names it under one of these keys.
                            "bash" => {
                                if let Some(command) = args.get("command").and_then(|v| v.as_str())
                                {
                                    push(&mut facts.commands, command);
                                }
                            }
                            "todo_write" => {
                                for row in args
                                    .get("todos")
                                    .and_then(|v| v.as_array())
                                    .into_iter()
                                    .flatten()
                                {
                                    if let Some(content) =
                                        row.get("content").and_then(|v| v.as_str())
                                    {
                                        push(&mut facts.decisions, content);
                                    }
                                }
                            }
                            _ => {
                                for key in ["path", "file_path", "file", "paths"] {
                                    match args.get(key) {
                                        Some(serde_json::Value::String(s)) => {
                                            push(&mut facts.files, s)
                                        }
                                        Some(serde_json::Value::Array(vs)) => {
                                            for v in vs.iter().filter_map(|v| v.as_str()) {
                                                push(&mut facts.files, v);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
                TranscriptItem::User { parts, .. } => {
                    for part in parts {
                        if let UserPart::FileRef { path, .. } = part {
                            push(&mut facts.files, path);
                        }
                    }
                }
                _ => {}
            }
        }
        facts
    }

    /// Count `text` as something the conversation held: the prompt the summary turn is read under
    /// is not an item, and an identifier the model read there was not invented.
    pub fn hold(&mut self, text: &str) {
        self.held.push_str(&text.to_lowercase());
        self.held.push('\n');
    }

    pub(crate) fn hold_item(&mut self, item: &TranscriptItem) {
        match item {
            TranscriptItem::System { text, .. }
            | TranscriptItem::Reasoning { text, .. }
            | TranscriptItem::Notice { text, .. } => self.hold(text),
            TranscriptItem::User { parts, .. } => {
                for part in parts {
                    match part {
                        UserPart::Text { text } => self.hold(text),
                        UserPart::FileRef { path, .. } => self.hold(path),
                        UserPart::Document { filename, .. } => self.hold(filename),
                        UserPart::Image { .. } => {}
                    }
                }
            }
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => {
                self.hold(text);
                for call in tool_calls {
                    self.hold(&call.arguments);
                    // JSON escapes a path's slashes nowhere, but quotes and newlines it does.
                    if let Ok(serde_json::Value::Object(args)) =
                        serde_json::from_str::<serde_json::Value>(&call.arguments)
                    {
                        for v in args.values().filter_map(|v| v.as_str()) {
                            self.hold(v);
                        }
                    }
                }
            }
            TranscriptItem::ToolResult { payload, edits, .. } => {
                self.hold(payload);
                for e in edits {
                    self.hold(&e.path);
                }
            }
            TranscriptItem::Offer { title, body, .. } => {
                self.hold(title);
                self.hold(body);
            }
            TranscriptItem::SegmentMark { .. } => {}
        }
    }

    /// The identifiers `record` names that this conversation never held: branches, shas, job
    /// handles, session ids and absolute paths. A model copies these by hand, and a wrong one is
    /// repeated by every turn after the fold.
    pub fn introduced(&self, record: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        // Built on the first path the text does not hold whole: most records never need it.
        let mut words: Option<std::collections::HashSet<&str>> = None;
        for token in record.split(separates) {
            let token = token
                .trim_end_matches(['.', '!', '?', '\u{2026}'])
                .trim_end_matches(['.', '/']);
            if !is_identifier(token) {
                continue;
            }
            let lower = token.to_lowercase();
            let held = self.held.contains(&lower)
                || self.held_from_home(&lower)
                || (lower.starts_with('/') && {
                    let words = words.get_or_insert_with(|| self.held.split(separates).collect());
                    self.joins_held(&lower, words)
                });
            if !held && !out.contains(&token.to_string()) {
                out.push(token.to_string());
            }
            if out.len() >= MAX_FACTS {
                break;
            }
        }
        out
    }

    /// A path under a home directory that the conversation spelled from `~` or `$HOME`.
    fn held_from_home(&self, path: &str) -> bool {
        let rest = match path.strip_prefix("/root/") {
            Some(rest) => rest,
            None => match path
                .strip_prefix("/home/")
                .or_else(|| path.strip_prefix("/users/"))
                .and_then(|p| p.split_once('/'))
            {
                Some((_, rest)) => rest,
                None => return false,
            },
        };
        ["~/", "$home/", "${home}/"]
            .iter()
            .any(|home| self.held.contains(&format!("{home}{rest}")))
    }

    /// An absolute path the conversation held in two halves: a root it named (a `pwd`, a `cd`)
    /// and a relative path it named under that root, which a record may join.
    fn joins_held(&self, path: &str, words: &std::collections::HashSet<&str>) -> bool {
        path.match_indices('/').skip(1).any(|(at, _)| {
            let rest = &path[at + 1..];
            (words.contains(rest) || words.contains(format!("./{rest}").as_str()))
                && self.held.contains(&path[..at])
        })
    }

    /// What a record names, measured against these facts. `record` is the summary AND whatever the
    /// compaction carries verbatim beside it: a fact in the tail is not lost, and counting it as
    /// lost would re-ask for something already in the base.
    pub fn measure(&self, record: &str) -> Fidelity {
        let hay = flat(record);
        let mut levels = Vec::with_capacity(LEVELS.len());
        for (name, facts) in [
            ("files", &self.files),
            ("commands", &self.commands),
            ("decisions", &self.decisions),
        ] {
            let mut kept = 0usize;
            let mut missing = Vec::new();
            for fact in facts {
                let found = if name == "decisions" {
                    row_covered(&hay, fact)
                } else {
                    hay.contains(&flat(fact))
                };
                if found {
                    kept += 1;
                } else {
                    missing.push(fact.clone());
                }
            }
            levels.push(Level {
                name,
                total: facts.len(),
                kept,
                missing,
            });
        }
        Fidelity {
            levels,
            introduced: self.introduced(record),
        }
    }
}

/// The distinct identifiers a text names, in the order it names them - the same tokens
/// [`Facts::introduced`] judges a record by, for a caller comparing two texts on what they name.
pub fn identifiers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(separates) {
        let token = token
            .trim_end_matches(['.', '!', '?', '\u{2026}'])
            .trim_end_matches(['.', '/']);
        if !is_identifier(token) {
            continue;
        }
        if !out.iter().any(|t| t == token) {
            out.push(token.to_string());
        }
        if out.len() >= MAX_FACTS {
            break;
        }
    }
    out
}

/// Where a record's text is cut into tokens: whitespace and the punctuation that wraps a name.
fn separates(c: char) -> bool {
    c.is_whitespace() || "`#\"'()[]<>,;:*|{}=".contains(c)
}

/// A token that names one exact thing: `pk/...` or `ik/...` branches, 7-40 hex digits with a
/// letter and a digit, `j<n>` job handles, `s-<n>` session ids, and absolute paths.
fn is_identifier(t: &str) -> bool {
    let branch = (t.starts_with("pk/") || t.starts_with("ik/")) && t.len() > 3;
    let sha = (7..=40).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && t.bytes().any(|b| b.is_ascii_digit())
        && t.bytes().any(|b| b.is_ascii_alphabetic());
    let digits = |s: &str, min: usize| s.len() >= min && s.bytes().all(|b| b.is_ascii_digit());
    let job = t
        .strip_prefix('j')
        .is_some_and(|n| digits(n, 1) && n.len() <= 6);
    let session = t.strip_prefix("s-").is_some_and(|n| digits(n, 6));
    let path = t.starts_with('/') && !t.starts_with("//") && t[1..].contains('/') && t.len() >= 4;
    branch || sha || job || session || path
}

/// One distinct fact, appended in the order it was first seen: the count is of what the
/// conversation touched, and a command run forty times was touched once.
fn push(into: &mut Vec<String>, raw: &str) {
    let Some(fact) = fact_of(raw) else {
        return;
    };
    if into.len() >= MAX_FACTS || into.contains(&fact) {
        return;
    }
    into.push(fact);
}

/// A fact, normalised for comparison and small enough to put in a sentence: one line, no runs of
/// whitespace, bounded to `FACT_BYTES` characters so a pasted log is not a fact.
fn fact_of(raw: &str) -> Option<String> {
    const FACT_CHARS: usize = 160;
    let first = raw.lines().next().unwrap_or("").trim();
    let fact = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if fact.is_empty() || fact == "." {
        return None;
    }
    Some(match fact.char_indices().nth(FACT_CHARS) {
        Some((at, _)) => fact[..at].trim_end().to_string(),
        None => fact,
    })
}

/// Text as the comparison wants it: lower case, every run of whitespace one space. A record that
/// wraps a path across a line break still names the path.
fn flat(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether a record carries a plan row: its own bytes, or half of its words of four characters or
/// more. A row of one or two words is compared by its bytes alone, because one shared word is not
/// a paraphrase.
fn row_covered(hay: &str, row: &str) -> bool {
    let needle = flat(row);
    if needle.is_empty() || hay.contains(&needle) {
        return true;
    }
    let words: Vec<String> = needle
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(str::to_string)
        .collect();
    if words.len() < 2 {
        return false;
    }
    let found = words.iter().filter(|w| hay.contains(w.as_str())).count();
    found * 100 >= words.len() * ROW_WORDS_FLOOR
}

/// What a record kept, level by level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fidelity {
    pub levels: Vec<Level>,
    /// Identifiers the record names that the conversation never held. Not a level: it is asked
    /// about once and then counted, never floored.
    pub introduced: Vec<String>,
}

impl Fidelity {
    /// The level of that name, for a caller reporting one number.
    pub fn level(&self, name: &str) -> Option<&Level> {
        self.levels.iter().find(|l| l.name == name)
    }

    /// Is every level within its floor? A record nothing could be counted against passes: this
    /// gate refuses a record that DROPPED things, never one with nothing to drop.
    pub fn passed(&self) -> bool {
        self.levels.iter().all(Level::passes)
    }

    /// `files 3 of 47, commands 20 of 21, decisions 6 of 7` - the line a report and a re-ask are
    /// both built from, so the sentence a person reads and the sentence the model reads cannot
    /// disagree.
    pub fn line(&self) -> String {
        self.levels
            .iter()
            .map(Level::line)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What to tell the model when this record is not good enough, or `None` when it is. Only the
    /// levels that fell short are listed: a level it already carries needs no sentence, and a
    /// model asked to add what it already wrote learns nothing.
    pub fn ask_again(&self) -> Option<String> {
        let short: Vec<&Level> = self.levels.iter().filter(|l| !l.passes()).collect();
        if short.is_empty() && self.introduced.is_empty() {
            return None;
        }
        let mut said = if short.is_empty() {
            String::from("That record is not the record this needs.")
        } else {
            format!(
                "That record is not the record this needs: it carries {}. Write it again now, \
                 under the same headings, and name every one of these:",
                self.line()
            )
        };
        for level in short {
            let mut names: Vec<String> = level
                .missing
                .iter()
                .take(SHOWN)
                .map(|m| format!("`{m}`"))
                .collect();
            if level.missing.len() > SHOWN {
                names.push(format!("and {} more", level.missing.len() - SHOWN));
            }
            said.push_str(&format!("\n- {}: {}", level.name, names.join(", ")));
        }
        if !self.introduced.is_empty() {
            let names: Vec<String> = self
                .introduced
                .iter()
                .take(SHOWN)
                .map(|m| format!("`{m}`"))
                .collect();
            let more = match self.introduced.len().saturating_sub(SHOWN) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            said.push_str(&format!(
                "\nThis record names {}{more}, which the conversation never held. Write it again \
                 now, under the same headings, with every branch, commit, job, session and path \
                 spelled exactly as the conversation spelled it, or left out.",
                names.join(", ")
            ));
        }
        said.push_str(
            "\nOne line each. Do not merge entries, do not summarise across items, and do not \
             drop a row for being small.",
        );
        Some(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_transcript::{Speaker, SystemOrigin, ToolCall, ToolOutcome};

    fn user(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    fn told(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: vec![],
            truncated: false,
        }
    }

    fn called(id: &str, name: &str, arguments: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: arguments.into(),
            }],
            truncated: false,
        }
    }

    fn answered(id: &str, name: &str) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: id.into(),
            name: name.into(),
            outcome: ToolOutcome::Ok,
            payload: "…".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        }
    }

    /// A conversation shaped like a real long one: 82 operator turns, 3590 rows' worth of tool
    /// calls, 47 files touched, 21 commands run, 7 plan rows written. The facts are in the
    /// calls, where the model read them, and nowhere else.
    fn a_long_conversation() -> Vec<TranscriptItem> {
        let mut items = vec![TranscriptItem::System {
            text: "be terse".into(),
            origin: SystemOrigin::Bootstrap,
        }];
        for i in 0..82u32 {
            items.push(user(&format!("step {i}: carry on")));
            items.push(told("looking at it"));
            if i < 47 {
                let args = format!(r#"{{"path":"crates/turn/src/file_{i}.rs"}}"#);
                items.push(called(&format!("r{i}"), "read", &args));
                items.push(answered(&format!("r{i}"), "read"));
            }
            if i < 21 {
                let args = format!(r#"{{"command":"cargo test -p pkg{i} --lib"}}"#);
                items.push(called(&format!("b{i}"), "bash", &args));
                items.push(answered(&format!("b{i}"), "bash"));
            }
            if i % 12 == 0 {
                let args = format!(
                    r#"{{"todos":[{{"content":"decide about the budget at step {i}","status":"pending"}}]}}"#
                );
                items.push(called(&format!("t{i}"), "todo_write", &args));
            }
        }
        items
    }

    /// Every fact named, as a good record names them: one line each, under the template's own
    /// headings.
    fn the_whole_record(facts: &Facts) -> String {
        let mut said = String::from("## Objective\n- carry the conversation across\n");
        said.push_str("## Relevant Files\n");
        for f in &facts.files {
            said.push_str(&format!("- {f}: read for the budget\n"));
        }
        said.push_str("## Important Details\n");
        for c in &facts.commands {
            said.push_str(&format!("- `{c}` → passed\n"));
        }
        said.push_str("## Next Move\n");
        for d in &facts.decisions {
            said.push_str(&format!("1. {d}\n"));
        }
        said
    }

    #[test]
    fn a_long_conversation_is_counted_off_its_calls() {
        let facts = Facts::of(&a_long_conversation());
        assert_eq!(facts.files.len(), 47, "{:?}", facts.files);
        assert_eq!(facts.files[0], "crates/turn/src/file_0.rs");
        assert_eq!(facts.commands.len(), 21);
        assert_eq!(facts.commands[0], "cargo test -p pkg0 --lib");
        assert_eq!(facts.decisions.len(), 7, "{:?}", facts.decisions);
    }

    /// The measured case, as a number: a record naming three files out of forty-seven has failed,
    /// and the gate can say so without a model.
    #[test]
    fn a_record_naming_three_of_forty_seven_files_has_failed() {
        let facts = Facts::of(&a_long_conversation());
        let record = "## Objective\n- carry on\n## Relevant Files\n\
                      - crates/turn/src/file_0.rs: first\n\
                      - crates/turn/src/file_1.rs: second\n\
                      - crates/turn/src/file_2.rs: third\n";
        let f = facts.measure(record);
        assert!(!f.passed());
        let files = f.level("files").expect("the files level");
        assert_eq!((files.kept, files.total), (3, 47));
        assert!(f.line().starts_with("files 3 of 47"), "{}", f.line());
    }

    /// A record that names what the conversation held passes, and it passes whole: this gate is a
    /// floor, not a score.
    #[test]
    fn a_record_naming_everything_passes() {
        let facts = Facts::of(&a_long_conversation());
        let f = facts.measure(&the_whole_record(&facts));
        assert!(f.passed(), "{}", f.line());
        assert_eq!(f.levels.len(), 3);
        assert_eq!(f.level("files").unwrap().kept, 47);
        assert!(f.ask_again().is_none());
    }

    /// The gap names the things, not only the count: a model told *"44 files are missing"* cannot
    /// do anything with it, and one told which can.
    #[test]
    fn the_gap_names_what_the_record_dropped() {
        let facts = Facts::of(&a_long_conversation());
        let f = facts.measure("## Objective\n- carry on\n");
        let ask = f.ask_again().expect("a record this thin is re-asked");
        assert!(ask.contains("file_0.rs"), "{ask}");
        assert!(
            ask.contains("and 35 more"),
            "twelve names, then the count of the rest: {ask}"
        );
        // Commands are counted, not asked for: a record is the state of the work.
        assert!(!ask.contains("cargo test -p pkg0 --lib"), "{ask}");
        assert!(!ask.contains("- commands:"), "{ask}");
    }

    /// A fact the verbatim tail carries is in the new base and is not a fact this record dropped.
    #[test]
    fn a_fact_the_verbatim_tail_carries_is_not_dropped() {
        let facts = Facts::of(&a_long_conversation());
        let mut record = String::from("## Objective\n- carry on\n");
        for f in facts.files.iter().take(20) {
            record.push_str(&format!("- {f}\n"));
        }
        for c in &facts.commands {
            record.push_str(&format!("- `{c}`\n"));
        }
        for d in &facts.decisions {
            record.push_str(&format!("1. {d}\n"));
        }
        assert!(!facts.measure(&record).passed(), "20 of 47 files is short");
        let tail: String = facts
            .files
            .iter()
            .skip(20)
            .map(|f| format!("read {f}\n"))
            .collect();
        let with_tail = facts.measure(&format!("{record}{tail}"));
        assert!(with_tail.passed(), "{}", with_tail.line());
    }

    /// A plan row is prose, so a record may reword it - but not lose it.
    #[test]
    fn a_plan_row_may_be_reworded_and_not_vanished() {
        let row = "decide about the budget at step 0";
        let covered = Facts {
            decisions: vec![row.into()],
            ..Facts::default()
        };
        assert!(
            covered
                .measure("## Next Move\n1. the budget decision at step 0\n")
                .passed(),
            "half a row's own words is the row"
        );
        assert!(
            !covered
                .measure("## Next Move\n1. carry on with the work\n")
                .passed(),
            "a record that says nothing about it dropped it"
        );
    }

    /// A command is compared by its first line, and a command run twice is one thing the
    /// conversation did - the same way the store's rows are 3,590 and the commands are 21.
    #[test]
    fn a_command_is_its_first_line_and_counts_once() {
        let items = vec![
            called("a", "bash", r#"{"command":"cargo build\n  && echo done"}"#),
            called("b", "bash", r#"{"command":"cargo build"}"#),
            called("c", "bash", r#"{"command":"cargo build\n"}"#),
        ];
        let facts = Facts::of(&items);
        assert_eq!(facts.commands, vec!["cargo build".to_string()]);
    }

    /// A call this cannot read contributes nothing, and nothing is not a gap: a model told to
    /// close a gap nobody can name is being sent after a fact that does not exist.
    #[test]
    fn a_call_whose_arguments_are_not_json_is_skipped() {
        let items = vec![
            called("a", "read", "not json at all"),
            called("b", "bash", ""),
            called("c", "write", r#"{"path":""}"#),
        ];
        let facts = Facts::of(&items);
        assert!(facts.files.is_empty(), "{:?}", facts.files);
        assert!(facts.commands.is_empty(), "{:?}", facts.commands);
        assert!(facts.decisions.is_empty());
        assert!(
            facts.measure("## Objective\n- nothing to carry\n").passed(),
            "a conversation with no facts cannot have dropped one"
        );
    }

    /// The attachments the operator made are files the conversation touched, and they survive in
    /// no call at all.
    #[test]
    fn a_file_the_operator_attached_is_a_file_the_conversation_touched() {
        let items = vec![TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::FileRef {
                path: "docs/compaction.md".into(),
                sha256: "0".repeat(64),
            }],
        }];
        assert_eq!(
            Facts::of(&items).files,
            vec!["docs/compaction.md".to_string()]
        );
    }

    fn fixture() -> Vec<TranscriptItem> {
        serde_json::from_str(include_str!("../tests/fixtures/peer-seat-facts-t0.json"))
            .expect("the fixture parses as transcript items")
    }

    /// A record that carries every file, plus the identifiers it was given.
    fn record_naming(facts: &Facts, branch: &str) -> String {
        let mut said = format!(
            "## Objective\n- forward seat facts\n## Important Details\n- branch `{branch}`, base \
             `f376fb35a`, commit `cc08f0983`, `j51` killed, `j53` passed\n## Relevant Files\n"
        );
        for f in &facts.files {
            said.push_str(&format!("- {f}\n"));
        }
        said
    }

    /// The production record's mistake: a branch the conversation never held is sent back,
    /// named exactly, and nothing else is.
    #[test]
    fn a_record_that_invents_a_branch_is_asked_again() {
        let facts = Facts::of(&fixture());
        let f = facts.measure(&record_naming(&facts, "pk/26061298/peer-seat-facts"));
        assert!(f.passed(), "the levels are whole: {}", f.line());
        assert_eq!(
            f.introduced,
            vec!["pk/26061298/peer-seat-facts".to_string()]
        );
        let ask = f.ask_again().expect("an invented identifier is re-asked");
        assert!(
            ask.contains("names `pk/26061298/peer-seat-facts`, which the conversation never held"),
            "{ask}"
        );
    }

    #[test]
    fn a_record_naming_only_held_identifiers_is_not_asked_again() {
        let facts = Facts::of(&fixture());
        let record = record_naming(&facts, "pk/62715545/peer-seat-facts")
            + "- `/home/u/.cache/letibot/gc/box/s-1798116904262715545/wt/peer-seat-facts/crates/room/src/peer/profile.rs:12`\n";
        let f = facts.measure(&record);
        assert!(f.introduced.is_empty(), "{:?}", f.introduced);
        assert!(f.ask_again().is_none());
    }

    /// A root the conversation printed and a relative path it named under it are one path a
    /// record may write whole. A root it never printed is still new.
    #[test]
    fn a_root_and_a_relative_path_the_conversation_held_join() {
        let items = vec![
            called("p", "bash", r#"{"command":"pwd"}"#),
            TranscriptItem::ToolResult {
                call_id: "p".into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "/work/wt/peer-seat-facts\n".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            },
            called(
                "s",
                "bash",
                r#"{"command":"sed -n 1,20p crates/room/tests/shared_seat.rs"}"#,
            ),
        ];
        let facts = Facts::of(&items);
        assert!(
            facts
                .introduced("- `/work/wt/peer-seat-facts/crates/room/tests/shared_seat.rs`: read")
                .is_empty()
        );
        let from_home = Facts::of(&[called("h", "bash", r#"{"command":"cat ~/notes/a.md"}"#)]);
        assert!(from_home.introduced("read `/home/u/notes/a.md`").is_empty());
        assert_eq!(
            facts.introduced("- `/elsewhere/crates/room/tests/shared_seat.rs`: read"),
            vec!["/elsewhere/crates/room/tests/shared_seat.rs".to_string()]
        );
    }

    #[test]
    fn identifiers_are_told_from_words() {
        let facts = Facts::default();
        let found = facts.introduced(
            "see https://example.com/a/b and/or `deadbeef` 1234567 j7 s-123456 ik/x \
             /etc/hosts: (cc08f09). /v1/x ~/notes/a.md",
        );
        assert_eq!(
            found,
            vec!["j7", "s-123456", "ik/x", "/etc/hosts", "cc08f09", "/v1/x"]
        );
    }

    /// The tokens a text names, in order and once each, with the same trimming the record gate
    /// applies: prose, a URL and a bare number are not identifiers.
    #[test]
    fn a_texts_identifiers_are_the_ones_the_gate_reads() {
        let text = "read `/etc/hosts` and ik/feature (pk/abc) then `/etc/hosts` again, \
                    j7 and s-123456 and 1234567 and https://example.com/a/b and cc08f09.";
        assert_eq!(
            identifiers(text),
            vec![
                "/etc/hosts",
                "ik/feature",
                "pk/abc",
                "j7",
                "s-123456",
                "cc08f09"
            ]
        );
        assert!(identifiers("nothing to see here, 42 words").is_empty());
    }
}
