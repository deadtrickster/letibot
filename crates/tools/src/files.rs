//! The lines this session was shown of each file, and what it may therefore change.
//! An `edit` may only replace lines a tool displayed, never their neighbours. One fingerprint per
//! shown line, not an mtime (a `touch` moves it) and not a whole-file digest.
//!
//! The fact belongs to the SESSION and not to the process (R529): a session resumed after a daemon
//! restart, a child restored by `task_resume`, a folded conversation - each still holds what it was
//! shown, so the ledger is written to a journal in the session's own log directory and read back
//! when the session opens. A fold needs nothing of its own: it replaces the conversation, and the
//! runtime the ledger lives on is not the conversation.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::edit::display_lines;

/// The name a ledger's journal has in the session's own log directory
/// ([`crate::files::FileLedger::with_journal`]), beside the other records that outlive a process.
pub const JOURNAL_FILE: &str = "shown-lines.json";

/// The journal's format version. A file another build wrote is IGNORED rather than misread: the
/// fingerprints are this build's own hash, and a file that cannot be read must leave the ledger
/// empty, which refuses an edit rather than licensing one.
const JOURNAL_VERSION: u32 = 1;

/// One line's fingerprint: FNV-1a, written out here rather than taken from `DefaultHasher` because
/// it is PERSISTED. `DefaultHasher::new()` is only promised for the life of a process, so a
/// toolchain upgrade would turn every recorded line into "changed since this session was shown".
fn fp_line(line: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in line.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// What the session was shown of one path, line by line: `table[n - 1]` is line `n`, `Some(fp)` when a
/// tool displayed that line with exactly those bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// Fingerprint of the whole file at the last whole-file fact, which `write`'s staleness check reads:
    /// an overwrite discards everything, so its question is about the whole file.
    pub digest: String,
    pub bytes: usize,
    table: Vec<Option<u64>>,
    /// Lines shown only in part (a clipped prefix, a `column_offset` window): the line's
    /// fingerprint and the byte ranges of it displayed, sorted and merged.
    parts: BTreeMap<usize, (u64, Vec<(usize, usize)>)>,
    /// The lines whose last showing was a search hit rather than a `read` of the file. `edit`'s
    /// refusal reads it: "changed since this session was shown them" is the wrong sentence for a
    /// line the session has never read, and the honest one is "go and read it".
    shown_by_hit: BTreeSet<usize>,
}

/// Where a match of `len` bytes at byte `at` of `text` lies: its first line and the byte column
/// it starts at there, its last line and the byte column it ends at (exclusive) there.
pub fn hit_span(text: &str, at: usize, len: usize) -> (usize, usize, usize, usize) {
    // Both ends are floored to a char boundary once, here: every slice below is taken from them,
    // and an offset a caller computed against another string can land inside a character.
    let at = crate::edit::floor_boundary(text, at);
    let start_of = |b: usize| text[..b].rfind('\n').map_or(0, |i| i + 1);
    let first = text[..at].matches('\n').count() + 1;
    let first_col = at - start_of(at);
    let end = crate::edit::floor_boundary(text, (at + len).min(text.len()));
    // The start of the match's last char: one byte back can land inside a multibyte char.
    let last_byte = crate::edit::floor_boundary(text, end.saturating_sub(1)).max(at);
    let last = text[..last_byte].matches('\n').count() + 1;
    let last_start = start_of(last_byte);
    let line_len = text[last_start..]
        .find('\n')
        .unwrap_or(text.len() - last_start);
    (first, first_col, last, (end - last_start).min(line_len))
}

impl Seen {
    /// May an edit replace lines `first..=last`, given the file's current lines?
    pub fn check(&self, lines: &[&str], first: usize, last: usize) -> Cover {
        let end = lines.get(last.wrapping_sub(1)).map_or(0, |l| l.len());
        self.check_span(lines, first, 0, last, end)
    }

    /// May an edit replace the bytes from column `first_col` of line `first` to column `last_end`
    /// of line `last`? A line shown in part covers a change that lies inside a shown range.
    pub fn check_span(
        &self,
        lines: &[&str],
        first: usize,
        first_col: usize,
        last: usize,
        last_end: usize,
    ) -> Cover {
        for n in first..=last {
            let Some(is) = lines.get(n.wrapping_sub(1)) else {
                return Cover::Never;
            };
            match self.table.get(n - 1) {
                Some(Some(was)) if fp_line(is) == *was => continue,
                Some(Some(_)) => return Cover::Stale,
                _ => {}
            }
            let Some((was, ranges)) = self.parts.get(&n) else {
                // Never stored: the model was never shown what it is replacing.
                return Cover::Never;
            };
            if fp_line(is) != *was {
                return Cover::Stale;
            }
            let a = if n == first { first_col } else { 0 };
            let b = if n == last { last_end } else { is.len() };
            if !ranges.iter().any(|&(x, y)| x <= a && b <= y) {
                return Cover::Never;
            }
        }
        Cover::Covered
    }

