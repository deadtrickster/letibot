//! `edit`: replace exact text in a file, and answer a miss with what is actually there. The first tool
//! that can change the operator's tree, so the order of its checks is the design:
//! ```text
//!   arguments (clause 2, in the runtime)
//!     → the GATE (clause 4, in the runtime) - refuses with no adjudicator
//!       → the file exists?        no  → the nearest listing, and `write` named
//!         → the backend writable? no  → which of the two gates stopped this
//!           → exactly one match?  no  → what IS there (§8.1 clause 1)
//!             → those lines shown, and current?  no  → the range to read
//!               → apply, atomically
//! ```
//!
//! Every `no` says more than the `yes`: a good miss report beats a model guessing at a file it is about
//! to write. [`crate::files`] holds one fingerprint per shown line; an unseen or moved region is refused.

use serde_json::Value;

use crate::backend::BackendError;
use crate::edit::{Candidate, FileEdit, FileText, changed_span, display_lines, occurrences, probe};
use crate::files::{FileLedger, SpanClass};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

use super::{near_names, nearest_listing, notes, render_listing};

/// How many lines of the file are shown either side of a reported region.
const CONTEXT: usize = 3;

/// How many occurrences an ambiguity report lists before it says how many more. Neither the model's
/// own guess nor a longer string is an answer, so the report lists the line numbers.
const MAX_OCCURRENCES_SHOWN: usize = 10;

pub struct Edit;

impl Tool for Edit {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "edit",
            // Every sentence here is a behaviour in this file, and one that is switched off is
            // not served: a model told a rule that is not running learns the wrong shape.
            "Replace exact text in a file. Give `path`, `old_string` (the text to \
             replace, copied exactly — whitespace, indentation and all) and \
             `new_string`. `old_string` must occur exactly once unless `replace_all` is true; if it \
             occurs more than once the reply lists every line it occurs on. If it is \
             not found, the reply says what is at the nearest matching place instead, \
             and whether the difference is whitespace, indentation or case. The lines \
             an edit replaces must have been shown to this session: by a `read`, a \
             search hit, or this session's own earlier edit. An edit whose lines were \
             never shown, or that changed since they were shown, is refused with the \
             line range to read; a change elsewhere in the file refuses nothing.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File to change, relative to the session root."},
                    "old_string": {"type": "string", "description": "The exact text to replace."},
                    "new_string": {"type": "string", "description": "What to put in its place. Empty deletes the text."},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence instead of requiring exactly one."},
                    "edits": {
                        "type": "array",
                        "description":
                            "Several changes to ONE file, applied in order and all-or-nothing: \
                             if any step does not resolve, nothing is written. Use this instead \
                             of one `edit` per change, and instead of a shell heredoc. Each item \
                             is either a replacement — `old_string` with `new_string`, and \
                             optional `replace_all` — or an insertion: `insert_before` or \
                             `insert_after` naming an anchor that occurs exactly once, with \
                             `new_string` as the text to put there. An insertion does not \
                             repeat the anchor.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_string": {"type": "string"},
                                "insert_before": {"type": "string"},
                                "insert_after": {"type": "string"},
                                "new_string": {"type": "string"},
                                "replace_all": {"type": "boolean"}
                            },
                            "required": ["new_string"]
                        }
                    }
                },
                "required": ["path"]
            }),
            // Declared once, in the schema: `Access::Write` is what the policy keys on and it
            // does not depend on the arguments. An `edit` whose `new_string` equals `old_string`
            // is still a write tool, because the class must be knowable before the arguments are.
            Access::Write,
        )
    }

    /// What this `edit` would change, for the permission card. A step that does not resolve still
    /// answers: its `note` is the sentence this tool would refuse with, and the excerpt carries the
    /// text the call asked to write - the card shows why there is no diff instead of nothing.
    fn preview(
        &self,
        backend: &dyn crate::backend::ExecBackend,
        args: &Value,
    ) -> Option<letibot_transcript::ToolEditExcerpt> {
        crate::edit_preview::preview("edit", args, crate::edit_preview::backend_reader(backend))
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "edit needs a path",
                "call `edit` again with `path`, `old_string` and `new_string`.",
            );
        };
        // Notes are not kept in the tree; see `write`. Before the `edits` dispatch, so a batch
        // cannot slip past it.
        if let Some(refusal) = notes::refuse_a_path_into_the_notes_dir(ctx.backend, path) {
            return refusal;
        }
        // Several changes to one file, in one call: without this, four non-adjacent changes are
        // four round trips and four gate decisions, so a shell heredoc is the cheaper way to say
        // it. A tool that cannot say what somebody means is a tool they route around.
        if args.get("edits").is_some() {
            return batch(ctx, path, args);
        }
        let (Some(old), Some(new)) = (
            args.get("old_string").and_then(|v| v.as_str()),
            args.get("new_string").and_then(|v| v.as_str()),
        ) else {
            return missing_strings(ctx, path, args);
        };
        let replace_all = args
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if old.is_empty() {
            // grok-build's default here is to overwrite the whole file, which is a
            // very large effect for a very small typo. opencode's rewrite refuses.
            // So does this, and it names the tool that does mean that.
            return Invocation::failed(
                "`old_string` is empty",
                "an empty `old_string` does not mean anything for `edit`: there is no \
                 text to replace. To replace a file's whole contents, or to create one, \
                 call `write` with `path` and `content`.",
            );
        }

        // The file, or the miss that answers itself.
        let bytes = match ctx.backend.read(path) {
            Ok(b) => b,
            Err(BackendError::NotFound(_)) => return missing_file(ctx, path),
            Err(BackendError::IsADirectory(_)) => {
                let entries = ctx.backend.list(path).unwrap_or_default();
                return Invocation::failed(
                    format!("`{path}` is a directory"),
                    render_listing(path, &entries, 60),
                )
                .with_note("its listing is below; call `edit` again on one of these files.");
            }
            Err(e @ BackendError::Outside(_)) => {
                return Invocation::failed(
                    e.to_string(),
                    "this session can only change files inside its own root. Give a path \
                     relative to it.",
                );
            }
            Err(e @ BackendError::Fenced(_)) => {
                return Invocation::failed(
                    e.to_string(),
                    "Nothing was changed. What is outside this session's view is the \
                     operator's to grant, in their `leticode.toml`.",
                );
            }
            Err(e) => return Invocation::failed(e.to_string(), String::new()),
        };

        let file = FileText::of(&bytes);
        if file.lossy {
            // Writing back a lossily-decoded file replaces its undecodable bytes with U+FFFD
            // permanently, which is a change nobody asked for hiding inside one somebody did.
            return Invocation::failed(
                format!("`{path}` is not valid UTF-8"),
                "editing it as text would replace its undecodable bytes with U+FFFD \
                 everywhere in the file, which is a change you did not ask for. Nothing \
                 was written.",
            );
        }
        let hits = occurrences(&file.lf, old);
        match (hits.len(), replace_all) {
            (0, _) => no_match(&file, path, old),
            (n, false) if n > 1 => ambiguous(&file, path, old, &hits),
            _ => {
                if old == new {
                    return Invocation::failed(
                        "`old_string` and `new_string` are identical",
                        format!(
                            "`{path}` already has exactly that text at line {}. Nothing was \
                             written.",
                            file.line_of(hits[0])
                        ),
                    );
                }
                // The shown-lines gate, after the match: the match is what locates
                // the region whose showing this asks about, and a miss or an
                // ambiguity answers itself without a second rule firing first.
                if let Some(refusal) = shown_gate(ctx, path, &file, old, &hits) {
                    return refusal;
                }
                apply(ctx, path, &file, old, new, &hits)
            }
        }
    }
}

/// One step of a batch: a replacement, or an insertion at an anchor.
enum Step {
    Replace {
        old: String,
        new: String,
        all: bool,
    },
    /// `before` is `true` for `insert_before`. The anchor is kept; only the new
    /// text is added, so nothing has to repeat it.
    Insert {
        anchor: String,
        new: String,
        before: bool,
    },
}

