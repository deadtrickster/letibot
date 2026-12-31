//! A seat job's log: where the bridge wrote it (`crates/bridge/src/seat_jobs.rs`), the guard that
//! says a stored path is one, and the window a reader sees. One rule, read by the head-api and by
//! the daemon's wire read, so the two surfaces cannot disagree about which file a job names or
//! what a window of it is (`docs/seat-job-output.md`).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// A window onto a log file, as the window a pane draws. `produced` is the file's whole length, so
/// a pane's `of N` is the file and not the window.
pub struct FileWindow {
    pub from: u64,
    pub to: u64,
    pub produced: u64,
    pub text: String,
}

/// The tail of a file: `offset == 0` is the last `limit` bytes, any other offset a forward window
/// from there, clamped to the file rather than refused. Bytes, lossily decoded, because a log is
/// not text. `None` when the file cannot be read - not there yet, or gone - which the caller says
/// rather than reporting an empty log.
pub fn tail_file(path: &str, offset: u64, limit: usize) -> Option<FileWindow> {
    let mut f = std::fs::File::open(path).ok()?;
    let produced = f.metadata().ok()?.len();
    let limit = limit as u64;
    let from = if offset == 0 {
        produced.saturating_sub(limit)
    } else {
        offset.min(produced)
    };
    let end = if offset == 0 {
        produced
    } else {
        produced.min(from.saturating_add(limit))
    };
    f.seek(SeekFrom::Start(from)).ok()?;
    // Read what is actually there, not the length the metadata promised: a running job
    // appends while this runs, and a file that grew between the two must not fail the read.
    let mut buf = Vec::new();
    f.take(end.saturating_sub(from))
        .read_to_end(&mut buf)
        .ok()?;
    Some(FileWindow {
        from,
        to: from + buf.len() as u64,
        produced,
        text: String::from_utf8_lossy(&buf).into_owned(),
    })
}

/// The captured bytes, as lines a person can read, and a progress bar is one line: `\r` returns to
/// column 0 and what follows OVERWRITES it, so the line is each segment written over the last. The split
/// is the daemon's, so two heads cannot disagree about where a line ends.
pub fn progress_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| {
            if !line.contains('\r') {
                return line.trim_end_matches('\r').to_string();
            }
            // Written over the current row, segment by segment, from column 0.
            let mut row: Vec<char> = Vec::new();
            for (i, seg) in line.split('\r').enumerate() {
                let chars: Vec<char> = seg.chars().collect();
                if i == 0 {
                    row = chars;
                    continue;
                }
                for (k, c) in chars.into_iter().enumerate() {
                    match row.get_mut(k) {
                        Some(slot) => *slot = c,
                        None => row.push(c),
                    }
                }
            }
            row.into_iter().collect()
        })
        .collect()
}

/// A seat job's log file, if `stored` is a path the seat's jobs write to: inside the seat-jobs
/// rundir - `<rundir>/<12 hex>.seat-jobs-<seat>/<handle>.log` - and named for the job itself. The
/// store's own path is what is read, after this check, and nothing else: an absolute path the row
/// carries is never followed out of the directory the bridge writes its logs in.
pub fn seat_job_log(handle: &str, stored: &str) -> Result<PathBuf, String> {
    seat_job_log_under(&crate::lifecycle::rundir(), handle, stored)
}

/// [`seat_job_log`] against the rundir handed in: the one rule, with the box's runtime directory
/// as an argument rather than resolved here, so a test states its own directory and a unit test
/// cannot touch the live one by accident - the mistake that cost cc@dead a seat's job logs.
pub fn seat_job_log_under(rundir: &Path, handle: &str, stored: &str) -> Result<PathBuf, String> {
    let checkout = |why: &str| format!("the job's log `{stored}` is not this seat's own: {why}");
    if !is_handle(handle) {
        return Err(checkout("not a job handle"));
    }
    let file = format!("{handle}.log");
    let path = Path::new(stored);
    if !path.is_absolute() {
        return Err(checkout("not an absolute path"));
    }
    // Components read one by one: a `..` anywhere is refused before anything is joined.
    let parts: Vec<&std::ffi::OsStr> = path.components().map(|c| c.as_os_str()).collect();
    if parts.iter().any(|p| *p == ".." || *p == ".") {
        return Err(checkout("a path may not walk"));
    }
    let Some(dir) = parts
        .get(parts.len().saturating_sub(2))
        .and_then(|d| d.to_str())
    else {
        return Err(checkout("no directory"));
    };
    let rundir = rundir.to_path_buf();
    let want = rundir.join(dir).join(&file);
    if path != want {
        return Err(checkout(
            "it is not the seat-jobs directory under the runtime dir",
        ));
    }
    let Some((key, seat)) = dir.split_once(".seat-jobs-") else {
        return Err(checkout("not a seat-jobs directory"));
    };
    let keyed = key.len() == 12
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !keyed || seat.is_empty() || seat.contains('/') {
        return Err(checkout("not a seat-jobs directory"));
    }
    // A symlink out of the directory is not the log the seat wrote: the parent must still be the
    // one this rundir holds when hard links are resolved, and the file must be a regular file.
    let parent = rundir.join(dir);
    if let (Ok(real), Ok(rundir)) = (
        std::fs::canonicalize(&parent),
        std::fs::canonicalize(&rundir),
    ) && real != rundir.join(dir)
    {
        return Err(checkout("the directory resolves elsewhere"));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&want)
        && !meta.file_type().is_file()
    {
        return Err(checkout("not a regular file"));
    }
    Ok(want)
}

