//! The seat's half of a known-issue pointer: a tool refusal whose code the operator's file names
//! says which row, as one more line at the end of the sentence the model reads.
//!
//! The file and its reload are [`crate::head_api::known_issues`]'s; nothing is read here. The
//! head-api half puts `known_issue` in the JSON body of the same error and a seat reads prose, so
//! the two halves are one row in the two shapes its readers take.
//!
//! A refusal names its code where it is FORMED, because the code is a fact only the site has: a
//! row is written for one refusal, and pointing a seat at a row by resemblance to a sentence would
//! send it to the wrong one. The codes this bridge answers with are listed in
//! `docs/protocol/errors.md`; the room's tools use the room's own refusal tag, the same word
//! head-api passes through.

use crate::head_api::known_issues;

/// `said`, with `known issue R716: title` on a line of its own when this process's file names
/// `code`. A refusal nobody listed is said exactly as it was: the line is the exception, and the
/// file is usually empty.
pub fn append(code: &str, said: String) -> String {
    match known_issues::line(code) {
        Some(line) => with_line(said, &line),
        None => said,
    }
}

/// One refusal and the row's line, the line last. It goes at the END and never inside the
/// sentence, because the refusal's own words are what a reader matches on.
fn with_line(said: String, line: &str) -> String {
    format!("{said}\n{line}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::head_api::known_issues::{Book, FILE_NAME};
    use std::path::{Path, PathBuf};

    /// The rows a test names, in a file of its own. `seq` decides the mtime, so an edit is seen
    /// by the reload and not by two writes landing inside one clock tick.
    fn book(config: &Path, seq: u64, body: &str) -> Book {
        std::fs::create_dir_all(config).unwrap();
        let at: PathBuf = config.join(FILE_NAME);
        std::fs::write(&at, body).unwrap();
        let f = std::fs::File::options().write(true).open(&at).unwrap();
        f.set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + seq * 60),
        )
        .unwrap();
        Book::at(Some(at))
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "known-issue-append-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// What a refusal the file names gains, and what one it does not gain nothing of.
    #[test]
    fn a_listed_code_answers_with_one_line_and_an_unlisted_code_with_none() {
        let d = dir("exact");
        let book = book(
            &d,
            1,
            "[[issue]]\ncode = \"no_session\"\nrow = \"R716\"\ntitle = \
             \"holds are re-derived only by leticode_list\"\nurl = \"https://x/R716\"\n",
        );
        let said = "no session `s-x` is held by this bridge";
        assert_eq!(
            known_issues::line_with(&book, "no_session").as_deref(),
            Some(
                "known issue R716: holds are re-derived only by leticode_list \
                 (https://x/R716)"
            )
        );
        assert_eq!(
            with_line(
                said.to_string(),
                &known_issues::line_with(&book, "no_session").unwrap()
            ),
            "no session `s-x` is held by this bridge\nknown issue R716: holds are re-derived only \
             by leticode_list (https://x/R716)"
        );
        // A code the file does not carry is no line at all - and neither is a PART of one:
        // `session` is not `no_session`, and `no_session_x` is not `no_session`. `append` answers
        // such a refusal with its own sentence and nothing added, which
        // tests/known_issue_pointers.rs drives over the wire.
        assert_eq!(known_issues::line_with(&book, "no_store"), None);
        assert_eq!(known_issues::line_with(&book, "session"), None);
        assert_eq!(known_issues::line_with(&book, "no_session_x"), None);
    }

    /// The reload the bridge lives by: the next refusal reads the edited file, with no restart.
    #[test]
    fn an_edit_to_the_file_reaches_the_next_refusal() {
        let d = dir("edit");
        let p = d.join(FILE_NAME);
        let book = book(
            &d,
            1,
            "[[issue]]\ncode = \"no_store\"\nrow = \"R1\"\ntitle = \"first\"\n",
        );
        assert_eq!(
            known_issues::line_with(&book, "no_store").as_deref(),
            Some("known issue R1: first")
        );
        // The same rows with a new title, then the row struck out entirely.
        std::fs::write(
            &p,
            "[[issue]]\ncode = \"no_store\"\nrow = \"R2\"\ntitle = \"second\"\n",
        )
        .unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + 120))
            .unwrap();
        assert_eq!(
            known_issues::line_with(&book, "no_store").as_deref(),
            Some("known issue R2: second")
        );
        std::fs::write(&p, "").unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + 180))
            .unwrap();
        assert_eq!(known_issues::line_with(&book, "no_store"), None);
    }
}