/// Several edits to one file, applied in order, all or nothing.
/// Each step resolves against the text as the steps before it left it, so a failure names the step's
/// index, and nothing is written until every step has resolved.
fn batch(ctx: &mut InvokeCtx<'_>, path: &str, args: &Value) -> Invocation {
    let Some(list) = args.get("edits").and_then(|v| v.as_array()) else {
        return Invocation::failed(
            "`edits` is not an array",
            "`edits` is a list of steps; each is `old_string`+`new_string`, or \
             `insert_before`/`insert_after`+`new_string`.",
        );
    };
    if list.is_empty() {
        return Invocation::failed(
            "`edits` is empty",
            "give at least one step, or call `edit` with `old_string` and `new_string`.",
        );
    }
    let mut steps: Vec<Step> = Vec::with_capacity(list.len());
    for (i, e) in list.iter().enumerate() {
        let n = i + 1;
        let Some(new) = e.get("new_string").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                format!("step {n} has no `new_string`"),
                "every step needs `new_string`, even an insertion. Nothing was written.",
            );
        };
        let before = e.get("insert_before").and_then(|v| v.as_str());
        let after = e.get("insert_after").and_then(|v| v.as_str());
        let old = e.get("old_string").and_then(|v| v.as_str());
        steps.push(match (old, before, after) {
            (Some(o), None, None) if !o.is_empty() => Step::Replace {
                old: o.to_string(),
                new: new.to_string(),
                all: e
                    .get("replace_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            },
            (None, Some(a), None) if !a.is_empty() => Step::Insert {
                anchor: a.to_string(),
                new: new.to_string(),
                before: true,
            },
            (None, None, Some(a)) if !a.is_empty() => Step::Insert {
                anchor: a.to_string(),
                new: new.to_string(),
                before: false,
            },
            _ => {
                return Invocation::failed(
                    format!("step {n} does not say what to change"),
                    "a step is EITHER `old_string` (non-empty) with `new_string`, OR one \
                     of `insert_before`/`insert_after` (non-empty) with `new_string`. \
                     Naming more than one of them, or none, is ambiguous and nothing \
                     was written.",
                );
            }
        });
    }

    let bytes = match ctx.backend.read(path) {
        Ok(b) => b,
        Err(BackendError::NotFound(_)) => return missing_file(ctx, path),
        Err(e) => return Invocation::failed(e.to_string(), String::new()),
    };
    let file = FileText::of(&bytes);
    if file.lossy {
        return Invocation::failed(
            format!("`{path}` is not valid UTF-8"),
            "editing it as text would replace its undecodable bytes with U+FFFD. \
             Nothing was written.",
        );
    }

    let mut text = file.lf.clone();
    let mut replacements = 0usize;
    let mut first_at: Option<usize> = None;
    let disk_lines = display_lines(&file.lf).len();
    // Which line of the file on disk each line of `text` came from, `0` for text a step of this
    // batch wrote. A refusal must name the disk: the `read offset=` it tells the model to call is
    // aimed at the file, not at this buffer. Line 161 of the text step 1 left is line 160 of the
    // file, and a hint at 161 shows the wrong line.
    let mut disk_of: Vec<usize> = (1..=disk_lines).collect();
    // The shown-lines gate over a batch's steps: each step is checked against the text as the steps
    // before it left it, on a checkout of the ledger that is thrown away unless the whole batch
    // writes, and the ledger is updated once in write_out.
    let mut shown = ctx.files.checkout(path);
    // Every step the shown-lines gate refuses, for the one refusal at the end: a batch's refusal
    // names every uncovered step at once, not only the first (R493, mac1 #4427).
    let mut refused: Vec<RefusedStep> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        let (needle, all) = match step {
            Step::Replace { old, all, .. } => (old.as_str(), *all),
            Step::Insert { anchor, .. } => (anchor.as_str(), false),
        };
        let hits = occurrences(&text, needle);
        match hits.len() {
            0 => {
                // One step names no step: the preview card says the same sentence.
                let (reason, after) = match steps.len() {
                    1 => (format!("`old_string` is not in `{path}`"), String::new()),
                    total => (
                        format!("step {n} of {total} found no match"),
                        format!("after the {i} step(s) before it, `{path}` does not contain it. "),
                    ),
                };
                return Invocation::failed(
                    reason,
                    format!(
                        "{after}Nothing was written.\n\nlooked for:\n{}",
                        excerpt(needle)
                    ),
                );
            }
            k if k > 1 && !all => {
                return Invocation::failed(
                    format!("step {n} of {} matches {k} places", steps.len()),
                    format!(
                        "a step must name one place unless `replace_all` is set. Nothing \
                         was written.\n\nlooked for:\n{}",
                        excerpt(needle)
                    ),
                );
            }
            _ => {}
        }
        {
            let lines_now: Vec<&str> = text.lines().collect();
            let mut uncovered: Option<((usize, usize, usize, usize), SpanClass)> = None;
            for &at in &hits {
                let span = crate::files::hit_span(&text, at, needle.len());
                let class = match shown.as_ref() {
                    Some(s) => s.classify_span(&lines_now, span.0, span.1, span.2, span.3),
                    None => SpanClass::never_span(span.0, span.2),
                };
                if !class.is_covered() {
                    uncovered = Some((span, class));
                    break;
                }
            }
            if let Some((span, class)) = uncovered {
                let long = long_line_column(&lines_now, span, ctx.limits.max_read_line_chars);
                let (first, _, last, _) = span;
                // The refused span may reach into text an earlier step of this batch wrote, which
                // has no line on disk to name: the lines the `read` is for are the ones that do.
                let on_disk: Vec<usize> = (first..=last)
                    .map(|n| disk_of.get(n.wrapping_sub(1)).copied().unwrap_or(0))
                    .filter(|d| *d >= 1)
                    .collect();
                let named = match (on_disk.first(), on_disk.last()) {
                    (Some(a), Some(b)) => (*a, *b),
                    _ => (first, last),
                };
                // The class as the file on disk numbers it: a line an earlier step wrote has no
                // disk line, so it is left out of the naming; if nothing maps, the batch's own
                // numbers stand and there is nothing to disambiguate.
                let mut named_class = SpanClass::default();
                for (dst, src) in [
                    (&mut named_class.never, &class.never),
                    (&mut named_class.moved, &class.moved),
                    (&mut named_class.hit_moved, &class.hit_moved),
                ] {
                    dst.extend(src.iter().filter_map(|&n| {
                        disk_of.get(n.wrapping_sub(1)).copied().filter(|&d| d >= 1)
                    }));
                }
                if named_class.never.is_empty()
                    && named_class.moved.is_empty()
                    && named_class.hit_moved.is_empty()
                {
                    named_class = class.clone();
                }
                refused.push(RefusedStep {
                    step: n,
                    batch: (first, last),
                    named,
                    long,
                    class: named_class,
                });
                // The step still lands in the buffer, so the step after it is checked at its own
                // line numbers; nothing is written unless the batch ends with every step allowed.
            }
        }
        first_at.get_or_insert(hits[0]);
        let mut out = String::with_capacity(text.len() + 64);
        let mut from = 0usize;
        for &at in &hits {
            out.push_str(&text[from..at]);
            match step {
                Step::Replace { new, .. } => out.push_str(new),
                Step::Insert {
                    anchor,
                    new,
                    before,
                } => {
                    if *before {
                        out.push_str(new);
                        out.push_str(anchor);
                    } else {
                        out.push_str(anchor);
                        out.push_str(new);
                    }
                }
            }
            from = at + needle.len();
            replacements += 1;
        }
        out.push_str(&text[from..]);
        // Carry the checkout across this step, so the step after it is asked at
        // its own line numbers; and mark this step's region, which the call
        // authored, so an insertion anchored in it is covered.
        if let Some(s) = shown.as_mut() {
            let step_before = std::mem::replace(&mut text, out);
            let span = changed_span(&step_before, &text);
            let lines_after: Vec<&str> = text.lines().collect();
            s.reseat(&step_before, &text);
            s.mark(
                &lines_after,
                span.first.saturating_sub(CONTEXT).max(1),
                (span.last_after + CONTEXT).min(lines_after.len()),
            );
            reseat_disk_of(&mut disk_of, &span);
        } else {
            text = out;
        }
    }

    if !refused.is_empty() {
        return batch_gate_refusal(ctx.files, path, steps.len(), disk_lines, &refused);
    }

    if text == file.lf {
        return Invocation::failed(
            "the batch changed nothing",
            format!(
                "`{path}` is already exactly what those {} step(s) would make it. \
                     Nothing was written.",
                steps.len()
            ),
        );
    }
    write_out(
        ctx,
        path,
        &file,
        text,
        replacements,
        first_at.unwrap_or(0),
        None,
    )
}

/// A short, bounded quote of what a step looked for, for a failure message.
fn excerpt(needle: &str) -> String {
    let one: String = needle.lines().take(3).collect::<Vec<_>>().join("\n");
    if one.chars().count() > 240 {
        format!("{}…", one.chars().take(240).collect::<String>())
    } else {
        one
    }
}

/// Move `disk_of` across one step, the way `Seen::reseat` moves the shown table: lines above the
/// change keep their disk number, lines below shift with it, and the text the step wrote is `0` —
/// it has no line on disk, so a refusal that reaches it names the lines in the span that do.
fn reseat_disk_of(map: &mut Vec<usize>, span: &crate::edit::ChangedSpan) {
    let mut out = vec![0usize; span.after_lines];
    for old in 1..=span.last_before.min(map.len()) {
        if old < span.first {
            out[old - 1] = map[old - 1];
        }
    }
    let delta = span.last_after as isize - span.last_before as isize;
    for old in (span.last_before + 1)..=span.before_lines {
        let at = (old as isize + delta - 1) as usize;
        if let Some(slot) = out.get_mut(at) {
            *slot = map.get(old - 1).copied().unwrap_or(0);
        }
    }
    *map = out;
}

/// One step of a batch the shown-lines gate refused: its own number, its uncovered lines as the
/// batch numbered them and as the file on disk numbers them, and where each line stands.
struct RefusedStep {
    step: usize,
    batch: (usize, usize),
    named: (usize, usize),
    long: Option<usize>,
    class: SpanClass,
}

