//! The shared `git stash` list, and whose entry a command would take (R475).
//!
//! Every worktree of one repository shares ONE `refs/stash`. On 2026-12-09 one package session's
//! `git stash pop` took and dropped an entry another session had pushed in its own worktree, and
//! the work survived only because a patch copy existed. Git records no owner on a stash entry, so
//! letibot puts one there: a session working in a package worktree stamps its push with its own id
//! (`git stash push -m "<session>: what"`), and an op that would take an entry stamped as
//! somebody else's is refused before it runs. `list` and `show` stay free — reading what is there
//! destroys nothing, and a session that cannot see the list cannot find its own entry.
//!
//! The list is read from the reflog FILE, not from a `git` subprocess. Git keeps
//! `<common dir>/logs/refs/stash` to exactly the live entries — `drop`, `pop` and `apply` DELETE a
//! line rather than writing a new one (measured with git 2.53.0: three pushes, a drop of the
//! middle, and the file holds the two survivors in push order) — so the LAST line is `stash@{0}`.
//! A gate that runs a program in order to decide about a program is a gate that can be made to
//! run anything.

use std::path::{Path, PathBuf};

use letibot_code::shell;

/// What one `git stash` stage of a command does to the shared list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// `list`, `show`, `create`: nothing is taken and nothing is left.
    Read,
    /// `push`, `save`, `store`, and the bare `stash` everybody type: one entry is left, and its
    /// message is the only thing that can say whose it is.
    Push(Message),
    /// `pop`, `apply`, `drop`, `branch`: one entry is named (`pop` and `branch` drop it, `apply`
    /// reads it — and is judged here too, because the entry it names may not be this session's).
    Take(Which),
    /// `clear`: every entry there is, whoever stamped them.
    Clear,
    /// A `stash` stage this grammar cannot read: what it does to the list is unknown, and an
    /// unknown op against a shared list is not an op that touches nothing.
    Unreadable,
}

/// The message a push would leave, as far as the command's words say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// No `-m` and no positional text: git writes `WIP on <branch>: <sha> <subject>`, which names
    /// no session, so the entry would be nobody's to take — including this session's.
    Absent,
    /// The literal value of `-m`, or of `save`'s positional.
    Literal(String),
    /// A message the grammar could not read — `git stash push -m "$MSG"`. Nothing can be verified
    /// about a stamp that is not known before it is written.
    Unreadable,
}

/// Which entry an op names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Which {
    /// No argument, which is `stash@{0}`.
    Newest,
    /// A literal `stash@{N}`.
    At(usize),
    /// An argument that is there but is not a readable entry selector — a variable, a date, a
    /// path. Which entry it names is not knowable, so it is not assumable.
    Unreadable,
}

/// One `git stash` stage of a command, with the repository it runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    /// git's verb as spelled, for the sentence that refuses it.
    pub verb: String,
    pub effect: Effect,
    /// Where the op runs, as far as the command's words say.
    pub repo: Repo,
    /// The stage as the command spelled it.
    pub words: String,
}

/// The repository a stage's `git` runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repo {
    /// A directory the command reached by literal words, resolved against the session's workspace.
    At(PathBuf),
    /// A `cd` or a `-C` this grammar could not read. The stash is shared, so guessing the
    /// repository would judge one tree's entries against another tree's rules.
    Unreadable,
    /// No repository at or above the directory the stage runs in: git has nothing to stash.
    None,
}

