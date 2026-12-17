//! Answering "what key is this?" from the reference: where a dotted path lives, what it does, and
//! whether its value is a credential. One copy of the rule, because the tool, the desk and the
//! redaction all ask it.

use crate::{File, Key, Table, files::ALL, probe};

/// One key the reference has, with the file and table it sits in.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub file: &'static File,
    pub table: &'static Table,
    pub key: &'static Key,
}

/// The descriptive half of an edit's path, when it names one: the table's path and the key.
/// `None` for a key the reference does not have, which a caller refuses by name.
pub fn describe(f: &File, path: &str) -> Option<(&'static Table, &'static Key)> {
    let parts: Vec<&str> = path.split('.').collect();
    for split in 0..=parts.len() {
        let table_path = parts[..split].join(".");
        let leaf = parts[split..].join(".");
        if leaf.is_empty() {
            continue;
        }
        for t in f.tables {
            let names_table = if t.path.is_empty() {
                split == 0
            } else {
                probe::matches(t.path.trim_end_matches("[]"), &table_path)
            };
            if !names_table {
                continue;
            }
            if let Some(k) = t.keys.iter().find(|k| probe::matches(k.key, &leaf)) {
                return Some((t, k));
            }
        }
    }
    None
}

/// Every file that has this key path, in the reference's own order.
///
/// A key the reference lists as `<tool>` or `<name>` accepts any name at all, so asking what
/// `answer_reads` does must not be answered with `permission.json`'s `<tool>`: a key the operator
/// names is found by [`search`], and a path landing on one has told this function nothing.
pub fn hits(path: &str) -> Vec<Hit> {
    let mut out = Vec::new();
    for f in ALL {
        if let Some((table, key)) = describe(f, path)
            && !key.key.starts_with('<')
        {
            out.push(Hit {
                file: f,
                table,
                key,
            });
        }
    }
    out
}

/// One table a key path names or falls under, with the file it lives in.
#[derive(Debug, Clone, Copy)]
pub struct Section {
    pub file: &'static File,
    pub table: &'static Table,
}

/// The section a dotted path names (the deepest table prefix it has) and any wildcard table
/// directly under the path (`skills.when` -> `[skills.when.<name>]`).
pub fn sections(path: &str, only: Option<&'static File>) -> Vec<Section> {
    let files: Vec<&'static File> = match only {
        Some(f) => vec![f],
        None => ALL.to_vec(),
    };
    let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
    let mut out = Vec::new();
    // Deepest prefix first: `queue.gate` names no table, so `queue` is the section.
    for len in (1..=parts.len()).rev() {
        let prefix = parts[..len].join(".");
        let mut here = Vec::new();
        for f in files.iter().copied() {
            for t in f.tables {
                let literal = t.path.trim_end_matches("[]");
                let named = literal == prefix
                    || (literal.contains('<')
                        && !literal.starts_with('<')
                        && table_pattern_matches(literal, &prefix));
                if named && !t.path.is_empty() {
                    here.push(Section { file: f, table: t });
                }
            }
        }
        if !here.is_empty() {
            out.extend(here);
            break;
        }
    }
    // A wildcard table whose base is the path itself: `skills.when` -> `[skills.when.<name>]`.
    let under = format!("{path}.");
    for f in files.iter().copied() {
        for t in f.tables {
            let literal = t.path.trim_end_matches("[]");
            if let Some(rest) = literal.strip_prefix(&under)
                && rest.contains('<')
                && !rest.contains('.')
                && !out
                    .iter()
                    .any(|s| s.table.path == t.path && s.file.name == f.name)
            {
                out.push(Section { file: f, table: t });
            }
        }
    }
    out
}

/// Whether a table path pattern names `path`: one `<x>` segment matches one path segment, not dots.
fn table_pattern_matches(pattern: &str, path: &str) -> bool {
    let p: Vec<&str> = pattern.split('.').collect();
    let k: Vec<&str> = path.split('.').collect();
    p.len() == k.len()
        && p.iter().zip(k.iter()).all(|(pat, seg)| {
            if pat.starts_with('<') && pat.ends_with('>') {
                !seg.is_empty()
            } else {
                pat == seg
            }
        })
}

