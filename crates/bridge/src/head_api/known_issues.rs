//! Known-issue pointers: a refusal whose code a TODO row explains says which row.
//!
//! The operator keeps `known-issues.toml` in the letibot config dir:
//!
//! ```toml
//! [[issue]]
//! code = "no_daemon"
//! row = "R716"
//! title = "old daemons refuse providers.toml with new keys"
//! url = "https://example/R716"   # optional
//! ```
//!
//! Every coded head-api error then carries `"known_issue": {"row","title","url"?}` inside
//! `error`. The key is additive; a client that does not know it reads the error as before.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};

pub const FILE_NAME: &str = "known-issues.toml";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownIssue {
    pub code: String,
    pub row: String,
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
}

impl KnownIssue {
    /// The row as ONE line of prose, for the reader that reads a sentence and not a JSON body: a
    /// tool refusal. The url rides the same line, because a refusal is one block of text.
    pub fn line(&self) -> String {
        match self.url.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => format!("known issue {}: {} ({url})", self.row, self.title),
            None => format!("known issue {}: {}", self.row, self.title),
        }
    }
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    issue: Vec<KnownIssue>,
}

/// The rows, re-read whenever the file's mtime moves, so an edit needs no restart.
pub struct Book {
    path: Option<PathBuf>,
    cache: Mutex<(Option<SystemTime>, Vec<KnownIssue>)>,
}

impl Book {
    pub fn at(path: Option<PathBuf>) -> Book {
        Book {
            path,
            cache: Mutex::new((None, Vec::new())),
        }
    }

    pub fn lookup(&self, code: &str) -> Option<KnownIssue> {
        let path = self.path.as_deref()?;
        let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if stamp != cache.0 {
            *cache = (stamp, stamp.map(|_| read(path)).unwrap_or_default());
        }
        cache.1.iter().find(|i| i.code == code).cloned()
    }
}

/// An unreadable or unparsable file is no rows and one stderr line per change of the file.
fn read(path: &Path) -> Vec<KnownIssue> {
    let parsed = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|t| toml::from_str::<File>(&t).map_err(|e| e.to_string()));
    match parsed {
        Ok(f) => f
            .issue
            .into_iter()
            .filter(|i| !i.code.is_empty() && !i.row.is_empty())
            .collect(),
        Err(why) => {
            eprintln!(
                "letibot-mcp head-api: {} is not read, so no refusal names a known issue: {why}",
                path.display()
            );
            Vec::new()
        }
    }
}

/// `$XDG_CONFIG_HOME/letibot/known-issues.toml`, else `~/.config/letibot/known-issues.toml`.
pub fn default_path() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join(FILE_NAME))
}

fn global() -> &'static Book {
    static BOOK: OnceLock<Book> = OnceLock::new();
    BOOK.get_or_init(|| Book::at(default_path()))
}

/// Add `known_issue` to an error object whose `code` a row names.
pub fn annotate_with(book: &Book, error: &mut Value) {
    let Some(code) = error.get("code").and_then(Value::as_str) else {
        return;
    };
    let Some(issue) = book.lookup(code) else {
        return;
    };
    let mut v = json!({ "row": issue.row, "title": issue.title });
    if let Some(url) = issue.url.filter(|u| !u.is_empty()) {
        v["url"] = json!(url);
    }
    error["known_issue"] = v;
}

pub fn annotate(error: &mut Value) {
    annotate_with(global(), error);
}

/// The line `book`'s file names for `code`, or `None` when no row carries that code exactly. The
/// same mtime reload [`annotate`] reads by.
pub fn line_with(book: &Book, code: &str) -> Option<String> {
    book.lookup(code).map(|i| i.line())
}

/// [`line_with`] against this process's file.
pub fn line(code: &str) -> Option<String> {
    line_with(global(), code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "known-issues-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_named_code_gains_the_row_and_others_do_not() {
        let d = dir();
        let p = d.join(FILE_NAME);
        std::fs::write(
            &p,
            "[[issue]]\ncode = \"no_daemon\"\nrow = \"R716\"\ntitle = \"old daemons\"\n\
             url = \"https://x/R716\"\n[[issue]]\ncode = \"bad_status\"\nrow = \"R1\"\ntitle = \"t\"\n",
        )
        .unwrap();
        let book = Book::at(Some(p));
        let mut e = json!({"code": "no_daemon", "message": "m"});
        annotate_with(&book, &mut e);
        assert_eq!(
            e["known_issue"],
            json!({"row": "R716", "title": "old daemons", "url": "https://x/R716"})
        );
        let mut e = json!({"code": "bad_status", "message": "m"});
        annotate_with(&book, &mut e);
        assert_eq!(e["known_issue"], json!({"row": "R1", "title": "t"}));
        let mut e = json!({"code": "other", "message": "m"});
        annotate_with(&book, &mut e);
        assert!(e.get("known_issue").is_none());
        let mut e = json!({"message": "no code"});
        annotate_with(&book, &mut e);
        assert!(e.get("known_issue").is_none());
        // The prose shape a seat reads: the same rows, the same exact match, one line.
        assert_eq!(
            line_with(&book, "no_daemon").as_deref(),
            Some("known issue R716: old daemons (https://x/R716)")
        );
        assert_eq!(
            line_with(&book, "bad_status").as_deref(),
            Some("known issue R1: t")
        );
        assert_eq!(line_with(&book, "other"), None);
    }

    #[test]
    fn missing_or_broken_files_name_nothing_and_an_edit_is_seen() {
        let d = dir();
        let p = d.join(FILE_NAME);
        let book = Book::at(Some(p.clone()));
        assert!(book.lookup("no_daemon").is_none());
        std::fs::write(&p, "[[issue]\nbroken").unwrap();
        assert!(book.lookup("no_daemon").is_none());
        // A new mtime, so the edit is read rather than the cached failure kept.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            &p,
            "[[issue]]\ncode = \"no_daemon\"\nrow = \"R2\"\ntitle = \"t\"\n",
        )
        .unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(book.lookup("no_daemon").unwrap().row, "R2");
        assert!(Book::at(None).lookup("no_daemon").is_none());
    }
}
