//! A payload's code: which language its text is in, and its rows in rano's syntax roles. The rows
//! are built from ONE parse of the whole payload, so a construct spanning lines keeps its scope;
//! a payload with no language is drawn plain, which is what every payload was before this existed.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use rano::render::{Line, Span};
use rano::style::Role;
use rano::syntax::Lang;

/// Bytes of a payload that get a grid. A folded card shows one line and a window forty, so this is
/// every row anyone scrolls to — and a 418 KB log cannot spend a second of a frame on colours.
const COLOURED_BYTES: usize = 16 * 1024;

/// Lines the shape probe reads: a signature, a doc comment and a keyword is all it takes.
const PROBE_LINES: usize = 40;

/// Points a language needs before it is believed (see [`shape`]).
const ENOUGH: usize = 2;

/// Points a language needs when no line of the sample STARTS like it: a `sed -n` slice begins
/// mid-function, so `fn ` and `use ` are behind the cut. Floor 2 admits almost no real Rust
/// windows; floor 3 admits far more.
const ENOUGH_ANYWHERE: usize = 3;

/// Strong marks (see [`shape`]) two of which carry a language on their own.
const ENOUGH_STRONG: usize = 2;

/// Payloads whose grid is kept, so a resize or a fold re-draws a card without parsing it again.
/// Enough for every card a long session scrolls past: a screen holds more than eight, and a cache
/// smaller than a screen parses every visible card again on every frame.
const KEEP: usize = 256;

/// The extensions a bare `name.ext` is a FILE by. A field has the same shape as a file name
/// (`self.log`, `harness.rs`), so the only thing that tells them apart is which extensions files
/// have; the price is the colour of a code token that is a file's extension, never a byte of text.
const FILE_EXT: &[&str] = &[
    "rs", "py", "go", "js", "mjs", "cjs", "ts", "tsx", "jsx", "c", "h", "cc", "cpp", "hpp", "java",
    "rb", "cs", "kt", "swift", "lua", "sh", "bash", "zsh", "fish", "sql", "aql", "proto", "toml",
    "yaml", "yml", "json", "jsonl", "ini", "xml", "html", "css", "md", "txt", "lock", "wasm",
    "log", "out", "db", "sqlite", "gguf", "csv", "tsv", "sock", "spill", "gz", "tar", "zip", "png",
    "jpg", "jpeg", "gif", "webp", "pdf", "patch", "diff",
];

/// One role per character, one row per line, for `lines` read as one text — or `None`, which means
/// *draw this plain*: no palette, no language, or a grammar that failed under it. `named` is the
/// command the call ran (or the file it read), which decides the language where the lines cannot.
pub(crate) fn grid(
    lines: &[&str],
    colour: bool,
    named: Option<&str>,
) -> Option<Arc<Vec<Vec<Role>>>> {
    if !colour {
        return None;
    }
    let shown = within_budget(lines);
    let lang = lang_of(&sample(shown), named)?;
    cached(shown, lang)
}

/// One payload line in its roles, runs of one role merged into a span so a line of sixty
/// characters is a handful of spans and not sixty. A role the grid does not reach is plain: a grid
/// that came back short says *that row was not understood*, never *that row is gone*.
pub(crate) fn line(text: &str, roles: &[Role]) -> Line {
    // A word is not a code token: a grammar reads `src/x.rs` as a division and a field, and
    // `check-fmt` as `check - fmt`, so the columns [`plain_columns`] names are drawn plain
    // whatever language the block was read as — bar a string's or a comment's own role, where
    // the word is that text and not a name.
    let plain = plain_columns(text);
    let mut spans: Vec<Span> = Vec::new();
    let mut run = String::new();
    let mut open = Role::Plain;
    for (i, c) in text.chars().enumerate() {
        let r = roles.get(i).copied().unwrap_or(Role::Plain);
        let r = match r {
            Role::Comment | Role::StringLit => r,
            _ if plain.get(i).copied().unwrap_or(false) => Role::Plain,
            _ => r,
        };
        if r != open {
            if !run.is_empty() {
                spans.push(span(std::mem::take(&mut run), open));
            }
            open = r;
        }
        run.push(c);
    }
    if !run.is_empty() || spans.is_empty() {
        spans.push(span(run, open));
    }
    Line::new(spans)
}

/// Which columns of one payload line are a WORD drawn as text rather than as the language's
/// tokens: a word of path characters holding a `/` (a `/`-separated word, `./x`, `~/x`, `/abs/x`,
/// a glob, `src/*.rs`), a bare `name.ext` whose extension is a file's, or a word carrying a `-`.
pub(crate) fn plain_columns(text: &str) -> Vec<bool> {
    // No `/`, `.`, `*` or `-` in the line and no word can be a path or a hyphenated word: that is
    // most prose, and the empty mask is read as *no such word here*.
    if !text.contains(['/', '.', '*', '-']) {
        return Vec::new();
    }
    let mut mask = Vec::with_capacity(text.len());
    // The word being read: where its bytes start, and the column it starts at.
    let mut from: Option<(usize, usize)> = None;
    for (at, c) in text.char_indices() {
        if word_char(c) {
            if from.is_none() {
                from = Some((at, mask.len()));
            }
            mask.push(false);
            continue;
        }
        if let Some((a, col)) = from.take()
            && is_text(&text[a..at])
        {
            mask[col..].fill(true);
        }
        mask.push(false);
    }
    if let Some((a, col)) = from
        && is_text(&text[a..])
    {
        mask[col..].fill(true);
    }
    mask
}

/// A word's own characters — the head's `app::links::path_char` plus `*`, the class a command's
/// file names are read by — so a quote, a comma, a `:` and a `(` all end a word.
fn word_char(c: char) -> bool {
    crate::app::links::path_char(c) || c == '*'
}

/// Whether one word of path characters is drawn as text: a path ([`is_path`]), or a word carrying
/// a `-` — a name a shell or a log spells `check-fmt`, `--kebab-flag`, `agent/x-does-y`, and which
/// a grammar reads as `check`, `-`, `fmt`. A lone `-` is the operator it looks like, so
/// `a - b` keeps its colour; a `-` with no spaces round it (`a-b`) is drawn plain, because nothing
/// but the language tells a subtraction from a file name and a coloured hyphen in a name is the
/// worse of the two.
fn is_text(word: &str) -> bool {
    is_path(word) || (word.contains('-') && word != "-")
}

/// Whether one word of path characters is a filesystem path: a `/` anywhere makes it one, and a
/// bare `name.ext` is one when its extension is a file's. Anything else is the language's.
fn is_path(word: &str) -> bool {
    if word.contains('/') {
        return true;
    }
    let Some((name, ext)) = word.split_once('.') else {
        return false;
    };
    !name.is_empty() && !ext.contains('.') && FILE_EXT.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// A plain run is a raw span, and that is load-bearing: the row reads a payload line whose spans are
/// all unstyled as *the text as it came*, and paints a command's diff or a tool's prose onto it.
fn span(text: String, role: Role) -> Span {
    match role {
        Role::Plain => Span::raw(text),
        r => Span::role(text, r),
    }
}

/// The payload's lines that fit the budget — all of them for the window this head folds a result
/// to, and a prefix for a log nobody scrolled to. A first line bigger than the whole budget is no
/// prefix at all: it is not code anyone reads, and it is the one shape that could cost a second.
fn within_budget<'a>(lines: &'a [&'a str]) -> &'a [&'a str] {
    let mut bytes = 0;
    for (n, l) in lines.iter().enumerate() {
        bytes += l.len() + 1;
        if bytes > COLOURED_BYTES {
            return &lines[..n];
        }
    }
    lines
}

/// What [`lang_of`] reads: a short prefix, because the language of a file is in its first lines.
fn sample(lines: &[&str]) -> String {
    lines
        .iter()
        .take(PROBE_LINES)
        .copied()
        .collect::<Vec<&str>>()
        .join("\n")
}

/// The language a payload is in: what the command named, then rano's ladder, then the payload's
/// shape — and NONE for a payload that is sentences, before any of them. The ladder's `Ini` rung is
/// not believed, and a diff keeps rano's own painting whatever made it (`git diff a.rs`).
fn lang_of(sample: &str, named: Option<&str>) -> Option<Lang> {
    let ladder = rano::syntax::detect_sample(None, sample);
    if ladder == Some(Lang::Diff) {
        return None;
    }
    // A payload that is sentences is prose, and the cost of a wrong guess there is not "colour,
    // never text" but a sentence with its prepositions painted: a grammar's keyword list holds
    // `for`, `as`, `is` and `in`. So prose answers nothing, before any rung gets to answer.
    if prose(sample) {
        return None;
    }
    // A statement beats an argument: `sed -n 'A,Bp' src/x.rs` is Rust because of its `.rs`, and
    // nothing the cut lines look like outranks the file the command said it read.
    if let Some(lang) = named.and_then(named_lang) {
        return Some(lang);
    }
    match ladder {
        Some(Lang::Ini) => section(sample)
            .then_some(Lang::Ini)
            .or_else(|| shape(sample)),
        Some(lang) => Some(lang),
        None => shape(sample),
    }
}

/// The language a call's target names. A `read` call's is a file with its numbers either side
/// (`src/x.cpp 40 337`): the first word that is a file rano's table knows, then [`CPP_FAMILY`].
/// Anything else is read as a command line, by [`command_lang`].
fn named_lang(named: &str) -> Option<Lang> {
    let a_file = named
        .split_whitespace()
        .all(|w| w.bytes().all(|b| b.is_ascii_digit()) || lang_of_name(w).is_some() || is_path(w));
    if a_file {
        return named_paths(named).into_iter().find_map(lang_of_name);
    }
    command_lang(named)
}

/// The language of a command's output: `Some` only when the output is one named file's own text.
/// A chain, a pipe or a second file prints more than one text, and no grammar reads that.
pub(crate) fn command_lang(command: &str) -> Option<Lang> {
    let command = command.trim();
    // `display_target` quotes a command with spaces in it.
    let mut rest = command
        .strip_prefix('"')
        .and_then(|c| c.strip_suffix('"'))
        .unwrap_or(command);
    // `cd DIR &&` prints nothing.
    while let Some((cd, then)) = rest.split_once("&&") {
        let dir = plain_words(cd)?;
        if dir.len() != 2 || dir[0] != "cd" {
            return None;
        }
        rest = then;
    }
    let words = plain_words(rest)?;
    let (verb, args) = words.split_first()?;
    let (flags, mut files): (Vec<&str>, Vec<&str>) = args
        .iter()
        .map(String::as_str)
        .partition(|a| a.starts_with('-'));
    match verb.rsplit('/').next()? {
        "cat" => {}
        // `-n 20`: the count is a word of its own.
        "head" | "tail" if args.len() > 2 && matches!(args[0].as_str(), "-n" | "-c") => {
            files.remove(0);
        }
        "head" | "tail" => {}
        // Without `-n`, or with a script that edits, the text is not the file's.
        "sed" if flags == ["-n"] && files.first().is_some_and(|s| prints_lines(s)) => {
            files.remove(0);
        }
        _ => return None,
    }
    match files[..] {
        [file] => lang_of_name(file),
        _ => None,
    }
}

/// Whether a `sed -n` script only prints by line number: `10,20p`, `5p;9p`, `$p`.
fn prints_lines(script: &str) -> bool {
    script.contains('p')
        && script
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ',' | ';' | '$' | 'p' | ' '))
}

