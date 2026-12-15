//! The changed-test detector: the tests a branch DELETES, RENAMES or REWRITES, as distinct from
//! the ones it only adds. A test that changes is a behaviour change, and a green suite cannot tell
//! a rewrite that was meant from one that quietly dropped a promise: 9cf82ec7f removed an
//! operator-requested feature and rewrote the tests that pinned it to expect the opposite, so
//! everything stayed green (R557).

use std::collections::HashMap;
use std::path::Path;

use crate::git;

/// The most lines of one test the detector carries. A reviewer that needs the rest has the path
/// and the range; the clip is so a branch touching forty tests does not put forty files in a brief.
pub const TEXT_LINES: usize = 80;

/// What the change did to a test that already existed at the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestChangeKind {
    /// It is gone and its body is nowhere in the change.
    Deleted,
    /// The same body, under another name or in another file.
    Renamed,
    /// The same name, different code.
    Changed,
}

impl TestChangeKind {
    pub const ALL: [TestChangeKind; 3] = [
        TestChangeKind::Deleted,
        TestChangeKind::Renamed,
        TestChangeKind::Changed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TestChangeKind::Deleted => "deleted",
            TestChangeKind::Renamed => "renamed",
            TestChangeKind::Changed => "changed",
        }
    }

    /// The word names a kind, or nothing: an unknown word is never read as one.
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == word.trim())
    }
}

/// One flagged test: where it was, what it was, and what it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestChange {
    pub kind: TestChangeKind,
    /// The file it lived in at the base.
    pub path: String,
    /// Its name there: a Rust `fn` name, or a shell suite's case name.
    pub name: String,
    /// Its text at the base, clipped to [`TEXT_LINES`].
    pub old: String,
    /// Its text now: the same name's text, the text it moved to, or nothing at all.
    pub new: String,
    /// `path#name` at the head, for a renamed one.
    pub moved_to: String,
}

impl TestChange {
    /// The one string a reviewer answers against. It carries the path because the same `fn` name
    /// exists in more than one file of this tree.
    pub fn id(&self) -> String {
        format!("{}#{}", self.path, self.name)
    }
}

/// What a run of the detector read: the flags, and the files it could not read at all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub changes: Vec<TestChange>,
    /// Paths whose contents git would not give. The list is then INCOMPLETE, and reading an empty
    /// `changes` from a broken read as "nothing changed" is the mistake this field exists to stop.
    pub unreadable: Vec<String>,
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// Whether a path could hold a test at all. Deliberately wider than what the extractor reads (any
/// `.sh`, not only the suites under `tests/`): a filter here must never drop what the extractor
/// would have flagged.
pub fn is_test_bearing(path: &str) -> bool {
    path.ends_with(".rs") || path.ends_with(".sh")
}

/// What `base..head` did to the tests of `repo`. `Err` is git saying no: the caller then judges
/// nothing and says so, rather than passing a change it could not read.
pub fn detect(repo: &Path, base: &str, head: &str) -> Result<Found, String> {
    for rev in [base, head] {
        if rev.trim().is_empty() {
            return Err("the detector needs a base and a head to compare".into());
        }
        // Asked first, because a broken REV and a missing PATH both read as "nothing there" to the
        // per-file lookup, and the two are only separable if the revisions are known good.
        if !git::git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{rev}^{{commit}}"),
            ],
        )
        .is_ok_and(|s| !s.trim().is_empty())
        {
            return Err(format!("`{rev}` is not a commit in {}", repo.display()));
        }
    }
    let names = git::git(repo, &["diff", "-z", "--name-only", base, head])?;
    let mut paths: Vec<String> = names
        .split('\0')
        .filter(|s| !s.is_empty())
        .filter(|s| is_test_bearing(s))
        .map(|s| s.to_string())
        .collect();
    paths.sort();
    paths.dedup();
    let mut found = Found::default();
    let mut sides: Vec<Files> = Vec::with_capacity(paths.len());
    for path in paths {
        let old = blob(repo, base, &path, &mut found)?;
        let new = blob(repo, head, &path, &mut found)?;
        if old.is_some() || new.is_some() {
            sides.push(Files { path, old, new });
        }
    }
    compare(&sides, &mut found);
    found.changes.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.name.cmp(&b.name))
            .then(a.kind.as_str().cmp(b.kind.as_str()))
    });
    found.unreadable.sort();
    Ok(found)
}

