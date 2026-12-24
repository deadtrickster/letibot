//! The file changes a chat card draws, from the excerpt a tool row carries.
//!
//! The TUI draws an edit from the row's `edits` (both sides of the change, bounded to what differs
//! plus three lines of context) and re-diffs them with `rano::diff` at three lines of context, so
//! the hunks are the file's own. This does the same with the same crate on the same excerpt: the
//! two heads cut hunks at the same places and number their gutters from the same lines, which is
//! what makes a card in a browser and a card on the screen say the same thing about one change.
//!
//! Two shapes leave here. A tool fence carries `edits`: one entry per file the call changed, with
//! the totals of the WHOLE change and the hunks as far as the budget reaches. A turn that changed
//! files ends with one `letibot-files` fence: each file once, with the counts the cards showed.
//! The bounds are size, not meaning — a file whose hunks were dropped is still listed, still with
//! its counts, and says `truncated: true`.

use std::collections::HashMap;

use letibot_transcript::ToolEditExcerpt;
use letibot_wire::contract::{Described, DiffLine, FileChange, FileDiff, Files, Hunk};
use rano::diff::{Op, Row, diff_lines, hunks};
use serde_json::Value;

/// Lines of unchanged text either side of a change: the `diff -u` convention, and the number the
/// TUI re-diffs its excerpt with (`crates/tui/src/ui/transcript/call.rs`), so both heads agree on
/// where a hunk starts and ends.
const CONTEXT: usize = 3;

/// How many files of ONE call carry hunks. A command that rewrites forty files is one card with
/// eight diffs and thirty-two rows of counts, not forty screens of diff.
pub const MAX_FILES_WITH_HUNKS: usize = 8;

/// How many diff lines one file's card gets, whole hunks at a time.
pub const MAX_HUNK_LINES: usize = 120;

/// A single line's text, cut at this many characters with `…`. A minified bundle is one line, and
/// one line of it is enough for a card to say what changed.
pub const MAX_LINE_CHARS: usize = 400;

/// What one tool fence spends on all its diffs together, in characters of line text. The fence is
/// part of the assistant's message and is stored and resent with it, so this is the same kind of
/// bound as [`super::TOOL_OUTPUT_LIMIT`].
pub const MAX_DIFF_CHARS: usize = 20_000;

/// What one tool fence may spend on diffs. `files` counts the files whose HUNKS travel; every file
/// the call changed is still listed with its counts, because counts cost nothing and a card that
/// drops a file silently says the change was smaller than it was.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub files: usize,
    pub chars: usize,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            files: MAX_FILES_WITH_HUNKS,
            chars: MAX_DIFF_CHARS,
        }
    }
}

/// The `edits` array of one tool fence: every file the call changed, with the totals of the whole
/// change and hunks as far as `budget` reaches. A call that changed no file has an empty array, and
/// the fence leaves the key out rather than assert nothing.
pub fn file_diffs(edits: &[ToolEditExcerpt], budget: &mut Budget) -> Vec<Value> {
    edits.iter().map(|e| one_file(e, budget)).collect()
}