    /// Classify EVERY line of `first..=last`, not just the first uncovered one: shown and
    /// unchanged, shown by a `read` and changed, or shown only by a search hit and changed
    /// (R493). A refusal is per line: "changed since this session was shown them" is only
    /// ever true of a line that was shown, and "not been shown" only of one no tool showed.
    pub fn classify_span(
        &self,
        lines: &[&str],
        first: usize,
        first_col: usize,
        last: usize,
        last_end: usize,
    ) -> SpanClass {
        let mut out = SpanClass::default();
        for n in first..=last {
            let Some(is) = lines.get(n.wrapping_sub(1)) else {
                out.never.push(n);
                continue;
            };
            let by_hit = self.shown_by_hit.contains(&n);
            match self.table.get(n - 1) {
                Some(Some(was)) if fp_line(is) == *was => continue,
                Some(Some(_)) => {
                    if by_hit {
                        out.hit_moved.push(n);
                    } else {
                        out.moved.push(n);
                    }
                    continue;
                }
                _ => {}
            }
            let Some((was, ranges)) = self.parts.get(&n) else {
                // Never stored: the model was never shown what it is replacing.
                out.never.push(n);
                continue;
            };
            if fp_line(is) != *was {
                if by_hit {
                    out.hit_moved.push(n);
                } else {
                    out.moved.push(n);
                }
                continue;
            }
            let a = if n == first { first_col } else { 0 };
            let b = if n == last { last_end } else { is.len() };
            if !ranges.iter().any(|&(x, y)| x <= a && b <= y) {
                out.never.push(n);
            }
        }
        out
    }

    /// Bytes `from..to` of line `n` were displayed. A line shown whole by now is moved to the table.
    pub fn mark_part(&mut self, lines: &[&str], n: usize, from: usize, to: usize) {
        let Some(line) = lines.get(n.wrapping_sub(1)) else {
            return;
        };
        self.mark_line_part(n, line, from, to);
    }

    /// The same, from the LINE's own text: a search holds the line and not the file, which is where
    /// a hit on a very long line is cut to a window of it.
    pub fn mark_line_part(&mut self, n: usize, line: &str, from: usize, to: usize) {
        let fp = fp_line(line);
        if matches!(self.table.get(n.wrapping_sub(1)), Some(Some(was)) if *was == fp) {
            return;
        }
        let slot = self.parts.entry(n).or_insert((fp, Vec::new()));
        if slot.0 != fp {
            *slot = (fp, Vec::new());
        }
        slot.1.push((
            crate::edit::floor_boundary(line, from),
            crate::edit::floor_boundary(line, to),
        ));
        slot.1.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (x, y) in slot.1.drain(..) {
            match merged.last_mut() {
                Some(last) if x <= last.1 => last.1 = last.1.max(y),
                _ => merged.push((x, y)),
            }
        }
        if merged
            .first()
            .is_some_and(|&(x, y)| x == 0 && y >= line.len())
        {
            self.parts.remove(&n);
            if self.table.len() < n {
                self.table.resize(n, None);
            }
            self.table[n - 1] = Some(fp);
        } else {
            slot.1 = merged;
        }
    }

    /// Were lines `first..=last` last displayed by a search hit and never by a `read`? True when
    /// at least one of them was, and none of them has a record from a `read` or an edit.
    pub fn last_shown_by_hit(&self, first: usize, last: usize) -> bool {
        let mut any = false;
        for n in first..=last {
            if self.shown_by_hit.contains(&n) {
                any = true;
                continue;
            }
            let shown_by_read = matches!(self.table.get(n.wrapping_sub(1)), Some(Some(_)))
                || self.parts.contains_key(&n);
            if shown_by_read {
                return false;
            }
        }
        any
    }

    /// Move the table across this session's own edit. Lines above the change
    /// keep their numbers, lines below shift by the change's delta, and the
    /// changed span itself is dropped: what is there now is new text.
    pub fn reseat(&mut self, before: &str, after: &str) {
        let span = crate::edit::changed_span(before, after);
        let after_lines = display_lines(after).len();
        let mut out = vec![None; after_lines];
        for old_line in 1..=span.last_before {
            if old_line < span.first {
                out[old_line - 1] = self.table.get(old_line - 1).copied().flatten();
            }
        }
        let delta = span.last_after as isize - span.last_before as isize;
        for old_line in (span.last_before + 1)..=span.before_lines {
            let at = (old_line as isize + delta - 1) as usize;
            if let Some(slot) = out.get_mut(at) {
                *slot = self.table.get(old_line - 1).copied().flatten();
            }
        }
        self.table = out;
        self.shown_by_hit = std::mem::take(&mut self.shown_by_hit)
            .into_iter()
            .filter_map(|n| {
                if n < span.first {
                    Some(n)
                } else if n > span.last_before {
                    Some((n as isize + delta) as usize)
                } else {
                    None
                }
            })
            .filter(|n| *n >= 1 && *n <= after_lines)
            .collect();
        self.parts = std::mem::take(&mut self.parts)
            .into_iter()
            .filter_map(|(n, p)| {
                if n < span.first {
                    Some((n, p))
                } else if n > span.last_before {
                    Some(((n as isize + delta) as usize, p))
                } else {
                    None
                }
            })
            .filter(|(n, _)| *n >= 1 && *n <= after_lines)
            .collect();
    }

    pub fn mark(&mut self, lines: &[&str], first: usize, last: usize) {
        let total = lines.len();
        if first < 1 || last < first || first > total {
            return;
        }
        // A `read` (or this session's own edit) has now shown these lines: whatever a search
        // showed there is no longer the last word about them.
        for n in first..=last {
            self.shown_by_hit.remove(&n);
        }
        let last = last.min(total);
        if self.table.len() < total {
            self.table.resize(total, None);
        }
        for n in first..=last {
            self.table[n - 1] = Some(fp_line(lines[n - 1]));
            self.parts.remove(&n);
        }
    }

