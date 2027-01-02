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
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::chat::Presence;
use letibot_room::client::Client;
use letibot_room::{
    Attachment, Event, MarkView, Marks, Message, MessageRef, OPERATOR, Refused, Request, Response,
    RoomInfo, SayKind, Seat, SeatId, Speaker,
};
use serde_json::{Value, json};

/// How long an events stream waits for a message before it says it is still there.
pub const KEEPALIVE: Duration = Duration::from_secs(15);

/// How long a coordinator that could not read a `marks` frame is left unasked.
pub const MARKS_AGAIN: Duration = Duration::from_secs(300);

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
                    "unknown_chat_room" | "unknown_room" | "not_your_room" | "unknown_blob"
                    | "unknown_ref" | "ref_other_box" => 404,
                    // The line exists and this reader is not one of the ones it was said to. The
                    // room said nothing about it, and neither does this door.
                    "not_visible_to_you" => 403,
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
    streams: Mutex<Vec<(u64, SyncSender<Value>)>>,
    next_stream: AtomicU64,
    /// One end of every open `GET /v1/seats/events`, carrying the operator's DMs.
    seat_streams: Mutex<Vec<(u64, SyncSender<Value>)>>,
    next_seat_stream: AtomicU64,
    /// The `Say` frame's id: one per post, so a frame the room replays is recognisable.
    next_said: AtomicU64,
    /// This process's start, in every frame id: the room keeps ids across head-api restarts, and a
    /// counter that starts again at 0 would name an earlier line, which the room answers as a replay.
    boot: u128,
    /// When to ask for marks again after a coordinator could not read the frame. An older one
    /// closes the connection on it, so asking on every read would cut every stream.
    marks_again: Mutex<Option<std::time::Instant>>,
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
                boot: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
                marks_again: Mutex::new(None),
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
                row["read_seq"] = json!(mark);
            }
            out.push(row);
        }
        Ok(json!({ "rooms": out }))
    }

    /// The live seats on every linked box, as the room's `who` prints them (`name` is `name@box`),
    /// with who owns each box's hardware and services where the operator declared one. `all` answers
    /// the rows the room folds out of its default list - its own machinery, and a seat nobody has
    /// been heard from for a day - so a reader with its own "show all" has something to show.
    pub fn who(&self, all: bool) -> Result<Value, RoomError> {
        match self.ask(&Request::Who { all })? {
            Response::Who { rows, you, boxes } => Ok(json!({
                "you": you,
                "seats": rows.iter().map(seat_row).collect::<Vec<Value>>(),
                "boxes": boxes,
            })),
            other => Err(wrong_answer("who", &other)),
        }
    }

    /// The `blocker` lines in the newest window of every room the operator reads, and in `dm`,
    /// that no operator line has answered in their thread: what a seat stopped on, waiting.
    pub fn open_blockers(&self, window: u32, since_ms: u64) -> Result<Vec<Message>, RoomError> {
        let rows = match self.ask(&Request::Rooms)? {
            Response::Rooms { rows } => rows,
            other => return Err(wrong_answer("the room list", &other)),
        };
        let mut rooms: Vec<String> = rows.into_iter().map(|r| r.id).collect();
        if !rooms.iter().any(|r| r == letibot_room::chat::DM_ROOM) {
            rooms.push(letibot_room::chat::DM_ROOM.to_string());
        }
        let mut out = Vec::new();
        for room in rooms {
            let lines = self.history(&room, 0, Some(window))?;
            let answered: std::collections::HashSet<u64> = lines
                .iter()
                .filter(|m| m.author == OPERATOR)
                .filter_map(|m| m.thread)
                .collect();
            out.extend(lines.into_iter().filter(|m| {
                m.say_kind() == SayKind::Blocker
                    && m.author != OPERATOR
                    && m.ts >= since_ms
                    && !answered.contains(&m.seq)
            }));
        }
        out.sort_by_key(|m| (m.ts, m.seq));
        Ok(out)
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

    /// `room`'s messages after `since` and under `before` — `last` of them, newest, when it is
    /// given — and how far the room has come. A read: it moves no cursor and marks nothing seen.
    pub fn read(
        &self,
        room: &str,
        since: u64,
        last: Option<u32>,
        thread: Option<u64>,
        before: Option<u64>,
    ) -> Result<Value, RoomError> {
        let request = Request::Read {
            room: room.to_string(),
            since,
            last,
            thread,
            before,
        };
        match self.ask(&request)? {
            Response::History(history) => {
                let marks = self.marks(room).unwrap_or_default();
                Ok(json!({
                    "messages": with_marks(&history.rows, &marks),
                    "last_seq": history.last_seq,
                }))
            }
            other => Err(wrong_answer("the room's messages", &other)),
        }
    }

    /// What a `#<seq>` names: the line, the room that holds it, the root of the thread it hangs in,
    /// the thread, and the page this box's chat shows it on. The box counts every room with one
    /// counter, so the number alone names one line and the room comes back with it - which is the
    /// whole reason a writer of a ref never had to name the room.
    ///
    /// A ref that is not a ref is refused here, before a frame is sent, with `invalid_ref`; one that
    /// names another box comes back `ref_other_box` naming the door that can answer, because the
    /// peer link carries messages, not reads. A read in the room's own rule: it moves no cursor and
    /// marks nothing seen.
    pub fn resolve_ref(&self, text: &str) -> Result<Value, RoomError> {
        let Some(found) = MessageRef::parse(text) else {
            return Err(RoomError::Refused {
                code: "invalid_ref".into(),
                why: format!(
                    "`{text}` is not a message reference: `#12171`, or `lab1x1#12171` when the ref \
                     names another box"
                ),
            });
        };
        let request = Request::ResolveRef {
            seq: found.seq,
            host: found.host.clone(),
        };
        match self.ask(&request)? {
            Response::ResolvedRef {
                host,
                message,
                root,
                thread,
            } => {
                // The line's own row at the top level, so a chip needs no second read, and the
                // thread under it. Where a room read's row carries `thread` as the root's seq, here
                // `root` is that seq and `thread` is the rows: the answer is an anchor with its
                // thread, not a row in one.
                let mut answer = message_row(&message);
                answer["ref"] = json!(
                    MessageRef {
                        host: None,
                        seq: message.seq,
                    }
                    .to_string()
                );
                answer["host"] = json!(host);
                answer["root"] = json!(root);
                answer["excerpt"] = json!(excerpt(&message.text));
                answer["url"] = json!(message_url(&message.room, message.seq));
                answer["thread"] = json!(thread.iter().map(message_row).collect::<Vec<_>>());
                Ok(answer)
            }
            other => Err(wrong_answer("a message reference", &other)),
        }
    }

    /// Every marked message of `room`. A coordinator that predates marks refuses the frame, and
    /// then a room simply has none.
    pub fn marks(&self, room: &str) -> Result<Vec<MarkView>, RoomError> {
        let mut again = self
            .inner
            .marks_again
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if again.is_some_and(|at| std::time::Instant::now() < at) {
            return Ok(Vec::new());
        }
        let asked = self.ask(&Request::Marks {
            room: room.to_string(),
        });
        match asked {
            Ok(Response::Marks { rows, .. }) => Ok(rows),
            Ok(other) => Err(wrong_answer("the room's marks", &other)),
            Err(RoomError::Unreachable(why)) => {
                *again = Some(std::time::Instant::now() + MARKS_AGAIN);
                Err(RoomError::Unreachable(why))
            }
            Err(why) => Err(why),
        }
    }

    /// Pin or unpin one line as the operator; every rooms stream here hears the mark.
    pub fn pin(&self, room: &str, seq: u64, on: bool) -> Result<Marks, RoomError> {
        self.mark(Request::Pin {
            room: room.to_string(),
            seq,
            on,
        })
    }

    /// Put the operator's reaction on one line, or take it off.
    pub fn react(&self, room: &str, seq: u64, word: &str, on: bool) -> Result<Marks, RoomError> {
        self.mark(Request::React {
            room: room.to_string(),
            seq,
            word: word.to_string(),
            on,
        })
    }

    fn mark(&self, request: Request) -> Result<Marks, RoomError> {
        match self.ask(&request)? {
            Response::Marked { room, seq, marks } => {
                fan(&self.inner, mark_event(&room, seq, &marks));
                Ok(marks)
            }
            other => Err(wrong_answer("the room's answer to a mark", &other)),
        }
    }

    /// `room`'s lines whose text holds `text`, newest first, over the whole log.
    pub fn search(&self, room: &str, text: &str, last: Option<u32>) -> Result<Value, RoomError> {
        let request = Request::Search {
            room: room.to_string(),
            text: text.to_string(),
            last,
        };
        match self.ask(&request)? {
            Response::History(history) => {
                let marks = self.marks(room).unwrap_or_default();
                Ok(json!({
                    "messages": with_marks(&history.rows, &marks),
                    "last_seq": history.last_seq,
                }))
            }
            other => Err(wrong_answer("the room's search", &other)),
        }
    }

    /// Every pinned `announce` in the rooms this seat may read, newest pin first. An archived room
    /// holds no banner; a room whose marks will not read is skipped rather than failing the rest.
    pub fn announcements(&self) -> Result<Value, RoomError> {
        let rows = match self.ask(&Request::Rooms)? {
            Response::Rooms { rows } => rows,
            other => return Err(wrong_answer("the room list", &other)),
        };
        let mut out = Vec::new();
        for info in rows.iter().filter(|r| r.archived_ms.is_none()) {
            if let Ok(marks) = self.marks(&info.id) {
                out.extend(announcements_of(&info.id, &marks));
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a["ms"].as_u64().unwrap_or(0)));
        Ok(json!({ "announcements": out }))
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
        self.say_refs(room, text, to, thread, kind, Vec::new())
    }

    /// [`Rooms::say`] with the rows the line is about.
    pub fn say_refs(
        &self,
        room: &str,
        text: &str,
        to: Option<String>,
        thread: Option<u64>,
        kind: SayKind,
        refs: Vec<letibot_room::Ref>,
    ) -> Result<u64, RoomError> {
        self.say_with(room, text, to, thread, kind, refs, Vec::new())
    }

    /// [`Rooms::say_refs`] with blob ids from [`Rooms::put_blob`] the line carries.
    #[allow(clippy::too_many_arguments)]
    pub fn say_with(
        &self,
        room: &str,
        text: &str,
        to: Option<String>,
        thread: Option<u64>,
        kind: SayKind,
        refs: Vec<letibot_room::Ref>,
        attachments: Vec<String>,
    ) -> Result<u64, RoomError> {
        let id = format!(
            "head-api-{}-{}",
            self.inner.boot,
            self.inner.next_said.fetch_add(1, Ordering::SeqCst)
        );
        let request = Request::Say {
            id,
            room: room.to_string(),
            text: text.to_string(),
            to,
            thread,
            refs,
            attachments,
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

    /// Store one file in the coordinator's blob store, in parts, and answer what a message names.
    /// The store has no audience until a line names the id, so this is not gated on a room.
    pub fn put_blob(&self, name: &str, mime: &str, bytes: &[u8]) -> Result<Attachment, RoomError> {
        let upload = format!(
            "head-api-up-{}-{}",
            self.inner.boot,
            self.inner.next_said.fetch_add(1, Ordering::SeqCst)
        );
        let mut parts: Vec<&[u8]> = bytes.chunks(letibot_room::blob::MAX_PART).collect();
        if parts.is_empty() {
            parts.push(&[]);
        }
        let last = parts.len() - 1;
        for (i, chunk) in parts.iter().enumerate() {
            let request = Request::PutBlob {
                upload: upload.clone(),
                name: name.to_string(),
                mime: mime.to_string(),
                part: i as u32,
                last: i == last,
                data: letibot_room::blob::encode_base64(chunk),
            };
            match self.ask(&request)? {
                Response::Blob {
                    attachment: Some(a),
                } if i == last => return Ok(a),
                Response::Blob { .. } if i < last => {}
                other => return Err(wrong_answer("the blob store's answer to a part", &other)),
            }
        }
        Err(RoomError::Unreachable(
            "the blob store took the last part and named no blob".into(),
        ))
    }

    /// One blob's bytes and what it is, read part by part from the coordinator's store.
    pub fn get_blob(&self, id: &str) -> Result<(Attachment, Vec<u8>), RoomError> {
        let mut out = Vec::new();
        loop {
            let request = Request::GetBlob {
                id: id.to_string(),
                offset: out.len() as u64,
            };
            match self.ask(&request)? {
                Response::BlobPart {
                    attachment,
                    data,
                    last,
                    ..
                } => {
                    let bytes = letibot_room::blob::decode_base64(&data);
                    // A part with no bytes that is not the last would loop forever.
                    let stuck = bytes.is_empty() && !last;
                    out.extend_from_slice(&bytes);
                    if last || stuck || out.len() > letibot_room::blob::MAX_BLOB {
                        return Ok((attachment, out));
                    }
                }
                other => return Err(wrong_answer("the blob store's answer to a read", &other)),
            }
        }
    }

    /// The end of an events stream that is not the room's: the id to take it off again with, and
    /// the messages. Subscribe before opening the connection, so nothing said in between is lost.
    pub fn subscribe(&self) -> (u64, Receiver<Value>) {
        let (tx, rx) = mpsc::sync_channel(STREAM_QUEUE);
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

    /// One end of `GET /v1/seats/events`: the operator's DMs, as the coordinator pushes them
    /// to the operator's connection. Subscribe before opening the connection, so a DM in between
    /// is lost to nobody.
    pub fn subscribe_seats(&self) -> (u64, Receiver<Value>) {
        let (tx, rx) = mpsc::sync_channel(STREAM_QUEUE);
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

    /// The coordinator's discovery read, every seat across the boxes it knows, and the declared
    /// owner of each box that has one.
    pub fn who_rows(&self, all: bool) -> Result<Value, RoomError> {
        match self.ask(&Request::Who { all })? {
            Response::Who { rows, you, boxes } => {
                Ok(json!({ "rows": rows, "you": you, "boxes": boxes }))
            }
            other => Err(wrong_answer("the who list", &other)),
        }
    }

    /// One direct message said as the operator, and its `seq`. The room never pushes an
    /// author their own words back, so the line is fanned to every seats stream here.
    pub fn dm(&self, to: &str, text: &str) -> Result<u64, RoomError> {
        let id = format!(
            "head-api-{}-{}",
            self.inner.boot,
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
        // A mark made from the TUI, a seat or a linked box reaches the streams the same way a
        // line does. This connection's own marks are fanned by `mark`: the room skips the maker.
        let marked = Arc::clone(&self.inner);
        let on_mark: letibot_room::client::MarkHook = Arc::new(move |room, seq, marks| {
            fan(&marked, mark_event(room, seq, marks));
        });
        match Client::connect_marked(
            &self.inner.socket,
            Speaker::top_level(OPERATOR),
            letibot_room::host_key(),
            Seat::Operator,
            wake,
            on_mark,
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

/// Rows an events stream may hold unsent. A client that stops reading is dropped at this many,
/// so its queue never grows past it; it reconnects and reads again.
pub const STREAM_QUEUE: usize = 1024;

/// Each open stream gets the row; one that has gone or is this far behind comes off the list.
fn fan(inner: &Arc<Inner>, row: Value) {
    let mut streams = inner.streams.lock().unwrap_or_else(|e| e.into_inner());
    offer(&mut streams, &row);
}

/// Each open seats stream gets the DM row; one that has gone or is full comes off the list.
fn fan_seats(inner: &Arc<Inner>, row: Value) {
    let mut streams = inner.seat_streams.lock().unwrap_or_else(|e| e.into_inner());
    offer(&mut streams, &row);
}

/// Never blocks: a full queue drops its stream, whose handler then sees the end and closes.
fn offer(streams: &mut Vec<(u64, SyncSender<Value>)>, row: &Value) {
    streams.retain(|(_, tx)| tx.try_send(row.clone()).is_ok());
}

/// The one message a seats stream carries from the hub - a direct message, as the room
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
        "attachments": message.attachments,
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
/// A raw `who` row (a serialised `Presence`) as `GET /v1/rooms/who` spells it.
pub fn who_json(row: &Value) -> Value {
    serde_json::from_value::<Presence>(row.clone())
        .map(|p| seat_row(&p))
        .unwrap_or_else(|_| row.clone())
}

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
        // The verdicts the coordinator derived once for every listing, so a chat folds the same rows
        // the room and the head fold instead of re-deriving an age it has no way to measure.
        "infra": seat.infra,
        "gone": seat.gone,
        "package": seat.package,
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

/// How much of a line a chip shows before it sends the reader to the whole of it.
pub const EXCERPT_CHARS: usize = 160;

/// The line as a chip reads it: its first line, cut to [`EXCERPT_CHARS`] with an ellipsis when there
/// was more. The whole of it is the answer's `text`.
fn excerpt(text: &str) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    let kept: String = first.chars().take(EXCERPT_CHARS).collect();
    if first.chars().count() > EXCERPT_CHARS {
        format!("{kept}…")
    } else {
        kept
    }
}

/// The page this box's chat shows one message on: `/room/<room>?msg=<seq>`, the room percent-encoded
/// because a project room's id holds a `/` of its own. A client that hosts its own view builds the
/// link from `room` and `seq` and may ignore this; the box answers it so a resolved ref is a link a
/// reader can follow rather than an argument to make again.
fn message_url(room: &str, seq: u64) -> String {
    format!("/room/{}?msg={seq}", room.replace('/', "%2F"))
}

/// One message, as the chat reads it: the facts a line is drawn from, and the rows it is about.
/// `room` lets a pushed row be filed into the room it belongs to without a refetch.
fn message_row(message: &Message) -> Value {
    let mut row = json!({
        "seq": message.seq,
        "ts": message.ts,
        "room": message.room,
        "say": message.say_kind().word(),
        "author": message.author,
        "kind": message.kind,
        "to": message.to,
        "thread": message.thread,
        "text": message.text,
        "refs": shown_refs(&message.refs),
    });
    if !message.attachments.is_empty() {
        row["attachments"] = json!(message.attachments);
    }
    row
}

/// The refs a reader follows: the room's own bookkeeping kinds (what a line asks, the label it was
/// said under, a relay) are how it is drawn, not what it is about.
fn shown_refs(refs: &[letibot_room::Ref]) -> Vec<Value> {
    refs.iter()
        .filter(|r| {
            !matches!(
                r.kind.as_str(),
                letibot_room::chat::SAY | letibot_room::NICK | letibot_room::RELAYS
            )
        })
        .map(|r| json!({ "kind": r.kind, "id": r.id }))
        .collect()
}

/// Message rows with each one's pin and reactions written in.
fn with_marks(rows: &[Message], marks: &[MarkView]) -> Vec<Value> {
    rows.iter()
        .map(|m| {
            let mut row = message_row(m);
            if let Some(mark) = marks.iter().find(|x| x.seq == m.seq) {
                put_marks(&mut row, &mark.marks);
            }
            row
        })
        .collect()
}

/// `reactions` and `pinned` as a message row carries them. `mine` is the operator's own.
pub fn put_marks(row: &mut Value, marks: &Marks) {
    row["reactions"] = reactions_json(marks);
    if let Some(p) = &marks.pinned {
        row["pinned"] = json!({ "by": p.by, "ms": p.ms });
    }
}

fn reactions_json(marks: &Marks) -> Value {
    Value::Array(
        marks
            .reactions
            .iter()
            .map(|(word, who)| {
                json!({
                    "emoji": word,
                    "count": who.len(),
                    "by": who,
                    "mine": who.contains(OPERATOR),
                })
            })
            .collect(),
    )
}

/// The `mark` event a rooms stream carries when a pin or a reaction moved.
fn mark_event(room: &str, seq: u64, marks: &Marks) -> Value {
    json!({
        "event": "mark",
        "room": room,
        "seq": seq,
        "pinned": marks.pinned.as_ref().map(|p| json!({
            "by": p.by,
            "ms": p.ms,
            "author": p.author,
            "ts": p.ts,
            "text": p.text,
        })),
        "reactions": reactions_json(marks),
    })
}

/// A room's pins as the strip draws them, newest pin first.
pub fn pins_json(marks: &[MarkView]) -> Value {
    let mut pins: Vec<&MarkView> = marks.iter().filter(|m| m.marks.pinned.is_some()).collect();
    pins.sort_by_key(|m| std::cmp::Reverse(m.marks.pinned.as_ref().map_or(0, |p| p.ms)));
    Value::Array(
        pins.into_iter()
            .filter_map(|m| {
                let p = m.marks.pinned.as_ref()?;
                Some(json!({
                    "seq": m.seq,
                    "by": p.by,
                    "ms": p.ms,
                    "author": p.author,
                    "ts": p.ts,
                    "text": p.text,
                    "say": if p.say.is_empty() { "post" } else { p.say.as_str() },
                }))
            })
            .collect(),
    )
}

/// The banners `room`'s marks hold: every pinned `announce`, newest pin first. A pin is how an
/// announcement stays up until somebody resolves it, and unpinning is the resolution.
pub fn announcements_of(room: &str, marks: &[MarkView]) -> Vec<Value> {
    let mut pins: Vec<&MarkView> = marks
        .iter()
        .filter(|m| {
            m.marks
                .pinned
                .as_ref()
                .is_some_and(|p| p.say == SayKind::Announce.word())
        })
        .collect();
    pins.sort_by_key(|m| std::cmp::Reverse(m.marks.pinned.as_ref().map_or(0, |p| p.ms)));
    pins.into_iter()
        .filter_map(|m| {
            let p = m.marks.pinned.as_ref()?;
            Some(json!({
                "room": room,
                "seq": m.seq,
                "by": p.by,
                "ms": p.ms,
                "author": p.author,
                "ts": p.ts,
                "text": p.text,
            }))
        })
        .collect()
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
    fn a_stream_that_stops_reading_is_dropped_at_its_queue_bound() {
        let rooms = Rooms::at(PathBuf::from("/nowhere.sock"));
        let (slow, slow_rx) = rooms.subscribe();
        let (_, quick_rx) = rooms.subscribe();
        let (_, seats_rx) = rooms.subscribe_seats();
        for n in 0..STREAM_QUEUE {
            fan(&rooms.inner, json!({ "n": n }));
            assert_eq!(quick_rx.recv().unwrap()["n"], json!(n));
        }
        assert_eq!(rooms.inner.streams.lock().unwrap().len(), 2);
        fan(&rooms.inner, json!({ "n": STREAM_QUEUE }));
        let left: Vec<u64> = rooms
            .inner
            .streams
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0)
            .collect();
        assert!(!left.contains(&slow), "{left:?}");
        assert_eq!(left.len(), 1);
        assert_eq!(quick_rx.recv().unwrap()["n"], json!(STREAM_QUEUE));
        // The dropped stream drains what it holds, then sees the end.
        assert_eq!(slow_rx.try_iter().count(), STREAM_QUEUE);
        assert!(matches!(
            slow_rx.recv_timeout(std::time::Duration::from_millis(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        for n in 0..=STREAM_QUEUE {
            fan_seats(&rooms.inner, json!({ "n": n }));
        }
        assert!(rooms.inner.seat_streams.lock().unwrap().is_empty());
        assert_eq!(seats_rx.try_iter().count(), STREAM_QUEUE);
    }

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

    fn line(room: &str, seq: u64, say: Option<&str>) -> Message {
        Message {
            seq,
            ts: 10,
            room: room.into(),
            author: "s-a".into(),
            kind: Seat::Session,
            to: None,
            thread: None,
            refs: say
                .map(|w| {
                    vec![letibot_room::Ref {
                        kind: letibot_room::chat::SAY.into(),
                        id: w.into(),
                    }]
                })
                .unwrap_or_default(),
            attachments: Vec::new(),
            text: "hi".into(),
            via: Vec::new(),
        }
    }

    /// A pushed row names its room and its kind, so an open room files it without a refetch and
    /// a line from another room is told apart; the kind ref itself is not shown as a ref.
    #[test]
    fn a_message_row_names_its_room_and_its_kind() {
        let row = message_row(&line("project/abc", 3, Some("announce")));
        assert_eq!(row["room"], "project/abc");
        assert_eq!(row["say"], "announce");
        assert_eq!(row["refs"], json!([]));
        assert_eq!(message_row(&line("host", 4, None))["say"], "post");
    }

    fn pinned(seq: u64, ms: u64, say: &str) -> MarkView {
        MarkView {
            room: "host".into(),
            seq,
            marks: Marks {
                pinned: Some(letibot_room::Pinned {
                    by: "operator".into(),
                    ms,
                    author: "s-a".into(),
                    ts: 1,
                    text: format!("line {seq}"),
                    say: say.into(),
                }),
                reactions: Default::default(),
            },
        }
    }

    /// Only a pinned `announce` is a banner, newest pin first; a pinned post or decision, an old
    /// pin with no kind, and a line with reactions alone are not.
    #[test]
    fn a_banner_is_a_pinned_announce_newest_pin_first() {
        let marks = vec![
            pinned(1, 5, "announce"),
            pinned(2, 9, "announce"),
            pinned(3, 7, ""),
            pinned(4, 8, "decision"),
            MarkView {
                room: "host".into(),
                seq: 5,
                marks: Marks::default(),
            },
        ];
        let got = announcements_of("host", &marks);
        let seqs: Vec<u64> = got.iter().filter_map(|a| a["seq"].as_u64()).collect();
        assert_eq!(seqs, vec![2, 1]);
        assert_eq!(got[0]["room"], "host");
        assert_eq!(got[0]["by"], "operator");
        assert_eq!(got[0]["text"], "line 2");
        assert_eq!(pins_json(&marks)[0]["say"], "announce");
        assert_eq!(pins_json(&marks)[1]["say"], "decision");
        assert_eq!(pins_json(&marks)[2]["say"], "post");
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
