//! `letibot-multi` - one executable, several roles.
//!
//! A person types `letibot`. `sudo` runs a program path with no arguments. The
//! daemon execs the render helpers by path. Those three callers cannot agree on an
//! interface, so this binary offers both and picks between them:
//!
//! ```text
//!   invoked as                         by whom            example
//!   ─────────────────────────────────  ─────────────────  ────────────────────────────
//!   harnessd                           systemd/operator   …/harnessd --workspace …
//!   letibot-tui                        a person           …/letibot-tui --socket S
//!   letibot-askpass                    sudo, by path      SUDO_ASKPASS=…/letibot-askpass
//!   letibot-m1                         the rig            …/letibot-m1
//!   letibot-render / -render-qwen      the fidelity gate  …/letibot-render <path>
//!
//!   letibot-multi <word> [args…]       the launcher       letibot-multi stats --since 1d
//! ```
//!
//! # Why argv[0] and not only subcommands
//!
//! `sudo` is handed a program path and invokes it with no arguments - the prompt
//! is `argv[1]`, so `letibot askpass` cannot work there; there is nowhere to put the
//! word `askpass`. `crates/harnessd/src/sudo.rs` writes `SUDO_ASKPASS=…` pointing at a
//! file and looks for that file beside the daemon by name. So a role has to be
//! reachable from the name the file is installed under, which is what a symlink gives
//! it. The same is true of anything exec'd rather than typed: it knows a path, not a
//! CLI. Subcommands exist for the roles a PERSON starts; both, not either.
//!
//! # Why one binary
//!
//! The installed binaries all link `sessionlog`, `transcript`, `tools` and `provider`.
//! One binary links each once, so `askpass` does not cost a whole Rust runtime, and it is
//! one download, one checksum, one version.
//!
//! # The name table is a REGISTRY, and a duplicate is refused at BUILD time
//!
//! A dispatch table can hold a name twice. Rust does not refuse a duplicate `match` arm:
//! it warns `unreachable pattern`, the build succeeds, and the first arm wins by source
//! order. With the clippy step advisory, nothing would catch it.
//!
//! So there is one table, and the two `const` assertions below make a duplicate a
//! COMPILE ERROR with the offence in the message. Deliberately stronger than a test,
//! because a test that does not gate is the same as no test - and stronger than the
//! `match` this replaced, which could not see across the two kinds.
//!
//! # The symlinks are the interface, so they are load-bearing
//!
//! A packaging bug that drops `letibot-askpass` makes `sudo` fall back silently to a
//! terminal that is not there. `install.sh` creates the symlinks and verifies each one lands.

use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

mod blobs;
mod boundary;
mod browser;
mod catalogue;
mod config_ref;
mod doctor;
mod findings;
mod gc;
mod github;
mod loglevel;
pub mod migrate;
mod notes;
mod roles;
mod rooms;
mod schedule;
mod session;
mod stats;
mod store;
mod targets;
mod whereis;
mod workflow;

/// What this invocation is being asked to be. No catch-all variant: an unknown name is an
/// error rather than a guess, because the guess would be "be the daemon" for a typo, and that is
/// a long-running process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `sudo`'s helper: one question over the socket, answer on stdout.
    Askpass,
    /// The generic helper: what a program asks the person for, `--for` and all. Installed as
    /// `letibot-secret`, and what `letibot-askpass` is a thin wrapper over.
    Secret,
    /// The session owner: socket, store, model connection.
    Daemon,
    /// A head: the terminal interface, attached to a daemon.
    Head,
    /// The M1 measurement, an offline exit criterion.
    M1,
    /// The GLM renderer, for the fidelity gate.
    Render,
    /// The Qwen renderer, for the fidelity gate.
    RenderQwen,
}

/// Every role, for the compile-time checks and for tests.
pub const ALL_ROLES: &[Role] = &[
    Role::Askpass,
    Role::Secret,
    Role::Daemon,
    Role::Head,
    Role::M1,
    Role::Render,
    Role::RenderQwen,
];

/// How a name reaches a role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A file NAME, for `argv[0]` - the symlink `install.sh` creates.
    Program,
    /// A WORD a person types after `letibot`.
    Word,
}