/// Every `git stash` stage of a command, in source order, each with the repository it runs in.
///
/// The directory is walked by hand rather than taken from [`crate::intent::Baseline`], which keeps
/// one `cwd` for the whole line: `cd a && git stash pop && cd b && git stash push` names two
/// trees, and the shared list is one per repository.
pub fn ops(command: &str, workspace: &str, home: Option<&str>) -> Vec<Op> {
    let n = shell::normalise(command);
    let mut out = Vec::new();
    // The directory the stages run in: the session's workspace until a literal `cd` moves it, as
    // in layer A. `None` is the unreadable state, not "no directory yet".
    let mut cwd: Option<String> = Some(workspace.to_string());
    for stage in &n.stages {
        let program = stage.program_name();
        if matches!(program, Some("cd") | Some("pushd")) {
            cwd = match stage.argv.first().and_then(|w| w.text()) {
                Some("-") | Some("") | None => None,
                Some(target) => cwd.clone().map(|base| join(base, target, home)),
            };
            continue;
        }
        if program != Some("git") {
            continue;
        }
        // Words resolved to text, keeping WHICH of them the grammar could not read: an unreadable
        // verb or entry selector is a fact about the command, not an absence of one.
        let words: Vec<Option<&str>> = stage.argv.iter().map(|w| w.text()).collect();
        let (verb, rest) = git_subcommand(&words);
        if verb != Some("stash") {
            continue;
        }
        // `git -C DIR stash …` runs git in DIR for this stage only, and whose stash an op touches
        // follows that directory, not the session.
        let dir = match git_dash_c(&words) {
            // A `-C` whose value this grammar cannot read, or a `--git-dir` / `--work-tree` that
            // puts the repository somewhere else entirely. The tree is UNKNOWN, which is not the
            // same fact as "no `-C`" — and not the same decision either.
            Some(None) => None,
            Some(Some(target)) => match cwd.clone() {
                Some(base) => Some(join(base, &target, home)),
                None if target.starts_with('/') => Some(collapse(&expand_home(&target, home))),
                None => None,
            },
            None => cwd.clone(),
        };
        let repo = match dir {
            None => Repo::Unreadable,
            Some(dir) => match repo_root(Path::new(&dir)) {
                Some(root) => Repo::At(root),
                None => Repo::None,
            },
        };
        let (verb, effect) = effect_of(rest);
        out.push(Op {
            verb,
            effect,
            repo,
            words: stage_words(stage),
        });
    }
    out
}

/// What the words after `stash` do, and the verb as spelled. The first word is git's stash verb
/// unless it is a flag — a bare `git stash` and `git stash -u` are both a push.
fn effect_of(words: Vec<Option<&str>>) -> (String, Effect) {
    let (verb, rest) = match words.split_first() {
        None => ("push", &[][..]),
        Some((Some(word), rest)) if word.starts_with('-') => ("push", rest),
        Some((Some(word), rest)) => (*word, rest),
        Some((None, _)) => {
            return (String::from("stash"), Effect::Unreadable);
        }
    };
    let verb = verb.to_string();
    let effect = match verb.as_str() {
        "list" | "show" | "create" => Effect::Read,
        "clear" => Effect::Clear,
        "pop" | "apply" | "drop" => Effect::Take(which_of(rest, 0)),
        // `git stash branch <name> [<stash>]`: the first positional is the NEW branch's name, and
        // the entry it would drop is the second - which git leaves at `stash@{0}` when it is
        // absent, as it is for every other verb.
        "branch" => Effect::Take(which_of(rest, 1)),
        "push" | "save" | "store" => Effect::Push(message_of(&verb, rest)),
        // A verb this does not know. Refused rather than waved through: the list is shared, and a
        // new git verb is more likely to take something than to leave one.
        _ => Effect::Unreadable,
    };
    (verb, effect)
}

/// The entry an op names: the first positional argument after `skip` of them, which is where git
/// reads it (`skip` is 1 for `branch`, whose first positional is a branch name).
fn which_of(words: &[Option<&str>], mut skip: usize) -> Which {
    for word in words {
        match word {
            None => return Which::Unreadable,
            Some("--") => break,
            Some(w) if *w == "-" || w.starts_with('-') => continue,
            Some(w) => {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                return parse_selector(w).unwrap_or(Which::Unreadable);
            }
        }
    }
    Which::Newest
}