/// One file: `path`, `created`, `added`, `removed`, `truncated`, `hunks`, and `note` when the call
/// did not apply and the sides are a proposal rather than a change.
fn one_file(e: &ToolEditExcerpt, budget: &mut Budget) -> Value {
    // Sanitised before the diff, not after it: the two sides compared are the two the card draws.
    // The same call the TUI's edit card makes, so one file's two heads read the same text.
    let before = letibot_transcript::sanitize::without_control_lines(&e.before);
    let after = letibot_transcript::sanitize::without_control_lines(&e.after);
    let bs: Vec<&str> = before.lines().collect();
    let as_: Vec<&str> = after.lines().collect();
    let diff = diff_lines(&bs, &as_);

    // The totals are the whole change's, taken off the edit script before any hunk is cut, so a
    // truncated card still says how big the change was. They are the excerpt's totals: when the
    // tool itself cut the excerpt (`e.truncated`) the row carries no more than this, and the same
    // flag tells the card so.
    let mut added = 0usize;
    let mut removed = 0usize;
    for op in &diff.ops {
        match op {
            Op::Insert { .. } => added += 1,
            Op::Delete { .. } => removed += 1,
            Op::Equal { .. } => {}
        }
    }

    let all = hunks(&diff, CONTEXT);
    let mut hunks_json: Vec<Hunk> = Vec::new();
    // A file the tool cut is already a partial diff; a hunk this budget drops is another cut on top.
    let mut truncated = e.truncated;
    if !all.is_empty() {
        if budget.files == 0 {
            truncated = true;
        } else {
            budget.files -= 1;
            let mut lines_left = MAX_HUNK_LINES;
            for h in &all {
                if lines_left == 0 || budget.chars == 0 {
                    truncated = true;
                    break;
                }
                let keep = h.rows.len().min(lines_left);
                if keep < h.rows.len() {
                    truncated = true;
                }
                lines_left -= keep;
                let (hunk, cut) = hunk_json(&h.rows[..keep], &bs, &as_, e, &mut budget.chars);
                truncated |= cut;
                hunks_json.push(hunk);
            }
        }
    }

    FileDiff {
        path: e.path.clone(),
        created: e.created,
        added: added as u64,
        removed: removed as u64,
        truncated,
        hunks: hunks_json,
        // The call did not apply: these sides are what it proposed, and the card says so above them.
        note: (!e.note.is_empty()).then(|| e.note.clone()),
    }
    .to_value()
}

/// One hunk as a unified-diff section: `@@` numbers and the lines, each with its own line number
/// on the side it belongs to (`null` on the other, which is what an add and a delete are). The
/// numbers are 1-based file lines, so they match the TUI's gutters and what `read` numbered.
///
/// A hunk cut by the line or character budget keeps whole lines and its header describes the lines
/// it kept: what is drawn is a valid diff of a part of the file, never a header that promises more
/// than arrived.
fn hunk_json(
    rows: &[Row],
    before: &[&str],
    after: &[&str],
    e: &ToolEditExcerpt,
    chars_left: &mut usize,
) -> (Hunk, bool) {
    let mut lines: Vec<DiffLine> = Vec::with_capacity(rows.len());
    let mut cut = false;
    let mut old_lines = 0usize;
    let mut new_lines = 0usize;
    // The first line each side contributes: within a hunk a side's own numbers only climb.
    let mut old_at: Option<usize> = None;
    let mut new_at: Option<usize> = None;
    for row in rows {
        if *chars_left == 0 {
            cut = true;
            break;
        }
        // A line shows the old text where it has one and the new text where it has one; a context
        // line's two sides are the same text by definition.
        let (op, old, new, raw) = match *row {
            Row::Context { a, b } => {
                old_lines += 1;
                new_lines += 1;
                old_at.get_or_insert(a);
                new_at.get_or_insert(b);
                (
                    "context",
                    Some(e.before_start + a),
                    Some(e.after_start + b),
                    before.get(a).copied().unwrap_or_default(),
                )
            }
            Row::Removed { a } => {
                old_lines += 1;
                old_at.get_or_insert(a);
                (
                    "del",
                    Some(e.before_start + a),
                    None,
                    before.get(a).copied().unwrap_or_default(),
                )
            }
            Row::Added { b } => {
                new_lines += 1;
                new_at.get_or_insert(b);
                (
                    "add",
                    None,
                    Some(e.after_start + b),
                    after.get(b).copied().unwrap_or_default(),
                )
            }
        };
        let (text, line_cut) = fit(raw, chars_left);
        cut |= line_cut;
        lines.push(DiffLine {
            op,
            old: old.map(|n| n as u64),
            new: new.map(|n| n as u64),
            text,
        });
    }
    (
        Hunk {
            // `0` is the `diff -u` spelling of "this side has no lines here": a created file's
            // old side, and nothing else reaches zero.
            old_start: old_at.map(|a| e.before_start + a).unwrap_or(0) as u64,
            old_lines: old_lines as u64,
            new_start: new_at.map(|b| e.after_start + b).unwrap_or(0) as u64,
            new_lines: new_lines as u64,
            lines,
        },
        cut,
    )
}

