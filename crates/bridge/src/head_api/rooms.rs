//! The box's rooms for a chat: the operator's own door onto the room coordinator.
//!
//! The TUI's room pane reaches the room through its daemon's operator seat (`Seat::Operator`, the
//! token the coordinator writes beside its socket). head-api has no daemon of its own and the rooms
//! are not one session's, so it opens that same seat itself and speaks with the operator's voice —
//! never a seat's, and never a word of another principal's: the author is the connection's.
//!
//! Reading moves nothing. `Request::Read` is a read in the room's own rule, so the operator's inbox
//! cursor stands where the TUI left it; only a live stream advances it, because the coordinator
//! marks what it pushes to a non-session seat as seen — which is what it does to the TUI's seat too.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::chat::Presence;
use letibot_room::client::Client;
use letibot_room::{
    Event, Message, OPERATOR, Refused, Request, Response, RoomInfo, SayKind, Seat, SeatId, Speaker,
};
use serde_json::{Value, json};

/// How long an events stream waits for a message before it says it is still there.
pub const KEEPALIVE: Duration = Duration::from_secs(15);

/// The most a room's `unread_since_read` counts: past this a badge reads "99+" anyway.
pub const UNREAD_CAP: u32 = 100;

/// The words a body may name as a `kind`, and the one refusal for anything else. The room's own
/// list: a word this build does not know is refused here rather than sent as a frame to read.
pub fn kind_of(word: &str) -> Result<SayKind, String> {
    let word = word.trim();
    match SayKind::NAMED.iter().find(|k| k.word() == word) {
        Some(k) => Ok(*k),
        None => Err(format!(
            "`{word}` is not a `kind`: {} - nothing was sent to the room",
            SayKind::NAMED
                .iter()
                .map(|k| format!("`{}`", k.word()))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Why a room call did not answer with what the route asked for.
pub enum RoomError {
    /// The room said no, in its own words: `code` is its refusal's tag and `why` its sentence.
    Refused { code: String, why: String },
    /// No coordinator at the socket, or the connection died and the redial died with it.
    Unreachable(String),
}

impl RoomError {
    /// `(status, code, message)` for the `{error:{code,message}}` shape every route answers with.
    /// A room that is not there at all is the room's own 404; anything else the caller could have
    /// written differently is a 400; a coordinator nobody can reach is nobody's body fault.
    pub fn reply(&self) -> (u16, String, String) {
        match self {
            RoomError::Refused { code, why } => (
                match code.as_str() {
                    "unknown_chat_room" | "unknown_room" | "not_your_room" => 404,
                    _ => 400,
                },
                code.clone(),
                why.clone(),
            ),
            RoomError::Unreachable(why) => (503, "room_unreachable".into(), why.clone()),
        }
    }
}

/// One operator connection to the box's coordinator, shared by every route and every stream, and
/// the fan-out to the streams. Cheap to clone: the connection and the listener list are shared.
#[derive(Clone)]
pub struct Rooms {
    inner: Arc<Inner>,
}

struct Inner {
    socket: PathBuf,
    client: Mutex<Option<Arc<Client>>>,
    /// One end of every open `GET /v1/rooms/events`, by the id this hands its owner.
    streams: Mutex<Vec<(u64, Sender<Value>)>>,
    next_stream: AtomicU64,
    /// R734: one end of every open `GET /v1/seats/events`, carrying the operator's DMs.
    seat_streams: Mutex<Vec<(u64, Sender<Value>)>>,
    next_seat_stream: AtomicU64,
    /// The `Say` frame's id: one per post, so a frame the room replays is recognisable.
    next_said: AtomicU64,
}

impl Rooms {
    pub fn at(socket: PathBuf) -> Rooms {
        Rooms {
            inner: Arc::new(Inner {
                socket,
                client: Mutex::new(None),
                streams: Mutex::new(Vec::new()),
                next_stream: AtomicU64::new(0),
                seat_streams: Mutex::new(Vec::new()),
                next_seat_stream: AtomicU64::new(0),
                next_said: AtomicU64::new(0),
            }),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.inner.socket
    }

    /// The rooms this seat may read, with what is unread in each. `marks` are the reader's own
    /// last-read seqs by room: the operator cursor is one for every room, so a chat keeps its own.
    pub fn list(&self, marks: &[(String, u64)]) -> Result<Value, RoomError> {
        let rows = match self.ask(&Request::Rooms)? {
            Response::Rooms { rows } => rows,
            other => return Err(wrong_answer("the room list", &other)),
        };
        let mut out = Vec::with_capacity(rows.len());
        for info in &rows {
            let mut row = room_row(info);
            let newest = self.history(&info.id, 0, Some(1))?;
            row["last_ts"] = json!(newest.last().map(|m| m.ts).unwrap_or(0));
            if let Some((_, mark)) = marks.iter().find(|(room, _)| *room == info.id) {
                let after = self.history(&info.id, *mark, Some(UNREAD_CAP))?;
                let unread = after
                    .iter()
                    .filter(|m| m.seq > *mark && m.author != OPERATOR)
                    .count();
                row["unread_since_read"] = json!(unread);
            }
            out.push(row);
        }
        Ok(json!({ "rooms": out }))
    }

    /// The live seats on every linked box, as the room's `who` prints them (`name` is `name@box`).
    pub fn who(&self) -> Result<Value, RoomError> {
        match self.ask(&Request::Who { all: false })? {
            Response::Who { rows, you } => Ok(json!({
                "you": you,
                "seats": rows.iter().map(seat_row).collect::<Vec<Value>>(),
            })),
            other => Err(wrong_answer("who", &other)),
        }
    }

    fn history(
        &self,
        room: &str,
        since: u64,
        last: Option<u32>,
    ) -> Result<Vec<Message>, RoomError> {
        let request = Request::Read {
            room: room.to_string(),
            since,
            last,
            thread: None,
            before: None,
        };
        match self.ask(&request)? {
            Response::History(history) => Ok(history.rows),
            other => Err(wrong_answer("the room's messages", &other)),
        }
    }

    /// `room`'s messages after `since` — `last` of them, newest, when it is given — and how far
    /// the room has come. A read: it moves no cursor and marks nothing seen.
    pub fn read(
        &self,
        room: &str,
        since: u64,
        last: Option<u32>,
        thread: Option<u64>,
    ) -> Result<Value, RoomError> {
        let request = Request::Read {
            room: room.to_string(),
            since,
            last,
            thread,
            before: None,
        };
        match self.ask(&request)? {
            Response::History(history) => Ok(json!({
                "messages": history
                    .rows
                    .iter()
                    .map(message_row)
                    .collect::<Vec<Value>>(),
                "last_seq": history.last_seq,
            })),
            other => Err(wrong_answer("the room's messages", &other)),
        }
    }

    /// Say one line in `room` as the operator, and answer its `seq`.
    pub fn say(
        &self,
        room: &str,
        text: &str,
        to: Option<String>,
        thread: Option<u64>,
        kind: SayKind,
    ) -> Result<u64, RoomError> {
        let id = format!(
            "head-api-{}",
            self.inner.next_said.fetch_add(1, Ordering::SeqCst)
        );
        let request = Request::Say {
            id,
            room: room.to_string(),
            text: text.to_string(),
            to,
            thread,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind,
        };
        match self.ask(&request)? {
            Response::Said { message, .. } => {
                // The room never pushes an author their own words back, and every stream here IS
                // the author: the line still has to reach the other tab that is watching.
                fan(&self.inner, message_row(&message));
                Ok(message.seq)
            }
            other => Err(wrong_answer("the room's answer to a say", &other)),
        }
    }

    /// The end of an events stream that is not the room's: the id to take it off again with, and
    /// the messages. Subscribe before opening the connection, so nothing said in between is lost.
    pub fn subscribe(&self) -> (u64, Receiver<Value>) {
        let (tx, rx) = mpsc::channel();
        let id = self.inner.next_stream.fetch_add(1, Ordering::SeqCst);
        self.inner
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, tx));
        (id, rx)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.inner
            .streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(stream, _)| *stream != id);
    }

    /// R734: one end of `GET /v1/seats/events`: the operator's DMs, as the coordinator pushes them
    /// to the operator's connection. Subscribe before opening the connection, so a DM in between
    /// is lost to nobody.
    pub fn subscribe_seats(&self) -> (u64, Receiver<Value>) {
        let (tx, rx) = mpsc::channel();
        let id = self.inner.next_seat_stream.fetch_add(1, Ordering::SeqCst);
        self.inner
            .seat_streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, tx));
        (id, rx)
    }

    pub fn unsubscribe_seats(&self, id: u64) {
        self.inner
            .seat_streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(stream, _)| *stream != id);
    }

    /// R734: the coordinator's discovery read, every seat across the boxes it knows.
    pub fn who_rows(&self, all: bool) -> Result<Value, RoomError> {
        match self.ask(&Request::Who { all })? {
            Response::Who { rows, you } => Ok(json!({ "rows": rows, "you": you })),
            other => Err(wrong_answer("the who list", &other)),
        }
    }

    /// R734: one direct message said as the operator, and its `seq`. The room never pushes an
    /// author their own words back, so the line is fanned to every seats stream here.
    pub fn dm(&self, to: &str, text: &str) -> Result<u64, RoomError> {
        let id = format!(
            "head-api-{}",
            self.inner.next_said.fetch_add(1, Ordering::SeqCst)
        );
        let request = Request::Dm {
            id,
            to: to.to_string(),
            text: text.to_string(),
            thread: None,
            attachments: Vec::new(),
        };
        match self.ask(&request)? {
            Response::Said { message, .. } => {
                if let Some(event) = seat_event(&message) {
                    fan_seats(&self.inner, event);
                }
                Ok(message.seq)
            }
            other => Err(wrong_answer("the room's answer to a dm", &other)),
        }
    }

    /// Open the operator's connection now, so a stream that cannot have one fails at once instead
    /// of sitting open and silent.
    pub fn ensure(&self) -> Result<(), RoomError> {
        self.link().map(|_| ())
    }

    /// The operator's connection, opened on first use and kept.
    fn link(&self) -> Result<Arc<Client>, RoomError> {
        let mut slot = self.inner.client.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = slot.as_ref() {
            return Ok(Arc::clone(client));
        }
        let wake: Arc<dyn Fn(&Event) + Send + Sync> = Arc::new(|_: &Event| {});
        match Client::connect_as(
            &self.inner.socket,
            Speaker::top_level(OPERATOR),
            letibot_room::host_key(),
            Seat::Operator,
            wake,
        ) {
            Ok(client) => {
                let inner = Arc::clone(&self.inner);
                client.on_chat(Arc::new(move |message, _names_you| {
                    fan(&inner, message_row(message));
                    if let Some(event) = seat_event(message) {
                        fan_seats(&inner, event);
                    }
                }));
                let client = Arc::new(client);
                *slot = Some(Arc::clone(&client));
                Ok(client)
            }
            Err(e) => Err(RoomError::Unreachable(format!(
                "the room coordinator at {} is not reachable: {e}",
                self.inner.socket.display()
            ))),
        }
    }

    /// One request on the operator's connection. A connection that stops answering is dropped so
    /// the next call opens a new one rather than read a dead socket's silence.
    fn ask(&self, request: &Request) -> Result<Response, RoomError> {
        let link = self.link()?;
        match link.request(request) {
            Ok(Response::Refused { why, .. }) => Err(RoomError::Refused {
                code: refusal_code(&why),
                why: why.to_string(),
            }),
            Ok(response) => Ok(response),
            Err(e) => {
                *self.inner.client.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Err(RoomError::Unreachable(e.to_string()))
            }
        }
    }
}