/// How many line runs a refusal names before it says "and N more".
const MAX_RUNS_SHOWN: usize = 8;

/// The line runs of one class, as the refusal names them: "2-3", "1-1 and 9-9". A single line is
/// always named with both ends, so "2-2" can never be mistaken for a count.
fn runs(lines: &[usize]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    for &n in lines {
        match run {
            None => run = Some((n, n)),
            Some((a, b)) if n == b + 1 => run = Some((a, n)),
            Some((a, b)) => {
                parts.push(format!("{a}-{b}"));
                run = Some((n, n));
            }
        }
    }
    if let Some((a, b)) = run {
        parts.push(format!("{a}-{b}"));
    }
    if parts.len() <= MAX_RUNS_SHOWN {
        return parts.join(" and ");
    }
    format!(
        "{}, and {} more",
        parts[..MAX_RUNS_SHOWN].join(", "),
        parts.len() - MAX_RUNS_SHOWN
    )
}

/// The refusal's reason: one clause per class of uncovered lines, so a range that mixes shown
/// and never-shown lines says "not been shown" about the latter and nothing about the former
/// (R493, mac1 #4427: "changed since this session was shown them" was said of a line no read
/// had ever shown).
fn class_reasons(class: &SpanClass, path: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !class.never.is_empty() {
        parts.push(format!(
            "this session has not been shown lines {} of `{path}`",
            runs(&class.never)
        ));
    }
    if !class.moved.is_empty() {
        parts.push(format!(
            "lines {} of `{path}` changed since this session was shown them",
            runs(&class.moved)
        ));
    }
    if !class.hit_moved.is_empty() {
        parts.push(format!(
            "lines {} of `{path}` were last shown by a search hit, not by a read",
            runs(&class.hit_moved)
        ));
    }
    parts.join("; ")
}

/// What each class of uncovered lines means, for the payload.
fn class_explains(class: &SpanClass, shown_read: bool) -> String {
    let mut out = String::new();
    if !class.never.is_empty() {
        out.push_str(
            "an edit may only replace lines `read` (or the `grep` tool's hits) has shown this \
             session, so that a write never lands on text the model is remembering rather than \
             reading. Output of `bash` (`cat`, `grep -n`, `sed -n`) does not count. \
             ",
        );
    }
    if !class.moved.is_empty() {
        out.push_str(
            "what was displayed there is no longer what is there, so an edit aimed from what was \
             shown could land in the wrong place. \
             ",
        );
    }
    if !class.hit_moved.is_empty() {
        if shown_read {
            out.push_str(
                "a search answer showed those lines once, and what is there now is not what that \
                 answer showed. \
                 ",
            );
        } else {
            out.push_str(
                "a `grep` answer showed this session those lines once, and what is there now is \
                 not what that answer showed: the session holds no reading of this file, only \
                 hits from it. \
                 ",
            );
        }
    }
    out
}

/// The one `read` that shows a range, spelled as the call: path and all. A hint that named only
/// `offset` and `limit` made the model rebuild the call, and the 4,022 refusals of this kind show
/// that it often rebuilt it wrong - a range aimed at the file it had in mind, not the one named.
fn read_call(path: &str, offset: usize, limit: usize, column: Option<usize>) -> String {
    let col = match column {
        Some(c) => format!(", \"column_offset\": {c}"),
        None => String::new(),
    };
    format!(
        "call `read` with {{\"path\": \"{path}\", \"offset\": {offset}, \"limit\": {limit}{col}}} \
         and edit again"
    )
}

/// The shown-lines gate's refusal for one span: every uncovered line named under its own
/// sentence, then the `read` that shows all of them at once.
fn unshown_refusal(
    files: &FileLedger,
    path: &str,
    long: Option<usize>,
    class: &SpanClass,
    total: usize,
) -> Invocation {
    // The hint aims at every uncovered line, not one class's: one `read` that shows all of them
    // is one the model can take in a single pass.
    let uncovered: Vec<usize> = class
        .never
        .iter()
        .chain(class.moved.iter())
        .chain(class.hit_moved.iter())
        .copied()
        .collect();
    let (hint_first, hint_last) = uncovered
        .iter()
        .fold((usize::MAX, 0usize), |(a, b), &n| (a.min(n), b.max(n)));
    let read = || match long {
        Some(col) => read_call(path, hint_first, 1, Some(col)),
        None => read_call(path, hint_first, hint_last + 1 - hint_first, None),
    };
    // What was read, unless nothing was: the reason already says these lines were not.
    let shown = files.describe(path, total);
    let mut payload = class_explains(class, shown != "none of it");
    if shown != "none of it" {
        payload.push_str(&format!(
            "This session has been shown {shown} of `{path}`. "
        ));
    }
    payload.push_str(&read());
    payload.push_str(". Nothing was written.");
    Invocation::failed(class_reasons(class, path), payload)
}

/// The one refusal for a batch with uncovered steps (R493): every refused step's uncovered lines
/// in one message, each with its own on-disk lines and `read`, instead of the first alone.
fn batch_gate_refusal(
    files: &FileLedger,
    path: &str,
    total: usize,
    disk_lines: usize,
    refused: &[RefusedStep],
) -> Invocation {
    let reason = format!(
        "steps {} of {} replace {}",
        step_list(refused.iter().map(|r| r.step)),
        total,
        batch_why(refused)
    );
    let mut payload = String::from(
        "A batch is all-or-nothing: no step is applied unless every one of them is allowed. \
         Each refused step's lines stand as they are on disk now; `read` each range, then try \
         the batch again.",
    );
    for r in refused {
        let read = match r.long {
            Some(col) => read_call(path, r.named.0, 1, Some(col)),
            None => read_call(path, r.named.0, r.named.1 + 1 - r.named.0, None),
        };
        payload.push_str(&format!(
            "\n\nstep {} of {} is refused: {}. {}",
            r.step,
            total,
            class_reasons(&r.class, path),
            read
        ));
        if r.named != r.batch {
            // The step's own number is not a lie, it is just not the one to act on.
            payload.push_str(&format!(
                " ({}-{} is the numbering inside this batch; {}-{} is the file on disk, which \
                 is what `read` is aimed at)",
                r.batch.0, r.batch.1, r.named.0, r.named.1
            ));
        }
    }
    let shown = files.describe(path, disk_lines);
    if shown != "none of it" {
        payload.push_str(&format!(
            "\n\nThis session has been shown {shown} of `{path}`."
        ));
    }
    payload.push_str("\n\nNothing was written.");
    Invocation::failed(reason, payload)
}

/// "2", "1 and 3", "1, 3, and 5" — the steps one refusal names.
fn step_list(steps: impl Iterator<Item = usize>) -> String {
    let named: Vec<usize> = steps.collect();
    match named.len() {
        0 => String::new(),
        1 => named[0].to_string(),
        2 => format!("{} and {}", named[0], named[1]),
        _ => {
            let rest: Vec<String> = named[..named.len() - 1]
                .iter()
                .map(|n| n.to_string())
                .collect();
            format!("{}, and {}", rest.join(", "), named[named.len() - 1])
        }
    }
}

/// What the refused steps have in common, for the reason's first clause.
fn batch_why(refused: &[RefusedStep]) -> &'static str {
    let any_never = refused.iter().any(|r| !r.class.never.is_empty());
    let any_moved = refused.iter().any(|r| !r.class.moved.is_empty());
    let any_hit = refused.iter().any(|r| !r.class.hit_moved.is_empty());
    match (any_never, any_moved, any_hit) {
        (true, _, _) => "lines this session has not been shown",
        (false, true, _) => "lines that changed since this session was shown them",
        (false, false, true) => "lines whose last showing was a search hit, not a read",
        (false, false, false) => "lines this session has not been shown",
    }
}

/// The single-edit door's ask of the gate: every occurrence's line span,
/// checked against the ledger over the file as it is now.
fn shown_gate(
    ctx: &mut InvokeCtx<'_>,
    path: &str,
    file: &FileText,
    old: &str,
    hits: &[usize],
) -> Option<Invocation> {
    let lines = display_lines(&file.lf);
    let mut uncovered: Option<((usize, usize, usize, usize), SpanClass)> = None;
    for &at in hits {
        let span = crate::files::hit_span(&file.lf, at, old.len());
        let class = ctx.files.classify_span(path, &lines, span);
        if !class.is_covered() {
            uncovered = Some((span, class));
            break;
        }
    }
    let (span, class) = uncovered?;
    let long = long_line_column(&lines, span, ctx.limits.max_read_line_chars);
    Some(unshown_refusal(ctx.files, path, long, &class, lines.len()))
}

/// For a match inside one line longer than `read` shows by default: the character column it
/// starts at, so the refusal can name the `column_offset` read that shows it.
fn long_line_column(
    lines: &[&str],
    (first, first_col, last, _): (usize, usize, usize, usize),
    clip: usize,
) -> Option<usize> {
    let line = lines.get(first.wrapping_sub(1))?;
    // The column is a byte offset into the same text the line came from, and a clip taken at one
    // that is not a char boundary panics.
    let at = crate::edit::floor_boundary(line, first_col);
    (first == last && line.chars().count() > clip).then(|| line[..at].chars().count())
}

