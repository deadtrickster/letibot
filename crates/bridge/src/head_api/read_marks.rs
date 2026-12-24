//! Room read marks kept by the server, per token label, so every device of one account counts
//! unread from the same place. A mark is the newest `seq` that reader has seen, by room id or by
//! a chat's own key (`dm:<peer>`); it only moves forward.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Value, json};

/// The most keys one label keeps: a mark per room and per dm peer, never an unbounded file.
pub const MAX_MARKS: usize = 2000;
/// The longest key kept. A room id is short; anything longer is not a mark.
pub const MAX_KEY: usize = 300;

type Book = BTreeMap<String, BTreeMap<String, u64>>;

pub struct Marks {
    /// Where the book is written; `None` keeps it in memory only.
    path: Option<PathBuf>,
    book: Mutex<Option<Book>>,
}

impl Marks {
    pub fn in_memory() -> Marks {
        Marks {
            path: None,
            book: Mutex::new(None),
        }
    }

    pub fn at(path: PathBuf) -> Marks {
        Marks {
            path: Some(path),
            book: Mutex::new(None),
        }
    }

    fn load(&self) -> Book {
        let Some(path) = &self.path else {
            return Book::new();
        };
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// One label's marks.
    pub fn get(&self, label: &str) -> BTreeMap<String, u64> {
        let mut guard = self.book.lock().unwrap_or_else(|e| e.into_inner());
        let book = guard.get_or_insert_with(|| self.load());
        book.get(label).cloned().unwrap_or_default()
    }

    /// Move `label`'s marks forward to `given` where it is ahead, and answer them all. A key that
    /// is empty, too long or holds a control byte is skipped; past [`MAX_MARKS`] new keys are dropped.
    pub fn advance(
        &self,
        label: &str,
        given: &BTreeMap<String, u64>,
    ) -> Result<BTreeMap<String, u64>, String> {
        let mut guard = self.book.lock().unwrap_or_else(|e| e.into_inner());
        let book = guard.get_or_insert_with(|| self.load());
        let mine = book.entry(label.to_string()).or_default();
        let mut moved = false;
        for (key, seq) in given {
            let key = key.trim();
            if key.is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) {
                continue;
            }
            let room = match mine.get(key) {
                Some(have) => *have < *seq,
                None => mine.len() < MAX_MARKS,
            };
            if room {
                mine.insert(key.to_string(), *seq);
                moved = true;
            }
        }
        let answer = mine.clone();
        if moved {
            self.save(book)?;
        }
        Ok(answer)
    }

    /// Written whole through a temporary file, so a crash leaves the old book or the new one.
    fn save(&self, book: &Book) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(book).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The body of `POST /v1/rooms/read`: `{"marks":{"<key>":<seq>,…}}`. A value that is not a whole
/// number is skipped, like a `read=` pair that does not parse.
pub fn marks_of_body(body: &Value) -> Result<BTreeMap<String, u64>, String> {
    let Some(map) = body.get("marks").and_then(Value::as_object) else {
        return Err("`marks` must be an object of key to seq".into());
    };
    Ok(map
        .iter()
        .filter_map(|(k, v)| v.as_u64().map(|seq| (k.clone(), seq)))
        .collect())
}

pub fn marks_json(marks: &BTreeMap<String, u64>) -> Value {
    json!({ "marks": marks })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn a_mark_only_moves_forward_and_each_label_keeps_its_own() {
        let marks = Marks::in_memory();
        marks
            .advance("a", &of(&[("host", 10), ("dm:x@b", 3)]))
            .unwrap();
        let after = marks
            .advance("a", &of(&[("host", 4), ("dm:x@b", 9)]))
            .unwrap();
        assert_eq!(after, of(&[("dm:x@b", 9), ("host", 10)]));
        assert!(marks.get("b").is_empty());
    }

    #[test]
    fn a_bad_key_is_skipped() {
        let marks = Marks::in_memory();
        let long = "x".repeat(MAX_KEY + 1);
        let after = marks
            .advance(
                "a",
                &of(&[("", 1), (" ", 2), ("a\nb", 3), (&long, 4), ("ok", 5)]),
            )
            .unwrap();
        assert_eq!(after, of(&[("ok", 5)]));
    }

    #[test]
    fn the_book_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("head-api-marks-{}", std::process::id()));
        let path = dir.join("marks.json");
        Marks::at(path.clone())
            .advance("a", &of(&[("project/k", 7)]))
            .unwrap();
        assert_eq!(Marks::at(path).get("a"), of(&[("project/k", 7)]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_body_needs_marks_and_skips_what_is_not_a_seq() {
        let body = json!({"marks": {"host": 4, "dm:": "x", "p/k": -1}});
        assert_eq!(marks_of_body(&body).unwrap(), of(&[("host", 4)]));
        assert!(marks_of_body(&json!({})).is_err());
    }
}