/// Each open stream gets the row; one that has gone comes off the list.
fn fan(inner: &Arc<Inner>, row: Value) {
    let mut streams = inner.streams.lock().unwrap_or_else(|e| e.into_inner());
    streams.retain(|(_, tx)| tx.send(row.clone()).is_ok());
}

/// Each open seats stream gets the DM row; one that has gone comes off the list.
fn fan_seats(inner: &Arc<Inner>, row: Value) {
    let mut streams = inner.seat_streams.lock().unwrap_or_else(|e| e.into_inner());
    streams.retain(|(_, tx)| tx.send(row.clone()).is_ok());
}

/// R734: the one message a seats stream carries from the hub - a direct message, as the room
/// pushes it to the operator. A room line is the rooms stream's, not this one's.
fn seat_event(message: &Message) -> Option<Value> {
    if message.room != letibot_room::chat::DM_ROOM {
        return None;
    }
    Some(json!({
        "seq": message.seq,
        "ts": message.ts,
        "room": message.room,
        "author": message.author,
        "kind": message.kind,
        "to": message.to,
        "thread": message.thread,
        "text": message.text,
    }))
}

/// One room, as the chat reads it: the four numbers a badge is drawn from, and the names a person
/// knows the room by.
fn room_row(room: &RoomInfo) -> Value {
    let mut row = json!({
        "room": room.id,
        "members": room.members,
        "last_seq": room.last_seq,
        "unread": room.unread,
        "kind": room.kind,
        "project": room.project,
        "label": room.label,
    });
    if let Some(at) = room.archived_ms {
        row["archived_ms"] = json!(at);
    }
    row
}

