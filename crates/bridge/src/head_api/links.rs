//! `GET /v1/links?kind=artifact&id=<id>`: the rows on this store's boards that link to one thing,
//! by title. The artifact server's viewer asks it for its "linked from" line
//! (`docs/design/board-links.md`), so the answer is a row's title and never its body.

use std::net::TcpStream;

use letibot_tokencore::store::{TodoItem, row_id, todo_title};
use letibot_transcript::link::LINK_KINDS;
use serde_json::{Value, json};

use super::{Server, api_error, query_param, reply, seats};

pub const PATH_LINKS: &str = "/v1/links";

pub(super) fn route(stream: &mut TcpStream, server: &Server, query: &str) {
    let asked = |key: &str| query_param(query, key).filter(|v| !v.is_empty());
    let kind = asked("kind").unwrap_or_else(|| "artifact".to_string());
    if !LINK_KINDS.contains(&kind.as_str()) {
        let why = format!("`kind` is one of {}", LINK_KINDS.join(", "));
        return api_error(stream, 400, "bad_kind", &why);
    }
    let Some(id) = asked("id") else {
        return api_error(stream, 400, "no_id", "`id` names what the rows link to");
    };
    let boards = seats::boards(server);
    let mut rows: Vec<Value> = Vec::new();
    for (board, items) in &boards.seats {
        rows.extend(linking(board, items, &kind, &id));
    }
    let mut sessions: Vec<_> = boards.sessions.iter().collect();
    sessions.sort_by_key(|(board, _)| *board);
    for (board, items) in sessions {
        rows.extend(linking(board, items, &kind, &id));
    }
    reply::json(stream, 200, None, &json!({ "rows": rows }));
}

/// The rows of one board that link to `id`. A `url` link has no id, so its address is its name.
fn linking(board: &str, items: &[TodoItem], kind: &str, id: &str) -> Vec<Value> {
    items
        .iter()
        .filter(|row| {
            row.links.iter().any(|l| {
                l.kind == kind
                    && if l.id.is_empty() {
                        l.url == id
                    } else {
                        l.id == id
                    }
            })
        })
        .map(|row| {
            json!({
                "row_id": row_id(&row.content),
                "content": todo_title(&row.content),
                "status": row.status,
                "board": board,
            })
        })
        .collect()
}
