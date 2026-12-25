//! A folder named by hand, checked on the box it names: the chat's "other folder" and the folders of
//! "save as project". This box reads its own disk; another box is asked over the start chain's ssh.

use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Server, api_error, json_body, projects, reply};

pub const PATH_FOLDERS_CHECK: &str = "/v1/folders/check";

/// How long one box is given to answer.
const CHECK_BOUND: Duration = Duration::from_secs(15);

/// What a folder is on its box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The registry's box name: this box's own name for `local`.
    pub box_: String,
    pub local: bool,
    /// Absolute and resolved on that box; `None` when it does not exist.
    pub path: Option<String>,
    pub dir: bool,
    pub git: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    Invalid(String),
    UnknownHost(String),
    Unreachable(String),
}

impl CheckError {
    pub fn refuse(&self, stream: &mut TcpStream) {
        match self {
            CheckError::Invalid(why) => api_error(stream, 400, "invalid_request", why),
            CheckError::UnknownHost(why) => api_error(stream, 400, "unknown_host", why),
            CheckError::Unreachable(why) => api_error(stream, 502, "host_unreachable", why),
        }
    }
}

/// A path a box can resolve alone: absolute, `~` or `~/...`, one line.
pub fn well_formed(folder: &str) -> Result<(), String> {
    let ok_start = folder.starts_with('/') || folder == "~" || folder.starts_with("~/");
    if !ok_start || folder.len() > 4096 || folder.chars().any(char::is_control) {
        return Err(format!(
            "`{folder}` is not a folder a box can resolve: an absolute path, `~` or `~/...`"
        ));
    }
    Ok(())
}

/// Whether `host` names this box: `local`, the server's host, or the seat host projects use.
pub fn is_here(host: &str, server_host: &str, here: &str) -> bool {
    host == "local" || host == server_host || host == here
}

/// This box's answer: `~` is this user's home, symlinks resolved, a git work tree found by its
/// `.git` at the folder or above.
pub fn check_here(folder: &str, home: &str, box_: &str) -> Checked {
    let abs = projects::expand(folder, home);
    let real = std::fs::canonicalize(&abs).ok();
    let dir = real.as_deref().is_some_and(Path::is_dir);
    let git = dir
        && real
            .as_deref()
            .is_some_and(|p| p.ancestors().any(|a| a.join(".git").exists()));
    Checked {
        box_: box_.to_string(),
        local: true,
        path: real
            .filter(|_| dir)
            .map(|p| p.display().to_string())
            .or(Some(abs)),
        dir,
        git,
    }
}

/// Check `folder` on `host`.
pub fn check(server: &Server, here: &str, host: &str, folder: &str) -> Result<Checked, CheckError> {
    well_formed(folder).map_err(CheckError::Invalid)?;
    if is_here(host, &server.host, here) {
        return Ok(check_here(
            folder,
            &std::env::var("HOME").unwrap_or_default(),
            here,
        ));
    }
    let hosts = letibot_tools::remote::Hosts::load();
    let Some(declared) = hosts.get(host) else {
        return Err(CheckError::UnknownHost(format!(
            "`{host}` is not a host `GET /v1/hosts` lists: name one of that list (`local` is \
             this box)"
        )));
    };
    let facts = letibot_tools::remote::folder_on(
        declared,
        None,
        letibot_tools::remote::Paths::from_env(),
        folder,
        CHECK_BOUND,
    )
    .map_err(|why| CheckError::Unreachable(format!("`{host}` could not be asked: {why}")))?;
    Ok(Checked {
        box_: host.to_string(),
        local: false,
        path: facts.path,
        dir: facts.dir,
        git: facts.git,
    })
}

/// The sentence for a folder that is not a directory on its box.
pub fn missing(folder: &str, c: &Checked) -> String {
    match c.local {
        true => format!("`{folder}` is not a folder on this box"),
        false => format!("`{folder}` is not a folder on `{}`", c.box_),
    }
}

/// `POST /v1/folders/check {host, folder}` (owner-only).
pub fn route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let field = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (Some(host), Some(folder)) = (field("host"), field("folder")) else {
        return api_error(
            stream,
            400,
            "invalid_request",
            "`host` and `folder` are required, e.g. {\"host\":\"local\",\"folder\":\"~/work\"}",
        );
    };
    let projector = projects::Projector::of_server(server);
    let c = match check(server, projector.here(), &host, &folder) {
        Ok(c) => c,
        Err(e) => return e.refuse(stream),
    };
    let hit = c
        .path
        .as_deref()
        .filter(|_| c.dir)
        .map(|p| projector.of_place(&c.box_, p));
    reply::json(
        stream,
        200,
        None,
        &json!({
            "host": host,
            "box": c.box_,
            "folder": folder,
            "path": c.path,
            "ok": c.dir,
            "dir": c.dir,
            "git": c.git,
            "project": hit.as_ref().map(|h| h.name.clone()),
            "registered": hit.as_ref().is_some_and(|h| h.registered),
            "why": (!c.dir).then(|| missing(&folder, &c)),
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_path_a_box_resolves_alone_is_well_formed() {
        for ok in ["/x", "~", "~/x"] {
            assert!(well_formed(ok).is_ok(), "{ok}");
        }
        for bad in ["x", "./x", "~x", "", "/a\nb"] {
            assert!(well_formed(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn this_box_answers_from_its_own_disk() {
        let dir = std::env::temp_dir().join(format!("folder-here-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let home = dir.display().to_string();
        let c = check_here("~/repo/sub", &home, "boxa");
        assert!(c.dir && c.git && c.local, "{c:?}");
        assert_eq!(
            c.path.as_deref(),
            Some(repo.join("sub").canonicalize().unwrap().to_str().unwrap())
        );
        let gone = check_here("~/gone", &home, "boxa");
        assert!(!gone.dir && !gone.git, "{gone:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
