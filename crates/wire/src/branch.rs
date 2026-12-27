//! A worktree's branch read against its base: what it changed, file by file, as the hunks a tool
//! fence already carries ([`crate::contract::Hunk`], [`crate::contract::DiffLine`]) - so a chat's
//! card, the TUI's pane and a note on a line all name a line the same way. One reader for every
//! head (`docs/diff-notes.md` §2 D1), and `leticode_diff` reads its base through it too.
//!
//! It runs `git` and nothing else. Every answer of the user's configuration that would change WHAT
//! is read is turned off by flag, because the reader inherits the environment of the daemon or the
//! head that called it.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::contract::{BranchDiff, BranchFile, DiffLine, Hunk};

/// Lines of unchanged text either side of a change: git's `-U3`, the number every other diff here
/// cuts at.
pub const CONTEXT: u32 = 3;

/// The most changed lines whose hunks travel in one answer, over every file.
pub const MAX_TOTAL_LINES: u64 = 40_000;

/// The most changed lines one file may have and still carry its hunks; over it, the file keeps its
/// counts and says `truncated`.
pub const MAX_FILE_LINES: u64 = 5_000;

/// A line's text is cut here with `…`: the tool fence's own number.
pub const MAX_LINE_CHARS: usize = 400;

/// The most patch text read before git is killed and the answer says `truncated`.
pub const PATCH_BYTES: usize = 16 << 20;

/// How long one `git diff` may run before it is killed.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The base candidates when the branch has no upstream, in the order ties keep.
const BASES: [&str; 4] = ["main", "master", "origin/main", "origin/master"];

/// What one answer may hold. [`Limits::default`] is what every head reads with; a test names
/// smaller ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Changed lines over every file whose hunks travel ([`MAX_TOTAL_LINES`]).
    pub total_lines: u64,
    /// Changed lines one file may have and still carry its hunks ([`MAX_FILE_LINES`]).
    pub file_lines: u64,
    /// Where a line's text is cut ([`MAX_LINE_CHARS`]).
    pub line_chars: usize,
    /// Where the patch is cut and git killed ([`PATCH_BYTES`]).
    pub patch_bytes: usize,
    /// How long one `git diff` may run ([`DEADLINE`]).
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            total_lines: MAX_TOTAL_LINES,
            file_lines: MAX_FILE_LINES,
            line_chars: MAX_LINE_CHARS,
            patch_bytes: PATCH_BYTES,
            deadline: DEADLINE,
        }
    }
}

/// Why a worktree could not be read. Each is a sentence a route answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// No repository here, or one with no commit yet.
    NotARespository,
    /// The branch has no upstream, and none of [`BASES`] is there.
    NoBase,
    /// The base shares no history with the branch.
    NoMergeBase { base: String },
    /// git refused, or could not run: what was asked, and why.
    Git { asked: &'static str, why: String },
}

impl ReadError {
    /// The sentence a route answers with.
    pub fn sentence(&self) -> String {
        match self {
            ReadError::NotARespository => {
                "not a git repository, or a repository with no commit yet".to_string()
            }
            ReadError::NoBase => {
                "no base to compare against: the branch has no upstream and there \\
                 is no main, master, origin/main or origin/master"
                    .to_string()
            }
            ReadError::NoMergeBase { base } => {
                format!("the branch shares no history with its base `{base}`")
            }
            ReadError::Git { asked, why } => {
                format!("`git {asked}` did not answer: {why}")
            }
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence())
    }
}

/// git's answer to a command that did not run to success.
struct Refused {
    asked: &'static str,
    /// git ran and exited non-zero; `false` when it could not be run at all.
    ran: bool,
    why: String,
}

impl From<Refused> for ReadError {
    fn from(f: Refused) -> ReadError {
        ReadError::Git {
            asked: f.asked,
            why: f.why,
        }
    }
}

/// The base a branch is read against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub name: String,
    /// `upstream`, or `branch` for one of [`BASES`].
    pub from: &'static str,
}

