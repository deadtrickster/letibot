//! `GET /v1/repos`, and a repository's change: one range, one commit, one file. Read-only, JSON,
//! owner-scope like `/v1/packages`. The work is `crate::gitdiff`; this names the repository, reads
//! the query and turns a git failure into a sentence.

use std::net::TcpStream;
use std::path::PathBuf;

use letibot_tokencore::store::{RepoCheckout, Store};
use serde_json::{Value, json};

use super::{Server, api_error, openai_error, query_param, reply};
use crate::gitdiff;

pub const PATH_REPOS: &str = "/v1/repos";

/// What a path under `/v1/repos` asks for.
pub enum Route {
    List,
    /// `/v1/repos/{repo}/changes?base=&head=&w=`
    Changes(String),
    /// `/v1/repos/{repo}/changes/commit/{sha}?w=`
    Commit(String, String),
    /// `/v1/repos/{repo}/file?sha=&path=&w=`
    File(String),
}

/// `/v1/repos` or one of the three reads under it; `None` is a path this module does not answer.
pub fn route_of(path: &str) -> Option<Route> {
    if path == PATH_REPOS {
        return Some(Route::List);
    }
    let rest = path.strip_prefix(PATH_REPOS)?.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    let repo = super::decode_segment(*parts.first()?);
    if repo.is_empty() {
        return None;
    }
    match parts.get(1).copied()? {
        "changes" => match parts.len() {
            2 => Some(Route::Changes(repo)),
            4 if parts[2] == "commit" => Some(Route::Commit(repo, super::decode_segment(parts[3]))),
            _ => None,
        },
        "file" if parts.len() == 2 => Some(Route::File(repo)),
        _ => None,
    }
}

/// A remote URL's repository name: the last path segment without `.git`.
fn tail(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

/// `owner/name` of a remote URL, for a box where two repositories share a name.
fn owner_and_tail(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = trimmed.rsplit(['/', ':']);
    let name = parts.next().unwrap_or(trimmed);
    match parts.next() {
        Some(owner) => format!("{owner}/{name}"),
        None => name.to_string(),
    }
}

/// The checkout a name names: a remote URL's tail, `owner/name`, or the URL itself. Two checkouts
/// of one repository are the same repository, and the most recently seen one wins.
fn resolve(checkouts: &[RepoCheckout], name: &str) -> Option<RepoCheckout> {
    checkouts
        .iter()
        .filter(|c| {
            c.remote_url == name
                || tail(&c.remote_url) == name
                || owner_and_tail(&c.remote_url) == name
        })
        .max_by_key(|c| c.seen_ms)
        .cloned()
}

/// The store's checkouts, or an empty list when this box has recorded none.
fn checkouts(server: &Server) -> Result<Vec<RepoCheckout>, String> {
    if !crate::store::exists(&server.store) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(&server.store, "repo_checkout", None)?;
    store.checkouts().map_err(|e| e.to_string())
}

fn list(server: &Server) -> Result<Value, String> {
    let rows: Vec<Value> = checkouts(server)?
        .iter()
        .map(|c| {
            json!({
                "name": tail(&c.remote_url),
                "owner_name": owner_and_tail(&c.remote_url),
                "remote_url": c.remote_url,
                "box": c.box_,
                "path": c.path,
                "seen_ms": c.seen_ms,
            })
        })
        .collect();
    Ok(json!({ "repos": rows }))
}

/// The checkout a route names, or a sentence listing where to look.
fn checkout(server: &Server, repo: &str) -> Result<RepoCheckout, String> {
    resolve(&checkouts(server)?, repo).ok_or_else(|| {
        format!("no repository `{repo}` in this box's checkouts; `GET /v1/repos` lists them")
    })
}

/// `w=1` or `w=true`: the Ignore white space button, which is `git -w` and nothing else.
fn whitespace(path: &str) -> bool {
    query_param(path, "w").is_some_and(|v| v == "1" || v == "true")
}

fn dir_of(checkout: &RepoCheckout) -> PathBuf {
    PathBuf::from(&checkout.path)
}

/// `GET /v1/repos` and the three reads under it (owner-only).
pub fn route(stream: &mut TcpStream, server: &Server, method: &str, route: Route, path: &str) {
    if method != "GET" {
        return openai_error(stream, 405, "wrong method");
    }
    let w = whitespace(path);
    let answer = match &route {
        Route::List => list(server),
        Route::Changes(repo) => checkout(server, repo).and_then(|c| {
            gitdiff::changes(
                &dir_of(&c),
                repo,
                query_param(path, "base").as_deref(),
                query_param(path, "head").as_deref(),
                w,
            )
        }),
        Route::Commit(repo, sha) => {
            checkout(server, repo).and_then(|c| gitdiff::commit(&dir_of(&c), repo, sha, w))
        }
        Route::File(repo) => checkout(server, repo).and_then(|c| {
            let sha = query_param(path, "sha").ok_or_else(|| {
                "this read needs `sha`: the commit the file is read at".to_string()
            })?;
            let file = query_param(path, "path").ok_or_else(|| {
                "this read needs `path`: the file inside the repository".to_string()
            })?;
            gitdiff::file(&dir_of(&c), repo, &sha, &file, w)
        }),
    };
    match answer {
        Ok(body) => reply::json(stream, 200, None, &body),
        Err(why) => {
            let code = if why.starts_with("no repository") {
                "no_repo"
            } else if why.starts_with("this read needs") {
                "missing_param"
            } else {
                "no_change"
            };
            api_error(stream, 404, code, &why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout_of(url: &str, path: &str, seen_ms: i64) -> RepoCheckout {
        RepoCheckout {
            remote_url: url.to_string(),
            box_: "box".to_string(),
            path: path.to_string(),
            seen_ms,
        }
    }

    #[test]
    fn a_repo_is_named_by_its_remote_tail_and_the_newest_checkout_wins() {
        let rows = vec![
            checkout_of("git@github.com:dead/letibot.git", "/old", 10),
            checkout_of("git@github.com:dead/letibot.git", "/new", 20),
            checkout_of("https://example.invalid/rano.git", "/w/rano", 5),
        ];
        assert_eq!(
            resolve(&rows, "letibot").map(|c| c.path),
            Some("/new".into())
        );
        assert_eq!(
            resolve(&rows, "dead/letibot").map(|c| c.path),
            Some("/new".into())
        );
        assert_eq!(
            resolve(&rows, "rano").map(|c| c.path),
            Some("/w/rano".into())
        );
        assert!(resolve(&rows, "nope").is_none());
    }

    #[test]
    fn the_paths_this_module_answers_are_the_three_reads_under_repos() {
        assert!(matches!(route_of("/v1/repos"), Some(Route::List)));
        assert!(matches!(
            route_of("/v1/repos/letibot/changes"),
            Some(Route::Changes(_))
        ));
        assert!(matches!(
            route_of("/v1/repos/letibot/changes/commit/abc123"),
            Some(Route::Commit(_, _))
        ));
        assert!(matches!(
            route_of("/v1/repos/letibot/file"),
            Some(Route::File(_))
        ));
        assert!(route_of("/v1/repos/letibot/changes/commit").is_none());
        assert!(route_of("/v1/repos/letibot/nope").is_none());
        assert!(route_of("/v1/repos/letibot/changes/commit/abc/extra").is_none());
    }
}