/// THE TABLE. One entry per name: what it means, and how it is reached. Exactly one
/// [`Kind::Program`] entry per role - the name `install.sh` symlinks and the name messages
/// print. Both of those are asserted below.
pub const REGISTRY: &[(&str, Role, Kind)] = &[
    // The names as installed: what a symlink is called, and what `argv[0]` says.
    ("harnessd", Role::Daemon, Kind::Program),
    ("letibot-tui", Role::Head, Kind::Program),
    ("letibot-askpass", Role::Askpass, Kind::Program),
    ("letibot-secret", Role::Secret, Kind::Program),
    ("letibot-m1", Role::M1, Kind::Program),
    ("letibot-render", Role::Render, Kind::Program),
    ("letibot-render-qwen", Role::RenderQwen, Kind::Program),
    // The words a person types. `tui` and `head` both map to the head on purpose, because
    // the crate is `crates/tui` and the protocol calls it a head - and they are two entries
    // in one table rather than an alternation in a match arm, which is what can be checked.
    ("daemon", Role::Daemon, Kind::Word),
    ("tui", Role::Head, Kind::Word),
    ("head", Role::Head, Kind::Word),
    ("askpass", Role::Askpass, Kind::Word),
    ("secret", Role::Secret, Kind::Word),
    ("m1", Role::M1, Kind::Word),
    ("render", Role::Render, Kind::Word),
    ("render-qwen", Role::RenderQwen, Kind::Word),
];

// --- the checks, all of them at compile time ------------------------------------

