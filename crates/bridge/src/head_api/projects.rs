//! Projects as a view: named folders across boxes from `projects.toml`, with sessions and seats
//! grouped by folder. Unnamed folders show as auto-projects; a project's boxes are ranked
//! candidates, not a home.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use letibot_room::SeatId;
use letibot_tokencore::store::{Archived, StoredSession};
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
    prefer: Vec<String>,
    default_box: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    engine: Option<String>,
    #[serde(default)]
    members: Vec<String>,
    /// The checkout inside the project folder that a package is cut from: the folder is a parent
    /// of several repositories. A reader that predates the key ignores it (`RawProject` in the
    /// scheduler does too), so an older daemon still parses the file.
    repo: Option<String>,
}

/// One folder of a registered project on one box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub box_: String,
    /// As the registry spells it, `~` and all.
    pub written: String,
    pub abs: String,
    pub key: String,
}

/// A registry row, its folders resolved and ordered best box first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    pub name: String,
    pub folders: Vec<Folder>,
    pub default_box: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub engine: Option<String>,
    pub members: Vec<String>,
    /// The checkout under the project's folder a package is cut from, when the row names one.
    pub repo: Option<String>,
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

/// Parse a registry. Boxes are ordered `prefer` first, then `default_box`, then by name.
pub fn parse(text: &str, home: &str) -> Result<Vec<Def>, String> {
    let raw: RawFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (name, d) in raw.project {
        let name = name.trim().to_string();
        if name.is_empty() || name.contains('/') || name.chars().any(char::is_control) {
            return Err(format!("project name {name:?}: one path segment, no `/`"));
        }
        if d.folders.is_empty() {
            return Err(format!("project `{name}` names no folder"));
        }
        for b in d.prefer.iter().chain(d.default_box.iter()) {
            if !d.folders.contains_key(b) {
                return Err(format!(
                    "project `{name}` prefers box `{b}` but has no folder there"
                ));
            }
        }
        let repo = d.repo.as_deref().map(|r| repo_name(r, &name)).transpose()?;
        let mut order: Vec<String> = Vec::new();
        for b in d
            .prefer
            .iter()
            .chain(d.default_box.iter())
            .chain(d.folders.keys())
        {
            if !order.contains(b) {
                order.push(b.clone());
            }
        }
        let folders = order
            .into_iter()
            .map(|b| {
                let written = d.folders[&b].clone();
                let abs = expand(&written, home);
                Folder {
                    key: letibot_room::project_key(&abs),
                    box_: b,
                    written,
                    abs,
                }
            })
            .collect();
        out.push(Def {
            name,
            folders,
            default_box: d.default_box,
            model: d.model,
            mode: d.mode,
            engine: d.engine,
            members: d.members,
            repo,
        });
    }
    Ok(out)
}

/// One path segment, as a `repo` names a checkout under a project's folder:
/// `repo = "eventing-rabbitmq"` names `~/Projects/knative/eventing-rabbitmq`. Anything that could
/// climb out of the folder, or name nothing, is refused with the reason.
pub(super) fn one_segment(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    let mut parts = Path::new(name).components();
    let one =
        matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none();
    if one && !name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Ok(name.to_string());
    }
    Err(format!(
        "one path segment (`repo = \"eventing-rabbitmq\"`), not {raw:?}"
    ))
}

/// A registry row's `repo`, checked: the reason is said by the project and the key, since the file
/// is the operator's to edit and the row is where they look.
fn repo_name(raw: &str, project: &str) -> Result<String, String> {
    one_segment(raw).map_err(|why| format!("project `{project}`: `repo` names a checkout, {why}"))
}

/// One repository a package may be cut from, as a start's `repo` names it: a directory under the
/// project's folder holding a `.git` - a checkout, or a linked worktree whose `.git` is a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub name: String,
    pub path: String,
    worktree: bool,
}

impl Checkout {
    /// A linked worktree (a `.git` file naming another checkout's `worktrees/`), not a clone.
    pub fn is_worktree(&self) -> bool {
        self.worktree
    }

