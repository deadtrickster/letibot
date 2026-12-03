//! What a file was the last time something was made from it: its mtime and size, so a reader that
//! follows a config the operator edits under a running daemon asks one `stat` between two reads.
//! The ssh shim follows `hosts.toml` this way (`sudo`), the settings rows `providers.toml`.

use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

/// A file's mtime and size: enough to tell an edit from no edit, and one `stat` to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    at: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    /// A missing file is no mtime and no bytes: still a state a later file differs from.
    pub(crate) fn of(file: &Path) -> Stamp {
        std::fs::metadata(file).map_or(Stamp { at: None, len: 0 }, |m| Stamp {
            at: m.modified().ok(),
            len: m.len(),
        })
    }
}

/// What a check of a followed file found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Followed {
    /// The file is what the thing was last made from: nothing was read.
    Unchanged,
    /// It moved, and the thing was made again from it.
    Written,
    /// It moved and was refused: the thing keeps what the last good file gave it, and the file is
    /// not read again until it moves.
    Refused(String),
}

/// The one shape of following a file: `stat` against `seen`, and nothing else unless it moved. A
/// refusal (`read`'s `Err`) advances `seen` - said once per edit; a failed `make` leaves it, so the
/// next check asks again. Never locked across `read` or `make`: what is made may touch the cell.
pub(crate) fn follow<T>(
    seen: &Mutex<Option<Stamp>>,
    file: &Path,
    read: impl FnOnce() -> Result<T, String>,
    make: impl FnOnce(T) -> Result<(), String>,
) -> Result<Followed, String> {
    let now = Stamp::of(file);
    if *seen.lock().unwrap_or_else(|e| e.into_inner()) == Some(now) {
        return Ok(Followed::Unchanged);
    }
    let what = match read() {
        Ok(what) => what,
        Err(why) => {
            *seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
            return Ok(Followed::Refused(why));
        }
    };
    make(what)?;
    *seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    Ok(Followed::Written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    fn set_modified(file: &Path, at: SystemTime) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(at))
            .unwrap();
    }

    /// Nothing is made again until the file moves - neither closure even runs - a refusal is not
    /// read again until it moves, and a make the disk refuses is asked again at the next check.
    #[test]
    fn nothing_is_made_again_until_the_file_moves() {
        let dir = std::env::temp_dir().join(format!("file-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch directory");
        let file = dir.join("file");
        std::fs::write(&file, "one").unwrap();
        let read = Cell::new(0);
        let made = Cell::new(0);
        let seen = Mutex::new(None);
        let check = |seen: &Mutex<Option<Stamp>>| {
            follow(
                seen,
                &file,
                || {
                    read.set(read.get() + 1);
                    Ok(())
                },
                |_| {
                    made.set(made.get() + 1);
                    Ok(())
                },
            )
        };

        assert_eq!(check(&seen), Ok(Followed::Written));
        assert_eq!((read.get(), made.get()), (1, 1));
        assert_eq!(check(&seen), Ok(Followed::Unchanged));
        assert_eq!(
            (read.get(), made.get()),
            (1, 1),
            "an unmoved file is neither read nor made"
        );

        // Same size, new mtime: the stamp is both, or this edit would be invisible.
        let later = std::fs::metadata(&file).unwrap().modified().unwrap() + Duration::from_secs(2);
        set_modified(&file, later);
        assert_eq!(check(&seen), Ok(Followed::Written));
        assert_eq!((read.get(), made.get()), (2, 2));

        // A refusal: read once, made from never, and not read again until it moves.
        set_modified(&file, later + Duration::from_secs(2));
        assert_eq!(
            follow(
                &seen,
                &file,
                || Err("broken".to_string()),
                |_: ()| panic!("made from a refused file")
            ),
            Ok(Followed::Refused("broken".into()))
        );
        assert_eq!(
            follow(
                &seen,
                &file,
                || panic!("a refused file is read again"),
                |_: ()| panic!()
            ),
            Ok(Followed::Unchanged)
        );

        // A make the disk refuses leaves the stamp alone: the next check reads and asks again.
        std::fs::write(&file, "three").unwrap();
        assert_eq!(
            follow(&seen, &file, || Ok(()), |_| Err("disk".into())),
            Err("disk".into())
        );
        assert_eq!(
            follow(&seen, &file, || Ok(()), |_| Ok(())),
            Ok(Followed::Written)
        );
        assert_eq!(
            follow(&seen, &file, || Ok(()), |_| Ok(())),
            Ok(Followed::Unchanged)
        );

        // A missing file is a state: removing it is a move, and it reads as whatever `read` says.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            follow(&seen, &file, || Ok(()), |_| Ok(())),
            Ok(Followed::Written)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