/// `stash@{2}`, `@{2}`, `refs/stash@{2}` → [`Which::At`]. Anything else — including
/// `stash@{yesterday}`, which git resolves by date — is `Unreadable`, not the newest entry.
fn parse_selector(word: &str) -> Option<Which> {
    let head = word.strip_prefix("refs/").unwrap_or(word);
    let tail = head
        .strip_prefix("stash@{")
        .or_else(|| head.strip_prefix("@{"))?;
    let index = tail.strip_suffix('}')?;
    index.parse::<usize>().ok().map(Which::At)
}

/// The message a push would leave. `save` and `store` name it positionally as well as with `-m`.
fn message_of(verb: &str, words: &[Option<&str>]) -> Message {
    let mut positional: Option<String> = None;
    let mut i = 0;
    while i < words.len() {
        let Some(word) = words[i] else {
            // Something that may be the message, and may be anything. An entry whose stamp is not
            // known before it is written cannot be verified after.
            return Message::Unreadable;
        };
        if word == "--" {
            break;
        }
        if word == "-m" || word == "--message" {
            return match words.get(i + 1) {
                Some(Some(v)) => Message::Literal(v.to_string()),
                Some(None) => Message::Unreadable,
                None => Message::Absent,
            };
        }
        if word.starts_with('-') {
            if let Some(rest) = word
                .strip_prefix("-m")
                .filter(|r| !r.starts_with('-'))
                .or_else(|| word.strip_prefix("--message="))
            {
                return Message::Literal(rest.to_string());
            }
            i += 1;
            continue;
        }
        if verb == "save" && positional.is_none() {
            positional = Some(word.to_string());
        }
        i += 1;
    }
    match positional {
        Some(m) => Message::Literal(m),
        None => Message::Absent,
    }
}

/// The session an entry's message stamps as its owner. git files a push `-m "X"` in the reflog as
/// `On <branch>: X` (and an unstamped one as `WIP on <branch>: <sha> <subject>`), and a branch or
/// ref name cannot hold a `:`, so the first `: ` is exactly the seam between git's part and the
/// message. Past the seam an owner is ONE token, and an id-shaped one: the `s-…` shape a
/// session's own is, which is also how [`crate::lifecycle::is_package_worktree`] reads an owner
/// directory. A person's message — "reformat the parser", or one word like "wip" — names nobody,
/// and the refusal for such an entry says it carries no session stamp rather than inventing an
/// owner. A shape this rule gets wrong changes the wording only: whether an entry may be TAKEN is
/// settled by [`stamped_by`], which compares the real id.
pub fn owner(message: &str) -> Option<&str> {
    let body = match message.split_once(": ") {
        Some((head, tail)) if head.starts_with("On ") || head.starts_with("WIP on ") => tail,
        _ => message,
    };
    let token = body.split(':').next().unwrap_or("").trim();
    (token.starts_with("s-") && token.len() > 2 && !token.chars().any(char::is_whitespace))
        .then_some(token)
}

/// Whether a message this session is about to write stamps it as this session's.
pub fn stamped_by(message: &str, session: &str) -> bool {
    !session.is_empty() && message.starts_with(&format!("{session}: "))
}

/// The stash entries of the repository at `dir`, `stash@{0}` first, or why there is no list to
/// read. No entries is `Ok(vec![])`: an empty list holds nothing of anybody's, so nothing is at
/// risk and there is nothing to ask about.
pub fn entries(dir: &Path) -> Result<Vec<String>, String> {
    entries_in(&common_dir(dir)?)
}

/// The same, from a repository's shared git directory - which two worktrees of one repository
/// resolve to, and which is why their stash lists are one list.
fn entries_in(common: &Path) -> Result<Vec<String>, String> {
    let log = common.join("logs/refs/stash");
    match std::fs::read_to_string(&log) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("`{}` cannot be read: {e}", log.display())),
        Ok(text) => {
            let mut out: Vec<String> = text
                .lines()
                .filter_map(|line| {
                    line.split_once('\t')
                        .map(|(_, subject)| subject.to_string())
                })
                .collect();
            // The reflog is written oldest first; `stash@{0}` is the newest.
            out.reverse();
            Ok(out)
        }
    }
}

