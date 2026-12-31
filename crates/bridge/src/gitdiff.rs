//! A repository's change as the pages read it: one range against a base, the files git changed,
//! and the hunks with git's own function heading. `diff.rs` answers a worktree and keeps its own
//! shape; this answers a repo, a branch and a commit, and every number it prints is git's.
//!
//! A git failure is a sentence, never an empty list: "nothing changed" and "nobody looked" must
//! stay distinguishable, and a ref that does not resolve says which one.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

/// The empty tree's sha: what a root commit is diffed against, because it has no parent.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Files that carry hunks in one answer. Every file is still listed with its counts: counts cost
/// nothing, and a list that drops a file silently says the change was smaller than it was.
pub const MAX_FILES_WITH_HUNKS: usize = 8;
/// Diff rows one file's hunks may spend, whole hunks at a time.
pub const MAX_HUNK_LINES: usize = 120;
/// One line's text, cut here with `…`: a minified bundle is one line.
pub const MAX_LINE_CHARS: usize = 400;
/// Characters of line text all the files' hunks may spend together.
pub const MAX_DIFF_CHARS: usize = 20_000;
/// Files listed at all. Past this the list is cut and the answer says so.
pub const MAX_FILES: usize = 200;
/// Changed rows past which a file's card starts folded, with `large`. It still carries its hunks.
/// The reason is why it starts closed, not a promise there is nothing to show: the card's `+`
/// opens it, so a folded lockfile is as openable as any other file.
pub const LARGE_FILE_ROWS: usize = 400;

/// Paths nobody reads line by line: their card starts folded with `generated`, and opens the same way.
const GENERATED: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "poetry.lock",
    "uv.lock",
    "go.sum",
    "flake.lock",
    ".min.js",
    ".min.css",
    ".map",
];

/// One git run: stdout, or the sentence git printed. Trailing newlines only are dropped, because
/// a patch line's leading spaces are the change.
fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git did not run in {}: {e}", dir.display()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let why = if why.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            why
        };
        return Err(why);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

/// A ref as git may be handed it: no leading `-` (an option is not a ref) and no `..` (a range is
/// the caller's word, not a name).
fn check_ref(name: &str, what: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("{what} is empty"));
    }
    if name.starts_with('-') || name.contains("..") || name.contains(char::is_whitespace) {
        return Err(format!("`{name}` is not a ref: it is an option or a range"));
    }
    Ok(())
}

/// The commit a name resolves to, or a sentence naming it.
pub fn rev(dir: &Path, name: &str, what: &str) -> Result<String, String> {
    check_ref(name, what)?;
    let spec = format!("{name}^{{commit}}");
    run(dir, &["rev-parse", "--verify", "--quiet", spec.as_str()])
        .map(|s| s.trim().to_string())
        .map_err(|_| format!("no {what} `{name}` in this repository"))
}

/// The base a branch is read against: the ref asked for, else its upstream, else `main`, else
/// `master`. The `how` word says which of them answered, so a page can print it.
pub fn resolve_base(dir: &Path, asked: Option<&str>) -> Result<(String, &'static str), String> {
    if let Some(name) = asked {
        rev(dir, name, "base")?;
        return Ok((name.to_string(), "asked"));
    }
    if let Ok(upstream) = run(
        dir,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    ) {
        return Ok((upstream.trim().to_string(), "upstream"));
    }
    for name in ["main", "master"] {
        if run(dir, &["rev-parse", "--verify", "--quiet", name]).is_ok() {
            return Ok((name.to_string(), "branch"));
        }
    }
    Err("no base to compare against: no upstream, and no main or master".to_string())
}

/// A resolved range: both refs, both commits, and the merge base the diff is taken from.
struct Range {
    base_ref: String,
    base_from: &'static str,
    base_sha: String,
    head_ref: String,
    /// The branch the head commit is on, or `HEAD` when it is detached: a page says which branch.
    head_branch: String,
    head_sha: String,
    merge_base: String,
}

