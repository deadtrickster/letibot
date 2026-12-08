//! What a command CREATED on the host: a path that was not there before the call and is after it,
//! under a place the command could write. Such a path is the session's own work - its `git worktree
//! add`, its `git clone`, its `mkdir -p` - so it joins the session's view read-write without a card.
//! Four cards for one tree the child had just built is the boundary asking about its own work.
//!
//! The measurement is a directory's own listing: a new entry at a place the command could write was
//! created by it, and a directory whose mtime moved has something new inside it, so only the
//! subtrees the command touched are read. What it cannot see is named on [`Created::created_since`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How many directory entries one call may read while looking for creations: a command that rewrites
/// a whole tree should cost a bounded walk, and [`New::capped`] says when it was cut short.
pub const MAX_LISTED: usize = 4_000;

/// How deep the descent into a changed directory goes. A `git clone` makes its tree whole, so the
/// top of it is enough; a deeper path is a path this build does not see.
pub const MAX_DEPTH: usize = 8;

/// What a look for creations found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct New {
    /// The paths this command created, each the top of a tree rather than every file in it.
    pub paths: Vec<PathBuf>,
    /// The look stopped at [`MAX_LISTED`] entries, so a creation past that is not in `paths`.
    pub capped: bool,
}

/// One directory as it was before the call: its entries, and each one's kind and mtime.
#[derive(Debug, Clone, Default)]
struct Listed {
    entries: BTreeMap<OsString, (bool, Option<SystemTime>)>,
}

/// The places a command could write, as they stood before it ran.
#[derive(Debug, Clone, Default)]
pub struct Created {
    roots: Vec<(PathBuf, Listed)>,
    /// The absolute paths the command's own text names as the places it writes - a redirect target,
    /// a `git worktree add` operand, a `mkdir` operand - and whether each existed at the snapshot.
    /// A named path that was NOT there before and is there after is a creation even where the
    /// listing could not see it: the target a redirect writes sits INSIDE a directory that was not
    /// watched, and the tree `git worktree add` made is outside the view.
    named: Vec<(PathBuf, bool)>,
    /// The wall clock the snapshot was taken at: an entry inside a changed directory is this
    /// command's when its mtime is at or after it.
    since: Option<SystemTime>,
}

/// How far a filesystem stamp may trail the wall clock: the kernel stamps from a coarse clock, so
/// a directory changed in the tick before the snapshot can carry the same mtime after the call.
const STAMP_SLACK: std::time::Duration = std::time::Duration::from_millis(50);

impl Created {
    /// Take the snapshot: one `read_dir` per place, and nothing recursive.
    pub fn before(places: &[PathBuf]) -> Created {
        let now = SystemTime::now();
        Created {
            since: Some(now.checked_sub(STAMP_SLACK).unwrap_or(now)),
            roots: places.iter().map(|p| (p.clone(), list(p))).collect(),
            named: Vec::new(),
        }
    }

    /// Add the paths the command's text names as its own destinations, each with whether it exists
    /// NOW - at the snapshot, before the command ran. A named path the command did not make (it was
    /// already there: an overwrite, a `mkdir -p` of an existing directory) is not a creation, which
    /// is exactly what the flag says.
    pub fn before_named(&mut self, named: Vec<PathBuf>) {
        self.named = named
            .into_iter()
            .map(|p| {
                let existed = p.exists();
                (p, existed)
            })
            .collect();
    }

    /// The paths this command created. A new entry at a place the command could write is one, and so
    /// is anything a directory whose mtime moved holds that was written at or after the snapshot. A
    /// new DIRECTORY is taken whole: a `git clone` makes its tree, and every file in it is new work.
    ///
    /// What this cannot see, and the report says rather than hiding: a creation under a place the
    /// command could write that was not among the places (a path outside the view and not a bind
    /// source); anything a container wrote where the session gave it no `-v`; a creation by a
    /// BACKGROUND command, whose scan would have to run when the job ends rather than when the call
    /// returns; a write INTO an existing file (only new paths are found); and a directory too deep
    /// ([`MAX_DEPTH`]) or a listing cut short ([`MAX_LISTED`]).
    pub fn created_since(&self) -> New {
        let mut out = New::default();
        let mut budget = MAX_LISTED;
        for (root, before) in &self.roots {
            let now = list(root);
            for (name, (is_dir, mtime)) in &now.entries {
                if !spend(&mut budget) {
                    out.capped = true;
                    return out;
                }
                match before.entries.get(name) {
                    // A place the command could write has an entry this call put there.
                    None => out.paths.push(root.join(name)),
                    Some((was_dir, was_mtime))
                        if *is_dir
                            && *was_dir
                            && (mtime != was_mtime || self.recent(*was_mtime)) =>
                    {
                        self.descend(&root.join(name), 1, &mut budget, &mut out);
                    }
                    Some(_) => {}
                }
                if budget == 0 {
                    out.capped = true;
                    return out;
                }
            }
        }
        // The named candidates: a path the command's own text named as a destination that was not
        // there at the snapshot and is there after the call was created by it, wherever it sits.
        for (path, existed_before) in &self.named {
            if !*existed_before && path.exists() && !out.paths.contains(path) {
                out.paths.push(path.clone());
            }
        }
        out
    }