    /// As a project page lists it, with the box the path is on.
    pub fn json(&self, box_: &str) -> Value {
        json!({ "box": box_, "name": self.name, "path": self.path })
    }
}

/// Whether `folder` is a git checkout: a `.git` directory (a clone) or a `.git` file (a linked
/// worktree). Read as a path and not asked of git, so a folder that is gone is no checkout either.
pub(super) fn is_checkout(folder: &str) -> bool {
    Path::new(folder).join(".git").exists()
}

/// The checkouts directly under `folder`, in name order. A folder that is itself a checkout lists
/// none: its subfolders are its own tree, and a start there sends no `repo`. So does a folder that
/// is not there or cannot be read - nothing to offer is not a refusal here.
pub fn checkouts_under(folder: &str) -> Vec<Checkout> {
    if is_checkout(folder) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut out: Vec<Checkout> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_dir() {
                return None;
            }
            let git = path.join(".git");
            let worktree = git.is_file();
            (worktree || git.is_dir()).then(|| Checkout {
                name: e.file_name().to_string_lossy().to_string(),
                path: path.display().to_string(),
                worktree,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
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
        Projector::load(
            server.projects_file.as_deref(),
            &std::env::var("HOME").unwrap_or_default(),
            &seats::seat_host(),
        )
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
                        _ => found = Some((d, f)),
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

    fn of_label(&self, d: &Def, box_: &str, key: Option<String>) -> Hit {
        let f = d.folders.iter().find(|f| f.box_ == box_);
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
            Some(d) => self.of_label(d, &box_, key),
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

    /// `[{box, folder, key, rank}]`, best candidate first.
    fn boxes(&self) -> Vec<Value> {
        match &self.def {
            Some(d) => d
                .folders
                .iter()
                .enumerate()
                .map(|(i, f)| json!({"box": f.box_, "folder": f.written, "path": f.abs, "key": f.key, "rank": i}))
                .collect(),
            None => self
                .seen
                .iter()
                .enumerate()
                .map(|(i, (b, (folder, key)))| json!({"box": b, "folder": folder, "path": folder, "key": key, "rank": i}))
                .collect(),
        }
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
        let keys: BTreeSet<String> = boxes
            .iter()
            .filter_map(|b| b["key"].as_str().map(str::to_string))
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
        json!({
            "name": name,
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
            "repo": d.and_then(|d| d.repo.clone()),
            "sessions": self.sessions.len(),
            "live": self.sessions.iter().filter(|s| s["live"] == true).count(),
            "seats": self.seats.len(),
            "open_cards": self.sessions.iter().map(|s| s["open_cards"].as_u64().unwrap_or(0)).sum::<u64>(),
            "open_rows": open_rows,
            "last_activity_ms": (self.last_activity_ms > 0).then_some(self.last_activity_ms),
        })
    }
}

struct Gathered {
    buckets: BTreeMap<String, Bucket>,
    rooms_error: Option<String>,
}

fn gather(server: &Server, projector: &Projector) -> Result<Gathered, String> {
    let mut buckets: BTreeMap<String, Bucket> = projector
        .defs
        .iter()
        .map(|d| {
            (
                d.name.clone(),
                Bucket {
                    def: Some(d.clone()),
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

/// `/v1/projects` or `/v1/projects/{name}`: `Some(None)` for the list, `Some(Some(name))` for one.
pub fn route_of(path: &str) -> Option<Option<String>> {
    if path == PATH_PROJECTS {
        return Some(None);
    }
    let rest = path.strip_prefix(PATH_PROJECTS)?.strip_prefix('/')?;
    (!rest.is_empty() && !rest.contains('/')).then(|| Some(super::decode_segment(rest)))
}

fn gathered_or_refuse(stream: &mut TcpStream, server: &Server) -> Option<Gathered> {
    let projector = Projector::of_server(server);
    if let Some(why) = &projector.error {
        api_error(stream, 500, "registry_unreadable", why);
        return None;
    }
    match gather(server, &projector) {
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
    let Some(b) = g.buckets.get(name) else {
        return api_error(
            stream,
            404,
            "no_project",
            &format!("no project `{name}`; `GET /v1/projects` lists them"),
        );
    };
    reply::json(
        stream,
        200,
        None,
        &one_body(b, name, &g.rooms_error, &seats::seat_host()),
    );
}

/// One project's row with its sessions, seats, rooms and board rows, and the checkouts under its
/// folder on `here`: what a start's `repo` may name, this box being the one that can look.
fn one_body(b: &Bucket, name: &str, rooms_error: &Option<String>, here: &str) -> Value {
    let mut row = b.row(name);
    let boxes = row["boxes"].as_array().cloned().unwrap_or_default();
    let rooms: Vec<Value> = boxes
        .iter()
        .filter_map(|x| {
            x["key"]
                .as_str()
                .map(|k| json!({"room": format!("project/{k}"), "box": x["box"]}))
        })
        .collect();
    row["sessions"] = Value::Array(b.sessions.clone());
    row["seats"] = Value::Array(b.seats.clone());
    row["rooms"] = Value::Array(rooms);
    row["board"] = Value::Array(b.board.clone());
    // Only this box's folder is this box's to look under; another box's is listed by nobody here.
    let own: Vec<String> = boxes
        .iter()
        .filter(|x| x["box"] == here)
        .filter_map(|x| x["path"].as_str().map(str::to_string))
        .collect();
    row["repos"] = Value::Array(
        own.iter()
            .flat_map(|p| checkouts_under(p))
            .map(|c| c.json(here))
            .collect(),
    );
    with_rooms_error(row, rooms_error)
}

/// A registry row "save as project" writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewRow {
    pub folders: BTreeMap<String, String>,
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
/// schedule rows - is kept as written.
pub fn with_row(text: &str, name: &str, row: &NewRow, home: &str) -> Result<String, AddError> {
    use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, value};
    valid_name(name).map_err(AddError::Invalid)?;
    if row.folders.is_empty() {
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
    for (b, p) in &row.folders {
        folders.insert(b, p.as_str().into());
    }
    t["folders"] = value(folders);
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
    let folders = v["folders"]
        .as_object()
        .ok_or("`folders` is required: {\"box\": \"path\"}")?
        .iter()
        .map(|(b, p)| match p.as_str().map(str::trim) {
            Some(p) if !p.is_empty() && !b.trim().is_empty() => {
                Ok((b.trim().to_string(), p.to_string()))
            }
            _ => Err(format!("`folders.{b}` must be a path")),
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
        prefer,
        model: text("model")?,
        mode: text("mode")?,
        engine: text("engine")?,
    })
}

/// `PUT /v1/projects/{name}` (owner-only): a new registry row. Each folder must be a directory on
/// its box, asked there; the row is written as the box spelled it back.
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
    let mut folders = BTreeMap::new();
    for (box_, folder) in &row.folders {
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
        folders.insert(c.box_.clone(), folder.clone());
    }
    row.folders = folders;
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
        Some(b) => reply::json(
            stream,
            201,
            None,
            &one_body(b, name, &g.rooms_error, &seats::seat_host()),
        ),
        None => api_error(
            stream,
            500,
            "registry_unreadable",
            "the row written is not read back",
        ),
    }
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

    /// `repo` names the checkout inside a project folder that is a PARENT of several: the one a
    /// package is cut from. One path segment, and anything else refuses the file by name.
    #[test]
    fn a_repo_key_names_the_checkout_inside_a_parent_folder() {
        let defs = parse(
            "[project.knative]\nfolders = { lab2x1 = \"~/Projects/knative\" }\n\
             repo = \"eventing-rabbitmq\"\n\n[project.plain]\nfolders = { lab2x1 = \"/p\" }\n",
            HOME,
        )
        .unwrap();
        assert_eq!(defs[0].repo.as_deref(), Some("eventing-rabbitmq"));
        assert_eq!(
            defs[1].repo, None,
            "a row without the key names no checkout"
        );
        for bad in ["", "  ", "../x", "a/b", "/abs", "~/x", "a b", "."] {
            let err = parse(
                &format!("[project.knative]\nfolders = {{ lab2x1 = \"/p\" }}\nrepo = \"{bad}\"\n"),
                HOME,
            )
            .unwrap_err();
            assert!(
                err.contains("`repo`") && err.contains("knative"),
                "{bad:?}: {err}"
            );
        }
        assert!(
            parse(
                "[project.knative]\nfolders = { lab2x1 = \"/p\" }\nrepo = [\"a\"]\n",
                HOME
            )
            .is_err(),
            "one name, not a list"
        );
    }

    /// The checkouts under a project folder on this box, for the start form's picker: a directory
    /// with a `.git` (a checkout or a linked worktree), by name and in name order. A folder that is
    /// itself a checkout lists none, and neither does a folder that is not there.
    #[test]
    fn the_checkouts_under_a_folder_are_listed_by_name() {
        let dir = std::env::temp_dir().join(format!("projects-repos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let parent = dir.join("knative");
        for (name, git) in [
            ("eventing-rabbitmq", true),
            ("firecode", true),
            ("pr", false),
            ("zeta", true),
        ] {
            let child = parent.join(name);
            std::fs::create_dir_all(child.join(if git { ".git" } else { "src" })).unwrap();
        }
        // A plain file under the folder is no checkout, and a `.git` FILE is (a linked worktree).
        std::fs::write(parent.join("notes.md"), "x").unwrap();
        std::fs::create_dir_all(parent.join("alpha")).unwrap();
        std::fs::write(
            parent.join("alpha/.git"),
            "gitdir: /elsewhere/.git/worktrees/alpha\n",
        )
        .unwrap();
        let repos = checkouts_under(&parent.display().to_string());
        let names: Vec<(&str, bool)> = repos
            .iter()
            .map(|c| (c.name.as_str(), c.is_worktree()))
            .collect();
        assert_eq!(
            names,
            [
                ("alpha", true),
                ("eventing-rabbitmq", false),
                ("firecode", false),
                ("zeta", false)
            ]
        );
        assert_eq!(
            repos[1].path,
            parent.join("eventing-rabbitmq").display().to_string()
        );
        // A folder that is itself a checkout offers nothing under it: the start sends no `repo`.
        std::fs::create_dir_all(parent.join(".git")).unwrap();
        assert!(
            checkouts_under(&parent.display().to_string()).is_empty(),
            "a checkout's subfolders are its own tree, not repositories to pick"
        );
        assert!(checkouts_under(&dir.join("nowhere").display().to_string()).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The project row carries the registry's `repo`, `null` without one, and the one project's
    /// page lists what a start may name under its folder on this box.
    #[test]
    fn a_project_row_carries_its_repo_and_its_page_the_checkouts_under_it() {
        let dir = std::env::temp_dir().join(format!("projects-row-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let parent = dir.join("knative");
        std::fs::create_dir_all(parent.join("eventing-rabbitmq/.git")).unwrap();
        let defs = parse(
            &format!(
                "[project.knative]\nfolders = {{ h = \"{}\" }}\nrepo = \"eventing-rabbitmq\"\n",
                parent.display()
            ),
            "/home/u",
        )
        .unwrap();
        let b = Bucket {
            def: Some(defs[0].clone()),
            ..Bucket::default()
        };
        assert_eq!(b.row("knative")["repo"], json!("eventing-rabbitmq"));
        let one = one_body(&b, "knative", &None, "h");
        assert_eq!(
            one["repos"],
            json!([{
                "box": "h",
                "name": "eventing-rabbitmq",
                "path": parent.join("eventing-rabbitmq").display().to_string(),
            }]),
            "{one}"
        );
        // Another box's folder is not this box's to list.
        assert_eq!(
            one_body(&b, "knative", &None, "elsewhere")["repos"],
            json!([])
        );
        // Without the key the list row says so, and a plain folder lists nothing.
        let plain = parse("[project.plain]\nfolders = { h = \"/p\" }\n", "/home/u").unwrap();
        let b = Bucket {
            def: Some(plain[0].clone()),
            ..Bucket::default()
        };
        assert_eq!(b.row("plain")["repo"], Value::Null);
        assert_eq!(one_body(&b, "plain", &None, "h")["repos"], json!([]));
        let _ = std::fs::remove_dir_all(dir);
    }
}