/// `==` for `&str` in a `const fn`: the operator cannot be used in const context.
const fn name_eq(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() != y.len() {
        return false;
    }
    let mut i = 0;
    while i < x.len() {
        if x[i] != y[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `==` for `Role` in a `const fn`, for the same reason.
const fn role_eq(a: Role, b: Role) -> bool {
    matches!(
        (a, b),
        (Role::Askpass, Role::Askpass)
            | (Role::Secret, Role::Secret)
            | (Role::Daemon, Role::Daemon)
            | (Role::Head, Role::Head)
            | (Role::M1, Role::M1)
            | (Role::Render, Role::Render)
            | (Role::RenderQwen, Role::RenderQwen)
    )
}

/// Every name is unique - across BOTH kinds, so a word may not collide with a program
/// name either. That cross-kind collision is the one a `match` could never see.
const fn is_disjoint(reg: &[(&str, Role, Kind)]) -> bool {
    let mut i = 0;
    while i < reg.len() {
        let mut j = i + 1;
        while j < reg.len() {
            if name_eq(reg[i].0, reg[j].0) {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Every role has exactly one `Program` name, and at least one `Word` - a role nobody
/// can type is a role nobody can use, and a role with two program names is a symlink
/// question with no answer.
const fn every_role_has_one_program_name(reg: &[(&str, Role, Kind)]) -> bool {
    let mut r = 0;
    while r < ALL_ROLES.len() {
        let mut programs = 0;
        let mut words = 0;
        let mut i = 0;
        while i < reg.len() {
            if role_eq(reg[i].1, ALL_ROLES[r]) {
                match reg[i].2 {
                    Kind::Program => programs += 1,
                    Kind::Word => words += 1,
                }
            }
            i += 1;
        }
        if programs != 1 || words == 0 {
            return false;
        }
        r += 1;
    }
    true
}

/// The build refuses a duplicate or an unreachable name. See the module docs: a
/// repeated `match` arm is only a warning, and the first one silently wins.
const REGISTRY_IS_DISJOINT: () = assert!(
    is_disjoint(REGISTRY),
    "a name appears twice in the dispatch table — a name that can mean two roles \
     resolves by source order, which is not a decision anybody made"
);

const EVERY_ROLE_IS_REACHABLE: () = assert!(
    every_role_has_one_program_name(REGISTRY),
    "a role does not have exactly one Program name and at least one Word — the \
     Program name is the symlink install.sh creates and the name messages print"
);

// --- the lookups -----------------------------------------------------------------

impl Role {
    /// The role a program NAME means, for the `argv[0]` path. Takes a file name, not a path, so
    /// this stays a pure string match. `None` for `letibot` itself - that is the dispatcher -
    /// and for anything unrecognised.
    pub fn from_argv0(name: &OsStr) -> Option<Role> {
        lookup(name.to_str()?, Kind::Program)
    }

    /// The role a typed WORD means, for the subcommand path.
    pub fn from_subcommand(word: &str) -> Option<Role> {
        lookup(word, Kind::Word)
    }

    /// The name this role is installed under, for messages and for packaging.
    pub fn program(self) -> &'static str {
        REGISTRY
            .iter()
            .find(|(_, r, k)| *r == self && *k == Kind::Program)
            .map(|(n, _, _)| *n)
            .expect("every role has exactly one Program name, asserted at compile time")
    }

    /// Every name this role answers to, for `--help` and for tests.
    pub fn names(self) -> impl Iterator<Item = (&'static str, Kind)> {
        REGISTRY
            .iter()
            .filter(move |(_, r, _)| *r == self)
            .map(|(n, _, k)| (*n, *k))
    }
}

fn lookup(name: &str, kind: Kind) -> Option<Role> {
    REGISTRY
        .iter()
        .find(|(n, _, k)| *k == kind && *n == name)
        .map(|(_, r, _)| *r)
}

/// Every word `letibot <word>` answers with a verb, sorted, printed by `--verbs`. A person types
/// these and nothing invokes them by path, so they have no symlink and no row in the table above.
pub const VERB_WORDS: &[&str] = &[
    "attach",
    "blobs",
    "boundary",
    "browser",
    "catalogue",
    "dash",
    "doctor",
    "fb",
    "findings",
    "gc",
    "hold",
    "holds",
    "log-level",
    "migrate",
    "notes",
    "release",
    "rooms",
    "schedule",
    "session",
    "shadow",
    "stats",
    "ui",
    "where",
    "workflow",
];

/// Sorted, so a reader can find a word and a diff cannot reorder it silently.
const VERB_WORDS_ARE_SORTED: () = {
    let mut i = 1;
    while i < VERB_WORDS.len() {
        if !bytes_less(VERB_WORDS[i - 1].as_bytes(), VERB_WORDS[i].as_bytes()) {
            panic!("VERB_WORDS is not sorted and unique");
        }
        i += 1;
    }
};

/// Strict byte order for two names, as a `const fn`: `PartialOrd` on slices is not const.
const fn bytes_less(a: &[u8], b: &[u8]) -> bool {
    let (mut i, mut j) = (0, 0);
    loop {
        if i == a.len() {
            return j < b.len();
        }
        if j == b.len() {
            return false;
        }
        if a[i] != b[j] {
            return a[i] < b[j];
        }
        i += 1;
        j += 1;
    }
}

/// One word per line, nothing else: a launcher reads this to tell a verb from a prompt, so it is a
/// list for a program and not a help page.
fn print_verbs() {
    let () = VERB_WORDS_ARE_SORTED;
    for word in VERB_WORDS {
        println!("{word}");
    }
}

/// The words the dispatcher answers that `--verbs` does not print: `store` is the operator's
/// repair, `verbs` and `help` are the lists. They are here so the door below cannot call one of
/// them a typo — a word the launcher's own arm routes never reaches the door, and an arm that ever
/// grew a fall-through would otherwise bill a turn for the word it just refused to run.
const EXTRA_WORDS: &[&str] = &["help", "store", "verbs"];

/// Every word this binary answers as a bare first word: the role words from the table above, the
/// verb words and the three the lists are. Sorted and unique, because a refusal that lists what a
/// person can type instead lists it in one order, and a diff must not reorder it silently.
pub fn answerable_words() -> Vec<&'static str> {
    let () = REGISTRY_IS_DISJOINT;
    let mut words: Vec<&'static str> = REGISTRY
        .iter()
        .filter(|(_, _, kind)| *kind == Kind::Word)
        .map(|(name, _, _)| *name)
        .collect();
    words.extend_from_slice(VERB_WORDS);
    words.extend_from_slice(EXTRA_WORDS);
    words.sort_unstable();
    words.dedup();
    words
}

/// A first argument that could only be meant as a subcommand: a bare word of two characters or
/// more, all of them lowercase letters, digits or `-`, beginning with a letter. Everything else is
/// prose, and the shape is what makes the refusal safe: a prompt with a space in it (`"fix the
/// failing test"`), a word with a capital, an accent or an apostrophe, and a flag are all still
/// prompts. Two characters is the floor because the shortest word any part of this command answers
/// is two letters (`fb`, `gc`), so a single letter has read as a prompt and still does. Text after
/// `--` is never asked: it is a prompt by the person's saying so.
pub fn looks_like_a_subcommand(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The nearest word in `vocabulary` to `word`, by edit distance, or `None` when nothing is near
/// enough to be a typo of it: two edits for a word of four letters or more, one below that, so `fb`
/// is never offered for `gc` and a word from another language is offered nothing. Ties go to the
/// earliest in the list, which is sorted, so the same typo suggests the same word on every box.
pub fn nearest_word<'v>(word: &str, vocabulary: &[&'v str]) -> Option<&'v str> {
    let bound = if word.chars().count() >= 4 { 2 } else { 1 };
    let mut best: Option<(usize, &str)> = None;
    for candidate in vocabulary {
        let distance = edit_distance(word, candidate, bound);
        if distance <= bound && !best.is_some_and(|(seen, _)| distance >= seen) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, word)| word)
}

/// Levenshtein distance, given up to `bound` edits. A row whose smallest value already exceeds the
/// bound cannot come back down, so a word that is not close is answered in one row rather than a
/// table: the refusal asks about one word per mistake, and this is a shell's door, not a spell
/// checker.
fn edit_distance(a: &str, b: &str, bound: usize) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > bound {
        return bound + 1;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let substituted = previous[j] + usize::from(ca != cb);
            row.push(substituted.min(row[j] + 1).min(previous[j + 1] + 1));
        }
        if row.iter().min().copied().unwrap_or(0) > bound {
            return bound + 1;
        }
        previous = row;
    }
    previous[b.len()]
}