fn range(dir: &Path, base: Option<&str>, head: Option<&str>) -> Result<Range, String> {
    let head_ref = head.unwrap_or("HEAD").to_string();
    let head_sha = rev(dir, &head_ref, "head")?;
    let head_branch = run(dir, &["rev-parse", "--abbrev-ref", head_ref.as_str()])
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| head_ref.clone());
    // A root commit has no parent: the empty tree is its base, and it has no merge base to find.
    if base == Some(EMPTY_TREE) {
        return Ok(Range {
            base_ref: EMPTY_TREE.to_string(),
            base_from: "root",
            base_sha: EMPTY_TREE.to_string(),
            head_ref,
            head_branch,
            head_sha,
            merge_base: EMPTY_TREE.to_string(),
        });
    }
    let (base_ref, base_from) = resolve_base(dir, base)?;
    let base_sha = rev(dir, &base_ref, "base")?;
    // The merge base is what makes the answer about THIS branch: `git diff main` would show every
    // commit main gained since the fork as work this branch undid.
    let merge_base = run(
        dir,
        &[
            "merge-base",
            "--end-of-options",
            base_sha.as_str(),
            head_sha.as_str(),
        ],
    )
    .map(|s| s.trim().to_string())
    .map_err(|_| format!("`{head_ref}` shares no history with `{base_ref}`"))?;
    Ok(Range {
        base_ref,
        base_from,
        base_sha,
        head_ref,
        head_branch,
        head_sha,
        merge_base,
    })
}

/// One range as the pages read it: commits, files, totals. `whitespace` is `git -w`: the counts
/// and the hunks are then the ones that survive whitespace, and the answer says which it is.
pub fn changes(
    dir: &Path,
    repo: &str,
    base: Option<&str>,
    head: Option<&str>,
    whitespace: bool,
) -> Result<Value, String> {
    let r = range(dir, base, head)?;
    let range_text = format!("{}..{}", r.merge_base, r.head_sha);
    let commits = commits(dir, &range_text, whitespace)?;

    let mut args = vec!["--no-pager", "diff", "--no-color", "--no-ext-diff", "-M"];
    if whitespace {
        args.push("-w");
    }
    args.extend(["--raw", "-z", r.merge_base.as_str(), r.head_sha.as_str()]);
    let raw = run(dir, &args)?;
    args.truncate(args.len() - 4);
    args.extend([
        "--numstat",
        "-z",
        r.merge_base.as_str(),
        r.head_sha.as_str(),
    ]);
    let numstat = run(dir, &args)?;
    args.truncate(args.len() - 4);
    args.extend(["-U3", r.merge_base.as_str(), r.head_sha.as_str()]);
    let patch = run(dir, &args)?;

    let raw_entries = raw_entries(&raw);
    let numstat_entries = numstat_entries(&numstat);
    let mut hunks = patch_hunks(&patch);

    let mut files: Vec<Value> = Vec::new();
    let mut added_total: u64 = 0;
    let mut deleted_total: u64 = 0;
    let mut files_total: usize = 0;
    let mut chars_left = MAX_DIFF_CHARS;
    let mut files_left = MAX_FILES_WITH_HUNKS;
    let mut cut = false;

    for (index, entry) in numstat_entries.iter().enumerate() {
        let meta = raw_entries.iter().find(|r| r.path == entry.path);
        let added = entry.added;
        let deleted = entry.deleted;
        added_total += added.unwrap_or(0);
        deleted_total += deleted.unwrap_or(0);
        files_total += 1;
        if index >= MAX_FILES {
            cut = true;
            continue;
        }
        let kind = meta.map(|m| kind_of(&m.status)).unwrap_or("modified");
        let folded = if is_generated(&entry.path) {
            Some("generated")
        } else if added.unwrap_or(0) + deleted.unwrap_or(0) > LARGE_FILE_ROWS as u64 {
            Some("large")
        } else {
            None
        };
        let (file_hunks, truncated) = if files_left == 0 || chars_left == 0 {
            (Vec::new(), true)
        } else {
            files_left -= 1;
            let found = hunks
                .iter_mut()
                .find(|(path, _)| path == &entry.path)
                .map(|(_, hunks)| std::mem::take(hunks))
                .unwrap_or_default();
            fit_hunks(found, &mut chars_left)
        };
        files.push(json!({
            "path": entry.path.clone(),
            "old_path": entry.old_path.clone().or_else(|| meta.and_then(|m| m.old_path.clone())),
            "kind": kind,
            "added": added,
            "deleted": deleted,
            "binary": added.is_none(),
            "folded": folded,
            "truncated": truncated,
            "hunks": file_hunks,
        }));
    }

    Ok(json!({
        "repo": repo,
        "path": dir.display().to_string(),
        "whitespace": whitespace,
        "base": { "ref": r.base_ref, "from": r.base_from, "sha": r.base_sha },
        "head": { "ref": r.head_ref, "branch": r.head_branch, "sha": r.head_sha },
        "merge_base": r.merge_base,
        "commits": commits,
        "totals": { "added": added_total, "deleted": deleted_total, "files": files_total },
        "files": files,
        "files_total": files_total,
        "truncated": cut,
    }))
}