    /// A stamp inside the slack before the snapshot: the directory may have changed again since
    /// without its mtime moving.
    fn recent(&self, stamp: Option<SystemTime>) -> bool {
        matches!((stamp, self.since), (Some(t), Some(s)) if t >= s)
    }

    /// Look inside a directory whose mtime moved for an entry this call made. Only entries stamped
    /// at or after the snapshot are taken, so another session's older work under the same directory
    /// is not claimed; a directory older than the call is descended into, one level at a time.
    fn descend(&self, dir: &Path, depth: usize, budget: &mut usize, out: &mut New) {
        if depth > MAX_DEPTH {
            out.capped = true;
            return;
        }
        let Some(since) = self.since else {
            return;
        };
        for (name, (is_dir, mtime)) in list(dir).entries {
            if !spend(budget) {
                out.capped = true;
                return;
            }
            let at = dir.join(&name);
            match mtime {
                Some(t) if t >= since => out.paths.push(at),
                // Older than this call, so it was there before: only what it holds can be new.
                _ if is_dir => self.descend(&at, depth + 1, budget, out),
                _ => {}
            }
        }
    }
}

/// One entry of the budget, and whether there was one left.
fn spend(budget: &mut usize) -> bool {
    *budget = budget.saturating_sub(1);
    *budget > 0
}