/// `j` and digits: the handle `JobId::next` mints, and the only name a seat's log file may carry.
fn is_handle(handle: &str) -> bool {
    handle
        .strip_prefix('j')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "letibot-seat-log-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        dir
    }

    /// The window arithmetic: `0` is the tail, any other offset walks forward, and a file that grew
    /// between the stat and the read answers with what it actually read.
    #[test]
    fn a_file_window_is_the_tail_and_then_a_forward_page() {
        let dir = scratch("window");
        let path = dir.join("j1.log");
        std::fs::write(&path, "0123456789").unwrap();
        let p = path.to_string_lossy().into_owned();
        let w = tail_file(&p, 0, 4).expect("a window");
        assert_eq!((w.from, w.to, w.produced), (6, 10, 10));
        assert_eq!(w.text, "6789");
        let w = tail_file(&p, 2, 4).expect("a window");
        assert_eq!((w.from, w.to), (2, 6));
        assert_eq!(w.text, "2345");
        assert!(tail_file(&dir.join("nope.log").to_string_lossy(), 0, 10).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `\r` progress bar is one row: each segment is written over the last from column 0.
    #[test]
    fn a_progress_bar_is_one_row() {
        assert_eq!(progress_lines("  2%\r 23%\r100%"), vec!["100%"]);
        assert_eq!(progress_lines("abcdefgh\rXY"), vec!["XYcdefgh"]);
        assert_eq!(progress_lines("a\nb\rc\nd\r"), vec!["a", "c", "d"]);
    }

    /// The stored path names the seat's own log or it is refused: another directory, another file
    /// name, a walk out of the rundir, a symlink, a handle that is not one. Under a scratch rundir
    /// of this test's own - never `lifecycle::rundir()`, which is the box's live one: reading that
    /// one here once deleted cc@dead's seat-job logs.
    #[test]
    fn a_log_is_the_seats_own_file_and_nothing_else() {
        let rundir = scratch("guard");
        let dir = rundir.join("3284fc7bf629.seat-jobs-cc-dead");
        std::fs::create_dir_all(&dir).expect("a seat-jobs dir under the test's own rundir");
        let log = dir.join("j23.log");
        std::fs::write(&log, "out").unwrap();
        let stored = log.to_string_lossy().into_owned();
        assert_eq!(
            seat_job_log_under(&rundir, "j23", &stored).ok(),
            Some(log.clone())
        );

        // Another file name in the seat's own directory is not this job's log.
        let other = dir.join("j24.log");
        std::fs::write(&other, "x").unwrap();
        assert!(
            seat_job_log_under(&rundir, "j23", &other.to_string_lossy()).is_err(),
            "the file is named for the handle"
        );
        // A path outside the rundir, a walk, a not-seat-jobs directory, a bad handle.
        assert!(seat_job_log_under(&rundir, "j23", "/etc/passwd").is_err());
        assert!(
            seat_job_log_under(
                &rundir,
                "j23",
                &format!("{}/../{}/j23.log", rundir.display(), "x")
            )
            .is_err()
        );
        let plain = rundir.join("not-seat-jobs");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("j23.log"), "x").unwrap();
        assert!(
            seat_job_log_under(&rundir, "j23", &plain.join("j23.log").to_string_lossy()).is_err(),
            "a directory that is not a seat-jobs one"
        );
        assert!(
            seat_job_log_under(&rundir, "../j23", &stored).is_err(),
            "a handle is jN"
        );
        assert!(
            seat_job_log_under(&rundir, "j23", &format!("{}/j23.log", dir.display())).is_ok(),
            "the seat's own file"
        );
        // A symlink to somewhere else is not the log the seat wrote.
        let linked = dir.join("j25.log");
        let _ = std::fs::remove_file(&linked);
        std::os::unix::fs::symlink("/etc/hosts", &linked).unwrap();
        assert!(seat_job_log_under(&rundir, "j25", &linked.to_string_lossy()).is_err());
        // A file that is not there yet is not a refusal: the path is the seat's, the read is empty.
        let absent = dir.join("j26.log");
        assert_eq!(
            seat_job_log_under(&rundir, "j26", &absent.to_string_lossy()).ok(),
            Some(absent)
        );
        let _ = std::fs::remove_dir_all(&rundir);
    }
}
