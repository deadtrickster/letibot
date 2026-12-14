//! No test skips on missing apparatus except through the one door. A test that returns early
//! because a GGUF, a cgroup, a boundary, a model server, a browser or a data directory is absent
//! goes through `letibot_tokencore::apparatus` (directly, or through a helper that does), so the
//! skip is printed and `LETIBOT_REQUIRE_APPARATUS=1` can refuse it.
//!
//! The rule enforced here: a test body that SKIPS must reach a door, in its own body or through a
//! function defined in the same file. `#[ignore]` is allowed - an ignored test never runs, so it
//! cannot pass by accident, and its absence from the suite is visible in the listing.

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
    /// The end of the attribute block in front of it, so a `#[test]` can be read off the source.
    attrs_end: usize,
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
                attrs_end: i,
            });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Does the span `text` reach the one door, looking through functions of THIS file? A helper the
/// test calls may itself be the door (`fixture()`, which asks for a GGUF and answers `None`), so
/// the walk follows one call per name, bounded. Two functions may share a name (`TempDir::new` and
/// `Fixture::new`), so the visited set is keyed by where a body starts and EVERY candidate is
/// tried - a name-keyed set stops at the first and lets the second, which is the one that asks for
/// the GGUF, go unread.
fn reaches_a_door(code: &[char], all: &[Fn], span: (usize, usize)) -> bool {
    let mut seen: Vec<usize> = Vec::new();
    reaches(code, all, span, &mut seen, 0)
}

/// Doors that live in ANOTHER file, so the walk over this one cannot see them. Each is checked by
/// [`every_door_in_another_file_is_really_a_door`], which reads the tree and refuses a name that
/// does not resolve to a function naming `apparatus::`.
const ELSEWHERE: &[&str] = &[
    "room_for(",
    "vocab_gguf(",
    "vocab_file(",
    "present_gguf(",
    "present_file(",
    "skip_live_test(",
    "skip_wrong_model(",
];

