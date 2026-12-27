//! Notes on the lines of a branch's diff, sent back to the session as ONE message: `file:line`,
//! the line as the repository holds it, the note - grouped by file. [`message`] is the one writer
//! (`docs/diff-notes.md` §5): head-api's route and the TUI's pane both call it, so every head
//! sends the model the same bytes, and the corpus's `notes` family pins them.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::branch::{self, ReadError};
use crate::contract::BranchDiff;

/// The most notes one message carries.
pub const MAX_NOTES: usize = 200;

/// The most characters one note's text has, after trimming.
pub const MAX_NOTE_CHARS: usize = 2_000;

/// The most characters a note's `file` has.
pub const MAX_PATH_CHARS: usize = 1_024;

/// How much of a quoted line travels: an anchor is a number, and a minified bundle's one line is
/// not something to quote.
pub const QUOTE_CHARS: usize = 200;

/// Which side of the diff a line number is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// A line the branch removed, numbered as it stood at the merge base.
    Old,
    /// A line at the head. The side an absent `side` means.
    #[default]
    New,
}

impl Side {
    /// The word the wire and the message spell it by.
    pub fn word(self) -> &'static str {
        match self {
            Side::Old => "old",
            Side::New => "new",
        }
    }
}

/// One note on one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub file: String,
    /// 1-based, on the side named.
    pub line: u64,
    /// Absent on the wire is [`Side::New`].
    #[serde(default)]
    pub side: Side,
    pub text: String,
}

/// The body of `POST /v1/sessions/{model}/diff/notes`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Batch {
    pub notes: Vec<Note>,
    /// The `head` the diff was read at. When it has moved, nothing is sent.
    #[serde(default)]
    pub head: Option<String>,
}

/// What is wrong with a batch, said before anything is read: which note, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bad {
    Count(usize),
    Path { at: usize },
    Line { at: usize, line: u64 },
    Text { at: usize },
}

impl Bad {
    /// The sentence a route answers with.
    pub fn sentence(&self) -> String {
        match self {
            Bad::Count(n) => {
                format!("the batch holds {n} notes; the most one message carries is {MAX_NOTES}")
            }
            Bad::Path { at } => {
                format!(
                    "note {}: `file` is empty or over {MAX_PATH_CHARS} characters",
                    at + 1
                )
            }
            Bad::Line { at, line } => format!(
                "note {}: `line` is {line}, and a line is numbered from 1",
                at + 1
            ),
            Bad::Text { at } => format!(
                "note {}: `text` is empty or over {MAX_NOTE_CHARS} characters",
                at + 1
            ),
        }
    }
}

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence())
    }
}

/// Whether the batch may be sent at all, before anything is read from the repository.
pub fn check(notes: &[Note]) -> Result<(), Bad> {
    if notes.is_empty() || notes.len() > MAX_NOTES {
        return Err(Bad::Count(notes.len()));
    }
    for (at, n) in notes.iter().enumerate() {
        if n.file.trim().is_empty() || n.file.chars().count() > MAX_PATH_CHARS {
            return Err(Bad::Path { at });
        }
        if n.line == 0 {
            return Err(Bad::Line { at, line: n.line });
        }
        if n.text.trim().is_empty() || n.text.chars().count() > MAX_NOTE_CHARS {
            return Err(Bad::Text { at });
        }
    }
    Ok(())
}

/// What a message is written about: the branch's facts, as [`branch::read`] named them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub branch: String,
    pub base: String,
    pub merge_base: String,
    pub head: String,
}

/// A note with its line quoted from the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quoted {
    pub note: Note,
    /// The line, as the revision holds it, cut at [`QUOTE_CHARS`].
    pub quote: String,
}

/// Why no message was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    Read(ReadError),
    Bad(Bad),
    /// `HEAD` is not the head the notes were read at.
    HeadMoved {
        from: String,
        to: String,
    },
    /// The note names a line the file does not have on that side.
    NoLine {
        file: String,
        line: u64,
        side: Side,
    },
}

impl NoteError {
    /// The sentence a route answers with.
    pub fn sentence(&self) -> String {
        match self {
            NoteError::Read(e) => e.to_string(),
            NoteError::Bad(b) => b.to_string(),
            NoteError::HeadMoved { from, to } => format!(
                "the branch moved from {} to {} since the diff was read: fetch it again and place \
                 the notes anew. Nothing was sent",
                short(from),
                short(to)
            ),
            NoteError::NoLine { file, line, side } => format!(
                "`{file}:{line}` has no line {line} on its {} side. Nothing was sent",
                side.word()
            ),
        }
    }
}

impl From<ReadError> for NoteError {
    fn from(e: ReadError) -> NoteError {
        NoteError::Read(e)
    }
}

impl From<Bad> for NoteError {
    fn from(b: Bad) -> NoteError {
        NoteError::Bad(b)
    }
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence())
    }
}