/// One commit as a range against its first parent: the `n`/`p` steps of the changes page. A root
/// commit is diffed against the empty tree, so its files read as added and not as an error.
pub fn commit(dir: &Path, repo: &str, sha: &str, whitespace: bool) -> Result<Value, String> {
    let sha = rev(dir, sha, "commit")?;
    let parent_spec = format!("{sha}^");
    let parent = run(
        dir,
        &["rev-parse", "--verify", "--quiet", parent_spec.as_str()],
    )
    .map(|s| s.trim().to_string())
    .unwrap_or_else(|_| EMPTY_TREE.to_string());
    let mut out = changes(
        dir,
        repo,
        Some(parent.as_str()),
        Some(sha.as_str()),
        whitespace,
    )?;
    out["commit"] = json!({ "sha": sha });
    Ok(out)
}

/// One file's hunks at one commit, re-fetched: the fold/expand and whitespace re-render path.
pub fn file(
    dir: &Path,
    repo: &str,
    sha: &str,
    path: &str,
    whitespace: bool,
) -> Result<Value, String> {
    if path.is_empty() || path.starts_with('/') || path.contains("..") {
        return Err(format!("`{path}` is not a path in the repository"));
    }
    let sha = rev(dir, sha, "commit")?;
    let mut args = vec![
        "--no-pager",
        "show",
        "--format=",
        "--no-color",
        "--no-ext-diff",
        "-M",
        "-U3",
    ];
    if whitespace {
        args.push("-w");
    }
    args.push(sha.as_str());
    args.push("--");
    args.push(path);
    let patch = run(dir, &args)?;
    let found = patch_hunks(&patch)
        .into_iter()
        .find(|(p, _)| p == path)
        .map(|(_, hunks)| hunks)
        .unwrap_or_default();
    let mut chars_left = MAX_DIFF_CHARS;
    let (hunks, truncated) = fit_hunks(found, &mut chars_left);
    Ok(json!({
        "repo": repo,
        "path": path,
        "sha": sha,
        "whitespace": whitespace,
        "truncated": truncated,
        "hunks": hunks,
    }))
}

/// The commits of a range, newest first, each with its own counts. A merge or an empty commit has
/// no shortstat line, and its counts are `null` rather than zero: nothing was counted, not nothing
/// changed.
fn commits(dir: &Path, range: &str, whitespace: bool) -> Result<Vec<Value>, String> {
    let mut args = vec![
        "--no-pager",
        "log",
        "--shortstat",
        "-M",
        "--format=%x00%H%x00%s%x00%at%x00%an",
    ];
    if whitespace {
        args.push("-w");
    }
    args.push(range);
    let text = run(dir, &args)?;
    let mut fields = text.split('\0');
    fields.next();
    let mut out = Vec::new();
    while let (Some(sha), Some(subject), Some(at), Some(rest)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        let (author, stat) = rest.split_once('\n').unwrap_or((rest, ""));
        let (files, added, deleted) = shortstat(stat);
        out.push(json!({
            "sha": sha,
            "short": &sha[..sha.len().min(9)],
            "subject": subject,
            "at": at.trim().parse::<i64>().ok(),
            "author": author.trim(),
            "files": files,
            "added": added,
            "deleted": deleted,
        }));
    }
    Ok(out)
}