/// `letibot-multi --check-word WORD` — the question the launcher asks before it treats a word as a
/// prompt, so that the rule lives with the words rather than being copied into a shell. One token
/// on stdout, and the exit code says the same thing:
///
/// | line 1    | exit | meaning                                                            |
/// |-----------|------|--------------------------------------------------------------------|
/// | `prompt`  | 0    | WORD is prose: run it                                              |
/// | `verb`    | 0    | WORD is a verb this binary answers; a launcher with no arm says so  |
/// | `role`    | 0    | WORD is a role this binary runs; a launcher runs no roles           |
/// | `unknown` | 2    | WORD is command-shaped and matches none                             |
///
/// For `unknown` the second line is the nearest verb, or `-` when nothing is near, and the third
/// the verbs there are, so the launcher refuses in its own words with the list it is able to run.
/// A binary too old to answer this door prints nothing and exits 2, and the launcher takes the word
/// as a prompt: the door can sharpen a refusal, never invent one.
fn check_word(args: &[String]) -> ExitCode {
    let Some(word) = args.first().map(String::as_str) else {
        eprintln!("letibot: --check-word takes one word");
        return ExitCode::from(2);
    };
    match word_answer(word) {
        WordAnswer::Prompt => {
            println!("prompt");
            ExitCode::SUCCESS
        }
        WordAnswer::Verb => {
            println!("verb");
            ExitCode::SUCCESS
        }
        WordAnswer::Role => {
            println!("role");
            ExitCode::SUCCESS
        }
        WordAnswer::Unknown(near) => {
            println!("unknown");
            println!("{}", near.unwrap_or("-"));
            println!("{}", VERB_WORDS.join(" "));
            ExitCode::from(2)
        }
    }
}