    /// The runs of this file the session has READ, as a model reads them: "lines 1-50, 120-140".
    /// A line whose last display was a search hit is not counted: the refusal names those under
    /// their own sentence, and a summary counting them would say "has been shown lines 1-3"
    /// right after "lines 2-3 were last shown by a search hit" (R493, mac1 #4427).
    pub fn describe(&self) -> String {
        let mut runs: Vec<String> = Vec::new();
        let mut run: Option<(usize, usize)> = None;
        for (i, slot) in self.table.iter().enumerate() {
            let shown = slot.is_some() && !self.shown_by_hit.contains(&(i + 1));
            match (run, shown) {
                (None, true) => run = Some((i + 1, i + 1)),
                (Some((a, b)), true) => run = Some((a, b + 1)),
                (Some((a, b)), false) => {
                    runs.push(if a == b {
                        a.to_string()
                    } else {
                        format!("{a}-{b}")
                    });
                    run = None;
                }
                (None, false) => {}
            }
        }
        if let Some((a, b)) = run {
            runs.push(if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            });
        }
        let parts: Vec<String> = self.parts.keys().map(|n| n.to_string()).collect();
        match (runs.is_empty(), parts.is_empty()) {
            (true, true) => "none of it".to_string(),
            (false, true) => format!("lines {}", runs.join(", ")),
            (true, false) => format!("part of line(s) {}", parts.join(", ")),
            (false, false) => format!(
                "lines {} and part of line(s) {}",
                runs.join(", "),
                parts.join(", ")
            ),
        }
    }
}

/// The answer to "may this edit replace these lines".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cover {
    Covered,
    /// No tool displayed those lines.
    Never,
    /// They were displayed, and the bytes there have moved since.
    Stale,
}

/// Where each line of one refused range stands (R493), so a refusal can name each line's
/// own truth instead of the first uncovered line's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpanClass {
    /// Lines no tool displayed, or a display that did not cover them.
    pub never: Vec<usize>,
    /// Lines a `read` (or this session's own edit) displayed whose bytes have moved since.
    pub moved: Vec<usize>,
    /// Lines whose last display was a search hit and whose bytes have moved since.
    pub hit_moved: Vec<usize>,
}

impl SpanClass {
    /// A span no tool has shown: the answer for a path the ledger holds no entry for.
    pub fn never_span(first: usize, last: usize) -> SpanClass {
        SpanClass {
            never: (first..=last).collect(),
            moved: Vec::new(),
            hit_moved: Vec::new(),
        }
    }

    /// Whether every line of the range was shown and is still what was shown.
    pub fn is_covered(&self) -> bool {
        self.never.is_empty() && self.moved.is_empty() && self.hit_moved.is_empty()
    }
}

/// Per-session: the lines shown, per path. Interior mutability because [`crate::runtime::Tool::invoke`]
/// takes `&self`, since tools are values in a registry shared across calls.
#[derive(Debug, Default)]
pub struct FileLedger {
    seen: Mutex<BTreeMap<String, Seen>>,
    /// Where a relative path starts, in the backend's own spelling, and what a leading `~` expands
    /// to. `None` keys every path exactly as it was written (R512).
    root: Option<String>,
    home: Option<String>,
    /// Where the ledger is kept BETWEEN processes (R529), and whether anything has moved since it
    /// was last written there. `None` is a ledger that lives as long as its runtime, which is a
    /// fixture's.
    journal: Option<std::path::PathBuf>,
    dirty: std::sync::atomic::AtomicBool,
}

/// The journal as it is written: every path's record, and the format it was written in.
#[derive(serde::Serialize, serde::Deserialize)]
struct OnDisk {
    version: u32,
    files: BTreeMap<String, DiskSeen>,
}

/// One line shown in part, as the journal holds it: the line, its fingerprint, and the byte ranges
/// of it that were displayed.
type DiskPart = (usize, u64, Vec<(usize, usize)>);

/// One path's record as the journal holds it: the table as its NON-EMPTY rows, so a file the session
/// saw three lines of costs three entries rather than one per line of the file.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct DiskSeen {
    #[serde(default)]
    digest: String,
    #[serde(default)]
    bytes: usize,
    /// `(line, fingerprint)`, one-based: the lines shown whole.
    #[serde(default)]
    rows: Vec<(usize, u64)>,
    /// The lines shown in part, and which bytes of them.
    #[serde(default)]
    parts: Vec<DiskPart>,
    /// The lines whose last showing was a search hit.
    #[serde(default)]
    hits: Vec<usize>,
}

impl From<&Seen> for DiskSeen {
    fn from(s: &Seen) -> Self {
        DiskSeen {
            digest: s.digest.clone(),
            bytes: s.bytes,
            rows: s
                .table
                .iter()
                .enumerate()
                .filter_map(|(i, slot)| slot.map(|fp| (i + 1, fp)))
                .collect(),
            parts: s
                .parts
                .iter()
                .map(|(n, (fp, ranges))| (*n, *fp, ranges.clone()))
                .collect(),
            hits: s.shown_by_hit.iter().copied().collect(),
        }
    }
}

impl From<DiskSeen> for Seen {
    fn from(d: DiskSeen) -> Self {
        let mut table: Vec<Option<u64>> = Vec::new();
        for (n, fp) in d.rows {
            if n >= 1 {
                table.resize(table.len().max(n), None);
                table[n - 1] = Some(fp);
            }
        }
        Seen {
            digest: d.digest,
            bytes: d.bytes,
            table,
            parts: d
                .parts
                .into_iter()
                .filter(|(n, _, _)| *n >= 1)
                .map(|(n, fp, ranges)| (n, (fp, ranges)))
                .collect(),
            shown_by_hit: d.hits.into_iter().filter(|n| *n >= 1).collect(),
        }
    }
}