/// The write, and everything that has to be true at the moment it happens.
fn apply(
    ctx: &mut InvokeCtx<'_>,
    path: &str,
    file: &FileText,
    old: &str,
    new: &str,
    hits: &[usize],
) -> Invocation {
    // Built whole, in memory, before anything is opened: a tool that wrote as it matched would
    // have a failure mode no atomic backend could rescue, because the damage would already be in
    // the bytes handed to it.
    let mut after = String::with_capacity(file.lf.len() + new.len());
    let mut from = 0usize;
    for &at in hits {
        after.push_str(&file.lf[from..at]);
        after.push_str(new);
        from = at + old.len();
    }
    after.push_str(&file.lf[from..]);

    let extra = if hits.len() > 1 {
        let rest: Vec<String> = hits[1..]
            .iter()
            .map(|h| file.line_of(*h).to_string())
            .collect();
        Some(format!(
            "\nthe other replacement(s) were at line(s) {} of the file as it was\n",
            rest.join(", ")
        ))
    } else {
        None
    };
    write_out(ctx, path, file, after, hits.len(), hits[0], extra)
}

/// The write, the record and the edit card: one place, so a second caller cannot drift from the
/// first. `first_at` is a byte offset into the file as it was, used only to decide which lines to
/// show; `replacements` is how many places the caller changed.
fn write_out(
    ctx: &mut InvokeCtx<'_>,
    path: &str,
    file: &FileText,
    after: String,
    replacements: usize,
    first_at: usize,
    extra: Option<String>,
) -> Invocation {
    let out = file.restore(&after);
    if let Err(e) = ctx.backend.write(path, out.as_bytes()) {
        return write_failed(ctx, path, e);
    }

    // The model may now edit again around this change without re-reading: it
    // was told exactly what the file became there. The table reseats across the
    // change, so shown lines below it keep their standing at their new numbers.
    let span = changed_span(&file.lf, &after);
    let lines: Vec<&str> = display_lines(&after);
    let mark_from = span.first.saturating_sub(CONTEXT).max(1);
    let mark_to = (span.last_after + CONTEXT).min(lines.len());
    ctx.files
        .mark_edit(path, &file.lf, &after, out.as_bytes(), mark_from, mark_to);
    // And who wrote it: an `edit` into a layer directory is a model's write of that layer's
    // bytes, which is what the daemon's provenance sink records.
    ctx.wrote(path, out.as_bytes());

    let shown_from = file.line_of(first_at).saturating_sub(CONTEXT).max(1);
    let shown_to = (span.last_after + CONTEXT).min(lines.len());

    let mut body = format!(
        "{path}: {replacements} replacement(s). {}\n\n",
        span.describe()
    );
    for i in shown_from..=shown_to {
        body.push_str(&format!("{i:>6}| {}\n", lines[i - 1]));
    }
    if let Some(x) = extra {
        body.push_str(&x);
    }

    let mut inv = Invocation::ok(body);
    if file.mixed {
        inv = inv.with_note(format!(
            "`{path}` has mixed line endings; the edited text was written with \\n and \
             the rest of the file was left as it was"
        ));
    }
    inv.edits.push(FileEdit {
        path: path.to_string(),
        before: file.lf.clone(),
        after: after.clone(),
        created: false,
        before_digest: crate::spill::content_hash(file.lf.as_bytes()),
        after_digest: crate::spill::content_hash(after.as_bytes()),
        replacements,
        changed: span,
    });
    inv
}

/// Clause 1's hardest case: the text is not there, so say what is.
fn no_match(file: &FileText, path: &str, old: &str) -> Invocation {
    let candidates = probe(file, old);
    let mut body = String::new();

    if candidates.is_empty() {
        // Nothing even nearly matched. The next most useful fact is where the first line
        // of the search does occur: its longest whitespace-delimited token, against every
        // line of the file.
        let first = old.split('\n').next().unwrap_or(old);
        match anchor_lines(file, first) {
            hits if !hits.is_empty() => {
                body.push_str(&format!(
                    "nothing in `{path}` matches that text, even allowing for \
                     whitespace, indentation or case.\nthe most distinctive part of \
                     your first line does occur, here:\n"
                ));
                for (line, text) in hits.iter().take(MAX_OCCURRENCES_SHOWN) {
                    body.push_str(&format!("{line:>6}| {text}\n"));
                }
                if hits.len() > MAX_OCCURRENCES_SHOWN {
                    body.push_str(&format!(
                        "  … and {} more\n",
                        hits.len() - MAX_OCCURRENCES_SHOWN
                    ));
                }
            }
            _ => {
                body.push_str(&format!(
                    "nothing in `{path}` matches that text, and no part of your first \
                     line occurs anywhere in it either. `{path}` is {} line(s) long; its \
                     first lines are:\n",
                    display_lines(&file.lf).len()
                ));
                for (i, l) in file.lf.lines().take(20).enumerate() {
                    body.push_str(&format!("{:>6}| {l}\n", i + 1));
                }
            }
        }
        body.push_str(
            "\nnothing was written. Call `read` on this path and copy the text you \
             want to change out of what it returns.\n",
        );
        return Invocation::failed(format!("`old_string` is not in `{path}`"), body);
    }

    let relax = candidates[0].relax;
    body.push_str(&format!(
        "`old_string` is not in `{path}` byte for byte. {} place(s) match under a \
         relaxed comparison: {}. To fix it, {}.\n\n",
        candidates.len(),
        relax.headline(),
        relax.advice()
    ));
    for c in candidates.iter().take(MAX_OCCURRENCES_SHOWN) {
        body.push_str(&region(file, c));
        body.push('\n');
    }
    if candidates.len() > MAX_OCCURRENCES_SHOWN {
        body.push_str(&format!(
            "  … and {} more place(s) that match the same way\n",
            candidates.len() - MAX_OCCURRENCES_SHOWN
        ));
    }
    body.push_str(
        "\nnothing was written: a match that is only close is not the text you asked \
         for, and applying it would change bytes you did not name. Copy the text above \
         into `old_string` and call `edit` again.\n",
    );
    Invocation::failed(
        format!(
            "`old_string` is not in `{path}` exactly; at {} place(s), {}",
            candidates.len(),
            relax.differs()
        ),
        body,
    )
}

/// One reported region, with its line numbers and its context.
fn region(file: &FileText, c: &Candidate) -> String {
    let lines: Vec<&str> = display_lines(&file.lf);
    let from = c.first_line.saturating_sub(CONTEXT).max(1);
    let to = (c.last_line + CONTEXT).min(lines.len());
    let mut out = format!(
        "lines {}–{} of {}:\n",
        c.first_line,
        c.last_line,
        display_lines(&file.lf).len()
    );
    for i in from..=to {
        let mark = if i >= c.first_line && i <= c.last_line {
            ">"
        } else {
            " "
        };
        out.push_str(&format!("{mark}{i:>5}| {}\n", lines[i - 1]));
    }
    // The literal text, unnumbered and unmarked, because that is the thing to
    // copy. A model asked to reconstruct a string out of a numbered listing gets
    // the leading spaces wrong, which is how it arrived here.
    out.push_str("the exact text at that place, to copy into `old_string`:\n---8<---\n");
    out.push_str(c.text(file));
    out.push_str("\n--->8---\n");
    out
}

/// More than one occurrence, which is the common real failure.
fn ambiguous(file: &FileText, path: &str, old: &str, hits: &[usize]) -> Invocation {
    let lines: Vec<&str> = display_lines(&file.lf);
    let mut body = format!(
        "`old_string` occurs {} times in `{path}`, so `edit` cannot tell which one you \
         mean. Nothing was written.\n\n",
        hits.len()
    );
    for &at in hits.iter().take(MAX_OCCURRENCES_SHOWN) {
        let line = file.line_of(at);
        let last = file.line_of(at + old.len().saturating_sub(1));
        body.push_str(&format!("at line {line}:\n"));
        let from = line.saturating_sub(2).max(1);
        let to = (last + 2).min(lines.len());
        for i in from..=to {
            let mark = if i >= line && i <= last { ">" } else { " " };
            body.push_str(&format!("{mark}{i:>5}| {}\n", lines[i - 1]));
        }
        body.push('\n');
    }
    if hits.len() > MAX_OCCURRENCES_SHOWN {
        body.push_str(&format!(
            "… and {} more\n\n",
            hits.len() - MAX_OCCURRENCES_SHOWN
        ));
    }
    body.push_str(
        "Either extend `old_string` with enough of the lines above it or below it to \
         pick out one of these — the surrounding lines shown above are the difference \
         between them — or call `edit` again with `replace_all` set to true to change \
         every one.\n",
    );
    Invocation::failed(
        format!("`old_string` occurs {} times in `{path}`", hits.len()),
        body,
    )
}

