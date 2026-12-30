//! Projects as a view: named folders across boxes from `projects.toml`, with sessions and seats
//! grouped by folder. Unnamed folders show as auto-projects; a project's boxes are ranked
//! candidates, not a home.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use letibot_room::SeatId;
use letibot_room::peer::profile::normalise_remote;
use letibot_tokencore::store::{
    Archived, ProjectRepoLink, ProjectRow, RepoCheckout, Store, StoredSession,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Server, api_error, reply, seats};

pub const PATH_PROJECTS: &str = "/v1/projects";
/// The registry's file name under the letibot config dir.
pub const REGISTRY_FILE: &str = "projects.toml";

#[derive(Debug, Default, Deserialize)]
struct RawFile {
    #[serde(default)]
    project: BTreeMap<String, RawDef>,
}

#[derive(Debug, Default, Deserialize)]
struct RawDef {
    #[serde(default)]
    folders: BTreeMap<String, String>,
    #[serde(default)]
    repos: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    prefer: Vec<String>,
    default_box: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    engine: Option<String>,
    #[serde(default)]
    members: Vec<String>,
}

/// One repository of a registered project on one box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub box_: String,
    /// As the registry spells it, `~` and all.
    pub written: String,
    pub abs: String,
    pub key: String,
}

/// A registry row, its folders resolved and ordered best box first; a box's repositories are
/// together, its first one first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    /// The store's stable identity; the `projects.toml` row key for an imported row.
    pub id: String,
    pub name: String,
    /// The parent project's id, when nested.
    pub parent: Option<String>,
    pub folders: Vec<Folder>,
    pub default_box: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub engine: Option<String>,
    pub members: Vec<String>,
}

/// Which project a session or seat is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub name: String,
    pub registered: bool,
    pub box_: String,
    /// The folder it runs in, when known; a seat on another box may only say its label.
    pub folder: Option<String>,
    pub key: Option<String>,
}

/// `~` and `~/x` against `home`; a trailing `/` dropped so a prefix test is exact.
pub fn expand(path: &str, home: &str) -> String {
    let path = path.trim();
    let out = if path == "~" {
        home.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{rest}", home.trim_end_matches('/'))
    } else {
        path.to_string()
    };
    let trimmed = out.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    }
}

/// Every repository of a row by box, its first one first and none twice. An empty list or a blank
/// path in `repos` is refused.
fn repos_by_box(
    folders: &BTreeMap<String, String>,
    repos: &BTreeMap<String, Vec<String>>,
    home: &str,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    if let Some((b, _)) = repos
        .iter()
        .find(|(_, l)| l.is_empty() || l.iter().any(|p| p.trim().is_empty()))
    {
        return Err(format!("`repos.{b}` must be a list of paths"));
    }
    let mut out = BTreeMap::new();
    for (b, first) in letibot_harnessd::scheduler::config::first_folders(folders, repos) {
        let mut seen = BTreeSet::new();
        let listed: Vec<String> = std::iter::once(&first)
            .chain(repos.get(&b).into_iter().flatten())
            .filter(|p| seen.insert(expand(p, home)))
            .cloned()
            .collect();
        out.insert(b, listed);
    }
    Ok(out)
}

/// Parse a registry. Boxes are ordered `prefer` first, then `default_box`, then by name.
pub fn parse(text: &str, home: &str) -> Result<Vec<Def>, String> {
    let raw: RawFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (name, d) in raw.project {
        let name = name.trim().to_string();
        if name.is_empty() || name.contains('/') || name.chars().any(char::is_control) {
            return Err(format!("project name {name:?}: one path segment, no `/`"));
        }
        let repos = repos_by_box(&d.folders, &d.repos, home)
            .map_err(|why| format!("project `{name}`: {why}"))?;
        if repos.is_empty() {
            return Err(format!("project `{name}` names no folder"));
        }
        for b in d.prefer.iter().chain(d.default_box.iter()) {
            if !repos.contains_key(b) {
                return Err(format!(
                    "project `{name}` prefers box `{b}` but has no folder there"
                ));
            }
        }
        let mut order: Vec<String> = Vec::new();
        for b in d
            .prefer
            .iter()
            .chain(d.default_box.iter())
            .chain(repos.keys())
        {
            if !order.contains(b) {
                order.push(b.clone());
            }
        }
        let folders = order
            .iter()
            .flat_map(|b| repos[b].iter().map(move |written| (b, written)))
            .map(|(b, written)| {
                let abs = expand(written, home);
                Folder {
                    key: letibot_room::project_key(&abs),
                    box_: b.clone(),
                    written: written.clone(),
                    abs,
                }
            })
            .collect();
        out.push(Def {
            id: name.clone(),
            name,
            parent: None,
            folders,
            default_box: d.default_box,
            model: d.model,
            mode: d.mode,
            engine: d.engine,
            members: d.members,
        });
    }
    Ok(out)
}

/// Where a folder's project label comes from: the repository above a `worktrees/` clone, else the
/// folder itself.
fn project_root(workspace: &str) -> &str {
    match workspace.find("/worktrees/") {
        Some(i) if i > 0 => &workspace[..i],
        _ => workspace,
    }
}

/// The repository a package clone was cut from: a git worktree's `.git` file names
/// `<repo>/.git/worktrees/<name>`. Read as text, so a copy whose worktree is gone still maps.
pub fn clone_origin(folder: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(folder).join(".git")).ok()?;
    let gitdir = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let (repo, _) = gitdir.split_once("/.git/worktrees/")?;
    (!repo.is_empty() && repo != folder).then(|| repo.to_string())
}

/// The remote URLs in a `.git/config` text: every `url` row of a `[remote "..."]` section.
fn remote_urls_of_config(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_remote = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_remote = line.starts_with("[remote ") || line.starts_with("[remote\t");
            continue;
        }
        if !in_remote {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("url") {
            let v = value.trim().trim_matches('"').trim();
            if !v.is_empty() {
                out.push(v.to_string());
            }
        }
    }
    out
}

/// The git config of a repository at `root`, for a checkout (`.git` directory) or a linked
/// worktree (`.git` file naming its gitdir).
fn git_config_of(root: &Path) -> Option<String> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return std::fs::read_to_string(dot.join("config")).ok();
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let gitdir = if Path::new(gitdir).is_absolute() {
        PathBuf::from(gitdir)
    } else {
        root.join(gitdir)
    };
    let common = std::fs::read_to_string(gitdir.join("commondir"))
        .ok()
        .map(|s| gitdir.join(s.trim()))
        .unwrap_or_else(|| gitdir.clone());
    std::fs::read_to_string(gitdir.join("config"))
        .ok()
        .or_else(|| std::fs::read_to_string(common.join("config")).ok())
}

/// The repository a workspace belongs to and the remote URLs its git config names. A package
/// clone's `.git` file names its origin repository; otherwise the nearest `.git` above the
/// workspace is the repository.
pub fn workspace_remotes(workspace: &str) -> Option<(String, Vec<String>)> {
    let ws = Path::new(workspace.trim_end_matches('/'));
    if let Some(origin) = clone_origin(&ws.display().to_string()) {
        let root = PathBuf::from(origin);
        let urls = git_config_of(&root)
            .map(|t| remote_urls_of_config(&t))
            .unwrap_or_default();
        if !urls.is_empty() {
            return Some((root.display().to_string(), urls));
        }
    }
    for dir in ws.ancestors() {
        if dir.join(".git").exists() {
            let urls = git_config_of(dir)
                .map(|t| remote_urls_of_config(&t))
                .unwrap_or_default();
            if !urls.is_empty() {
                return Some((dir.display().to_string(), urls));
            }
            break;
        }
    }
    None
}

/// What the store holds about projects: their rows, repo links and discovered checkouts.
#[derive(Debug, Default, Clone)]
pub struct StoreView {
    pub projects: Vec<ProjectRow>,
    pub links: Vec<ProjectRepoLink>,
    pub checkouts: Vec<RepoCheckout>,
}

impl StoreView {
    pub fn of_store(store: &Store) -> Result<StoreView, String> {
        Ok(StoreView {
            projects: store.projects().map_err(|e| e.to_string())?,
            links: store.project_repo_links().map_err(|e| e.to_string())?,
            checkouts: store.checkouts().map_err(|e| e.to_string())?,
        })
    }

    pub fn read(server: &Server) -> Result<StoreView, String> {
        if !crate::store::exists(&server.store) {
            return Ok(StoreView::default());
        }
        let store = crate::store::open_read(&server.store, "project", None)?;
        StoreView::of_store(&store)
    }

    pub fn project(&self, key: &str) -> Option<&ProjectRow> {
        self.projects
            .iter()
            .find(|p| p.id == key)
            .or_else(|| self.projects.iter().find(|p| p.name == key))
    }

    /// The remote URLs one project links, sorted and without repeats.
    pub fn repos_of(&self, id: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .links
            .iter()
            .filter(|l| l.project == id)
            .map(|l| l.remote_url.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The checkouts of every remote one project links, one row per (box, path).
    pub fn checkouts_of(&self, id: &str) -> Vec<RepoCheckout> {
        let remotes: BTreeSet<&str> = self
            .links
            .iter()
            .filter(|l| l.project == id)
            .map(|l| l.remote_url.as_str())
            .collect();
        let mut by_place: BTreeMap<(String, String), RepoCheckout> = BTreeMap::new();
        for c in &self.checkouts {
            if !remotes.contains(c.remote_url.as_str()) {
                continue;
            }
            let key = (c.box_.clone(), c.path.clone());
            match by_place.get(&key) {
                Some(prev) if prev.seen_ms >= c.seen_ms => {}
                _ => {
                    by_place.insert(key, c.clone());
                }
            }
        }
        by_place.into_values().collect()
    }
}

fn label_of(folder: &str, home: &str) -> String {
    if !home.is_empty() && folder == home.trim_end_matches('/') {
        return "~".into();
    }
    Path::new(folder)
        .file_name()
        .map_or_else(|| folder.to_string(), |n| n.to_string_lossy().to_string())
}

/// The repository label in a linked box's roster line: the head's last group, `(repo, branch)`
/// or the older `(id, repo, branch)`. A group of one part is a branch alone and names no repository.
fn label_in_line(line: &str) -> Option<String> {
    let head = line.split(" - ").next().unwrap_or(line);
    let open = head.rfind('(')?;
    let close = head[open..].find(')')? + open;
    let parts: Vec<&str> = head[open + 1..close].split(", ").collect();
    let repo = match parts.len() {
        2 => parts[0],
        3 => parts[1],
        _ => return None,
    };
    Some(repo.trim().to_string()).filter(|s| !s.is_empty())
}

/// Whether `inner` is `outer` or below it.
fn within(inner: &str, outer: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|r| r.starts_with('/'))
}

pub struct Projector {
    pub defs: Vec<Def>,
    pub error: Option<String>,
    home: String,
    /// This box's seat host: what a `local` session row means.
    here: String,
}

impl Projector {
    pub fn load(path: Option<&Path>, home: &str, here: &str) -> Projector {
        let (defs, error) = match path.map(std::fs::read_to_string) {
            None => (Vec::new(), None),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Some(Err(e)) => (Vec::new(), Some(e.to_string())),
            Some(Ok(text)) => match parse(&text, home) {
                Ok(d) => (d, None),
                Err(e) => (Vec::new(), Some(e)),
            },
        };
        let error = error.map(|e| {
            format!(
                "{}: {e}",
                path.map(Path::display)
                    .map(|d| d.to_string())
                    .unwrap_or_default()
            )
        });
        Projector {
            defs,
            error,
            home: home.trim_end_matches('/').to_string(),
            here: here.to_string(),
        }
    }