impl FileLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// A ledger whose keys are resolved paths (R512): a `grep` answers under the workspace-relative
    /// spelling and a model that writes absolute paths (kimi among them) edits the same file as
    /// `/…/x`, so without one resolution a hit never licenses the edit it was for. `root` is the
    /// session's `workspace_path()` - the cwd, not the root, on a whole-host seat - and `home` what
    /// a leading `~` expands to.
    ///
    /// The ROOT is put through [`real_path`] once, here: a workspace reached through a symlink (a
    /// Mac's temp dir, a seat's `/tmp/lbt-<pid>` scratch alias) would otherwise give the relative
    /// and the absolute spelling of one file two keys, which is the one thing this ledger exists to
    /// prevent.
    pub fn under(root: Option<String>, home: Option<String>) -> Self {
        Self {
            seen: Mutex::new(BTreeMap::new()),
            root: root.filter(|r| !r.is_empty()).map(|r| real_path(&r)),
            home: home.filter(|h| !h.is_empty()),
            journal: None,
            dirty: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Keep this ledger in `path` across processes (R529): the file is read here, once, and written
    /// by [`FileLedger::flush`] at the end of every call that showed or changed a line. A session
    /// resumed after a restart, a child restored, or a daemon reopened then holds what it was shown
    /// rather than nothing.
    ///
    /// A file this build cannot read leaves the ledger EMPTY, which refuses an edit rather than
    /// licensing one: that is the direction a cache of facts may fail in.
    pub fn with_journal(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(disk) = serde_json::from_str::<OnDisk>(&text)
            && disk.version == JOURNAL_VERSION
        {
            let restored = disk
                .files
                .into_iter()
                .map(|(k, v)| (k, Seen::from(v)))
                .collect();
            *self.entry() = restored;
        }
        self.journal = Some(path);
        self
    }

    /// Write the ledger to its journal if anything changed since the last write, and forget that it
    /// changed. One call per tool call is the whole of the cost, and a ledger with no journal - every
    /// fixture's - does nothing at all.
    pub fn flush(&self) {
        let Some(path) = self.journal.as_ref() else {
            return;
        };
        if !self.dirty.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let g = self.entry();
        let files = g
            .iter()
            .map(|(k, s)| (k.clone(), DiskSeen::from(s)))
            .collect();
        drop(g);
        let Ok(text) = serde_json::to_string(&OnDisk {
            version: JOURNAL_VERSION,
            files,
        }) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written beside and renamed onto: a reader sees the whole of one write or none of it, and a
        // ledger that cannot be written is merely incomplete, which is the safe direction.
        let temp = path.with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&temp, text.as_bytes()).is_ok() && std::fs::rename(&temp, path).is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }

    /// This call showed or changed a line: the journal is now behind the ledger.
    fn touched(&self) {
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The one key every spelling of a file is filed under: `~` expanded as the backend expands it
    /// (so `~/x` and `/home/<who>/x` agree), a relative path resolved against the workspace root,
    /// and an ABSOLUTE path put through [`real_path`] - a link in a spelling is not a second file.
    /// A relative path with no root to join is kept as written: the cwd is not its root.
    /// Then lexically normalised, so `.`, `..` and empty segments agree.
    pub fn key(&self, path: &str) -> String {
        let home = self.home.as_deref().unwrap_or("");
        let expanded = crate::backend::expand_tilde(path, std::path::Path::new(home));
        match &self.root {
            // The root is resolved once, at [`FileLedger::under`], so what joins it needs no
            // syscall - and a file that does not exist yet (`write`) is still one key both ways.
            Some(root) if !expanded.starts_with('/') => normalise(&format!("{root}/{expanded}")),
            // `real_path` only for ABSOLUTE spellings: a relative one would resolve against the
            // PROCESS cwd, and a key that moves with the working directory is not a fact about
            // the file - a ledger with no root keys it as written, which is all it can know.
            _ if expanded.starts_with('/') => normalise(&real_path(&expanded)),
            _ => normalise(&expanded),
        }
    }

    fn entry(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Seen>> {
        // A poisoned lock means a panic mid-mark; the ledger's facts are then
        // merely incomplete, which is the safe direction (less is shown).
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The whole file was shown (a `read` that displayed every line) or was
    /// authored by this session (`write`). Marks every line and records the
    /// whole-file digest.
    pub fn mark_whole(&self, path: &str, content: &[u8]) {
        let text = String::from_utf8_lossy(content);
        let lines: Vec<&str> = display_lines(&text);
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        s.digest = crate::spill::content_hash(content);
        s.bytes = content.len();
        s.table = Vec::new();
        s.parts.clear();
        s.shown_by_hit.clear();
        s.mark(&lines, 1, lines.len());
        self.touched();
    }

    /// A partial read: mark the lines it displayed, in full. A line `read`
    /// clipped is not marked, because the model saw a prefix of it. The whole-file
    /// digest is still recorded: the bytes were read, which is `write`'s fact.
    pub fn mark_read(&self, path: &str, content: &[u8], shown: &[usize]) {
        let text = String::from_utf8_lossy(content);
        let lines: Vec<&str> = display_lines(&text);
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        s.digest = crate::spill::content_hash(content);
        s.bytes = content.len();
        for &n in shown {
            s.mark(&lines, n, n);
        }
        self.touched();
    }

    /// A line too long to show whole was shown as bytes `from..to` of it: the door a search uses,
    /// since it holds the line and not the file.
    pub fn mark_line_part(&self, path: &str, n: usize, line: &str, from: usize, to: usize) {
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        s.mark_line_part(n, line, from, to);
        s.shown_by_hit.insert(n);
        self.touched();
    }

    /// Part of line `n` was displayed: bytes `from..to` of it. The digest is recorded as in
    /// [`FileLedger::mark_read`], since the bytes were read.
    pub fn mark_part(&self, path: &str, content: &[u8], n: usize, from: usize, to: usize) {
        let text = String::from_utf8_lossy(content);
        let lines: Vec<&str> = display_lines(&text);
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        s.digest = crate::spill::content_hash(content);
        s.bytes = content.len();
        s.shown_by_hit.remove(&n);
        s.mark_part(&lines, n, from, to);
        self.touched();
    }

    /// Search hits, with any context the same call displayed. No digest: a
    /// search says nothing about the file as a whole.
    pub fn mark_hits(&self, path: &str, lines: &[(usize, &str)]) {
        if lines.is_empty() {
            return;
        }
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        for &(n, text) in lines {
            let total = s.table.len().max(n);
            s.table.resize(total, None);
            if n >= 1 {
                s.table[n - 1] = Some(fp_line(text));
                s.parts.remove(&n);
                s.shown_by_hit.insert(n);
            }
        }
        self.touched();
    }

    /// This session's own edit landed: reseat the table across the change and mark the region the result
    /// displayed. `mark_from`/`mark_to` are line numbers in `after`; `on_disk` is what was written.
    pub fn mark_edit(
        &self,
        path: &str,
        before: &str,
        after: &str,
        on_disk: &[u8],
        mark_from: usize,
        mark_to: usize,
    ) {
        let lines: Vec<&str> = display_lines(after);
        let mut g = self.entry();
        let s = g.entry(self.key(path)).or_default();
        s.digest = crate::spill::content_hash(on_disk);
        s.bytes = on_disk.len();
        s.reseat(before, after);
        s.mark(&lines, mark_from, mark_to);
        self.touched();
    }

    /// May an edit replace lines `first..=last` of `path`? `lines` are the
    /// file's current lines, so a change since the showing is caught here.
    pub fn check(&self, path: &str, lines: &[&str], first: usize, last: usize) -> Cover {
        match self.entry().get(&self.key(path)) {
            Some(s) => s.check(lines, first, last),
            None => Cover::Never,
        }
    }

    /// [`Seen::check_span`] for `path`.
    pub fn check_span(
        &self,
        path: &str,
        lines: &[&str],
        (first, first_col, last, last_end): (usize, usize, usize, usize),
    ) -> Cover {
        match self.entry().get(&self.key(path)) {
            Some(s) => s.check_span(lines, first, first_col, last, last_end),
            None => Cover::Never,
        }
    }

    /// [`Seen::classify_span`] for `path`: a path the ledger holds no entry for has every
    /// line never shown.
    pub fn classify_span(
        &self,
        path: &str,
        lines: &[&str],
        (first, first_col, last, last_end): (usize, usize, usize, usize),
    ) -> SpanClass {
        match self.entry().get(&self.key(path)) {
            Some(s) => s.classify_span(lines, first, first_col, last, last_end),
            None => SpanClass::never_span(first, last),
        }
    }

    /// The whole-file fact `write` gates on: `(digest, bytes)` at the last
    /// whole-file read or this session's own write. A path only ever touched by
    /// a search has no whole-file fact: its entry exists, its digest does not.
    pub fn whole_of(&self, path: &str) -> Option<(String, usize)> {
        let g = self.entry();
        g.get(&self.key(path))
            .filter(|s| !s.digest.is_empty())
            .map(|s| (s.digest.clone(), s.bytes))
    }

    /// A copy of one path's shown table, for a batch's steps: the batch checks
    /// each step against the text as the steps before it left it, and mutates
    /// nothing until the whole batch has written.
    pub fn checkout(&self, path: &str) -> Option<Seen> {
        self.entry().get(&self.key(path)).cloned()
    }

    /// [`Seen::last_shown_by_hit`] for `path`: were these lines last seen in a search answer?
    pub fn last_shown_by_hit(&self, path: &str, first: usize, last: usize) -> bool {
        let g = self.entry();
        match g.get(&self.key(path)) {
            Some(s) => s.last_shown_by_hit(first, last),
            None => false,
        }
    }

    /// What has been shown of `path`, for a refusal that says it. `total` is
    /// the file's current line count, so the answer never names lines the file
    /// no longer has.
    pub fn describe(&self, path: &str, total: usize) -> String {
        match self.entry().get(&self.key(path)) {
            Some(s) => {
                let mut t = s.clone();
                t.table.truncate(total);
                t.parts.retain(|n, _| *n <= total);
                t.describe()
            }
            None => "none of it".to_string(),
        }
    }

    /// Paths this session has been shown, in a stable order.
    pub fn paths(&self) -> Vec<String> {
        match self.seen.lock() {
            Ok(g) => g.keys().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// A path with its links resolved, when the filesystem can answer. A spelling is not a file: a
/// session's workspace may be reached through a symlink (`/tmp` on a Mac leads to `/private/tmp`, a
/// seat's scratch is a `/tmp/lbt-<pid>` alias), and the same file must not hold two ledger keys
/// because two spellings differ in their links. A path the filesystem cannot answer for - one not
/// written yet - keeps its lexical form, which is what a `write` of a new file marks under.
fn real_path(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// The key two spellings of one path share once both are resolved: segments `.` and empty dropped and
/// `..` applied, so `a//b`, `a/./b` and `a/c/../b` are one. Lexical only: the backend's own `stat`
/// resolves a symlink, and the bytes a tool showed are the bytes a tool may edit.
pub fn normalise(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one key every ledger entry is filed under (R512): a relative path is resolved against
    /// the workspace root, an absolute one keeps its own meaning, a `~` expands to the home the
    /// backend expands it to, and `..`/`.`/empty segments are applied - so the spellings a model
    /// and a tool give one file are one key.
    #[test]
    fn a_ledger_key_is_the_resolved_path_whatever_it_spells() {
        let l = FileLedger::under(
            Some("/w/project".to_string()),
            Some("/home/dead".to_string()),
        );
        assert_eq!(l.key("src/lib.rs"), "w/project/src/lib.rs");
        assert_eq!(l.key("/w/project/src/lib.rs"), l.key("src/lib.rs"));
        assert_eq!(l.key("./src/../src/lib.rs"), l.key("src/lib.rs"));
        assert_eq!(l.key("~/notes.md"), l.key("/home/dead/notes.md"));
        assert_eq!(
            l.key("/etc/hosts"),
            "etc/hosts",
            "outside the root keeps its own path"
        );
        assert_ne!(l.key("src/lib.rs"), l.key("src/lib.rs2"));

        // A whole-host seat (R489) hands over the workspace - the cwd - and never the root, so a
        // relative path starts where the backend starts it.
        let host = FileLedger::under(Some("/w/project".to_string()), None);
        assert_eq!(host.key("a.rs"), host.key("/w/project/a.rs"));

        // A ledger nobody gave a workspace keys the path as written, which is all it can know.
        let bare = FileLedger::new();
        assert_eq!(bare.key("./src//lib.rs"), "src/lib.rs");
    }

    #[test]
    fn three_spellings_of_one_path_are_one_entry() {
        let l = FileLedger::new();
        l.mark_whole("./src//lib.rs", b"hello");
        assert_eq!(
            l.check("src/lib.rs", &["hello"], 1, 1),
            Cover::Covered,
            "a re-spelling of a shown path is the same file"
        );
        assert_eq!(l.paths(), vec!["src/lib.rs".to_string()]);
    }

    /// A scratch directory that removes itself, and the journal's path inside it.
    struct Journal(std::path::PathBuf);

    impl Journal {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "shown-lines-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Journal(p.join(JOURNAL_FILE))
        }
    }

    impl Drop for Journal {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    /// The fact outlives the process (R529): a ledger written to its journal answers the same
    /// question when another ledger - the one a resumed session opens - reads it back.
    #[test]
    fn a_journal_hands_the_shown_lines_to_the_next_process() {
        let j = Journal::new("round-trip");
        {
            let l = FileLedger::under(Some("/w".into()), None).with_journal(&j.0);
            l.mark_read("a.rs", b"one\ntwo\nthree\n", &[1, 2, 3]);
            // A line shown in part, and a line a search found: both are facts a resume needs.
            l.mark_hits("b.rs", &[(7, "hit")]);
            l.flush();
        }
        let next = FileLedger::under(Some("/w".into()), None).with_journal(&j.0);
        assert_eq!(
            next.check("a.rs", &["one", "two", "three"], 2, 3),
            Cover::Covered,
            "the resumed ledger holds the lines the read showed"
        );
        assert_eq!(
            next.check("a.rs", &["one", "two", "three"], 1, 1),
            Cover::Covered
        );
        assert!(
            next.last_shown_by_hit("b.rs", 7, 7),
            "a search's line is still a search's line after the round trip"
        );
        // And the key is the resolved one, so the next process answers under either spelling.
        next.mark_whole("src/lib.rs", b"hello");
        assert_eq!(
            next.check("/w/src/lib.rs", &["hello"], 1, 1),
            Cover::Covered
        );
    }

    /// Restoring is not licensing: a line whose bytes moved since the journal was written is
    /// `Stale`, exactly as one that moved inside the process.
    #[test]
    fn a_restored_line_that_moved_is_stale_and_not_covered() {
        let j = Journal::new("stale");
        {
            let l = FileLedger::new().with_journal(&j.0);
            l.mark_whole("a.rs", b"one\ntwo\nthree\n");
            l.flush();
        }
        let next = FileLedger::new().with_journal(&j.0);
        assert_eq!(
            next.check("a.rs", &["one", "2", "three"], 2, 2),
            Cover::Stale,
            "the bytes are not the bytes that were shown"
        );
    }

    /// A journal another build wrote - its version, or bytes that are not the format - leaves the
    /// ledger empty. The direction matters: an unreadable cache must refuse an edit, never license it.
    #[test]
    fn a_journal_this_build_cannot_read_leaves_the_ledger_empty() {
        let j = Journal::new("version");
        std::fs::write(&j.0, r#"{"version":99,"files":{"a.rs":{"rows":[[1,1]]}}}"#).unwrap();
        let l = FileLedger::new().with_journal(&j.0);
        assert_eq!(
            l.check("a.rs", &["one"], 1, 1),
            Cover::Never,
            "a version this build does not know is not a fact it may use"
        );
        std::fs::write(&j.0, b"not json at all").unwrap();
        let l = FileLedger::new().with_journal(&j.0);
        assert_eq!(l.check("a.rs", &["one"], 1, 1), Cover::Never);
    }

    /// A ledger with no journal is a ledger that writes nothing anywhere: every fixture's, and the
    /// one a test harness opens.
    #[test]
    fn a_ledger_with_no_journal_writes_no_file() {
        let j = Journal::new("none");
        let l = FileLedger::new();
        l.mark_whole("a.rs", b"one\n");
        l.flush();
        assert!(
            !j.0.exists(),
            "nothing was asked to be kept, and nothing was"
        );
    }

    /// The journal is rewritten whole, so a change that removes a fact (a line read again with new
    /// bytes) is the file's own answer and not a merge of two.
    #[test]
    fn a_second_flush_replaces_the_first() {
        let j = Journal::new("rewrite");
        {
            let l = FileLedger::new().with_journal(&j.0);
            l.mark_whole("a.rs", b"one\ntwo\n");
            l.flush();
            l.mark_whole("a.rs", b"two\n");
            l.flush();
        }
        let next = FileLedger::new().with_journal(&j.0);
        assert_eq!(
            next.describe("a.rs", 1),
            "lines 1",
            "the second read replaced the first: the file has one line now"
        );
        assert_eq!(
            next.check("a.rs", &["two"], 1, 1),
            Cover::Covered,
            "and its line is the one that was shown"
        );
        assert_eq!(
            next.check("a.rs", &["one", "two"], 1, 1),
            Cover::Stale,
            "the text the first read showed is not there any more"
        );
    }

    #[test]
    fn a_change_elsewhere_leaves_the_shown_lines_current() {
        let l = FileLedger::new();
        let before: Vec<String> = (1..=50)
            .map(|i| format!("line {i}"))
            .chain((51..=900).map(|i| format!("line {i}")))
            .collect();
        l.mark_whole("a.rs", before.join("\n").as_bytes());
        // A formatter rewrites line 900 only.
        let mut after = before.clone();
        after[899] = "line 900, reformatted".to_string();
        let lines: Vec<&str> = after.iter().map(|s| s.as_str()).collect();
        assert_eq!(l.check("a.rs", &lines, 12, 12), Cover::Covered);
        assert_eq!(l.check("a.rs", &lines, 900, 900), Cover::Stale);
    }

    #[test]
    fn a_part_shown_covers_a_change_inside_it_and_moves_with_an_edit_above() {
        let mut s = Seen::default();
        let before = "head\n0123456789abcdef\n";
        let lines: Vec<&str> = before.lines().collect();
        s.mark_part(&lines, 2, 4, 10);
        assert_eq!(s.check_span(&lines, 2, 5, 2, 9), Cover::Covered);
        assert_eq!(s.check_span(&lines, 2, 3, 2, 9), Cover::Never);
        assert_eq!(s.check(&lines, 2, 2), Cover::Never);
        assert_eq!(hit_span(before, 9, 4), (2, 4, 2, 8));
        assert_eq!(hit_span(before, 0, 6), (1, 0, 2, 1));
        let cyr = "ab\nпривет\n";
        assert_eq!(hit_span(cyr, 3, "привет".len()), (2, 0, 2, 12));
        // An offset that is not a char boundary is floored rather than sliced: `привет` starts
        // at 0, so a start of 1 is the same start as 0.
        assert_eq!(hit_span("привет", 1, 2), (1, 0, 1, 2));
        assert_eq!(hit_span("👍🏽x", 1, 1), (1, 0, 1, 0));

        // A line added above moves the part down with its line.
        let after = "new\nhead\n0123456789abcdef\n";
        s.reseat(before, after);
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(s.check_span(&lines, 3, 5, 3, 9), Cover::Covered);

        // The rest shown too: the line is whole now.
        s.mark_part(&lines, 3, 0, 4);
        s.mark_part(&lines, 3, 10, 16);
        assert_eq!(s.check(&lines, 3, 3), Cover::Covered);
        assert!(s.parts.is_empty());
    }

    #[test]
    fn a_line_never_shown_is_never_covered() {
        let l = FileLedger::new();
        let body: String = (1..=400).map(|i| format!("line {i}\n")).collect();
        l.mark_read("a.rs", body.as_bytes(), &(1..=50).collect::<Vec<_>>());
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(l.check("a.rs", &lines, 50, 50), Cover::Covered);
        assert_eq!(l.check("a.rs", &lines, 300, 300), Cover::Never);
    }

    #[test]
    fn the_sessions_own_edit_shifts_the_shown_lines_below_it() {
        let l = FileLedger::new();
        let before: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        l.mark_read("a.rs", before.as_bytes(), &(1..=40).collect::<Vec<_>>());
        // Five lines inserted at line 10; the changed region is shown.
        let mut after: Vec<String> = (1..=9).map(|i| format!("line {i}")).collect();
        after.extend((0..5).map(|i| format!("new {i}")));
        after.extend((10..=40).map(|i| format!("line {i}")));
        let after_text = after.join("\n");
        l.mark_edit("a.rs", &before, &after_text, after_text.as_bytes(), 7, 17);
        let lines: Vec<&str> = after_text.lines().collect();
        // What was line 30 is now line 35, and it is still shown.
        assert_eq!(l.check("a.rs", &lines, 35, 35), Cover::Covered);
        // The inserted lines are inside the marked region.
        assert_eq!(l.check("a.rs", &lines, 10, 14), Cover::Covered);
    }

    #[test]
    fn a_read_clears_the_fact_that_a_search_hit_was_the_only_showing() {
        let l = FileLedger::new();
        l.mark_hits("a.rs", &[(3, "third")]);
        assert!(l.last_shown_by_hit("a.rs", 3, 3));
        assert!(
            !l.last_shown_by_hit("a.rs", 4, 4),
            "nothing showed line 4 at all"
        );
        l.mark_read("a.rs", "one\ntwo\nthird\nfourth\n".as_bytes(), &[3]);
        assert!(
            !l.last_shown_by_hit("a.rs", 3, 3),
            "a `read` has shown it since the hit"
        );
        // A hit re-shows a line a `read` showed: the hit is the last word about it now.
        l.mark_hits("a.rs", &[(4, "fourth")]);
        assert!(l.last_shown_by_hit("a.rs", 4, 4));
    }

    #[test]
    fn a_search_hit_marks_its_line_without_a_whole_file_fact() {
        let l = FileLedger::new();
        l.mark_hits("a.rs", &[(30, "the hit line")]);
        let mut lines: Vec<&str> = vec!["filler"; 30];
        lines[29] = "the hit line";
        assert_eq!(l.check("a.rs", &lines, 30, 30), Cover::Covered);
        assert_eq!(l.check("a.rs", &lines, 2, 2), Cover::Never);
        assert!(
            l.whole_of("a.rs").is_none(),
            "a search is not a whole-file read"
        );
    }

    #[test]
    fn describe_names_the_runs() {
        let mut s = Seen::default();
        s.mark(&["a", "b", "c", "d", "e"], 1, 2);
        s.mark(&["a", "b", "c", "d", "e"], 5, 5);
        assert_eq!(s.describe(), "lines 1-2, 5");
    }

    /// A line long enough down a file that a hit on it reads like the one in the report (R512,
    /// mac1 #4518: lines 254 and 267 of a probe report).
    const PROBE: &str = "reports-finals/class-probe-unit04-v3.json";

    fn probe_file() -> String {
        let mut lines: Vec<String> = (1..=300).map(|i| format!("{{\"probe\": {i}}}")).collect();
        lines[253] = "the needle lives here".to_string();
        lines[266] = "a second needle sits at 267".to_string();
        lines.join("\n") + "\n"
    }

    /// The reported defect: a search answers under the spelling it was given, a model that writes
    /// absolute paths edits under another, and the ledger must not read that as two files. All
    /// four combinations of the two spellings are one showing and one edit.
    #[test]
    fn a_hit_and_an_edit_of_one_file_meet_whatever_each_spells() {
        for (grep_absolute, edit_absolute) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut h = crate::testing::writable_harness();
            let root = h.root().to_string_lossy().into_owned();
            h.write_file(PROBE, &probe_file());
            let scope = match grep_absolute {
                true => format!("{root}/{PROBE}"),
                false => PROBE.to_string(),
            };
            let g = h.call(
                "grep",
                &format!(r#"{{"pattern":"the needle lives here","path":"{scope}"}}"#),
            );
            assert!(g.is_grounded(), "grep of `{scope}`: {}", g.render());
            let path = match edit_absolute {
                true => format!("{root}/{PROBE}"),
                false => PROBE.to_string(),
            };
            let e = h.call(
                "edit",
                &format!(
                    r#"{{"path":"{path}","old_string":"the needle lives here","new_string":"the needle moved"}}"#
                ),
            );
            assert!(
                e.is_grounded(),
                "a grep of `{scope}` did not license an edit of `{path}`: {}",
                e.render()
            );
            assert!(h.read_file(PROBE).contains("the needle moved"));
        }
    }

    /// The same seam between `read` and `edit`: one of them may name the file the other's way.
    #[test]
    fn a_read_and_an_edit_of_one_file_meet_across_spellings() {
        for (read_absolute, edit_absolute) in [(true, false), (false, true)] {
            let mut h = crate::testing::writable_harness();
            let root = h.root().to_string_lossy().into_owned();
            h.write_file(PROBE, &probe_file());
            let reading = match read_absolute {
                true => format!("{root}/{PROBE}"),
                false => PROBE.to_string(),
            };
            let r = h.call(
                "read",
                &format!(r#"{{"path":"{reading}","offset":254,"limit":1}}"#),
            );
            assert!(r.is_grounded(), "read of `{reading}`: {}", r.render());
            let path = match edit_absolute {
                true => format!("{root}/{PROBE}"),
                false => PROBE.to_string(),
            };
            let e = h.call(
                "edit",
                &format!(
                    r#"{{"path":"{path}","old_string":"the needle lives here","new_string":"the needle moved"}}"#
                ),
            );
            assert!(
                e.is_grounded(),
                "a read of `{reading}` did not license an edit of `{path}`: {}",
                e.render()
            );
        }
    }

    /// A whole-host seat (R489): the backend is rooted at `/` and the workspace is the cwd, so an
    /// absolute path and a relative one are the same file only if the key is resolved against the
    /// cwd - which is where the backend itself starts a relative path.
    #[test]
    fn a_whole_host_seat_keys_one_file_under_its_two_spellings() {
        let dir = crate::backend::tempdir::TempDir::new();
        let abs = dir.path().join(PROBE);
        std::fs::create_dir_all(abs.parent().expect("parent")).expect("probe dir");
        std::fs::write(&abs, probe_file()).expect("probe file");
        let backend = crate::backend::HostBackend::writable("/")
            .expect("root")
            .with_cwd(dir.path())
            .expect("cwd");
        let mut h = crate::testing::harness_over(
            Box::new(backend),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        let absolute = abs.to_string_lossy().into_owned();

        let g = h.call(
            "grep",
            &format!(r#"{{"pattern":"a second needle sits","path":"{PROBE}"}}"#),
        );
        assert!(g.is_grounded(), "{}", g.render());
        let e = h.call(
            "edit",
            &format!(
                r#"{{"path":"{absolute}","old_string":"a second needle sits at 267","new_string":"the second needle moved"}}"#
            ),
        );
        assert!(
            e.is_grounded(),
            "a hit under `{PROBE}` did not license an edit of `{absolute}`: {}",
            e.render()
        );

        // And the other way round: an absolute `read`, a relative `edit`.
        let r = h.call(
            "read",
            &format!(r#"{{"path":"{absolute}","offset":254,"limit":1}}"#),
        );
        assert!(r.is_grounded(), "{}", r.render());
        let e = h.call(
            "edit",
            &format!(
                r#"{{"path":"{PROBE}","old_string":"the second needle moved","new_string":"a second needle sits at 267"}}"#
            ),
        );
        assert!(
            e.is_grounded(),
            "a read of `{absolute}` did not license an edit of `{PROBE}`: {}",
            e.render()
        );
    }
}