/// The line's text as far as the budget and [`MAX_LINE_CHARS`] reach, and whether it was cut.
fn fit(text: &str, chars_left: &mut usize) -> (String, bool) {
    let take = MAX_LINE_CHARS.min(*chars_left);
    let count = text.chars().count();
    if count <= take {
        *chars_left -= count;
        return (text.to_string(), false);
    }
    *chars_left -= take;
    let mut cut: String = text.chars().take(take).collect();
    cut.push('…');
    (cut, true)
}

/// The files a turn changed, each once, in the order the turn first changed one.
#[derive(Default)]
pub struct TurnFiles {
    order: Vec<String>,
    /// added, removed, created — summed over the calls that touched the file.
    by_path: HashMap<String, (u64, u64, bool)>,
}

impl TurnFiles {
    /// Add one tool fence's contracts. Taking the contracts rather than the excerpts is on purpose:
    /// the counts the card showed are the counts the summary keeps, so the two cannot disagree.
    /// A file two calls changed keeps one row with the two changes added up — the turn's own net
    /// would need the file, and the card above already says what each call did.
    pub fn add(&mut self, contracts: &[Value]) {
        for f in contracts {
            let Some(path) = f["path"].as_str() else {
                continue;
            };
            let added = f["added"].as_u64().unwrap_or(0);
            let removed = f["removed"].as_u64().unwrap_or(0);
            let created = f["created"].as_bool().unwrap_or(false);
            match self.by_path.get_mut(path) {
                Some((a, r, c)) => {
                    *a += added;
                    *r += removed;
                    *c |= created;
                }
                None => {
                    self.order.push(path.to_string());
                    self.by_path
                        .insert(path.to_string(), (added, removed, created));
                }
            }
        }
    }

    /// The `letibot-files` contract, or `None` when the turn changed nothing: an empty card is not
    /// a fact.
    pub fn contract(&self) -> Option<Value> {
        if self.order.is_empty() {
            return None;
        }
        let files: Vec<FileChange> = self
            .order
            .iter()
            .map(|path| {
                let (added, removed, created) = self.by_path[path];
                FileChange {
                    path: path.clone(),
                    added,
                    removed,
                    created,
                }
            })
            .collect();
        Some(
            Files {
                version: super::FILES_FENCE_VERSION,
                files,
            }
            .to_value(),
        )
    }
}

/// How many files the markdown fallback names before it says how many more there were.
const FALLBACK_FILES: usize = 8;

/// The turn's summary as one fence plus the fallback a client that does not parse it reads.
pub fn files_block(files: &Value) -> String {
    letibot_wire::fence::block(super::FILES_FENCE, &files.to_string(), &files_line(files))
}

