//! `GET /v1/attention`: everything on this box waiting on the operator, in one list, oldest first -
//! open cards of every exposed session, room `blocker` lines no operator line has answered, board
//! rows asking the operator a question, and provider trouble still standing. Only what the operator
//! can act on: an `external` wait reads on its board, and a stale seat's board is left out.
//!
//! A read: nothing here answers anything. A card is answered through `POST /v1/cards/answer` and a
//! blocker by a reply in its thread, each an explicit act on that one item.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::Duration;

use letibot_sessionlog::view::{OpenDecision, OpenSecretAsk};
use letibot_tokencore::store::{Archived, TodoItem, TodoNeed, TodoStatus};
use letibot_wire::attention::Target;
use serde_json::{Value, json};

use super::{IDENTITY_PREFIX, Server, attach_live, consent_json, dock_cards, exposed, reply};

/// How long the list waits for one session's cards before it names that session in `errors`.
const CARDS_PATIENCE: Duration = Duration::from_secs(5);

/// How many of each room's newest lines are looked through for a blocker, and how long one stays
/// listed unanswered: past either it is the room's history, not something waiting.
const BLOCKER_WINDOW: u32 = 200;
const BLOCKER_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// One item as the list spells it. `id` is stable across reads, so a client can tell new from seen;
/// `target` is the one place a push opens (`docs/design/attention-inbox.md`).
fn item(kind: &str, id: String, since_ms: u64, title: &str, body: &str, target: Target) -> Value {
    json!({
        "kind": kind,
        "id": id,
        "since_ms": since_ms,
        "title": title.trim(),
        "body": body.trim(),
        "target": serde_json::to_value(target).unwrap_or(Value::Null),
    })
}

/// The list's facts, before the clock: the items oldest first, and the sources that could not be
/// read. What `GET /v1/attention` answers and `GET /v1/attention/events` compares, so the two
/// cannot list differently.
fn gather(server: &Server) -> (Vec<Value>, Vec<Value>) {
    let mut items: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    let rows = crate::fleet::head_rows(
        &server.store,
        &server.rundir,
        &server.host,
        false,
        crate::fleet::ATTACH_TIMEOUT,
    )
    .unwrap_or_else(|why| {
        errors.push(json!({ "source": "sessions", "why": why }));
        Vec::new()
    });
    let model_of: HashMap<String, (String, String)> = rows
        .iter()
        .map(|r| (r.id.clone(), (r.model_id.clone(), r.title.clone())))
        .collect();

    let cards = session_cards(server, &rows, &mut errors);
    // Keyed by seat and question: the relay names the row by its shortened title
    // (`seat_asks::card`), so the row's full words never match the card.
    let carded: HashSet<(String, String)> = cards
        .iter()
        .filter_map(|c| {
            let card = &c["card"];
            Some((
                card["seat_id"].as_str()?.to_string(),
                card["body"].as_str()?.trim().to_string(),
            ))
        })
        .collect();
    items.extend(cards);

    let since = super::now_ms().saturating_sub(BLOCKER_KEEP.as_millis() as u64);
    match server.rooms.open_blockers(BLOCKER_WINDOW, since) {
        Ok(lines) => items.extend(lines.iter().map(|m| {
            let mut v = item(
                "blocker",
                format!("blocker:{}:{}", m.room, m.seq),
                m.ts,
                &format!("{} is blocked", m.author),
                &m.text,
                Target::blocker(&m.room, m.seq, &server.host),
            );
            v["seq"] = json!(m.seq);
            v["room"] = json!(m.room);
            v["author"] = json!(m.author);
            v["to"] = json!(m.to);
            v["answer"] = json!("room");
            v
        })),
        Err(why) => errors.push(json!({ "source": "rooms", "why": why.reply().2 })),
    }

    items.extend(board_items(server, &model_of, &carded, &mut errors));

    let held: Vec<(String, super::Notice, u64)> = server
        .notices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|(k, v)| {
            let line = v.newest()?;
            Some((k.clone(), super::notices::standing(line), line.at_ms))
        })
        .collect();
    for (session, notice, ts) in held {
        let (model, title) = model_of.get(&session).cloned().unwrap_or_default();
        let mut v = item(
            "notice",
            format!("notice:{session}:{}", notice.code),
            ts,
            if title.trim().is_empty() {
                &model
            } else {
                &title
            },
            &notice.text,
            Target::notice(&session, &server.host),
        );
        v["session"] = json!(session);
        v["model"] = json!(model);
        v["code"] = json!(notice.code);
        v["answer"] = json!("none");
        items.push(v);
    }

    items.sort_by_key(|v| {
        (
            v["since_ms"].as_u64().unwrap_or(0),
            v["id"].as_str().unwrap_or("").to_string(),
        )
    });
    (items, errors)
}