/// One simple command's words with their quotes off, or `None` where the shell would do more than
/// split it: an operator, a redirect, an expansion, a glob, a second line, an open quote.
fn plain_words(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    for c in command.trim().chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if matches!(c, '$' | '`' | '\\') => return None,
            Some(_) => word.get_or_insert_default().push(c),
            None if matches!(c, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if matches!(c, ' ' | '\t') => words.extend(word.take()),
            None if "\n\r;&|<>()$`\\*?[]{}#!".contains(c) => return None,
            None => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    words.extend(word);
    Some(words)
}

/// The language one word of a command names: rano's table first, then [`CPP_FAMILY`]. A `.h` is
/// C there — rano's own reading of the ambiguous header — and every C++ spelling is C++.
fn lang_of_name(p: &str) -> Option<Lang> {
    let known = rano::syntax::detect(Some(std::path::Path::new(p)), None)
        .filter(|lang| *lang != Lang::Diff);
    known.or_else(|| cpp_family(p))
}

/// Every spelling of a C++ source or header, and the `#include`d bodies that live in one (`inl`,
/// `ipp`, `tpp`). rano's table carries some of these itself; the rest are here so every spelling is
/// drawn by the C++ grammar. A `.h` needs no entry — rano answers `C` for it.
const CPP_FAMILY: &[&str] = &[
    "cpp", "cxx", "cc", "c++", "cp", "hpp", "hxx", "hh", "h++", "inl", "ipp", "tpp", "ixx",
];

/// `Some(Cpp)` for a word whose extension is a C++ source's (see [`CPP_FAMILY`]).
fn cpp_family(word: &str) -> Option<Lang> {
    let ext = std::path::Path::new(word).extension()?.to_str()?;
    CPP_FAMILY
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext))
        .then_some(Lang::Cpp)
}

/// The file names one command line gives, in order. A word is a run of the head's own path
/// characters (`app::links::path_char`) plus `*`, so no shell is parsed: a quote, `&&`, `,` and a
/// `:` all separate words, and `grep "fn " *.go` names `*.go`.
fn named_paths(command: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;
    for (at, c) in command.char_indices() {
        let in_word = crate::app::links::path_char(c) || c == '*';
        match (in_word, start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                out.push(&command[from..at]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        out.push(&command[from..]);
    }
    out
}

/// `[Unit]`, `[package]`, `[dependencies.rano]`: a name in brackets on a line of its own. An array
/// literal (`[1, 2, 3]`, `[u8; 4]`) is not one, which the comma and the punctuation rule keep out.
fn section(sample: &str) -> bool {
    sample.lines().any(|l| {
        let t = l.trim();
        let Some(inner) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
            return false;
        };
        !inner.is_empty()
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-. ".contains(c))
    })
}

/// What one language scored on a sample: `structural` is what its lines that START with a mark
/// say, `strong` is how many marks only it puts inside a line, and `total` is every point earned.
#[derive(Clone, Copy, Debug)]
struct Points {
    structural: usize,
    strong: usize,
    total: usize,
}

/// Words a payload needs before it can be called prose at all: a card's own line is one sentence,
/// and one sentence is easily ten words.
const PROSE_WORDS: usize = 10;

/// What a line of prose looks like: the punctuation a language is made of, and none of it here.
/// `-`, `(`, `)`, the sentence's own marks and a quote are prose's; `=`, `{`, `;`, `$`, `#`, `<`,
/// `>`, `|`, `&`, `\`, `/`, `*` and `[` are a grammar's.
const CODE_PUNCT: &str = "{}<>|&\\/*$@#[]=;+^%~";

/// Whether these lines are SENTENCES rather than a language: every line of words and none of a
/// grammar's punctuation, ten words in all. A grammar paints a sentence's `for`, `as` and `is` as
/// keywords, so prose answers no language.
fn prose(sample: &str) -> bool {
    let mut words = 0;
    let mut lines = 0;
    for line in sample.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(n) = sentence(line) else {
            return false;
        };
        lines += 1;
        words += n;
    }
    lines > 0 && words >= PROSE_WORDS
}

/// One line read as a sentence: its word count, or `None` when it carries a language's punctuation
/// or is mostly not words. A backticked span is the sentence QUOTING an identifier, so it is
/// dropped before the test — `` `[subagents]` `` and `s-1796` say nothing about a language.
fn sentence(line: &str) -> Option<usize> {
    let bare = unbackticked(line);
    if bare.chars().any(|c| CODE_PUNCT.contains(c)) {
        return None;
    }
    let mut words = 0;
    let mut tokens = 0;
    for tok in bare.split_whitespace() {
        tokens += 1;
        if is_word(tok) {
            words += 1;
        }
    }
    // Four tokens so a heading or a label is not a sentence, and four words in five so a line of
    // names (`a, b, c, d`) is not one either.
    (tokens >= 4 && words * 5 >= tokens * 4).then_some(tokens)
}

/// The line without its backticked spans.
fn unbackticked(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut inside = false;
    for c in line.chars() {
        if c == '`' {
            inside = !inside;
        } else if !inside {
            out.push(c);
        }
    }
    out
}

/// One space-separated token of prose: a word once its sentence's own marks and a leading dash are
/// off it. `KEPT` and `operator's` are words; a call's `idxs.size()` is not.
fn is_word(tok: &str) -> bool {
    let t = tok.trim_matches(|c: char| ".,:;!?'\"()".contains(c));
    let t = t.trim_start_matches('-');
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '\'' || c == '’')
}

/// What the payload's own shape says: every mark is SYNTAX and never a word prose also uses, each
/// counts at most twice, and a language needs more points than any other and either a line that
/// STARTS like it or [`ENOUGH_STRONG`] marks inside the lines (a slice out of a function has none).
fn shape(sample: &str) -> Option<Lang> {
    let lines: Vec<&str> = sample
        .lines()
        .map(str::trim_start)
        .filter(|l| !l.is_empty())
        .take(PROBE_LINES)
        .collect();
    // A JSON document is braces around a quoted key, which is a shape no code sample has.
    if let Some(first) = lines.first()
        && (first.starts_with('{') || first.starts_with('['))
        && lines.iter().any(|l| l.contains("\": "))
    {
        return Some(Lang::Json);
    }
    let scored = points_of(&lines);
    let (lang, top) = scored[0];
    let unique = scored.get(1).is_none_or(|(_, next)| next.total < top.total);
    let shaped = top.structural > 0 && top.total >= ENOUGH;
    let spoken = top.strong >= ENOUGH_STRONG && top.total >= ENOUGH_ANYWHERE;
    (unique && (shaped || spoken)).then_some(lang)
}