/// One file of the diff, with the side that exists.
struct Files {
    path: String,
    old: Option<String>,
    new: Option<String>,
}

/// The file's contents at `rev`, or `None` when that tree does not hold it. A git failure is not
/// absence: it goes on `unreadable`, because a landing must not rest on an empty read.
fn blob(repo: &Path, rev: &str, path: &str, found: &mut Found) -> Result<Option<String>, String> {
    // `ls-tree` answers 0 whether or not the path is in the tree, and its OUTPUT says which. That is
    // the pair `cat-file -e` conflates: measured on this box, a missing PATH and a missing REV both
    // exit 128, so the exit code cannot tell absence from a broken read. `:(literal)` keeps a name
    // holding `*` or `?` from being read as a pattern.
    let listing = git::git(repo, &["ls-tree", rev, "--", &format!(":(literal){path}")])?;
    if listing.trim().is_empty() {
        // The path is simply not in that tree: an added file at the base, a removed one at the head.
        return Ok(None);
    }
    let spec = format!("{rev}:{path}");
    match git::git(repo, &["show", &spec]) {
        Ok(text) => Ok(Some(text)),
        // The tree said it held the file and then would not give it. That is not absence, and the
        // list built without it is incomplete: the path is the part a person can act on.
        Err(_) => {
            if !found.unreadable.iter().any(|p| p == path) {
                found.unreadable.push(path.to_string());
            }
            Ok(None)
        }
    }
}

/// Every flagged change between the two sides. A test is matched by name within its own file
/// first, and only a name that is gone looks for its body anywhere else in the change.
fn compare(sides: &[Files], found: &mut Found) {
    // The pool a rename is looked up in: every test the head has, by the key that survives a
    // rename. Each is consumed by at most one old test, so two moved bodies cannot both claim one.
    let mut pool: Vec<Match> = Vec::new();
    for side in sides {
        let Some(text) = &side.new else { continue };
        for t in tests_of(&side.path, text) {
            pool.push(Match {
                path: side.path.clone(),
                text: text.clone(),
                name: t.name.clone(),
                start: t.start,
                end: t.end,
                key: body_key(&side.path, text, &t),
                taken: false,
            });
        }
    }
    for side in sides {
        let Some(old_text) = &side.old else {
            continue;
        };
        let new_text = side.new.clone().unwrap_or_default();
        let new_tests = numbered(tests_of(&side.path, &new_text));
        for (name, nth, old) in numbered(tests_of(&side.path, old_text)) {
            match new_tests.iter().find(|(n, i, _)| *n == name && *i == nth) {
                Some((_, _, new)) => {
                    // The whole span, comments aside: a reformat is not a behaviour change, an
                    // attribute, an assertion or a dropped argument is.
                    if span_key(&side.path, old_text, &old) == span_key(&side.path, &new_text, new)
                    {
                        continue;
                    }
                    found.changes.push(TestChange {
                        kind: TestChangeKind::Changed,
                        path: side.path.clone(),
                        name: name.clone(),
                        old: clip(text_of(old_text, &old)),
                        new: clip(text_of(&new_text, new)),
                        moved_to: String::new(),
                    });
                }
                None => {
                    let key = body_key(&side.path, old_text, &old);
                    match pool.iter_mut().find(|m| !m.taken && m.key == key) {
                        Some(m) => {
                            m.taken = true;
                            let here = TestFn {
                                name: m.name.clone(),
                                start: m.start,
                                end: m.end,
                            };
                            found.changes.push(TestChange {
                                kind: TestChangeKind::Renamed,
                                path: side.path.clone(),
                                name: name.clone(),
                                old: clip(text_of(old_text, &old)),
                                new: clip(text_of(&m.text, &here)),
                                moved_to: format!("{}#{}", m.path, m.name),
                            });
                        }
                        None => found.changes.push(TestChange {
                            kind: TestChangeKind::Deleted,
                            path: side.path.clone(),
                            name: name.clone(),
                            old: clip(text_of(old_text, &old)),
                            new: String::new(),
                            moved_to: String::new(),
                        }),
                    }
                }
            }
        }
    }
}

/// One head-side test, kept with its text and span so a rename can be shown without a second read.
struct Match {
    path: String,
    text: String,
    name: String,
    start: usize,
    end: usize,
    key: String,
    taken: bool,
}