/// The real keys nearest `path` by edit distance or prefix, across `only` or every file,
/// so an unknown key is answered with what the operator could have written.
pub fn near(path: &str, only: Option<&'static File>, most: usize) -> Vec<Hit> {
    let files: Vec<&'static File> = match only {
        Some(f) => vec![f],
        None => ALL.to_vec(),
    };
    let word = path.to_ascii_lowercase();
    let leaf_word = word.rsplit('.').next().unwrap_or(word.as_str());
    let bound = if leaf_word.chars().count() >= 4 { 2 } else { 1 };
    let word_bound = if word.chars().count() >= 4 { 2 } else { 1 };
    let mut scored: Vec<(usize, Hit)> = Vec::new();
    for f in files.iter().copied() {
        for t in f.tables {
            for k in t.keys {
                if k.key.starts_with('<') {
                    continue;
                }
                let leaf = k.key.to_ascii_lowercase();
                let full = if t.path.is_empty() {
                    k.key.to_ascii_lowercase()
                } else {
                    format!("{}.{}", t.path.to_ascii_lowercase(), leaf)
                };
                let prefix = (full.as_str().starts_with(word.as_str())
                    && word.chars().count() >= 3)
                    || (word.contains('.')
                        && leaf.as_str().starts_with(leaf_word)
                        && leaf_word.chars().count() >= 3);
                let d_leaf = if word.contains('.') {
                    edit_distance(leaf_word, leaf.as_str(), bound)
                } else {
                    edit_distance(word.as_str(), leaf.as_str(), word_bound)
                };
                let d_full = edit_distance(word.as_str(), full.as_str(), word_bound);
                let distance = d_leaf.min(d_full);
                let score = match (distance <= bound, prefix) {
                    (true, _) => distance,
                    (false, true) => bound + 1,
                    (false, false) => continue,
                };
                scored.push((
                    score,
                    Hit {
                        file: f,
                        table: t,
                        key: k,
                    },
                ));
            }
        }
    }
    scored.sort_by_key(|(score, _)| *score);
    let mut out: Vec<Hit> = Vec::new();
    for (_, hit) in scored {
        if out.iter().any(|h| {
            h.file.name == hit.file.name
                && h.key.key == hit.key.key
                && h.table.path == hit.table.path
        }) {
            continue;
        }
        out.push(hit);
        if out.len() == most {
            break;
        }
    }
    out
}

/// Levenshtein distance, given up to `bound` edits: a row already over the bound returns early.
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

/// The key files whose tables match a word, so `explain {key: "answer_reads"}` finds
/// `shadow.answer_reads` from the leaf alone.
pub fn search(word: &str) -> Vec<Hit> {
    let mut out = Vec::new();
    let want = word.to_ascii_lowercase();
    for f in ALL {
        for t in f.tables {
            for key in t.keys {
                if key.key.eq_ignore_ascii_case(&want) || key.key.contains(&want) {
                    out.push(Hit {
                        file: f,
                        table: t,
                        key,
                    });
                }
            }
        }
    }
    out
}

/// Whether a value under this key name is a credential: an API key, a token, a password.
///
/// A key that NAMES one of those is not one - `key_env` is a variable's name and `token_path` a
/// path - which is why the match is the whole leaf or a `_`-suffixed one, never `contains`.
pub fn is_credential(leaf: &str) -> bool {
    const WORDS: &[&str] = &[
        "key",
        "apikey",
        "token",
        "secret",
        "password",
        "passwd",
        "authorization",
        "cookie",
        "bearer",
        "credential",
        "credentials",
    ];
    let leaf = leaf.to_ascii_lowercase();
    WORDS
        .iter()
        .any(|w| leaf == *w || leaf.ends_with(&format!("_{w}")) || leaf.ends_with(&format!("-{w}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path the brief's own example uses resolves, and so does a leaf found by search.
    #[test]
    fn a_dotted_path_resolves_to_its_key() {
        let f = crate::find("providers.toml").unwrap();
        let (t, k) = describe(f, "shadow.answer_reads").unwrap();
        assert_eq!(t.path, "shadow");
        assert_eq!(k.key, "answer_reads");
        assert!(k.meaning.contains("permission job"), "{}", k.meaning);
        // A preset table is a name the operator chose, and a top-level key has no dot at all.
        assert!(describe(f, "deepseek.key").is_some());
        assert!(describe(crate::find("leticode.toml").unwrap(), "main_model").is_some());
        assert!(describe(f, "shadow.no_such_key").is_none());
        let hits = search("answer_reads");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].file.name, "providers.toml");
    }

    /// The predicate separates a value from the NAME of one.
    #[test]
    fn a_credential_is_a_value_not_a_name() {
        for k in [
            "key",
            "api_key",
            "gh-token",
            "password",
            "Authorization",
            "secret",
        ] {
            assert!(is_credential(k), "{k}");
        }
        for k in [
            "key_env",
            "token_path",
            "secrets",
            "keys",
            "keywords",
            "monkey",
        ] {
            assert!(!is_credential(k), "{k}");
        }
    }

    /// A dotted path that names no leaf still finds its section, and a typo finds the real key.
    #[test]
    fn a_section_and_a_near_miss_answer_an_unknown_key() {
        let leticode = crate::find("leticode.toml").unwrap();
        let found = sections("skills.when", Some(leticode));
        assert!(found.iter().any(|s| s.table.path == "skills"), "{found:?}");
        assert!(
            found.iter().any(|s| s.table.path == "skills.when.<name>"),
            "{found:?}"
        );
        let found = sections("queue.reviewer", None);
        assert!(
            found.iter().all(|s| s.table.path != "<preset>"),
            "{found:?}"
        );
        assert!(found.iter().any(|s| s.table.path == "queue"), "{found:?}");
        let typo = near("queue.reviewer", Some(leticode), 3);
        assert_eq!(typo[0].key.key, "reviewers", "{typo:?}");
        let prefix = near("queue.gate_poll", Some(leticode), 3);
        assert_eq!(prefix[0].key.key, "gate_poll_seconds", "{prefix:?}");
    }
}