/// `N files changed, X insertions(+), Y deletions(-)` as numbers. A commit with no such line is
/// `(None, None, None)`.
fn shortstat(text: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let mut files = None;
    let mut added = None;
    let mut deleted = None;
    for part in text.split(',') {
        let n = part
            .split_whitespace()
            .next()
            .and_then(|w| w.parse::<u64>().ok());
        if part.contains("file") {
            files = n;
        } else if part.contains("insertion") {
            added = n;
        } else if part.contains("deletion") {
            deleted = n;
        }
    }
    (files, added, deleted)
}

/// git's status letter as the word the pages use.
fn kind_of(status: &str) -> &'static str {
    match status.chars().next() {
        Some('A') => "new",
        Some('D') => "deleted",
        Some('R') => "renamed",
        Some('C') => "copied",
        Some('T') => "typechange",
        _ => "modified",
    }
}

/// A path whose hunks nobody reads line by line: a lockfile, a bundle, a source map.
fn is_generated(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    GENERATED
        .iter()
        .any(|g| name == *g || (name.ends_with(g) && g.starts_with('.')))
}

/// One entry of `git diff --raw -z -M`: the status and the modes, and both paths for a rename.
struct RawEntry {
    status: String,
    old_path: Option<String>,
    path: String,
}

fn raw_entries(out: &str) -> Vec<RawEntry> {
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut entries = Vec::new();
    while let Some(meta) = fields.next() {
        let Some(rest) = meta.strip_prefix(':') else {
            continue;
        };
        let parts: Vec<&str> = rest.split(' ').collect();
        if parts.len() < 5 {
            continue;
        }
        let status = parts[4].to_string();
        let two_paths = status.starts_with('R') || status.starts_with('C');
        let old_path = two_paths.then(|| fields.next().unwrap_or_default().to_string());
        let path = fields.next().unwrap_or_default().to_string();
        entries.push(RawEntry {
            status,
            old_path,
            path,
        });
    }
    entries
}

/// One entry of `git diff --numstat -z -M`: the counts and the path. A binary file has `-` for
/// both counts, and a rename carries its old path as its own NUL-terminated field.
struct Numstat {
    added: Option<u64>,
    deleted: Option<u64>,
    old_path: Option<String>,
    path: String,
}

fn numstat_entries(out: &str) -> Vec<Numstat> {
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut entries = Vec::new();
    while let Some(head) = fields.next() {
        let mut parts = head.splitn(3, '\t');
        let added = parts.next().unwrap_or_default().parse::<u64>().ok();
        let deleted = parts.next().unwrap_or_default().parse::<u64>().ok();
        let path = parts.next().unwrap_or_default();
        let (old_path, path) = if path.is_empty() {
            let old = fields.next().unwrap_or_default().to_string();
            let new = fields.next().unwrap_or_default().to_string();
            (Some(old), new)
        } else {
            (None, path.to_string())
        };
        entries.push(Numstat {
            added,
            deleted,
            old_path,
            path,
        });
    }
    entries
}

