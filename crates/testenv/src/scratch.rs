//! The one directory a test process keeps its scratch in. It ends with the process: `atexit` runs
//! after every test's fixtures are dropped, so an open `sessions.db` or a store's `-wal` cannot
//! outlast it. The processes still living in it are killed first, then the tree is removed.
//!
//! A process killed outright runs no `atexit`; the next test process finds its root unlocked and
//! ends it the same way.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::remove_tree;

/// The longest root handed out as it is, in bytes: what is left of `sun_path` holds a test's own
/// names and its socket. A longer one is reached through a link in `/tmp`.
pub const SHORT_ROOT: usize = 16;

const PREFIX: &str = "lbt-";
/// Held under `flock` for the life of the process; the lock, not the pid, says a root is in use,
/// since another pid namespace can share `/tmp`.
const LOCK: &str = ".lock";

struct Root {
    dir: PathBuf,
    short: PathBuf,
    owner: u32,
    _lock: File,
}

static ROOT: OnceLock<Root> = OnceLock::new();

fn root() -> &'static Root {
    ROOT.get_or_init(|| {
        let root = make(&std::env::temp_dir(), Path::new("/tmp"));
        letibot_paths::set_test_gc_root(root.dir.join("gc"));
        // SAFETY: `end` is an `extern "C" fn()` that lives as long as the program.
        unsafe { libc::atexit(end) };
        root
    })
}

/// This process's scratch root, in place of `std::env::temp_dir()` in a test.
pub fn temp_dir() -> PathBuf {
    root().dir.clone()
}

/// The same directory by a name of at most [`SHORT_ROOT`] bytes, for a path that holds a socket.
pub fn short_dir() -> PathBuf {
    root().short.clone()
}

/// Paths outside the root that end with it, for a name the product fixes in `/tmp`.
static ALSO: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Remove the file `path` when this process's root ends.
pub fn also(path: impl Into<PathBuf>) {
    root();
    ALSO.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(path.into());
}

/// Make a root of this process's own under `temp`, with a short name in `links` when `temp` is
/// long, after ending the roots there that no live process holds.
fn make(temp: &Path, links: &Path) -> Root {
    std::fs::create_dir_all(temp).unwrap_or_else(|e| panic!("{}: {e}", temp.display()));
    sweep(temp, links);
    let owner = std::process::id();
    for n in 0.. {
        // Another pid namespace may hold this pid's name in a shared `/tmp`.
        let name = match n {
            0 => format!("{PREFIX}{owner}"),
            n => format!("{PREFIX}{owner}x{n}"),
        };
        let dir = temp.join(&name);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("the test scratch root {}: {e}", dir.display()),
        }
        let lock = File::create(dir.join(LOCK)).expect("the scratch root's lock");
        assert!(locked(&lock), "{}: a new lock is free", dir.display());
        let short = if dir.as_os_str().len() <= SHORT_ROOT {
            dir.clone()
        } else {
            let link = links.join(&name);
            match std::os::unix::fs::symlink(&dir, &link) {
                Ok(()) => link,
                Err(_) => {
                    remove_tree(&dir);
                    continue;
                }
            }
        };
        return Root {
            dir,
            short,
            owner,
            _lock: lock,
        };
    }
    unreachable!("the names do not run out")
}