    pub fn of_server(server: &Server) -> Projector {
        let mut p = Projector::load(
            server.projects_file.as_deref(),
            &std::env::var("HOME").unwrap_or_default(),
            &seats::seat_host(),
        );
        if let Ok(view) = StoreView::read(server) {
            p.merge(&view);
        }
        p
    }

    /// Fold the store's projects into the defs: a renamed project takes its new name, a project
    /// only the store has becomes a def, and discovered checkouts become folders so placement by
    /// folder works for both.
    pub fn merge(&mut self, view: &StoreView) {
        for p in &view.projects {
            match self.defs.iter_mut().find(|d| d.id == p.id) {
                Some(d) => {
                    d.name = p.name.clone();
                    d.parent = p.parent.clone();
                }
                None => self.defs.push(Def {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    parent: p.parent.clone(),
                    folders: Vec::new(),
                    default_box: None,
                    model: None,
                    mode: None,
                    engine: None,
                    members: Vec::new(),
                }),
            }
        }
        for d in &mut self.defs {
            for c in view.checkouts_of(&d.id) {
                let abs = expand(&c.path, &self.home);
                if d.folders.iter().any(|f| f.box_ == c.box_ && f.abs == abs) {
                    continue;
                }
                d.folders.push(Folder {
                    key: letibot_room::project_key(&abs),
                    box_: c.box_,
                    written: c.path,
                    abs,
                });
            }
        }
    }

    fn registered(&self, name: &str) -> bool {
        self.defs.iter().any(|d| d.name == name)
    }

    /// An auto-project's name: its label, or `label@box` when a registry row already has it.
    fn auto(&self, label: String, box_: &str, folder: Option<String>, key: Option<String>) -> Hit {
        let name = if self.registered(&label) {
            format!("{label}@{box_}")
        } else {
            label
        };
        Hit {
            name,
            registered: false,
            box_: box_.to_string(),
            folder,
            key,
        }
    }

    fn box_of_host(&self, host: &str) -> String {
        if host.is_empty() || host == "local" {
            self.here.clone()
        } else {
            host.to_string()
        }
    }

    /// This box's own name, as the registry's box keys spell it.
    pub fn here(&self) -> &str {
        &self.here
    }

    /// Whether a registry row names `folder` as a path of `box_`: the resolved `boxes[].path` a
    /// start may name before any session has worked there.
    pub fn names_folder(&self, box_: &str, folder: &str) -> bool {
        let wanted = expand(folder, &self.home);
        self.defs
            .iter()
            .any(|d| d.folders.iter().any(|f| f.box_ == box_ && f.abs == wanted))
    }

    /// The registry row whose folder on `box_` holds `folder`: a package start's defaults.
    pub fn row_of_folder(&self, box_: &str, folder: &str) -> Option<&Def> {
        self.deepest(box_, &expand(folder, &self.home))
            .map(|(d, _)| d)
    }

    /// The registered folder holding `ws` on `box_`, the deepest one; a home folder holds only
    /// itself.
    fn deepest(&self, box_: &str, ws: &str) -> Option<(&Def, &Folder)> {
        let mut best: Option<(&Def, &Folder)> = None;
        for d in &self.defs {
            for f in d.folders.iter().filter(|f| f.box_ == box_) {
                let inside =
                    ws == f.abs || (f.abs != self.home && f.abs != "/" && within(ws, &f.abs));
                if inside && best.is_none_or(|(_, b)| f.abs.len() > b.abs.len()) {
                    best = Some((d, f));
                }
            }
        }
        best
    }

    /// The one project with a folder on `box_` directly below `ws`: a seat in the parent of a
    /// checkout works on that checkout. Home and `/` hold every project, so they hold none.
    fn enclosing(&self, box_: &str, ws: &str) -> Option<(&Def, &Folder)> {
        if ws == self.home || ws == "/" || ws.is_empty() {
            return None;
        }
        let mut found: Option<(&Def, &Folder)> = None;
        for d in &self.defs {
            for f in d.folders.iter().filter(|f| f.box_ == box_ && f.abs != ws) {
                if Path::new(&f.abs).parent() == Some(Path::new(ws)) {
                    match found {
                        Some((other, _)) if other.name != d.name => return None,
                        Some(_) => {}
                        None => found = Some((d, f)),
                    }
                }
            }
        }
        found
    }

    /// The registered folder holding `ws`, else the one it encloses.
    fn holder(&self, box_: &str, ws: &str) -> Option<(&Def, &Folder)> {
        self.deepest(box_, ws).or_else(|| self.enclosing(box_, ws))
    }

    fn hit(d: &Def, f: &Folder, box_: &str) -> Hit {
        Hit {
            name: d.name.clone(),
            registered: true,
            box_: box_.to_string(),
            folder: (f.box_ == box_).then(|| f.abs.clone()),
            key: Some(f.key.clone()),
        }
    }

    /// The project of a folder on a box: the registered folder holding it (the deepest one; a
    /// home folder holds only itself) or the one it encloses, else an auto-project named by its
    /// folder. A package clone is its origin repository's project on this box, whichever box its
    /// tools run on: a session placed elsewhere keeps this box's workspace path in its row.
    pub fn of_place(&self, box_: &str, workspace: &str) -> Hit {
        let ws = workspace.trim_end_matches('/');
        // A clone's `.git` file names the repository it was cut from: that path is this box's,
        // so the registry row to match it against is this box's too.
        if let Some(origin) = clone_origin(ws) {
            let here = self.here.as_str();
            if let Some((d, f)) = self.holder(here, &origin) {
                let mut hit = Self::hit(d, f, box_);
                hit.folder = Some(f.abs.clone());
                return hit;
            }
            let root = project_root(&origin);
            return self.auto(
                label_of(root, &self.home),
                here,
                Some(root.to_string()),
                Some(letibot_room::project_key(root)),
            );
        }
        if let Some((d, f)) = self.holder(box_, ws) {
            let mut hit = Self::hit(d, f, box_);
            hit.folder = Some(f.abs.clone());
            return hit;
        }
        let root = project_root(ws);
        self.auto(
            label_of(root, &self.home),
            box_,
            Some(root.to_string()),
            Some(letibot_room::project_key(root)),
        )
    }

    /// The project of a session on `host` working in `workspace`; a row with no workspace is in none.
    pub fn of_session(&self, host: &str, workspace: &str) -> Option<Hit> {
        if workspace.is_empty() {
            return None;
        }
        Some(self.of_place(&self.box_of_host(host), workspace))
    }

    /// The project of a `GET /v1/sessions` row.
    pub fn of_session_row(&self, row: &Value) -> Option<Hit> {
        self.of_session(
            row["host"].as_str().unwrap_or(""),
            row["workspace"].as_str().unwrap_or(""),
        )
    }

    /// The registered folder whose key is `key`, the seat's own box first when several share it;
    /// else the one project with a folder on `box_` directly below the folder keyed `key`.
    fn folder_of_key(&self, key: &str, box_: &str) -> Option<(&Def, &Folder)> {
        let mut found: Option<(&Def, &Folder)> = None;
        for d in &self.defs {
            for f in d.folders.iter().filter(|f| f.key == key) {
                if found.is_none() || f.box_ == box_ {
                    found = Some((d, f));
                }
            }
        }
        if found.is_some() {
            return found;
        }
        self.defs
            .iter()
            .flat_map(|d| d.folders.iter().filter(|f| f.box_ == box_))
            .filter_map(|f| Path::new(&f.abs).parent())
            .map(|p| p.to_string_lossy().to_string())
            .find(|p| p != &self.home && p != "/" && letibot_room::project_key(p) == key)
            .and_then(|p| self.enclosing(box_, &p))
    }

    /// The one registered project whose folder carries `label`, on the seat's box if any does.
    fn by_label(&self, box_: &str, label: &str) -> Option<&Def> {
        let named = |same_box: bool| -> Vec<&Def> {
            self.defs
                .iter()
                .filter(|d| {
                    d.folders.iter().any(|f| {
                        (!same_box || f.box_ == box_) && label_of(&f.abs, &self.home) == label
                    })
                })
                .collect()
        };
        let here = named(true);
        let pick = if here.is_empty() { named(false) } else { here };
        (pick.len() == 1).then(|| pick[0])
    }

    /// The project's repository called `label` on the box, else its first one there.
    fn of_label(&self, d: &Def, box_: &str, label: &str, key: Option<String>) -> Hit {
        let on_box = || d.folders.iter().filter(|f| f.box_ == box_);
        let f = on_box()
            .find(|f| label_of(&f.abs, &self.home) == label)
            .or_else(|| on_box().next());
        Hit {
            name: d.name.clone(),
            registered: true,
            box_: box_.to_string(),
            folder: f.map(|f| f.abs.clone()),
            key: key.or_else(|| f.map(|f| f.key.clone())),
        }
    }