/// `git` in `dir`, set to read the same thing on every box: no prompt, one locale, the two
/// settings that would change what a diff shows, and none of the environment that would point it
/// at another repository than `dir`.
fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        // A path is a path: a `*` in a file's name is not a pattern.
        .arg("--literal-pathspecs")
        .args(["-c", "diff.interHunkContext=0", "-c", "diff.relative=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .args(args)
        .stdin(Stdio::null());
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

fn status_word(status: &ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "signal".to_string(), |c| c.to_string())
}

/// One command to the end: its output, or git's complaint.
fn run(cmd: &mut Command, asked: &'static str) -> Result<Output, Refused> {
    let out = cmd.output().map_err(|e| Refused {
        asked,
        ran: false,
        why: e.to_string(),
    })?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let why = if said.is_empty() {
            format!("exit status {}", status_word(&out.status))
        } else {
            said
        };
        return Err(Refused {
            asked,
            ran: true,
            why,
        });
    }
    Ok(out)
}

/// One command's stdout, trimmed.
fn text_of(dir: &Path, asked: &'static str, args: &[&str]) -> Result<String, Refused> {
    run(&mut git_command(dir, args), asked)
        .map(|out| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The commit `HEAD` names. git refusing here means there is no repository, or no commit yet.
fn head(dir: &Path) -> Result<String, ReadError> {
    match text_of(
        dir,
        "rev-parse",
        &["rev-parse", "--verify", "HEAD^{commit}"],
    ) {
        Ok(h) => Ok(h),
        Err(f) if f.ran => Err(ReadError::NotARespository),
        Err(f) => Err(f.into()),
    }
}

/// Whether `rev` names a commit that is there.
fn resolves(dir: &Path, rev: &str) -> Result<bool, ReadError> {
    let spec = format!("{rev}^{{commit}}");
    match run(
        &mut git_command(dir, &["rev-parse", "--verify", "--quiet", &spec]),
        "rev-parse",
    ) {
        Ok(_) => Ok(true),
        Err(f) if f.ran => Ok(false),
        Err(f) => Err(f.into()),
    }
}

/// Whether `older` is an ancestor of `newer`.
fn ancestor(dir: &Path, older: &str, newer: &str) -> Result<bool, ReadError> {
    match run(
        &mut git_command(dir, &["merge-base", "--is-ancestor", older, newer]),
        "merge-base",
    ) {
        Ok(_) => Ok(true),
        Err(f) if f.ran => Ok(false),
        Err(f) => Err(f.into()),
    }
}

/// [`base`], with the merge base when the base is one of [`BASES`]: empty for an upstream, whose
/// merge base is asked for once it is known to be the base.
fn base_with_merge_base(dir: &Path) -> Result<(Base, String), ReadError> {
    if let Ok(up) = text_of(
        dir,
        "rev-parse",
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    ) && !up.is_empty()
    {
        return Ok((
            Base {
                name: up,
                from: "upstream",
            },
            String::new(),
        ));
    }
    let mut existing: Vec<&'static str> = Vec::new();
    for name in BASES {
        if resolves(dir, name)? {
            existing.push(name);
        }
    }
    let Some(first) = existing.first().copied() else {
        return Err(ReadError::NoBase);
    };
    let mut newest: Option<(&'static str, String)> = None;
    for name in existing {
        let Ok(mb) = text_of(dir, "merge-base", &["merge-base", "HEAD", name]) else {
            continue;
        };
        if mb.is_empty() {
            continue;
        }
        let newer = match &newest {
            None => true,
            // A later candidate wins only on a STRICTLY newer merge base: a tie keeps the earlier.
            Some((_, cur)) => cur != &mb && ancestor(dir, cur, &mb)?,
        };
        if newer {
            newest = Some((name, mb));
        }
    }
    let Some((name, mb)) = newest else {
        return Err(ReadError::NoMergeBase {
            base: first.to_string(),
        });
    };
    Ok((
        Base {
            name: name.to_string(),
            from: "branch",
        },
        mb,
    ))
}

/// The base a worktree's branch is read against (`docs/diff-notes.md` §2 D2): its upstream when it
/// has one, else the one of `main`, `master`, `origin/main` and `origin/master` whose merge base
/// with `HEAD` is the newest.
pub fn base(dir: &Path) -> Result<Base, ReadError> {
    base_with_merge_base(dir).map(|(base, _)| base)
}

/// The commit `HEAD` names now: what [`read`] named, and what a note on a line is anchored to.
pub fn head_of(dir: &Path) -> Result<String, ReadError> {
    head(dir)
}

/// The branch at `dir`, read against its base, within [`Limits::default`].
pub fn read(dir: &Path) -> Result<BranchDiff, ReadError> {
    read_with(dir, &Limits::default())
}

/// One file's counts as `--numstat` gives them: `-` on both sides for a binary file.
struct Count {
    added: Option<u64>,
    removed: Option<u64>,
    path: String,
}

/// `git diff --numstat -z`'s output: `added`, a tab, `removed`, a tab, the path, a NUL - per file.
fn counts_of(out: &[u8]) -> Vec<Count> {
    out.split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| {
            let e = String::from_utf8_lossy(e).into_owned();
            let mut fields = e.splitn(3, '\t');
            let count = |s: &str| s.parse::<u64>().ok();
            let added = fields.next().and_then(count);
            let removed = fields.next().and_then(count);
            let path = fields.next().unwrap_or_default().to_string();
            Count {
                added,
                removed,
                path,
            }
        })
        .collect()
}

/// `git diff --name-status -z`'s output: a status letter and a path, per file, as two NUL-ended
/// fields. Only the three words the contract names travel; a type change is a modification.
fn statuses_of(out: &[u8]) -> HashMap<String, &'static str> {
    let mut fields = out.split(|b| *b == 0).filter(|e| !e.is_empty());
    let mut map = HashMap::new();
    while let (Some(letter), Some(path)) = (fields.next(), fields.next()) {
        let word = match letter {
            b"A" => "added",
            b"D" => "deleted",
            _ => "modified",
        };
        map.insert(String::from_utf8_lossy(path).into_owned(), word);
    }
    map
}

/// [`read`] within `limits`.
pub fn read_with(dir: &Path, limits: &Limits) -> Result<BranchDiff, ReadError> {
    let head = head(dir)?;
    let branch = text_of(dir, "rev-parse", &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let (base, found) = base_with_merge_base(dir)?;
    // An upstream's merge base was not asked for yet; the candidates' were.
    let merge_base = if !found.is_empty() {
        found
    } else {
        match text_of(dir, "merge-base", &["merge-base", "HEAD", &base.name]) {
            Ok(mb) if !mb.is_empty() => mb,
            Ok(_) => return Err(ReadError::NoMergeBase { base: base.name }),
            Err(f) if f.ran => return Err(ReadError::NoMergeBase { base: base.name }),
            Err(f) => return Err(f.into()),
        }
    };
    let range = format!("{merge_base}..{head}");
    let commits: u64 = text_of(dir, "rev-list", &["rev-list", "--count", &range])?
        .parse()
        .unwrap_or(0);
    let counts = counts_of(
        &run(
            &mut git_command(
                dir,
                &[
                    "diff",
                    "--numstat",
                    "-z",
                    "--no-renames",
                    &merge_base,
                    &head,
                    "--",
                ],
            ),
            "diff",
        )?
        .stdout,
    );
    let statuses = statuses_of(
        &run(
            &mut git_command(
                dir,
                &[
                    "diff",
                    "--name-status",
                    "-z",
                    "--no-renames",
                    &merge_base,
                    &head,
                    "--",
                ],
            ),
            "diff",
        )?
        .stdout,
    );

    // Every file is listed with its whole counts. A file's hunks travel while the running total of
    // changed lines stays inside the budget; the rest keep their counts and say `truncated`.
    let mut total = 0u64;
    let mut travelling: Vec<usize> = Vec::new();
    let mut files: Vec<BranchFile> = Vec::new();
    let (mut added, mut removed, mut truncated) = (0u64, 0u64, false);
    for (i, c) in counts.iter().enumerate() {
        let binary = c.added.is_none() || c.removed.is_none();
        let (a, r) = if binary {
            (0, 0)
        } else {
            (c.added.unwrap_or(0), c.removed.unwrap_or(0))
        };
        added += a;
        removed += r;
        let lines = a.saturating_add(r);
        let travels = !binary && lines <= limits.file_lines && total + lines <= limits.total_lines;
        if travels {
            total += lines;
            travelling.push(i);
        } else {
            truncated |= !binary;
        }
        files.push(BranchFile {
            path: c.path.clone(),
            status: statuses.get(c.path.as_str()).copied().unwrap_or("modified"),
            added: a,
            removed: r,
            binary,
            truncated: !binary && !travels,
            hunks: Vec::new(),
        });
    }

    if !travelling.is_empty() {
        let unified = format!("--unified={CONTEXT}");
        let mut args: Vec<&str> = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &unified,
            &merge_base,
            &head,
            "--",
        ];
        let paths: Vec<&str> = travelling
            .iter()
            .map(|&i| counts[i].path.as_str())
            .collect();
        args.extend(paths);
        let (bytes, cut_short) = patch_of(dir, &args, limits.patch_bytes, limits.deadline)?;
        truncated |= cut_short;
        let sections = hunks_of(&String::from_utf8_lossy(&bytes), limits.line_chars);
        // git lists a pathspec-limited diff in the order of the whole one, so the nth section is
        // the nth travelling file. A section the cut reached may be short, and a file whose
        // section never came has no hunks here.
        for (i, at) in travelling.iter().enumerate() {
            let f = &mut files[*at];
            match sections.get(i) {
                Some(hunks) => {
                    f.hunks = hunks.clone();
                    f.truncated = cut_short && i + 1 == sections.len();
                }
                None => f.truncated = true,
            }
        }
    }

    Ok(BranchDiff {
        worktree: dir.display().to_string(),
        branch,
        base: base.name,
        base_from: base.from,
        merge_base,
        head,
        commits,
        added,
        removed,
        truncated,
        files,
    })
}

/// The patch `args` ask for, read through a pipe: cut at `cap` bytes, or when `deadline` passes,
/// and git is killed either way. `true` says it was cut.
fn patch_of(
    dir: &Path,
    args: &[&str],
    cap: usize,
    deadline: Duration,
) -> Result<(Vec<u8>, bool), ReadError> {
    let asked = "diff";
    let mut child = git_command(dir, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Refused {
            asked,
            ran: false,
            why: e.to_string(),
        })?;
    let mut pipe = child.stdout.take().expect("piped above");
    let child = Arc::new(Mutex::new(child));
    let done = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (child, done, killed) = (Arc::clone(&child), Arc::clone(&done), Arc::clone(&killed));
        std::thread::spawn(move || {
            let until = Instant::now() + deadline;
            while Instant::now() < until && !done.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if !done.load(Ordering::SeqCst) {
                killed.store(true, Ordering::SeqCst);
                if let Ok(mut c) = child.lock() {
                    let _ = c.kill();
                }
            }
        })
    };
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let mut cut = false;
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                cut = true;
                break;
            }
        };
        if out.len() + n > cap {
            let keep = cap - out.len();
            out.extend_from_slice(&buf[..keep]);
            cut = true;
            if let Ok(mut c) = child.lock() {
                let _ = c.kill();
            }
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    drop(pipe);
    let status = {
        let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
        c.wait()
    };
    done.store(true, Ordering::SeqCst);
    let _ = watchdog.join();
    let status = status.map_err(|e| Refused {
        asked,
        ran: false,
        why: e.to_string(),
    })?;
    if killed.load(Ordering::SeqCst) {
        cut = true;
    }
    if !cut && !status.success() {
        return Err(Refused {
            asked,
            ran: true,
            why: format!("exit status {}", status_word(&status)),
        }
        .into());
    }
    Ok((out, cut))
}