/// A path that does not exist. The same shape `read` uses, plus the one extra
/// fact this tool has: `write` is the thing that creates a file.
fn missing_file(ctx: &mut InvokeCtx<'_>, path: &str) -> Invocation {
    let (dir, entries) = nearest_listing(ctx.backend, path);
    let near = near_names(path, &entries, 5);
    let mut body = render_listing(&dir, &entries, 40);
    if !near.is_empty() {
        body.push_str(&format!("\nclosest names here: {}\n", near.join(", ")));
    }
    body.push_str(
        "\n`edit` changes a file that exists. To create one, call `write` with `path` \
         and `content`.\n",
    );
    Invocation::failed(format!("no file at `{path}`"), body).with_note("Nothing was written.")
}

/// A write the backend refused. Says which gate stopped it, because a refusal that does not is
/// the refusal that costs an hour.
fn write_failed(ctx: &mut InvokeCtx<'_>, path: &str, e: BackendError) -> Invocation {
    let extra = if !ctx.backend.is_writable() {
        format!(
            "\n\nThis session's backend is read-only ({}): the adjudicator admitted this call \
             and the backend is what refused. Nothing on disk changed.",
            ctx.backend.describe()
        )
    } else {
        "\n\nNothing on disk changed: the write is a temporary file renamed over the \
         target, so a failure leaves the original untouched."
            .to_string()
    };
    Invocation::failed(format!("could not write `{path}`: {e}"), extra)
}

/// `old_string` or `new_string` missing. Salvage cannot invent either, so this
/// says what was received and what the file is, which is the most useful pair.
fn missing_strings(ctx: &mut InvokeCtx<'_>, path: &str, args: &Value) -> Invocation {
    let have: Vec<&str> = args
        .as_object()
        .map(|o| o.keys().map(|k| k.as_str()).collect())
        .unwrap_or_default();
    let exists = ctx.backend.stat(path).is_some();
    Invocation::failed(
        "edit needs both `old_string` and `new_string`",
        format!(
            "the call carried {}. `edit` replaces `old_string` with `new_string` in \
             `path`; neither can be guessed, so nothing was written. `{path}` {}. To \
             replace the whole file, call `write` with `path` and `content`.",
            if have.is_empty() {
                "no arguments".to_string()
            } else {
                format!("only: {}", have.join(", "))
            },
            if exists { "exists" } else { "does not exist" }
        ),
    )
}

/// Lines containing the most distinctive token of `first`: the nearest-match hint. Whole tokens of
/// `old_string`'s first line, longest first, because "it occurs eleven times" is itself the answer
/// sometimes; if no whole token occurs, each is split on non-alphanumeric boundaries and retried.
fn anchor_lines(file: &FileText, first: &str) -> Vec<(usize, String)> {
    let mut tokens: Vec<&str> = first.split_whitespace().filter(|t| t.len() >= 3).collect();
    tokens.sort_by_key(|t| std::cmp::Reverse(t.len()));
    tokens.dedup();

    for token in &tokens {
        let hits = lines_containing(file, token);
        if !hits.is_empty() {
            return hits;
        }
    }

    let mut pieces: Vec<&str> = tokens
        .iter()
        .flat_map(|t| t.split(|c: char| !c.is_alphanumeric()))
        .filter(|p| p.len() >= 4)
        .collect();
    pieces.sort_by_key(|p| std::cmp::Reverse(p.len()));
    pieces.dedup();

    for piece in &pieces {
        let hits = lines_containing(file, piece);
        if !hits.is_empty() {
            return hits;
        }
    }

    Vec::new()
}

fn lines_containing(file: &FileText, token: &str) -> Vec<(usize, String)> {
    file.lf
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains(token))
        .map(|(i, l)| (i + 1, l.chars().take(200).collect::<String>()))
        .collect()
}

/// R493's tests live in their own file, so they can be proven red against this file's
/// pre-fix code.
#[cfg(test)]
mod unshown_wording;

#[cfg(test)]
mod tests {

    /// A refusal must not cost a context window: a stale edit on a large file must not paste it back
    /// to say the file moved. The digest is still recorded, so the retry works, and the excerpt is
    /// bounded, since a fix that only did the second would trade a huge refusal for an endless loop.
    use crate::testing::{deny_all, writable_harness, writable_harness_with_gate};

