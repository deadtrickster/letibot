//! The one directory a test process keeps its scratch in. It ends with the process: `atexit` runs
//! after every test's fixtures are dropped, so an open `sessions.db` or a store's `-wal` cannot
//! outlast it. The processes still living in it are killed first, then the tree is removed.
//!
//! It touches its own root and nothing else: other runs share the box, so what a killed process left
//! is left, and `scripts/check-tmp-leaks.sh` names it.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::remove_tree;

/// The longest root handed out as it is, in bytes: what is left of `sun_path` holds a test's own
/// names and its socket. A longer one is reached through a link in `/tmp`.
pub const SHORT_ROOT: usize = 16;

const PREFIX: &str = "lbt-";

struct Root {
    dir: PathBuf,
    /// Made when first asked for: most tests hold no socket.
    short: OnceLock<PathBuf>,
    owner: u32,
}

impl Root {
    fn short_in(&self, links: &Path) -> &Path {
        self.short
            .get_or_init(|| short_name(&self.dir, links, self.owner))
    }
}

static ROOT: OnceLock<Root> = OnceLock::new();

fn root() -> &'static Root {
    ROOT.get_or_init(|| {
        let root = make(&std::env::temp_dir());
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
    root().short_in(Path::new("/tmp")).to_path_buf()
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

/// Make a root of this process's own under `temp`.
fn make(temp: &Path) -> Root {
    std::fs::create_dir_all(temp).unwrap_or_else(|e| panic!("{}: {e}", temp.display()));
    let owner = std::process::id();
    let dir = fresh(temp, owner, |at| std::fs::create_dir(at))
        .unwrap_or_else(|e| panic!("the test scratch root in {}: {e}", temp.display()));
    Root {
        dir,
        short: OnceLock::new(),
        owner,
    }
}

/// `dir` itself when it is short enough, else a link to it in `links` - or `dir` again when no link
/// can be made there.
fn short_name(dir: &Path, links: &Path, owner: u32) -> PathBuf {
    if dir.as_os_str().len() <= SHORT_ROOT {
        return dir.to_path_buf();
    }
    fresh(links, owner, |at| std::os::unix::fs::symlink(dir, at))
        .unwrap_or_else(|_| dir.to_path_buf())
}

/// The first of this process's names in `parent` that `create` can make. A name already there is
/// an earlier process's of this pid, or another pid namespace's, and is passed over.
fn fresh(
    parent: &Path,
    owner: u32,
    create: impl Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    let mut at = parent.join(format!("{PREFIX}{owner}"));
    let mut n = 0;
    loop {
        match create(&at) {
            Ok(()) => return Ok(at),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                n += 1;
                at = parent.join(format!("{PREFIX}{owner}x{n}"));
            }
            Err(e) => return Err(e),
        }
    }
}

extern "C" fn end() {
    let Some(root) = ROOT.get() else { return };
    // A forked child that exits is not the process this root belongs to.
    if root.owner == std::process::id() {
        let short = root.short.get().unwrap_or(&root.dir);
        finish(&root.dir, short, Path::new("/tmp"));
        for path in ALSO.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = std::fs::remove_file(path);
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
        let root = make(&temp);
        let short = root.short_in(&links);
        assert_ne!(short, root.dir);
        assert_eq!(std::fs::read_link(short).unwrap(), root.dir);
        std::fs::write(short.join("f"), "x").unwrap();
        assert!(root.dir.join("f").is_file());
        finish(&root.dir, short, &links);
        assert!(!root.dir.exists() && !short.is_symlink());
    }

    /// The end takes the root's own processes and tmux bases, and leaves another run's alone.
    #[test]
    fn a_root_ends_with_what_lives_in_it_and_nothing_of_another_run() {
        let temp = temp_dir().join("ends");
        let links = temp.join("links");
        std::fs::create_dir_all(&links).unwrap();
        let (mine, theirs) = (temp.join("lbt-1"), temp.join("lbt-12"));
        let make = |root: &Path| {
            std::fs::create_dir_all(root).unwrap();
            let base = links.join(format!(
                "letibot-tmux-{}",
                root.file_name().unwrap().display()
            ));
            std::fs::create_dir_all(&base).unwrap();
            std::fs::write(
                base.join(".owner"),
                root.join("s/tmp").as_os_str().as_bytes(),
            )
            .unwrap();
            let child = std::process::Command::new("sleep")
                .arg("600")
                .env("HOME", root.join("home"))
                .spawn()
                .unwrap();
            (base, child)
        };
        let (my_base, mut my_child) = make(&mine);
        let (their_base, mut their_child) = make(&theirs);

        finish(&mine, &mine, &links);

        assert!(!mine.exists() && !my_base.exists());
        assert!(theirs.exists() && their_base.exists());
        assert!(their_child.try_wait().unwrap().is_none(), "still running");
        let _ = their_child.kill();
        let _ = their_child.wait();
        if !Path::new("/proc/self").exists() {
            let _ = my_child.kill();
        }
        assert!(!my_child.wait().unwrap().success(), "it was killed");
    }

    /// A name that is there already is not this process's, whoever left it.
    #[test]
    fn a_root_already_there_is_passed_over() {
        let temp = temp_dir().join("taken");
        let taken = temp.join(format!("{PREFIX}{}", std::process::id()));
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(taken.join("theirs"), "x").unwrap();
        let root = make(&temp);
        assert_ne!(root.dir, taken);
        assert!(taken.join("theirs").exists());
    }
}
