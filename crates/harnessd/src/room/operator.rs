//! The operator's seat on the host coordinator. A head asks its daemon (`ClientFrame::RoomChat`),
//! the daemon refuses a tool call at `peer::door`, and this speaks to the coordinator as
//! `operator`. The author is the connection's, so a request cannot name another.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use letibot_room::client::Client;
use letibot_room::{OPERATOR, Request, Seat, Speaker};
use letibot_sessionlog::registry::{RoomChatFanout, RoomChatSeat, RoomMarkFanout};
use serde_json::{Value, json};

/// One lazily opened operator connection per daemon, shared by every head attached to it.
/// The room keeps one read cursor per principal and every head speaks as `operator`, so
/// the per-head cursors live here and the room's moves only as far as the least-seen head.
pub struct OperatorSeat {
    socket: PathBuf,
    client: Mutex<Option<Client>>,
    /// Each head's inbox cursor, by the id the daemon named it at attach. An entry appears on
    /// the head's first chat request and goes when its connection ends.
    read: Mutex<BTreeMap<String, u64>>,
    /// How far the operator has read each channel, by channel key. It lives with the daemon, so a
    /// head that attaches later does not count what was read as unread.
    marks: Mutex<BTreeMap<String, u64>>,
    /// The daemon's way of reading one room message in a session's own name. `None` on a daemon
    /// with no room links, whose answer is then that it cannot ask.
    record: Mutex<Option<RecordReader>>,
    /// The daemon's fan-out to the heads that have chatted, handed over by
    /// [`letibot_sessionlog::registry::Registry::set_room_chat`] when it takes this seat. A seat no
    /// daemon installed has none, and then a pushed message goes nowhere.
    fanout: Mutex<Option<RoomChatFanout>>,
    /// The same heads, as a pin or a reaction that moved on a line is written to them.
    fanout_marks: Mutex<Option<RoomMarkFanout>>,
}

/// One room message read in `session`'s own name: the room, the seq, and the text or the reason
/// there is none. A closure rather than the room's link, so this seat compiles without a daemon.
pub type RecordReader =
    Arc<dyn Fn(&str, &str, u64) -> Result<Option<String>, String> + Send + Sync>;

impl OperatorSeat {
    pub fn new(socket: PathBuf) -> Arc<OperatorSeat> {
        Arc::new(OperatorSeat {
            socket,
            client: Mutex::new(None),
            read: Mutex::new(BTreeMap::new()),
            marks: Mutex::new(BTreeMap::new()),
            record: Mutex::new(None),
            fanout: Mutex::new(None),
            fanout_marks: Mutex::new(None),
        })
    }

    /// The daemon's way of reading a record in a session's own name, installed where the seat is.
    pub fn reading_records(self: &Arc<Self>, reader: RecordReader) {
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = Some(reader);
    }

    /// The seat a registry takes for `RoomChat`: one ask per head's request, one gone per
    /// head that left, and the slot the daemon hands its fan-out to.
    pub fn seat(self: &Arc<Self>) -> RoomChatSeat {
        let ask = {
            let seat = Arc::clone(self);
            Arc::new(move |head: &str, op: Value| seat.ask(head, op))
        };
        let gone = {
            let seat = Arc::clone(self);
            Arc::new(move |head: &str| seat.head_gone(head))
        };
        let attach = {
            let seat = Arc::clone(self);
            Arc::new(move |fanout: RoomChatFanout| {
                *seat.fanout.lock().unwrap_or_else(|e| e.into_inner()) = Some(fanout);
            })
        };
        let attach_marks = {
            let seat = Arc::clone(self);
            Arc::new(move |fanout: RoomMarkFanout| {
                *seat.fanout_marks.lock().unwrap_or_else(|e| e.into_inner()) = Some(fanout);
            })
        };
        RoomChatSeat {
            ask,
            gone,
            attach,
            attach_marks,
        }
    }

    /// Every head that has chatted hears this message but `except`, which wrote it: a head's own
    /// words are already on its screen, and a second copy would draw twice.
    fn fan(&self, except: Option<&str>, message: Value, names_you: bool) {
        let fanout = self
            .fanout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(fanout) = fanout {
            fanout(except, message, names_you);
        }
    }

