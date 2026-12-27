//! The host files a message names, and which of them a session in a VM gets.
//!
//! A guest holds a copy of one project and nothing else of this host. A file named under
//! `[seat] brief_roots` is copied in read-only at the path it has here, so the message is sent to
//! the model unchanged. Everything else that is named and stays behind is said.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use letibot_tools::backend::ExecBackend;
use letibot_tools::builtins::task::Placement;

/// `[seat] brief_roots` when the user file does not say.
pub const DEFAULT_ROOTS: &[&str] = &["~/letibot-build/design"];
/// The largest file copied: a design note is kilobytes, a dataset is not a brief.
pub const FILE_MAX: u64 = 4 * 1024 * 1024;
/// How long one message may spend copying: a message typed into a running turn is taken between
/// tokens, and a guest that stopped answering must not hold that turn.
pub const CARRY_BOUND: Duration = Duration::from_secs(30);
/// The code of the warning about a named file that did not cross.
pub const NOT_CARRIED: &str = "brief_file_not_carried";

/// Trees a guest has of its own, so a path under one names the guest's file.
const GUEST_OWN: &[&str] = &[
    "/bin", "/dev", "/etc", "/lib", "/lib64", "/opt", "/proc", "/run", "/sbin", "/sys", "/usr",
];
/// Build output is left out of a VM's copy, so it is not in the session's tree.
const NOT_COPIED: &[&str] = &["target", "node_modules"];

/// What a VM session on one project may be given of this host.
#[derive(Debug, Clone)]
pub struct Reach {
    home: Option<PathBuf>,
    /// Canonical, because a link inside a root must not lead out of it.
    roots: Vec<PathBuf>,
    /// The tree the VM's copy is made from.
    source: PathBuf,
    /// The main checkout `source` is a worktree of: the same repository by its other path.
    main: Option<PathBuf>,
}

/// What happens to one named path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// The session's own tree has it: the host folder that maps onto that tree.
    Tree(PathBuf),
    /// Copied into the guest at the same path.
    Copy,
    /// Not in the guest, and why.
    Stays(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub path: PathBuf,
    pub fate: Fate,
}

impl Reach {
    pub fn new(
        home: Option<PathBuf>,
        roots: &[String],
        source: &Path,
        main: Option<PathBuf>,
    ) -> Reach {
        let roots = roots
            .iter()
            .filter_map(|r| match r.strip_prefix("~/") {
                Some(rest) => home.as_ref().map(|h| h.join(rest)),
                None => Some(PathBuf::from(r)),
            })
            .filter_map(|r| r.canonicalize().ok())
            .collect();
        Reach {
            home,
            roots,
            source: source.to_path_buf(),
            main,
        }
    }

    /// The reach of a VM booted on `source`, from the user's file and this host's own paths.
    pub fn of(source: &Path) -> Reach {
        let user = crate::leticode_config::load_user_keeping_last_good().config;
        let roots = user
            .seat
            .brief_roots
            .unwrap_or_else(|| DEFAULT_ROOTS.iter().map(|r| r.to_string()).collect());
        Reach::new(
            std::env::var_os("HOME").map(PathBuf::from),
            &roots,
            source,
            crate::perimeter::main_checkout(source),
        )
    }

    /// Every path in `text` that is on this host, and what a VM session gets of it. A path that is
    /// not here has nothing to carry, and one the guest has of its own is not this host's.
    pub fn read(&self, text: &str) -> Vec<Named> {
        let text = self.with_home(text);
        let mut out: Vec<Named> = Vec::new();
        for token in letibot_tools::briefed::paths_named(&text) {
            let Some(path) = on_this_host(&token) else {
                continue;
            };
            if GUEST_OWN.iter().any(|d| path.starts_with(d))
                || letibot_tools::firecode::dep_sources()
                    .iter()
                    .any(|d| path.starts_with(d))
                || self.home.as_deref() == Some(&path)
                || out.iter().any(|n| n.path == path)
            {
                continue;
            }
            let fate = self.fate(&path);
            out.push(Named { path, fate });
        }
        for path in patterns(&text) {
            out.push(Named {
                path,
                fate: Fate::Stays("it is a pattern: name each file".into()),
            });
        }
        out
    }

    fn with_home(&self, text: &str) -> String {
        let Some(home) = &self.home else {
            return text.to_string();
        };
        let home = format!("{}/", home.display());
        text.replace("$HOME/", &home)
            .replace("${HOME}/", &home)
            .replace("~/", &home)
    }

    fn fate(&self, path: &Path) -> Fate {
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if self.is_secret(path) || self.is_secret(&real) {
            return Fate::Stays("it holds credentials".into());
        }
        for tree in std::iter::once(&self.source).chain(&self.main) {
            let Ok(rel) = path.strip_prefix(tree) else {
                continue;
            };
            let copied = !rel
                .components()
                .any(|c| matches!(c, Component::Normal(n) if NOT_COPIED.iter().any(|x| n == *x)));
            if copied && self.source.join(rel).exists() {
                return Fate::Tree(tree.clone());
            }
            return Fate::Stays("it is not in this session's copy of the repository".into());
        }
        if path.is_dir() {
            return Fate::Stays("it is a folder: name each file".into());
        }
        if !self.under_a_root(&real) {
            return Fate::Stays("it is outside `[seat] brief_roots`".into());
        }
        match std::fs::metadata(&real) {
            Ok(m) if !m.is_file() => Fate::Stays("it is not a regular file".into()),
            Ok(m) if m.len() > FILE_MAX => {
                Fate::Stays(format!("it is over {} MiB", FILE_MAX / 1024 / 1024))
            }
            Ok(_) => Fate::Copy,
            Err(e) => Fate::Stays(e.to_string()),
        }
    }