/// The same fact in prose: ``Files changed: `a.rs` (+3 -1), `b.rs` (+0 -12)``.
fn files_line(files: &Value) -> String {
    let rows: Vec<&Value> = files["files"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let named: Vec<String> = rows
        .iter()
        .take(FALLBACK_FILES)
        .map(|f| {
            format!(
                "`{}` (+{} -{})",
                f["path"].as_str().unwrap_or_default(),
                f["added"].as_u64().unwrap_or(0),
                f["removed"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    let rest = rows.len().saturating_sub(FALLBACK_FILES);
    let tail = if rest == 0 {
        String::new()
    } else if rest == 1 {
        " and 1 more".to_string()
    } else {
        format!(" and {rest} more")
    };
    format!("Files changed: {}{tail}", named.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An excerpt as the tool writes it: the whole file when it fits, so the line numbers are the
    /// file's own.
    fn excerpt(path: &str, before: &str, after: &str, created: bool) -> ToolEditExcerpt {
        let before_lines = before.lines().count();
        let after_lines = after.lines().count();
        ToolEditExcerpt {
            path: path.into(),
            created,
            before_start: 1,
            after_start: 1,
            before_lines,
            after_lines,
            truncated: false,
            before: before.into(),
            after: after.into(),
            note: String::new(),
        }
    }

    fn one(e: &ToolEditExcerpt) -> Value {
        let mut budget = Budget::default();
        super::one_file(e, &mut budget)
    }

    /// A changed line is one removal and one addition, each with the line number it has on its own
    /// side, and the unchanged neighbours ride as context — the hunks `diff -u` would print.
    #[test]
    fn an_edit_becomes_hunks_with_the_files_own_line_numbers() {
        let v = one(&excerpt(
            "src/lib.rs",
            "one\ntwo\nthree\n",
            "one\nTWO\nthree\n",
            false,
        ));
        assert_eq!(v["path"], "src/lib.rs");
        assert_eq!(v["created"], false);
        assert_eq!(v["added"], 1);
        assert_eq!(v["removed"], 1);
        assert_eq!(v["truncated"], false);
        assert!(v.get("note").is_none(), "an applied edit has no note: {v}");
        let hunks = v["hunks"].as_array().expect("hunks");
        assert_eq!(hunks.len(), 1, "{v}");
        let h = &hunks[0];
        assert_eq!(h["old_start"], 1, "{h}");
        assert_eq!(h["old_lines"], 3, "{h}");
        assert_eq!(h["new_start"], 1, "{h}");
        assert_eq!(h["new_lines"], 3, "{h}");
        let lines: Vec<(&str, Value, Value, &str)> = h["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                (
                    l["op"].as_str().unwrap(),
                    l["old"].clone(),
                    l["new"].clone(),
                    l["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            lines,
            vec![
                ("context", json!(1), json!(1), "one"),
                ("del", json!(2), Value::Null, "two"),
                ("add", Value::Null, json!(2), "TWO"),
                ("context", json!(3), json!(3), "three"),
            ],
            "{h}"
        );
    }

    /// A window that starts mid-file numbers from where the window starts, because the excerpt
    /// says where it starts: a card's gutter and `read`'s gutter agree.
    #[test]
    fn a_window_in_the_middle_of_a_file_numbers_from_its_own_start() {
        let mut e = excerpt("f.rs", "a\nb\nc\n", "a\nB\nc\n", false);
        e.before_start = 41;
        e.after_start = 41;
        let v = one(&e);
        let h = &v["hunks"][0];
        assert_eq!(h["old_start"], 41, "{h}");
        assert_eq!(h["new_start"], 41, "{h}");
        assert_eq!(h["lines"][0]["old"], 41, "{h}");
        assert_eq!(h["lines"][1]["old"], 42, "{h}");
        assert_eq!(h["lines"][2]["new"], 42, "{h}");
    }

    /// A created file has no old side at all: every line is an addition and the hunk header says
    /// `-0,0`, the way `diff -u /dev/null f` does.
    #[test]
    fn a_new_file_is_every_line_added_and_has_no_old_side() {
        let v = one(&excerpt("new.rs", "", "fn a() {}\nfn b() {}\n", true));
        assert_eq!(v["created"], true);
        assert_eq!(v["added"], 2);
        assert_eq!(v["removed"], 0);
        let h = &v["hunks"][0];
        assert_eq!(h["old_start"], 0, "{h}");
        assert_eq!(h["old_lines"], 0, "{h}");
        assert_eq!(h["new_start"], 1, "{h}");
        assert_eq!(h["new_lines"], 2, "{h}");
        let ops: Vec<&str> = h["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["op"].as_str().unwrap())
            .collect();
        assert_eq!(ops, vec!["add", "add"], "{h}");
        assert_eq!(h["lines"][0]["old"], Value::Null, "{h}");
        assert_eq!(h["lines"][1]["new"], 2, "{h}");
    }

    /// A delete is the mirror: every line removed, and the new side has none of them.
    #[test]
    fn a_deleted_file_is_every_line_removed() {
        let v = one(&excerpt("gone.rs", "one\ntwo\n", "", false));
        assert_eq!(v["added"], 0);
        assert_eq!(v["removed"], 2);
        let h = &v["hunks"][0];
        assert_eq!(h["old_start"], 1, "{h}");
        assert_eq!(h["old_lines"], 2, "{h}");
        assert_eq!(h["new_start"], 0, "the new side has no lines here: {h}");
        assert_eq!(h["new_lines"], 0, "{h}");
        let ops: Vec<&str> = h["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["op"].as_str().unwrap())
            .collect();
        assert_eq!(ops, vec!["del", "del"], "{h}");
        assert_eq!(h["lines"][1]["new"], Value::Null, "{h}");
    }

    /// The bound is size, not meaning: the hunks stop where the budget stops, the file says it was
    /// cut, and the counts still count the whole change the tool reported.
    #[test]
    fn a_cut_diff_keeps_the_totals_of_the_whole_change() {
        let before = String::new();
        let after: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let v = one(&excerpt("big.rs", &before, &after, true));
        assert_eq!(v["added"], 500, "the total is the whole change");
        assert_eq!(v["truncated"], true);
        let kept: usize = v["hunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["lines"].as_array().unwrap().len())
            .sum();
        assert!(kept > 0 && kept < 500, "{kept} lines kept of 500");
        assert!(kept <= MAX_HUNK_LINES, "one file's own bound: {kept}");
        // Every hunk drawn describes the lines it drew, and they are the first of the file.
        let first = &v["hunks"][0];
        assert_eq!(first["new_start"], 1, "{first}");
        assert_eq!(
            first["new_lines"],
            first["lines"].as_array().unwrap().len(),
            "{first}"
        );
    }

    /// A file the tool itself cut says so even when nothing here is cut: the row carries no more
    /// than the excerpt, and the card must not read it as the whole change.
    #[test]
    fn an_excerpt_the_tool_cut_is_truncated_whatever_the_hunks_look_like() {
        let mut e = excerpt("f.rs", "a\n", "a\nb\n", false);
        e.truncated = true;
        let v = one(&e);
        assert_eq!(v["truncated"], true, "{v}");
        assert_eq!(v["added"], 1);
    }

    /// A line of text is one diff line however long it is; a minified bundle is one line of text.
    #[test]
    fn one_line_is_cut_at_its_own_bound_and_says_so() {
        let e = excerpt("bundle.js", "", &"x".repeat(MAX_LINE_CHARS + 50), true);
        let v = one(&e);
        assert_eq!(v["added"], 1, "the change is one line, cut or not");
        assert_eq!(v["truncated"], true);
        let text = v["hunks"][0]["lines"][0]["text"].as_str().unwrap();
        assert_eq!(
            text.chars().count(),
            MAX_LINE_CHARS + 1,
            "the ellipsis is the cut"
        );
        assert!(text.ends_with('…'));
    }

    /// Past the per-call bound a file is still listed, still with its counts, with no hunks: the
    /// card can say which forty files changed even though it only draws eight diffs.
    #[test]
    fn a_call_that_changed_many_files_lists_them_all_and_diffs_the_first_few() {
        let edits: Vec<ToolEditExcerpt> = (0..MAX_FILES_WITH_HUNKS + 3)
            .map(|i| excerpt(&format!("f{i}.rs"), "a\n", &format!("a\nb{i}\n"), false))
            .collect();
        let mut budget = Budget::default();
        let v = file_diffs(&edits, &mut budget);
        assert_eq!(v.len(), edits.len(), "every changed file is listed");
        for (i, f) in v.iter().enumerate() {
            assert_eq!(f["added"], 1, "{f}");
            if i < MAX_FILES_WITH_HUNKS {
                assert_eq!(f["truncated"], false, "{f}");
                assert!(!f["hunks"].as_array().unwrap().is_empty(), "{f}");
            } else {
                assert_eq!(f["truncated"], true, "its hunks were dropped: {f}");
                assert_eq!(f["hunks"].as_array().unwrap().len(), 0, "{f}");
            }
        }
    }

    /// A call that changed nothing has no edits, so the fence leaves the key out rather than
    /// assert an empty list.
    #[test]
    fn no_change_is_no_edits() {
        let mut budget = Budget::default();
        assert!(file_diffs(&[], &mut budget).is_empty());
    }

    /// The turn's summary is every file once, in the order the turn first changed it, with the
    /// counts added up and the card's `created` kept: a file the turn made and then edited twice
    /// is still a file the turn made.
    #[test]
    fn the_summary_lists_each_file_once_with_the_counts_added_up() {
        let mut files = TurnFiles::default();
        assert!(
            files.contract().is_none(),
            "a turn that changed nothing says nothing"
        );
        let mut budget = Budget::default();
        files.add(&file_diffs(
            &[
                excerpt("a.rs", "x\n", "x\ny\n", false),
                excerpt("b.rs", "", "made\n", true),
            ],
            &mut budget,
        ));
        files.add(&file_diffs(
            &[
                excerpt("a.rs", "y\n", "z\n", false),
                excerpt("c.rs", "p\nq\n", "", false),
            ],
            &mut budget,
        ));
        let v = files.contract().expect("the turn changed files");
        assert_eq!(
            v,
            json!({"version": 1, "files": [
                {"path": "a.rs", "added": 2, "removed": 1, "created": false},
                {"path": "b.rs", "added": 1, "removed": 0, "created": true},
                {"path": "c.rs", "added": 0, "removed": 2, "created": false},
            ]}),
            "{v}"
        );
    }

    /// The fence is the contract, and the markdown after the markers is the same fact for a client
    /// that reads no JSON — the shape the card's parser hides and a plain client sees.
    #[test]
    fn the_files_fence_carries_its_markdown_fallback() {
        let mut files = TurnFiles::default();
        let mut budget = Budget::default();
        files.add(&file_diffs(
            &[
                excerpt("a.rs", "x\n", "x\ny\n", false),
                excerpt("b.rs", "p\nq\n", "", false),
            ],
            &mut budget,
        ));
        let block = files_block(&files.contract().expect("the summary"));
        let body = block
            .lines()
            .nth(1)
            .expect("the fence body is one line of JSON");
        let v: Value = serde_json::from_str(body).expect("the fence body is JSON");
        assert_eq!(v["version"], 1, "{v}");
        assert!(
            block.contains("Files changed: `a.rs` (+1 -0), `b.rs` (+0 -2)"),
            "{block}"
        );
        assert!(block.contains(super::super::FALLBACK_START), "{block}");
    }

    /// A control character in a line would move a cursor in a terminal and reads as garbage in a
    /// card, so the tree's sanitiser takes it out of the text before the two sides are compared -
    /// the same call the TUI's card makes, which is why the two agree on what the line says.
    #[test]
    fn a_control_character_is_not_part_of_the_text_the_card_draws() {
        let v = one(&excerpt(
            "log.txt",
            "\x1b[31mred\x1b[0m\n",
            "\x1b[32mgreen\x1b[0m\n",
            false,
        ));
        let h = &v["hunks"][0];
        assert_eq!(h["lines"][0]["text"], "red", "{h}");
        assert_eq!(h["lines"][1]["text"], "green", "{h}");
        assert_eq!(v["added"], 1, "{v}");
        assert_eq!(v["removed"], 1, "{v}");
    }

    /// A tab is a control byte, and the tree's rule is that it becomes a space rather than
    /// vanishing: dropping it would reflow the line. The card says the same as the TUI's panel.
    #[test]
    fn a_tab_becomes_a_space_as_it_does_on_the_screen() {
        let v = one(&excerpt("Makefile", "\ta\n", "\tb\n", false));
        let h = &v["hunks"][0];
        assert_eq!(h["lines"][0]["text"], " a", "{h}");
        assert_eq!(h["lines"][1]["text"], " b", "{h}");
    }
}
