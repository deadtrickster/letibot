//! No test moves the process environment outside `EnvGuard`.
//!
//! `libtest` runs one binary's tests on threads of ONE process, so a test that calls
//! `std::env::set_var`/`remove_var` changes what every sibling test reads: `$HOME`, `$XDG_*` and
//! `LETIBOT_*` are resolved by a session opening, a config load, a spawned daemon or a shell start,
//! and reading them while a write is in flight is what `std::env::set_var` is `unsafe` for (and what
//! the flake hunt's "env class" was, R751). `letibot_testenv::EnvGuard` is the one lock: a writer
//! takes `EnvGuard::lock()`, sets and removes through it, and it puts every value back when it
//! drops — a panic included. Readers of env-dependent state take `EnvGuard::read()`, the shared
//! side of the same lock.
//!
//! The rule enforced here: a `#[test]` function whose body calls `set_var`/`remove_var` (directly,
//! or through a function defined in the same file) must reach `EnvGuard` in its body or through
//! that same walk. A file under `crates/*/tests/` that holds exactly ONE `#[test]` is exempt: its
//! binary runs no second test in the process, so the write cannot race a sibling, and those writes
//! already say so in their SAFETY comments. Add a second test to that file and the exemption is
//! gone — that is the point of counting the tests here instead of keeping a list.
//!
//! Not enforced here: a helper living in ANOTHER file (a `tests/support/` fixture) that writes the
//! environment for the tests calling it. That is the wider half of R751 and is filed there; this
//! lint holds the line at the call a test makes itself.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The file's text with comments and string/char literals blanked out, newlines kept: an offset in
/// the result is the same offset in the source, and a brace inside `"…"` cannot be counted.
fn code_only(src: &str) -> Vec<char> {
    let b: Vec<char> = src.chars().collect();
    let mut out = vec![' '; b.len()];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 1;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    if b[i] == '\n' {
                        out[i] = '\n';
                    }
                    i += 1;
                }
            }
        } else if c == '"' {
            i += 1;
            while i < b.len() {
                if b[i] == '\\' {
                    i += 2;
                } else if b[i] == '"' {
                    i += 1;
                    break;
                } else {
                    if b[i] == '\n' {
                        out[i] = '\n';
                    }
                    i += 1;
                }
            }
        } else if c == '\'' {
            // A char literal closes within three characters; a lifetime does not.
            let closes = (b.get(i + 1) == Some(&'\\') && b.get(i + 3) == Some(&'\''))
                || (b.get(i + 1).is_some() && b.get(i + 2) == Some(&'\''));
            if closes {
                i += if b.get(i + 1) == Some(&'\\') { 4 } else { 3 };
            } else {
                out[i] = c;
                i += 1;
            }
        } else {
            out[i] = c;
            i += 1;
        }
    }
    out
}