/// Every language's points on a sample's non-empty lines, best first. The marks are the ones no
/// language shares: `weak` reads alone rarely (a path, a word prose uses), `strong` is syntax only
/// the language writes — and the second list is what a slice from inside a function is read by.
fn points_of(lines: &[&str]) -> Vec<(Lang, Points)> {
    let count = |needle: &str, at_start: bool| -> usize {
        lines
            .iter()
            .filter(|l| {
                if at_start {
                    l.starts_with(needle)
                } else {
                    l.contains(needle)
                }
            })
            .count()
            .min(2)
    };
    let score = |starts: &[&str], weak: &[&str], strong: &[&str]| -> Points {
        let structural: usize = starts.iter().map(|m| count(m, true) * 2).sum();
        let weak: usize = weak.iter().map(|m| count(m, false)).sum();
        let strong: usize = strong.iter().map(|m| count(m, false)).sum();
        Points {
            structural,
            strong,
            total: structural + weak + strong,
        }
    };
    let languages = [
        (
            Lang::Rust,
            score(
                &["fn ", "impl ", "let mut ", "#[", "pub fn ", "use "],
                &["::", "pub "],
                &[
                    "&self",
                    " -> ",
                    "Ok(",
                    "Err(",
                    "Some(",
                    "None",
                    "&mut ",
                    "unsafe ",
                    // **Rust's macro syntax is Rust's alone**, and it is what test code is made of:
                    // `assert!`, `assert_eq!` and `matches!` have no twin in Python, Go or JS, so a
                    // slice of a test file — which has no `fn`, no `&mut`, no `Ok(` in it — still
                    // says what it is. The operator's card, `sed -n '424,450p' …/render/tests.rs`,
                    // was six of these and nothing else recognisable.
                    "assert!",
                    "assert_eq!",
                    "assert_ne!",
                    "matches!",
                    "vec![",
                    "format!",
                    "unwrap()",
                ],
            ),
        ),
        (
            Lang::Python,
            score(
                &["def ", "class ", "import ", "from ", "elif ", "__name__"],
                &["None", "print("],
                &["self.", "__init__"],
            ),
        ),
        (
            Lang::Go,
            score(
                &["func ", "package ", "import (", "type "],
                &["nil"],
                &[":=", "fmt."],
            ),
        ),
        (
            Lang::JavaScript,
            score(
                &[
                    "const ",
                    "let ",
                    "function ",
                    "import ",
                    "export ",
                    "class ",
                ],
                &["===", "require("],
                &["=>", "console.log("],
            ),
        ),
    ];
    let mut scored: Vec<(Lang, Points)> = languages.to_vec();
    scored.sort_by_key(|(_, p)| std::cmp::Reverse(p.total));
    scored
}

/// One cached grid: the text's hash, its row count, the language, and the roles.
type Entry = (u64, usize, Lang, Arc<Vec<Vec<Role>>>);

/// The last [`KEEP`] payloads' grids. `role_grid` costs 3 ms on 4 KiB of Rust in a debug build and
/// 0.5 ms in release (the test `a_payload_is_highlighted_at_what_it_costs` prints both), and a row
/// is rendered again on a resize or a fold, which is what this keeps off the frame.
struct Cache {
    /// Oldest first. Keyed by the text's hash, its row count and the language: a hash alone would
    /// let two payloads wear each other's colours, and the row count makes that a longer bet.
    entries: Vec<Entry>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    entries: Vec::new(),
});

fn cached(lines: &[&str], lang: Lang) -> Option<Arc<Vec<Vec<Role>>>> {
    let mut hasher = DefaultHasher::new();
    lines.hash(&mut hasher);
    let key = hasher.finish();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., grid)) = cache
        .entries
        .iter()
        .find(|(h, n, l, _)| *h == key && *n == lines.len() && *l == lang)
    {
        return Some(grid.clone());
    }
    let grid = built(lines, lang);
    if grid.is_empty() {
        return None;
    }
    let grid = Arc::new(grid);
    if cache.entries.len() == KEEP {
        cache.entries.remove(0);
    }
    cache.entries.push((key, lines.len(), lang, grid.clone()));
    Some(grid)
}

/// The grid itself, and the one place a grammar can take more than its own row with it: a panic
/// under the highlighter leaves the payload plain, because the payload is the model's output and
/// the operator's evidence, and a frame is not worth losing it — never mind the head.
fn built(lines: &[&str], lang: Lang) -> Vec<Vec<Role>> {
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rano::highlight::role_grid(lines, Some(lang))
    }));
    ran.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few lines of rano's own Rust, as a `sed -n` window hands them over: a signature, a
    /// statement, a comment, and a keyword next to a string on one line.
    const RUST: &str = r#"    pub fn spawn(&mut self, cmd: &mut Command) -> io::Result<Pty> {
        let mut master = 0;
        // openpty takes a winsize pointer on every target now
        let what = "openpty";
"#;

    /// The slice the operator's card showed as plain: a `sed -n 'A,Bp'` window that begins inside
    /// a function, so not one line of it starts with `fn `, `use ` or `pub fn `.
    const SLICE: &str = r#"        // mutable form for both. `&mut` is what compiles on every target this builds for.
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            // pixel size is not what a caller sets here, so leave it to the kernel
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                &size as *const libc::winsize,
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((master, slave))
"#;

    /// The other card: a longer slice that happens to keep its anchor marks, and was highlighted.
    const SLICE_WITH_ANCHORS: &str = r#"use std::time::{Duration, Instant};
fn openpty() -> Option<(RawFd, RawFd)> {
    let mut master = 0i32;
    let mut slave = 0i32;
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            &mut size as *mut libc::winsize,
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return None;
    }
    Some((master, slave))
}

/// The bytes a pty write may lose before the reader drains it, measured once at open.
fn drain_window(fd: RawFd) -> Duration {
    let mut bytes = 0i32;
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut bytes) };
    if rc != 0 {
        return Duration::from_millis(0);
    }
    Duration::from_millis(u64::from(bytes.max(0)) / 8)
}

/// A pair whose child is the process it was opened for, and when that happened.
pub struct Pty {
    pub master: RawFd,
    pub slave: RawFd,
    opened: Instant,
}