/// The body both routes answer: the list with each item's age counted to one clock, so
/// `since_ms + age_ms` is `as_of_ms` for every item and a row with no moment has none.
fn body(items: &[Value], errors: &[Value], host: &str) -> Value {
    let as_of = super::now_ms();
    let items: Vec<Value> = items
        .iter()
        .cloned()
        .map(|mut v| {
            v["age_ms"] = match v["since_ms"].as_u64() {
                Some(since) if since > 0 => json!(as_of.saturating_sub(since)),
                _ => Value::Null,
            };
            v
        })
        .collect();
    json!({
        "items": items,
        "errors": errors,
        "box": host,
        "as_of_ms": as_of,
    })
}

/// `GET /v1/attention` (owner-only).
pub(super) fn attention_route(stream: &mut TcpStream, server: &Server) {
    let (items, errors) = gather(server);
    reply::json(stream, 200, None, &body(&items, &errors, &server.host));
}

/// How often the stream recomputes the list: the three sources share no change signal, and a
/// card answered anywhere should leave a screen within a breath.
const STREAM_TICK: Duration = Duration::from_secs(2);

/// `GET /v1/attention/events` (owner-only): the whole list as one `attention` event when the
/// stream opens, again whenever the items or the errors move and not while they stand still, and
/// a keepalive comment every 15 s so a client that left is noticed while the box is quiet. The
/// push is a level, not a delta: a client tells new from gone by `id`.
pub(super) fn events_route(stream: &mut TcpStream, server: &Server) {
    let mut open = reply::sse_head(stream).is_ok();
    let mut last: Option<(Vec<Value>, Vec<Value>)> = None;
    let mut quiet = Duration::ZERO;
    while open {
        let (items, errors) = gather(server);
        let moved = match &last {
            Some((i, e)) => *i != items || *e != errors,
            None => true,
        };
        if moved {
            open = crate::browser::http::event(
                stream,
                "attention",
                &body(&items, &errors, &server.host),
            )
            .is_ok();
            last = Some((items, errors));
            quiet = Duration::ZERO;
        }
        std::thread::sleep(STREAM_TICK);
        quiet += STREAM_TICK;
        if open && quiet >= super::rooms::KEEPALIVE {
            open = crate::browser::http::heartbeat(stream).is_ok();
            quiet = Duration::ZERO;
        }
    }
}

/// The open cards of every exposed session that may hold one, each card once: a board question is
/// relayed onto more than one session and keeps one request id.
fn session_cards(
    server: &Server,
    rows: &[crate::fleet::HeadRow],
    errors: &mut Vec<Value>,
) -> Vec<Value> {
    let exposed = exposed(&server.store, &server.rundir, &server.host).unwrap_or_default();
    // A value ask holds a running turn, so a running session is asked too; idle ones hold nothing
    // of their own. A session holding only a board question relayed onto it is idle by its own
    // lights (`fleet::state_of`) and still holds that card, so the count names it.
    let wanted: Vec<&crate::fleet::HeadRow> = rows
        .iter()
        .filter(|r| {
            r.live
                && r.remote_control
                && (matches!(r.state, "asking" | "running") || r.board_cards > 0)
        })
        .collect();
    let (tx, rx) = mpsc::channel();
    let mut asked = 0;
    for row in &wanted {
        let Some(e) = exposed.iter().find(|e| e.session_id == row.id) else {
            continue;
        };
        let (tx, socket, session) = (tx.clone(), e.socket.clone(), e.session_id.clone());
        let spawned = std::thread::Builder::new()
            .name("head-api-attention".into())
            .spawn(move || {
                let identity = format!("{IDENTITY_PREFIX}:attention");
                let got = attach_live(&socket, &session, &identity).map(|mut live| {
                    let open: Vec<OpenDecision> = live.open.clone();
                    let secrets: Vec<OpenSecretAsk> = live.secrets.clone();
                    live.detach();
                    (open, secrets)
                });
                let _ = tx.send((session, got));
            });
        if spawned.is_ok() {
            asked += 1;
        }
    }
    drop(tx);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut answered: HashSet<String> = HashSet::new();
    let deadline = std::time::Instant::now() + CARDS_PATIENCE;
    while answered.len() < asked {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok((session, got)) = rx.recv_timeout(left) else {
            break;
        };
        answered.insert(session.clone());
        let row = rows.iter().find(|r| r.id == session);
        let (model, title) = row
            .map(|r| (r.model_id.clone(), r.title.clone()))
            .unwrap_or_default();
        let (open, secrets) = match got {
            Ok(v) => v,
            Err(why) => {
                errors.push(json!({ "source": "cards", "session": model, "why": why }));
                continue;
            }
        };
        let mut cards = dock_cards(&server.seat_names, &session, &open, &secrets);
        if let Some(ask) = server.consent_on(&session) {
            cards.push(consent_json(&ask));
        }
        for card in cards {
            let req = card["req_id"].as_str().unwrap_or("").to_string();
            if req.is_empty() || !seen.insert(req.clone()) {
                continue;
            }
            let owner = card["owner"].as_str().unwrap_or("session");
            let who = if owner == "board" {
                card["seat"].as_str().unwrap_or("").to_string()
            } else if title.trim().is_empty() {
                model.clone()
            } else {
                title.trim().to_string()
            };
            let mut v = item(
                "card",
                format!("card:{req}"),
                card["created_ms"].as_u64().unwrap_or(0),
                card["title"].as_str().unwrap_or(""),
                card["body"].as_str().unwrap_or(""),
                Target::card(&session, &req, &server.host),
            );
            v["session"] = json!(session);
            v["model"] = json!(model);
            v["from"] = json!(who);
            v["answer"] = json!("card");
            v["card"] = card;
            out.push(v);
        }
    }
    for row in &wanted {
        if exposed.iter().any(|e| e.session_id == row.id) && !answered.contains(&row.id) {
            errors.push(json!({
                "source": "cards",
                "session": row.model_id,
                "why": "the daemon did not answer in time",
            }));
        }
    }
    out
}

