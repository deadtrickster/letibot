//! `GET /v1/workflows`: the wasm workflow runs on this box, one run whole, and one step's logs.
//!
//! The document is [`letibot_workflow_host::view`]'s fold of the run's own directory — the same one
//! `letibot workflow ls` prints and the one a run page draws itself from — so a count, a state word
//! and a duration cannot disagree between the terminal, the pane and the page. Reads only: a run is
//! written by its driver, and a reader never takes the driver's lock.

use std::net::TcpStream;
use std::path::{Path, PathBuf};

use letibot_workflow_host::view;
use serde_json::{Value, json};

use super::{Server, api_error, decode_segment, openai_error, query_param, reply};

pub const PATH_WORKFLOWS: &str = "/v1/workflows";

/// What a `/v1/workflows…` path asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// Every run on this box, newest first.
    List,
    /// One run: its nodes, its edges and each node's evidence.
    Run(String),
    /// One step of one run, with its logs as a byte window.
    Step { run: String, key: String },
}

/// The route, or `None` when the path is not one of these. A run id and a step key are one path
/// segment each, so nothing here walks out of `runs/`.
pub fn route_of(path: &str) -> Option<Route> {
    if path == PATH_WORKFLOWS {
        return Some(Route::List);
    }
    let rest = path.strip_prefix(PATH_WORKFLOWS)?.strip_prefix('/')?;
    match rest.split_once('/') {
        None => (!rest.is_empty()).then(|| Route::Run(decode_segment(rest))),
        Some((id, tail)) => {
            let key = tail.strip_prefix("steps/")?;
            (!id.is_empty() && !key.is_empty() && !key.contains('/')).then(|| Route::Step {
                run: decode_segment(id),
                key: decode_segment(key),
            })
        }
    }
}

/// Where the runs are: beside the store, the way `letibot workflow` puts them. A store that is one
/// file is answered with its folder, because that is the folder its runs sit in.
fn runs_root(server: &Server) -> PathBuf {
    let data = match server.store.parent() {
        Some(folder) if server.store.is_file() => folder.to_path_buf(),
        _ => server.store.clone(),
    };
    letibot_workflow_host::root_in(&data)
}

/// The byte window a step route was asked for. A `start` that is not a number is refused rather
/// than read as 0: a page that asked for the middle of a log and got its beginning would not know.
fn window(query: &str, name: &str) -> Result<Option<u64>, String> {
    match query_param(query, name) {
        None => Ok(None),
        Some(v) => v
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("`{name}={v}` is not a byte count")),
    }
}

/// `GET /v1/workflows`, `GET /v1/workflows/{run}` and
/// `GET /v1/workflows/{run}/steps/{key}` (owner-only).
pub fn route(stream: &mut TcpStream, server: &Server, method: &str, route: &Route, query: &str) {
    if method != "GET" {
        return openai_error(stream, 405, "wrong method");
    }
    let root = runs_root(server);
    let host = server.host.as_str();
    let (run, key) = match route {
        Route::List => {
            return reply::json(stream, 200, None, &list(&root, host));
        }
        Route::Run(run) => (run, None),
        Route::Step { run, key } => (run, Some(key)),
    };
    if !view::has_run(&root, run) {
        return api_error(
            stream,
            404,
            "no_run",
            &format!("no run `{run}` on this box; `GET /v1/workflows` lists them"),
        );
    }
    let body = match key {
        None => view::detail(&root, run, host),
        Some(key) => {
            if !view::has_step(&root, run, key) {
                return api_error(
                    stream,
                    404,
                    "no_step",
                    &format!("no step `{key}` in run `{run}`; the run names its steps"),
                );
            }
            let (start, end) = match (window(query, "start"), window(query, "end")) {
                (Ok(start), Ok(end)) => (start, end),
                (Err(why), _) | (_, Err(why)) => {
                    return api_error(stream, 400, "bad_window", &why);
                }
            };
            view::step_detail(&root, run, key, start, end)
        }
    };
    match body {
        Ok(body) => reply::json(stream, 200, None, &body),
        // The run is there and its journal will not fold: not a missing run, and not this server
        // failing. A person reading the page needs to be told the run is unreadable and why.
        Err(why) => api_error(stream, 422, "run_unreadable", &why),
    }
}

/// Every run as a list row. An unreadable one is a row that says so, not a run that is missing.
fn list(root: &Path, host: &str) -> Value {
    json!({
        "box": host,
        "runs": view::rows(root, host),
    })
}
