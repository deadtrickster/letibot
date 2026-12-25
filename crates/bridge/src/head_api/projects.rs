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

fn label_of(folder: &str, home: &str) -> String {
    if !home.is_empty() && folder == home.trim_end_matches('/') {
        return "~".into();
    }
    Path::new(folder)
        .file_name()
        .map_or_else(|| folder.to_string(), |n| n.to_string_lossy().to_string())
}

/// The repository label in a linked box's roster line: `nick (id, label, branch) - task`.
fn label_in_line(line: &str) -> Option<String> {
    let open = line.find('(')?;
    let close = line[open..].find(')')? + open;
    let parts: Vec<&str> = line[open + 1..close].split(", ").collect();
    parts
        .get(1)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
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
                let inside = ws == f.abs
                    || (f.abs != self.home
                        && f.abs != "/"
                        && ws
                            .strip_prefix(f.abs.as_str())
                            .is_some_and(|r| r.starts_with('/')));
                if inside && best.is_none_or(|(_, b)| f.abs.len() > b.abs.len()) {
                    best = Some((d, f));
                }
            }
        }
        best
    }

    /// The project of a folder on a box: the registered folder holding it (the deepest one; a
    /// home folder holds only itself), else an auto-project. A package clone is its origin
    /// repository's project on this box, whichever box its tools run on: a session placed
    /// elsewhere keeps this box's workspace path in its row.
    pub fn of_place(&self, box_: &str, workspace: &str) -> Hit {
        let ws = workspace.trim_end_matches('/');
        // A clone's `.git` file names the repository it was cut from: that path is this box's,
        // so the registry row to match it against is this box's too.
        if let Some(origin) = clone_origin(ws) {
            let here = self.here.as_str();
            if let Some((d, f)) = self.deepest(here, &origin) {
                return Hit {
                    name: d.name.clone(),
                    registered: true,
                    box_: box_.to_string(),
                    folder: Some(f.abs.clone()),
                    key: Some(f.key.clone()),
                };
            }
            let root = project_root(&origin);
            return self.auto(
                label_of(root, &self.home),
                here,
                Some(root.to_string()),
                Some(letibot_room::project_key(root)),
            );
        }
        if let Some((d, f)) = self.deepest(box_, ws) {
            return Hit {
                name: d.name.clone(),
                registered: true,
                box_: box_.to_string(),
                folder: Some(f.abs.clone()),
                key: Some(f.key.clone()),
            };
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

    /// The registered folder holding `key`, the seat's own box first when several share it.
    fn folder_of_key(&self, key: &str, box_: &str) -> Option<(&Def, &Folder)> {
        let mut found: Option<(&Def, &Folder)> = None;
        for d in &self.defs {
            for f in d.folders.iter().filter(|f| f.key == key) {
                if found.is_none() || f.box_ == box_ {
                    found = Some((d, f));
                }
            }
        }
        found
    }

    /// The project of a coordinator `who` row: a local session by its stored folder, else the
    /// project key its own box sent, else - only for a box that sent none - the repository label its
    /// roster line names. A label is ambiguous where two projects share it; the key is not.
    pub fn of_who_row(&self, row: &Value, stored: &HashMap<String, StoredSession>) -> Option<Hit> {
        let box_ = seats::seat_box(row, &self.here);
        if let Some(s) = stored.get(&seats::session_of(row)) {
            return Some(self.of_place(&box_, &s.workspace_root));
        }
        let key = row["project"].as_str().unwrap_or("").trim();
        let label = label_in_line(row["label"].as_str().unwrap_or(""));
        if !key.is_empty() {
            if let Some((d, f)) = self.folder_of_key(key, &box_) {
                return Some(Hit {
                    name: d.name.clone(),
                    registered: true,
                    box_: box_.clone(),
                    folder: (f.box_ == box_).then(|| f.abs.clone()),
                    key: Some(key.to_string()),
                });
            }
            let from_store = stored
                .values()
                .map(|s| project_root(&s.workspace_root).to_string())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .find(|root| letibot_room::project_key(root) == key);
            let label = label.or_else(|| from_store.as_deref().map(|r| label_of(r, &self.home)));
            let label = label.unwrap_or_else(|| key.chars().take(8).collect());
            return Some(self.auto(label, &box_, from_store, Some(key.to_string())));
        }
        if let Some(label) = &label {
            let by_label = |same_box: bool| {
                self.defs.iter().find(|d| {
                    d.folders.iter().any(|f| {
                        (!same_box || f.box_ == box_) && label_of(&f.abs, &self.home) == *label
                    })
                })
            };
            if let Some(d) = by_label(true).or_else(|| by_label(false)) {
                return Some(Hit {
                    name: d.name.clone(),
                    registered: true,
                    box_: box_.clone(),
                    folder: d
                        .folders
                        .iter()
                        .find(|f| f.box_ == box_)
                        .map(|f| f.abs.clone()),
                    key: None,
                });
            }
        }
        label.map(|l| self.auto(l, &box_, None, None))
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

/// `GET /v1/projects` (owner-only): every registered project and every auto-project a session or
/// seat is in, newest activity first.
pub fn list_route(stream: &mut TcpStream, server: &Server) {
    let Some(g) = gathered_or_refuse(stream, server) else {
        return;
    };
    let mut rows: Vec<Value> = g.buckets.iter().map(|(n, b)| b.row(n)).collect();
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
        &with_rooms_error(json!({ "projects": rows }), &g.rooms_error),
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
    let mut row = b.row(name);
    let rooms: Vec<Value> = row["boxes"]
        .as_array()
        .into_iter()
        .flatten()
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
    reply::json(stream, 200, None, &with_rooms_error(row, &g.rooms_error));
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
        // No key: the ambiguous label is all there is, and it cannot say which of the two.
        let labelless = json!({
            "seat_id": "lab1x1/cc-2",
            "id": "lab1x1/cc-2",
            "project": "",
            "label": "cc (lab1x1/cc-2, demo, main) - tpcc",
        });
        assert_eq!(
            p.of_who_row(&labelless, &HashMap::new()).unwrap().name,
            "one"
        );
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
}