/// The repository's SHARED git directory — where `refs/stash` lives — from a tree that may itself
/// be a worktree, whose `.git` is a FILE naming `…/.git/worktrees/<name>`.
fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    let dot = dir.join(".git");
    let meta = std::fs::symlink_metadata(&dot)
        .map_err(|e| format!("`{}` is not a git working tree: {e}", dir.display()))?;
    if meta.is_dir() {
        return Ok(dot);
    }
    let text = std::fs::read_to_string(&dot)
        .map_err(|e| format!("`{}` cannot be read: {e}", dot.display()))?;
    let target = text
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("`{}` says nothing about where its gitdir is", dot.display()))?;
    let gitdir = if target.starts_with('/') {
        PathBuf::from(target)
    } else {
        dir.join(target)
    };
    // A worktree's git directory names the repository's own, and the stash is the repository's.
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => {
            let c = c.trim();
            if c.is_empty() {
                gitdir
            } else if c.starts_with('/') {
                PathBuf::from(c)
            } else {
                gitdir.join(c)
            }
        }
        Err(_) => gitdir,
    };
    // Collapsed, because two trees of ONE repository must answer with one path: git writes a
    // worktree's `commondir` as `../..`, and `<repo>/.git/worktrees/x/../..` is the same
    // directory as `<repo>/.git` to the kernel and a different string to `==` - which is the
    // comparison that decides whether a command reaches THIS session's shared list.
    Ok(PathBuf::from(collapse(&common.to_string_lossy())))
}

/// The repository at or above `dir`, the way git finds one: the first directory holding a `.git`.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// `~/x` as the home the gate was handed. Anything else is left as spelled: an expansion this
/// cannot do is a directory it should not invent.
fn expand_home(word: &str, home: Option<&str>) -> String {
    match (word.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => format!("{}/{}", home.trim_end_matches('/'), rest),
        _ => word.to_string(),
    }
}

/// `a/b/../c` → `a/c`, so a path with a `..` in it is judged for the package shape on its own
/// components rather than on a spelling that names a directory two levels up.
fn collapse(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    let joined = parts.join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else if joined.is_empty() {
        String::from(".")
    } else {
        joined
    }
}

/// The stage's own words, for the sentence that refuses it. An unreadable word is named as one
/// rather than dropped, so the sentence cannot imply a command nobody typed.
fn stage_words(stage: &shell::Stage) -> String {
    let mut out = String::new();
    for word in std::iter::once(&stage.program).chain(stage.argv.iter()) {
        out.push(' ');
        match word.text() {
            Some(t) => out.push_str(t),
            None => out.push_str("$(…)"),
        }
    }
    out
}

/// git's subcommand past its global options, and everything after it. Over words already resolved
/// so that an unreadable one is still visible to the caller: a flag whose VALUE is unreadable
/// cannot be counted as the subcommand.
fn git_subcommand<'a>(argv: &[Option<&'a str>]) -> (Option<&'a str>, Vec<Option<&'a str>>) {
    let mut i = 0;
    while let Some(t) = argv.get(i) {
        match t {
            // An unreadable word where an option or its value should be: no subcommand is knowable.
            None => return (None, Vec::new()),
            Some(t) if !t.starts_with('-') => break,
            Some(t) if crate::intent::GIT_GLOBAL_TAKES_VALUE.contains(t) => i += 2,
            Some(_) => i += 1,
        }
    }
    let sub = argv.get(i).copied().flatten();
    (sub, argv.get((i + 1)..).unwrap_or(&[]).to_vec())
}