fn locked(file: &File) -> bool {
    // SAFETY: the descriptor is open for the whole call, and `flock` touches no memory.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

extern "C" fn end() {
    let Some(root) = ROOT.get() else { return };
    // A forked child that exits is not the process this root belongs to.
    if root.owner == std::process::id() {
        finish(&root.dir, &root.short, Path::new("/tmp"));
        for path in ALSO.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// End the roots under `temp` that no process holds, and the links in `links` that name nothing.
fn sweep(temp: &Path, links: &Path) {
    for dir in named(temp, PREFIX) {
        if dir.is_symlink() {
            continue;
        }
        // No lock file is a root being made or removed right now, or a directory of somebody's own.
        if let Ok(lock) = File::open(dir.join(LOCK))
            && locked(&lock)
        {
            let short = links.join(dir.file_name().unwrap_or_default());
            finish(&dir, &short, links);
        }
    }
    for link in named(links, PREFIX) {
        if link.is_symlink() && !link.exists() {
            let _ = std::fs::remove_file(&link);
        }
    }
}

/// Kill what still lives in the root, then remove it, its short name and its sessions' tmux bases.
fn finish(dir: &Path, short: &Path, links: &Path) {
    let mut names = vec![dir.to_path_buf(), short.to_path_buf()];
    // A session too deep for a socket keeps its tmux base in `/tmp`, naming its own directory.
    let bases: Vec<PathBuf> = named(links, "letibot-tmux-")
        .into_iter()
        .filter(|b| {
            std::fs::read(b.join(".owner"))
                .is_ok_and(|owner| names.iter().any(|n| under(&owner, n)))
        })
        .collect();
    names.extend(bases.iter().cloned());
    // Twice, because a killed parent's child may have been forked during the first look.
    for _ in 0..2 {
        reap(&names);
    }
    for base in &bases {
        remove_tree(base);
    }
    // A thread of this process may still write a file of its own while the tree goes.
    for _ in 0..40 {
        remove_tree(dir);
        if !dir.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if short.is_symlink() {
        let _ = std::fs::remove_file(short);
    }
}

fn named(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().as_bytes().starts_with(prefix.as_bytes()))
        .map(|e| e.path())
        .collect()
}

/// SIGKILL every other process that [`lives_in`] one of `paths`: a daemon a test started detached
/// is in no one's process group. Linux only, because `/proc` is the probe.
fn reap(paths: &[PathBuf]) {
    let me = std::process::id();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let read = |f: &str| std::fs::read(entry.path().join(f)).unwrap_or_default();
        let (argv, env) = (read("cmdline"), read("environ"));
        if paths.iter().any(|p| lives_in(&argv, &env, p)) {
            // SAFETY: `kill` touches no memory; the pid was read from `/proc` just now.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// Whether a process runs a program in `path` or has its home, temp or XDG directories there. A
/// path elsewhere in its argv is not enough: an editor or an agent may only be reading the tree.
fn lives_in(argv: &[u8], env: &[u8], path: &Path) -> bool {
    argv.split(|b| *b == 0).take(2).any(|a| under(a, path))
        || env.split(|b| *b == 0).any(|pair| {
            let mut kv = pair.splitn(2, |b| *b == b'=');
            let (key, value) = (kv.next().unwrap_or(b""), kv.next().unwrap_or(b""));
            let owns = [&b"HOME"[..], b"TMPDIR", b"TMUX_TMPDIR"].contains(&key)
                || key.starts_with(b"XDG_")
                || key.starts_with(b"LETIBOT_");
            owns && under(value, path)
        })
}

/// Whether `text` is `path` or a path inside it: `/tmp/lbt-123` is not in `/tmp/lbt-12`.
fn under(text: &[u8], path: &Path) -> bool {
    text.strip_prefix(path.as_os_str().as_bytes())
        .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_belongs_to_a_root_it_lives_in_and_not_to_one_it_mentions() {
        let p = Path::new("/tmp/lbt-12");
        assert!(lives_in(b"harnessd\0", b"A=1\0HOME=/tmp/lbt-12/home\0", p));
        assert!(lives_in(b"python3\0/tmp/lbt-12/bin/harnessd\0", b"", p));
        assert!(!lives_in(b"harnessd\0", b"HOME=/tmp/lbt-123/home\0", p));
        assert!(!lives_in(b"harnessd\0", b"PWD=/tmp/lbt-12\0", p));
        assert!(!lives_in(b"claude\0-p\0/tmp/lbt-12/log fails\0", b"", p));
    }

    /// A long temp dir is reached through a short link to the same root, and both go at the end.
    #[test]
    fn a_long_temp_dir_gets_a_short_name_and_neither_outlives_the_root() {
        let temp = temp_dir().join("y".repeat(40));
        let links = temp_dir().join("links");
        std::fs::create_dir_all(&links).unwrap();
        let root = make(&temp, &links);
        assert_ne!(root.short, root.dir);
        assert_eq!(std::fs::read_link(&root.short).unwrap(), root.dir);
        std::fs::write(root.short.join("f"), "x").unwrap();
        assert!(root.dir.join("f").is_file());
        finish(&root.dir, &root.short, &links);
        assert!(!root.dir.exists() && !root.short.is_symlink());
    }

    /// A killed run's root is ended by the next one, with what it left running; a held one stays.
    #[test]
    fn a_root_nobody_holds_is_swept_with_its_processes_and_its_tmux_bases() {
        let temp = temp_dir().join("sweep");
        let dead = temp.join("lbt-1");
        std::fs::create_dir_all(&dead).unwrap();
        std::fs::write(dead.join(LOCK), "").unwrap();
        let base = temp.join("letibot-tmux-0");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join(".owner"),
            dead.join("s/tmp").as_os_str().as_bytes(),
        )
        .unwrap();
        let held = temp.join("lbt-2");
        std::fs::create_dir_all(&held).unwrap();
        let lock = File::create(held.join(LOCK)).unwrap();
        assert!(locked(&lock));
        let mut left = std::process::Command::new("sleep")
            .arg("600")
            .env("HOME", dead.join("home"))
            .spawn()
            .unwrap();

        sweep(&temp, &temp);

        assert!(!dead.exists() && !base.exists());
        assert!(held.exists(), "a root in use is left alone");
        if Path::new("/proc/self").exists() {
            assert!(!left.wait().unwrap().success(), "it was killed");
        } else {
            let _ = left.kill();
            let _ = left.wait();
        }
    }
}