/// Board rows waiting on the operator that no card carries yet, read from this box's store. A
/// seat board that is stale (`seats::is_stale`) is skipped: nobody is there to take the answer.
fn board_items(
    server: &Server,
    model_of: &HashMap<String, (String, String)>,
    carded: &HashSet<(String, String)>,
    errors: &mut Vec<Value>,
) -> Vec<Value> {
    if !crate::store::exists(&server.store) {
        return Vec::new();
    }
    let mut boards: BTreeMap<String, (String, Vec<TodoItem>)> = BTreeMap::new();
    let connected = super::seats::connected_seats(server);
    let updated: HashMap<String, u64> = crate::store::open_read(&server.store, "seat_todo", None)
        .ok()
        .and_then(|s| s.seat_boards_updated().ok())
        .map(|rows| rows.into_iter().collect())
        .unwrap_or_default();
    let now = super::now_ms();
    match crate::store::open_read(&server.store, "seat_todo", None).map(|s| s.seat_boards()) {
        Ok(Ok(rows)) => {
            for (seat, todos) in rows {
                if let Some(connected) = &connected
                    && super::seats::is_stale(
                        connected.contains(&seat),
                        updated.get(&seat).copied(),
                        now,
                    )
                {
                    continue;
                }
                let name = server.seat_names.printed(&seat);
                boards.insert(seat, (name, todos));
            }
        }
        Ok(Err(why)) => errors.push(json!({ "source": "boards", "why": why.to_string() })),
        Err(why) => errors.push(json!({ "source": "boards", "why": why })),
    }
    match crate::store::open_read(&server.store, "session", None)
        .map(|s| (s.list_sessions_archived(Archived::No), s))
    {
        Ok((Ok(sessions), store)) => {
            for s in sessions.iter().filter(|s| model_of.contains_key(&s.id)) {
                if let Ok(todos) = store.todos(&s.id) {
                    let name = model_of.get(&s.id).map(|m| m.0.clone()).unwrap_or_default();
                    boards.insert(s.id.clone(), (name, todos));
                }
            }
        }
        Ok((Err(why), _)) => errors.push(json!({ "source": "boards", "why": why.to_string() })),
        Err(why) => errors.push(json!({ "source": "boards", "why": why })),
    }
    let mut out = Vec::new();
    for (seat, (name, todos)) in &boards {
        for row in todos.iter().filter(|r| {
            !matches!(
                r.status,
                TodoStatus::Completed | TodoStatus::Cancelled | TodoStatus::Postponed
            )
        }) {
            for need in &row.needs {
                if let TodoNeed::Operator { question, options } = need {
                    if carded.contains(&(seat.clone(), question.trim().to_string())) {
                        continue;
                    }
                    let mut v = item(
                        "board",
                        format!("board:{seat}:{}", fnv(&[&row.content, question])),
                        0,
                        &row.content,
                        question,
                        Target::board(seat, &row.content, &server.host),
                    );
                    v["seat"] = json!(name);
                    v["seat_id"] = json!(seat);
                    v["options"] = json!(options);
                    // The door is the seat board's own: `title` is the row's words and `body`
                    // the question, which is all `POST /v1/seats/{seat_id}/todos/answer` takes.
                    v["answer"] = json!("seat");
                    out.push(v);
                }
            }
        }
    }
    out
}

/// A short stable hash for an id made of words: the same row and question are the same item.
fn fnv(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for b in part.bytes().chain([0]) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_id_is_stable_for_the_same_words_and_differs_for_others() {
        assert_eq!(fnv(&["row", "q"]), fnv(&["row", "q"]));
        assert_ne!(fnv(&["row", "q"]), fnv(&["ro", "wq"]));
    }
}