    /// A pin or a reaction moved on a line this seat may read: every head that chats hears it, so
    /// the line's marks change in place. The room skips the connection that made the mark, so the
    /// head whose `/pin` it was gets the change from its own answer and not twice.
    fn fan_mark(&self, room: &str, seq: u64, marks: &letibot_room::chat::Marks) {
        let fanout = self
            .fanout_marks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let (Some(fanout), Ok(value)) = (fanout, serde_json::to_value(marks)) {
            fanout(room.to_string(), seq, value);
        }
    }

    /// Chat the coordinator pushed to this connection: a session's words reach the heads without
    /// waiting for a poll. The room pushes under the author's own name, so this connection never
    /// hears the words it said itself.
    fn pushed(&self, message: &letibot_room::Message, names_you: bool) {
        if let Ok(value) = serde_json::to_value(message) {
            self.fan(None, value, names_you);
        }
    }

    /// One room message whole, read in the name of the session the op names. The answer is the
    /// room's text, or one sentence saying why there is none - no coordinator, no connection for
    /// that session, a message the room has let go.
    fn record(self: &Arc<Self>, op: &Value) -> Value {
        let session = op
            .get("session")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let room = op.get("room").and_then(Value::as_str).unwrap_or_default();
        let seq = op.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let why = match self
            .record
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            None => "this daemon holds no room to read with".to_string(),
            Some(read) => match read(session, room, seq) {
                Ok(Some(text)) => {
                    return json!({"type": "record", "room": room, "seq": seq, "text": text});
                }
                Ok(None) => format!("the room no longer holds #{seq}"),
                Err(why) => why,
            },
        };
        json!({"type": "record", "room": room, "seq": seq, "error": why})
    }

    /// A head's connection ended: its cursor stops holding the shared one back.
    fn head_gone(&self, head: &str) {
        self.read
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(head);
    }

    /// One chat request from one head. `op` is a room `Request`; anything outside the chat set
    /// is refused, so the queue's verbs and `notify` stay out of a head's reach. The `mark` and
    /// `record` ops are this seat's own: they name no room verb. A `marks` op naming no room is the
    /// seat's reading cursors; one naming a room is the room's own read of its pins and reactions.
    /// Three verbs outside the chat set are in it as well, because a person and not a model is
    /// their actor: `invite`, `leave` and `release`. The comment at each says why.
    pub fn ask(self: &Arc<Self>, head: &str, op: Value) -> Value {
        // The marks are this seat's own state, not the coordinator's.
        let mut marks = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        match op.get("type").and_then(Value::as_str) {
            // The seat's own reading cursors, which name no room. A `marks` request WITH a room is
            // the room's own read of the pins and reactions on that room's lines, and goes on to
            // the coordinator below.
            Some("marks") if op.get("room").is_none() => {
                return json!({"type": "marks", "marks": *marks});
            }
            Some("mark") => {
                if let (Some(key), Some(seq)) = (
                    op.get("key").and_then(Value::as_str),
                    op.get("seq").and_then(Value::as_u64),
                ) {
                    let at = marks.entry(key.to_string()).or_insert(0);
                    *at = (*at).max(seq);
                }
                return json!({"type": "marked"});
            }
            _ => {}
        }
        drop(marks);
        // The record a chat row points at, read in the name of the session that was sent it: a
        // long post's row carries its first line and a pointer, and a head's popup is how a person
        // reads the rest. The operator's own seat could not - a dm is its two ends' to read.
        if op.get("type").and_then(Value::as_str) == Some("record") {
            return self.record(&op);
        }
        let request: Request = match serde_json::from_value(op) {
            Ok(r) => r,
            Err(e) => return json!({"error": format!("not a room request: {e}")}),
        };
        if !matches!(
            request,
            Request::Rooms
                | Request::Say { .. }
                | Request::Dm { .. }
                | Request::Read { .. }
                | Request::Search { .. }
                | Request::Pin { .. }
                | Request::React { .. }
                | Request::Marks { .. }
                | Request::Dms { .. }
                // A `#<seq>` in a row a head draws: the head has the number and no door of its own
                // to the coordinator, and the person's seat is the reader the ref is written for.
                | Request::ResolveRef { .. }
                | Request::Roster { .. }
                | Request::Inbox { .. }
                | Request::Ack { .. }
                | Request::Signals
                | Request::PutBlob { .. }
                | Request::GetBlob { .. }
                // A room put out of sight is a chat request: the operator's seat is the one a
                // head, or a bridge acting for a person, reaches it from.
                | Request::ArchiveRoom { .. }
                | Request::UnarchiveRoom { .. }
                // Membership is plainly a person's: the TUI's `/invite` and `/leave` compose
                // exactly these, and the coordinator already lets a wide seat do both in any
                // project (`server.rs`, `Request::Invite` / `Request::Leave`).
                | Request::Invite { .. }
                | Request::Leave { .. }
                // The one ownership verb with no session-side escape: the server's wide branch
                // hunts the scope across every project because this seat has none, and it is the
                // only door that clears a claim its owner will not (`docs/room.md`, Ownership).
                | Request::Release { .. }
        ) {
            return json!({"error": "the operator seat takes chat requests only"});
        }
        // A head that chats has a cursor from its first request, at nothing seen: until it
        // draws and acks, it holds the shared cursor where it was.
        let request = {
            let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
            match request {
                Request::Ack { seq } => {
                    read.insert(head.to_string(), seq);
                    Request::Ack {
                        seq: read.values().copied().min().unwrap_or(seq),
                    }
                }
                other => {
                    read.entry(head.to_string()).or_insert(0);
                    other
                }
            }
        };
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let wake = Arc::new(|_: &letibot_room::Event| {});
            // This connection follows marks, so a pin or a reaction made in a seat, in another
            // head or on a linked box reaches the heads that chat. Installed at the connect, so a
            // mark moved before a head's first ask is not lost on the floor.
            let seat = Arc::clone(self);
            let on_mark: letibot_room::client::MarkHook =
                Arc::new(move |room, seq, marks| seat.fan_mark(room, seq, marks));
            match Client::connect_marked(
                &self.socket,
                Speaker::top_level(OPERATOR),
                letibot_room::host_key(),
                Seat::Operator,
                wake,
                on_mark,
            ) {
                Ok(c) => {
                    // The hook is the live half of this seat: what the coordinator pushes to the
                    // operator lands here and goes on to the heads. Installed at the connect, so a
                    // message pushed before a head's first ask is not lost on the floor.
                    let seat = Arc::clone(self);
                    c.on_chat(Arc::new(move |m, names_you| seat.pushed(m, names_you)));
                    *slot = Some(c);
                }
                Err(e) => {
                    return json!({"error": format!("the host coordinator is not reachable: {e}")});
                }
            }
        }
        let talk = matches!(request, Request::Say { .. } | Request::Dm { .. });
        let answered = slot.as_ref().expect("just seated").request(&request);
        // A head's own words are fanned out here and not by the coordinator: the room skips the
        // author's connection, and every head shares this one, so the other heads would wait for a
        // poll to hear them.
        let said = match &answered {
            Ok(letibot_room::Response::Said { message, .. }) if talk => {
                serde_json::to_value(message)
                    .ok()
                    .map(|v| (message.names(OPERATOR), v))
            }
            _ => None,
        };
        // A mark's answer is fanned to every head for the same reason: the room skips the
        // connection that made the mark, and every head shares this one, so another head would
        // wait for a poll to see the pin. The asking head hears it twice and merges one answer.
        let moved = match &answered {
            Ok(letibot_room::Response::Marked { room, seq, marks }) => {
                Some((room.clone(), *seq, marks.clone()))
            }
            _ => None,
        };
        let reply = match answered {
            Ok(r) => serde_json::to_value(r).unwrap_or_else(|e| json!({"error": e.to_string()})),
            Err(e) => {
                *slot = None;
                json!({"error": e.to_string()})
            }
        };
        // The fan-out writes to other heads' sockets, so it is done with this seat's client lock
        // released: one slow head must not hold the next head's request.
        drop(slot);
        if let Some((names_you, message)) = said {
            self.fan(Some(head), message, names_you);
        }
        if let Some((room, seq, marks)) = moved {
            self.fan_mark(&room, seq, &marks);
        }
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve(name: &str) -> (letibot_room::server::Server, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("letibot-opseat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("room.sock");
        let server = letibot_room::server::Server::serve(&sock, letibot_room::Room::new()).unwrap();
        (server, sock)
    }

    /// A seat installed on a registry, with the heads `head` given a sink each: what a head's
    /// connection does in `sessionlog`, done here so the fan-out can be read by the test.
    /// The four-part answer is a listing, not a type: naming it would name the test's own shape.
    #[allow(clippy::type_complexity)]
    fn seated(
        name: &str,
        heads: &[&str],
    ) -> (
        letibot_room::server::Server,
        PathBuf,
        Arc<OperatorSeat>,
        Arc<Mutex<Vec<(String, Value)>>>,
    ) {
        let (server, sock) = serve(name);
        let seat = OperatorSeat::new(sock.clone());
        let heard: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let registry = letibot_sessionlog::registry::Registry::new();
        registry.set_room_chat(seat.seat());
        for head in heads {
            let heard = Arc::clone(&heard);
            let name = head.to_string();
            registry.chat_head(
                head,
                Arc::new(move |message, _names_you| {
                    heard.lock().unwrap().push((name.clone(), message));
                }),
            );
        }
        // Both heads have chatted, so the seat's connection to the coordinator exists.
        for head in heads {
            assert_eq!(seat.ask(head, json!({"type": "rooms"}))["type"], "rooms");
        }
        (server, sock, seat, heard)
    }

    /// The same seat, with the heads' mark sinks as well: what a head's connection registers for a
    /// pin or a reaction that moved. Each entry is the head, the room, the line and its marks.
    #[allow(clippy::type_complexity)]
    fn seated_marks(
        name: &str,
        heads: &[&str],
    ) -> (
        letibot_room::server::Server,
        PathBuf,
        Arc<OperatorSeat>,
        Arc<Mutex<Vec<(String, String, u64, Value)>>>,
    ) {
        let (server, sock) = serve(name);
        let seat = OperatorSeat::new(sock.clone());
        let heard: Arc<Mutex<Vec<(String, String, u64, Value)>>> = Arc::default();
        let registry = letibot_sessionlog::registry::Registry::new();
        registry.set_room_chat(seat.seat());
        for head in heads {
            let heard = Arc::clone(&heard);
            let who = head.to_string();
            registry.chat_marks_head(
                head,
                Arc::new(move |room, seq, marks| {
                    heard.lock().unwrap().push((who.clone(), room, seq, marks));
                }),
            );
        }
        for head in heads {
            assert_eq!(seat.ask(head, json!({"type": "rooms"}))["type"], "rooms");
        }
        (server, sock, seat, heard)
    }

    /// A message the coordinator pushes to the operator's seat reaches every head that has chatted,
    /// with no head asking for anything: this is the whole of live delivery on the daemon's side.
    #[test]
    fn a_pushed_message_reaches_every_chatting_head() {
        let (server, sock, _seat, heard) = seated("fanout", &["h1", "h2"]);
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let other = crate::room::link::SessionRoom::connect(
            "s-op-live",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        other
            .call(
                "say",
                &json!({"room": "host", "text": "pushed, not polled", "kind": "announce"}),
            )
            .expect("the session's word lands");
        let reached = |head: &str| -> bool {
            heard
                .lock()
                .unwrap()
                .iter()
                .any(|(h, m)| h == head && m["text"] == "pushed, not polled")
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !(reached("h1") && reached("h2")) {
            assert!(
                std::time::Instant::now() < deadline,
                "the push never reached both heads: {:?}",
                heard.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(other);
        server.stop();
    }

    /// #8125: a record the room filed is pushed to every head WHOLE. The pointer is for a model's
    /// wake; the operator's seat is a person's - every head's room pane - and drew the pointer until
    /// the view reloaded from history.
    #[test]
    fn a_pushed_record_reaches_every_chatting_head_whole() {
        let (server, sock, _seat, heard) = seated("fanout-record", &["h1", "h2"]);
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let other = crate::room::link::SessionRoom::connect(
            "s-op-record",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        const FIRST: &str = "pushed whole, not polled:";
        let long = format!("{FIRST} {}", "x".repeat(700 - FIRST.len() - 1));
        assert!(long.len() > letibot_room::chat::RECORD_INLINE);
        let said = other
            .call(
                "say",
                &json!({"room": "host", "text": long, "kind": "announce"}),
            )
            .expect("the session's word lands");
        let seq: u64 = said
            .split('#')
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .expect("the answer names the seq");
        let reached = |head: &str| -> Option<Value> {
            heard
                .lock()
                .unwrap()
                .iter()
                .find(|(h, m)| h == head && m["seq"] == json!(seq))
                .map(|(_, m)| m.clone())
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reached("h1").is_none() || reached("h2").is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the push never reached both heads: {:?}",
                heard.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for head in ["h1", "h2"] {
            let m = reached(head).expect("just seen");
            assert_eq!(m["text"], json!(long), "{head} is pushed the record: {m}");
        }
        drop(other);
        server.stop();
    }

    /// A session's daemon reports how a wake ended and the room's scorecard shows it: the tokens
    /// of a silent wake are charged to the message that rang it.
    #[test]
    fn a_silent_wake_reported_by_the_daemon_reaches_the_scorecard() {
        let (server, sock) = serve("silent-wake");
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let me = crate::room::link::SessionRoom::connect(
            "s-quiet",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        let said = me
            .call(
                "say",
                &json!({"room": "host", "text": "passing by: build is red",  "kind": "announce"}),
            )
            .expect("the word lands");
        let seq: u64 = said
            .split('#')
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .expect("the answer names the seq");
        crate::room::link::wake_ended("s-quiet", vec![seq], true, true, 250);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let card = server.scorecard();
            if let Some(r) = card.senders.iter().find(|r| r.silent_tokens == 250) {
                assert_eq!((r.wakes, r.silent), (1, 1));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never recorded: {card:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(me);
        server.stop();
    }

    /// The head that wrote a message already has it on its screen: the daemon pushes it to the
    /// other heads only, because a second copy would draw the line twice.
    #[test]
    fn the_authors_own_message_is_not_pushed_back() {
        let (server, _sock, seat, heard) = seated("author", &["h1", "h2"]);
        let said = seat.ask(
            "h1",
            json!({"type": "say", "id": "1", "room": "host", "text": "mine alone"}),
        );
        assert_eq!(said["type"], "said", "{said}");
        let reached = |head: &str| -> bool {
            heard
                .lock()
                .unwrap()
                .iter()
                .any(|(h, m)| h == head && m["text"] == "mine alone")
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !reached("h2") {
            assert!(
                std::time::Instant::now() < deadline,
                "the other head never heard it: {:?}",
                heard.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !reached("h1"),
            "the author was pushed its own message: {:?}",
            heard.lock().unwrap()
        );
        server.stop();
    }

    #[test]
    fn the_operator_lists_and_posts_through_the_seat() {
        let (server, sock) = serve("post");
        let seat = OperatorSeat::new(sock);
        let rooms = seat.ask("h1", json!({"type": "rooms"}));
        assert_eq!(rooms["type"], "rooms");
        assert_eq!(rooms["rows"][0]["id"], "host");
        let said = seat.ask(
            "h1",
            json!({"type": "say", "id": "1", "room": "host", "text": "hi"}),
        );
        assert_eq!(said["type"], "said", "{said}");
        assert_eq!(said["message"]["author"], "operator");
        assert_eq!(said["message"]["kind"], "operator");
        let read = seat.ask("h1", json!({"type": "read", "room": "host"}));
        assert_eq!(read["rows"][0]["text"], "hi");
        server.stop();
    }

    /// Every dm on the box is the operator's to read and no daemon's to ask for: the seat passes
    /// `dms` through, and the coordinator refuses it for any seat but the person's own.
    #[test]
    fn the_seat_passes_the_operators_reading_of_every_dm() {
        let (server, sock) = serve("alldms");
        let seat = OperatorSeat::new(sock.clone());
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let one = crate::room::link::SessionRoom::connect(
            "s-one",
            &sock,
            "aaaaaaaaaaaa",
            None,
            Arc::clone(&bell),
            None,
        )
        .expect("a session link");
        let two = crate::room::link::SessionRoom::connect(
            "s-two",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a second session link");
        // The addressee has to be a live name the room knows, and this connection is what makes it
        // one: nothing is sent through `two` itself.
        let _ = &two;
        // Two seats talking privately, and neither end is the operator: the daemon's whitelist is
        // what lets the head's `dms` frame through at all. A `say` with a `to` is the dm door.
        one.call("say", &json!({"to": "s-two", "text": "only the two of us"}))
            .expect("the dm lands");
        let all = seat.ask("h1", json!({"type": "dms", "last": 50}));
        assert_eq!(all["type"], "history", "{all}");
        assert!(
            all["rows"]
                .as_array()
                .is_some_and(|r| r.iter().any(|m| m["text"] == "only the two of us")),
            "another pair's dm is in the operator's read: {all}"
        );
        server.stop();
    }

    /// A head's pictures go through the same seat as its words: an upload and a fetch are chat
    /// requests, and a seat that took `say` and refused the blob under it could never send one.
    #[test]
    fn the_seat_passes_blob_requests() {
        let (server, sock) = serve("blobs");
        let seat = OperatorSeat::new(sock);
        // One part, last: the store hashes what it holds and answers the attachment.
        let said = seat.ask(
            "h1",
            json!({"type": "put_blob", "upload": "u1", "name": "a.png", "mime": "image/png",
                   "part": 0, "last": true, "data": "iVBORw0KGgo="}),
        );
        assert_eq!(said["type"], "blob", "{said}");
        let id = said["attachment"]["id"]
            .as_str()
            .expect("an id")
            .to_string();
        assert_eq!(id.len(), 64, "the sha256 hex of the bytes: {said}");
        assert_eq!(said["attachment"]["mime"], "image/png");
        // And it can be fetched back by id, which is what a head draws a picture from.
        let got = seat.ask("h1", json!({"type": "get_blob", "id": id}));
        assert_eq!(got["type"], "blob_part", "{got}");
        assert_eq!(got["data"], "iVBORw0KGgo=", "{got}");
        assert_eq!(got["last"], true, "{got}");
        // And a say names it: the picture travels with the words it was sent with.
        let line = seat.ask(
            "h1",
            json!({"type": "say", "id": "1", "room": "host", "text": "![a](blob:B)",
                   "attachments": [id]}),
        );
        assert_eq!(line["type"], "said", "{line}");
        assert_eq!(line["message"]["attachments"][0]["mime"], "image/png");
        server.stop();
    }

    #[test]
    fn the_seat_takes_chat_and_nothing_else() {
        let (server, sock) = serve("only");
        let seat = OperatorSeat::new(sock);
        for op in [
            json!({"type": "post", "id": "1", "tag": "ram", "body": "x"}),
            json!({"type": "notify", "id": "1", "source": "todo", "text": "x"}),
            json!({"type": "room"}),
            // `release` is a person's; a claim is only ever a session's, so these two words are
            // not admitted together.
            json!({"type": "own", "id": "1", "scope": "crates/room/**"}),
            json!({"type": "claim", "id": "1", "tag": "ram"}),
            json!({"nonsense": true}),
        ] {
            assert!(seat.ask("h1", op.clone())["error"].is_string(), "{op}");
        }
        server.stop();
    }

    #[test]
    fn no_coordinator_is_a_sentence() {
        let seat = OperatorSeat::new(PathBuf::from("/nonexistent/room.sock"));
        let r = seat.ask("h1", json!({"type": "rooms"}));
        assert!(
            r["error"].as_str().unwrap().contains("not reachable"),
            "{r}"
        );
    }

    /// A daemon with no room links answers a record with a sentence: a popup that asks for a
    /// message this daemon cannot read is told so rather than left waiting.
    #[test]
    fn a_record_with_no_reader_installed_is_a_sentence() {
        let seat = OperatorSeat::new(PathBuf::from("/nonexistent/room.sock"));
        let r = seat.ask(
            "h1",
            json!({"type": "record", "session": "s-x", "room": "dm", "seq": 3}),
        );
        assert_eq!(r["seq"], 3, "{r}");
        assert!(r["text"].is_null(), "{r}");
        assert!(
            r["error"].as_str().unwrap().contains("no room to read"),
            "{r}"
        );
    }

    /// One head's ack must not mark messages read for another: the room's one `operator`
    /// cursor moves only as far as the head that has seen the least, and a head that leaves
    /// stops holding it back.
    #[test]
    fn one_heads_ack_does_not_mark_read_for_another() {
        let (server, sock) = serve("cursors");
        let seat = OperatorSeat::new(sock.clone());
        // Somebody else's words, three of them: the operator's own posts are never counted as
        // the operator's unread, so the cursor only shows in what another session said.
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let a1 = crate::room::link::SessionRoom::connect(
            "s-op-a1",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        // Both heads have chatted before anything was said: the operator connection arms at the
        // head of the log, so the notes have to come after it or they were never in any head's
        // inbox to begin with.
        seat.ask("h2", json!({"type": "rooms"}));
        for i in 0..3 {
            let said = a1.call(
                "say",
                &json!({"room": "host", "text": format!("note {i}"), "kind": "announce"}),
            );
            said.expect("the session's word lands");
        }
        // h1 has read to the head of the log.
        seat.ask("h1", json!({"type": "ack", "seq": 3}));

        // h2 has seen nothing, so the shared cursor has not moved: its own rooms answer still
        // counts everything h1 read.
        let seen = seat.ask("h2", json!({"type": "rooms"}));
        let unread = seen["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "host")
            .and_then(|r| r["unread"].as_u64())
            .unwrap_or(0);
        assert_eq!(unread, 3, "h1's ack marked h2's messages read: {seen}");

        // h2 catches up and the shared cursor moves.
        let acked = seat.ask("h2", json!({"type": "ack", "seq": 3}));
        assert_eq!(acked["cursor"], 3, "{acked}");
        let after = seat.ask("h2", json!({"type": "rooms"}));
        let unread = after["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "host")
            .and_then(|r| r["unread"].as_u64())
            .unwrap_or(0);
        assert_eq!(unread, 0, "the shared cursor never moved: {after}");
        server.stop();
    }

    /// A head's `/pin` and `/react` go through this seat as the operator, and the change reaches a
    /// connection that follows marks - head-api's, which is how a TUI-side pin shows in the chat.
    #[test]
    fn a_heads_pin_and_reaction_reach_a_follower_of_marks() {
        let (server, sock) = serve("pins");
        let seat = OperatorSeat::new(sock.clone());
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let writer = crate::room::link::SessionRoom::connect(
            "s-op-pin",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        writer
            .call(
                "say",
                &json!({"room": "host", "text": "the gate is green", "kind": "announce"}),
            )
            .expect("the session's word lands");
        let seq =
            seat.ask("h1", json!({"type": "read", "room": "host", "since": 0}))["rows"][0]["seq"]
                .as_u64()
                .expect("the line");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let follower = Client::connect_marked(
            &sock,
            Speaker::top_level(OPERATOR),
            letibot_room::host_key(),
            Seat::Operator,
            Arc::new(|_: &letibot_room::Event| {}),
            Arc::new(move |room, seq, marks| {
                let _ = tx
                    .lock()
                    .unwrap()
                    .send((room.to_string(), seq, marks.clone()));
            }),
        )
        .expect("a follower of marks");

        let pinned = seat.ask("h1", json!({"type": "pin", "room": "host", "seq": seq}));
        assert_eq!(pinned["type"], "marked", "{pinned}");
        let (room, at, marks) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the pin is pushed");
        assert_eq!((room.as_str(), at), ("host", seq));
        assert_eq!(marks.pinned.expect("pinned").by, OPERATOR);
        let reacted = seat.ask(
            "h1",
            json!({"type": "react", "room": "host", "seq": seq, "word": "+1"}),
        );
        assert_eq!(
            reacted["marks"]["reactions"]["+1"][0], OPERATOR,
            "{reacted}"
        );
        let (_, _, marks) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the reaction is pushed");
        assert_eq!(marks.reactions["+1"].len(), 1);
        drop(follower);
        server.stop();
    }

    /// A pin made through this seat reaches every head that chats, and so does a mark made by a
    /// session: the room skips the maker's connection, which is every head's one connection.
    #[test]
    fn a_moved_mark_reaches_every_head_that_chats() {
        let (server, sock, seat, marks) = seated_marks("marks-fan", &["h1", "h2"]);
        let bell: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_: &str| {});
        let writer = crate::room::link::SessionRoom::connect(
            "s-op-fan",
            &sock,
            "aaaaaaaaaaaa",
            None,
            bell,
            None,
        )
        .expect("a session link");
        writer
            .call(
                "say",
                &json!({"room": "host", "text": "the gate is green", "kind": "announce"}),
            )
            .expect("the session's word lands");
        let seq =
            seat.ask("h1", json!({"type": "read", "room": "host", "since": 0}))["rows"][0]["seq"]
                .as_u64()
                .expect("the line");
        let pinned = seat.ask("h1", json!({"type": "pin", "room": "host", "seq": seq}));
        assert_eq!(pinned["type"], "marked", "{pinned}");
        let heard = marks.lock().unwrap().clone();
        for head in ["h1", "h2"] {
            assert!(
                heard.iter().any(|(h, room, at, m)| h == head
                    && room == "host"
                    && *at == seq
                    && !m["pinned"].is_null()),
                "{head} did not hear the pin: {heard:?}"
            );
        }
        // A reaction another connection makes comes back up the seat's own mark hook and out to
        // the heads, which is the half the room's own push carries. A second operator connection is
        // the other end of that push: only the connection that made the mark is skipped.
        marks.lock().unwrap().clear();
        let other = Client::connect_as(
            &sock,
            Speaker::top_level(OPERATOR),
            letibot_room::host_key(),
            Seat::Operator,
            Arc::new(|_: &letibot_room::Event| {}),
        )
        .expect("a second connection");
        other
            .request(&Request::React {
                room: "host".into(),
                seq,
                word: "+1".into(),
                on: true,
            })
            .expect("the reaction lands");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let heard = marks.lock().unwrap().clone();
            if heard
                .iter()
                .any(|(_, _, at, m)| *at == seq && !m["reactions"].is_null())
            {
                drop(other);
                server.stop();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "the other connection's reaction never reached a head: {:?}",
            marks.lock().unwrap()
        );
    }

    /// The seat's reading cursors and a room's marks share one word `marks`: with no room it is the
    /// seat's cursor map, and with a room it is the room's own pins and reactions.
    #[test]
    fn the_seats_cursors_and_a_rooms_marks_are_two_reads() {
        let (server, sock) = serve("two-reads");
        let seat = OperatorSeat::new(sock.clone());
        seat.ask("h1", json!({"type": "mark", "key": "host", "seq": 9}));
        let cursors = seat.ask("h1", json!({"type": "marks"}));
        assert_eq!(cursors["marks"]["host"], 9, "{cursors}");
        assert!(cursors.get("rows").is_none(), "{cursors}");
        let marks = seat.ask("h1", json!({"type": "marks", "room": "host"}));
        assert_eq!(marks["type"], "marks", "{marks}");
        assert_eq!(marks["room"], "host", "{marks}");
        assert_eq!(marks["rows"], json!([]), "{marks}");
        server.stop();
    }

    /// What one head read stays read for the next head of the same daemon.
    #[test]
    fn a_mark_outlives_the_head_that_set_it() {
        let (server, sock) = serve("marks");
        let seat = OperatorSeat::new(sock);
        seat.ask("h1", json!({"type": "mark", "key": "host", "seq": 9}));
        seat.ask("h1", json!({"type": "mark", "key": "host", "seq": 4}));
        seat.head_gone("h1");
        let marks = seat.ask("h2", json!({"type": "marks"}));
        assert_eq!(marks["marks"]["host"], 9, "{marks}");
        server.stop();
    }
}