/// One directory's entries, bounded by [`MAX_LISTED`].
fn list(dir: &Path) -> Listed {
    let mut listed = Listed::default();
    let Ok(read) = std::fs::read_dir(dir) else {
        return listed;
    };
    for (i, entry) in read.flatten().enumerate() {
        if i >= MAX_LISTED {
            break;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        listed
            .entries
            .insert(entry.file_name(), (meta.is_dir(), meta.modified().ok()));
    }
    listed
}

/// The host paths a command hands a container to write, from `docker run -v SRC:DST`,
/// `--volume SRC:DST`, `--volume=SRC:DST` and `--mount ...,source=SRC,...`.
///
/// These count as places the command could write and not as grants of their own: what a container
/// creates under one is the session's own work, and what the session may reach is still the view it
/// had. A `-v` naming a docker VOLUME rather than a path is skipped, because a name is not a place.
pub fn bind_sources(command: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let tokens: Vec<&str> = command.split_whitespace().collect();
    // Only after a word that IS a container client: `cp -v` and `tar -v` name no bind mount.
    let Some(from) = tokens.iter().position(|t| {
        let word = t.rsplit('/').next().unwrap_or(t);
        matches!(word, "docker" | "podman" | "nerdctl")
    }) else {
        return out;
    };
    let mut i = from + 1;
    while i < tokens.len() {
        let t = tokens[i];
        let value = if t == "-v" || t == "--volume" || t == "--mount" {
            i += 1;
            tokens.get(i).copied()
        } else {
            t.strip_prefix("--volume=")
                .or_else(|| t.strip_prefix("--mount="))
        };
        if let Some(v) = value
            && let Some(src) = host_path_of(v)
            && !out.contains(&src)
        {
            out.push(src);
        }
        i += 1;
    }
    out
}

/// The host side of one `-v`/`--mount` value: a bind source, and nothing else.
fn host_path_of(value: &str) -> Option<PathBuf> {
    // `--mount`'s own grammar: `type=bind,source=/x,target=/y`, in any order and any spelling.
    if value.contains('=') {
        let parts: Vec<(&str, &str)> = value
            .split(',')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let kind = parts.iter().find(|(k, _)| *k == "type").map(|(_, v)| *v);
        let source = parts
            .iter()
            .find(|(k, _)| *k == "source" || *k == "src")
            .map(|(_, v)| *v)?;
        let path = Path::new(source);
        return (path.is_absolute() && kind.is_none_or(|k| k == "bind"))
            .then(|| path.to_path_buf());
    }
    let (src, _dst) = value.split_once(':')?;
    let path = Path::new(src);
    path.is_absolute().then(|| path.to_path_buf())
}

/// The absolute paths a command's own text names as places it WRITES, read off the command line the
/// way [`bind_sources`] reads a bind mount: plain words, absolute-only, one shape at a time. Three
/// shapes, because each names a creation the listing scan structurally cannot see - a redirect
/// target inside a directory nobody watched, a worktree outside the view:
///
/// * a write redirection: `>`, `>>`, `&>`, `2>` and their attached spellings, to an absolute path.
///   `2>&1` and the other descriptor duplications, a here-document's own marker, a non-absolute or
///   metacharacter target are skipped: each is either not a file or not readable here;
/// * `git [-C DIR] worktree add <path>`, the first operand that is not a flag or the value of one
///   (`-b`, `-B`, `--reason`): the tree the command makes;
/// * `mkdir`'s absolute operands: the directories the command makes.
///
/// A candidate is only ever a CANDIDATE: [`Created::before_named`] records whether the path existed
/// at the snapshot, and [`Created::created_since`] reports it as created only when it was not there
/// before and is there after - so an overwrite, an existing `mkdir -p` and a failed command all
/// report nothing, exactly as the listing scan reports them.
pub fn named_creations(command: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        // A redirection: `> file`, `>>file`, `2> file`, `&>file`. A descriptor duplication
        // (`2>&1`, `>&2`), a here-document and a non-absolute or metacharacter target are
        // skipped - each is either not a file or not a target this parse can read.
        let (target, took_value) = if let Some(rest) = attached_redirect(t) {
            (Some(rest), false)
        } else if matches!(t, ">" | ">>" | "&>" | "2>") {
            (tokens.get(i + 1).copied(), true)
        } else {
            (None, false)
        };
        if let Some(target) = target {
            if let Some(p) = a_path(target) {
                push_abs(&mut out, p);
            }
            i += 1 + usize::from(took_value);
            continue;
        }
        // `mkdir [-p] PATH...`: the program word is `t` when the stage runs it - after a
        // `cd DIR &&` move or a `VAR=` set - and the operands are the words after it that are
        // not flags.
        if stage_runs(&tokens[..i], "mkdir") {
            for operand in mkdir_operands(&tokens[i + 1..]) {
                if let Some(p) = a_path(operand) {
                    push_abs(&mut out, p);
                }
            }
        }
        i += 1;
    }
    // `git [-C DIR] worktree add PATH`: the git stage of the command, if there is one. The stage
    // is the word run between the separators, so `git a && git b` reads both its git stages.
    for seg in stages(&tokens) {
        if program_of(seg) == Some("git")
            && let Some(operand) = worktree_add_operand(seg)
            && let Some(p) = a_path(operand)
        {
            push_abs(&mut out, p);
        }
    }
    out
}

/// A command's stages: the word runs between its `&&`, `||`, `;;`, `;` and `|` separators. The
/// separators are plain words once the command has been split on whitespace, and a compound a
/// splitter would refuse is not the parse's business - it reads plain words, like [`bind_sources`].
fn stages<'a>(tokens: &'a [&'a str]) -> Vec<&'a [&'a str]> {
    let mut out: Vec<&[&str]> = Vec::new();
    let mut from = 0;
    for (i, t) in tokens.iter().enumerate() {
        if t.contains("&&") || t.contains("||") || t.contains(";;") || *t == ";" || *t == "|" {
            out.push(&tokens[from..=i]);
            from = i + 1;
        }
    }
    out.push(&tokens[from..]);
    out
}

/// Add `p` to `out` when it is absolute and not already there.
fn push_abs(out: &mut Vec<PathBuf>, p: PathBuf) {
    if p.is_absolute() && !out.contains(&p) {
        out.push(p);
    }
}

/// The redirection attached to a word - `>>file`, `2>file`, `&>file` - when it writes a FILE. A
/// descriptor duplication (`2>&1`, `>&2`, `&1`), a here-document marker (`<<`, `<<<`) and an
/// empty target are `None`.
fn attached_redirect(word: &str) -> Option<&str> {
    // The operator itself, stripped longest-first: `>>file` is one redirection, not a `>` and a `>`.
    let rest = ["&>", "2>", ">>", ">"]
        .iter()
        .filter_map(|op| word.strip_prefix(op))
        .find(|r| !r.is_empty() && !r.starts_with(['>', '&']))?;
    // `2>&1` and friends: the target is a descriptor, not a path.
    Some(rest)
}

/// A word that is an absolute, plain path: no metacharacters, no quotes, no `~`, no `$`. A target
/// the shell would build is not a target this parse can read.
fn a_path(word: &str) -> Option<PathBuf> {
    let word = word.trim_matches('\'');
    if word.is_empty()
        || !word.starts_with('/')
        || word.contains(&['$', '`', '*', '?', '<', '>'][..])
    {
        return None;
    }
    Some(PathBuf::from(word))
}

/// The program word of a stage: its first word that is not a flag or a `VAR=` setting, so a
/// `cd DIR && mkdir …` or `FOO=1 mkdir …` stage still names what runs.
fn program_of<'a>(stage: &[&'a str]) -> Option<&'a str> {
    stage
        .iter()
        .copied()
        .find(|w| !w.is_empty() && !w.starts_with('-') && !w.contains('='))
        .map(|w| w.rsplit('/').next().unwrap_or(w))
}

