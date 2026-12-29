//! Creating a config file, or a copy of one, private from its first byte.
//!
//! `std::fs::write` creates at 0666 minus the umask, so a config file letibot writes lands 0664
//! under the usual umask: readable by every other account on the box, and writable too. Chmodding
//! afterwards closes that window but not the time before it - between the create and the chmod the
//! bytes are already there for anybody to read, and a rename that fails leaves the loose file
//! behind with them in it. These calls hand the mode to `open`, so there is no such moment.
//!
//! The rule they exist for: a copy of a config file is created 0600, its directory 0700, and the
//! mode is never applied after the bytes are.

use std::io::{self, Write};
use std::path::Path;

/// The mode a config file, or a copy of one, is created with: its owner reads and writes it and
/// nobody else does.
pub const PRIVATE_FILE: u32 = 0o600;

/// The mode a directory holding config copies is created with.
pub const PRIVATE_DIR: u32 = 0o700;

/// Any of the group or other bits. A file with one of them is readable by an account that is not
/// its owner, and with a write bit among them it is editable by that account as well.
pub fn readable_by_others(mode: u32) -> bool {
    mode & 0o077 != 0
}

/// The permission bits `path` carries, or `None` when nothing stands there to ask.
#[cfg(unix)]
pub fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
pub fn mode_of(_path: &Path) -> Option<u32> {
    None
}

/// Put `bytes` at `path` so that the file which appears there is created with `mode`. A file
/// already at the path is replaced rather than reopened: `O_CREAT` says nothing about a file that
/// is already there, so a copy written over an old loose one would keep the old bits.
#[cfg(unix)]
pub fn write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // `create_new`, not `create`: the mode is only a promise about a file this call made, and a
    // symlink at the path is then refused instead of followed.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
pub fn write_with_mode(path: &Path, bytes: &[u8], _mode: u32) -> io::Result<()> {
    std::fs::write(path, bytes)
}

/// [`write_with_mode`] at [`PRIVATE_FILE`]: what every copy of a config file is written at.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with_mode(path, bytes, PRIVATE_FILE)
}

/// Create `path` as a file open for writing at [`PRIVATE_FILE`], for a caller that writes through
/// the handle it is handed - a lock file, which has no bytes to leak but no business being editable
/// by another account either.
#[cfg(unix)]
pub fn create_private(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(PRIVATE_FILE)
        .open(path)
}

#[cfg(not(unix))]
pub fn create_private(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// `dir`, made at [`PRIVATE_DIR`] when it is not there. An existing directory keeps the bits it
/// has: [`make_private`] is where a loose one is tightened, and said.
#[cfg(unix)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let made = || {
        let mut d = std::fs::DirBuilder::new();
        d.mode(PRIVATE_DIR);
        match d.create(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
            Err(e) => Err(e),
        }
    };
    made().or_else(|_| {
        // A parent is missing: build the chain, then the leaf at its own mode.
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        made()
    })
}

#[cfg(not(unix))]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Take the group and other bits off `path`: the act for an artifact an older build left loose.
/// Answers the mode it had, or `None` when it was already private or is not there, which is
/// nothing changed and nothing to say.
#[cfg(unix)]
pub fn make_private(path: &Path, want: u32) -> io::Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;
    let Some(was) = mode_of(path).filter(|m| readable_by_others(*m)) else {
        return Ok(None);
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(want))?;
    Ok(Some(was))
}

#[cfg(not(unix))]
pub fn make_private(_path: &Path, _want: u32) -> io::Result<Option<u32>> {
    Ok(None)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "letibot-private-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A file written private is private even when a loose one stood at the path: `O_CREAT` alone
    /// would have left the old bits on it.
    #[test]
    fn a_private_write_replaces_a_loose_file_rather_than_reopening_it() {
        let d = dir("file");
        let path = d.join("user.toml");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(mode_of(&path), Some(PRIVATE_FILE));
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The directory holding the copies is 0700 from its first existence, and an existing one is
    /// left alone by a create but tightened by the call whose whole job is that.
    #[test]
    fn a_private_directory_is_made_0700_and_a_loose_one_is_tightened() {
        let d = dir("dir");
        let good = d.join("config-good");
        create_private_dir(&good).unwrap();
        assert_eq!(mode_of(&good), Some(PRIVATE_DIR));
        // Idempotent, and it does not widen.
        create_private_dir(&good).unwrap();
        assert_eq!(mode_of(&good), Some(PRIVATE_DIR));
        // A chain whose parent is missing is built, and the leaf is still private.
        let deep = d.join("a").join("b").join("good");
        create_private_dir(&deep).unwrap();
        assert_eq!(mode_of(&deep), Some(PRIVATE_DIR));
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(make_private(&good, PRIVATE_DIR).unwrap(), Some(0o755));
        assert_eq!(mode_of(&good), Some(PRIVATE_DIR));
        assert_eq!(
            make_private(&good, PRIVATE_DIR).unwrap(),
            None,
            "already private is nothing to say"
        );
        assert_eq!(
            make_private(&d.join("nowhere"), PRIVATE_FILE).unwrap(),
            None,
            "nothing there is nothing to say"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