/// The hunks of one patch, one list per `diff --git` section, in the patch's order.
///
/// A hunk is read by the counts in its header, never by what its lines look like: the header says
/// how many old and new lines follow and the body is exactly that many, so a removed line whose
/// text begins `-- ` is a removed line, and an empty line where an editor stripped a context
/// line's space is context (`rano::patch` states the same rule). A body that stops before the
/// counts are met is a patch cut short, and the hunk keeps the whole lines that came.
pub(crate) fn hunks_of(text: &str, line_chars: usize) -> Vec<Vec<Hunk>> {
    let lines: Vec<&str> = text.lines().collect();
    let mut files: Vec<Vec<Hunk>> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("diff --git ") {
            files.push(Vec::new());
            i += 1;
            continue;
        }
        let Some((old_start, old_lines, new_start, new_lines)) = hunk_header(lines[i]) else {
            i += 1;
            continue;
        };
        let Some(file) = files.last_mut() else {
            i += 1;
            continue;
        };
        let mut out: Vec<DiffLine> = Vec::new();
        // A side with no lines says 0 on the header, and numbers its first line one past that.
        let (mut old_left, mut new_left) = (old_lines, new_lines);
        let (mut old_at, mut new_at) = (
            old_start + usize::from(old_lines == 0),
            new_start + usize::from(new_lines == 0),
        );
        i += 1;
        while old_left > 0 || new_left > 0 {
            let Some(l) = lines.get(i) else { break };
            let (op, old, new) = match l.as_bytes().first() {
                Some(b'+') if new_left > 0 => {
                    new_left -= 1;
                    new_at += 1;
                    ("add", None, Some(new_at - 1))
                }
                Some(b'-') if old_left > 0 => {
                    old_left -= 1;
                    old_at += 1;
                    ("del", Some(old_at - 1), None)
                }
                // `\ No newline at end of file` belongs to the line above it.
                Some(b'\\') => {
                    i += 1;
                    continue;
                }
                Some(b' ') | None if old_left > 0 && new_left > 0 => {
                    old_left -= 1;
                    new_left -= 1;
                    old_at += 1;
                    new_at += 1;
                    ("context", Some(old_at - 1), Some(new_at - 1))
                }
                _ => break,
            };
            out.push(DiffLine {
                op,
                old: old.map(|n| n as u64),
                new: new.map(|n| n as u64),
                text: cut(l.get(1..).unwrap_or(""), line_chars),
            });
            i += 1;
        }
        file.push(Hunk {
            old_start: old_start as u64,
            old_lines: old_lines as u64,
            new_start: new_start as u64,
            new_lines: new_lines as u64,
            lines: out,
        });
    }
    files
}