/// Whether the stage the words BEFORE `from` belong to runs `program`. The words are cut at the
/// last `&&`, `||`, `;` or `|`, the way a stage of a command line is cut.
fn stage_runs(tokens: &[&str], program: &str) -> bool {
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        if t.contains("&&") || t.contains("||") || t.contains(";;") || *t == ";" || *t == "|" {
            start = i + 1;
        }
    }
    program_of(&tokens[start..]) == Some(program)
}

/// The path operand of `git worktree add`: the first word after `add` that is not a flag or the
/// value of one (`-b`, `-B`, `--reason` take the next word).
fn worktree_add_operand<'a>(stage: &[&'a str]) -> Option<&'a str> {
    let at = stage.iter().position(|w| *w == "worktree")? + 1;
    let rest = stage.get(at..)?;
    if rest.first()? != &"add" {
        return None;
    }
    let mut i = 1;
    while i < rest.len() {
        let w = rest[i];
        if matches!(w, "-b" | "-B" | "--reason") {
            i += 2;
            continue;
        }
        if !w.starts_with('-') {
            return Some(w);
        }
        i += 1;
    }
    None
}

/// `mkdir`'s operands: every word after `mkdir` that is not a flag.
fn mkdir_operands<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let w = rest[i];
        if w.starts_with('-') {
            i += 1;
            continue;
        }
        out.push(w);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory to watch, and the guard that removes it when the test ends.
    fn place(tag: &str) -> (crate::backend::tempdir::TempDir, PathBuf) {
        let dir = crate::backend::tempdir::TempDir::new();
        let at = dir.path().join(tag);
        std::fs::create_dir_all(&at).expect("a directory");
        (dir, at.canonicalize().expect("a real directory"))
    }

    /// A directory's mtime moves when a child appears, and that is the whole measurement: the roots
    /// are listed, then only what they say has changed is read.
    #[test]
    fn a_tree_created_after_the_snapshot_is_found_under_a_place_the_command_could_write() {
        let (_guard, root) = place("created");
        std::fs::create_dir(root.join("tmp")).expect("an older child");
        let before = Created::before(std::slice::from_ref(&root));
        std::fs::create_dir(root.join("tmp/leakidx-wt")).expect("the worktree the command made");
        std::fs::write(root.join("tmp/leakidx-wt/README"), "x\n").expect("a file inside it");
        assert_eq!(
            before.created_since(),
            New {
                paths: vec![root.join("tmp/leakidx-wt")],
                capped: false,
            },
            "the new tree, and not every file inside it"
        );
    }

    /// What was there before the call is nobody's creation, however the call rewrote it.
    #[test]
    fn an_entry_that_was_already_there_is_not_a_creation() {
        let (_guard, root) = place("older");
        std::fs::write(root.join("f.txt"), "one\n").expect("a file");
        let before = Created::before(std::slice::from_ref(&root));
        std::fs::write(root.join("f.txt"), "two\n").expect("rewritten, not created");
        assert_eq!(before.created_since(), New::default());
    }

    /// A place that was not there at the snapshot is not a place to read afterwards: the command can
    /// have removed it, and a missing root is not a creation.
    #[test]
    fn a_place_that_is_gone_afterwards_reports_nothing() {
        let (_guard, root) = place("gone");
        let before = Created::before(std::slice::from_ref(&root));
        std::fs::remove_dir_all(&root).expect("gone");
        assert_eq!(before.created_since(), New::default());
    }

    /// The same rule for a tree a container built: the source the session handed `docker run -v` is
    /// a place the command could write, so what appeared under it is the session's own.
    #[test]
    fn a_bind_source_is_a_place_the_command_could_write() {
        let (_guard, root) = place("bind");
        let before = Created::before(std::slice::from_ref(&root));
        std::fs::create_dir(root.join("worktree")).expect("the tree a container made");
        assert_eq!(before.created_since().paths, vec![root.join("worktree")]);
    }

    /// The four spellings of a bind mount, and the two things that are not one.
    #[test]
    fn a_bind_mount_is_read_off_the_command_line() {
        assert_eq!(
            bind_sources(
                "docker run --rm -v /build/tmp:/h -w /h alpine sh -c 'git worktree add wt main'"
            ),
            vec![PathBuf::from("/build/tmp")]
        );
        assert_eq!(
            bind_sources(
                "docker run --volume=/build/x:/y --mount type=bind,source=/build/z,target=/z img"
            ),
            vec![PathBuf::from("/build/x"), PathBuf::from("/build/z")]
        );
        assert_eq!(
            bind_sources("/usr/bin/podman run --volume /build/q:/q img"),
            vec![PathBuf::from("/build/q")]
        );
        // A volume's name is not a path, and a `cp -v` is not a container.
        assert_eq!(
            bind_sources("docker run -v mydata:/data img"),
            Vec::<PathBuf>::new()
        );
        assert_eq!(bind_sources("cp -v a b"), Vec::<PathBuf>::new());
        assert_eq!(bind_sources("tar -v -f x.tar"), Vec::<PathBuf>::new());
    }

    /// The three named shapes, and the things that are not one.
    #[test]
    fn the_named_destinations_are_read_off_the_command_line() {
        // A write redirection, attached and separated.
        assert_eq!(
            named_creations("cargo clippy > /tmp/r439-clippy2.log 2>&1"),
            vec![PathBuf::from("/tmp/r439-clippy2.log")]
        );
        assert_eq!(
            named_creations("make >> /build/log.txt"),
            vec![PathBuf::from("/build/log.txt")]
        );
        // A worktree add, with the branch flag's value skipped and the `-C` read through.
        assert_eq!(
            named_creations(
                "git -C /build/repo worktree add -b agent/x --reason y /build/wt-r445 origin/main"
            ),
            vec![PathBuf::from("/build/wt-r445")]
        );
        // `mkdir`'s operands, after a `cd` move.
        assert_eq!(
            named_creations("cd /build && mkdir -p /build/tmp/r445 /build/tmp/other"),
            vec![
                PathBuf::from("/build/tmp/r445"),
                PathBuf::from("/build/tmp/other")
            ]
        );
        // Not destinations: a descriptor duplication, a here-doc, a relative target, a target the
        // shell would build, and a `cp -v` beside no container.
        assert_eq!(
            named_creations("cargo test 2>&1 | head -5 <<< /x"),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            named_creations("cat f > out.log && mkdir -p rel/dir"),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            named_creations("echo hi > /tmp/$WHO.log"),
            Vec::<PathBuf>::new()
        );
    }

    /// A named destination the command did not make is not a creation: the snapshot says whether it
    /// was there before, and only the not-there-before paths a later call finds are reported.
    #[test]
    fn a_named_destination_is_a_creation_only_when_the_command_made_it() {
        let (_guard, root) = place("named");
        let old = root.join("older.log");
        std::fs::write(&old, "one\n").expect("a file");
        let made = root.join("made.log");
        let mut before = Created::before(&[]);
        before.before_named(vec![old.clone(), made.clone()]);
        // The command overwrites the old file and creates the new one.
        std::fs::write(&old, "two\n").expect("rewritten");
        std::fs::write(&made, "x\n").expect("created");
        assert_eq!(
            before.created_since().paths,
            vec![made],
            "the overwrite is not a creation, however the command rewrote it"
        );
        // The command named but made nothing.
        let mut before = Created::before(&[]);
        before.before_named(vec![old.clone()]);
        std::fs::write(&old, "three\n").expect("rewritten");
        assert_eq!(before.created_since(), New::default());
    }

    /// The named candidates are read wherever they sit - outside the view is the whole point of
    /// naming them - and a candidate that does not exist afterwards was never made.
    #[test]
    fn a_named_destination_outside_the_view_is_still_a_creation_when_the_made_it() {
        let dir = crate::backend::tempdir::TempDir::new();
        let missing = dir.path().join("r445").join("never-made.log");
        let mut before = Created::before(&[]);
        before.before_named(vec![missing.clone()]);
        std::fs::create_dir_all(missing.parent().unwrap()).expect("the directory");
        assert_eq!(
            before.created_since().paths,
            Vec::<PathBuf>::new(),
            "a directory is not the file it was named for"
        );
        std::fs::write(&missing, "x\n").expect("the file");
        assert_eq!(before.created_since().paths, vec![missing]);
    }
}