/// The tests a file holds: `#[test]` and `#[tokio::test]` functions in a `.rs`, and the named
/// cases of a shell suite. Duplicates of one name are kept - `tests/launcher.sh` repeats a case
/// name - and are told apart by which occurrence they are.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestFn {
    pub name: String,
    /// The first line of the test, 1-based: the attribute for a Rust one, the call for a case.
    pub start: usize,
    /// Its last line, inclusive.
    pub end: usize,
}

fn tests_of(path: &str, text: &str) -> Vec<TestFn> {
    if path.ends_with(".rs") {
        rust_tests(text)
    } else {
        sh_cases(text)
    }
}

/// The same list with each name's occurrence index beside it, so two cases called
/// `...and the daemon is started` are compared one-to-one instead of both against the first.
fn numbered(tests: Vec<TestFn>) -> Vec<(String, usize, TestFn)> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    tests
        .into_iter()
        .map(|t| {
            let nth = *seen.get(&t.name).unwrap_or(&0);
            *seen.entry(t.name.clone()).or_insert(0) += 1;
            (t.name.clone(), nth, t)
        })
        .collect()
}

/// The test's own lines, as they stand in the file.
fn text_of(src: &str, t: &TestFn) -> String {
    src.split('\n')
        .skip(t.start.saturating_sub(1))
        .take(t.end.saturating_sub(t.start.saturating_sub(1)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text a change is judged on: comments out, whitespace flattened, [`TEXT_LINES`] at most.
fn clip(text: String) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() <= TEXT_LINES {
        return text;
    }
    let mut out = lines[..TEXT_LINES].join("\n");
    out.push_str(&format!("\n… {} line(s) more", lines.len() - TEXT_LINES));
    out
}

/// Whether a trimmed line is a test attribute: `#[test]`, `#[tokio::test]`, `#[test_log::test]`.
/// The last segment must be exactly `test`, so `#[test_case(..)]` and `#[rstest]` are not it.
fn is_test_attr(line: &str) -> bool {
    let Some(rest) = line.trim().strip_prefix("#[") else {
        return false;
    };
    let attr = rest.split('(').next().unwrap_or("").trim_end_matches(']');
    attr.rsplit([':', '.']).next() == Some("test")
}

/// The name of the `fn` a line declares, skipping the qualifiers a test function may carry.
fn fn_name(line: &str) -> Option<String> {
    let mut after_fn = false;
    for tok in line.split_whitespace() {
        if after_fn {
            let name: String = tok
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return (!name.is_empty()).then_some(name);
        }
        // `fn` as its own token, so a function called `fun_with` or a line about `fn` in a
        // comment cannot answer. A `fn(` closure neither, since its token is `fn(`.
        if tok == "fn" {
            after_fn = true;
        }
    }
    None
}

/// The `#[test]` functions of a Rust file, each spanning its attributes through its closing brace.
pub fn rust_tests(src: &str) -> Vec<TestFn> {
    let lines: Vec<&str> = src.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_test_attr(lines[i].trim()) {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        let decl = loop {
            if j >= lines.len() {
                break None;
            }
            let t = lines[j].trim();
            if let Some(name) = fn_name(t) {
                break Some((j, name));
            }
            // Attributes, doc comments and blank lines may sit between the attribute and the
            // `fn`. Anything else means the attribute belongs to something that is not a test.
            if !(t.starts_with('#') || t.starts_with("//") || t.is_empty()) {
                break None;
            }
            j += 1;
        };
        let Some((decl_line, name)) = decl else {
            i += 1;
            continue;
        };
        let Some(end) = body_end(&lines, decl_line) else {
            i += 1;
            continue;
        };
        out.push(TestFn {
            name,
            start: start + 1,
            end: end + 1,
        });
        i = end + 1;
    }
    out
}

/// The line the function's braces close on, counting them outside comments, strings and chars.
fn body_end(lines: &[&str], from: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut block = 0usize;
    let mut dq = false;
    let mut sq = false;
    let mut esc = false;
    for (li, line) in lines.iter().enumerate().skip(from) {
        let chars: Vec<char> = line.chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            let next = chars.get(k + 1).copied();
            if block > 0 {
                match (c, next) {
                    ('*', Some('/')) => block -= 1,
                    ('/', Some('*')) => block += 1,
                    _ => {}
                }
                k += if c == '*' && next == Some('/') { 2 } else { 1 };
                continue;
            }
            if esc {
                esc = false;
                k += 1;
                continue;
            }
            if dq || sq {
                match c {
                    '\\' => esc = true,
                    '"' if dq => dq = false,
                    '\'' if sq => sq = false,
                    _ => {}
                }
                k += 1;
                continue;
            }
            if c == '/' && next == Some('/') {
                // The rest of the line is a comment: nothing on it closes a brace.
                break;
            } else if c == '/' && next == Some('*') {
                block = 1;
            } else {
                // `'` opens a char literal, and a lifetime (`&'a str`) half-opens one: the run
                // swallows to the next `'`, which is the same on both sides of a comparison.
                match c {
                    '"' => dq = true,
                    '\'' => sq = true,
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(li);
                        }
                    }
                    _ => {}
                }
            }
            k += 1;
        }
    }
    None
}