/// What the door answers, as a value, so the rule is testable without a child process and the
/// printer above is only the spelling of it. `Unknown` carries the nearest verb, `None` when
/// nothing is near enough to be a typo of it.
#[derive(Debug, PartialEq, Eq)]
pub enum WordAnswer {
    /// Not shaped like a command: a prompt, as it has always been.
    Prompt,
    /// A verb word, or one of the words the dispatcher answers without printing in `--verbs`.
    Verb,
    /// A role word. `letibot-multi` runs it; the launcher has no arm for any role.
    Role,
    /// Command-shaped, and nothing answers it.
    Unknown(Option<&'static str>),
}

pub fn word_answer(word: &str) -> WordAnswer {
    if VERB_WORDS.contains(&word) || EXTRA_WORDS.contains(&word) {
        return WordAnswer::Verb;
    }
    if Role::from_subcommand(word).is_some() {
        return WordAnswer::Role;
    }
    if !looks_like_a_subcommand(word) {
        return WordAnswer::Prompt;
    }
    WordAnswer::Unknown(nearest_word(word, VERB_WORDS))
}

fn main() -> ExitCode {
    // The two const assertions are used here so they cannot be optimised away, and so
    // a reader who greps for `assert` finds the check in the flow rather than only in
    // a const block somewhere above.
    let () = REGISTRY_IS_DISJOINT;
    let () = EVERY_ROLE_IS_REACHABLE;

    let mut argv = std::env::args_os();
    let arg0 = argv.next().unwrap_or_default();
    let rest: Vec<std::ffi::OsString> = argv.collect();

    // The name we were invoked by wins. A symlink called `letibot-askpass` is
    // `sudo` talking, and its first argument is the prompt - reading it as a
    // subcommand would eat the prompt and then refuse an unknown role.
    if let Some(role) = Path::new(&arg0).file_name().and_then(Role::from_argv0) {
        return roles::run(role, &rest);
    }

    // Otherwise this is a person typing. `letibot <word> [args…]`, or bare `letibot`
    // for the launcher.
    match rest.first().and_then(|s| s.to_str()) {
        Some(word) => match Role::from_subcommand(word) {
            Some(role) => roles::run(role, &rest[1..]),
            None => {
                // Verbs over the metrics file , not roles: nothing invokes them by
                // a program name, so they have no symlink and no row in the table.
                let tail = || -> Vec<String> {
                    rest[1..]
                        .iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect()
                };
                if word == "stats" {
                    stats::run_stats(&tail())
                } else if word == "--verbs" || word == "verbs" {
                    // The list a launcher reads before it treats a word as a prompt: one copy of
                    // "what letibot answers", so a verb cannot become a billed turn by omission.
                    print_verbs();
                    ExitCode::SUCCESS
                } else if word == "--check-word" {
                    // The launcher's other question: not "what are the words" but "is THIS one of
                    // them", with the nearest one attached, so a typo of a command is not billed
                    // as a one-shot turn.
                    check_word(&tail())
                } else if word == "holds" {
                    // What every owner of this box holds, read off the store and the disk: a plan's
                    // input, and the answer to `letibot gc` being all there is yet.
                    gc::run_holds(&tail())
                } else if word == "gc" {
                    gc::run_gc(&tail())
                } else if word == "hold" {
                    // The one opt-out from every automatic close, and the operator's alone.
                    gc::run_hold(&tail())
                } else if word == "release" {
                    gc::run_release(&tail())
                } else if word == "where" || word == "--where" {
                    // Which daemon serves a folder, for a program that drives letibot and must
                    // not re-derive the socket's hash. `scripts/letibot --where` execs it.
                    whereis::run(&tail())
                } else if word == "blobs" {
                    blobs::run(&tail())
                } else if word == "boundary" {
                    boundary::run(&tail())
                } else if word == "notes" {
                    notes::run(&tail())
                } else if word == "shadow" {
                    letibot_harnessd::shadow::replay::run(&tail())
                } else if word == "browser" {
                    browser::run(&tail())
                } else if word == "catalogue" {
                    // What this box's model catalogue is, and a fetch on demand: the daemon keeps
                    // it fresh by age, and a person asking here is not that rule.
                    catalogue::run(&tail())
                } else if word == "dash" || word == "ui" {
                    // `letibot dash start|list|once|run` and `letibot ui validate FILE`: the box's
                    // live dashboards and the component checker, from the crate that owns them.
                    letibot_dash::cli::run(&tail())
                } else if word == "rooms" {
                    rooms::run(&tail())
                } else if word == "schedule" {
                    schedule::run(&tail())
                } else if word == "workflow" {
                    workflow::run(&tail())
                } else if word == "log-level" {
                    // A running daemon's log level, moved live over its socket: the daemon's own
                    // `/log-level`, so no restart and no second spelling of what a level is.
                    loglevel::run(&tail())
                } else if word == "fb" {
                    stats::run_fb(&tail())
                } else if word == "migrate" || word == "--migrate" {
                    // The spelling the operator and the brief use, so the launcher can pass
                    // its own line through unchanged: `letibot --migrate SESSION --to NAME`.
                    migrate::run(&tail())
                } else if word == "attach" {
                    // `letibot attach github <org|owner/repo>`: a source and then a scope, checked
                    // before anything is polled so a typo is not a seat on somebody else's repo.
                    github::run(&tail())
                } else if word == "session" {
                    session::run(&tail())
                } else if word == "store" {
                    // The operator's repair of a move a dead import left half-written.
                    store::run(&tail())
                } else if word == "findings" {
                    // WP33b: one finding's repro, run in a firecode VM over one sha, and its
                    // verdict appended to the findings table. Never on this host.
                    findings::run(&tail())
                } else if word == "doctor" {
                    doctor::run(&tail())
                } else if word == "--config-reference" {
                    config_ref::reference(&tail())
                } else if word == "--config-header" {
                    config_ref::header(&tail())
                } else if word == "--help" || word == "-h" || word == "help" {
                    print_usage();
                    ExitCode::SUCCESS
                } else if word == "--version" || word == "-V" {
                    println!("letibot {}", env!("CARGO_PKG_VERSION"));
                    ExitCode::SUCCESS
                } else if migrate::is_far_verb(word) {
                    // The far side of a move runs THIS binary's own sub-verbs: a host's
                    // `letibot --export-session …` is this same executable at the same commit, so
                    // the verb is recognised here and passed on with its flags.
                    let mut line = vec![word.to_string()];
                    line.extend(tail());
                    migrate::run(&line)
                } else {
                    // The same answer the launcher is given, in the binary's own words: the list, the
                    // nearest match, and no usage page — a wall of roles is what a person reads none
                    // of while holding a typo. The first line keeps its old shape, which tests and the
                    // install docs both read as "this binary is not the launcher".
                    eprintln!("letibot: no such role: {word}");
                    if let Some(near) = nearest_word(word, &answerable_words()) {
                        eprintln!("         did you mean `{near}`?");
                    }
                    eprintln!(
                        "         the words this binary answers: {}",
                        answerable_words().join(" ")
                    );
                    eprintln!("         run `letibot --help` for the roles and the verbs");
                    ExitCode::from(2)
                }
            }
        },
        None => roles::launcher(),
    }
}

/// One line per command, and every line's description at one column. Written as a raw
/// string because the `\` continuation dropped the indent from every wrapped
/// line, and a usage whose columns wander is one nobody finishes reading.
fn print_usage() {
    println!(
        "\
letibot {} — one binary, several roles

USAGE
  letibot                     start or attach to this folder's session
  letibot <role> [args…]      run one role
  letibot <verb> [args…]      read metrics, mark a turn, move a session, seat a reviewer

ROLES
  daemon                      the session owner (also installed as `harnessd`)
  tui | head                  a head, attached to a daemon
  askpass [PROMPT]            what `sudo`, `ssh` and `git` run (also installed as
                              `letibot-askpass`)
  secret ask --for TEXT       ask the person for a secret and print it: --key NAME,
                              --keep 15m, --prompt TEXT, --host NAMES (also installed
                              as `letibot-secret`)
  m1                          the M1 measurement
  render | render-qwen        the renderers the fidelity gate runs

VERBS
  stats [VERB]                read metrics.db: today, waits, deliveries, tools, models,
                              turns, feedback, session ID, sql
  boundary [--mode NAME]      what a command gets: paths, network, env, hidden
  notes path|push             the notes checkout, and the one step that pushes it
  shadow replay SESSION|DIR   score a shadow job against logged sessions, read-only;
                              --job turn_end|during|permission, --model M
  browser [VERB]              the Chrome extension's bridge on 127.0.0.1 (docs/browser.md):
                              install, start, stop, restart, off, on, status, logs
  catalogue [refresh]         this box's model catalogue (docs/providers.md): its cache, its
                              age, the providers it carries and each preset's default model;
                              `refresh` fetches models.dev now and says which models moved
  rooms [VERB]                the box's room coordinator (docs/room.md): bare runs it in the
                              foreground; the same verbs as browser
  schedule VERB [ARGS]        the fleet scheduler (docs/scheduler.md): ls, run, pause,
                              resume; `pause --all` or ~/.config/letibot/scheduler.off stop it
  workflow VERB [ARGS]        a workflow compiled to wasm (docs/workflows.md): run MODULE,
                              resume RUN, ls
  log-level session|room      a running daemon's log level, moved live over its socket: `warn`,
   [LEVEL] [--persist]         `info`, `debug`; omit LEVEL to read it, `--persist` to keep it
                              across restarts
  fb --session S [+|-] NOTE   mark a session's last turn from a shell
  migrate SESSION --to HOST   move a session's whole daemon to a host, or back with
                              `--to local` (`letibot --migrate` is the same verb)
  attach github <scope>       the reviewer seat on an org or `owner/repo`: one session per
                              open pull request, one review per push, drafts until
                              `[github] post` and a token are set
  session VERB [ARGS]         the stored sessions: list, show, rename, archive, unarchive,
                              delete (`letibot session --help`)
  store forget-import ID      clear the marker a dead import left, so the move can be retried
  findings verify ID --sha    run a finding's repro (docs/review/ID/repro.sh) in a firecode VM on
   SHA                        that sha and append the verdict to its evidence — never on this host
  where [FOLDER]              the socket this folder's daemon listens on and whether it is up:
                              `--ensure` starts it, `--json` prints socket, live, project
                              and folder in one object (`letibot --where` is the same verb)
  --config-reference [FILE]   every option of every config file, or of one; `--markdown`
                              prints docs/config/FILE.md
  --config-header FILE        write the reference block into a TOML config file's header
                              (FILE.bak first; nothing outside the block changes)
  doctor [--json]             what this box gives letibot, one row per check, and the
                              command that fixes each warn or FAIL; exit 0 ok, 1 warn, 2 FAIL
  --verbs                     every verb word above, one per line: what a launcher reads to
                              tell a verb from a prompt
  holds [OWNER]               what every owner holds on disk - its cgroup with its process
                              count and memory, its VM, its copies, its worktree and target
  gc [OWNER]                  what would be reaped, why, when; `--log` shows the journal.
                              `--now` DOES it for compute: a cgroup, a VM, a daemon
  hold OWNER [--for 2d]       keep an owner from every automatic close (no `--for` is for
                              ever); `release OWNER` lets go again. The only opt-out there is

Every verb answers for itself: `letibot <verb> --help` says what it takes, which
flags have defaults, and one example. A role is reachable by its own name through a
symlink, which is how anything that invokes a PATH rather than typing a command
reaches it — `sudo` runs the askpass helper with no arguments but the prompt.
",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every role is reachable BOTH ways, which is the ruling: argv[0] for the machine
    /// and a word for the person. A role that can only be reached one way is a role
    /// that is half-wired, and this is the test that would have said so.
    #[test]
    fn every_role_is_reachable_by_name_and_by_word() {
        for role in ALL_ROLES.iter().copied() {
            let names: Vec<(&str, Kind)> = role.names().collect();
            let programs: Vec<&str> = names
                .iter()
                .filter(|(_, k)| *k == Kind::Program)
                .map(|(n, _)| *n)
                .collect();
            let words: Vec<&str> = names
                .iter()
                .filter(|(_, k)| *k == Kind::Word)
                .map(|(n, _)| *n)
                .collect();
            assert_eq!(
                programs.len(),
                1,
                "{role:?} must have exactly one program name"
            );
            assert!(!words.is_empty(), "{role:?} must be typable");
            // And each name round-trips through the lookup that will be used for it.
            assert_eq!(
                Role::from_argv0(OsStr::new(programs[0])),
                Some(role),
                "{} does not round-trip through from_argv0",
                programs[0]
            );
            for w in words {
                assert_eq!(
                    Role::from_subcommand(w),
                    Some(role),
                    "{w} does not round-trip through from_subcommand"
                );
            }
        }
    }

    /// The dispatcher's own name and the launcher's are never roles. Resolving either by
    /// substring is how a second daemon gets started, so this is asserted rather than assumed.
    #[test]
    fn the_dispatchers_own_name_is_not_a_role_in_either_table() {
        for name in ["letibot-multi", "letibot", "Letibot", "letibot ", ""] {
            assert_eq!(Role::from_argv0(OsStr::new(name)), None, "argv0 {name:?}");
            assert_eq!(Role::from_subcommand(name), None, "word {name:?}");
        }
    }

    /// The near-misses, so a future edit cannot make one resolve by accident.
    #[test]
    fn names_that_are_almost_right_do_not_resolve() {
        for wrong in [
            "letibot-askpas",
            "letibot-TUI",
            "harness",
            "Harnessd",
            "letibot-tui2",
            "tui2",
            "daemon2",
            "render-quen",
        ] {
            assert_eq!(Role::from_argv0(OsStr::new(wrong)), None, "argv0 {wrong:?}");
            assert_eq!(Role::from_subcommand(wrong), None, "word {wrong:?}");
        }
        // The path name is not a word, and a word is not a path name.
        assert_eq!(Role::from_subcommand("harnessd"), None);
        assert_eq!(Role::from_subcommand("letibot-tui"), None);
        assert_eq!(Role::from_argv0(OsStr::new("daemon")), None);
        assert_eq!(Role::from_argv0(OsStr::new("tui")), None);
    }

    /// The table itself, checked as data - the const assertion makes a duplicate
    /// impossible to BUILD, and this makes the failure readable if somebody removes
    /// the assertion.
    #[test]
    fn the_registry_holds_no_duplicate_name_and_every_role_has_a_program_name() {
        let mut seen: Vec<&str> = Vec::new();
        for (name, _, _) in REGISTRY {
            assert!(!seen.contains(name), "{name} appears twice in the registry");
            seen.push(name);
        }
        for role in ALL_ROLES.iter().copied() {
            let programs = REGISTRY
                .iter()
                .filter(|(_, r, k)| *r == role && *k == Kind::Program)
                .count();
            assert_eq!(programs, 1, "{role:?} needs exactly one Program name");
        }
        assert_eq!(
            REGISTRY.len(),
            seen.len(),
            "the registry has fewer entries than names, which means a name was dropped"
        );
    }

    /// The shape that makes the refusal safe: only a bare lowercase word reads as a command, so
    /// every prompt anyone has ever passed — a phrase, a capitalised word, an accented one, a
    /// possessive — is still a prompt, and a flag was never a candidate.
    #[test]
    fn only_a_bare_lowercase_word_looks_like_a_subcommand() {
        for word in ["whereis", "statss", "hods", "fb", "gc", "render-qwen", "a1"] {
            assert!(looks_like_a_subcommand(word), "{word} is command-shaped");
        }
        for prose in [
            "",
            "a",
            "Fix",
            "FIX",
            "fix the failing test",
            "one question",
            "don't",
            "é",
            "fix_the_bug",
            "-x",
            "--json",
            "1fix",
            "fix.",
            "fix/",
        ] {
            assert!(
                !looks_like_a_subcommand(prose),
                "{prose:?} is prose and must stay a prompt"
            );
        }
    }

    /// A suggestion is offered only for a word that is plausibly a typo of one. `whereis` is the
    /// operator's own typo; `hello` and a word from another language are offered nothing,
    /// because a refusal that guesses is worse than one that says it knows none.
    #[test]
    fn the_nearest_word_is_a_typo_and_not_a_guess() {
        assert_eq!(nearest_word("whereis", VERB_WORDS), Some("where"));
        assert_eq!(nearest_word("hods", VERB_WORDS), Some("holds"));
        assert_eq!(nearest_word("statss", VERB_WORDS), Some("stats"));
        assert_eq!(nearest_word("sesion", VERB_WORDS), Some("session"));
        assert_eq!(
            nearest_word("gc", &["fb"]),
            None,
            "two edits is not a typo of a two-letter word"
        );
        assert_eq!(nearest_word("gd", VERB_WORDS), Some("gc"), "one edit is");
        assert_eq!(nearest_word("hello", VERB_WORDS), None);
        assert_eq!(nearest_word("привет", VERB_WORDS), None);
        assert_eq!(nearest_word("nonsense", VERB_WORDS), None);
    }

    /// The door's four answers, one per line, and the exit code agrees with the token: the launcher
    /// reads the token and never has to parse a sentence.
    #[test]
    fn the_door_answers_prompt_verb_role_and_unknown() {
        assert_eq!(word_answer("fix the failing test"), WordAnswer::Prompt);
        assert_eq!(word_answer("one question"), WordAnswer::Prompt);
        assert_eq!(word_answer("where"), WordAnswer::Verb);
        assert_eq!(
            word_answer("store"),
            WordAnswer::Verb,
            "a dispatcher word, not a typo"
        );
        assert_eq!(word_answer("help"), WordAnswer::Verb);
        assert_eq!(word_answer("verbs"), WordAnswer::Verb);
        assert_eq!(
            word_answer("tui"),
            WordAnswer::Role,
            "a role, not a launcher verb"
        );
        assert_eq!(word_answer("render-qwen"), WordAnswer::Role);
        assert_eq!(
            word_answer("whereis"),
            WordAnswer::Unknown(Some("where")),
            "the refusal must carry the nearest verb"
        );
        assert_eq!(word_answer("hello"), WordAnswer::Unknown(None));
    }

    /// Nothing the command answers can be called a typo by its own door: that is the drift a new
    /// verb invites, and this is the test that says so before the launcher bills a turn for it.
    #[test]
    fn every_answerable_word_is_known_to_the_door() {
        let words = answerable_words();
        assert!(
            words.windows(2).all(|w| w[0] < w[1]),
            "not sorted and unique: {words:?}"
        );
        for word in &words {
            assert!(
                matches!(word_answer(word), WordAnswer::Verb | WordAnswer::Role),
                "`{word}` is answered by the command and refused by the door"
            );
        }
        // And every verb a person is pointed at is in the list the refusal prints.
        for word in VERB_WORDS {
            assert!(words.contains(word), "{word} is missing from the list");
        }
    }
}