/// The first eight of a sha, as the message spells one.
fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// `1 note`, `2 notes`.
fn counted(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// The notes, written as the model reads them: grouped by file, each under its `file:line`.
pub fn render(facts: &Facts, quoted: &[Quoted]) -> String {
    let files = quoted
        .iter()
        .map(|q| &q.note.file)
        .collect::<HashSet<_>>()
        .len();
    let mut lines = vec![
        format!(
            "Notes on the diff of `{}` against {} — {} in {}, at {} (merge base {}).",
            facts.branch,
            facts.base,
            counted(quoted.len(), "note"),
            counted(files, "file"),
            short(&facts.head),
            short(&facts.merge_base)
        ),
        "`new` quotes the line at the head; `old` a line the branch removed. Each note stands \
         under the line it is about."
            .to_string(),
        String::new(),
    ];
    let mut last: Option<&str> = None;
    for q in quoted {
        if last.is_some_and(|file| file != q.note.file) {
            lines.push(String::new());
        }
        last = Some(q.note.file.as_str());
        lines.push(format!(
            "{}:{} ({})",
            q.note.file,
            q.note.line,
            q.note.side.word()
        ));
        lines.push(format!("    {}", branch::cut(&q.quote, QUOTE_CHARS)));
        for text in q.note.text.lines() {
            lines.push(format!("  {text}"));
        }
    }
    lines.join("\n")
}

/// The one message: the batch checked, the head unchanged since `diff` was read, every line
/// quoted from the repository at its revision, and the notes written in [`render`]'s order - by
/// file, then `old` before `new`, then by line.
pub fn message(dir: &Path, diff: &BranchDiff, notes: &[Note]) -> Result<String, NoteError> {
    check(notes)?;
    let now = branch::head_of(dir)?;
    if now != diff.head {
        return Err(NoteError::HeadMoved {
            from: diff.head.clone(),
            to: now,
        });
    }
    let mut sorted: Vec<&Note> = notes.iter().collect();
    sorted.sort_by(|a, b| (&a.file, a.side, a.line).cmp(&(&b.file, b.side, b.line)));
    let mut quoted: Vec<Quoted> = Vec::new();
    // Consecutive notes share a file and a side, so its lines are read once.
    let mut held: Option<(String, Side, Vec<String>)> = None;
    for n in sorted {
        if held
            .as_ref()
            .is_none_or(|(file, side, _)| file != &n.file || *side != n.side)
        {
            let rev = match n.side {
                Side::Old => diff.merge_base.as_str(),
                Side::New => diff.head.as_str(),
            };
            // A file that revision does not hold has no line on that side: the same refusal.
            let text = branch::show(dir, rev, &n.file).unwrap_or_default();
            held = Some((
                n.file.clone(),
                n.side,
                text.lines().map(|l| branch::cut(l, QUOTE_CHARS)).collect(),
            ));
        }
        let (_, _, file) = held.as_ref().expect("filled above");
        let line = usize::try_from(n.line)
            .ok()
            .and_then(|l| l.checked_sub(1))
            .and_then(|i| file.get(i));
        let Some(line) = line else {
            return Err(NoteError::NoLine {
                file: n.file.clone(),
                line: n.line,
                side: n.side,
            });
        };
        quoted.push(Quoted {
            note: Note {
                file: n.file.clone(),
                line: n.line,
                side: n.side,
                text: n.text.trim().to_string(),
            },
            quote: line.clone(),
        });
    }
    Ok(render(
        &Facts {
            branch: diff.branch.clone(),
            base: diff.base.clone(),
            merge_base: diff.merge_base.clone(),
            head: diff.head.clone(),
        },
        &quoted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::branch::{self, fixture};

    fn note(file: &str, line: u64, side: Side, text: &str) -> Note {
        Note {
            file: file.into(),
            line,
            side,
            text: text.into(),
        }
    }

    /// A batch is bounded, and a bad note is named by its place before anything is read.
    #[test]
    fn a_batch_is_bounded_and_each_bad_note_names_itself() {
        let many: Vec<Note> = (0..=MAX_NOTES)
            .map(|_| note("a.rs", 1, Side::New, "t"))
            .collect();
        assert_eq!(check(&many), Err(Bad::Count(MAX_NOTES + 1)));
        assert_eq!(check(&[]), Err(Bad::Count(0)));
        assert_eq!(
            check(&[note("a.rs", 0, Side::New, "t")]),
            Err(Bad::Line { at: 0, line: 0 })
        );
        assert_eq!(
            check(&[note("a.rs", 1, Side::New, "t"), note("", 1, Side::New, "t")]),
            Err(Bad::Path { at: 1 })
        );
        assert_eq!(
            check(&[note("a.rs", 1, Side::New, "  \n")]),
            Err(Bad::Text { at: 0 })
        );
        assert!(check(&[note("a.rs", 1, Side::New, "t")]).is_ok());
        let said = Bad::Line { at: 2, line: 0 }.sentence();
        assert!(said.starts_with("note 3: `line` is 0"), "{said}");
    }

    /// On the wire an absent `side` is `new`, and a side that is neither is refused by name.
    #[test]
    fn an_absent_side_is_new_and_an_unknown_one_is_refused() {
        let batch: Batch =
            serde_json::from_str(r#"{"notes":[{"file":"a.rs","line":3,"text":"t"}]}"#)
                .expect("parses");
        assert_eq!(
            batch,
            Batch {
                notes: vec![note("a.rs", 3, Side::New, "t")],
                head: None
            }
        );
        assert_eq!(serde_json::to_string(&Side::Old).unwrap(), "\"old\"");
        let bad = serde_json::from_str::<Batch>(
            r#"{"notes":[{"file":"a.rs","line":3,"side":"both","text":"t"}]}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(
            bad.contains("both") && bad.contains("old") && bad.contains("new"),
            "{bad}"
        );
        let moved: Batch = serde_json::from_str(
            r#"{"notes":[{"file":"a.rs","line":3,"side":"old","text":"t"}],"head":"abc"}"#,
        )
        .expect("parses");
        assert_eq!(
            (moved.head.as_deref(), moved.notes[0].side),
            (Some("abc"), Side::Old)
        );
    }

    /// The line a note quotes is the repository's, read at the note's revision: new lines at the
    /// head, old ones at the merge base. A line that is not there names itself and nothing is sent.
    #[test]
    fn a_note_quotes_the_repositorys_line_and_one_that_is_not_there_is_named() {
        let repo = fixture::branched("notes-quote");
        let diff = branch::read(repo.dir()).expect("the branch reads");
        let head = fixture::git(repo.dir(), &["rev-parse", "HEAD"]);
        let base = fixture::git(repo.dir(), &["rev-parse", "origin/main"]);
        let notes = [
            note("a.txt", 8, Side::New, "keep an eye on this one"),
            note("a.txt", 18, Side::Old, "why did this go"),
        ];
        let said = message(repo.dir(), &diff, &notes).expect("the message");
        assert_eq!(
            said,
            format!(
                "Notes on the diff of `topic` against origin/main — 2 notes in 1 file, at {} (merge base {}).\n\
                 `new` quotes the line at the head; `old` a line the branch removed. Each note stands under the line it is about.\n\
                 \n\
                 a.txt:18 (old)\n    l18\n  why did this go\n\
                 a.txt:8 (new)\n    l07 and a half\n  keep an eye on this one",
                &head[..8],
                &base[..8],
            )
        );
        // `new.txt` is one line long, at either revision.
        let err = message(repo.dir(), &diff, &[note("new.txt", 2, Side::New, "t")]).unwrap_err();
        assert_eq!(
            err,
            NoteError::NoLine {
                file: "new.txt".into(),
                line: 2,
                side: Side::New
            }
        );
        assert!(
            err.to_string()
                .starts_with("`new.txt:2` has no line 2 on its new side"),
            "{err}"
        );
        let err = message(repo.dir(), &diff, &[note("new.txt", 1, Side::Old, "t")]).unwrap_err();
        assert_eq!(
            err,
            NoteError::NoLine {
                file: "new.txt".into(),
                line: 1,
                side: Side::Old
            }
        );
    }

    /// A batch is anchored to the head it was read at: once the branch moves, nothing is sent and
    /// the sentence names both commits.
    #[test]
    fn a_moved_head_refuses_the_batch_and_names_both_commits() {
        let repo = fixture::branched("notes-moved");
        let diff = branch::read(repo.dir()).expect("the branch reads");
        fixture::write(
            repo.dir(),
            "late.txt",
            "a commit made since the diff was read\n",
        );
        fixture::commit(repo.dir(), "late");
        let now = fixture::git(repo.dir(), &["rev-parse", "HEAD"]);
        let err = message(repo.dir(), &diff, &[note("a.txt", 8, Side::New, "t")]).unwrap_err();
        assert_eq!(
            err,
            NoteError::HeadMoved {
                from: diff.head.clone(),
                to: now.clone()
            }
        );
        assert!(
            err.to_string()
                .contains(&format!("from {} to {}", &diff.head[..8], &now[..8])),
            "{err}"
        );
        assert!(err.to_string().ends_with("Nothing was sent"), "{err}");
    }

    /// A quoted line is cut at [`QUOTE_CHARS`], and a note's own lines each get their indent.
    #[test]
    fn a_quote_is_cut_and_a_note_keeps_its_lines() {
        let facts = Facts {
            branch: "topic".into(),
            base: "origin/main".into(),
            merge_base: "0".repeat(40),
            head: "1".repeat(40),
        };
        let quoted = [Quoted {
            note: note("a.rs", 1, Side::New, "first\nsecond"),
            quote: format!("{}{}", "x".repeat(QUOTE_CHARS), "y".repeat(50)),
        }];
        assert_eq!(
            render(&facts, &quoted),
            format!(
                "Notes on the diff of `topic` against origin/main — 1 note in 1 file, at 11111111 (merge base 00000000).\n\
                 `new` quotes the line at the head; `old` a line the branch removed. Each note stands under the line it is about.\n\
                 \n\
                 a.rs:1 (new)\n    {}…\n  first\n  second",
                "x".repeat(QUOTE_CHARS),
            )
        );
    }
}