/// The hunks of every file in a patch, keyed by the path the file has after the change.
fn patch_hunks(patch: &str) -> Vec<(String, Vec<Value>)> {
    let mut out: Vec<(String, Vec<Value>)> = Vec::new();
    let mut path = String::new();
    let mut hunks: Vec<Value> = Vec::new();
    let mut in_hunk = false;
    let mut old_at = 0u64;
    let mut new_at = 0u64;

    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            if !path.is_empty() {
                out.push((std::mem::take(&mut path), std::mem::take(&mut hunks)));
            }
            in_hunk = false;
            // `diff --git a/x b/y`: the new side is the path after the last ` b/`, and a binary
            // file has no ---/+++ lines to name it.
            let rest = line.strip_prefix("diff --git ").unwrap_or_default();
            if let Some((_, new)) = rest.rsplit_once(" b/") {
                path = new.to_string();
            }
            continue;
        }
        // A hunk header ends the hunk before it: a file with two hunks has two headers, and the
        // second one's numbers are its own.
        if let Some(rest) = line.strip_prefix("@@ ")
            && let Some((counts, heading)) = rest.split_once(" @@")
        {
            let mut old_start = 0u64;
            let mut old_lines = 1u64;
            let mut new_start = 0u64;
            let mut new_lines = 1u64;
            for part in counts.split_whitespace() {
                if let Some(n) = part.strip_prefix('-') {
                    let (a, b) = span(n);
                    old_start = a;
                    old_lines = b;
                } else if let Some(n) = part.strip_prefix('+') {
                    let (a, b) = span(n);
                    new_start = a;
                    new_lines = b;
                }
            }
            old_at = old_start;
            new_at = new_start;
            let heading = heading.trim();
            hunks.push(json!({
                "old_start": old_start,
                "old_lines": old_lines,
                "new_start": new_start,
                "new_lines": new_lines,
                "heading": (!heading.is_empty()).then(|| heading.to_string()),
                "lines": [],
            }));
            in_hunk = true;
            continue;
        }
        if in_hunk {
            let (mark, text) = line.split_at(1.min(line.len()));
            let (op, old, new) = match mark {
                " " => {
                    let at = (old_at, new_at);
                    old_at += 1;
                    new_at += 1;
                    ("context", Some(at.0), Some(at.1))
                }
                "-" => {
                    let at = old_at;
                    old_at += 1;
                    ("del", Some(at), None)
                }
                "+" => {
                    let at = new_at;
                    new_at += 1;
                    ("add", None, Some(at))
                }
                "\\" => ("nonl", None, None),
                _ => continue,
            };
            if let Some(lines) = hunks
                .last_mut()
                .and_then(|last| last["lines"].as_array_mut())
            {
                lines.push(json!({
                    "op": op,
                    "old": old,
                    "new": new,
                    "text": cut(text),
                }));
            }
            continue;
        }
        if let Some(head) = line.strip_prefix("+++ ") {
            let name = head.split('\t').next().unwrap_or(head);
            if name != "/dev/null" {
                path = name.strip_prefix("b/").unwrap_or(name).to_string();
            }
        }
    }
    if !path.is_empty() {
        out.push((path, hunks));
    }
    out
}

/// `12,4` as `(12, 4)`, and a bare `12` as `(12, 1)`: git drops the count when it is one.
fn span(text: &str) -> (u64, u64) {
    match text.split_once(',') {
        Some((a, b)) => (a.parse().unwrap_or(0), b.parse().unwrap_or(0)),
        None => (text.parse().unwrap_or(0), 1),
    }
}

/// A line's text as far as one card draws it: cut at [`MAX_LINE_CHARS`] with `…`.
fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_LINE_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_LINE_CHARS).collect();
    out.push('…');
    out
}