/// One seat of `who`, with its box split out so a chat can group by it.
fn seat_row(seat: &Presence) -> Value {
    let host = SeatId::parse(&seat.seat_id)
        .map(|id| id.host().to_string())
        .unwrap_or_default();
    let mut row = json!({
        "name": seat.name,
        "id": seat.id,
        "seat_id": seat.seat_id,
        "kind": seat.kind,
        "connected": seat.connected,
        "project": seat.project,
        "label": seat.label,
        "doing": seat.doing,
        "box": host,
    });
    let view = seat
        .seat
        .as_ref()
        .and_then(|v| serde_json::to_value(v).ok())
        .unwrap_or(Value::Null);
    super::capability::add_to(&mut row, &view);
    row
}

/// Parse `read=<room>:<seq>,…` into marks. A pair that does not parse is skipped, never refused:
/// a stale mark must not cost the reader its room list.
pub fn read_marks(value: &str) -> Vec<(String, u64)> {
    value
        .split(',')
        .filter_map(|pair| {
            let (room, seq) = pair.rsplit_once(':')?;
            let room = room.trim();
            let seq = seq.trim().parse::<u64>().ok()?;
            (!room.is_empty()).then(|| (room.to_string(), seq))
        })
        .collect()
}

/// One message, as the chat reads it: the seven facts a line is drawn from.
fn message_row(message: &Message) -> Value {
    json!({
        "seq": message.seq,
        "ts": message.ts,
        "author": message.author,
        "kind": message.kind,
        "to": message.to,
        "thread": message.thread,
        "text": message.text,
    })
}

