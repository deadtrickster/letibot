//! Every `title@box` this server has listed a session under. A chat stores the model id it was
//! given and keeps sending it, so a `/rename` must not orphan the chat: a name no session holds
//! now resolves to the session that last held it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// The most names kept; the oldest seen go first.
pub const MAX_NAMES: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    session: String,
    ms: u64,
}

type Book = BTreeMap<String, Seen>;

pub struct Names {
    /// `None` keeps the book in memory only.
    path: Option<PathBuf>,
    book: Mutex<Option<Book>>,
}

impl Names {
    pub fn in_memory() -> Names {
        Names {
            path: None,
            book: Mutex::new(None),
        }
    }

    pub fn at(path: PathBuf) -> Names {
        Names {
            path: Some(path),
            book: Mutex::new(None),
        }
    }

    fn load(&self) -> Book {
        self.path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Record `(name, session)` pairs; written only when a name is new or changed hands.
    pub fn saw<'a>(&self, pairs: impl IntoIterator<Item = (&'a str, &'a str)>, now_ms: u64) {
        let mut guard = self.book.lock().unwrap_or_else(|e| e.into_inner());
        let book = guard.get_or_insert_with(|| self.load());
        let mut moved = false;
        for (name, session) in pairs {
            if name.is_empty() || session.is_empty() || name == session {
                continue;
            }
            if book.get(name).is_some_and(|s| s.session == session) {
                continue;
            }
            book.insert(
                name.to_string(),
                Seen {
                    session: session.to_string(),
                    ms: now_ms,
                },
            );
            moved = true;
        }
        if !moved {
            return;
        }
        while book.len() > MAX_NAMES {
            let Some(oldest) = book
                .iter()
                .min_by_key(|(_, s)| s.ms)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            book.remove(&oldest);
        }
        self.save(book);
    }

    /// The session that last held `name`.
    pub fn session_of(&self, name: &str) -> Option<String> {
        let mut guard = self.book.lock().unwrap_or_else(|e| e.into_inner());
        let book = guard.get_or_insert_with(|| self.load());
        book.get(name).map(|s| s.session.clone())
    }

    /// Whole through a temporary file. A failed write keeps the book in memory: names still
    /// resolve until a restart.
    fn save(&self, book: &Book) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec(book)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_resolves_to_its_last_holder_and_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("head-api-names-{}", std::process::id()));
        let path = dir.join("names.json");
        let names = Names::at(path.clone());
        names.saw([("alpha@b", "s-1")], 1);
        names.saw([("alpha@b", "s-2")], 2);
        assert_eq!(names.session_of("alpha@b").as_deref(), Some("s-2"));
        assert_eq!(
            Names::at(path).session_of("alpha@b").as_deref(),
            Some("s-2")
        );
        assert_eq!(names.session_of("beta@b"), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_book_is_bounded_and_drops_the_oldest() {
        let names = Names::in_memory();
        for i in 0..MAX_NAMES + 3 {
            names.saw([(format!("n{i}@b").as_str(), "s")], i as u64);
        }
        assert_eq!(names.session_of("n0@b"), None);
        assert!(names.session_of(&format!("n{}@b", MAX_NAMES + 2)).is_some());
    }
}