/// The hunks a card can afford: whole hunks, up to the file's row budget and the shared character
/// budget. A file whose hunks were cut says `truncated`, and its counts still cover the whole
/// change.
fn fit_hunks(hunks: Vec<Value>, chars_left: &mut usize) -> (Vec<Value>, bool) {
    let mut kept: Vec<Value> = Vec::new();
    let mut rows = 0usize;
    let mut cut = false;
    for mut hunk in hunks {
        let lines = hunk["lines"].as_array().cloned().unwrap_or_default();
        if rows >= MAX_HUNK_LINES || *chars_left == 0 {
            cut = true;
            break;
        }
        let mut kept_lines: Vec<Value> = Vec::new();
        for line in lines {
            if rows >= MAX_HUNK_LINES || *chars_left == 0 {
                cut = true;
                break;
            }
            let text = line["text"].as_str().unwrap_or_default();
            let spend = text.chars().count().min(*chars_left);
            *chars_left -= spend;
            rows += 1;
            kept_lines.push(line);
        }
        if kept_lines.is_empty() {
            cut = true;
            break;
        }
        hunk["lines"] = Value::Array(kept_lines);
        kept.push(hunk);
    }
    (kept, cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch repository: `main` with one commit, a topic branch with one commit of its own,
    /// and `main` moved on after the fork, so a range taken from the tip instead of the merge base
    /// would show the other branch's work as undone.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("letibot-gitdiff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "--initial-branch=main"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the base"]);
        run(&["checkout", "-q", "-b", "topic"]);
        std::fs::write(dir.join("b.txt"), "two\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the branch's own work"]);
        run(&["checkout", "-q", "main"]);
        std::fs::write(dir.join("c.txt"), "three\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "somebody else's commit on main"]);
        run(&["checkout", "-q", "topic"]);
        dir
    }

    #[test]
    fn a_range_is_read_from_the_merge_base_and_the_counts_are_gits() {
        let dir = scratch("range");
        let out = changes(&dir, "scratch", None, None, false).expect("a range");
        let text = out.to_string();
        assert_eq!(out["base"]["from"], json!("branch"), "{text}");
        assert_eq!(out["base"]["ref"], json!("main"), "{text}");
        assert_eq!(out["head"]["branch"], json!("topic"), "{text}");
        // The branch is behind main's own commit, so nothing of main is this range's work.
        assert_eq!(out["totals"]["added"], json!(1), "{text}");
        assert_eq!(out["totals"]["deleted"], json!(0), "{text}");
        assert_eq!(out["totals"]["files"], json!(1), "{text}");
        let files = out["files"].as_array().expect("files");
        assert_eq!(files.len(), 1, "{text}");
        assert_eq!(files[0]["path"], json!("b.txt"), "{text}");
        assert_eq!(files[0]["kind"], json!("new"), "{text}");
        assert_eq!(files[0]["folded"], Value::Null, "{text}");
        let commits = out["commits"].as_array().expect("commits");
        assert_eq!(commits.len(), 1, "{text}");
        assert_eq!(
            commits[0]["subject"],
            json!("the branch's own work"),
            "{text}"
        );
        assert_eq!(commits[0]["added"], json!(1), "{text}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_ref_that_does_not_resolve_is_a_sentence_not_an_empty_range() {
        let dir = scratch("refs");
        let why = changes(&dir, "scratch", Some("no-such-branch"), None, false)
            .expect_err("no such base");
        assert!(why.contains("no-such-branch"), "{why}");
        let why = changes(&dir, "scratch", None, Some("no-such-head"), false).expect_err("no head");
        assert!(why.contains("no-such-head"), "{why}");
        let why = changes(&dir, "scratch", Some("--all"), None, false).expect_err("an option");
        assert!(why.contains("not a ref"), "{why}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_commit_is_a_range_against_its_first_parent_and_a_root_commit_is_the_empty_tree() {
        let dir = scratch("commit");
        let sha = rev(&dir, "HEAD", "commit").expect("HEAD");
        let out = commit(&dir, "scratch", &sha, false).expect("one commit");
        assert_eq!(out["totals"]["files"], json!(1), "{out}");
        assert_eq!(out["files"][0]["path"], json!("b.txt"), "{out}");
        let root = run(&dir, &["rev-list", "--max-parents=0", "HEAD"]).expect("the root commit");
        let out = commit(&dir, "scratch", root.trim(), false).expect("the root commit");
        assert_eq!(out["base"]["from"], json!("root"), "{out}");
        assert_eq!(out["files"].as_array().map(|f| f.len()), Some(1), "{out}");
        assert_eq!(out["files"][0]["path"], json!("a.txt"), "{out}");
        assert_eq!(out["files"][0]["kind"], json!("new"), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_rename_is_one_file_with_both_paths_and_a_binary_has_counts_but_no_hunks() {
        let dir = scratch("rename");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["mv", "a.txt", "a-renamed.txt"]);
        std::fs::write(dir.join("blob.bin"), [0u8, 1, 2, 255, 0, 7]).expect("write");
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "a rename and a binary"]);
        let out = changes(&dir, "scratch", None, None, false).expect("a range");
        let files = out["files"].as_array().expect("files");
        let moved = files
            .iter()
            .find(|f| f["path"] == json!("a-renamed.txt"))
            .unwrap_or_else(|| panic!("no renamed row: {out}"));
        assert_eq!(moved["kind"], json!("renamed"), "{out}");
        assert_eq!(moved["old_path"], json!("a.txt"), "{out}");
        let blob = files
            .iter()
            .find(|f| f["path"] == json!("blob.bin"))
            .unwrap_or_else(|| panic!("no binary row: {out}"));
        assert_eq!(blob["binary"], json!(true), "{out}");
        assert_eq!(blob["hunks"].as_array().map(|h| h.len()), Some(0), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ignore_whitespace_changes_the_counts_and_the_hunks() {
        let dir = scratch("ws");
        std::fs::write(dir.join("a.txt"), "one\n  two  \nthree\n").expect("write");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "whitespace only"]);
        let plain = changes(&dir, "scratch", None, None, false).expect("a range");
        assert!(
            plain["totals"]["added"].as_u64().unwrap_or(0) >= 2,
            "{plain}"
        );
        let ignored = changes(&dir, "scratch", None, None, true).expect("a range");
        assert_eq!(ignored["whitespace"], json!(true), "{ignored}");
        assert!(
            ignored["totals"]["added"].as_u64().unwrap_or(1)
                < plain["totals"]["added"].as_u64().unwrap_or(0),
            "whitespace was not ignored: {ignored} against {plain}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_generated_file_and_a_large_file_are_folded_with_their_reason() {
        let dir = scratch("folds");
        let mut big = String::new();
        for i in 0..(LARGE_FILE_ROWS + 20) {
            big.push_str(&format!("line {i}\n"));
        }
        std::fs::write(dir.join("Cargo.lock"), "version = 4\n").expect("write");
        std::fs::write(dir.join("big.txt"), big).expect("write");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "a lockfile and a big file"]);
        let out = changes(&dir, "scratch", None, None, false).expect("a range");
        let files = out["files"].as_array().expect("files");
        let lock = files
            .iter()
            .find(|f| f["path"] == json!("Cargo.lock"))
            .unwrap_or_else(|| panic!("no lockfile row: {out}"));
        // Folded is why the card starts closed, not that there is nothing to open: both files
        // still carry their hunks, so the card's `+` has rows to show.
        assert_eq!(lock["folded"], json!("generated"), "{out}");
        assert_eq!(lock["hunks"].as_array().map(|h| h.len()), Some(1), "{out}");
        let big = files
            .iter()
            .find(|f| f["path"] == json!("big.txt"))
            .unwrap_or_else(|| panic!("no big row: {out}"));
        assert_eq!(big["folded"], json!("large"), "{out}");
        assert_eq!(big["hunks"].as_array().map(|h| h.len()), Some(1), "{out}");
        assert_eq!(big["truncated"], json!(true), "{out}");
        assert_eq!(big["added"], json!((LARGE_FILE_ROWS + 20) as u64), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_hunk_carries_gits_function_heading_and_the_new_side_numbers() {
        let dir = scratch("hunk");
        let mut text = String::new();
        text.push_str("fn first() {\n");
        for i in 0..40 {
            text.push_str(&format!("    let v{i} = {i};\n"));
        }
        text.push_str("}\n");
        std::fs::write(dir.join("code.rs"), &text).expect("write");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["checkout", "-q", "main"]);
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "a file with a function"]);
        // The file is on the base, so the range reads one changed line and git names its function;
        // a file created inside the range is one whole-file add hunk with no heading at all.
        run(&["checkout", "-q", "-b", "work"]);
        let changed = text.replace("    let v20 = 20;\n", "    let v20 = 21;\n");
        std::fs::write(dir.join("code.rs"), changed).expect("write");
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "one line inside the function"]);
        let out = changes(&dir, "scratch", None, None, false).expect("a range");
        let file = out["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == json!("code.rs"))
            .unwrap_or_else(|| panic!("no code.rs: {out}"));
        let hunk = &file["hunks"][0];
        assert_eq!(hunk["heading"], json!("fn first() {"), "{out}");
        assert_eq!(hunk["new_start"], json!(19), "{out}");
        let lines = hunk["lines"].as_array().expect("lines");
        let del = lines
            .iter()
            .find(|l| l["op"] == json!("del"))
            .unwrap_or_else(|| panic!("no del row: {out}"));
        assert_eq!(del["old"], json!(22), "{out}");
        assert_eq!(del["new"], Value::Null, "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_hunks_in_one_file_keep_both_headers_and_their_own_numbers() {
        // A file whose changes are 25 lines apart is two hunks. The second hunk's header is its
        // own: a parser that swallows it counts the second hunk on from the first, and every
        // number after it is wrong.
        let dir = scratch("two-hunks");
        let mut text = String::new();
        for i in 1..=60 {
            text.push_str(&format!("    let v{i} = {i};\n"));
        }
        std::fs::write(dir.join("far.rs"), &text).expect("write");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["checkout", "-q", "main"]);
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "a file with room for two hunks"]);
        // On the base, so the range is the two changed lines and not a whole new file.
        run(&["checkout", "-q", "-b", "work"]);
        let changed = text
            .replace("    let v5 = 5;\n", "    let v5 = 50;\n")
            .replace("    let v30 = 30;\n", "    let v30 = 300;\n");
        std::fs::write(dir.join("far.rs"), changed).expect("write");
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "two changes, far apart"]);

        let out = changes(&dir, "scratch", None, None, false).expect("a range");
        let file = out["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == json!("far.rs"))
            .unwrap_or_else(|| panic!("no far.rs: {out}"));
        let hunks = file["hunks"].as_array().expect("hunks");
        assert_eq!(
            hunks.len(),
            2,
            "one hunk per change, not one glued pair: {out}"
        );
        assert_eq!(hunks[0]["new_start"], json!(2), "{out}");
        assert_eq!(hunks[1]["new_start"], json!(27), "{out}");
        let second = hunks[1]["lines"].as_array().expect("lines");
        // The second hunk's first row is line 27 on both sides, and its change is line 30.
        assert_eq!(second[0]["op"], json!("context"), "{out}");
        assert_eq!(second[0]["old"], json!(27), "{out}");
        assert_eq!(second[0]["new"], json!(27), "{out}");
        let del = second
            .iter()
            .find(|l| l["op"] == json!("del"))
            .unwrap_or_else(|| panic!("no del row in the second hunk: {out}"));
        assert_eq!(del["old"], json!(30), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn one_file_is_refetched_with_its_hunks_and_a_path_outside_the_tree_is_refused() {
        let dir = scratch("file");
        let sha = rev(&dir, "HEAD", "commit").expect("HEAD");
        let out = file(&dir, "scratch", &sha, "b.txt", false).expect("one file");
        assert_eq!(out["hunks"].as_array().map(|h| h.len()), Some(1), "{out}");
        assert_eq!(out["hunks"][0]["lines"][0]["text"], json!("two"), "{out}");
        let why = file(&dir, "scratch", &sha, "../etc/passwd", false).expect_err("outside");
        assert!(why.contains("not a path"), "{why}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