impl Pty {
    /// Open a pair and remember when: a read window measured from here is honest.
    pub fn open(rows: u16, cols: u16) -> Option<(RawFd, RawFd)> {
        let (master, slave) = openpty()?;
        Some((master, slave))
    }
}
"#;

    /// The marks [`shape`] reads at the START of a line: none of these may begin a line of
    /// [`SLICE`], which is what makes it the case the structural gate could not see.
    const ANCHORS: [&str; 6] = ["fn ", "impl ", "let mut ", "#[", "pub fn ", "use "];

    fn drawn_of(text: &str) -> Vec<Line> {
        drawn_named(text, None)
    }

    fn drawn_named(text: &str, named: Option<&str>) -> Vec<Line> {
        let lines: Vec<&str> = text.lines().collect();
        let grid = grid(&lines, true, named);
        lines
            .iter()
            .enumerate()
            .map(|(n, l)| {
                line(
                    l,
                    grid.as_ref()
                        .and_then(|g| g.get(n))
                        .map_or(&[][..], Vec::as_slice),
                )
            })
            .collect()
    }

    fn roles(line: &Line) -> Vec<Role> {
        line.spans.iter().map(|s| s.style.top()).collect()
    }

    #[test]
    fn a_rust_payload_is_a_keyword_and_a_string_on_one_line() {
        let drawn = drawn_of(RUST);
        assert_eq!(drawn.len(), RUST.lines().count(), "one row per line");
        assert_eq!(drawn[3].plain(), "        let what = \"openpty\";");
        let got = roles(&drawn[3]);
        assert!(
            got.contains(&Role::Keyword) && got.contains(&Role::StringLit),
            "a keyword and a string, and not one role for the whole row: {got:?}"
        );
        assert!(got.len() > 2, "punctuation stays its own run: {got:?}");
        assert_eq!(
            roles(&drawn[2]).last(),
            Some(&Role::Comment),
            "and the comment is a comment"
        );
    }

    /// A run of one role is one span, and the text is untouched: the payload is the evidence.
    #[test]
    fn the_runs_are_merged_and_the_bytes_are_the_payload_s() {
        let drawn = drawn_of(RUST);
        for (n, l) in drawn.iter().enumerate() {
            assert_eq!(l.plain(), RUST.lines().nth(n).unwrap());
        }
        assert!(
            drawn[3].spans.len() < 12,
            "six runs, not one span a character: {:?}",
            drawn[3].spans
        );
    }

    #[test]
    fn prose_has_no_language_and_is_drawn_plain() {
        let out = "   Compiling letibot-tui v0.6.0\n    Finished dev profile in 12.3s\n";
        let lines: Vec<&str> = out.lines().collect();
        assert!(grid(&lines, true, None).is_none());
        for l in drawn_of(out) {
            assert!(
                l.spans
                    .iter()
                    .all(|s| s.style == rano::render::Style::new()),
                "not one role on {:?}: {:?}",
                l.plain(),
                l.spans
            );
        }
    }

    /// The colour decision is the palette's, and a terminal that cannot paint a role gets the bytes
    /// it always got — no parse, and nothing the row can mistake for a styled line.
    #[test]
    fn a_head_with_no_palette_parses_nothing() {
        let lines: Vec<&str> = RUST.lines().collect();
        assert!(grid(&lines, false, None).is_none());
    }

    /// A directory of English is not an ini file, `[1, 2]` is not a section, and a sentence with the
    /// word `impl` in it is not Rust.
    #[test]
    fn the_ladders_weakest_rungs_are_not_believed() {
        assert!(section("[dependencies.rano]\nrano = { git = \"x\" }\n"));
        assert!(!section("let v: [u8; 4] = [1, 2, 3];\n"));
        assert_eq!(
            lang_of("[package]\nname = \"letibot\"\n", None),
            Some(Lang::Ini)
        );
        assert_eq!(
            lang_of(
                "   Compiling letibot-tui v0.4.0\n    Finished in 12.3s\n",
                None
            ),
            None
        );
        assert_eq!(
            lang_of("we should impl this later\nand check it\n", None),
            None
        );
        // A cargo test summary is full of `::` and is not Rust: a language needs a line that STARTS
        // like it.
        assert_eq!(
            lang_of(
                "running 2 tests\ntest store::write ... ok\ntest store::read ... ok\n\
                 test result: ok. 2 passed; 0 failed\n",
                None
            ),
            None
        );
    }

    #[test]
    fn the_shape_probe_knows_four_languages_and_guesses_no_others() {
        for (want, text) in [
            (Lang::Rust, RUST),
            (
                Lang::Python,
                "def main() -> int:\n    self.x = 1\n    print(\"hi\")\n",
            ),
            (
                Lang::Go,
                "package main\n\nfunc main() {\n\tx := 1\n\tfmt.Println(x)\n}\n",
            ),
            (
                Lang::JavaScript,
                "const x = 1;\nfunction f() {\n  console.log(x);\n}\n",
            ),
            (Lang::Json, "{\n  \"name\": \"letibot\",\n  \"n\": 3\n}\n"),
        ] {
            assert_eq!(lang_of(text, None), Some(want), "{text}");
        }
    }

    /// The regression the operator found, on the card it was found on: a `sed -n 'A,Bp'` window
    /// starts inside a function, so not one line of it STARTS like Rust — and it is Rust, on the
    /// marks inside its lines.
    #[test]
    fn a_slice_from_inside_a_function_is_still_rust() {
        assert_eq!(SLICE.lines().count(), 21, "the card's twenty-one lines");
        for l in SLICE.lines() {
            assert!(
                !ANCHORS.iter().any(|m| l.trim_start().starts_with(m)),
                "no line starts like Rust, so the structural gate cannot answer: {l:?}"
            );
        }
        let rows: Vec<&str> = SLICE.lines().map(str::trim_start).collect();
        let (lang, points) = points_of(&rows)[0];
        assert_eq!(lang, Lang::Rust);
        assert_eq!(
            points.structural, 0,
            "the anywhere path is what decides this one"
        );
        assert!(
            points.strong >= ENOUGH_STRONG && points.total >= ENOUGH_ANYWHERE,
            "`&mut `, `unsafe `, `Ok(` and `Err(` are the evidence: {points:?}"
        );
        assert_eq!(lang_of(SLICE, None), Some(Lang::Rust));
        let drawn = drawn_of(SLICE);
        assert_eq!(drawn.len(), 21, "one row per line");
        assert!(
            roles(&drawn[8]).contains(&Role::Keyword),
            "`let rc = unsafe {{` is drawn in roles, not plain: {:?}",
            roles(&drawn[8])
        );
    }

    /// **A slice of test code is Rust by its macros alone** — no `fn`, no `&mut`, no `Ok(`; the
    /// operator's card from `src/markdown/render/tests.rs` had six assertions and nothing else.
    #[test]
    fn a_slice_of_test_code_is_rust_by_its_macros() {
        for l in TEST_SLICE.lines() {
            assert!(
                !ANCHORS.iter().any(|m| l.trim_start().starts_with(m)),
                "no line starts like Rust, so the structural gate cannot answer: {l:?}"
            );
        }
        assert_eq!(lang_of(TEST_SLICE, None), Some(Lang::Rust), "{TEST_SLICE}");
    }

    /// The card the slice was compared with keeps its answer, and so do the payloads the structural
    /// gate was built to refuse: a run of test names, a build log, a shell transcript.
    #[test]
    fn an_anchored_slice_is_rust_and_a_summary_of_test_names_is_not() {
        assert_eq!(SLICE_WITH_ANCHORS.lines().count(), 49);
        assert_eq!(lang_of(SLICE_WITH_ANCHORS, None), Some(Lang::Rust));
        for text in [SUMMARY, LONG_SUMMARY, BUILD_LOG, SHELL] {
            assert_eq!(lang_of(text, None), None, "{text}");
        }
    }

    /// A `cargo test` summary is full of `::` and is not Rust: `::` is a weak mark, and no strong
    /// mark of any language is in these.
    /// **The operator's second card**: a slice of a test file — `sed -n '424,450p'
    /// src/markdown/render/tests.rs` — which starts mid-function, has no anchored Rust mark, and whose
    /// only Rust-only signal is its macros (`assert!`, `assert_eq!`). It was drawn plain.
    const TEST_SLICE: &str = r#"        assert!(
            first_row.starts_with('│') && first_row.ends_with('│'),
            "{screen}"
        );
        assert_eq!(
            bar(header),
            bar(first_row),
            "header and first row disagree:\n{screen}"
        );
        for l in &lines {
            assert!(l.width() <= 120, "{} columns: {:?}", l.width(), l.plain());
        }
        // The header text is strong, and the box has two weights: the frame's edges and
        // the rule under the header are bold, the separators between cells are plain.
        assert_eq!(span_of(&lines, "branch")[0].style.top(), Role::Strong);
        assert_eq!(
            lines[0].spans[0].style.top(),
            Role::Strong,
            "the top rule is the frame's edge: {}",
            lines[0].plain()
        );"#;

    const SUMMARY: &str = "running 2 tests\ntest store::write ... ok\ntest store::read ... ok\n\
                          test result: ok. 2 passed; 0 failed\n";

    /// The same, longer: `count` stops at two marks of one kind, so the floor has to hold past that.
    const LONG_SUMMARY: &str = "running 8 tests\n\
        test mergequeue::serve::tests::a_row_is_taken ... ok\n\
        test mergequeue::serve::tests::a_row_is_judged ... ok\n\
        test mergequeue::serve::tests::a_row_is_landed ... ok\n\
        test mergequeue::git::tests::a_ref_is_proved ... ok\n\
        test mergequeue::git::tests::a_tree_is_reset ... ok\n\
        test mergequeue::desk::tests::a_status_is_one_line ... ok\n\
        test mergequeue::lease::tests::a_lease_is_taken ... ok\n\
        test result: ok. 8 passed; 0 failed\n";

    /// A build's own words: no syntax of any language, and no strong mark either.
    const BUILD_LOG: &str =
        "   Compiling letibot-tui v0.6.0\n    Finished `dev` profile in 12.34s\n";

    /// A shell transcript: a command line, what it printed, and a path. Not a language.
    const SHELL: &str = "$ cargo test -p letibot-tui --lib payload_code\n\
        running 4 tests\ntest result: ok. 4 passed; 0 failed\n\
        $ git status --short\n M crates/tui/src/ui/transcript/payload_code.rs\n";

    /// A grid shorter than the payload is *the rest was not understood*, never a lost line.
    #[test]
    fn a_row_past_the_grid_is_plain_and_still_there() {
        let drawn = line("let x = 1;", &[Role::Keyword]);
        assert_eq!(drawn.plain(), "let x = 1;");
        assert_eq!(
            drawn.spans.first().map(|s| s.style.top()),
            Some(Role::Keyword),
            "the role the grid had reaches, up to where it stops"
        );
        assert_eq!(line("let x = 1;", &[]).plain(), "let x = 1;");
    }

    /// A `sed -n` window cut out of a file has only the shape of the lines it happened to slice,
    /// and `let n = 0;` twice is the JavaScript probe's OWN structural mark — so the shape answers
    /// JavaScript here, which is the wrong answer a command's `.rs` corrects.
    const CUT: &str = "        let n = 0;\n        let m = n + 1;\n";

    /// The command the operator's card drew, as the head receives it: `display_target` puts a
    /// debug-quoted label round a command with spaces in it, and the quotes are just separators.
    const SED: &str = "\"cd rano && sed -n '424,450p' src/markdown/render/tests.rs\"";

    /// A few lines of a Go file, which is what `grep "func " *.go` hands back.
    const GO: &str = "package main\n\nfunc main() {\n\tx := 1\n}\n";

    /// A unified diff, whose own header rano's ladder reads.
    const PATCH: &str =
        "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1,2 +1,2 @@\n-let n = 0;\n+let n = 1;\n";

    /// The operator's insight, on the card that made it: the command says `…/tests.rs`, so the
    /// payload is Rust although forty lines of it read as JavaScript.
    #[test]
    fn the_command_names_the_language_of_a_slice() {
        assert_eq!(
            lang_of(CUT, None),
            Some(Lang::JavaScript),
            "the premise: the shape probe is WRONG about this slice without the command"
        );
        assert_eq!(named_lang(SED), Some(Lang::Rust));
        assert_eq!(lang_of(CUT, Some(SED)), Some(Lang::Rust));
        let drawn = drawn_named(CUT, Some(SED));
        assert_eq!(drawn.len(), 2, "one row per line");
        assert!(
            roles(&drawn[0]).contains(&Role::Keyword),
            "`let` is drawn as Rust's keyword, not as plain text: {:?}",
            roles(&drawn[0])
        );
        assert_eq!(
            drawn[0].plain(),
            "        let n = 0;",
            "and not a byte moved"
        );
    }

    /// The words fall out of the command where a shell puts its punctuation, and a grep's listing is
    /// matches out of many files, not one file's text.
    #[test]
    fn a_target_splits_into_words_and_a_grep_names_no_language() {
        assert_eq!(
            named_paths(SED),
            [
                "cd",
                "rano",
                "sed",
                "-n",
                "424",
                "450p",
                "src/markdown/render/tests.rs"
            ],
            "a quote, a comma and an `&&` are all separators"
        );
        assert_eq!(
            named_paths("head -3 ../src/x.rs:120"),
            ["head", "-3", "../src/x.rs", "120"],
            "a `:NN` rides beside its path, and `../` is part of it"
        );
        assert_eq!(named_lang("grep -n \"func \" *.go"), None);
        assert!(
            roles(&drawn_named(GO, Some("cat main.go"))[2]).contains(&Role::Keyword),
            "`func` is drawn in Go's own roles"
        );
    }

    /// One reader of one file names its language; whatever prints more than that file names none.
    #[test]
    fn a_command_names_a_language_only_for_one_files_text() {
        for (command, want) in [
            ("cat Cargo.toml", Lang::Toml),
            ("  cat Cargo.toml\n", Lang::Toml),
            ("/bin/cat -n 'my dir/a.py'", Lang::Python),
            ("cat Makefile", Lang::Make),
            ("cat /etc/systemd/system/x.service", Lang::Ini),
            ("head src/x.rs", Lang::Rust),
            ("head -20 src/x.rs", Lang::Rust),
            ("head -n 20 src/x.rs", Lang::Rust),
            ("tail -n +5 src/x.rs", Lang::Rust),
            ("sed -n 5p x.rs", Lang::Rust),
            ("sed -n '10,$p' x.rs", Lang::Rust),
            ("cd src && sed -n '1,9p' x.rs", Lang::Rust),
        ] {
            assert_eq!(command_lang(command), Some(want), "{command}");
        }
        for command in [
            "",
            "cat",
            "cat notes.txt",
            "cat a.py b.rs",
            "cat a.toml; systemctl status x.service",
            "cat a.toml\ncat b.toml",
            "cat a.toml || true",
            "cat a.toml | sort",
            "cat a.toml 2>&1",
            "cat *.toml",
            "cat $(ls *.toml)",
            "cat \"$HOME/a.toml\"",
            "cat 'a.toml",
            "make x.rs && cat a.toml",
            "sed 's/a/b/' x.rs",
            "sed -n 's/a/b/p' x.rs",
            "sed -n -i '1p' x.rs",
            "grep -n fn x.rs",
            "systemctl status x.service",
            "journalctl -u x.service",
            "ssh box cat a.toml",
            "wc -l v3.jsonl",
            "./build.sh",
        ] {
            assert_eq!(command_lang(command), None, "{command}");
        }
    }

    /// A command naming no file leaves the payload to its shape, exactly as before this rung
    /// existed: `cargo test` and `echo hello` name nothing a grammar knows.
    #[test]
    fn a_command_naming_no_file_leaves_the_shape_probe_to_answer() {
        assert_eq!(named_lang("cargo test -p letibot-tui --lib"), None);
        assert_eq!(named_lang("echo hello"), None);
        assert_eq!(named_lang("cat notes.txt"), None);
        assert_eq!(
            lang_of(CUT, Some("echo hello")),
            lang_of(CUT, None),
            "the shape probe's answer, unchanged"
        );
        assert_eq!(
            lang_of(RUST, Some("cargo test -p letibot-tui --lib")),
            Some(Lang::Rust),
            "a payload with a shape of its own is still read by its shape"
        );
        assert_eq!(
            lang_of(SUMMARY, Some("cargo test")),
            None,
            "a summary is not code"
        );
        // `.yaml` is a name rano's own table carries (`syntax.rs`'s hand-written extensions), so
        // this answers Yaml: the rung reports what rano knows, and the shape probe only speaks
        // when rano does not.
        assert_eq!(named_lang("cat config.yaml"), Some(Lang::Yaml));
        assert_eq!(
            lang_of("a: 1\nb: 2\n", Some("cat config.yaml")),
            Some(Lang::Yaml)
        );
    }

    /// The one rule the command cannot overrule: a payload that IS a diff keeps rano's own
    /// painting, because `git diff src/x.rs` names Rust and prints a patch.
    #[test]
    fn a_diff_is_not_code_whatever_command_made_it() {
        assert_eq!(
            rano::syntax::detect_sample(None, PATCH),
            Some(Lang::Diff),
            "the premise: the payload says what it is"
        );
        assert_eq!(lang_of(PATCH, Some("git diff src/x.rs")), None);
        assert_eq!(
            lang_of(PATCH, None),
            None,
            "and it was None before this rung"
        );
    }

    /// The budget, which is what bounds a payload's cost: a prefix of a log, and no grid at all for
    /// a single line bigger than the whole of it.
    #[test]
    fn the_budget_takes_a_prefix_and_refuses_one_huge_line() {
        let rows: Vec<String> = (0..3000).map(|n| format!("let row = {n};")).collect();
        let lines: Vec<&str> = rows.iter().map(String::as_str).collect();
        let shown = within_budget(&lines);
        let bytes: usize = shown.iter().map(|l| l.len() + 1).sum();
        assert!(shown.len() < 3000, "a log is cut: {} rows", shown.len());
        assert!(bytes <= COLOURED_BYTES, "cut inside the budget: {bytes}");
        let blob = format!("{{\"blob\": \"{}\"}}", "x".repeat(COLOURED_BYTES));
        assert!(
            within_budget(&[blob.as_str()]).is_empty(),
            "one line bigger than the budget gets no grid"
        );
    }

    /// The number the cache is sized on: `role_grid` on the tail window a payload is folded to, 4 KiB
    /// of Rust. Not an assertion about this box's speed — a ceiling four hundred times the
    /// measurement, so a grammar turning quadratic is caught and a loaded gate is not.
    #[test]
    fn a_payload_is_highlighted_at_what_it_costs() {
        let mut body = String::new();
        while body.len() < 4096 {
            body.push_str(RUST);
        }
        let lines: Vec<&str> = body.lines().collect();
        let t = std::time::Instant::now();
        let g = rano::highlight::role_grid(&lines, Some(Lang::Rust));
        let first = t.elapsed();
        assert_eq!(g.len(), lines.len());
        let t = std::time::Instant::now();
        let _ = grid(&lines, true, None);
        let cold = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..10 {
            let _ = grid(&lines, true, None);
        }
        let warm = t.elapsed() / 10;
        println!(
            "payload {} bytes, {} lines: role_grid {first:?} (the grammar's query compiled in this \
             call), first grid {cold:?}, cached {warm:?}",
            body.len(),
            lines.len()
        );
        assert!(
            cold < std::time::Duration::from_secs(1),
            "4 KiB must not cost a second: {cold:?}"
        );
    }

    /// A `git status --short` listing, which is what the operator photographed under a `Rust` grid:
    /// a clean checkout and one untracked file.
    const STATUS: &str = " M crates/harnessd/src/harness.rs\n\
                          ?? crates/harnessd/src/mergequeue/new.rs\n\
                          M Cargo.toml\n";

    /// A command that makes any body a Rust block: it reads one `.rs`, and `named_lang` believes a
    /// statement over everything the lines look like.
    const STATUS_CMD: &str = "head -n 40 crates/harnessd/src/harness.rs";

    /// The role of every span one drawn line has, with the columns it covers.
    fn covers(line: &Line) -> Vec<(usize, usize, Role)> {
        let mut out = Vec::new();
        let mut at = 0;
        for s in &line.spans {
            let n = s.content.chars().count();
            out.push((at, at + n, s.style.top()));
            at += n;
        }
        out
    }

    /// Every span that covers a path column is plain, and no path's span was left with the grid's
    /// role: the card the operator photographed draws nothing but text where a path is.
    #[test]
    fn a_path_in_a_listing_is_drawn_plain_though_the_grid_coloured_it() {
        let lines: Vec<&str> = STATUS.lines().collect();
        assert_eq!(
            lang_of(STATUS, Some(STATUS_CMD)),
            Some(Lang::Rust),
            "the premise: the command's `.rs` makes this body a Rust block"
        );
        // The premise's other half: the grid DOES colour part of a path — `.rs` is a field to a
        // Rust grammar, `M` and `Cargo` are types — so a plain span is this rule's doing.
        let grid = grid(&lines, true, Some(STATUS_CMD)).expect("grid");
        let coloured_paths: usize = lines
            .iter()
            .enumerate()
            .map(|(n, l)| {
                let mask = plain_columns(l);
                grid[n]
                    .iter()
                    .enumerate()
                    .filter(|(i, r)| mask.get(*i).copied().unwrap_or(false) && **r != Role::Plain)
                    .count()
            })
            .sum();
        assert!(coloured_paths > 0, "the grid coloured a path: {grid:?}");

        for (n, line) in drawn_named(STATUS, Some(STATUS_CMD)).iter().enumerate() {
            assert_eq!(line.plain(), lines[n], "not a byte of the payload moved");
            let mask = plain_columns(lines[n]);
            for (from, to, role) in covers(line) {
                let on_path = (from..to).any(|i| mask.get(i).copied().unwrap_or(false));
                if on_path {
                    assert_eq!(
                        role,
                        Role::Plain,
                        "a path span carries no role: {:?}",
                        line.spans
                    );
                }
            }
        }
    }

    /// A `grep -rn 'use '` listing: a path, a line number, and the line. The leading path is the
    /// payload's text; `pub(crate)` and `use` are the language's.
    const USE_LIST: &str = "crates/tui/src/ui/transcript/payload_code.rs:5:use std::collections::hash_map::DefaultHasher;\n\
                            crates/tui/src/ui/transcript/tool_result.rs:9:pub(crate) use crate::ui::render::row_strings;\n";

    #[test]
    fn a_path_listing_keeps_its_keywords_and_loses_its_paths() {
        let drawn = drawn_named(USE_LIST, Some(SED));
        assert_eq!(drawn.len(), USE_LIST.lines().count());
        for (n, word) in [(0, "use"), (1, "use"), (1, "pub"), (1, "crate")] {
            assert_eq!(
                role_of(&drawn[n], word),
                Some(Role::Keyword),
                "`{word}` keeps the language's colour: {:?}",
                drawn[n].spans
            );
        }
        for (n, line) in drawn.iter().enumerate() {
            let mask = plain_columns(USE_LIST.lines().nth(n).unwrap());
            for (from, to, role) in covers(line) {
                if (from..to).any(|i| mask.get(i).copied().unwrap_or(false)) {
                    assert_eq!(
                        role,
                        Role::Plain,
                        "the leading path is text: {:?}",
                        line.spans
                    );
                }
            }
        }
    }

    /// The role of the one span whose text is exactly `word`.
    fn role_of(line: &Line, word: &str) -> Option<Role> {
        line.spans
            .iter()
            .find(|s| s.content == word)
            .map(|s| s.style.top())
    }

    /// The other half of the operator's rule: a body with no language has no roles at all, so the
    /// only colour on it is the structure the row draws itself (a diff's `+`/`-`, a heading).
    #[test]
    fn a_path_body_with_no_language_has_no_roles_at_all() {
        let lines: Vec<&str> = STATUS.lines().collect();
        assert_eq!(
            lang_of(STATUS, Some("git status --short")),
            None,
            "a listing is not code, and `M crates/…` says no language"
        );
        assert!(grid(&lines, true, Some("git status --short")).is_none());
        for line in drawn_of(STATUS) {
            for (_, _, role) in covers(&line) {
                assert_eq!(role, Role::Plain, "{:?}", line.spans);
            }
        }
    }

    /// And highlighting is not turned off by the path rule: a real snippet keeps its keywords and
    /// its number, and a path inside a string keeps the string's own colour.
    #[test]
    fn a_real_snippet_is_still_highlighted() {
        let real = "fn main() {\n    let mut x = 1;\n    println!(\"{x}\");\n}\n";
        assert_eq!(lang_of(real, None), Some(Lang::Rust));
        let drawn = drawn_of(real);
        assert!(
            roles(&drawn[0]).contains(&Role::Keyword),
            "{:?}",
            drawn[0].spans
        );
        let second = roles(&drawn[1]);
        assert!(
            second.contains(&Role::Keyword) && second.contains(&Role::NumberLit),
            "`let mut` and `1` keep their roles: {second:?}"
        );
        // A one-line snippet is Rust by the COMMAND that read it, not by its shape: `fn ` is
        // Rust's and `let x = 1;` is JavaScript's, so the probe's two points each are a tie and
        // `shape`'s own rule leaves a tie plain — what the base answers for this line too.
        let small = "fn main() {\n    let x = 1;\n}\n";
        assert_eq!(lang_of(small, None), None, "a tie is not unique");
        assert_eq!(lang_of(small, Some(SED)), Some(Lang::Rust));
        assert!(
            roles(&drawn_named(small, Some(SED))[0]).contains(&Role::Keyword),
            "and the command's answer draws it"
        );
        let quoted = drawn_of("    let p = std::path::Path::new(\"crates/tui/src/lib.rs\");\n");
        let path: Vec<&Span> = quoted[0]
            .spans
            .iter()
            .filter(|s| s.content.contains("crates/tui/src/lib.rs"))
            .collect();
        assert_eq!(path.len(), 1, "{:?}", quoted[0].spans);
        assert_eq!(
            path[0].style.top(),
            Role::StringLit,
            "a path inside a string is that string: {:?}",
            quoted[0].spans
        );
    }

    /// The operator's payload: a `check-fmt` run's log, under the command that made it, whose last
    /// file is a `.rs` — so the block IS a Rust grid and the word is the highlighter's to cut.
    const CHECK_FMT: &str = "check-fmt: all formatted\n\
                             check-fmt: 2 files checked\n";

    /// The command, which names `todo.rs` last: `named_lang` believes it over the lines.
    const CHECK_FMT_CMD: &str = "cd /Users/dead/Projects/letibot/letibot && sed -n '1,9p' \
                                 crates/tools/src/builtins/todo.rs";

    /// The spans that cover the columns `from..to`, in order — the instrument for *is this word one
    /// token*, which a check on the drawn string cannot answer.
    fn covering(line: &Line, from: usize, to: usize) -> Vec<&Span> {
        let mut out = Vec::new();
        let mut at = 0;
        for s in &line.spans {
            let n = s.content.chars().count();
            if at < to && at + n > from {
                out.push(s);
            }
            at += n;
        }
        out
    }

    /// The operator's rule: a word is one token. `check-fmt` is a name and not `check - fmt`, so
    /// every span covering it is plain — and the body is still a Rust block, so this is the word
    /// rule and not the grid going plain. At this pin Rust draws that word plain already (it is
    /// [`a_word_the_tokeniser_cuts_is_one_plain_span`] that this rule is proved by), so this test
    /// is the regression pin for the rule itself.
    #[test]
    fn a_hyphenated_word_in_a_rust_payload_is_one_plain_token() {
        let lines: Vec<&str> = CHECK_FMT.lines().collect();
        assert_eq!(
            lang_of(CHECK_FMT, Some(CHECK_FMT_CMD)),
            Some(Lang::Rust),
            "the premise: the command's `.rs` makes this body a Rust block"
        );
        assert!(
            grid(&lines, true, Some(CHECK_FMT_CMD)).is_some(),
            "and a grid was built for it"
        );
        for (n, line) in drawn_named(CHECK_FMT, Some(CHECK_FMT_CMD))
            .iter()
            .enumerate()
        {
            assert_eq!(line.plain(), lines[n], "not a byte of the payload moved");
            let at = lines[n].find("check-fmt").expect("the word is on the line");
            let end = at + "check-fmt".len();
            let spans = covering(line, at, end);
            assert_eq!(
                spans.len(),
                1,
                "one span holds the whole word: {:?}",
                line.spans
            );
            assert_eq!(
                spans[0].style,
                rano::render::Style::new(),
                "a hyphen inside a word is no operator: {:?}",
                line.spans
            );
        }
    }

    /// The cut this rule exists for: without it a Rust grid splits `-Dkebab-case` into three
    /// spans and colours the middle one, and a Ruby grid splits `check-fmt` the same way.
    #[test]
    fn a_word_the_tokeniser_cuts_is_one_plain_span() {
        for word in [
            "check-fmt",
            "x-y",
            "agent/x-does-y",
            "--kebab-flag",
            "-Dkebab-case",
            "check-fmt.sh",
        ] {
            let drawn = drawn_named(word, Some(CHECK_FMT_CMD));
            assert_eq!(drawn.len(), 1, "{word}: one payload line in");
            assert_eq!(drawn[0].plain(), word, "{word}: not a byte moved");
            assert_eq!(
                drawn[0].spans.len(),
                1,
                "{word}: one token, got {:?}",
                drawn[0].spans
            );
            assert_eq!(
                drawn[0].spans[0].style,
                rano::render::Style::new(),
                "{word} is text, not the language's"
            );
        }
    }

    /// The other half of the operator's rule: a hyphen with spaces round it IS the language's
    /// operator, and the mask leaves it alone. A `-` with no space round it is a word the rule
    /// takes — the price, since nothing but the language tells `a-b` from a file name, and a
    /// coloured hyphen inside a name is the worse of the two.
    #[test]
    fn a_spaced_hyphen_is_still_the_language_s_operator() {
        for text in ["a - b", "let x = a - b;", "x = y - z"] {
            assert!(
                !plain_columns(text).iter().any(|p| *p),
                "{text}: a spaced `-` is the language's, not a word's"
            );
        }
        // And the row draws the role the grid gave that column. Rust's own answer for `a - b` is
        // plain, so the role here is this test's own — what it proves is that the mask did not
        // touch the column.
        let roles = [
            Role::Plain,
            Role::Plain,
            Role::Strong,
            Role::Plain,
            Role::Plain,
        ];
        let drawn = line("a - b", &roles);
        assert_eq!(
            role_of(&drawn, "-"),
            Some(Role::Strong),
            "the operator keeps its span: {:?}",
            drawn.spans
        );
        // `a-b` is marked, and that is the trade the brief names: a lost operator highlight against
        // a coloured hyphen inside a file name.
        assert!(
            plain_columns("a-b").iter().all(|p| *p),
            "a `-` with no space round it is a word"
        );
    }

    /// The two shapes that are a path, and the shapes that only look like one: a field, a method
    /// call, a float and a `::` path are the language's.
    #[test]
    fn a_path_is_a_slash_or_a_file_s_extension() {
        for yes in [
            "crates/harnessd/src/harness.rs",
            "./build.sh",
            "~/models/qwen.gguf",
            "/Users/dead/notes.md",
            "src/*.rs",
            "harness.rs",
            "Cargo.toml",
            "notes.txt",
        ] {
            assert!(is_path(yes), "{yes}");
        }
        for no in [
            "self.state",
            "cfg.width",
            "lib.display",
            "1.5",
            "std::io",
            "crate::ui::render",
            "x.rs.old",
            "spans",
        ] {
            assert!(!is_path(no), "{no} is the language's");
        }
        // The columns, one character per column: the word is the path, and the quote, the comma
        // and the float are not.
        let marked = |t: &str| -> String {
            t.chars()
                .zip(plain_columns(t))
                .map(|(c, p)| if p { c } else { '·' })
                .collect()
        };
        assert_eq!(
            marked("\"crates/x.rs\", 1.5"),
            "·crates/x.rs······",
            "the word is the path; the quote, the comma and the float are not"
        );
        assert_eq!(marked("M status.go"), "··status.go", "a bare `name.ext`");
        // The mask the word rule extends: a hyphenated word is marked whole, and the stand-alone
        // operator between two spaces is not marked at all.
        let m = marked("check-fmt: all formatted");
        assert_eq!(&m[.."check-fmt".len()], "check-fmt");
        assert!(m["check-fmt".len()..].chars().all(|c| c == '·'), "{m}");
        assert_eq!(marked("a - b"), "·····", "a spaced `-` is no word");
    }

    /// The operator's `.cpp` Read, `Read src/llama-memory-hybrid-idx.cpp 40 337`: the signature they
    /// quoted, with the file's own `try`/`catch`/`throw` block, a `uint32_t` local, the
    /// `GGML_ASSERT` macro call and one of the constructor's log lines (a string).
    const CPP_READ: &str = r#"void llama_memory_hybrid_idx::state_read_span(llama_io_read_i & io, llama_seq_id seq_id) {
    GGML_ASSERT(idxs.size() == 1);
    uint32_t s0;
    try {
        const auto & cells = idxs[0];
        if (!cells.empty()) {
            return;
        }
    } catch (const std::exception & e) {
        throw;
    }
    LLAMA_LOG_INFO("%s: creating indexer KV cache, size = %u cells\n", __func__, kv_size);
}"#;

    /// The operator's `.h` Read, `Read src/llama-kv-cache.h 60 36`, from llama.cpp's own file: a
    /// struct, the two vector members, the plain locals and two methods.
    const HEADER_READ: &str = r#"    struct slot_info {
        // number of streams: ns = s1 - s0 + 1
        uint32_t s0;
        uint32_t s1;

        std::vector<llama_seq_id> strm; // [ns]
        std::vector<idx_vec_t>    idxs; // [ns]

        uint32_t head() const {
            GGML_ASSERT(idxs.size() == 1);
            GGML_ASSERT(!idxs[0].empty());

            return idxs[0][0];
        }

        bool empty() const {
            return idxs.empty();
        }
    };"#;

    /// The command the `.cpp` card's row carries: the call's own target.
    const CPP_TARGET: &str = "src/llama-memory-hybrid-idx.cpp 40 337";

    /// An AQL read: a clause keyword, a filter and a return — the vendored grammar rano carries.
    const AQL_READ: &str = "FOR u IN users\n    FILTER u.active == true\n    RETURN u.name";

    /// The `.h` card's, and the `sed` that prints the same file.
    const HEADER_TARGET: &str = "src/llama-kv-cache.h 60 36";
    const HEADER_SED: &str = "sed -n '60,95p' src/llama-kv-cache.h";

    /// The operator's `task_message` result, verbatim from the card: one long line of prose with two
    /// backticked spans in it.
    const PROSE: &str = "`s-1796256` is queued for a `[subagents]` place and has not opened, so nothing can be said to a session that does not exist yet. The message is KEPT instead: written to the store now, and delivered the moment the session opens.";

    /// The same sentence as a tool result wraps it, because a card's payload is lines: a wrapped
    /// line can begin with a language's anchored mark, which is what the shape probe reads.
    const PROSE_WRAPPED: &str = "`s-1796256` is queued for a `[subagents]` place and has not opened, so nothing\n\
        can be said to a session that does not exist yet. The message is KEPT instead:\n\
        written to the store now, and delivered the moment the session opens.";

    /// A message whose second line begins with `from ` — Python's anchored mark, which is what the
    /// shape probe scores (`structural` 2) and answers `Python` on.
    const PROSE_FROM: &str = "`s-1796256` is queued for a `[subagents]` place and has not opened, and\n\
        from the store it is read back the moment that session opens, so nothing written to it is\n\
        lost, and the message is kept instead of being dropped on the floor.";

    /// A message carrying the word `deps`, which is a FILE NAME rano's table knows (Python) — the
    /// name rung, reached through a `task_message` target that is the message itself.
    const PROSE_DEPS: &str = "the deps are installed already, so nothing has to be fetched again\n\
        before the build runs, and the work can start as soon as the session opens its own place.";

    /// Every span of every line, unstyled: what a payload with no language is drawn as.
    fn is_plain(drawn: &[Line]) -> bool {
        drawn.iter().all(|l| {
            l.spans
                .iter()
                .all(|s| s.style == rano::render::Style::new())
        })
    }

    /// **rano has a C++ grammar**: `detect` answers `Some(Cpp)` for every C++ extension its table
    /// carries and `Some(C)` for `.h`/`.c` alone. Every C++ spelling is drawn by `Lang::Cpp`.
    #[test]
    fn a_cpp_payload_is_drawn_by_the_cpp_grammar_rano_has() {
        for ext in ["h", "c"] {
            let p = format!("src/x.{ext}");
            assert_eq!(
                rano::syntax::detect(Some(std::path::Path::new(&p)), None),
                Some(Lang::C),
                "rano answers C for .{ext} itself"
            );
        }
        for ext in ["cpp", "hpp", "cc", "cxx", "hh", "hxx"] {
            let p = format!("src/x.{ext}");
            assert_eq!(
                rano::syntax::detect(Some(std::path::Path::new(&p)), None),
                Some(Lang::Cpp),
                "rano answers Cpp for .{ext} itself"
            );
        }
        for ext in [
            "cpp", "hpp", "cc", "cxx", "c++", "cp", "hh", "hxx", "h++", "inl", "ipp", "tpp", "ixx",
        ] {
            let p = format!("src/x.{ext}");
            assert_eq!(
                named_lang(&p),
                Some(Lang::Cpp),
                "a .{ext} is drawn by the C++ grammar"
            );
            assert_eq!(
                lang_of(CPP_READ, Some(&format!("src/x.{ext} 40 337"))),
                Some(Lang::Cpp),
                "and the card's language is cpp: .{ext}"
            );
        }
        // A `.m` is Objective-C, rano's own grammar since ba749e9, and never a C++ spelling.
        assert_eq!(named_lang("src/x.m"), Some(Lang::Objc));
        assert_eq!(named_lang("src/x.txt"), None);
        // A command, the head's own `Read … offset count` spelling and the same target with
        // `display_target`'s sorted keys (the numbers first) all answer.
        assert_eq!(named_lang(HEADER_SED), Some(Lang::C), "a `.h` is C");
        assert_eq!(named_lang(CPP_TARGET), Some(Lang::Cpp));
        assert_eq!(named_lang("50 40 src/x.cpp"), Some(Lang::Cpp));
        assert_eq!(
            named_lang("src/X.CPP"),
            Some(Lang::Cpp),
            "case does not matter"
        );
        assert_eq!(cpp_family("src/x.hpp"), Some(Lang::Cpp));
        assert_eq!(
            cpp_family("src/x.rust"),
            None,
            "an extension is not a prefix"
        );
        // AQL: rano carries the grammar, `.aql` names it, and `aql` names the fence.
        assert_eq!(named_lang("src/q.aql"), Some(Lang::Aql));
        assert_eq!(lang_of(AQL_READ, Some("src/q.aql 1 3")), Some(Lang::Aql));
        assert_eq!(Lang::from_token("aql"), Some(Lang::Aql));
    }

    /// What tree-sitter-cpp draws on the operator's `.cpp` window: the qualified declarator's
    /// method, `auto`, and the grammar's own keywords — `try`/`catch`/`throw` among them.
    #[test]
    fn the_cpp_window_is_drawn_in_cpp_s_roles() {
        let drawn = drawn_named(CPP_READ, Some(CPP_TARGET));
        assert_eq!(drawn.len(), CPP_READ.lines().count(), "one row per line");
        for (n, l) in drawn.iter().enumerate() {
            assert_eq!(l.plain(), CPP_READ.lines().nth(n).unwrap(), "no byte moved");
        }
        // The signature's method is a function; `auto` is a type; `try`/`catch`/`throw` are the
        // C++ grammar's keywords where the C grammar had none of them.
        assert_eq!(role_of(&drawn[0], "state_read_span"), Some(Role::FuncName));
        assert_eq!(role_of(&drawn[4], "auto"), Some(Role::TypeName));
        assert_eq!(role_of(&drawn[3], "try"), Some(Role::Keyword));
        assert_eq!(role_of(&drawn[8], "catch"), Some(Role::Keyword));
        assert_eq!(role_of(&drawn[9], "throw"), Some(Role::Keyword));
        // rano's own C++ query now colours the primitive type, the sized typedef and the number
        // too — and the payload is still the evidence: not one byte moved.
        for (n, word, role) in [
            (0, "void", Role::TypeName),
            (2, "uint32_t", Role::TypeName),
            (1, "1", Role::NumberLit),
        ] {
            assert_eq!(
                role_of(&drawn[n], word),
                Some(role),
                "{word}: {:?}",
                drawn[n].spans
            );
        }
    }

    /// The C++ grammar is C++'s and the C grammar stays C's: `try`/`catch`/`throw` are keywords
    /// now, the C grammar does not pretend to know them, and rano's `role_for_capture` has no arm
    /// for the `@operator` a `&` is captured as.
    #[test]
    fn the_c_grammar_is_not_cpp_and_nothing_pretends_it_is() {
        let drawn = drawn_named(CPP_READ, Some(CPP_TARGET));
        assert_eq!(
            lang_of(CPP_READ, Some(CPP_TARGET)),
            Some(Lang::Cpp),
            "the card's language is cpp"
        );
        for (n, word, got) in [
            (3, "try", Some(Role::Keyword)),
            (8, "catch", Some(Role::Keyword)),
            (9, "throw", Some(Role::Keyword)),
        ] {
            assert_eq!(
                role_of(&drawn[n], word),
                got,
                "{word}: {:?}",
                drawn[n].spans
            );
        }
        // The C grammar on the same lines is not what drew this card, and a `.c` stays C.
        let lines: Vec<&str> = CPP_READ.lines().collect();
        let as_c = rano::highlight::role_grid(&lines, Some(Lang::C));
        let at = lines[3].find("try").unwrap();
        assert_ne!(
            as_c.get(3).and_then(|r| r.get(at)).copied(),
            Some(Role::Keyword),
            "the C grammar does not know `try` as a keyword: {:?}",
            as_c.get(3)
        );
        assert_eq!(
            Lang::Cpp.name(),
            "cpp",
            "the card names the C++ grammar, never `c`"
        );
        assert_eq!(
            lang_of(CPP_READ, Some("src/x.c 1 12")),
            Some(Lang::C),
            "a `.c` file is C, never C++"
        );
        // The `&` of `llama_io_read_i & io`: rano's table maps no capture to `Role::Punctuation`.
        let amp = CPP_READ.lines().next().unwrap().find('&').unwrap();
        for span in covering(&drawn[0], amp, amp + 1) {
            assert_eq!(
                span.style,
                rano::render::Style::new(),
                "an operator's capture reaches no role: {:?}",
                drawn[0].spans
            );
        }
    }

    /// **The inconsistency, written down**: the same file read by `Read` and by `sed -n` is
    /// drawn in the same columns. Before this, a `.h` Read was C and its sibling `.cpp` had no
    /// language at all.
    #[test]
    fn a_read_and_a_sed_of_one_cpp_file_are_drawn_the_same() {
        let read = drawn_named(HEADER_READ, Some(HEADER_TARGET));
        let sed = drawn_named(HEADER_READ, Some(HEADER_SED));
        assert_eq!(read, sed, "one file, one set of columns, two doors");
        let cpp = drawn_named(CPP_READ, Some(CPP_TARGET));
        assert_eq!(
            cpp,
            drawn_named(CPP_READ, Some("cat src/llama-memory-hybrid-idx.cpp")),
            "and the `.cpp` doors agree too"
        );
        // The header's own tokens: the struct, its type, a local and a keyword — and the `//`s.
        assert_eq!(role_of(&read[0], "struct"), Some(Role::Keyword));
        assert_eq!(role_of(&read[0], "slot_info"), Some(Role::TypeName));
        assert_eq!(role_of(&read[2], "uint32_t"), Some(Role::TypeName));
        assert_eq!(
            role_of(&read[1], "// number of streams: ns = s1 - s0 + 1"),
            Some(Role::Comment)
        );
        let ret = read
            .iter()
            .position(|l| l.plain().contains("return idxs.empty();"))
            .expect("the method's return");
        assert_eq!(role_of(&read[ret], "return"), Some(Role::Keyword));
        // Every line of the header is drawn in roles, not plain: this is the payload that used to
        // be the operator's "types and keywords are plain" card.
        assert!(
            read.iter().any(|l| roles(l).contains(&Role::Keyword))
                && read.iter().any(|l| roles(l).contains(&Role::TypeName)),
            "keywords and types: {:?}",
            read.iter().map(|l| l.spans.clone()).collect::<Vec<_>>()
        );
    }

    /// The operator's prose card: a `task_message` result was drawn with `for`, `as` and `is` in a
    /// keyword colour. The shape probe scores that text zero in every language, so a GUESS was the
    /// rung — each guess is measured and refused here.
    #[test]
    fn the_prose_payload_is_drawn_plain_whatever_rung_would_have_guessed_it() {
        for (what, text, named) in [
            ("the card's own line", PROSE, None),
            ("wrapped", PROSE_WRAPPED, None),
            (
                "a target that names a file",
                PROSE_WRAPPED,
                Some("crates/tui/src/ui/notes.py"),
            ),
            ("a line that begins like Python", PROSE_FROM, None),
            (
                "a message carrying a file's name",
                PROSE_DEPS,
                Some(PROSE_DEPS),
            ),
        ] {
            assert!(prose(text), "{what}: the text is sentences");
            assert_eq!(lang_of(text, named), None, "{what}: no language");
            let drawn = drawn_named(text, named);
            assert_eq!(
                drawn.len(),
                text.lines().count(),
                "{what}: one row per line"
            );
            assert!(is_plain(&drawn), "{what}: every span plain: {drawn:?}");
        }
        // The premises, so this test would fail if a rung stopped answering and the floor were
        // never the thing that saved the card.
        assert_eq!(
            named_lang("crates/tui/src/ui/notes.py"),
            Some(Lang::Python),
            "the name rung answers Python for a prose payload's target"
        );
        assert_eq!(
            named_lang("deps"),
            Some(Lang::Python),
            "and for `deps`, a file name rano's table knows"
        );
        let rows: Vec<&str> = PROSE_FROM.lines().map(str::trim_start).collect();
        assert_eq!(
            points_of(&rows)[0].0,
            Lang::Python,
            "the wrapped line `from …` is Python's own anchored mark"
        );
        // The probe's answer for the card's own text: nothing, in every language it knows.
        for (lang, points) in points_of(&PROSE.lines().map(str::trim_start).collect::<Vec<_>>()) {
            assert_eq!(
                points.total, 0,
                "the card's text scores nothing as {lang:?}"
            );
        }
        // A grammar WOULD paint it — this is what the operator saw, and why the floor is needed.
        let lines: Vec<&str> = PROSE.lines().collect();
        let python = rano::highlight::role_grid(&lines, Some(Lang::Python));
        assert!(
            python.iter().flatten().any(|r| *r == Role::Keyword),
            "Python paints `for`, `as` and `is` as keywords: {python:?}"
        );
        let drawn: Vec<Line> = lines
            .iter()
            .enumerate()
            .map(|(n, l)| line(l, python.get(n).map_or(&[][..], Vec::as_slice)))
            .collect();
        assert!(
            roles(&drawn[0]).contains(&Role::StringLit),
            "and a backticked span is its string: {:?}",
            drawn[0].spans
        );
    }

    /// The floor is a floor and not a wall: every language the probe admits still highlights, and a
    /// real snippet of each is drawn exactly as it was before it.
    #[test]
    fn the_prose_floor_leaves_every_language_standing() {
        for (what, text) in [
            ("a build log", BUILD_LOG),
            ("a shell transcript", SHELL),
            ("a test summary", SUMMARY),
            ("a long test summary", LONG_SUMMARY),
            ("a git status listing", STATUS),
            ("a grep listing", USE_LIST),
            ("a check-fmt log", CHECK_FMT),
            ("a slice with no anchored mark", CUT),
            ("a patch", PATCH),
        ] {
            assert!(!prose(text), "{what} is not a sentence");
        }
        for (what, text, named, want) in [
            ("Rust", RUST, None, Lang::Rust),
            ("Rust slice", SLICE, None, Lang::Rust),
            ("Rust test slice", TEST_SLICE, None, Lang::Rust),
            ("Go", GO, None, Lang::Go),
            (
                "Python",
                "def main() -> int:\n    self.x = 1\n    print(\"hi\")\n",
                None,
                Lang::Python,
            ),
            (
                "JavaScript",
                "const x = 1;\nfunction f() {\n  console.log(x);\n}\n",
                None,
                Lang::JavaScript,
            ),
            (
                "Json",
                "{\n  \"name\": \"letibot\",\n  \"n\": 3\n}\n",
                None,
                Lang::Json,
            ),
            ("C++", CPP_READ, Some(CPP_TARGET), Lang::Cpp),
            ("a C++ header", HEADER_READ, Some(HEADER_TARGET), Lang::C),
            ("AQL", AQL_READ, Some("src/q.aql 1 3"), Lang::Aql),
        ] {
            assert!(!prose(text), "{what} is not a sentence");
            assert_eq!(lang_of(text, named), Some(want), "{what} still answers");
            assert!(
                drawn_named(text, named)
                    .iter()
                    .any(|l| !roles(l).is_empty()),
                "{what} is still drawn in roles"
            );
        }
    }
}