    #[test]
    fn an_edit_replaces_exactly_and_hands_the_head_both_sides() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"pub fn parse_args","new_string":"pub fn parse_argv"}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        let e = r.edits.first().expect("the head is handed both sides");
        assert!(e.before.contains("parse_args"));
        assert!(e.after.contains("parse_argv"));
        assert!(!e.after.contains("parse_args("));
        assert_eq!(e.replacements, 1);
        assert_eq!(h.read_file("src/lib.rs"), e.after);
    }

    #[test]
    fn an_edit_to_a_region_never_shown_is_refused_with_the_range_to_read() {
        // A region has to be shown to be editable, and the refusal must not be its own read:
        // pasting the file back would clear the flag exactly where being wrong is likeliest.
        let mut h = writable_harness();
        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"pub fn parse_args","new_string":"pub fn parse_argv"}"#,
        );
        assert!(!r.is_grounded());
        let out = r.render();
        assert!(out.contains("not been shown lines 2-2"), "{out}");
        // The hint is the call, path and all: a range with no file is a call to rebuild it.
        assert!(
            out.contains(r#"{"path": "src/lib.rs", "offset": 2, "limit": 1}"#),
            "{out}"
        );
        assert!(out.contains("Nothing was written"), "{out}");
        // The read is asked for once, and nothing shown is the reason's, not a second sentence.
        assert_eq!(out.matches("`read`").count(), 2, "{out}");
        assert!(!out.contains("none of it"), "{out}");
        assert!(h.read_file("src/lib.rs").contains("parse_args"));

        // The refusal marked nothing: the same call again is refused again.
        let again = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"pub fn parse_args","new_string":"pub fn parse_argv"}"#,
        );
        assert!(!again.is_grounded(), "a refusal must not be its own read");

        // And the read it names is what lets the edit land.
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let landed = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"pub fn parse_args","new_string":"pub fn parse_argv"}"#,
        );
        assert!(landed.is_grounded(), "{}", landed.render());
        assert!(h.read_file("src/lib.rs").contains("parse_argv"));
    }

    #[test]
    fn an_edit_to_lines_that_changed_since_they_were_shown_is_refused_until_re_read() {
        // Seen the region, but before it changed.
        let mut h = writable_harness();
        h.call("read", r#"{"path":"README.md"}"#);
        h.write_file("README.md", "somebody else was here\n");
        let r = h.call(
            "edit",
            r#"{"path":"README.md","old_string":"somebody","new_string":"nobody"}"#,
        );
        assert!(!r.is_grounded());
        let out = r.render();
        assert!(
            out.contains("changed since this session was shown them"),
            "{out}"
        );
        assert!(
            out.contains(r#"{"path": "README.md", "offset": 1, "limit": 1}"#),
            "{out}"
        );
        assert_eq!(h.read_file("README.md"), "somebody else was here\n");

        h.call("read", r#"{"path":"README.md"}"#);
        let landed = h.call(
            "edit",
            r#"{"path":"README.md","old_string":"somebody","new_string":"nobody"}"#,
        );
        assert!(landed.is_grounded(), "{}", landed.render());
        assert_eq!(h.read_file("README.md"), "nobody else was here\n");
    }

    /// An unread file whose target is not unambiguous is refused by the match, which is the
    /// check that was always doing the work, and it says more: near misses, anchor lines, line
    /// numbers.
    #[test]
    fn an_unread_file_with_a_bad_target_is_refused_by_the_match() {
        let mut h = writable_harness();
        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"fn nothing_like_this_exists","new_string":"x"}"#,
        );
        assert!(!r.is_grounded());
        let out = r.render();
        assert!(out.contains("matches that text"), "{out}");
        assert!(
            h.read_file("src/lib.rs").contains("parse_args"),
            "untouched"
        );
    }

    /// The case that rules out a whole-file digest: a formatter touching line 900 must not refuse
    /// an edit at line 12. A partial read is the honest fixture, because it leaves lines the
    /// session has no claim on at all.
    #[test]
    fn a_change_elsewhere_in_the_file_refuses_nothing_but_its_own_lines() {
        let mut h = writable_harness();
        let mut body = String::new();
        for i in 1..=900 {
            body.push_str(&format!("line {i} of the file\n"));
        }
        h.write_file("big.rs", &body);
        h.call("read", r#"{"path":"big.rs","offset":1,"limit":50}"#);
        // A formatter rewrites line 900 under the session.
        h.write_file(
            "big.rs",
            &body.replace("line 900 of the file", "line 900, formatted"),
        );

        let r = h.call(
            "edit",
            r#"{"path":"big.rs","old_string":"line 12 of the file","new_string":"line twelve"}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());

        // The other half of the sentence: a line that WAS shown, then changed.
        // Read the whole file, let the formatter rewrite line 900 again, and an
        // edit aimed at the current text of that line is refused for the change.
        h.call("read", r#"{"path":"big.rs","offset":1,"limit":1000}"#);
        h.write_file(
            "big.rs",
            &body.replace("line 900 of the file", "line 900, formatted again"),
        );
        let stale = h.call(
            "edit",
            r#"{"path":"big.rs","old_string":"line 900, formatted again","new_string":"line nine hundred"}"#,
        );
        assert!(!stale.is_grounded());
        assert!(
            stale
                .render()
                .contains("changed since this session was shown them"),
            "{}",
            stale.render()
        );
        assert!(
            stale
                .render()
                .contains(r#"{"path": "big.rs", "offset": 900"#),
            "{}",
            stale.render()
        );
    }

    /// A search hit with its context licenses an edit on the lines it displayed,
    /// and nothing beyond them.
    #[test]
    fn a_grep_hit_licenses_its_line_and_context_and_nothing_else() {
        let mut h = writable_harness();
        let mut body = String::new();
        for i in 1..=40 {
            body.push_str(&format!("filler {i}\n"));
        }
        body.push_str("the needle lives here\n");
        for i in 41..=80 {
            body.push_str(&format!("filler {i}\n"));
        }
        h.write_file("hay.rs", &body);
        let g = h.call(
            "grep",
            r#"{"pattern":"the needle lives","path":"hay.rs","context":2}"#,
        );
        assert!(g.is_grounded(), "{}", g.render());

        // The hit line (41) and its context (39-43) were displayed.
        let on_hit = h.call(
            "edit",
            r#"{"path":"hay.rs","old_string":"the needle lives here","new_string":"the needle moved"}"#,
        );
        assert!(on_hit.is_grounded(), "{}", on_hit.render());
        // Line 20 was never displayed, context or otherwise.
        let beyond = h.call(
            "edit",
            r#"{"path":"hay.rs","old_string":"filler 20","new_string":"filler twenty"}"#,
        );
        assert!(!beyond.is_grounded());
        let out = beyond.render();
        assert!(out.contains("not been shown lines 20-20"), "{out}");
        assert!(
            out.contains(r#"{"path": "hay.rs", "offset": 20, "limit": 1}"#),
            "{out}"
        );
    }

    /// A line whose only showing was a search hit has never been read, so "changed since this
    /// session was shown them" is the wrong sentence: the session never saw these lines, it saw a
    /// hit, and the honest answer is that it has to read the file.
    #[test]
    fn a_line_only_ever_shown_by_a_search_hit_is_worded_as_never_read() {
        let mut h = writable_harness();
        let mut body = String::new();
        for i in 1..=40 {
            body.push_str(&format!("filler {i}\n"));
        }
        body.push_str("the needle lives here\n");
        for i in 41..=80 {
            body.push_str(&format!("filler {i}\n"));
        }
        h.write_file("hay.rs", &body);
        let g = h.call("grep", r#"{"pattern":"the needle lives","path":"hay.rs"}"#);
        assert!(g.is_grounded(), "{}", g.render());
        // Somebody rewrites the hit line under the session.
        h.write_file(
            "hay.rs",
            &body.replace("the needle lives here", "the needle lives here now"),
        );

        let r = h.call(
            "edit",
            r#"{"path":"hay.rs","old_string":"the needle lives here now","new_string":"no needle"}"#,
        );
        assert!(!r.is_grounded());
        let out = r.render();
        assert!(out.contains("last shown by a search hit"), "{out}");
        assert!(
            !out.contains("changed since this session was shown them"),
            "{out}"
        );
        assert!(
            out.contains(r#"{"path": "hay.rs", "offset": 41, "limit": 1}"#),
            "{out}"
        );

        // The read it asks for is what makes the edit land.
        h.call("read", r#"{"path":"hay.rs","offset":41,"limit":1}"#);
        let landed = h.call(
            "edit",
            r#"{"path":"hay.rs","old_string":"the needle lives here now","new_string":"no needle"}"#,
        );
        assert!(landed.is_grounded(), "{}", landed.render());
    }

    /// A file the session created itself counts as seen, in full.
    #[test]
    fn a_file_the_session_created_itself_counts_as_seen() {
        let mut h = writable_harness();
        h.call(
            "write",
            r#"{"path":"made.rs","content":"one\ntwo\nthree\n"}"#,
        );
        let r = h.call(
            "edit",
            r#"{"path":"made.rs","old_string":"two","new_string":"deux"}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        assert_eq!(h.read_file("made.rs"), "one\ndeux\nthree\n");
    }

    /// A read over the ceiling marks only the lines actually displayed: lines past the byte cap
    /// were never on the screen, and an edit there is refused exactly as an unread edit is.
    #[test]
    fn a_read_past_the_byte_cap_marks_only_the_lines_it_displayed() {
        let mut h = writable_harness();
        let long = "x".repeat(200);
        let mut body = String::new();
        for i in 1..=300 {
            body.push_str(&format!("{long} {i}\n"));
        }
        h.write_file("wall.rs", &body);
        let r = h.call("read", r#"{"path":"wall.rs"}"#);
        assert!(
            r.notes.iter().any(|n| n.contains("stopped before line")),
            "the fixture must hit the byte cap: {:?}",
            r.notes
        );

        let early = h.call(
            "edit",
            r#"{"path":"wall.rs","old_string":"x 1\n","new_string":"y 1\n"}"#,
        );
        assert!(
            early.is_grounded(),
            "line 1 was displayed: {}",
            early.render()
        );

        let late = h.call(
            "edit",
            r#"{"path":"wall.rs","old_string":"x 290\n","new_string":"y 290\n"}"#,
        );
        assert!(!late.is_grounded());
        assert!(
            late.render().contains("not been shown"),
            "{}",
            late.render()
        );
    }

    /// The session's own earlier edits count: the region a landed edit's result displayed is
    /// licensed for a follow-up without a re-read, and a change that shifts line numbers keeps
    /// what was shown below it standing at the new numbers.
    #[test]
    fn the_sessions_own_edit_licenses_its_region_and_shifts_what_is_below_it() {
        let mut h = writable_harness();
        let mut body = String::new();
        for i in 1..=60 {
            body.push_str(&format!("row {i}\n"));
        }
        h.write_file("rows.rs", &body);
        h.call("read", r#"{"path":"rows.rs","offset":1,"limit":50}"#);

        // An insertion at line 5 adds four lines; lines 2-12 of the result were
        // displayed around it.
        let ins = h.call(
            "edit",
            r#"{"path":"rows.rs","old_string":"row 5\n","new_string":"row 5\nnew a\nnew b\nnew c\nnew d\n"}"#,
        );
        assert!(ins.is_grounded(), "{}", ins.render());

        // Inside the region the edit's own result showed.
        let follow = h.call(
            "edit",
            r#"{"path":"rows.rs","old_string":"new c\n","new_string":"new see\n"}"#,
        );
        assert!(follow.is_grounded(), "{}", follow.render());

        // Below the change: what was shown as line 40 is now line 44, and the
        // reseat keeps it standing there.
        let below = h.call(
            "edit",
            r#"{"path":"rows.rs","old_string":"row 40\n","new_string":"row forty\n"}"#,
        );
        assert!(below.is_grounded(), "{}", below.render());

        // Past everything the session was ever shown: line 60 was never read and
        // no edit of ours touched it.
        let never = h.call(
            "edit",
            r#"{"path":"rows.rs","old_string":"row 60\n","new_string":"row sixty\n"}"#,
        );
        assert!(!never.is_grounded());
        assert!(
            never.render().contains("not been shown"),
            "{}",
            never.render()
        );
    }

    /// Every occurrence a `replace_all` touches has to be shown: one unseen
    /// region cannot ride in on a seen one.
    #[test]
    fn replace_all_is_refused_while_any_occurrence_is_unshown() {
        let mut h = writable_harness();
        let mut body = String::new();
        for i in 1..=300 {
            body.push_str(&format!("marker {i}\n"));
        }
        body = body
            .replace("marker 10\n", "tag\n")
            .replace("marker 250\n", "tag\n");
        h.write_file("tags.rs", &body);
        h.call("read", r#"{"path":"tags.rs","offset":1,"limit":50}"#);

        let r = h.call(
            "edit",
            r#"{"path":"tags.rs","old_string":"tag","new_string":"label","replace_all":true}"#,
        );
        assert!(!r.is_grounded());
        let out = r.render();
        assert!(out.contains("not been shown lines 250-250"), "{out}");
        assert_eq!(h.read_file("tags.rs"), body, "nothing was written");
    }

    #[test]
    fn two_occurrences_are_refused_with_every_line_number() {
        let mut h = writable_harness();
        h.write_file("dup.rs", "let x = 1;\nlet y = 2;\nlet x = 1;\n");
        h.call("read", r#"{"path":"dup.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"dup.rs","old_string":"let x = 1;","new_string":"let x = 3;"}"#,
        );
        let out = r.render();
        assert!(out.contains("occurs 2 times"), "{out}");
        assert!(
            out.contains("at line 1:") && out.contains("at line 3:"),
            "{out}"
        );
        assert!(out.contains("replace_all"), "{out}");
        assert_eq!(
            h.read_file("dup.rs"),
            "let x = 1;\nlet y = 2;\nlet x = 1;\n",
            "an ambiguous edit writes nothing"
        );
    }

    #[test]
    fn replace_all_changes_every_one_and_says_where() {
        let mut h = writable_harness();
        h.write_file("dup.rs", "let x = 1;\nlet y = 2;\nlet x = 1;\n");
        h.call("read", r#"{"path":"dup.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"dup.rs","old_string":"let x = 1;","new_string":"let x = 3;","replace_all":true}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        assert_eq!(
            h.read_file("dup.rs"),
            "let x = 3;\nlet y = 2;\nlet x = 3;\n"
        );
        assert_eq!(r.edits.first().unwrap().replacements, 2);
    }

    #[test]
    fn an_indentation_miss_reports_the_exact_text_and_writes_nothing() {
        // A tab against spaces, because that is the case exact matching cannot see through.
        // Four spaces against eight does match, and that is not a fuzzy match but a substring,
        // which is what `edit` was asked for.
        let mut h = writable_harness();
        h.write_file("a.py", "def f():\n\treturn 1\n");
        h.call("read", r#"{"path":"a.py"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"a.py","old_string":"    return 1","new_string":"    return 2"}"#,
        );
        let out = r.render();
        assert!(out.contains("indentation"), "{out}");
        assert!(out.contains("---8<---\n\treturn 1\n--->8---"), "{out}");
        assert_eq!(h.read_file("a.py"), "def f():\n\treturn 1\n");
    }

    #[test]
    fn an_exact_substring_of_a_line_is_a_match_and_not_a_relaxation() {
        // Stated as a test because it is the property that made the case above need a tab:
        // `edit` replaces a string, not a line, and a differently-indented line still occurs.
        let mut h = writable_harness();
        h.write_file("a.py", "def f():\n        return 1\n");
        h.call("read", r#"{"path":"a.py"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"a.py","old_string":"    return 1","new_string":"    return 2"}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        assert_eq!(h.read_file("a.py"), "def f():\n        return 2\n");
    }

    #[test]
    fn a_miss_with_no_near_match_still_says_where_the_words_are() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"let ledger = TokenLedger::build();","new_string":"x"}"#,
        );
        let out = r.render();
        assert!(out.contains("TokenLedger"), "{out}");
        assert!(out.contains("nothing was written"), "{out}");
    }

    #[test]
    fn a_missing_space_merges_two_tokens_and_a_shorter_anchor_still_lands() {
        // The model sent `if!text.is_empty() {` where the file holds `if !text.is_empty() {`.
        // probe() cannot re-insert the missing character and the merged token occurs nowhere, so
        // the way back to the right line is a shorter anchor carved out of that token.
        let mut h = writable_harness();
        h.write_file(
            "src/gate.rs",
            "pub fn gate(text: &str) -> bool {\n    if !text.is_empty() {\n        return true;\n    }\n    false\n}\n",
        );
        h.call("read", r#"{"path":"src/gate.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"src/gate.rs","old_string":"    if!text.is_empty() {\n        return true;\n    }","new_string":"x"}"#,
        );
        let out = r.render();
        assert!(out.contains("does occur"), "{out}");
        assert!(out.contains("if !text.is_empty() {"), "{out}");
        assert!(out.contains("     2|"), "{out}");
        assert!(out.contains("nothing was written"), "{out}");
    }

    #[test]
    fn a_gated_edit_inside_the_workspace_never_says_host_other() {
        // On the rendered payload rather than the class: a refusal must not repeat a region the
        // deciding classifier never used, saying [host_other] about a path the same gate had
        // just classed as inside the project.
        let mut h = writable_harness_with_gate(Some(deny_all()));
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","old_string":"pub fn parse_args","new_string":"pub fn parse_argv"}"#,
        );
        let out = r.render();
        assert!(!out.contains("host_other"), "{out}");
        assert!(out.contains("intents [write_file]"), "{out}");
        assert!(out.contains("Nothing was executed"), "{out}");
        // Said once: the remedy carries it, the opening does not repeat it.
        assert!(!out.contains("was not run"), "{out}");
    }

    #[test]
    fn an_edit_to_a_missing_file_names_write_rather_than_creating_it() {
        let mut h = writable_harness();
        let r = h.call(
            "edit",
            r#"{"path":"src/libb.rs","old_string":"a","new_string":"b"}"#,
        );
        let out = r.render();
        assert!(out.contains("lib.rs"), "{out}");
        assert!(out.contains("call `write`"), "{out}");
        assert_eq!(out.matches("src/libb.rs").count(), 1, "{out}");
    }

    #[test]
    fn with_no_adjudicator_nothing_is_written_and_nothing_claims_a_decision() {
        // The gate, not the tool. `writable_harness_with_gate(None)` is a session
        // whose backend *can* write and whose gate has nobody behind it.
        let mut h = writable_harness_with_gate(None);
        h.call("read", r#"{"path":"README.md"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"README.md","old_string":"letibot","new_string":"x"}"#,
        );
        match &r.outcome {
            letibot_transcript::ToolOutcome::NotRun { why } => {
                assert!(why.contains("fails closed"), "{why}");
            }
            other => panic!("a write tool with no adjudicator must not run: {other:?}"),
        }
        assert!(h.read_file("README.md").contains("letibot"));
    }

    #[test]
    fn a_crlf_file_keeps_its_endings() {
        let mut h = writable_harness();
        h.write_file("w.txt", "one\r\ntwo\r\n");
        h.call("read", r#"{"path":"w.txt"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"w.txt","old_string":"two","new_string":"three"}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        assert_eq!(h.read_file("w.txt"), "one\r\nthree\r\n");
    }

    #[test]
    fn an_identical_replacement_is_refused_rather_than_touching_the_file() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"README.md"}"#);
        let r = h.call(
            "edit",
            r#"{"path":"README.md","old_string":"letibot","new_string":"letibot"}"#,
        );
        assert!(r.render().contains("identical"), "{}", r.render());
    }
}

#[cfg(test)]
mod batch_tests {
    use crate::testing::writable_harness;

    /// Four changes to one file, in one call: without it, four non-adjacent edits are four round
    /// trips and four gate decisions, so a shell heredoc is the cheaper way to say it.
    #[test]
    fn a_batch_applies_every_step_in_order_and_reports_one_edit() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let before = h.read_file("src/lib.rs");
        assert!(before.contains("pub fn parse_args"));

        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","edits":[
                 {"old_string":"pub fn parse_args","new_string":"pub fn parse_argv"},
                 {"insert_before":"pub fn parse_argv","new_string":"/// doc line\n"}
               ]}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        let after = h.read_file("src/lib.rs");
        assert!(after.contains("pub fn parse_argv"), "{after}");
        assert!(
            after.contains("/// doc line\npub fn parse_argv"),
            "the insertion did not land before the anchor, and did not repeat it: {after}"
        );
        // One card for the whole batch, with both sides of the file.
        let e = r.edits.first().expect("the head is handed both sides");
        assert_eq!(e.replacements, 2);
        assert!(e.before.contains("pub fn parse_args"));
        assert!(e.after.contains("/// doc line"));
    }

    /// All or nothing: a batch whose third step does not resolve must leave the file exactly as
    /// it was, because half a change on disk reported as an error is unrecoverable.
    #[test]
    fn a_batch_that_fails_partway_writes_nothing() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let before = h.read_file("src/lib.rs");

        let r = h.call(
            "edit",
            r#"{"path":"src/lib.rs","edits":[
                 {"old_string":"pub fn parse_args","new_string":"pub fn parse_argv"},
                 {"old_string":"this text is nowhere in the file","new_string":"x"}
               ]}"#,
        );
        assert!(!r.is_grounded(), "a missing step must fail: {}", r.render());
        let msg = r.render();
        assert!(msg.contains("step 2"), "the failing step is named: {msg}");
        assert!(msg.contains("Nothing was written"), "{msg}");
        assert_eq!(
            h.read_file("src/lib.rs"),
            before,
            "the first step was written despite the batch failing"
        );
    }

    /// A batch's steps are checked against the text its earlier steps left, so the refused step's
    /// own number is one the model cannot aim anything at: the refusal names the line as the file
    /// on disk holds it, and the `read` it asks for is aimed there.
    #[test]
    fn a_batch_refusal_names_the_line_as_it_is_on_disk() {
        let mut h = writable_harness();
        let body: String = (1..=12)
            .map(|i| format!("line {i} of the file\n"))
            .collect();
        h.write_file("many.rs", &body);
        h.call("read", r#"{"path":"many.rs","offset":1,"limit":3}"#);

        let r = h.call(
            "edit",
            r#"{"path":"many.rs","edits":[
                 {"old_string":"line 2 of the file","new_string":"line two\nan inserted line"},
                 {"old_string":"line 9 of the file","new_string":"line nine"}
               ]}"#,
        );
        assert!(!r.is_grounded(), "line 9 was never shown: {}", r.render());
        let out = r.render();
        // On disk it is line 9; step 1 grew the file by one, so inside the batch it is line 10.
        assert!(out.contains("not been shown lines 9-9"), "{out}");
        assert!(
            out.contains(r#"{"path": "many.rs", "offset": 9, "limit": 1}"#),
            "{out}"
        );
        assert!(
            !out.contains(r#""offset": 10"#),
            "the hint must not point past the line: {out}"
        );
        assert!(out.contains("step 2"), "{out}");
        assert_eq!(
            h.read_file("many.rs"),
            body,
            "a refused batch wrote nothing"
        );

        // And the read it named is the one that lets the batch through.
        h.call("read", r#"{"path":"many.rs","offset":9,"limit":1}"#);
        let landed = h.call(
            "edit",
            r#"{"path":"many.rs","edits":[
                 {"old_string":"line 2 of the file","new_string":"line two\nan inserted line"},
                 {"old_string":"line 9 of the file","new_string":"line nine"}
               ]}"#,
        );
        assert!(landed.is_grounded(), "{}", landed.render());
        let after = h.read_file("many.rs");
        assert!(after.contains("line nine"), "{after}");
    }

    /// Both halves at once, in a batch: a step above moved the line, and the only thing that ever
    /// showed it was a search hit that has since gone stale. The refusal names the disk line and
    /// says a read is what is missing, not that the session saw these lines and they moved.
    #[test]
    fn a_batch_names_the_disk_line_and_says_a_search_hit_is_all_that_showed_it() {
        let mut h = writable_harness();
        let body: String = (1..=12)
            .map(|i| format!("line {i} of the file\n"))
            .collect();
        h.write_file("hits.rs", &body);
        let g = h.call(
            "grep",
            r#"{"pattern":"line 2 of|line 9 of","path":"hits.rs"}"#,
        );
        assert!(g.is_grounded(), "{}", g.render());
        let rewritten = body.replace("line 9 of the file", "line 9 of the file, rewritten");
        h.write_file("hits.rs", &rewritten);

        let r = h.call(
            "edit",
            r#"{"path":"hits.rs","edits":[
                 {"old_string":"line 2 of the file","new_string":"line two\nan inserted line"},
                 {"old_string":"line 9 of the file, rewritten","new_string":"line nine"}
               ]}"#,
        );
        assert!(!r.is_grounded(), "{}", r.render());
        let out = r.render();
        assert!(out.contains("last shown by a search hit"), "{out}");
        assert!(
            !out.contains("changed since this session was shown them"),
            "{out}"
        );
        assert!(out.contains("lines 9-9"), "{out}");
        assert!(
            out.contains(r#"{"path": "hits.rs", "offset": 9, "limit": 1}"#),
            "{out}"
        );
        assert!(!out.contains(r#""offset": 10"#), "{out}");
        assert_eq!(
            h.read_file("hits.rs"),
            rewritten,
            "a refused batch wrote nothing"
        );
    }

    /// Text a step wrote is text the session authored, so the step after it may aim at it even
    /// though no `read` ever showed it and it is not on disk yet. This is why a refusal never has
    /// to explain text that has no line on disk: the gate already covers it.
    #[test]
    fn a_later_step_may_edit_text_an_earlier_step_of_the_batch_wrote() {
        let mut h = writable_harness();
        let body: String = (1..=12)
            .map(|i| format!("line {i} of the file\n"))
            .collect();
        h.write_file("new.rs", &body);
        h.call("read", r#"{"path":"new.rs","offset":1,"limit":1}"#);

        let r = h.call(
            "edit",
            r#"{"path":"new.rs","edits":[
                 {"old_string":"line 1 of the file","new_string":"a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm"},
                 {"old_string":"k","new_string":"K"}
               ]}"#,
        );
        assert!(r.is_grounded(), "{}", r.render());
        let after = h.read_file("new.rs");
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(
            lines[..13].join("|"),
            "a|b|c|d|e|f|g|h|i|j|K|l|m",
            "{after}"
        );
        assert!(after.contains("line 2 of the file"), "{after}");
    }

    /// A step that names neither a replacement nor an insertion, or both, is ambiguous, and an
    /// ambiguous edit is refused rather than guessed at.
    #[test]
    fn a_step_must_say_exactly_what_it_changes() {
        let mut h = writable_harness();
        h.call("read", r#"{"path":"src/lib.rs"}"#);
        let before = h.read_file("src/lib.rs");

        for bad in [
            r#"{"path":"src/lib.rs","edits":[{"new_string":"x"}]}"#,
            r#"{"path":"src/lib.rs","edits":[{"old_string":"a","insert_after":"b","new_string":"x"}]}"#,
            r#"{"path":"src/lib.rs","edits":[]}"#,
        ] {
            let r = h.call("edit", bad);
            assert!(!r.is_grounded(), "{bad} was accepted: {}", r.render());
            assert_eq!(h.read_file("src/lib.rs"), before, "{bad} changed the file");
        }
    }
}

/// The edit path in every script a file is written in: no byte offset taken for a slice, a column or
/// a diff may land inside a character. A deterministic table rather than a proptest, because this
/// crate has none and the cases that break a byte offset are named rather than random.
#[cfg(test)]
mod utf8_tests {
    use crate::testing::writable_harness;
    use serde_json::json;

    /// A script mix per line, CRLF where a file really has it. `é` is `e` + U+0301 throughout, so a
    /// combining mark is exercised as one and not as the precomposed character.
    const DOCS: &[&str] = &[
        "привет, х\nвторой\n",
        "漢字とかな\n行二\n",
        "emoji 👍🏽 ok\n👨‍👩‍👧 family\n",
        "combining e\u{301}\naccent e\u{301}\n",
        "ascii привет 漢字\n👍🏽\n",
        "one\r\ntwo привет\r\nthree 漢字\r\n",
        "a\r\n❤️ b 👍🏽\r\n",
    ];

    /// The replacements: one multibyte, one empty, so a deletion is walked too.
    const NEWS: &[&str] = &["Ж漢👍🏽e\u{301}", ""];

    fn boundaries(text: &str) -> Vec<usize> {
        text.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect()
    }

    /// Every one- and two-character span, a stride of wider ones, and the whole file: the needle is
    /// always a real span, so the tool's own match is what locates it.
    fn spans(text: &str) -> Vec<(usize, usize)> {
        let b = boundaries(text);
        let mut out = Vec::new();
        for width in 1..=2 {
            for i in 0..b.len().saturating_sub(width) {
                out.push((b[i], b[i + width]));
            }
        }
        for i in (0..b.len().saturating_sub(6)).step_by(4) {
            out.push((b[i], b[i + 6]));
        }
        out.push((0, text.len()));
        out
    }

    /// A file's bytes as the tool should leave them: the expected LF text in the file's own endings.
    fn written(expected_lf: &str, crlf: bool) -> String {
        if crlf {
            expected_lf.replace('\n', "\r\n")
        } else {
            expected_lf.to_string()
        }
    }

    #[test]
    fn an_edit_lands_exactly_or_is_refused_and_never_panics_in_any_script() {
        for (d, doc) in DOCS.iter().enumerate() {
            let path = format!("f{d}.txt");
            let crlf = doc.contains("\r\n");
            let lf = doc.replace("\r\n", "\n");
            let sp = spans(&lf);
            let (a, b) = sp[1];
            let mut h = writable_harness();
            h.write_file(&path, doc);

            // A region this session was never shown is refused, and the refusal is a report about
            // the same offsets: it must not panic where it names the line and the column.
            let r = h.call(
                "edit",
                &json!({"path": &path, "old_string": &lf[a..b], "new_string": "x"}).to_string(),
            );
            assert!(!r.is_grounded(), "{}", r.render());
            assert_eq!(h.read_file(&path), *doc);

            // And a miss, whose report quotes the text at the nearest relaxed match: that quote is
            // a slice of the file too.
            for miss in [
                format!("  {}  ", &lf[..lf.len() - 1]),
                lf.replace('\n', " \n"),
                format!("nope привет {}", &lf[a..b]),
            ] {
                let r = h.call(
                    "edit",
                    &json!({"path": &path, "old_string": &miss, "new_string": "x"}).to_string(),
                );
                assert!(!r.is_grounded(), "{miss:?} was accepted: {}", r.render());
                assert_eq!(h.read_file(&path), *doc, "{miss:?} changed the file");
            }

            // Every span of the file, read and then replaced: the text that lands is the text that
            // was asked for, or the call says why and the file is untouched.
            for (a, b) in sp {
                let old = &lf[a..b];
                let new = NEWS[(a + b) % NEWS.len()];
                if old == new {
                    continue;
                }
                let times = lf.matches(old).count();
                h.write_file(&path, doc);
                h.call("read", &json!({"path": &path}).to_string());
                let asked = json!({
                    "path": &path,
                    "old_string": old,
                    "new_string": new,
                    "replace_all": times > 1,
                });
                let r = h.call("edit", &asked.to_string());
                let case = format!("{old:?} -> {new:?} in {doc:?}");
                assert!(r.is_grounded(), "{case}: {}", r.render());
                let expected = if times == 1 {
                    lf.replacen(old, new, 1)
                } else {
                    lf.replace(old, new)
                };
                assert_eq!(h.read_file(&path), written(&expected, crlf), "{case}");
            }
        }
    }
}
