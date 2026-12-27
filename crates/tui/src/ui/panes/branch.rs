//! The `/branch` pane, drawn: the branch against its base, a row per file and per diff line, with
//! the person's notes under their lines. See `app::branch`.

use crate::app::*;
use crate::ui::render::{text_rows, wrap};
use letibot_wire::contract::DiffLine;
use letibot_wire::diffnotes::{Note, Side};
use rano::agent::pane::{self, PaneLines};
use rano::agent::text::clean_line;
use rano::render::{Line, Span};
use rano::style::Role;

/// The mark a note's row carries, in the register the operator's own words draw in.
const NOTE_MARK: &str = "✎";

impl App {
    /// The pane's rows, and the record of where each stop landed - which is what the arrows scroll
    /// by and a click reads, never arithmetic over the diff.
    pub(crate) fn branch_lines(&mut self, w: usize) -> Vec<String> {
        let mut out = PaneLines::new();
        let read = self.branch.read.clone();
        let notes = self.branch.notes.clone();
        let title = match &read {
            Some(Ok(diff)) => format!(
                "branch — {} against {} (merge base {}) · {} · +{} −{} in {}",
                diff.branch,
                diff.base,
                short(&diff.merge_base),
                counted(diff.commits, "commit"),
                diff.added,
                diff.removed,
                counted(diff.files.len() as u64, "file")
            ),
            _ => "branch".to_string(),
        };
        out.push(pane::title(title));
        out.blank();
        // The stops are the state's, not the frame's: a key pressed before the first paint walks
        // the same list this draws (`App::branch_stops`).
        let mut at = 0usize;
        match &read {
            None => out.push(pane::faint("    reading the branch's diff…")),
            Some(Err(why)) => out.push(pane::faint(format!("    {why}"))),
            Some(Ok(diff)) => {
                // Both gutters as wide as the widest line number, so the text column stands still.
                let widest = diff
                    .files
                    .iter()
                    .flat_map(|f| f.hunks.iter())
                    .flat_map(|h| h.lines.iter())
                    .filter_map(|l| l.old.or(l.new))
                    .max()
                    .map_or(2, digits);
                for f in &diff.files {
                    let picked = at == self.branch.sel;
                    let facts = format!(" · {} · +{} −{}", f.status, f.added, f.removed);
                    // The row's two columns are the cursor's; the facts stay, the path gives up
                    // its head, not the file's name.
                    let path =
                        keep_name(&f.path, w.saturating_sub(facts.chars().count() + 2).max(1));
                    out.push_stop(picked_row(
                        Line::new(vec![
                            Span::role(path, Role::Strong),
                            Span::role(facts, Role::Faint),
                        ]),
                        picked,
                    ));
                    at += 1;
                    if f.binary {
                        out.push(pane::faint("      a binary file - no lines to read"));
                        continue;
                    }
                    if f.truncated && f.hunks.is_empty() {
                        out.push(pane::faint(format!(
                            "      {} changed lines - over the pane's budget, not shown",
                            f.added + f.removed
                        )));
                        continue;
                    }
                    for h in &f.hunks {
                        out.push(pane::faint(format!(
                            "    @@ -{},{} +{},{} @@",
                            h.old_start, h.old_lines, h.new_start, h.new_lines
                        )));
                        for l in &h.lines {
                            // A removed line is the base's, numbered on the base's side.
                            let side = if l.op == "del" { Side::Old } else { Side::New };
                            let line = l.old.or(l.new).unwrap_or(0);
                            let picked = at == self.branch.sel;
                            out.push_stop(picked_row(line_row(l, widest), picked));
                            at += 1;
                            for n in &notes {
                                if n.file == f.path && n.side == side && n.line == line {
                                    let (first, rest) = note_rows(n, widest, w);
                                    let picked = at == self.branch.sel;
                                    out.push_stop(picked_row(first, picked));
                                    at += 1;
                                    for row in rest {
                                        out.push(row);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        out.blank();
        let count = notes.len();
        let foot = match &self.branch.marked {
            Some(m) => {
                // The name and the line number stay; the head of the path is what goes.
                let line = m.line.to_string();
                let budget = w.saturating_sub("note for ".len() + line.len() + 1).max(1);
                format!(
                    "note for {}:{} - type it, enter adds it, esc drops it · {} to hand over",
                    keep_name(&m.file, budget),
                    line,
                    counted(count as u64, "note")
                )
            }
            None if count == 0 => {
                "no notes yet - c on a line marks it, the note you type and enter add it"
                    .to_string()
            }
            None => format!(
                "{} to hand over - s hands them to the session as one message, del on one drops it",
                counted(count as u64, "note")
            ),
        };
        out.push(pane::faint(foot));
        let stops = self.branch_stops();
        debug_assert_eq!(at, stops.len(), "the frame's stops are the state's");
        self.branch.stops = stops;
        self.branch.stop_rows = out.stop_rows.clone();
        text_rows(&out.trimmed(w).lines, self.cfg.palette())
    }
}

/// A path that does not fit keeps its END: `…` where the head went, then the directories that
/// fit and the file's name - a reader needs the name and never the first directories. The cut
/// lands after a `/` when one is there, so no half a directory name is left at the front.
fn keep_name(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max {
        return path.to_string();
    }
    let tail: Vec<char> = path.chars().skip(n - (max - 1)).collect();
    let start = tail.iter().position(|c| *c == '/').map_or(0, |i| i + 1);
    format!("…{}", tail[start..].iter().collect::<String>())
}

/// `1 note`, `2 notes`.
fn counted(n: u64, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// How many digits `n` takes.
fn digits(mut n: u64) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// A stop's row: the cursor's mark before it, and inverse video when it is the one under the cursor
/// - rano's list convention (`pane::picked`).
fn picked_row(line: Line, picked: bool) -> Line {
    let mut line = pane::picked(line, picked);
    line.spans
        .insert(0, Span::raw(format!("{} ", pane::mark(picked))));
    line
}

/// One diff line: the two gutters, the mark, and the text in the register its side gives it.
fn line_row(l: &DiffLine, gutter: usize) -> Line {
    let old = l.old.map(|n| n.to_string()).unwrap_or_default();
    let new = l.new.map(|n| n.to_string()).unwrap_or_default();
    let (mark, mark_role, text_role) = match l.op {
        "add" => ("+", Role::Success, Role::Added),
        "del" => ("-", Role::Failure, Role::Removed),
        _ => (" ", Role::Plain, Role::Plain),
    };
    Line::new(vec![
        Span::raw(format!("{old:>gutter$} {new:>gutter$} ")),
        Span::role(format!("{mark} "), mark_role),
        Span::role(clean_line(&l.text), text_role),
    ])
}

/// A note under its line, its words whole: the first row carries the mark and is the note's stop,
/// the rest are the wrap's continuation rows, indented to the note's text column. The operator's
/// own note is the one row in this pane never cut to the width. Split on newlines first, because
/// `clean_line` turns a newline into a space and the shape the author wrote would be lost.
fn note_rows(n: &Note, gutter: usize, w: usize) -> (Line, Vec<Line>) {
    // The first row: the pane's two-column cursor prefix, the indent, the mark and its space.
    let indent = 2 * gutter + 2;
    // A continuation row has no cursor prefix, so it indents two more to stand under the words.
    let text_col = indent + 4;
    let mut pieces: Vec<String> = Vec::new();
    for l in n.text.split('\n') {
        let rows = wrap(&clean_line(l), w.saturating_sub(text_col).max(1));
        if rows.is_empty() {
            pieces.push(String::new());
        } else {
            pieces.extend(rows);
        }
    }
    let mut pieces = pieces.into_iter();
    let head = Line::new(vec![
        Span::raw(" ".repeat(indent)),
        Span::role(
            format!("{NOTE_MARK} {}", pieces.next().unwrap_or_default()),
            Role::UserAccent,
        ),
    ]);
    let rest = pieces
        .map(|piece| {
            Line::new(vec![
                Span::raw(" ".repeat(text_col)),
                Span::role(piece, Role::UserAccent),
            ])
        })
        .collect();
    (head, rest)
}