/// `@@ -a,b +c,d @@`, with or without the counts and with whatever heading follows the second `@@`.
fn hunk_header(l: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = l.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let ((old_start, old_lines), (new_start, new_lines)) = (range(old)?, range(new)?);
    Some((old_start, old_lines, new_start, new_lines))
}

/// `-a` is one line; `-a,b` is `b` lines from `a`.
fn range(s: &str) -> Option<(usize, usize)> {
    match s.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

/// A line cut at `max` characters with `…`.
pub(crate) fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut s: String = text.chars().take(max).collect();
    s.push('…');
    s
}

/// One file as a revision holds it: `git show <rev>:<path>`.
pub(crate) fn show(dir: &Path, rev: &str, path: &str) -> Result<String, ReadError> {
    let spec = format!("{rev}:{path}");
    text_of(dir, "show", &["show", &spec]).map_err(Into::into)
}

/// A test repository: a base, a branch, and the four kinds of change.
#[cfg(test)]
pub(crate) mod fixture {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(crate) struct Repo(PathBuf);

    impl Repo {
        pub(crate) fn dir(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One git invocation in the fixture, its stdout trimmed; a refusal fails the test.
    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "letibot fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@letibot.invalid")
            .env("GIT_COMMITTER_NAME", "letibot fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@letibot.invalid")
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    pub(crate) fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).expect("write");
    }

    pub(crate) fn commit(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("letibot-wire-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A repository with one commit on `topic` and nothing a base could be.
    pub(crate) fn bare(tag: &str) -> Repo {
        let dir = temp(tag);
        git(&dir, &["init", "-q", "--initial-branch=topic", "."]);
        write(&dir, "only.txt", "one\n");
        commit(&dir, "the only commit");
        Repo(dir)
    }

    /// `main` at A; `origin/main` at B, A's child; `topic` at C, cut from B. The branch changes
    /// `a.txt` in two places, adds `new.txt` and `nonl.txt` (no newline at its end), deletes
    /// `del.txt` and changes the binary `bin.dat`. Local `main` is left STALE at A: the state of
    /// the operator's main checkout on lab2x1 when this was written.
    pub(crate) fn branched(tag: &str) -> Repo {
        let dir = temp(tag);
        git(&dir, &["init", "-q", "--initial-branch=main", "."]);
        // `origin` has to exist as a remote for `@{upstream}` to resolve `origin/main`.
        git(&dir, &["remote", "add", "origin", "."]);
        let mut a = String::new();
        for i in 1..=20u32 {
            a.push_str(&format!("l{i:02}\n"));
        }
        write(&dir, "a.txt", &a);
        write(&dir, "del.txt", "gone\nline2\n");
        write(&dir, "keep.txt", "same\n");
        std::fs::write(dir.join("bin.dat"), b"\x00\x01\x02base\x00\x00\x00").expect("write");
        commit(&dir, "base");
        let stale = git(&dir, &["rev-parse", "HEAD"]);
        write(&dir, "keep.txt", "same\nsecond\n");
        commit(&dir, "main moves");
        let published = git(&dir, &["rev-parse", "HEAD"]);
        git(
            &dir,
            &["update-ref", "refs/remotes/origin/main", &published],
        );
        git(&dir, &["checkout", "-q", "-b", "topic"]);
        let mut lines: Vec<String> = Vec::new();
        for i in 1..=20u32 {
            if i == 18 {
                continue;
            }
            lines.push(if i == 20 {
                "l20 changed".to_string()
            } else {
                format!("l{i:02}")
            });
            if i == 7 {
                lines.push("l07 and a half".to_string());
            }
        }
        write(&dir, "a.txt", &(lines.join("\n") + "\n"));
        write(&dir, "new.txt", "hello\n");
        write(&dir, "nonl.txt", "no newline");
        std::fs::remove_file(dir.join("del.txt")).expect("remove del.txt");
        std::fs::write(dir.join("bin.dat"), b"\x00\x01\x03changed\x00\x00\x00").expect("write");
        commit(&dir, "topic");
        git(&dir, &["branch", "-f", "main", &stale]);
        Repo(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Described, DiffLine, check};

    fn line(op: &'static str, old: Option<u64>, new: Option<u64>, text: &str) -> DiffLine {
        DiffLine {
            op,
            old,
            new,
            text: text.to_string(),
        }
    }

    /// Every file with its counts and status, and hunks whose numbers are the file's own: the
    /// inserted line is new 8, the removed one old 18, the context lines have both numbers.
    #[test]
    fn a_branch_is_read_against_the_newest_merge_base() {
        let repo = fixture::branched("branch-read");
        let diff = read(repo.dir()).expect("the branch reads");
        let published = fixture::git(repo.dir(), &["rev-parse", "origin/main"]);
        let head = fixture::git(repo.dir(), &["rev-parse", "HEAD"]);
        assert_eq!(diff.branch, "topic");
        // Local `main` is a commit behind `origin/main`, so its merge base is the older one.
        assert_eq!(diff.base, "origin/main");
        assert_eq!(diff.base_from, "branch");
        assert_eq!(diff.merge_base, published);
        assert_eq!(diff.head, head);
        assert_eq!(diff.commits, 1);
        assert_eq!(diff.worktree, repo.dir().display().to_string());
        assert!(!diff.truncated, "{diff:?}");
        let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            ["a.txt", "bin.dat", "del.txt", "new.txt", "nonl.txt"]
        );
        assert_eq!((diff.added, diff.removed), (4, 4));

        let a = &diff.files[0];
        assert_eq!(
            (a.status, a.added, a.removed, a.binary, a.truncated),
            ("modified", 2, 2, false, false)
        );
        let range = |h: &Hunk| (h.old_start, h.old_lines, h.new_start, h.new_lines);
        assert_eq!(
            a.hunks.iter().map(range).collect::<Vec<_>>(),
            [(5, 6, 5, 7), (15, 6, 16, 5)]
        );
        assert_eq!(
            a.hunks[0].lines,
            [
                line("context", Some(5), Some(5), "l05"),
                line("context", Some(6), Some(6), "l06"),
                line("context", Some(7), Some(7), "l07"),
                line("add", None, Some(8), "l07 and a half"),
                line("context", Some(8), Some(9), "l08"),
                line("context", Some(9), Some(10), "l09"),
                line("context", Some(10), Some(11), "l10"),
            ]
        );
        assert_eq!(
            a.hunks[1].lines,
            [
                line("context", Some(15), Some(16), "l15"),
                line("context", Some(16), Some(17), "l16"),
                line("context", Some(17), Some(18), "l17"),
                line("del", Some(18), None, "l18"),
                line("context", Some(19), Some(19), "l19"),
                line("del", Some(20), None, "l20"),
                line("add", None, Some(20), "l20 changed"),
            ]
        );

        let bin = &diff.files[1];
        assert_eq!(
            (bin.binary, bin.status, bin.added, bin.removed),
            (true, "modified", 0, 0)
        );
        assert!(bin.hunks.is_empty() && !bin.truncated, "{bin:?}");
        let del = &diff.files[2];
        assert_eq!(
            (del.status, del.removed, del.added, del.hunks.len()),
            ("deleted", 2, 0, 1)
        );
        assert_eq!(
            (
                del.hunks[0].old_start,
                del.hunks[0].old_lines,
                del.hunks[0].new_start,
                del.hunks[0].new_lines
            ),
            (1, 2, 0, 0)
        );
        assert_eq!(
            del.hunks[0].lines,
            [
                line("del", Some(1), None, "gone"),
                line("del", Some(2), None, "line2")
            ]
        );
        let new = &diff.files[3];
        assert_eq!((new.status, new.added, new.removed), ("added", 1, 0));
        assert_eq!(
            new.hunks,
            [Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                lines: vec![line("add", None, Some(1), "hello")],
            }]
        );
        assert_eq!(
            diff.files[4].hunks[0].lines,
            [line("add", None, Some(1), "no newline")]
        );

        // And the answer is the contract's shape, key for key, and its file's type is one a
        // reader can look up by name.
        check("BranchDiff", &diff.to_value()).unwrap_or_else(|e| panic!("{e}"));
        assert!(crate::contract::find("BranchFile").is_some());
    }

    /// The upstream is the base by convention, whichever way the other branches stand.
    #[test]
    fn an_upstream_is_the_base_however_the_other_branches_stand() {
        let repo = fixture::branched("branch-upstream");
        fixture::git(
            repo.dir(),
            &["branch", "--set-upstream-to=origin/main", "topic"],
        );
        let diff = read(repo.dir()).expect("the branch reads");
        assert_eq!(
            (diff.base.as_str(), diff.base_from),
            ("origin/main", "upstream")
        );
        // Even the stale local `main`, when that is what the branch tracks.
        fixture::git(repo.dir(), &["branch", "--set-upstream-to=main", "topic"]);
        let diff = read(repo.dir()).expect("the branch reads again");
        let stale = fixture::git(repo.dir(), &["rev-parse", "main"]);
        assert_eq!((diff.base.as_str(), diff.base_from), ("main", "upstream"));
        assert_eq!(diff.merge_base, stale);
        assert_eq!(
            base(repo.dir()),
            Ok(Base {
                name: "main".into(),
                from: "upstream"
            })
        );
    }

    /// A folder that is no repository and a branch with no base are two different sentences:
    /// *nothing changed* and *nobody looked* are different answers.
    #[test]
    fn no_repository_and_no_base_are_two_sentences() {
        let dir = std::env::temp_dir().join(format!("letibot-wire-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        assert_eq!(read(&dir), Err(ReadError::NotARespository));
        assert_eq!(head_of(&dir), Err(ReadError::NotARespository));
        assert!(
            ReadError::NotARespository
                .sentence()
                .contains("no commit yet")
        );
        std::fs::remove_dir_all(&dir).ok();

        let repo = fixture::bare("branch-nobase");
        assert_eq!(read(repo.dir()), Err(ReadError::NoBase));
        let said = ReadError::NoBase.sentence();
        assert!(said.contains("origin/main"), "{said}");
    }

    /// A file over the line budget keeps its counts and says its hunks are not there; the rest
    /// of the branch still travels.
    #[test]
    fn a_file_over_the_line_budget_keeps_its_counts_and_says_so() {
        let repo = fixture::branched("branch-budget");
        let big: String = (0..20).map(|i| format!("line {i}\n")).collect();
        fixture::write(repo.dir(), "big.txt", &big);
        fixture::commit(repo.dir(), "big");
        let limits = Limits {
            file_lines: 10,
            ..Limits::default()
        };
        let diff = read_with(repo.dir(), &limits).expect("the branch reads");
        let big = diff
            .files
            .iter()
            .find(|f| f.path == "big.txt")
            .expect("listed");
        assert_eq!(
            (big.added, big.removed, big.truncated, big.hunks.len()),
            (20, 0, true, 0)
        );
        assert!(diff.truncated);
        assert_eq!(diff.files[0].hunks.len(), 2, "a.txt still travels");
        assert_eq!(diff.added, 24);
        // Over every file together: a.txt's four lines are over it, and the files after it are
        // counted against what is left.
        let limits = Limits {
            total_lines: 3,
            ..Limits::default()
        };
        let diff = read_with(repo.dir(), &limits).expect("reads again");
        let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "a.txt", "big.txt", "bin.dat", "del.txt", "new.txt", "nonl.txt"
            ]
        );
        assert!(
            diff.files[0].truncated && diff.files[0].hunks.is_empty(),
            "a.txt"
        );
        assert_eq!(
            diff.files[3].hunks.len(),
            1,
            "del.txt's two lines fit in what is left"
        );
        assert_eq!(diff.files[4].hunks.len(), 1, "and new.txt's one");
        assert!(diff.files[5].truncated, "nonl.txt is one line over");
    }

    /// A hunk is read by the counts in its header, not by what its lines look like: a removed
    /// line that begins `-- `, an empty added line, and a hunk the text cuts short.
    #[test]
    fn a_patch_is_read_by_its_counts_not_by_its_look() {
        let patch = "diff --git a/x.rs b/x.rs\n\
                     new file mode 100644\n\
                     index 0000000..1111111\n\
                     --- /dev/null\n\
                     +++ b/x.rs\n\
                     @@ -0,0 +1,3 @@ fn main() {\n\
                     +-- not a header\n\
                     +\n\
                     +last\n\
                     \\ No newline at end of file\n\
                     diff --git a/y.rs b/y.rs\n\
                     --- a/y.rs\n\
                     +++ b/y.rs\n\
                     @@ -4,2 +4,2 @@\n\
                     -four\n\
                     +four changed\n";
        let files = hunks_of(patch, MAX_LINE_CHARS);
        assert_eq!(files.len(), 2, "one list per `diff --git` section");
        assert_eq!(
            files[0],
            [Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 3,
                lines: vec![
                    line("add", None, Some(1), "-- not a header"),
                    line("add", None, Some(2), ""),
                    line("add", None, Some(3), "last"),
                ],
            }]
        );
        // The counts say two lines a side and the text ends after one each: that is where it stops.
        assert_eq!(
            files[1],
            [Hunk {
                old_start: 4,
                old_lines: 2,
                new_start: 4,
                new_lines: 2,
                lines: vec![
                    line("del", Some(4), None, "four"),
                    line("add", None, Some(4), "four changed"),
                ],
            }]
        );
        assert_eq!(cut("short", 10), "short");
    }

    /// A line's text is cut at the budget: an anchor is a number, not a minified bundle's line.
    #[test]
    fn a_line_is_cut_at_the_budget() {
        let long = format!("+{}", "x".repeat(MAX_LINE_CHARS + 50));
        let patch = format!("diff --git a/z b/z\n--- a/z\n+++ b/z\n@@ -0,0 +1 @@\n{long}\n");
        let want = format!("{}…", "x".repeat(MAX_LINE_CHARS));
        assert_eq!(
            hunks_of(&patch, MAX_LINE_CHARS)[0][0].lines,
            [line("add", None, Some(1), &want)]
        );
        assert_eq!(cut(&long[1..], 5), "xxxxx…");
    }

    /// The patch is read through a pipe and cut at the byte cap, with git killed: every file the
    /// cut reached keeps its counts and says its hunks are not there.
    #[test]
    fn a_patch_over_the_byte_cap_is_cut_and_the_answer_says_so() {
        let repo = fixture::branched("branch-cap");
        let limits = Limits {
            patch_bytes: 40,
            ..Limits::default()
        };
        let diff = read_with(repo.dir(), &limits).expect("the branch reads");
        assert!(diff.truncated);
        assert_eq!(
            diff.files.len(),
            5,
            "every file is still listed with its counts"
        );
        assert_eq!((diff.added, diff.removed), (4, 4));
        assert!(
            diff.files
                .iter()
                .all(|f| f.hunks.is_empty() && (f.binary || f.truncated)),
            "{diff:?}"
        );
    }
}