/// The room's own word for a refusal, in the shape a client matches on: the tag of its frame.
fn refusal_code(why: &Refused) -> String {
    serde_json::to_value(why)
        .ok()
        .and_then(|v| v.get("refused").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "refused".to_string())
}

/// A coordinator that answered a request with something else: said, with the word it answered as.
fn wrong_answer(what: &str, other: &Response) -> RoomError {
    let word = serde_json::to_value(other)
        .ok()
        .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "?".to_string());
    RoomError::Unreachable(format!("the room answered {what} with `{word}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_the_rooms_word_list_and_anything_else_is_refused_by_name() {
        for word in [
            "post", "fyi", "ask", "blocker", "decision", "announce", " fyi ",
        ] {
            assert!(kind_of(word).is_ok(), "{word}");
        }
        for word in ["", "shout", "POST"] {
            let why = kind_of(word).unwrap_err();
            assert!(why.contains("is not a `kind`"), "{why}");
            assert!(why.contains("`fyi`"), "the list of what fits: {why}");
            assert!(why.contains("nothing was sent"), "{why}");
        }
    }

    #[test]
    fn read_marks_split_on_the_last_colon_and_skip_what_does_not_parse() {
        assert_eq!(
            read_marks("host:12,project/abc:40, dm : 3,bad,x:y,:4"),
            vec![
                ("host".to_string(), 12),
                ("project/abc".to_string(), 40),
                ("dm".to_string(), 3),
            ]
        );
        assert!(read_marks("").is_empty());
    }

    #[test]
    fn a_room_that_is_not_there_is_404_and_a_room_nobody_reaches_is_503() {
        let refused = RoomError::Refused {
            code: "unknown_chat_room".into(),
            why: "there is no room `nowhere`".into(),
        };
        assert_eq!(refused.reply().0, 404);
        assert_eq!(refused.reply().1, "unknown_chat_room");
        let long = RoomError::Refused {
            code: "chat_too_long".into(),
            why: "4000".into(),
        };
        assert_eq!(long.reply().0, 400);
        let dark = RoomError::Unreachable("connection refused".into());
        let (status, code, _) = dark.reply();
        assert_eq!((status, code.as_str()), (503, "room_unreachable"));
    }
}