    fn under_a_root(&self, real: &Path) -> bool {
        self.roots.iter().any(|r| real.starts_with(r))
    }

    fn is_secret(&self, path: &Path) -> bool {
        let home = self.home.as_ref().map(|h| h.display().to_string());
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(letibot_tools::dotenv::is_name)
            || letibot_tools::intent::Surroundings::secret_store_of(
                &path.display().to_string(),
                home.as_deref(),
            )
            .is_some()
    }
}

/// The path as it is on this host, with a `:12-30` line suffix taken off when that is what finds it.
fn on_this_host(token: &Path) -> Option<PathBuf> {
    if token.exists() {
        return Some(token.to_path_buf());
    }
    let (path, lines) = token.to_str()?.split_once(':')?;
    let a_range = lines
        .chars()
        .all(|c| c.is_ascii_digit() || c == '-' || c == ':');
    (a_range && Path::new(path).exists()).then(|| PathBuf::from(path))
}

/// The absolute glob patterns whose folder is on this host.
fn patterns(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for token in text.split_whitespace() {
        let token = token.trim_matches(['`', '"', '\'', '(', ')', ',', '.', ';', ':']);
        let Some(star) = token.find('*').filter(|_| token.starts_with('/')) else {
            continue;
        };
        let folder = Path::new(&token[..token[..star].rfind('/').unwrap_or(0)]);
        let path = PathBuf::from(token);
        if folder.components().count() > 2
            && folder.is_dir()
            && !GUEST_OWN.iter().any(|d| folder.starts_with(d))
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

/// One line naming every path that stays on the host, or `None` when all of them cross.
fn said(stays: &[(PathBuf, String)]) -> Option<String> {
    if stays.is_empty() {
        return None;
    }
    let list = stays
        .iter()
        .map(|(p, why)| format!("`{}` ({why})", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "named in the message and not readable in the session's VM: {list}. Put what it needs \
         from them in a message"
    ))
}

/// What a start answers about a brief going to a VM, before the VM is up.
pub fn will_not_cross(placement: &Placement, worktree: &Path, brief: &str) -> Option<String> {
    if !placement.is_vm() {
        return None;
    }
    let source =
        crate::mergequeue::repo_of_workspace(worktree).unwrap_or_else(|| worktree.to_path_buf());
    let stays: Vec<_> = Reach::of(&source)
        .read(brief)
        .into_iter()
        .filter_map(|n| match (n.fate, placement.host()) {
            (Fate::Stays(why), _) => Some((n.path, why)),
            (_, None) => None,
            (Fate::Tree(_), Some(_)) => {
                Some((n.path, "spell it relative to the repository".into()))
            }
            (Fate::Copy, Some(host)) => Some((
                n.path,
                format!("files are not copied into a VM on `{host}`"),
            )),
        })
        .collect();
    said(&stays)
}

/// Carries named files into one session's guest, each version of a file once.
pub struct Carrier {
    backend: Arc<dyn ExecBackend>,
    reach: Reach,
    sent: Mutex<Sent>,
}

#[derive(Default)]
struct Sent {
    files: HashMap<PathBuf, (u64, Option<SystemTime>)>,
    trees: HashSet<PathBuf>,
    /// Paths already said to stay behind, so a path is not reported at every mention.
    told: HashSet<PathBuf>,
}

impl Carrier {
    pub fn new(backend: Arc<dyn ExecBackend>, reach: Reach) -> Carrier {
        Carrier {
            backend,
            reach,
            sent: Mutex::default(),
        }
    }

    /// Bring in what `text` names, before the model reads it. Answers the line about what stayed.
    pub fn carry(&self, text: &str) -> Option<String> {
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let mut stays: Vec<(PathBuf, String)> = Vec::new();
        let began = Instant::now();
        for Named { path, fate } in self.reach.read(text) {
            let done = match fate {
                Fate::Stays(why) => Err(why),
                Fate::Tree(tree) if sent.trees.contains(&tree) => Ok(()),
                Fate::Tree(tree) => self
                    .backend
                    .map_host_tree(&tree)
                    .map(|()| {
                        sent.trees.insert(tree);
                    })
                    .map_err(|e| e.to_string()),
                Fate::Copy => {
                    let stamp = std::fs::metadata(&path)
                        .map(|m| (m.len(), m.modified().ok()))
                        .unwrap_or_default();
                    if sent.files.get(&path) == Some(&stamp) {
                        continue;
                    }
                    if began.elapsed() >= CARRY_BOUND {
                        Err(format!("copying stopped after {} s", CARRY_BOUND.as_secs()))
                    } else {
                        std::fs::read(&path)
                            .map_err(|e| e.to_string())
                            .and_then(|bytes| {
                                self.backend
                                    .bring_host_file(&path, &bytes)
                                    .map_err(|e| e.to_string())
                            })
                            .map(|()| {
                                sent.files.insert(path.clone(), stamp);
                            })
                    }
                }
            };
            if let Err(why) = done
                && sent.told.insert(path.clone())
            {
                stays.push((path, why));
            }
        }
        said(&stays)
    }
}

#[cfg(test)]
mod tests;