/// The call names a shell suite asserts with, each taking the case's name as its first argument.
const SHELL_ASSERTS: [&str; 5] = ["expect", "refuse", "in_order", "refusal", "limit_case"];

/// The cases of a shell suite: the name of every assertion call, spanning its continuations.
pub fn sh_cases(src: &str) -> Vec<TestFn> {
    let lines: Vec<&str> = src.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        let head = t.split_whitespace().next().unwrap_or_default();
        if !SHELL_ASSERTS.contains(&head) {
            i += 1;
            continue;
        }
        let Some(name) = case_name(&t[head.len()..]) else {
            i += 1;
            continue;
        };
        let mut end = i;
        while lines[end].trim_end().ends_with('\\') && end + 1 < lines.len() {
            end += 1;
        }
        out.push(TestFn {
            name,
            start: i + 1,
            end: end + 1,
        });
        i = end + 1;
    }
    out
}

/// The first argument of an assertion call, with its quotes taken off.
fn case_name(rest: &str) -> Option<String> {
    let rest = rest.trim_start();
    let first = rest.chars().next()?;
    if first == '"' || first == '\'' {
        let close = rest[1..].find(first)?;
        return Some(rest[1..1 + close].to_string());
    }
    let word: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '|' && *c != ';')
        .collect();
    (!word.is_empty()).then_some(word)
}

/// The whole span, comments out and whitespace flattened: what decides whether the SAME test
/// still says the same thing. A name is not in it (both sides carry the same one).
fn span_key(path: &str, src: &str, t: &TestFn) -> String {
    if path.ends_with(".rs") {
        flatten(&strip_comments(&text_of(src, t)))
    } else {
        flatten(&text_of(src, t))
    }
}

/// The body alone, and with the case's own name out of it: what a RENAME is looked up by, so the
/// name is the only thing that may have changed.
fn body_key(path: &str, src: &str, t: &TestFn) -> String {
    if path.ends_with(".rs") {
        let text = text_of(src, t);
        let body = match text.find('{') {
            Some(i) => &text[i..],
            None => &text,
        };
        flatten(&strip_comments(body))
    } else {
        let text = text_of(src, t);
        flatten(&text.replacen(&t.name, "", 1))
    }
}