/// The directory of a git argv's LAST global `-C`, as git reads it (each `-C` changes directory,
/// so the last one is where the command runs), or `Some(None)` when the tree is not knowable: a
/// `-C` with an unreadable or absent value, or a `--git-dir` / `--work-tree` that moves the
/// repository out from under the directory.
///
/// [`crate::intent::git_dash_c_dir`] answers `None` for both "no `-C`" and "a `-C` whose value I
/// could not read", which is enough for a rule that leaves the directory alone; this rule refuses
/// or allows an op on a shared list, so the two are different answers and it reads the same words
/// itself. Only the options BEFORE the verb are scanned: a `-C` after `stash` is the verb's own
/// operand.
fn git_dash_c(words: &[Option<&str>]) -> Option<Option<String>> {
    let mut dir: Option<Option<String>> = None;
    let mut i = 0;
    while let Some(word) = words.get(i) {
        match word {
            // An unreadable word where an option should be: stop reading, keep what was learned.
            None => return dir,
            Some(word) if !word.starts_with('-') => break,
            Some("-C") => {
                dir = Some(
                    words
                        .get(i + 1)
                        .and_then(|w| w.map(str::to_string))
                        .filter(|d| !d.is_empty()),
                );
                i += 2;
            }
            Some(w) if w.starts_with("--git-dir") || w.starts_with("--work-tree") => {
                // The repository is named outright, somewhere this rule has no claim on its list.
                return Some(None);
            }
            Some(w) if crate::intent::GIT_GLOBAL_TAKES_VALUE.contains(w) => i += 2,
            Some(_) => i += 1,
        }
    }
    dir
}

/// A path argument resolved against the directory the stage runs in, `~` expanded.
fn join(base: String, target: &str, home: Option<&str>) -> String {
    let target = expand_home(target, home);
    if target.starts_with('/') {
        collapse(&target)
    } else {
        collapse(&format!("{base}/{target}"))
    }
}

/// Why this command may not run, or `None` when the shared stash has nothing to say about it.
///
/// The rule speaks to a session PLACED in a package worktree — one of the trees a repository's
/// packages put beside each other, which is what makes one shared list a hazard. A session whose
/// own tree is not one works where a person works, and their `git stash` is their own. Within a
/// package session it follows the STASH, not the directory: the same repository reached from its
/// main checkout or a sibling tree is the same list, so it is judged there too.
pub fn refusal(
    command: &str,
    workspace: &str,
    session: &str,
    home: Option<&str>,
) -> Option<String> {
    if session.is_empty() {
        return None;
    }
    // Which shared list this session works inside of. Nothing is judged without one: a session in
    // a bare directory, or in a repository that is not a package's, is outside this rule.
    let session_common = match repo_root(Path::new(workspace)) {
        Some(root) if crate::lifecycle::is_package_worktree(root.to_string_lossy().as_ref()) => {
            common_dir(&root).ok()
        }
        _ => None,
    }?;
    for op in ops(command, workspace, home) {
        if op.effect == Effect::Read {
            continue;
        }
        let root = match &op.repo {
            Repo::None => continue,
            Repo::Unreadable => {
                return Some(format!(
                    "{}: this grammar could not read which directory that `git` runs in, and the \
                     stash is one list per repository — so the rule cannot say whose entry it \
                     would take. Name the tree in words this reads (`cd <path> && …`, or \
                     `git -C <path> …`) and say it again.",
                    op.words
                ));
            }
            Repo::At(root) => root.clone(),
        };
        let common = match common_dir(&root) {
            Ok(common) => common,
            // Not a working tree this can read. No shared list of this session's is at stake, and
            // git refuses the command on its own.
            Err(_) => continue,
        };
        if common != session_common
            && !crate::lifecycle::is_package_worktree(root.to_string_lossy().as_ref())
        {
            continue;
        }
        let entries = match entries_in(&common) {
            Ok(entries) => entries,
            Err(why) => {
                return Some(format!(
                    "{}: the shared stash list of `{}` cannot be checked ({why}), and every \
                     worktree of this repository shares that list. Move the work out of the tree \
                     by hand, or commit it (`git commit -am \"wip: …\"`), rather than stashing.",
                    op.words,
                    root.display()
                ));
            }
        };
        if let Some(why) = check(&op, &entries, session) {
            return Some(why);
        }
    }
    None
}