    /// The project of a coordinator `who` row: a local session by its stored folder, else the
    /// project key its own box sent (a registered folder, a folder this store has seen, or one
    /// enclosing a registered folder), else the repository its roster line names. A seat that
    /// says neither a folder nor a repository is in no project: a digest is no name.
    pub fn of_who_row(&self, row: &Value, stored: &HashMap<String, StoredSession>) -> Option<Hit> {
        let box_ = seats::seat_box(row, &self.here);
        if let Some(s) = stored.get(&seats::session_of(row)) {
            return Some(self.of_place(&box_, &s.workspace_root));
        }
        let key = row["project"].as_str().unwrap_or("").trim();
        let label = label_in_line(row["label"].as_str().unwrap_or(""));
        if !key.is_empty() {
            if let Some((d, f)) = self.folder_of_key(key, &box_) {
                let mut hit = Self::hit(d, f, &box_);
                hit.key = Some(key.to_string());
                return Some(hit);
            }
            // An archived session can still hold a seat: the folder its key names is one this
            // store has seen, and that folder is placed like any other.
            let from_store = stored
                .values()
                .map(|s| project_root(&s.workspace_root).to_string())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .find(|root| letibot_room::project_key(root) == key);
            if let Some(root) = from_store {
                let mut hit = self.of_place(&box_, &root);
                if !hit.registered {
                    hit.key = Some(key.to_string());
                }
                return Some(hit);
            }
        }
        let label = label?;
        let key = (!key.is_empty()).then(|| key.to_string());
        Some(match self.by_label(&box_, &label) {
            Some(d) => self.of_label(d, &box_, &label, key),
            None => self.auto(label, &box_, None, key),
        })
    }
}

/// This store's session rows by id, children and archived rows left out of nothing a who row names.
pub fn stored_sessions(server: &Server) -> HashMap<String, StoredSession> {
    if !crate::store::exists(&server.store) {
        return HashMap::new();
    }
    crate::store::open_read(&server.store, "session", None)
        .ok()
        .and_then(|s| s.list_sessions_archived(Archived::No).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect()
}

#[derive(Default)]
struct Bucket {
    def: Option<Def>,
    /// The store's id and parent, linked remotes and discovered checkouts for a registered row.
    id: Option<String>,
    parent: Option<String>,
    linked_repos: Vec<String>,
    checkouts: Vec<RepoCheckout>,
    /// Folders seen, by box, for an auto-project.
    seen: BTreeMap<String, (Option<String>, Option<String>)>,
    sessions: Vec<Value>,
    seats: Vec<Value>,
    board: Vec<Value>,
    last_activity_ms: i64,
}

impl Bucket {
    fn touch(&mut self, at: i64) {
        self.last_activity_ms = self.last_activity_ms.max(at);
    }

    fn see(&mut self, hit: &Hit) {
        if self.def.is_some() {
            return;
        }
        let e = self.seen.entry(hit.box_.clone()).or_default();
        if e.0.is_none() {
            e.0 = hit.folder.clone();
        }
        if e.1.is_none() {
            e.1 = hit.key.clone();
        }
    }

    /// `[{box, folder, path, key, rank, repos}]`, best candidate first: one entry a box, its first
    /// repository in the entry and all of them in `repos`.
    fn boxes(&self) -> Vec<Value> {
        let repo = |folder: Value, path: Value, key: Value| json!({"folder": folder, "path": path, "key": key});
        let mut by_box: Vec<(&str, Vec<Value>)> = Vec::new();
        match &self.def {
            Some(d) => {
                for f in &d.folders {
                    let one = repo(json!(f.written), json!(f.abs), json!(f.key));
                    match by_box.last_mut().filter(|(b, _)| *b == f.box_) {
                        Some((_, repos)) => repos.push(one),
                        None => by_box.push((&f.box_, vec![one])),
                    }
                }
            }
            None => {
                for (b, (folder, key)) in &self.seen {
                    by_box.push((b, vec![repo(json!(folder), json!(folder), json!(key))]));
                }
            }
        }
        by_box
            .into_iter()
            .enumerate()
            .map(|(i, (b, repos))| {
                json!({
                    "box": b,
                    "folder": repos[0]["folder"],
                    "path": repos[0]["path"],
                    "key": repos[0]["key"],
                    "rank": i,
                    "repos": repos,
                })
            })
            .collect()
    }

    fn row(&self, name: &str) -> Value {
        let boxes = self.boxes();
        let folders: serde_json::Map<String, Value> = boxes
            .iter()
            .filter(|b| !b["folder"].is_null())
            .map(|b| {
                (
                    b["box"].as_str().unwrap_or("").to_string(),
                    b["folder"].clone(),
                )
            })
            .collect();
        let repos: serde_json::Map<String, Value> = boxes
            .iter()
            .filter(|b| !b["folder"].is_null())
            .map(|b| {
                let written = repos_of(b).map(|r| r["folder"].clone()).collect();
                (
                    b["box"].as_str().unwrap_or("").to_string(),
                    Value::Array(written),
                )
            })
            .collect();
        let keys: BTreeSet<String> = boxes
            .iter()
            .flat_map(repos_of)
            .filter_map(|r| r["key"].as_str().map(str::to_string))
            .collect();
        let prefer: Vec<Value> = match &self.def {
            Some(_) => boxes.iter().map(|b| b["box"].clone()).collect(),
            None => Vec::new(),
        };
        let open_rows: usize = self
            .board
            .iter()
            .map(|b| b["rows"].as_array().map_or(0, Vec::len))
            .sum();
        let d = self.def.as_ref();
        let checkouts: Vec<Value> = self
            .checkouts
            .iter()
            .map(|c| {
                json!({
                    "box": c.box_,
                    "path": c.path,
                    "remote_url": c.remote_url,
                    "seen_ms": c.seen_ms,
                })
            })
            .collect();
        json!({
            "name": name,
            "id": self.id.clone(),
            "parent": self.parent.clone(),
            "linked_repos": self.linked_repos.clone(),
            "checkouts": checkouts,
            "registered": d.is_some(),
            "folders": folders,
            "boxes": boxes,
            "prefer": prefer,
            "keys": keys,
            "default_box": prefer.first().cloned().unwrap_or(Value::Null),
            "model": d.and_then(|d| d.model.clone()),
            "mode": d.and_then(|d| d.mode.clone()),
            "engine": d.and_then(|d| d.engine.clone()),
            "members": d.map(|d| d.members.clone()).unwrap_or_default(),
            "sessions": self.sessions.len(),
            "live": self.sessions.iter().filter(|s| s["live"] == true).count(),
            "seats": self.seats.len(),
            "open_cards": self.sessions.iter().map(|s| s["open_cards"].as_u64().unwrap_or(0)).sum::<u64>(),
            "open_rows": open_rows,
            "last_activity_ms": (self.last_activity_ms > 0).then_some(self.last_activity_ms),
            "repos": repos,
        })
    }
}

/// The repositories of one `boxes` entry.
fn repos_of(entry: &Value) -> impl Iterator<Item = &Value> {
    entry["repos"].as_array().into_iter().flatten()
}

struct Gathered {
    buckets: BTreeMap<String, Bucket>,
    rooms_error: Option<String>,
}

fn gather(server: &Server, projector: &Projector, view: &StoreView) -> Result<Gathered, String> {
    let mut buckets: BTreeMap<String, Bucket> = projector
        .defs
        .iter()
        .map(|d| {
            (
                d.name.clone(),
                Bucket {
                    def: Some(d.clone()),
                    id: Some(d.id.clone()),
                    parent: d.parent.clone(),
                    linked_repos: view.repos_of(&d.id),
                    checkouts: view.checkouts_of(&d.id),
                    ..Bucket::default()
                },
            )
        })
        .collect();
    let sessions = super::panel_sessions(server)?;
    let boards = seats::boards(server);
    let mut seated: BTreeSet<String> = BTreeSet::new();
    let rooms_error = match seats::seat_rows(server, &boards) {
        Ok(rows) => {
            for (who, seat) in rows {
                let Some(hit) = projector.of_who_row(&who, &boards.rows) else {
                    continue;
                };
                let b = buckets.entry(hit.name.clone()).or_default();
                b.see(&hit);
                b.touch(seat["last_activity_ms"].as_i64().unwrap_or(0));
                if seat["kind"] == "session" {
                    seated.insert(seats::session_of(&who));
                }
                if let Some(rows) = seat["open_rows"].as_array().filter(|r| !r.is_empty()) {
                    b.board
                        .push(json!({"seat": seat["id"], "name": seat["name"], "rows": rows}));
                }
                let mut who = super::rooms::who_json(&who);
                who["project_name"] = json!(hit.name);
                b.seats.push(who);
            }
            None
        }
        Err(why) => Some(why.reply().2),
    };
    let here = seats::seat_host();
    for row in sessions {
        let Some(hit) = projector.of_session_row(&row) else {
            continue;
        };
        let b = buckets.entry(hit.name.clone()).or_default();
        b.see(&hit);
        b.touch(row["last_activity_ms"].as_i64().unwrap_or(0));
        let id = row["id"].as_str().unwrap_or("").to_string();
        if !seated.contains(&id)
            && let Some(rows) = boards.sessions.get(&id)
        {
            let open: Vec<Value> = rows
                .iter()
                .filter(|r| seats::is_open(r))
                .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                .collect();
            if !open.is_empty() {
                b.board.push(json!({
                    "seat": SeatId::of_session(&here, &id).to_string(),
                    "name": row["model_id"],
                    "rows": open,
                }));
            }
        }
        b.sessions.push(row);
    }
    Ok(Gathered {
        buckets,
        rooms_error,
    })
}

/// `/v1/projects`, `/v1/projects/{id or name}` and `/v1/projects/{id or name}/repos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    List,
    One(String),
    Repos(String),
}

pub fn route_of(path: &str) -> Option<Route> {
    if path == PATH_PROJECTS {
        return Some(Route::List);
    }
    let rest = path.strip_prefix(PATH_PROJECTS)?.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    if let Some((name, tail)) = rest.split_once('/') {
        return (tail == "repos" && !name.is_empty())
            .then(|| Route::Repos(super::decode_segment(name)));
    }
    Some(Route::One(super::decode_segment(rest)))
}

fn now_ms() -> i64 {
    letibot_sessionlog::registry::now_ms() as i64
}

/// The store, opened for a project write: missing means no store to write into, not a new one
/// made behind the daemon's back.
pub fn project_store(server: &Server) -> Result<Store, String> {
    if !crate::store::exists(&server.store) {
        return Err(format!(
            "{} holds no store to record a project in",
            server.store.display()
        ));
    }
    crate::store::open(&server.store, "project", None)
}

/// Import `projects.toml` rows once, link the remotes of this box's folders and discover checkouts
/// from stored sessions' worktrees. Idempotent: the store's own edits always win.
fn sync_store(server: &Server, defs: &[Def], here: &str) -> Result<StoreView, String> {
    if !crate::store::exists(&server.store) {
        return Ok(StoreView::default());
    }
    let store = crate::store::open(&server.store, "project", None)?;
    let now = now_ms();
    for d in defs {
        store
            .import_project(&d.id, &d.name, now)
            .map_err(|e| e.to_string())?;
        for f in &d.folders {
            if !super::folder_check::is_here(&f.box_, &server.host, here) {
                continue;
            }
            let Some((root, urls)) = workspace_remotes(&f.abs) else {
                continue;
            };
            for url in urls {
                let Some(norm) = normalise_remote(&url) else {
                    continue;
                };
                store
                    .link_repo(&d.id, &norm, now)
                    .map_err(|e| e.to_string())?;
                store
                    .record_checkout(&norm, here, &root, now)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    for s in stored_sessions(server).values() {
        if s.workspace_root.is_empty() {
            continue;
        }
        let Some((root, urls)) = workspace_remotes(&s.workspace_root) else {
            continue;
        };
        for url in urls {
            let Some(norm) = normalise_remote(&url) else {
                continue;
            };
            if store.repo_is_linked(&norm).map_err(|e| e.to_string())? {
                store
                    .record_checkout(&norm, here, &root, now)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    StoreView::of_store(&store)
}

fn gathered_or_refuse(stream: &mut TcpStream, server: &Server) -> Option<Gathered> {
    let mut projector = Projector::load(
        server.projects_file.as_deref(),
        &std::env::var("HOME").unwrap_or_default(),
        &seats::seat_host(),
    );
    if let Some(why) = &projector.error {
        api_error(stream, 500, "registry_unreadable", why);
        return None;
    }
    let view = match sync_store(server, &projector.defs, projector.here()) {
        Ok(v) => v,
        Err(why) => {
            api_error(stream, 500, "store_unreadable", &why);
            return None;
        }
    };
    projector.merge(&view);
    match gather(server, &projector, &view) {
        Ok(g) => Some(g),
        Err(why) => {
            api_error(stream, 500, "store_unreadable", &why);
            None
        }
    }
}

fn with_rooms_error(mut body: Value, rooms_error: &Option<String>) -> Value {
    if let Some(why) = rooms_error {
        body["rooms_error"] = json!(why);
    }
    body
}

/// Whether a list row is worth a line: registered, or with a folder to start in, or live.
fn shown(row: &Value) -> bool {
    row["registered"] == true
        || row["folders"].as_object().is_some_and(|f| !f.is_empty())
        || row["live"].as_u64().unwrap_or(0) > 0
}

/// `GET /v1/projects[?all=1]` (owner-only): every registered project and every auto-project a
/// session or seat is in, newest activity first. An auto-project with no folder and nothing live
/// is left out unless `all` is asked; `hidden` counts them.
pub fn list_route(stream: &mut TcpStream, server: &Server, all: bool) {
    let Some(g) = gathered_or_refuse(stream, server) else {
        return;
    };
    let every: Vec<Value> = g.buckets.iter().map(|(n, b)| b.row(n)).collect();
    let hidden = every.iter().filter(|r| !shown(r)).count();
    let mut rows: Vec<Value> = every.into_iter().filter(|r| all || shown(r)).collect();
    rows.sort_by(|a, b| {
        let at = |v: &Value| v["last_activity_ms"].as_i64().unwrap_or(0);
        at(b)
            .cmp(&at(a))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    reply::json(
        stream,
        200,
        None,
        &with_rooms_error(
            json!({ "projects": rows, "hidden": hidden }),
            &g.rooms_error,
        ),
    );
}

/// `GET /v1/projects/{name}` (owner-only): the list's row with its sessions, seats, rooms and
/// board rows in place of the counts of the first two.
pub fn one_route(stream: &mut TcpStream, server: &Server, name: &str) {
    let Some(g) = gathered_or_refuse(stream, server) else {
        return;
    };
    let b = g.buckets.get(name).or_else(|| {
        g.buckets
            .values()
            .find(|b| b.def.as_ref().is_some_and(|d| d.id == name))
    });
    let Some(b) = b else {
        return api_error(
            stream,
            404,
            "no_project",
            &format!("no project `{name}`; `GET /v1/projects` lists them"),
        );
    };
    let shown = b
        .def
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| name.to_string());
    match one_body(server, b, &shown, &g.rooms_error) {
        Ok(body) => reply::json(stream, 200, None, &body),
        Err(why) => api_error(stream, 500, "store_unreadable", &why),
    }
}

/// One project's row with its sessions, seats, rooms and board rows, and the packages that have a
/// change in it.
fn one_body(
    server: &Server,
    b: &Bucket,
    name: &str,
    rooms_error: &Option<String>,
) -> Result<Value, String> {
    let mut row = b.row(name);
    let rooms: Vec<Value> = row["boxes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|x| repos_of(x).map(move |r| (&x["box"], &r["key"])))
        .filter_map(|(b, key)| {
            key.as_str()
                .map(|k| json!({"room": format!("project/{k}"), "box": b}))
        })
        .collect();
    row["sessions"] = Value::Array(b.sessions.clone());
    row["seats"] = Value::Array(b.seats.clone());
    row["rooms"] = Value::Array(rooms);
    row["board"] = Value::Array(b.board.clone());
    let id = b.def.as_ref().map(|d| d.id.as_str()).unwrap_or(name);
    row["packages"] = Value::Array(super::packages::rows(server, Some(id))?);
    Ok(with_rooms_error(row, rooms_error))
}

/// A registry row "save as project" writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewRow {
    pub folders: BTreeMap<String, String>,
    pub repos: BTreeMap<String, Vec<String>>,
    pub prefer: Vec<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub engine: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    Invalid(String),
    Exists(String),
    Unreadable(String),
    Unwritable(String),
}

/// A name a registry row may carry: a bare TOML key, so the header reads as typed.
pub fn valid_name(name: &str) -> Result<(), String> {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || name.len() > 64 || !name.chars().all(bare) {
        return Err(format!(
            "project name `{name}`: 1-64 of letters, digits, `-` and `_`"
        ));
    }
    Ok(())
}

/// `text` with `[project.NAME]` appended. Everything already in the file - comments, `[scheduler]`,
/// schedule rows - is kept as written. `folders` gets each box's first repository, so a reader
/// that knows only `folders` finds one; `repos` lists the boxes that have more.
pub fn with_row(text: &str, name: &str, row: &NewRow, home: &str) -> Result<String, AddError> {
    use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, value};
    valid_name(name).map_err(AddError::Invalid)?;
    let repos = repos_by_box(&row.folders, &row.repos, home).map_err(AddError::Invalid)?;
    if repos.is_empty() {
        return Err(AddError::Invalid(format!(
            "project `{name}` names no folder"
        )));
    }
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| AddError::Unreadable(e.to_string()))?;
    let projects = doc
        .entry("project")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_mut()
        .ok_or_else(|| AddError::Unreadable("`project` is not a table".into()))?;
    if projects.contains_key(name) {
        return Err(AddError::Exists(format!(
            "project `{name}` is already registered"
        )));
    }
    let mut t = Table::new();
    let mut folders = InlineTable::new();
    let mut several = InlineTable::new();
    for (b, listed) in &repos {
        folders.insert(b, listed[0].as_str().into());
        if listed.len() > 1 {
            let listed: Array = listed.iter().map(String::as_str).collect();
            several.insert(b, listed.into());
        }
    }
    t["folders"] = value(folders);
    if !several.is_empty() {
        t["repos"] = value(several);
    }
    if !row.prefer.is_empty() {
        t["prefer"] = value(row.prefer.iter().map(String::as_str).collect::<Array>());
    }
    for (key, v) in [
        ("model", &row.model),
        ("mode", &row.mode),
        ("engine", &row.engine),
    ] {
        if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            t[key] = value(v);
        }
    }
    t["members"] = value(Array::from_iter(["operator"]));
    t.decor_mut().set_prefix("\n");
    projects.insert(name, Item::Table(t));
    let mut out = doc.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    // The file must still be one the reader takes, or nothing is written.
    parse(&out, home).map_err(AddError::Invalid)?;
    Ok(out)
}

/// One writer at a time in this process; the rename makes each write whole for every reader.
static REGISTRY_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Add a row to the registry at `path`, atomically: a temporary file beside it, synced, renamed.
pub fn add_row(path: &Path, name: &str, row: &NewRow, home: &str) -> Result<(), AddError> {
    use std::io::Write;
    let _guard = REGISTRY_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let (text, perms) = match std::fs::read_to_string(path) {
        Ok(t) => (t, std::fs::metadata(path).ok().map(|m| m.permissions())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), None),
        Err(e) => return Err(AddError::Unreadable(format!("{}: {e}", path.display()))),
    };
    let out = with_row(&text, name, row, home)?;
    let dir = path
        .parent()
        .ok_or_else(|| AddError::Unwritable(format!("{} has no folder", path.display())))?;
    let fail = |e: std::io::Error| AddError::Unwritable(format!("{}: {e}", path.display()));
    std::fs::create_dir_all(dir).map_err(fail)?;
    let tmp = dir.join(format!(".{REGISTRY_FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(out.as_bytes())?;
        if let Some(p) = perms {
            f.set_permissions(p)?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(fail)
}

/// The body of `PUT /v1/projects/{name}`.
fn new_row(body: &[u8]) -> Result<NewRow, String> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| format!("the body is not JSON: {e}"))?;
    let none = serde_json::Map::new();
    let table = |k: &str, shape: &str| match &v[k] {
        Value::Null => Ok(&none),
        Value::Object(o) => Ok(o),
        _ => Err(format!("`{k}` must be {shape}")),
    };
    if v["folders"].is_null() && v["repos"].is_null() {
        return Err(
            "`folders` or `repos` is required: {\"box\": \"path\"} or {\"box\": [\"path\"]}".into(),
        );
    }
    let path = |p: &Value| {
        p.as_str()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
    };
    let folders = table("folders", "{\"box\": \"path\"}")?
        .iter()
        .map(|(b, p)| match path(p) {
            Some(p) if !b.trim().is_empty() => Ok((b.trim().to_string(), p)),
            _ => Err(format!("`folders.{b}` must be a path")),
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let repos = table("repos", "{\"box\": [\"path\"]}")?
        .iter()
        .map(|(b, l)| {
            l.as_array()
                .filter(|l| !l.is_empty() && !b.trim().is_empty())
                .and_then(|l| l.iter().map(path).collect::<Option<Vec<_>>>())
                .map(|l| (b.trim().to_string(), l))
                .ok_or_else(|| format!("`repos.{b}` must be a list of paths"))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let prefer = match &v["prefer"] {
        Value::Null => Vec::new(),
        Value::Array(a) => a
            .iter()
            .map(|b| {
                b.as_str()
                    .map(str::to_string)
                    .ok_or("`prefer` is a list of box names")
            })
            .collect::<Result<_, _>>()?,
        _ => return Err("`prefer` is a list of box names".into()),
    };
    let text = |k: &str| match &v[k] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(format!("`{k}` must be a string")),
    };
    Ok(NewRow {
        folders,
        repos,
        prefer,
        model: text("model")?,
        mode: text("mode")?,
        engine: text("engine")?,
    })
}

/// `PUT /v1/projects/{name}` (owner-only): a new registry row. Each repository must be a
/// directory on its box, asked there; the row is written as the box spelled it back.
pub fn put_route(stream: &mut TcpStream, server: &Server, name: &str, body: &[u8]) {
    let Some(path) = server.projects_file.clone() else {
        return api_error(
            stream,
            500,
            "registry_unwritable",
            "this server reads no registry",
        );
    };
    let mut row = match new_row(body) {
        Ok(r) => r,
        Err(why) => return api_error(stream, 400, "invalid_project", &why),
    };
    if let Err(why) = valid_name(name) {
        return api_error(stream, 400, "invalid_project", &why);
    }
    let projector = Projector::of_server(server);
    if let Some(why) = &projector.error {
        return api_error(stream, 500, "registry_unreadable", why);
    }
    if projector.registered(name) {
        return api_error(
            stream,
            409,
            "project_exists",
            &format!("project `{name}` is already registered"),
        );
    }
    let here = projector.here().to_string();
    let mut repos: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let listed = row
        .repos
        .iter()
        .flat_map(|(b, l)| l.iter().map(move |f| (b, f)));
    for (box_, folder) in row.folders.iter().chain(listed) {
        let c = match super::folder_check::check(server, &here, box_, folder) {
            Ok(c) => c,
            Err(e) => return e.refuse(stream),
        };
        if !c.dir {
            return api_error(
                stream,
                400,
                "unknown_folder",
                &super::folder_check::missing(folder, &c),
            );
        }
        repos.entry(c.box_).or_default().push(folder.clone());
    }
    row.folders = BTreeMap::new();
    row.repos = repos;
    row.prefer = row
        .prefer
        .iter()
        .map(
            |b| match super::folder_check::is_here(b, &server.host, &here) {
                true => here.clone(),
                false => b.clone(),
            },
        )
        .collect();
    let home = std::env::var("HOME").unwrap_or_default();
    match add_row(&path, name, &row, &home) {
        Ok(()) => {}
        Err(AddError::Invalid(why)) => return api_error(stream, 400, "invalid_project", &why),
        Err(AddError::Exists(why)) => return api_error(stream, 409, "project_exists", &why),
        Err(AddError::Unreadable(why)) => {
            return api_error(stream, 500, "registry_unreadable", &why);
        }
        Err(AddError::Unwritable(why)) => {
            return api_error(stream, 500, "registry_unwritable", &why);
        }
    }
    let Some(g) = gathered_or_refuse(stream, server) else {
        return;
    };
    match g.buckets.get(name) {
        Some(b) => match one_body(server, b, name, &g.rooms_error) {
            Ok(body) => reply::json(stream, 201, None, &body),
            Err(why) => api_error(stream, 500, "store_unreadable", &why),
        },
        None => api_error(
            stream,
            500,
            "registry_unreadable",
            "the row written is not read back",
        ),
    }
}

/// What a project route refuses with: the HTTP status, the error code and the sentence.
type Refusal = (u16, &'static str, String);

fn store_unreadable(e: impl std::fmt::Display) -> Refusal {
    (500, "store_unreadable", e.to_string())
}

fn refuse(stream: &mut TcpStream, (status, code, why): Refusal) {
    api_error(stream, status, code, &why);
}

fn body_object(body: &[u8]) -> Result<serde_json::Map<String, Value>, Refusal> {
    let v: Value = serde_json::from_slice(body).map_err(|e| {
        (
            400u16,
            "invalid_project",
            format!("the body is not JSON: {e}"),
        )
    })?;
    match v {
        Value::Object(o) => Ok(o),
        _ => Err((
            400,
            "invalid_project",
            "the body must be a JSON object".into(),
        )),
    }
}

fn name_of_value(v: &Value) -> Result<String, Refusal> {
    let Some(s) = v.as_str() else {
        return Err((400, "invalid_project", "`name` must be a string".into()));
    };
    let name = s.trim().to_string();
    valid_name(&name).map_err(|why| (400u16, "invalid_project", why))?;
    Ok(name)
}

fn optional_string(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, Refusal> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_string())),
        _ => Err((400, "invalid_project", format!("`{key}` must be a string"))),
    }
}

fn remote_of(map: &serde_json::Map<String, Value>) -> Result<String, Refusal> {
    let raw = map
        .get("remote_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return Err((
            400,
            "invalid_remote",
            "`remote_url` is required: a git remote URL".into(),
        ));
    };
    normalise_remote(raw).ok_or_else(|| {
        (
            400,
            "invalid_remote",
            format!("`{raw}` is not a remote URL (want git@host:o/r or https://host/o/r)"),
        )
    })
}

fn find_project(store: &Store, key: &str) -> Result<ProjectRow, Refusal> {
    store
        .project_of(key)
        .map_err(store_unreadable)?
        .ok_or_else(|| {
            (
                404,
                "no_project",
                format!("no project `{key}`; `GET /v1/projects` lists them"),
            )
        })
}

fn unique_id(store: &Store, name: &str) -> Result<String, Refusal> {
    for n in 1..=9999u32 {
        let id = if n == 1 {
            name.to_string()
        } else {
            format!("{name}-{n}")
        };
        if store
            .project_by_id(&id)
            .map_err(store_unreadable)?
            .is_none()
        {
            return Ok(id);
        }
    }
    Err((409, "project_exists", format!("no free id for `{name}`")))
}

/// Answer with the project row a mutation wrote, read back through the same gather a GET uses.
fn reply_project(stream: &mut TcpStream, server: &Server, status: u16, id: &str) {
    let Some(g) = gathered_or_refuse(stream, server) else {
        return;
    };
    let b = g
        .buckets
        .values()
        .find(|b| b.def.as_ref().is_some_and(|d| d.id == id));
    let Some(b) = b else {
        return api_error(
            stream,
            500,
            "store_unreadable",
            "the project written is not read back",
        );
    };
    let name = b.def.as_ref().map(|d| d.name.clone()).unwrap_or_default();
    match one_body(server, b, &name, &g.rooms_error) {
        Ok(body) => reply::json(stream, status, None, &body),
        Err(why) => api_error(stream, 500, "store_unreadable", &why),
    }
}

/// `POST /v1/projects` (owner-only): a new store project. `{"name", "parent"?, "remote_url"?}`.
pub fn create_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    if let Err(r) = create(stream, server, body) {
        refuse(stream, r);
    }
}

fn create(stream: &mut TcpStream, server: &Server, body: &[u8]) -> Result<(), Refusal> {
    let map = body_object(body)?;
    let Some(name_value) = map.get("name") else {
        return Err((400, "invalid_project", "`name` is required".into()));
    };
    let name = name_of_value(name_value)?;
    let parent_key = optional_string(&map, "parent")?.filter(|s| !s.is_empty());
    let remote = map.get("remote_url").map(|_| remote_of(&map)).transpose()?;
    let store = project_store(server).map_err(store_unreadable)?;
    if store
        .project_by_name(&name)
        .map_err(store_unreadable)?
        .is_some()
    {
        return Err((
            409,
            "project_exists",
            format!("project `{name}` is already registered"),
        ));
    }
    let parent = match parent_key {
        Some(key) => {
            let p = store
                .project_of(&key)
                .map_err(store_unreadable)?
                .ok_or_else(|| {
                    (
                        404u16,
                        "no_parent",
                        format!("no parent project `{key}`; `GET /v1/projects` lists them"),
                    )
                })?;
            Some(p.id)
        }
        None => None,
    };
    let id = unique_id(&store, &name)?;
    let now = now_ms();
    store
        .create_project(&id, &name, parent.as_deref(), now)
        .map_err(store_unreadable)?;
    if let Some(url) = remote {
        store.link_repo(&id, &url, now).map_err(store_unreadable)?;
    }
    reply_project(stream, server, 201, &id);
    Ok(())
}

/// `PATCH /v1/projects/{id or name}` (owner-only): rename and/or nest. `{"name"?, "parent"?}`.
pub fn patch_route(stream: &mut TcpStream, server: &Server, key: &str, body: &[u8]) {
    if let Err(r) = patch(stream, server, key, body) {
        refuse(stream, r);
    }
}

fn patch(stream: &mut TcpStream, server: &Server, key: &str, body: &[u8]) -> Result<(), Refusal> {
    let map = body_object(body)?;
    if !map.contains_key("name") && !map.contains_key("parent") {
        return Err((
            400,
            "invalid_project",
            "send `name`, `parent`, or both".into(),
        ));
    }
    let store = project_store(server).map_err(store_unreadable)?;
    let p = find_project(&store, key)?;
    let now = now_ms();
    let new_name = match map.get("name") {
        Some(v) => {
            let n = name_of_value(v)?;
            if store
                .project_by_name(&n)
                .map_err(store_unreadable)?
                .is_some_and(|o| o.id != p.id)
            {
                return Err((
                    409,
                    "project_exists",
                    format!("a project is already named `{n}`"),
                ));
            }
            Some(n)
        }
        None => None,
    };
    let new_parent = match map.get("parent") {
        // The guard above asks only that ONE of the two keys is present.
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) if s.trim().is_empty() => Some(None),
        Some(Value::String(s)) => {
            let parent = store
                .project_of(s.trim())
                .map_err(store_unreadable)?
                .ok_or_else(|| {
                    (
                        404u16,
                        "no_parent",
                        format!(
                            "no parent project `{}`; `GET /v1/projects` lists them",
                            s.trim()
                        ),
                    )
                })?;
            if store
                .project_parent_cycle(&p.id, &parent.id)
                .map_err(store_unreadable)?
            {
                return Err((
                    400,
                    "project_cycle",
                    format!(
                        "project `{}` cannot be under `{}`: one is the other's ancestor",
                        p.name, parent.name
                    ),
                ));
            }
            Some(Some(parent.id))
        }
        Some(_) => {
            return Err((
                400,
                "invalid_project",
                "`parent` must be a project name or id, or null".into(),
            ));
        }
    };
    if let Some(name) = new_name {
        store
            .rename_project(&p.id, &name, now)
            .map_err(store_unreadable)?;
    }
    if let Some(parent) = new_parent {
        store
            .set_project_parent(&p.id, parent.as_deref(), now)
            .map_err(store_unreadable)?;
    }
    reply_project(stream, server, 200, &p.id);
    Ok(())
}

/// `POST` (link) or `DELETE` (unlink) `/v1/projects/{id or name}/repos` (owner-only), a body of
/// `{"remote_url": "..."}`. The remote is stored in its canonical `host/path` spelling.
pub fn repo_link_route(
    stream: &mut TcpStream,
    server: &Server,
    key: &str,
    body: &[u8],
    link: bool,
) {
    if let Err(r) = repo_link(stream, server, key, body, link) {
        refuse(stream, r);
    }
}

fn repo_link(
    stream: &mut TcpStream,
    server: &Server,
    key: &str,
    body: &[u8],
    link: bool,
) -> Result<(), Refusal> {
    let map = body_object(body)?;
    let url = remote_of(&map)?;
    let store = project_store(server).map_err(store_unreadable)?;
    let p = find_project(&store, key)?;
    if link {
        store
            .link_repo(&p.id, &url, now_ms())
            .map_err(store_unreadable)?;
    } else if !store.unlink_repo(&p.id, &url).map_err(store_unreadable)? {
        return Err((
            404,
            "no_repo_link",
            format!("project `{}` does not link `{url}`", p.name),
        ));
    }
    reply_project(stream, server, 200, &p.id);
    Ok(())
}

/// The project a repository of this box is in: what a package's change is recorded under.
pub fn name_of_repo(repo: &str) -> String {
    let here = seats::seat_host();
    let home = std::env::var("HOME").unwrap_or_default();
    Projector::load(default_registry().as_deref(), &home, &here)
        .of_place(&here, repo)
        .name
}

/// The registry this box's head-api reads: `~/.config/letibot/projects.toml`.
pub fn default_registry() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join(REGISTRY_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/u";

    fn projector(text: &str) -> Projector {
        Projector {
            defs: parse(text, HOME).expect("parses"),
            error: None,
            home: HOME.into(),
            here: "lab2x1".into(),
        }
    }

    const REG: &str = r#"
[project.stroppy]
folders = { lab1x1 = "~/Projects/stroppy", lab1x2 = "/home/u/Projects/stroppy/" }
prefer = ["lab1x2"]
model = "darwin"

[project.fleet]
folders = { lab2x1 = "~" }

[project.letibot]
folders = { lab2x1 = "~/Projects/letibot" }
"#;

    #[test]
    fn boxes_are_candidates_in_preference_order() {
        let p = projector(REG);
        let s = p.defs.iter().find(|d| d.name == "stroppy").unwrap();
        let order: Vec<&str> = s.folders.iter().map(|f| f.box_.as_str()).collect();
        assert_eq!(order, ["lab1x2", "lab1x1"]);
        assert_eq!(s.folders[0].abs, "/home/u/Projects/stroppy");
        assert_eq!(s.folders[1].abs, "/home/u/Projects/stroppy");
    }

    #[test]
    fn a_folder_belongs_to_the_deepest_project_and_home_holds_only_itself() {
        let p = projector(REG);
        let hit = p.of_place("lab2x1", "/home/u/Projects/letibot/worktrees/x");
        assert_eq!((hit.name.as_str(), hit.registered), ("letibot", true));
        assert_eq!(p.of_place("lab2x1", "/home/u").name, "fleet");
        let other = p.of_place("lab2x1", "/home/u/Projects/rano");
        assert_eq!((other.name.as_str(), other.registered), ("rano", false));
        // The same folder on a box the project has no folder on is not the project.
        let elsewhere = p.of_place("lab9", "/home/u/Projects/letibot");
        assert_eq!(elsewhere.name, "letibot@lab9");
        assert!(!elsewhere.registered);
    }

    #[test]
    fn a_worktree_of_an_unnamed_repository_is_labelled_by_the_repository() {
        let p = projector("");
        assert_eq!(
            p.of_place("b", "/home/u/Projects/rano/worktrees/fix-1")
                .name,
            "rano"
        );
    }

    #[test]
    fn a_package_clone_belongs_to_the_project_it_was_cut_from() {
        let dir = std::env::temp_dir().join(format!("projects-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("Projects/demo");
        let clone = dir.join("cache/gc/box/s-1/wt/fix");
        let gone = dir.join("cache/firecode/s-2");
        for d in [&repo, &clone, &gone] {
            std::fs::create_dir_all(d).unwrap();
        }
        let gitdir = |name: &str| format!("gitdir: {}/.git/worktrees/{name}\n", repo.display());
        std::fs::write(clone.join(".git"), gitdir("fix")).unwrap();
        // A copy whose worktree was pruned still names its repository.
        std::fs::write(gone.join(".git"), gitdir("pruned")).unwrap();
        let p = projector(&format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            repo.display()
        ));
        for folder in [&clone, &gone] {
            let hit = p.of_place("lab2x1", &folder.display().to_string());
            assert_eq!((hit.name.as_str(), hit.registered), ("demo", true));
        }
        let auto = projector("").of_place("lab2x1", &clone.display().to_string());
        assert_eq!((auto.name.as_str(), auto.registered), ("demo", false));
        // Placed on another box, the clone is still the repository it names, cut on this box.
        let far = p.of_place("lab9", &clone.display().to_string());
        assert_eq!((far.name.as_str(), far.registered), ("demo", true));
        // A folder that is no clone carries no origin, so its own label is all there is to say.
        let plain = dir.join("cache/gc/box/s-3/wt/plain");
        std::fs::create_dir_all(&plain).unwrap();
        let plain_hit = p.of_place("lab1x2", &plain.display().to_string());
        assert_eq!(
            (plain_hit.name.as_str(), plain_hit.registered),
            ("plain", false)
        );
        assert_eq!(clone_origin(&repo.display().to_string()), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A package session placed on another box keeps this box's workspace path in its row, so the
    /// clone's `.git` file still names the repository whose project it belongs to.
    #[test]
    fn a_package_placed_on_another_box_belongs_to_its_origin_projects_project() {
        let dir = std::env::temp_dir().join(format!("projects-placed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("Projects/demo");
        let clone = dir.join("cache/gc/lab2x1/s-2/wt/fix");
        for d in [&repo, &clone] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            clone.join(".git"),
            format!("gitdir: {}/.git/worktrees/fix\n", repo.display()),
        )
        .unwrap();
        let p = projector(&format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            repo.display()
        ));
        let hit = p.of_place("lab1x2", &clone.display().to_string());
        assert_eq!((hit.name.as_str(), hit.registered), ("demo", true));
        // With no registry row it is the repository's own project, not the clone folder's.
        let auto = projector("").of_place("lab1x2", &clone.display().to_string());
        assert_eq!((auto.name.as_str(), auto.registered), ("demo", false));
        assert_eq!(auto.box_, "lab2x1", "the origin repository is this box's");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_registry_that_prefers_a_box_it_has_no_folder_on_is_refused() {
        let bad = "[project.x]\nfolders = { a = \"/x\" }\nprefer = [\"b\"]\n";
        assert!(parse(bad, HOME).unwrap_err().contains("`b`"));
        assert!(parse("[project.x]\n", HOME).is_err());
        assert!(parse("[project.\"a/b\"]\nfolders = { a = \"/x\" }\n", HOME).is_err());
    }

    /// The scheduler's rows ride in the same file; this reader must not refuse them.
    #[test]
    fn schedule_rows_and_the_scheduler_table_are_ignored_here() {
        let text = "[scheduler]\nhub = \"lab2x1\"\n\n[project.x]\nfolders = { a = \"/x\" }\n\n\
                    [project.x.schedule.nightly]\nwhen = \"cron 0 2 * * *\"\n\
                    run = { command = [\"true\"], box = \"a\" }\n";
        let defs = parse(text, HOME).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "x");
    }

    #[test]
    fn a_missing_registry_is_no_named_projects() {
        let p = Projector::load(Some(Path::new("/nonexistent/projects.toml")), HOME, "h");
        assert!(p.defs.is_empty());
        assert!(p.error.is_none());
    }

    #[test]
    fn a_linked_box_seat_is_placed_by_the_label_in_its_line() {
        let p = projector(REG);
        let row = json!({
            "seat_id": "lab1x1/cc-1",
            "id": "lab1x1/cc-1",
            "project": "",
            "label": "cc (lab1x1/cc-1, stroppy, main) - tpcc",
        });
        let hit = p.of_who_row(&row, &HashMap::new()).unwrap();
        assert_eq!(
            (hit.name.as_str(), hit.box_.as_str()),
            ("stroppy", "lab1x1")
        );
        assert_eq!(label_in_line("x (id, , b) - t"), None);
    }

    const LIVE_SHAPE: &str = r#"[scheduler]
hub = "lab2x1"

# Projects registry. One [project.NAME] per project.
# Reserved, not read yet: `lake = true`.

[project.letibot]
folders = { lab2x1 = "~/Projects/letibot" }  # the source of truth
prefer = ["lab2x1"]
mode = "automode"

# Nightly cleanup.
[project.letibot.schedule.gc-targets]
when = "cron 30 4 * * *"
run = { command = ["letibot", "gc", "--targets"], box = ["lab1x1", "lab2x1"] }
deadline = "1h"
"#;

    fn row(folders: &[(&str, &str)]) -> NewRow {
        NewRow {
            folders: folders
                .iter()
                .map(|(b, p)| (b.to_string(), p.to_string()))
                .collect(),
            repos: BTreeMap::new(),
            prefer: vec![folders[0].0.to_string()],
            model: Some("darwin".into()),
            mode: None,
            engine: Some("letibot".into()),
        }
    }

    /// Save as project appends one table; every byte already in the file stays where it was.
    #[test]
    fn a_new_row_keeps_comments_the_scheduler_and_schedule_rows() {
        let out = with_row(
            LIVE_SHAPE,
            "demo",
            &row(&[("lab1x2", "~/Projects/demo")]),
            HOME,
        )
        .expect("written");
        assert!(
            out.starts_with(LIVE_SHAPE),
            "the file as it was comes first:\n{out}"
        );
        let added = &out[LIVE_SHAPE.len()..];
        assert_eq!(
            added,
            "\n[project.demo]\nfolders = { lab1x2 = \"~/Projects/demo\" }\nprefer = [\"lab1x2\"]\n\
             model = \"darwin\"\nengine = \"letibot\"\nmembers = [\"operator\"]\n"
        );
        let defs = parse(&out, HOME).unwrap();
        assert_eq!(defs.len(), 2);
        let demo = defs.iter().find(|d| d.name == "demo").unwrap();
        assert_eq!(demo.folders[0].abs, "/home/u/Projects/demo");
        // The scheduler still reads its table and its row.
        let v: toml::Value = toml::from_str(&out).unwrap();
        assert_eq!(v["scheduler"]["hub"].as_str(), Some("lab2x1"));
        assert_eq!(
            v["project"]["letibot"]["schedule"]["gc-targets"]["deadline"].as_str(),
            Some("1h")
        );
    }

    #[test]
    fn a_new_row_is_refused_when_taken_or_malformed() {
        let r = row(&[("a", "/x")]);
        assert!(matches!(
            with_row(LIVE_SHAPE, "letibot", &r, HOME),
            Err(AddError::Exists(_))
        ));
        for bad in ["", "a/b", "a.b", "a b", "x@box"] {
            assert!(
                matches!(with_row("", bad, &r, HOME), Err(AddError::Invalid(_))),
                "{bad:?}"
            );
        }
        let mut stray = r.clone();
        stray.prefer = vec!["b".into()];
        assert!(matches!(
            with_row("", "x", &stray, HOME),
            Err(AddError::Invalid(_))
        ));
        assert!(matches!(
            with_row("", "x", &NewRow::default(), HOME),
            Err(AddError::Invalid(_))
        ));
        assert!(matches!(
            with_row("[x\n", "x", &r, HOME),
            Err(AddError::Unreadable(_))
        ));
        // An empty or missing file takes the first row.
        let first = with_row("", "x", &r, HOME).unwrap();
        assert_eq!(parse(&first, HOME).unwrap()[0].name, "x");
    }

    #[test]
    fn the_registry_is_replaced_whole_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("projects-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(REGISTRY_FILE);
        std::fs::write(&path, LIVE_SHAPE).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        add_row(&path, "demo", &row(&[("a", "/x")]), HOME).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with(LIVE_SHAPE) && text.contains("[project.demo]"),
            "{text}"
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(matches!(
            add_row(&path, "demo", &row(&[("a", "/x")]), HOME),
            Err(AddError::Exists(_))
        ));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "a refusal writes nothing"
        );
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file is left behind");
        // A registry that does not exist yet is created.
        let fresh = dir.join("sub").join(REGISTRY_FILE);
        add_row(&fresh, "x", &row(&[("a", "/x")]), HOME).unwrap();
        assert_eq!(
            parse(&std::fs::read_to_string(&fresh).unwrap(), HOME)
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two projects can share one folder label: the key the seat's own box sent is what decides,
    /// and the roster line's label is read only when the row carries no key.
    #[test]
    fn a_linked_box_seat_is_placed_by_its_project_key_where_its_label_is_ambiguous() {
        let reg = "[project.one]\nfolders = { lab1x1 = \"/elsewhere/one/demo\" }\n\
                   [project.two]\nfolders = { lab1x1 = \"/elsewhere/two/demo\" }\n";
        let p = projector(reg);
        let two = letibot_room::project_key("/elsewhere/two/demo");
        let keyed = json!({
            "seat_id": "lab1x1/cc-1",
            "id": "lab1x1/cc-1",
            "project": two,
            "label": "cc (lab1x1/cc-1, demo, main) - tpcc",
        });
        let hit = p.of_who_row(&keyed, &HashMap::new()).unwrap();
        assert_eq!(
            (hit.name.as_str(), hit.key.as_deref()),
            ("two", Some(two.as_str()))
        );
        assert_eq!(hit.folder.as_deref(), Some("/elsewhere/two/demo"));
        // No key: the ambiguous label is all there is, and it cannot say which of the two, so
        // it picks neither.
        let labelless = json!({
            "seat_id": "lab1x1/cc-2",
            "id": "lab1x1/cc-2",
            "project": "",
            "label": "cc (lab1x1/cc-2, demo, main) - tpcc",
        });
        let hit = p.of_who_row(&labelless, &HashMap::new()).unwrap();
        assert_eq!((hit.name.as_str(), hit.registered), ("demo", false));
        // A key no registry folder holds is trusted over the label: the seat is its own project.
        let unknown = json!({
            "seat_id": "lab1x1/cc-3",
            "id": "lab1x1/cc-3",
            "project": "0123456789ab",
            "label": "cc (lab1x1/cc-3, demo, main) - tpcc",
        });
        let hit = p.of_who_row(&unknown, &HashMap::new()).unwrap();
        assert_eq!(hit.name, "demo");
        assert!(
            !hit.registered,
            "no label guess at a registered project: {hit:?}"
        );
        assert_eq!(hit.key.as_deref(), Some("0123456789ab"));
    }

    const SPLIT: &str = r#"
[project.letibot]
folders = { lab2x1 = "~/Projects/letibot/letibot", arangodb1 = "~/Projects/letibot/letibot" }

[project.arangodb]
folders = { arangodb1 = "~/Projects/arangodb" }

[project.fleet]
folders = { lab2x1 = "~", arangodb1 = "~" }
"#;

    fn who(seat: &str, key: &str, label: &str) -> Value {
        json!({"seat_id": seat, "id": seat, "project": key, "label": label})
    }

    #[test]
    fn the_roster_line_names_the_repository_not_the_branch() {
        let cases = [
            ("lab1x1/s-1 (arangodb, ik/misest-log)", Some("arangodb")),
            ("nick (mac1/cc-1) (letibot, no branch)", Some("letibot")),
            ("cc (lab1x1/cc-1, stroppy, main) - tpcc", Some("stroppy")),
            ("x (a, b) - fix (c, d)", Some("a")),
            ("arangodb1/s-gatekeeper-1 (ik/misest-log)", None),
            ("arangodb1/s-1 (no branch)", None),
            ("nick (mac1/cc-1)", None),
            ("", None),
        ];
        for (line, want) in cases {
            assert_eq!(label_in_line(line).as_deref(), want, "{line}");
        }
    }

    #[test]
    fn a_seat_in_the_parent_of_a_checkout_is_that_checkouts_project() {
        let p = projector(SPLIT);
        let hit = p.of_place("lab2x1", "/home/u/Projects/letibot");
        assert_eq!((hit.name.as_str(), hit.registered), ("letibot", true));
        assert_eq!(
            hit.folder.as_deref(),
            Some("/home/u/Projects/letibot/letibot")
        );
        // A parent holding two projects' checkouts is neither's.
        let two = projector(
            "[project.a]\nfolders = { b = \"/p/a\" }\n[project.c]\nfolders = { b = \"/p/c\" }\n",
        );
        assert!(!two.of_place("b", "/p").registered);
        // Only a direct parent: a grandparent says nothing about which checkout.
        assert!(!p.of_place("lab2x1", "/home/u/Projects").registered);
        // Home holds only itself.
        assert_eq!(p.of_place("lab2x1", "/home/u").name, "fleet");
    }

    #[test]
    fn a_seat_keyed_by_the_parent_of_a_checkout_is_that_checkouts_project() {
        let p = projector(SPLIT);
        let key = letibot_room::project_key("/home/u/Projects/letibot");
        let row = who("lab2x1/cc-1", &key, "");
        let hit = p.of_who_row(&row, &HashMap::new()).expect("placed");
        assert_eq!((hit.name.as_str(), hit.registered), ("letibot", true));
    }

    /// An archived session can still hold a seat. Its key names a folder this store has seen, and
    /// that folder is placed like any other: inside the registered checkout, not `letibot@box`.
    #[test]
    fn a_seat_whose_session_is_not_listed_is_placed_by_the_folder_its_key_names() {
        let p = projector(REG);
        let ws = "/home/u/Projects/letibot/letibot";
        let mut stored = HashMap::new();
        stored.insert(
            "s-other".to_string(),
            StoredSession {
                id: "s-other".into(),
                title: None,
                model_id: "m".into(),
                dialect_sha: String::new(),
                workspace_root: ws.into(),
                owner: String::new(),
                role: None,
                parent_session_id: None,
                created_ms: 0,
                origin: None,
                transcript_id: None,
                items: 0,
                last_activity_ms: 0,
                last_item: None,
                context_tokens: None,
                context_cached: None,
                prefix_fingerprint: None,
                context_ledger: None,
                provider_choice: None,
                context_window: None,
                auto_compact_stood_down: None,
                nags_paused_until: None,
                lives_on: None,
                moved_ms: None,
                archived_ms: None,
                archived_reason: None,
                workspace_canon: None,
            },
        );
        let row = who("lab2x1/s-archived", &letibot_room::project_key(ws), "");
        let hit = p.of_who_row(&row, &stored).expect("placed");
        assert_eq!((hit.name.as_str(), hit.registered), ("letibot", true));
    }

    #[test]
    fn a_linked_seat_is_placed_by_its_repository_when_its_key_is_unknown() {
        let p = projector(SPLIT);
        // A worktree inside the arangodb checkout on arangodb1: its key is no registry folder's.
        let row = who(
            "arangodb1/s-1",
            "484cc0868da4",
            "arangodb1/s-1 (arangodb, ik/misest-log)",
        );
        let hit = p.of_who_row(&row, &HashMap::new()).expect("placed");
        assert_eq!((hit.name.as_str(), hit.registered), ("arangodb", true));
        // A box with no folder of the project still names it by the one project that repository is.
        let mac = who(
            "mac1/cc-1",
            "192de86bae13",
            "mac (mac1/cc-1) (letibot, no branch)",
        );
        let hit = p.of_who_row(&mac, &HashMap::new()).expect("placed");
        assert_eq!((hit.name.as_str(), hit.box_.as_str()), ("letibot", "mac1"));
    }

    #[test]
    fn a_seat_that_names_no_folder_and_no_repository_is_in_no_project() {
        let p = projector(SPLIT);
        for label in [
            "arangodb1/s-gatekeeper-011c15b43a6b (no branch)",
            "arangodb1/s-gatekeeper-8ac05ea39fac (ik/misest-log)",
        ] {
            let row = who("arangodb1/s-gatekeeper-x", "011c15b43a6b", label);
            assert!(p.of_who_row(&row, &HashMap::new()).is_none(), "{label}");
        }
    }

    #[test]
    fn the_list_leaves_out_auto_projects_with_no_folder_and_nothing_live() {
        assert!(shown(
            &json!({"registered": true, "folders": {}, "live": 0})
        ));
        assert!(shown(
            &json!({"registered": false, "folders": {"b": "/x"}, "live": 0})
        ));
        assert!(shown(
            &json!({"registered": false, "folders": {}, "live": 1})
        ));
        assert!(!shown(
            &json!({"registered": false, "folders": {}, "live": 0})
        ));
    }

    const TWO_REPOS: &str = r#"
[project.letibot]
folders = { lab1x1 = "~/Projects/letibot" }

[project.terminal]
repos = { lab2x1 = ["~/Projects/letibot/letibot", "~/Projects/rano/rano"] }
"#;

    fn json_row(p: &Projector, name: &str) -> Value {
        let def = p.defs.iter().find(|d| d.name == name).cloned();
        assert!(def.is_some(), "`{name}` is registered");
        let b = Bucket {
            def,
            ..Bucket::default()
        };
        b.row(name)
    }

    /// The keys this change adds, taken off again: what is left is the row a chat reads today.
    /// `retain` rather than `remove`: `Map::remove` swaps the row's LAST entry into the hole, and
    /// a reordered row is another string, which is what this compares.
    fn without_repos(mut row: Value) -> Value {
        const ADDED: [&str; 5] = ["repos", "id", "parent", "linked_repos", "checkouts"];
        row.as_object_mut()
            .unwrap()
            .retain(|k, _| !ADDED.contains(&k.as_str()));
        for b in row["boxes"].as_array_mut().unwrap() {
            b.as_object_mut().unwrap().retain(|k, _| k != "repos");
        }
        row
    }

    #[test]
    fn a_single_folder_row_reads_as_it_always_did_but_for_the_added_keys() {
        let p = projector(REG);
        let key = letibot_room::project_key("/home/u/Projects/stroppy");
        let want = json!({
            "name": "stroppy",
            "registered": true,
            "folders": {"lab1x2": "/home/u/Projects/stroppy/", "lab1x1": "~/Projects/stroppy"},
            "boxes": [
                {"box": "lab1x2", "folder": "/home/u/Projects/stroppy/",
                 "path": "/home/u/Projects/stroppy", "key": key, "rank": 0},
                {"box": "lab1x1", "folder": "~/Projects/stroppy",
                 "path": "/home/u/Projects/stroppy", "key": key, "rank": 1},
            ],
            "prefer": ["lab1x2", "lab1x1"],
            "keys": [key],
            "default_box": "lab1x2",
            "model": "darwin",
            "mode": null,
            "engine": null,
            "members": [],
            "sessions": 0,
            "live": 0,
            "seats": 0,
            "open_cards": 0,
            "open_rows": 0,
            "last_activity_ms": null,
        });
        let got = without_repos(json_row(&p, "stroppy"));
        assert_eq!(got.to_string(), want.to_string());
    }

    #[test]
    fn a_row_shows_every_repo_of_a_box_and_the_box_once() {
        let row = json_row(&projector(TWO_REPOS), "terminal");
        let letibot = letibot_room::project_key("/home/u/Projects/letibot/letibot");
        let rano = letibot_room::project_key("/home/u/Projects/rano/rano");
        assert_eq!(
            row["folders"],
            json!({"lab2x1": "~/Projects/letibot/letibot"})
        );
        assert_eq!(
            row["repos"],
            json!({"lab2x1": ["~/Projects/letibot/letibot", "~/Projects/rano/rano"]})
        );
        assert_eq!(
            row["boxes"],
            json!([{
                "box": "lab2x1", "folder": "~/Projects/letibot/letibot",
                "path": "/home/u/Projects/letibot/letibot", "key": letibot, "rank": 0,
                "repos": [
                    {"folder": "~/Projects/letibot/letibot",
                     "path": "/home/u/Projects/letibot/letibot", "key": letibot},
                    {"folder": "~/Projects/rano/rano",
                     "path": "/home/u/Projects/rano/rano", "key": rano},
                ],
            }])
        );
        assert_eq!(row["prefer"], json!(["lab2x1"]));
        let keys: BTreeSet<&str> = [letibot.as_str(), rano.as_str()].into();
        assert_eq!(row["keys"], json!(keys));
        // A row of one folder says it in the same shape.
        let single = json_row(&projector(TWO_REPOS), "letibot");
        assert_eq!(single["repos"], json!({"lab1x1": ["~/Projects/letibot"]}));
    }

    #[test]
    fn every_repo_of_a_box_is_the_projects() {
        let p = projector(TWO_REPOS);
        for repo in ["letibot/letibot", "rano/rano"] {
            let abs = format!("/home/u/Projects/{repo}");
            let hit = p.of_place("lab2x1", &format!("{abs}/crates"));
            assert_eq!(
                (hit.name.as_str(), hit.folder.as_deref()),
                ("terminal", Some(abs.as_str()))
            );
            assert!(p.names_folder("lab2x1", &format!("~/Projects/{repo}")));
            let key = letibot_room::project_key(&abs);
            let keyed = who("lab2x1/cc-1", &key, "");
            let hit = p.of_who_row(&keyed, &HashMap::new()).expect("placed");
            assert_eq!(
                (hit.name.as_str(), hit.folder.as_deref()),
                ("terminal", Some(abs.as_str()))
            );
        }
        // With only the roster line to go by, the repository it names is the folder.
        let row = who("lab2x1/cc-2", "", "cc (lab2x1/cc-2) (rano, main)");
        let hit = p.of_who_row(&row, &HashMap::new()).expect("placed");
        assert_eq!(
            (hit.name.as_str(), hit.folder.as_deref()),
            ("terminal", Some("/home/u/Projects/rano/rano"))
        );
        // The parent of two of one project's repos is that project, at the first of them.
        let side = projector("[project.x]\nrepos = { b = [\"/p/two\", \"/p/one\"] }\n");
        let hit = side.of_place("b", "/p");
        assert_eq!(
            (hit.name.as_str(), hit.folder.as_deref()),
            ("x", Some("/p/two"))
        );
    }

    #[test]
    fn folders_name_a_boxs_first_repo_and_repos_add_to_it() {
        let p = projector(
            "[project.x]\nfolders = { a = \"~/one\", b = \"/b\" }\n\
             repos = { a = [\"/two\", \"/home/u/one/\"], c = [\"/c\"] }\nprefer = [\"c\"]\n",
        );
        let got: Vec<(&str, &str)> = p.defs[0]
            .folders
            .iter()
            .map(|f| (f.box_.as_str(), f.abs.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("c", "/c"),
                ("a", "/home/u/one"),
                ("a", "/two"),
                ("b", "/b")
            ]
        );
        for bad in [
            "repos = { a = [] }",
            "repos = { a = [\" \"] }",
            "folders = { a = \"/x\" }\nrepos = { a = [] }",
            "repos = { a = \"/x\" }",
        ] {
            assert!(
                parse(&format!("[project.x]\n{bad}\n"), HOME).is_err(),
                "{bad}"
            );
        }
    }

    /// `folders` keeps each box's first repo, so a reader that knows only it still finds one.
    #[test]
    fn a_put_body_writes_repos_beside_the_first_folder() {
        let write = |body: Value| {
            let row = new_row(body.to_string().as_bytes()).expect("a row");
            with_row("", "x", &row, HOME).expect("written")
        };
        assert_eq!(
            write(json!({"repos": {"a": ["~/one", "/two", "/home/u/one"], "b": ["/b"]}})),
            "\n[project.x]\nfolders = { a = \"~/one\", b = \"/b\" }\n\
             repos = { a = [\"~/one\", \"/two\"] }\nmembers = [\"operator\"]\n"
        );
        assert_eq!(
            write(json!({"folders": {"a": "/one"}, "repos": {"a": ["/two"]}})),
            "\n[project.x]\nfolders = { a = \"/one\" }\n\
             repos = { a = [\"/one\", \"/two\"] }\nmembers = [\"operator\"]\n"
        );
        for bad in [
            json!({}),
            json!({"repos": ["/x"]}),
            json!({"repos": {"a": "/x"}}),
            json!({"repos": {"a": []}}),
            json!({"repos": {"a": [1]}}),
            json!({"folders": {"a": "/x"}, "repos": {"a": [" "]}}),
        ] {
            assert!(new_row(bad.to_string().as_bytes()).is_err(), "{bad}");
        }
    }

    /// `letibot --config-reference projects.toml` lists the keys this reads, with values it takes.
    #[test]
    fn the_reference_lists_the_row_this_reads() {
        use letibot_config_ref::{files::PROJECTS, probe};
        let t = PROJECTS.table("project.<name>").unwrap();
        let read = probe::serde_fields::<RawDef>().unwrap();
        let read: BTreeSet<&str> = read.iter().copied().collect();
        assert_eq!(probe::keys_of(t), read);
        for k in t.keys {
            let folder = match k.key {
                "folders" | "repos" => "",
                _ => "folders = { lab2x1 = \"/x\" }\n",
            };
            let doc = format!("[project.x]\n{folder}{} = {}\n", k.key, k.example);
            assert!(parse(&doc, HOME).is_ok(), "{doc}");
        }
    }

    /// A workspace's repository and remotes: a plain checkout, a subfolder of one, and a package
    /// clone whose `.git` file names its origin repository's config.
    #[test]
    fn a_worktree_reads_the_git_remote_of_its_repository() {
        let dir = std::env::temp_dir().join(format!("projects-remotes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("Projects/demo");
        let sub = repo.join("crates");
        let clone = dir.join("cache/gc/box/s-1/wt/fix");
        for d in [&sub, &clone] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = git@github.com:o/demo.git\n\turl = https://github.com/o/mirror\n",
        )
        .unwrap();
        std::fs::write(
            clone.join(".git"),
            format!("gitdir: {}/.git/worktrees/fix\n", repo.display()),
        )
        .unwrap();
        let want = vec![
            "git@github.com:o/demo.git".to_string(),
            "https://github.com/o/mirror".to_string(),
        ];
        for (workspace, root) in [
            (repo.display().to_string(), repo.display().to_string()),
            (sub.display().to_string(), repo.display().to_string()),
            (clone.display().to_string(), repo.display().to_string()),
        ] {
            let (read, urls) =
                workspace_remotes(&workspace).unwrap_or_else(|| panic!("{workspace}"));
            assert_eq!(
                (read.as_str(), urls),
                (root.as_str(), want.clone()),
                "{workspace}"
            );
        }
        let bare = dir.join("plain");
        std::fs::create_dir_all(&bare).unwrap();
        assert!(workspace_remotes(&bare.display().to_string()).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The store's projects fold into the toml defs by id: a rename wins, a store-only project
    /// arrives with its checkouts as folders, and checkouts dedup by (box, path).
    #[test]
    fn a_store_project_merges_into_the_projector_by_id() {
        let mut p = projector("[project.a]\nfolders = { lab2x1 = \"/w/a\" }\n");
        let row = |id: &str, name: &str, parent: Option<&str>| ProjectRow {
            id: id.into(),
            name: name.into(),
            parent: parent.map(str::to_string),
            created_ms: 1,
            updated_ms: 2,
        };
        let remote = "github.com/o/new";
        let view = StoreView {
            projects: vec![row("a", "renamed", None), row("b", "beta", Some("a"))],
            links: vec![
                ProjectRepoLink {
                    project: "b".into(),
                    remote_url: remote.into(),
                    created_ms: 1,
                },
                ProjectRepoLink {
                    project: "b".into(),
                    remote_url: "github.com/o/other".into(),
                    created_ms: 1,
                },
            ],
            checkouts: vec![
                RepoCheckout {
                    remote_url: remote.into(),
                    box_: "lab2x1".into(),
                    path: "/w/new".into(),
                    seen_ms: 5,
                },
                RepoCheckout {
                    remote_url: remote.into(),
                    box_: "lab2x1".into(),
                    path: "/w/new".into(),
                    seen_ms: 9,
                },
            ],
        };
        assert_eq!(view.checkouts_of("b").len(), 1);
        assert!(view.checkouts_of("a").is_empty());
        assert_eq!(
            view.repos_of("b"),
            ["github.com/o/new", "github.com/o/other"]
        );
        p.merge(&view);
        let a = p.defs.iter().find(|d| d.id == "a").unwrap();
        assert_eq!((a.name.as_str(), a.parent.clone()), ("renamed", None));
        assert_eq!(a.folders.len(), 1, "the toml folder is kept");
        let b = p.defs.iter().find(|d| d.id == "b").unwrap();
        assert_eq!((b.name.as_str(), b.parent.as_deref()), ("beta", Some("a")));
        assert_eq!(b.folders.len(), 1);
        assert_eq!(
            (b.folders[0].abs.as_str(), b.folders[0].box_.as_str()),
            ("/w/new", "lab2x1")
        );
        assert_eq!(p.of_place("lab2x1", "/w/new/crate").name, "beta");
    }
}