/// Whitespace out of a string, so indentation and line breaks cannot make a match miss.
fn flatten(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Line and block comments out of Rust source, keeping string contents. The same walk
/// [`body_end`] does, so a brace inside a comment cannot move a span here either.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut block = 0usize;
    let mut in_line = false;
    let mut dq = false;
    let mut sq = false;
    let mut esc = false;
    let chars: Vec<char> = src.chars().collect();
    let mut k = 0;
    while k < chars.len() {
        let c = chars[k];
        let next = chars.get(k + 1).copied();
        if in_line {
            if c == '\n' {
                in_line = false;
                out.push('\n');
            }
            k += 1;
            continue;
        }
        if block > 0 {
            match (c, next) {
                ('*', Some('/')) => block -= 1,
                ('/', Some('*')) => block += 1,
                _ => {}
            }
            k += if c == '*' && next == Some('/') { 2 } else { 1 };
            continue;
        }
        if esc {
            esc = false;
            out.push(c);
            k += 1;
            continue;
        }
        if dq || sq {
            out.push(c);
            match c {
                '\\' => esc = true,
                '"' if dq => dq = false,
                '\'' if sq => sq = false,
                _ => {}
            }
            k += 1;
            continue;
        }
        if c == '/' && next == Some('/') {
            in_line = true;
        } else if c == '/' && next == Some('*') {
            block = 1;
        } else if c == '"' {
            dq = true;
            out.push(c);
        } else if c == '\'' {
            sq = true;
            out.push(c);
        } else {
            out.push(c);
        }
        k += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "\
mod tests {
    use super::*;

    #[test]
    fn keeps_the_last_record() {
        let r = Reader::new();
        assert_eq!(r.last(), 3);
    }

    #[tokio::test]
    async fn reads_it_back() {
        // A comment with a } brace in it must not close the test.
        let s = \"a } string\";
        assert!(s.contains('}'));
    }

    #[test]
    #[allow(deprecated)]
    fn other_thing() {}
}
";

    #[test]
    fn rust_tests_find_every_test_and_its_span() {
        let found = rust_tests(SRC);
        let names: Vec<&str> = found.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["keeps_the_last_record", "reads_it_back", "other_thing"]
        );
        // The span runs to the test's own closing brace, not to one in a string or a comment. The
        // numbers are 1-based lines, inclusive at both ends: `start` is the attribute, `end` the brace.
        assert_eq!(found[1].end, 15, "{:?}", found[1]);
        // An attribute stacked under the test's belongs to the same test.
        assert_eq!(found[2].start, 17, "{:?}", found[2]);
    }

    #[test]
    fn an_attribute_named_test_case_is_not_a_test() {
        let src = "#[test_case(1)]\nfn a_case() { assert!(true); }\n";
        assert!(rust_tests(src).is_empty());
    }

    #[test]
    fn a_comment_cannot_move_a_span_or_a_key() {
        let a = "#[test]\nfn t() {\n    // assert_eq!(x, 1);\n    assert_eq!(x, 2);\n}\n";
        let b = "#[test]\nfn t() {\n    assert_eq!(x, 2);\n}\n";
        let ta = &rust_tests(a)[0];
        let tb = &rust_tests(b)[0];
        assert_eq!(span_key("x.rs", a, ta), span_key("x.rs", b, tb));
        assert_eq!(body_key("x.rs", a, ta), body_key("x.rs", b, tb));
    }

    #[test]
    fn a_changed_assertion_is_a_different_key() {
        let a = "#[test]\nfn t() { assert_eq!(x, 1); }\n";
        let b = "#[test]\nfn t() { assert_eq!(x, 2); }\n";
        assert_ne!(
            span_key("x.rs", a, &rust_tests(a)[0]),
            span_key("x.rs", b, &rust_tests(b)[0])
        );
    }

    #[test]
    fn shell_cases_take_their_names_and_repeat_them() {
        let src = "\
expect \"the launcher starts\" \"$out\" \"^harnessd \"
expect \"  ...and the daemon is started\" \"$out\" \"^harnessd \"
  refuse \"a flag after a verb\" \"$out\" \"^harnessd .*--chat\"
refusal \"a removed flag\" 2 \"$out\" \\
    \"no such flag\" \"use --resume\"
";
        let found = sh_cases(src);
        let names: Vec<&str> = found.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "the launcher starts",
                "  ...and the daemon is started",
                "a flag after a verb",
                "a removed flag"
            ]
        );
        // The continuation belongs to the call that asked for it: lines 4 and 5, 1-based inclusive.
        assert_eq!(found[3].end, 5, "{:?}", found[3]);
    }

    /// A case's body key is the call WITHOUT its name: that is what lets a renamed case be found as
    /// the same test. The assertion word stays in the body, because `expect` becoming `refuse` is a
    /// different promise; the name stays in the span key, so the pair reads as a rename rather than
    /// as a test nobody touched.
    #[test]
    fn a_case_key_survives_its_own_name() {
        let old = "expect \"the old name\" \"$out\" \"^harnessd \"\n";
        let new = "expect \"a better name\" \"$out\" \"^harnessd \"\n";
        let a = sh_cases(old);
        let b = sh_cases(new);
        assert_eq!(
            body_key("tests/launcher.sh", old, &a[0]),
            body_key("tests/launcher.sh", new, &b[0]),
            "the name is not in the body key"
        );
        assert_ne!(
            span_key("tests/launcher.sh", old, &a[0]),
            span_key("tests/launcher.sh", new, &b[0]),
            "the name is in the span key"
        );
        let key = body_key("tests/launcher.sh", old, &a[0]);
        assert!(key.contains("^harnessd"), "the promise is in it: {key}");
        assert!(key.contains("expect"), "the assertion word is in it: {key}");
    }
}