/// How an entry is named by its index, in the verb's own shape: `branch` wants a branch name
/// before the entry, and every other verb takes the entry on its own.
fn index_hint(verb: &str) -> String {
    match verb {
        "branch" => String::from("git stash branch <name> stash@{N}"),
        v => format!("git stash {v} stash@{{N}}"),
    }
}

/// One op against the list as it stands. `None` is the permission.
fn check(op: &Op, entries: &[String], session: &str) -> Option<String> {
    match &op.effect {
        Effect::Read => None,
        Effect::Unreadable => Some(format!(
            "{}: what that `git stash` does to the shared stash list is not something this \
             grammar can read, and every worktree of this repository takes from the SAME list. \
             Spell the verb and the entry literally (`git stash pop stash@{{0}}`), or move the \
             work by hand.",
            op.words
        )),
        Effect::Push(message) => match message {
            Message::Literal(m) if stamped_by(m, session) => None,
            Message::Literal(m) => match owner(m) {
                Some(o) if o != session => Some(format!(
                    "{}: a stash entry may only be stamped as the session that pushed it, and \
                     `{m}` names `{o}`. Write `git stash push -m \"{session}: …\"`.",
                    op.words
                )),
                _ => Some(format!(
                    "{}: an entry left in this repository's shared stash must carry this \
                     session's id, or nobody can tell whose it is — yours included. Write \
                     `git stash push -m \"{session}: …\"`.",
                    op.words
                )),
            },
            Message::Absent => Some(format!(
                "{}: a bare `git stash` leaves an entry stamped `WIP on <branch>`, which names no \
                 session, and every worktree of this repository shares that one list — the next \
                 session's `git stash pop` would take it. Write `git stash push -m \
                 \"{session}: …\"`.",
                op.words
            )),
            Message::Unreadable => Some(format!(
                "{}: the message is something this grammar cannot read, so the rule cannot see \
                 whether the entry it leaves carries this session's id. Spell it: `git stash push \
                 -m \"{session}: …\"`.",
                op.words
            )),
        },
        Effect::Take(which) => {
            let at = match which {
                Which::Newest => 0,
                Which::At(at) => *at,
                Which::Unreadable => {
                    return Some(format!(
                        "{}: the entry it names is not something this grammar can read, so the \
                         rule cannot tell whether it is this session's — and the list is shared \
                         by every worktree of the repository. Name it by its index: `{}`, from \
                         your own `git stash list`.",
                        op.words,
                        index_hint(&op.verb)
                    ));
                }
            };
            // An index past the end is git's own refusal, and no entry of anybody's is touched.
            let message = entries.get(at)?;
            match owner(message) {
                Some(o) if o == session => None,
                Some(o) => Some(format!(
                    "{}: `stash@{{{at}}}` of this repository's shared stash is stamped as `{o}`'s, \
                     not this session's ({message}). Every worktree of one repository takes from \
                     the SAME list, so an entry `{o}` pushed is not this one's to take. Name your \
                     own entry by its index (`{}`, from your own `git stash list`), or leave it \
                     to `{o}`.",
                    op.words,
                    index_hint(&op.verb)
                )),
                None => Some(format!(
                    "{}: `stash@{{{at}}}` of this repository's shared stash carries no session \
                     stamp ({message}) — a person pushed it, or a session predating this rule \
                     did. Take your own entry by its index (`{}`), or commit your work and leave \
                     that one.",
                    op.words,
                    index_hint(&op.verb)
                )),
            }
        }
        Effect::Clear => {
            let others: Vec<String> = entries
                .iter()
                .filter(|m| owner(m) != Some(session))
                .map(|m| match owner(m) {
                    Some(o) => format!("`{o}`"),
                    None => String::from("one with no session stamp"),
                })
                .collect();
            if others.is_empty() {
                return None;
            }
            Some(format!(
                "{} would drop EVERY entry of this repository's shared stash, and these are not \
                 this session's: {}. Drop your own by its index instead (`git stash drop \
                 stash@{{N}}`).",
                op.words,
                others.join(", ")
            ))
        }
    }
}