/// Offsets of the closing bracket for the one at `open`.
fn closing(code: &[char], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, c) in code.iter().enumerate().skip(open) {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// One function, by name and the span of its body.
struct Fn {
    name: String,
    body: (usize, usize),
    /// Where the `fn` keyword starts, for reading the attribute block in front of it.
    at: usize,
}

fn ident_at(code: &[char], mut i: usize) -> String {
    let mut out = String::new();
    while i < code.len() && (code[i].is_alphanumeric() || code[i] == '_') {
        out.push(code[i]);
        i += 1;
    }
    out
}

/// Every `fn` in the file, with the body span of each.
fn fns(code: &[char]) -> Vec<Fn> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < code.len() {
        if code[i] == 'f' && code[i + 1] == 'n' && code[i + 2].is_whitespace() {
            let name = ident_at(code, i + 3);
            let Some(open) = code[i..].iter().position(|c| *c == '{').map(|p| i + p) else {
                i += 3;
                continue;
            };
            let Some(end) = closing(code, open) else {
                i += 3;
                continue;
            };
            out.push(Fn {
                name,
                body: (open, end),
                at: i,
            });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Is this `fn` a test? Read the attribute lines above it backwards: `#[test]`, a path ending in
/// `::test` (tokio, test_log) and any arguments on it count; `#[cfg(test)]` does not.
fn is_test(src: &str, at: usize) -> bool {
    let head = &src[..at];
    for line in head.lines().rev() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("#[") {
            if is_test_attr(line) {
                return true;
            }
            continue;
        }
        return false;
    }
    false
}

fn is_test_attr(attr: &str) -> bool {
    let attr = attr.trim().trim_start_matches("#[");
    let Some(end) = attr.find(']') else {
        return false;
    };
    let inner = &attr[..end];
    let path = inner.split('(').next().unwrap_or("").trim();
    path.rsplit("::").next().unwrap_or("") == "test"
}

/// Does this `#[test]` carry `#[ignore]`? An ignored test never runs, so it cannot race anyone.
fn is_ignored(src: &str, at: usize) -> bool {
    let head = &src[..at];
    for line in head.lines().rev() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("#[") {
            if line.starts_with("#[ignore") {
                return true;
            }
            continue;
        }
        return false;
    }
    false
}

/// Does the text call `set_var` or `remove_var`? Word boundaries keep `EnvGuard::set`, `Command`'s
/// own `.env`/`.env_remove` and any method whose name merely ends in these out.
fn writes_env(text: &str) -> bool {
    for word in ["set_var", "remove_var"] {
        let mut from = 0;
        while let Some(p) = text[from..].find(word) {
            let at = from + p;
            from = at + word.len();
            let before_ok = at == 0
                || !text[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_');
            let after = text[from..].trim_start();
            if before_ok && after.starts_with('(') {
                return true;
            }
        }
    }
    false
}

/// Does the span reach `EnvGuard`, looking through functions of THIS file? A test that takes the
/// guard in a helper of its own file (`HostsFile::with`, `Rig::new`) has taken it; the walk is
/// bounded, and the visited set is keyed by where a body starts, since two functions may share a
/// name and BOTH have to be tried.
fn reaches_the_guard(code: &[char], all: &[Fn], span: (usize, usize)) -> bool {
    let mut seen: Vec<usize> = Vec::new();
    reaches(code, all, span, &mut seen, 0)
}

fn reaches(
    code: &[char],
    all: &[Fn],
    span: (usize, usize),
    seen: &mut Vec<usize>,
    depth: usize,
) -> bool {
    let text: String = code[span.0..=span.1].iter().collect();
    if text.contains("EnvGuard") {
        return true;
    }
    if depth > 6 {
        return false;
    }
    for f in all {
        if f.name.is_empty() || seen.contains(&f.body.0) {
            continue;
        }
        if !text.contains(&format!("{}(", f.name)) {
            continue;
        }
        seen.push(f.body.0);
        if reaches(code, all, f.body, seen, depth + 1) {
            return true;
        }
    }
    false
}

/// Is this file its own integration test binary, with exactly one test in it? A file directly
/// under `crates/<crate>/tests/` is one binary; exactly one `#[test]` means no sibling test runs
/// in that process, which is the claim its SAFETY comments already make.
fn single_test_binary(rel: &str, tests_in_file: usize) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    parts.len() == 4 && parts[0] == "crates" && parts[2] == "tests" && tests_in_file == 1
}

/// Every test that writes the env outside `EnvGuard`, over one file: `(line, fn name)`.
fn raw_writers(rel: &str, src: &str) -> Vec<(usize, String)> {
    let code = code_only(src);
    let all = fns(&code);
    // `at` is a CHAR index into `code`; `is_test` slices the source by BYTE, so one table of byte
    // offsets turns the first into the second. It is read off the SOURCE's chars: `code` has the
    // same char count but blanks a multi-byte `…` into a one-byte space, and a table built from
    // it drifts from the source at the first such character and slices inside a char.
    let mut bytes = Vec::with_capacity(code.len() + 1);
    let mut n = 0usize;
    for c in src.chars() {
        bytes.push(n);
        n += c.len_utf8();
    }
    bytes.push(n);
    assert_eq!(
        bytes.len(),
        code.len() + 1,
        "the blanked copy keeps the source's char count"
    );
    let tests_in_file = all.iter().filter(|f| is_test(src, bytes[f.at])).count();
    if single_test_binary(rel, tests_in_file) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in &all {
        if !is_test(src, bytes[f.at]) {
            continue;
        }
        if is_ignored(src, bytes[f.at]) {
            continue;
        }
        let text: String = code[f.body.0..=f.body.1].iter().collect();
        if !writes_env(&text) {
            continue;
        }
        if reaches_the_guard(&code, &all, f.body) {
            continue;
        }
        // The `fn`'s own line: one past the newlines before it.
        let line = src[..bytes[f.at]].matches('\n').count() + 1;
        out.push((line, f.name.clone()));
    }
    out
}

/// No test writes the process environment without `EnvGuard`. See the module docs for the rule.
#[test]
fn every_test_that_writes_the_env_holds_the_guard() {
    let mut files = Vec::new();
    for c in std::fs::read_dir(root().join("crates")).unwrap().flatten() {
        rust_files(&c.path(), &mut files);
    }
    files.sort();
    assert!(
        files.len() > 200,
        "the walk found the tree: {}",
        files.len()
    );

    let mut bad = Vec::new();
    let mut checked = 0usize;
    for f in &files {
        let rel = f.strip_prefix(root()).unwrap_or(f).display().to_string();
        let src = std::fs::read_to_string(f).unwrap();
        for (line, name) in raw_writers(&rel, &src) {
            bad.push(format!(
                "{rel}:{line}: `{name}` writes the process environment and never reaches \
                 `EnvGuard` — take `letibot_testenv::EnvGuard::lock()` and set/remove through it \
                 (put every value back even on a panic), or, for a single-test binary, keep the \
                 write in a file that holds exactly one `#[test]`"
            ));
        }
        checked += 1;
    }
    assert!(checked > 200, "the walk found the files: {checked}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The lint can fail, it passes a guarded write, and the single-test exemption ends the moment a
/// second test lands in the file.
#[test]
fn the_lint_sees_a_raw_writer_and_passes_a_guarded_one() {
    let raw = "mod t {\n    #[test]\n    fn writes_it() {\n        \
               unsafe { std::env::set_var(\"K\", \"v\") };\n    }\n}\n";
    let bad = raw_writers("crates/demo/src/tests.rs", raw);
    assert_eq!(bad.len(), 1, "a raw writer is named: {bad:?}");
    assert_eq!(
        bad[0],
        (3, "writes_it".to_string()),
        "named at its own line"
    );

    // A multi-byte character BEFORE the write (an ellipsis in a doc comment, a non-ASCII word in
    // a string): the source is sliced by byte offsets taken off the source, never off the blanked
    // copy, so the slice lands on a char boundary and the line is still the fn's own.
    let unicode = "/// It is not there — … — then it is. 漢字 émoji 🦀\n#[test]\nfn writes_it() {\n    \
                   let s = \"héllo … 漢 🦀\";\n    unsafe { std::env::set_var(s, \"…\") };\n}\n";
    let bad = raw_writers("crates/demo/src/tests.rs", unicode);
    assert_eq!(
        bad,
        vec![(3, "writes_it".to_string())],
        "a non-ASCII source is read at char boundaries"
    );
    let unicode_ignored = "// … before the attribute\n#[test]\n#[ignore]\nfn never_runs() {\n    \
                          unsafe { std::env::set_var(\"K\", \"…\") };\n}\n";
    assert!(
        raw_writers("crates/demo/src/tests.rs", unicode_ignored).is_empty(),
        "an ignored test is read off the source's bytes too"
    );

    let guarded = "mod t {\n    #[test]\n    fn writes_it() {\n        \
                   let mut g = letibot_testenv::EnvGuard::lock();\n        \
                   g.set(\"K\", \"v\");\n    }\n}\n";
    assert!(
        raw_writers("crates/demo/src/tests.rs", guarded).is_empty(),
        "a write under the guard is the door"
    );

    // Through a same-file helper: the walk follows the call, as silent_skip_lint's does.
    let helper = "fn fixture() -> u8 {\n    let mut g = letibot_testenv::EnvGuard::lock();\n    \
                  g.set(\"K\", \"v\");\n    0\n}\n#[test]\nfn uses_it() {\n    \
                  unsafe { std::env::remove_var(\"K\") };\n    let _ = fixture();\n}\n";
    assert!(
        raw_writers("crates/demo/src/tests.rs", helper).is_empty(),
        "a test reaching the guard through its own file's helper has held it"
    );

    // One test in its own integration binary: exempt. A second test ends the exemption.
    let one = "#[test]\nfn only() {\n    unsafe { std::env::set_var(\"K\", \"v\") };\n}\n";
    assert!(
        raw_writers("crates/demo/tests/only.rs", one).is_empty(),
        "a single-test binary has no sibling to race"
    );
    let two = "#[test]\nfn only() {\n    unsafe { std::env::set_var(\"K\", \"v\") };\n}\n\
               #[test]\nfn second() {\n    assert!(true);\n}\n";
    let bad = raw_writers("crates/demo/tests/only.rs", two);
    assert_eq!(
        bad.len(),
        1,
        "a second test in the file ends the exemption: {bad:?}"
    );

    // `#[ignore]` never runs, and a `cfg(test)` helper is not a test.
    let ignored = "#[test]\n#[ignore]\nfn only() {\n    \
                   unsafe { std::env::set_var(\"K\", \"v\") };\n}\n#[test]\nfn other() {}\n";
    assert!(raw_writers("crates/demo/tests/x.rs", ignored).is_empty());

    // `Command::env_remove` is not a process write, and neither is `EnvGuard::set`.
    let clean = "#[test]\nfn other() {\n    \
                 let _ = std::process::Command::new(\"env\").env_remove(\"K\");\n}\n";
    assert!(raw_writers("crates/demo/src/tests.rs", clean).is_empty());
}