fn reaches(
    code: &[char],
    all: &[Fn],
    span: (usize, usize),
    seen: &mut Vec<usize>,
    depth: usize,
) -> bool {
    let text: String = code[span.0..span.1].iter().collect();
    if text.contains("apparatus::") || ELSEWHERE.iter().any(|d| text.contains(d)) {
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

/// Words that make a condition mean "this apparatus is not here" rather than an ordinary branch.
const APPARATUS: &[&str] = &[
    "gguf",
    "vocab",
    "cgroup",
    "bwrap",
    "namespace",
    "boundary",
    "firecode",
    "docker",
    "chrome",
    "chromium",
    "tmux",
    "sandbox",
    "seatbelt",
    "minilm",
    "checkpoint",
    "model server",
    "127.0.0.1",
    "localhost",
    "data_dir",
    "landing_root",
    "HOME",
    "PATH",
    "euid",
    "is_root",
    "which(",
    "exists(",
    "is_file(",
    "is_dir(",
];

fn names_apparatus(text: &str) -> bool {
    APPARATUS.iter().any(|w| text.contains(w))
}

/// Does the body print a line that says it skipped? Read off the macro's own string literal, so a
/// test named `…_skips_loudly…` or a fixture whose data holds the word is not mistaken for one.
fn prints_a_skip(raw: &str) -> bool {
    for macro_name in ["println!", "eprintln!", "print!", "eprint!"] {
        let mut from = 0;
        while let Some(p) = raw[from..].find(macro_name) {
            let at = from + p + macro_name.len();
            from = at;
            let rest = raw[at..].trim_start();
            let Some(rest) = rest.strip_prefix('(') else {
                continue;
            };
            let Some(rest) = rest.trim_start().strip_prefix('"') else {
                continue;
            };
            let literal: String = rest.chars().take_while(|c| *c != '"').collect();
            let said = literal.to_ascii_lowercase();
            if said.contains("skip") || said.contains("not a pass") {
                return true;
            }
        }
    }
    false
}

/// A skip its body makes by hand, said as the condition, if there is one. A nested `fn` inside the
/// body is its own scope - a local `impl GateRunner` returns its own values - so its body is
/// blanked before the scan.
fn skips_by_hand(code: &[char], span: (usize, usize)) -> Option<String> {
    let mut body: Vec<char> = code[span.0..span.1].to_vec();
    let mut i = 0;
    while i + 2 < body.len() {
        if body[i] == 'f'
            && body[i + 1] == 'n'
            && body[i + 2].is_whitespace()
            && let Some(open) = body[i..].iter().position(|c| *c == '{').map(|p| i + p)
            && let Some(end) = closing(&body, open)
        {
            for c in body[open..=end].iter_mut() {
                if *c != '\n' {
                    *c = ' ';
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    let body = &body[..];
    // `if COND { … return … }`
    let mut i = 0;
    while i + 3 < body.len() {
        if body[i] == 'i' && body[i + 1] == 'f' && body[i + 2].is_whitespace() {
            let cond_at = i + 3;
            let mut j = cond_at;
            let mut depth = 0i32;
            while j < body.len() {
                match body[j] {
                    '(' | '[' => depth += 1,
                    ')' | ']' => depth -= 1,
                    '{' if depth == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            if j < body.len() {
                let cond: String = body[cond_at..j].iter().collect();
                if names_apparatus(&cond)
                    && let Some(end) = closing(body, j)
                {
                    let arm: String = body[j..=end].iter().collect();
                    if arm.contains("return") && !arm.contains("panic!") {
                        return Some(format!("`if {}`", cond.trim()));
                    }
                }
            }
            i = cond_at;
        } else {
            i += 1;
        }
    }
    // `let Some(..) = EXPR else { … return … }`
    i = 0;
    while i + 12 < body.len() {
        let rest: String = body[i..(i + 12).min(body.len())].iter().collect();
        if rest.starts_with("let Some(") || rest.starts_with("let Ok(") {
            let Some(eq) = body[i..].iter().position(|c| *c == '=') else {
                break;
            };
            let after = i + eq + 1;
            let Some(els) = body[after..]
                .iter()
                .position(|c| *c == 'e')
                .map(|p| after + p)
            else {
                i = after;
                continue;
            };
            let is_else: String = body[els..(els + 4).min(body.len())].iter().collect();
            if is_else != "else" {
                i = after;
                continue;
            }
            let expr: String = body[after..els].iter().collect();
            let Some(brace) = body[els..].iter().position(|c| *c == '{').map(|p| els + p) else {
                i = after;
                continue;
            };
            if let Some(end) = closing(body, brace) {
                let arm: String = body[brace..=end].iter().collect();
                if arm.contains("return") && !arm.contains("panic!") {
                    return Some(format!("`let Some(..) = {}`", expr.trim()));
                }
            }
            i = after;
        } else {
            i += 1;
        }
    }
    None
}

/// The tests whose skip is deliberate and cannot be the helper's, with the reason.
const EXEMPT: &[(&str, &str)] = &[
    (
        "crates/room/src/peer/announce.rs",
        "a multicast loopback is the network's, not apparatus: the room crate holds no \
         tokencore on purpose, and each skip names its socket error",
    ),
    (
        "crates/tokencore/tests/default_store_guard.rs",
        "this binary re-executes ITSELF on an inherited variable; a missing one means this is \
         the parent half, not a missing apparatus",
    ),
    (
        "crates/bridge/src/titles.rs",
        "the process's own start time, which is the fact under test",
    ),
    (
        "crates/embeddings/src/wordfreq.rs",
        "a fixture's own input, not apparatus",
    ),
    (
        "crates/tui/tests/stop_force.rs",
        "a fixture daemon re-exec, keyed on its own variable",
    ),
];

/// Is this function the one a `#[test]` attribute names? Read backwards from the `fn` keyword.
/// `at` is a BYTE offset in the source.
fn is_test(src: &str, at: usize) -> bool {
    let head = &src[..at];
    for line in head.lines().rev() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("#[") {
            if line.starts_with("#[test]") || line.starts_with("#[tokio::test") {
                return true;
            }
            continue;
        }
        return false;
    }
    false
}

#[test]
fn every_test_that_skips_on_missing_apparatus_goes_through_the_one_door() {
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
        let code = code_only(&src);
        let chars: Vec<char> = src.chars().collect();
        // `code` is indexed by CHAR, and `is_test` slices the source by BYTE: one table per file
        // turns the first into the second.
        let mut bytes = Vec::with_capacity(chars.len() + 1);
        let mut n = 0usize;
        for c in &chars {
            bytes.push(n);
            n += c.len_utf8();
        }
        bytes.push(n);
        let all = fns(&code);
        for f in &all {
            if !is_test(&src, bytes[f.attrs_end]) {
                continue;
            }
            checked += 1;
            if reaches_a_door(&code, &all, f.body) {
                continue;
            }
            // `#[ignore]` on this very test is an explicit "never runs".
            let head = &src[..bytes[f.attrs_end]];
            let own_ignore = head
                .lines()
                .rev()
                .take_while(|l| {
                    let l = l.trim();
                    l.starts_with("#[") || l.starts_with("//") || l.is_empty()
                })
                .any(|l| l.trim().starts_with("#[ignore"));
            if own_ignore || EXEMPT.iter().any(|(p, _)| *p == rel) {
                continue;
            }
            // The body as written, for a skip sentence: `code_only` blanks the words.
            let raw_body: String = chars[f.body.0..=f.body.1].iter().collect();
            if let Some(why) = skips_by_hand(&code, f.body) {
                bad.push(format!(
                    "{rel}: `{}` skips on {why} and never reaches \
                     `letibot_tokencore::apparatus` — route it through `apparatus::present`, \
                     `apparatus::probe` or `apparatus::absent`",
                    f.name
                ));
            } else if prints_a_skip(&raw_body) {
                bad.push(format!(
                    "{rel}: `{}` writes its own skip sentence and never reaches \
                     `letibot_tokencore::apparatus` — a printed line alone is not refusable",
                    f.name
                ));
            }
        }
    }
    assert!(checked > 1000, "the walk found the tests: {checked}");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The lint can fail, and it passes what the tree is supposed to look like.
#[test]
fn the_lint_sees_a_hand_written_skip_and_passes_a_routed_one() {
    let raw = code_only(
        "fn t() { if !gguf_exists() { eprintln!(\"SKIPPED\"); return; } assert!(1 == 1); }",
    );
    let open = raw.iter().position(|c| *c == '{').unwrap();
    let close = closing(&raw, open).unwrap();
    assert!(
        skips_by_hand(&raw, (open, close)).is_some(),
        "an `if` on a GGUF with a bare return is the shape this file refuses"
    );

    let routed = code_only(
        "fn t() { let Some(_) = letibot_tokencore::apparatus::present(\"a gguf\", false) else { \
         return; }; assert!(1 == 1); }",
    );
    let all = fns(&routed);
    let open = routed.iter().position(|c| *c == '{').unwrap();
    let close = closing(&routed, open).unwrap();
    assert!(
        reaches_a_door(&routed, &all, (open, close)),
        "a skip through `apparatus::present` is the door"
    );
}

/// Every name in [`ELSEWHERE`] is a door: a function of that name exists in this tree and its body
/// names `apparatus::`. Without this, the list would be an allowlist that could drift into letting
/// a silent skip through.
#[test]
fn every_door_in_another_file_is_really_a_door() {
    let mut files = Vec::new();
    for c in std::fs::read_dir(root().join("crates")).unwrap().flatten() {
        rust_files(&c.path(), &mut files);
    }
    let mut checked = 0;
    for door in ELSEWHERE {
        let name = door.trim_end_matches('(');
        let mut found = false;
        let mut is_door = false;
        for f in &files {
            let src = std::fs::read_to_string(f).unwrap();
            let code = code_only(&src);
            for funct in fns(&code) {
                if funct.name != name {
                    continue;
                }
                found = true;
                let body: String = code[funct.body.0..=funct.body.1].iter().collect();
                if body.contains("apparatus::") {
                    is_door = true;
                }
            }
        }
        assert!(found, "`{name}` is listed as a door and is defined nowhere");
        assert!(
            is_door,
            "`{name}` is listed as a door and no definition of it names `apparatus::`"
        );
        checked += 1;
    }
    assert!(checked >= 5, "the list was read: {checked}");
}
