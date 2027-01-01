//! The late tier rides in the first user turn, so the text a conversation was first sent is pinned
//! on its transcript and a reopen speaks those bytes. What moved since - a note, an instruction
//! file, a session line - is said once, in the latest turn. A fork composes the text anew.

use super::*;
use crate::standing_notes::{BOX_NOTE, INSTRUCTION, PROJECT_NOTE};
use std::collections::BTreeMap;

/// How many changed files one row names; `notes list` holds the rest.
const NAMED_FILES: usize = 20;
/// How much of a line that is no longer in force is quoted back.
const OLD_LINE_CHARS: usize = 160;

/// What the late tier was composed from, as far as the model has been told.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Told {
    /// Every standing file by name, with a digest of its text.
    pub(crate) files: BTreeMap<String, String>,
    /// The late tier's lines that come from no file: the seat, the doors, the skills, the paths.
    pub(crate) lines: Vec<String>,
}

/// The pinned text and what was said after it, one JSON column of the transcript's row.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct LatePin {
    pub(crate) text: String,
    pub(crate) told: Told,
}

pub(crate) fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// The row that says how `now` differs from what was `told`, or `None` when nothing does.
fn news(told: &Told, now: &Told) -> Option<String> {
    let mut files: Vec<String> = Vec::new();
    for (key, print) in &now.files {
        let (kind, name) = named(key);
        match told.files.get(key) {
            None => files.push(format!("new {kind}: {name}")),
            Some(old) if old != print => files.push(format!("{kind} changed: {name}")),
            Some(_) => {}
        }
    }
    for key in told.files.keys().filter(|k| !now.files.contains_key(*k)) {
        let (kind, name) = named(key);
        files.push(format!("{kind} removed: {name}"));
    }
    let more = files.len().saturating_sub(NAMED_FILES);
    files.truncate(NAMED_FILES);
    if more > 0 {
        files.push(format!(
            "and {more} more file(s); `notes list` names every note"
        ));
    }
    for line in now.lines.iter().filter(|l| !told.lines.contains(l)) {
        files.push(format!("now: {line}"));
    }
    for line in told.lines.iter().filter(|l| !now.lines.contains(l)) {
        let old: String = line.chars().take(OLD_LINE_CHARS).collect();
        let cut = if old.len() < line.len() { "…" } else { "" };
        files.push(format!("no longer: {old}{cut}"));
    }
    (!files.is_empty()).then(|| {
        format!(
            "[context] Changed since the context at the top of this conversation was written:\n{}",
            files.join("\n")
        )
    })
}

fn named(key: &str) -> (&'static str, &str) {
    if let Some(name) = key.strip_prefix(INSTRUCTION) {
        return ("instruction file", name);
    }
    let name = key
        .strip_prefix(PROJECT_NOTE)
        .or_else(|| key.strip_prefix(BOX_NOTE))
        .unwrap_or(key);
    ("note", name)
}

impl Harness {
    /// Write what this conversation was first sent, and what it was told since, on its transcript.
    pub(crate) fn pin_late(&self) {
        let Some(store) = &self.store else { return };
        let pin = LatePin {
            text: self.late_system.clone(),
            told: self.late_told.clone(),
        };
        let wrote = serde_json::to_string(&pin)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                store
                    .set_late_pin(&self.transcript_id, &json)
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = wrote {
            self.hub.warn(
                "late_unpinned",
                format!(
                    "the context this conversation was first sent could not be stored ({e}); a \
                     restart composes it anew, which re-prefills the conversation if a note moved"
                ),
            );
        }
    }

    /// What moved since the model was last told, as the row to open a turn with, and the state to
    /// keep once that row is in the transcript.
    pub(crate) fn late_news(&self) -> Option<(String, Told)> {
        // Claude Code and Codex read their own notes and are sent no late tier.
        if matches!(
            self.cfg.engine,
            crate::claude_engine::Engine::Claude | crate::claude_engine::Engine::Codex
        ) {
            return None;
        }
        let reader =
            crate::standing_notes::Reader::new(&*self.runtime.backend, &self.cfg.workspace)
                .with_notes(self.cfg.project_notes())
                .with_guidance(open::role_guidance(&self.cfg));
        let mut files = crate::standing_notes::live_prints(
            &reader,
            &self.cfg.global_notes(),
            &self.cfg.box_dirs,
        );
        // An instruction file that cannot be read is a host that did not answer as often as a file
        // that is gone, so its absence is not news.
        for (key, print) in &self.late_told.files {
            if key.starts_with(INSTRUCTION) && !files.contains_key(key) {
                files.insert(key.clone(), print.clone());
            }
        }
        let now = Told {
            files,
            lines: self.late_lines.clone(),
        };
        news(&self.late_told, &now).map(|said| (said, now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(files: &[(&str, &str)], lines: &[&str]) -> Told {
        Told {
            files: files
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            lines: lines.iter().map(|l| l.to_string()).collect(),
        }
    }

    #[test]
    fn nothing_moved_says_nothing() {
        let was = told(&[("project:a.md", "1")], &["one"]);
        assert_eq!(news(&was, &was.clone()), None);
    }

    #[test]
    fn each_change_is_one_line() {
        let was = told(
            &[
                ("project:a.md", "1"),
                ("project:b.md", "1"),
                ("file:AGENTS.md", "1"),
            ],
            &["kept", "scratch is /a"],
        );
        let now = told(
            &[
                ("box:c.md", "1"),
                ("project:b.md", "2"),
                ("file:AGENTS.md", "2"),
            ],
            &["kept", "scratch is /b"],
        );
        let said = news(&was, &now).expect("news");
        let lines: Vec<&str> = said.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "new note: c.md",
                "instruction file changed: AGENTS.md",
                "note changed: b.md",
                "note removed: a.md",
                "now: scratch is /b",
                "no longer: scratch is /a",
            ]
        );
    }

    #[test]
    fn a_burst_of_notes_is_counted_past_the_cap() {
        let keys: Vec<String> = (0..25).map(|i| format!("project:n{i:02}.md")).collect();
        let files: Vec<(&str, &str)> = keys.iter().map(|k| (k.as_str(), "1")).collect();
        let said = news(&told(&[], &[]), &told(&files, &[])).expect("news");
        assert_eq!(said.matches("new note: ").count(), NAMED_FILES);
        assert!(said.contains("and 5 more file(s)"), "{said}");
    }
}
