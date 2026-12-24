//! Pins, reactions and search on a room, for a chat. Owner-only like every rooms route.
//!
//! * `GET /v1/rooms/{room}/pins` answers `{pins: [{seq, by, ms, author, ts, text}]}`, newest pin
//!   first. A pin keeps the line's words, so the strip reads it after the ring has dropped it.
//! * `POST /v1/rooms/{room}/pins {"seq", "on"?}` pins (default) or unpins: `{room, seq, pinned}`.
//! * `POST /v1/rooms/{room}/reactions {"seq", "emoji", "on"?}` puts the operator's reaction on or
//!   takes it off: `{room, seq, reactions}`. A reaction is a mark, never a line: it wakes nobody.
//! * `GET /v1/rooms/{room}/search?q=&last=` answers `{messages, last_seq}`, newest first, over the
//!   room's whole log.
//!
//! A line the room no longer holds is 404 `no_message`; a reaction that is not one short word is
//! 400 `bad_emoji`. Every rooms stream hears a pin or a reaction as `event: mark`.

use std::net::TcpStream;

use letibot_room::chat::valid_reaction;
use serde_json::{Value, json};

use super::{
    PATH_ROOMS, Server, api_error, decode_segment, json_body, query_number, query_param, reply,
    room_error, rooms,
};

pub const PINS_TAIL: &str = "/pins";
pub const REACTIONS_TAIL: &str = "/reactions";
pub const SEARCH_TAIL: &str = "/search";

/// The room a `PATH_ROOMS/<room><tail>` path names, percent-decoded. A room id holds a `/`.
fn room_of(path: &str, tail: &str) -> Option<String> {
    let rest = path
        .strip_prefix(PATH_ROOMS)?
        .strip_prefix('/')?
        .strip_suffix(tail)?;
    let room = decode_segment(rest).trim().to_string();
    (!room.is_empty()).then_some(room)
}

/// Answer the request when it is one of these routes; `false` leaves it to the next.
pub fn route(
    stream: &mut TcpStream,
    server: &Server,
    method: &str,
    path: &str,
    path_and_query: &str,
    body: &[u8],
) -> bool {
    if let Some(room) = room_of(path, PINS_TAIL) {
        match method {
            "GET" => pins_route(stream, server, &room),
            "POST" => pin_route(stream, server, &room, body),
            _ => wrong_method(stream),
        }
        return true;
    }
    if let Some(room) = room_of(path, REACTIONS_TAIL) {
        match method {
            "POST" => react_route(stream, server, &room, body),
            _ => wrong_method(stream),
        }
        return true;
    }
    if let Some(room) = room_of(path, SEARCH_TAIL) {
        match method {
            "GET" => search_route(stream, server, &room, path_and_query),
            _ => wrong_method(stream),
        }
        return true;
    }
    false
}

fn wrong_method(stream: &mut TcpStream) {
    api_error(stream, 405, "wrong_method", "wrong method");
}

fn pins_route(stream: &mut TcpStream, server: &Server, room: &str) {
    match server.rooms.marks(room) {
        Ok(marks) => reply::json(
            stream,
            200,
            None,
            &json!({ "pins": rooms::pins_json(&marks) }),
        ),
        Err(why) => room_error(stream, &why),
    }
}

/// The body's `seq` and `on`, or the sentence that says what is wrong with them.
fn seq_and_on(v: &Value) -> Result<(u64, bool), String> {
    if !v.is_object() {
        return Err("the body must be a JSON object, e.g. {\"seq\":14}".into());
    }
    let seq = v
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or("`seq` is required: the message to mark")?;
    let on = match v.get("on") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`on` is true or false".into()),
    };
    Ok((seq, on))
}

fn pin_route(stream: &mut TcpStream, server: &Server, room: &str, body: &[u8]) {
    let parsed = json_body(body).and_then(|v| seq_and_on(&v));
    let (seq, on) = match parsed {
        Ok(p) => p,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    match server.rooms.pin(room, seq, on) {
        Ok(marks) => reply::json(
            stream,
            200,
            None,
            &json!({ "room": room, "seq": seq, "pinned": marks.pinned.is_some() }),
        ),
        Err(why) => mark_error(stream, &why),
    }
}

fn react_route(stream: &mut TcpStream, server: &Server, room: &str, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let (seq, on) = match seq_and_on(&v) {
        Ok(p) => p,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let emoji = v.get("emoji").and_then(Value::as_str).unwrap_or("").trim();
    if !valid_reaction(emoji) {
        return api_error(
            stream,
            400,
            "bad_emoji",
            "`emoji` is one word of 1 to 16 bytes, with no spaces",
        );
    }
    match server.rooms.react(room, seq, emoji, on) {
        Ok(marks) => {
            let mut out = json!({ "room": room, "seq": seq });
            rooms::put_marks(&mut out, &marks);
            if let Some(o) = out.as_object_mut() {
                o.remove("pinned");
            }
            reply::json(stream, 200, None, &out)
        }
        Err(why) => mark_error(stream, &why),
    }
}

/// The room's refusal of a mark, with the two a chat tells apart spelled its way.
fn mark_error(stream: &mut TcpStream, why: &rooms::RoomError) {
    if let rooms::RoomError::Refused { code, why } = why {
        match code.as_str() {
            "unknown_message" => return api_error(stream, 404, "no_message", why),
            "bad_reaction" | "too_many_reactions" => {
                return api_error(stream, 400, "bad_emoji", why);
            }
            _ => {}
        }
    }
    room_error(stream, why)
}

fn search_route(stream: &mut TcpStream, server: &Server, room: &str, path_and_query: &str) {
    let text = query_param(path_and_query, "q").unwrap_or_default();
    if text.trim().is_empty() {
        return api_error(
            stream,
            400,
            "invalid_query",
            "`q` is required: the words to look for",
        );
    }
    let last = match query_number::<u32>(path_and_query, "last") {
        Ok(last) => last,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    match server.rooms.search(room, text.trim(), last) {
        Ok(found) => reply::json(stream, 200, None, &found),
        Err(why) => room_error(stream, &why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_with_a_slash_is_everything_between_the_prefix_and_the_tail() {
        assert_eq!(
            room_of("/v1/rooms/project%2Fabc/pins", PINS_TAIL).as_deref(),
            Some("project/abc")
        );
        assert_eq!(
            room_of("/v1/rooms/project/abc/search", SEARCH_TAIL).as_deref(),
            Some("project/abc")
        );
        assert_eq!(room_of("/v1/rooms//pins", PINS_TAIL), None);
        assert_eq!(room_of("/v1/rooms/host/messages", PINS_TAIL), None);
    }

    #[test]
    fn a_mark_body_needs_a_seq_and_on_defaults_to_true() {
        assert_eq!(seq_and_on(&json!({"seq": 4})), Ok((4, true)));
        assert_eq!(seq_and_on(&json!({"seq": 4, "on": false})), Ok((4, false)));
        assert!(seq_and_on(&json!({"on": true})).is_err());
        assert!(seq_and_on(&json!({"seq": 4, "on": "no"})).is_err());
        assert!(seq_and_on(&json!([4])).is_err());
    }
}
