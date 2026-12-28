//! `GET /v1/packages`: the packages letibot's store records, each with its change per project.
//! Reads only; `leticode_start`'s package is what writes one.

use std::net::TcpStream;

use letibot_tokencore::store::{PackageRow, Store};
use serde_json::{Value, json};

use super::{Server, api_error, openai_error, reply};

pub const PATH_PACKAGES: &str = "/v1/packages";

/// `/v1/packages` or `/v1/packages/{id}`: `Some(None)` for the list, `Some(Some(id))` for one.
pub fn route_of(path: &str) -> Option<Option<String>> {
    if path == PATH_PACKAGES {
        return Some(None);
    }
    let rest = path.strip_prefix(PATH_PACKAGES)?.strip_prefix('/')?;
    (!rest.is_empty() && !rest.contains('/')).then(|| Some(super::decode_segment(rest)))
}

/// One package as a chat reads it. `owner_state` is its session's lifecycle word: a change's
/// `state` says how far the work got, not whether anybody is still on it.
fn package_json(store: &Store, p: &PackageRow) -> Result<Value, String> {
    let owner = store.owner(&p.id).map_err(|e| e.to_string())?;
    let changes: Vec<Value> = p
        .changes
        .iter()
        .map(|c| {
            json!({
                "project": c.project,
                "repo": c.repo,
                "branch": c.branch,
                "base_sha": c.base_sha,
                "state": c.state.word(),
                "created_ms": c.created_ms,
                "updated_ms": c.updated_ms,
            })
        })
        .collect();
    Ok(json!({
        "id": p.id,
        "name": p.name,
        "milestone": p.milestone,
        "state": p.state().word(),
        "owner_state": owner.map(|o| o.state.word()),
        "created_ms": p.created_ms,
        "updated_ms": p.updated_ms,
        "changes": changes,
    }))
}

/// The packages with a change in `project`, or all of them, the last moved first.
pub fn rows(server: &Server, project: Option<&str>) -> Result<Vec<Value>, String> {
    if !crate::store::exists(&server.store) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(&server.store, "package", None)?;
    store
        .packages()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|p| project.is_none_or(|name| p.changes.iter().any(|c| c.project == name)))
        .map(|p| package_json(&store, p))
        .collect()
}

fn one(server: &Server, id: &str) -> Result<Option<Value>, String> {
    if !crate::store::exists(&server.store) {
        return Ok(None);
    }
    let store = crate::store::open_read(&server.store, "package", None)?;
    let found = store.package(id).map_err(|e| e.to_string())?;
    found.map(|p| package_json(&store, &p)).transpose()
}

/// `GET /v1/packages` and `GET /v1/packages/{id}` (owner-only).
pub fn route(stream: &mut TcpStream, server: &Server, method: &str, id: Option<&str>) {
    if method != "GET" {
        return openai_error(stream, 405, "wrong method");
    }
    let body = match id {
        None => rows(server, None).map(|rows| Some(json!({ "packages": rows }))),
        Some(id) => one(server, id),
    };
    match body {
        Ok(Some(body)) => reply::json(stream, 200, None, &body),
        Ok(None) => api_error(
            stream,
            404,
            "no_package",
            &format!(
                "no package `{}`; `GET /v1/packages` lists them",
                id.unwrap_or_default()
            ),
        ),
        Err(why) => api_error(stream, 500, "store_unreadable", &why),
    }
}
