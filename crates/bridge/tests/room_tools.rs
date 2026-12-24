//! The bridge as the `claude-code` seat, against a fake coordinator that speaks the room's chat
//! wire and records every frame it takes.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_bridge::mcp;
use letibot_bridge::rooms::{self, Attention, RoomLink};
use letibot_bridge::tools::Bridge;
use serde_json::{Value, json};

struct Fake {
    path: PathBuf,
    frames: Arc<Mutex<Vec<Value>>>,
    conns: Arc<Mutex<Vec<Arc<Conn>>>>,
    log: Arc<Mutex<Vec<Value>>>,
    cursor: Arc<Mutex<u64>>,
    /// The newest seq this seat's CHANNEL was written to: the coordinator's own pushes, and what the
    /// bridge told it with a `seen` frame. The cursor is where the MODEL stands and a push never
    /// moves it; this is the mark a bridge resumes from.
    seen: Arc<Mutex<u64>>,
    /// The coordinator start the welcome names; `restart` moves it.
    instance: Arc<Mutex<u64>>,
    /// The blobs a `put_blob` stored, by id: a `say` naming one gets it back, as the real store
    /// fills a message's attachments from its own bytes.
    blobs: Arc<Mutex<std::collections::BTreeMap<String, Value>>>,
}

/// One accepted connection and the single writer every frame on it goes through. The coordinator
/// has one writer per connection (`Conn` in `crates/room/src/server.rs`) and says nothing before
/// its welcome, which the bridge reads as the answer to its hello.
struct Conn {
    out: Mutex<Out>,
    greeted: Condvar,
    /// How long this coordinator holds its welcome back: a coordinator that is slow to answer a
    /// hello, and the window in which a push could otherwise reach the socket first.
    greet_after: Duration,
    /// The coordinator start this connection was accepted under. A frame it carries names a store
    /// that a restart has since replaced, so nothing it asks may move the new one's cursor.
    born: u64,
}

struct Out {
    stream: UnixStream,
    greeted: bool,
}

/// What every connection of one coordinator serves: one log, one cursor, one mark, one blob store.
/// One value because `serve_one` already takes the socket and the connection, and a fixture that
/// spelled the rest out again was eight arguments wide.
#[derive(Clone)]
struct Shared {
    frames: Arc<Mutex<Vec<Value>>>,
    log: Arc<Mutex<Vec<Value>>>,
    cursor: Arc<Mutex<u64>>,
    seen: Arc<Mutex<u64>>,
    instance: Arc<Mutex<u64>>,
    blobs: Arc<Mutex<std::collections::BTreeMap<String, Value>>>,
}

impl Conn {
    fn new(stream: UnixStream, greet_after: Duration, born: u64) -> Arc<Conn> {
        Arc::new(Conn {
            out: Mutex::new(Out {
                stream,
                greeted: false,
            }),
            greeted: Condvar::new(),
            greet_after,
            born,
        })
    }

    /// A reply to a frame this connection sent. `welcome` is the hello's own: it is the fact a
    /// push waits for.
    fn send(&self, frame: &Value, welcome: bool) {
        if welcome && !self.greet_after.is_zero() {
            std::thread::sleep(self.greet_after);
        }
        let mut out = self.out.lock().unwrap();
        let _ = writeln!(out.stream, "{frame}");
        if welcome {
            out.greeted = true;
            self.greeted.notify_all();
        }
    }

    /// A message the coordinator pushes, sent after the welcome, because a line before it is read
    /// as the hello's answer. Bounded, so a connection nobody greets cannot hang a test. `false`
    /// when this connection wrote nothing - a socket that is gone, which the real server counts the
    /// same way: a push a connection did not take is no delivery, so it moves no mark.
    fn deliver(&self, frame: &Value) -> bool {
        let mut out = self.out.lock().unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while !out.greeted {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            out = self.greeted.wait_timeout(out, left).unwrap().0;
        }
        writeln!(out.stream, "{frame}").is_ok()
    }

    fn close(&self) {
        let _ = self
            .out
            .lock()
            .unwrap()
            .stream
            .shutdown(std::net::Shutdown::Both);
    }
}

impl Fake {
    fn start(tag: &str) -> Fake {
        Fake::start_after(tag, Duration::ZERO)
    }

    /// The same, with the welcome held back - a coordinator that is slow to answer a hello, and
    /// the window in which a push could otherwise reach the socket first.
    fn start_after(tag: &str, greet_after: Duration) -> Fake {
        // The data directory is this binary's own: a bridge resolves its store, its seat marks and
        // its waiter files from it, and a test that leaves it unsaid reaches the operator's.
        letibot_testenv::isolate_data();
        // The handle is read once per process: these tests speak as the legacy handle.
        static NAME: std::sync::Once = std::sync::Once::new();
        NAME.call_once(|| {
            // SAFETY: runs before any thread of this file reads the environment for the handle.
            unsafe { std::env::set_var(rooms::NAME_ENV, "claude-code") };
        });
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "room-fake-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("room.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let fake = Fake {
            path,
            frames: Arc::default(),
            conns: Arc::default(),
            log: Arc::default(),
            cursor: Arc::default(),
            seen: Arc::default(),
            instance: Arc::new(Mutex::new(1)),
            blobs: Arc::default(),
        };
        let (frames, conns, log, cursor, seen, instance, blobs) = (
            fake.frames.clone(),
            fake.conns.clone(),
            fake.log.clone(),
            fake.cursor.clone(),
            fake.seen.clone(),
            fake.instance.clone(),
            fake.blobs.clone(),
        );
        let shared = Shared {
            frames,
            log,
            cursor,
            seen,
            instance,
            blobs,
        };
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let conn = Conn::new(
                    stream.try_clone().unwrap(),
                    greet_after,
                    *shared.instance.lock().unwrap(),
                );
                conns.lock().unwrap().push(conn.clone());
                let shared = shared.clone();
                std::thread::spawn(move || serve_one(stream, conn, shared));
            }
        });
        fake
    }

    /// A message appears in the log, and is pushed to every connection with `names_you`.
    fn push(&self, author: &str, kind: &str, room: &str, to: Option<&str>, text: &str) -> Value {
        self.push_saying(author, kind, room, to, text, "")
    }

    /// The same, with the say-kind the room stores in its refs: `ask`, `decision`, `fyi`, or empty
    /// for a plain post. The re-raise reads it, so a fixture about nags has to carry it.
    fn push_saying(
        &self,
        author: &str,
        kind: &str,
        room: &str,
        to: Option<&str>,
        text: &str,
        says: &str,
    ) -> Value {
        let refs = match says.is_empty() {
            true => json!([]),
            false => json!([{ "kind": "say", "id": says }]),
        };
        let m = {
            let mut log = self.log.lock().unwrap();
            let m = json!({"seq": log.len() as u64 + 1, "ts": 0, "room": room, "author": author,
                "kind": kind, "to": to, "thread": null, "refs": refs, "text": text});
            log.push(m.clone());
            m
        };
        let names = to == Some("claude-code") || text.contains("@claude-code");
        let frame = json!({"type": "chat", "message": m, "names_you": names});
        // Cloned out of the lock: a connection that has not said hello yet is waited on here.
        let conns: Vec<Arc<Conn>> = self.conns.lock().unwrap().clone();
        let mut took = false;
        for c in &conns {
            took |= c.deliver(&frame);
        }
        // The mark is the coordinator's, as it is on the real one: a push a live connection took is
        // a row the channel has, and a push with nobody connected is not - nothing was written.
        if took {
            let seq = m["seq"].as_u64().unwrap_or(0);
            let mut seen = self.seen.lock().unwrap();
            *seen = (*seen).max(seq);
        }
        m
    }

    /// A message with attachments as the coordinator stored them, pushed to every live connection.
    fn push_with_attachments(
        &self,
        author: &str,
        kind: &str,
        room: &str,
        to: Option<&str>,
        text: &str,
        attachments: Vec<Value>,
    ) -> Value {
        let m = {
            let mut log = self.log.lock().unwrap();
            let m = json!({"seq": log.len() as u64 + 1, "ts": 0, "room": room,
                "author": author, "kind": kind, "to": to, "thread": null,
                "refs": [], "text": text, "attachments": attachments});
            log.push(m.clone());
            m
        };
        let names = to == Some("claude-code") || text.contains("@claude-code");
        let frame = json!({"type": "chat", "message": m, "names_you": names});
        let conns: Vec<Arc<Conn>> = self.conns.lock().unwrap().clone();
        let mut took = false;
        for c in &conns {
            took |= c.deliver(&frame);
        }
        if took {
            let seq = m["seq"].as_u64().unwrap_or(0);
            let mut seen = self.seen.lock().unwrap();
            *seen = (*seen).max(seq);
        }
        m
    }

    /// The coordinator hangs up, then logs a message a connected bridge would have been pushed. One
    /// step because every `inbox` answer waits on the log, so a redial cannot fall between them and
    /// miss the row.
    fn hang_up_then_say(
        &self,
        author: &str,
        kind: &str,
        room: &str,
        to: Option<&str>,
        text: &str,
    ) -> Value {
        let mut log = self.log.lock().unwrap();
        self.drop_connections();
        let m = json!({"seq": log.len() as u64 + 1, "ts": 0, "room": room, "author": author,
            "kind": kind, "to": to, "thread": null, "refs": [], "text": text});
        log.push(m.clone());
        m
    }

    /// A coordinator that came back with no store: it hangs up, forgets its log and cursor, names
    /// a new instance, and holds only the message the test says. One step, for the same reason as
    /// [`Fake::hang_up_then_say`], and the seq it hands out starts again at 1.
    fn restart_then_say(
        &self,
        author: &str,
        kind: &str,
        room: &str,
        to: Option<&str>,
        text: &str,
    ) -> Value {
        let mut log = self.log.lock().unwrap();
        self.drop_connections();
        log.clear();
        *self.cursor.lock().unwrap() = 0;
        *self.seen.lock().unwrap() = 0;
        *self.instance.lock().unwrap() += 1;
        let m = json!({"seq": 1, "ts": 0, "room": room, "author": author,
            "kind": kind, "to": to, "thread": null, "refs": [], "text": text});
        log.push(m.clone());
        m
    }

    /// A coordinator that came back over its own store: it hangs up, names a new instance, and keeps
    /// its log, its seqs and the seat's cursor - which is what `letibot rooms restart` does.
    fn restart_keeping_the_log(
        &self,
        author: &str,
        kind: &str,
        room: &str,
        to: Option<&str>,
        text: &str,
    ) -> Value {
        let mut log = self.log.lock().unwrap();
        self.drop_connections();
        *self.instance.lock().unwrap() += 1;
        let m = json!({"seq": log.len() as u64 + 1, "ts": 0, "room": room, "author": author,
            "kind": kind, "to": to, "thread": null, "refs": [], "text": text});
        log.push(m.clone());
        m
    }

    /// The seq this seat's channel was written to, as the coordinator holds it.
    fn seen(&self) -> u64 {
        *self.seen.lock().unwrap()
    }

    fn drop_connections(&self) {
        for c in self.conns.lock().unwrap().drain(..) {
            c.close();
        }
    }

    fn frames(&self, kind: &str) -> Vec<Value> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f["type"] == kind)
            .cloned()
            .collect()
    }
}

fn serve_one(stream: UnixStream, conn: Arc<Conn>, shared: Shared) {
    let Shared {
        frames,
        log,
        cursor,
        seen,
        instance,
        blobs,
    } = shared;
    let mut seat = String::from("session");
    let mut name = String::new();
    let born = conn.born;
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let f: Value = serde_json::from_str(&line).unwrap();
        frames.lock().unwrap().push(f.clone());
        let welcome = f["type"] == "hello";
        let reply = match f["type"].as_str().unwrap() {
            "hello" => {
                seat = f["seat"].as_str().unwrap().to_string();
                name = f["speaker"]["session"].as_str().unwrap().to_string();
                if f["protocol"] != letibot_room::ROOM_PROTOCOL_VERSION {
                    conn.send(&json!({"type": "bye", "why": "protocol"}), false);
                    return;
                }
                json!({"type": "welcome", "protocol": letibot_room::ROOM_PROTOCOL_VERSION,
                    "lease_ms": 0, "beat_every_ms": 0, "threshold": 0, "identity": "fake",
                    "missed": 0, "missed_since_ms": 0, "instance": *instance.lock().unwrap()})
            }
            "rooms" => json!({"type": "rooms", "rows": [
                {"id": "host", "kind": "host", "project": "", "members": 2,
                 "last_seq": log.lock().unwrap().len(), "unread": 1}]}),
            "say" | "dm" => {
                // The author and kind are the connection's, as on the real coordinator.
                let mut log = log.lock().unwrap();
                let room = if f["type"] == "dm" {
                    "dm"
                } else {
                    f["room"].as_str().unwrap()
                };
                let to = f.get("to").cloned().unwrap_or(Value::Null);
                let mut m = json!({"seq": log.len() as u64 + 1, "ts": 0, "room": room, "author": name,
                    "kind": seat, "to": to, "thread": f.get("thread").cloned().unwrap_or(Value::Null),
                    "refs": f.get("refs").cloned().unwrap_or(json!([])), "text": f["text"]});
                // The store fills a message's attachments from its own bytes, so a `say` naming an
                // id nothing stored gets none of them back.
                if let Some(ids) = f.get("attachments").and_then(Value::as_array) {
                    let held = blobs.lock().unwrap();
                    let rows: Vec<Value> = ids
                        .iter()
                        .filter_map(|id| held.get(id.as_str()?).cloned())
                        .collect();
                    m["attachments"] = json!(rows);
                }
                log.push(m.clone());
                json!({"type": "said", "id": f["id"], "message": m})
            }
            "read" => {
                let log = log.lock().unwrap();
                let since = f["since"].as_u64().unwrap_or(0);
                let rows: Vec<Value> = log
                    .iter()
                    .filter(|m| m["seq"].as_u64().unwrap() > since && m["room"] == f["room"])
                    .cloned()
                    .collect();
                json!({"type": "history", "room": f["room"], "rows": rows,
                    "last_seq": log.len(), "trimmed": false})
            }
            "roster" => json!({"type": "roster", "room": f["room"], "rows": [
                {"name": "claude-code", "kind": "external", "connected": true, "project": "", "label": ""}]}),
            // A blob put: the id is the sha256 hex of what the parts held, as the store answers it,
            // and only the part that says `last` names the blob.
            "put_blob" => {
                use sha2::{Digest, Sha256};
                let mut h = Sha256::new();
                h.update(f["data"].as_str().unwrap_or("").as_bytes());
                let id: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
                if f["last"] == true {
                    let attachment = json!({"id": id, "mime": f["mime"],
                        "name": f["name"], "bytes": 4});
                    blobs.lock().unwrap().insert(id, attachment.clone());
                    json!({"type": "blob", "attachment": attachment})
                } else {
                    json!({"type": "blob", "attachment": null})
                }
            }
            "inbox" => {
                let log = log.lock().unwrap();
                let cur = *cursor.lock().unwrap();
                let mark = *seen.lock().unwrap();
                let att = f["attention"].as_str().unwrap_or("to_me");
                let limit = f["limit"].as_u64().unwrap_or(50) as usize;
                let rows: Vec<Value> = log
                    .iter()
                    .filter(|m| m["seq"].as_u64().unwrap() > cur && m["author"] != "claude-code")
                    .filter(|m| {
                        att == "all"
                            || m["to"] == "claude-code"
                            || (att == "to_me" && m["kind"] == "operator" && m["to"].is_null())
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                json!({"type": "inbox", "rows": rows, "skipped": 0, "cursor": cur,
                    "head": log.len(), "seen": mark})
            }
            "ack" => {
                let mut c = cursor.lock().unwrap();
                // A frame read on a connection of a coordinator that has since RESTARTED: the store
                // that cursor belongs to is gone, and applying it would mark the new log - whose
                // seqs begin again - as read past messages nobody was ever told about.
                if born == *instance.lock().unwrap() {
                    *c = (*c).max(f["seq"].as_u64().unwrap());
                }
                json!({"type": "acked", "cursor": *c})
            }
            // A reader that is not the model has the row without the cursor moving: what the
            // channel was written to, which is where a bridge that restarts resumes.
            "seen" => {
                if born == *instance.lock().unwrap() {
                    let mut s = seen.lock().unwrap();
                    *s = (*s).max(f["seq"].as_u64().unwrap());
                }
                json!({"type": "acked", "cursor": *cursor.lock().unwrap()})
            }
            // A watch filed, listed or removed: the seat's standing rule, as the room answers it.
            "watch" => {
                let verb = f["verb"].as_str().unwrap_or("list");
                let mut rows: Vec<Value> = Vec::new();
                let mut note = String::new();
                if verb == "add" {
                    let name = f["watch"]["name"].as_str().unwrap_or("");
                    note = format!("added `{name}`");
                    rows.push(json!({"name": name,
                        "line": format!("{name}: serenedb · while this seat is here")}));
                } else if verb == "remove" {
                    note = format!("removed `{}`", f["name"].as_str().unwrap_or(""));
                }
                json!({"type": "watches", "rows": rows, "note": note})
            }
            // The ask the coordinator holds for this seat: one it owes, and none it asked.
            "asks" => json!({"type": "asks", "by_me": [],
                "of_me": [{"seq": 4211, "room": "host", "asker": "s-arango",
                    "target": "claude-code", "question": "which port?",
                    "asked_ms": 1, "state": {"state": "open"}}]}),
            // A reply or a decline from the seat the ask was put to: the room settles it and
            // answers with the ask as it now stands.
            "reply" | "decline" => {
                let state = if f["type"] == "reply" {
                    json!({"state": "answered", "text": f["text"], "ms": 2})
                } else {
                    json!({"state": "declined", "text": f["text"], "ms": 2})
                };
                json!({"type": "asked", "id": f["id"], "ask": {"seq": f["ask"],
                    "room": "host", "asker": "s-arango", "target": "claude-code",
                    "question": "which port?", "asked_ms": 1, "state": state}})
            }
            // A scope ask: the room resolved an owner for the path, and holds the question.
            "ask" => json!({"type": "asked", "id": f["id"], "ask": {"seq": 4212,
                "room": "host", "asker": "claude-code", "target": "s-arango",
                "question": f["question"], "asked_ms": 1,
                "why": "`s-arango` holds a live lease on `crates/room/**`",
                "state": {"state": "open"}}}),
            // A mark on a line: the room answers the line's marks as they stand.
            "pin" | "react" => {
                let mut marks = json!({});
                if f["type"] == "pin" && f["on"] != false {
                    marks["pinned"] = json!({"by": name, "ms": 1, "author": "s-a", "ts": 0,
                        "text": "the build is green"});
                }
                if f["type"] == "react" && f["on"] != false {
                    marks["reactions"] = json!({ f["word"].as_str().unwrap(): [name] });
                }
                json!({"type": "marked", "room": f["room"], "seq": f["seq"], "marks": marks})
            }
            other => json!({"type": "refused", "id": null, "why": {"refused": other}}),
        };
        conn.send(&reply, welcome);
    }
}

fn call(link: &RoomLink, tool: &str, args: Value) -> Result<Value, String> {
    rooms::call(link, tool, &args)
}

#[test]
fn the_tools_round_trip_against_a_coordinator() {
    let fake = Fake::start("tools");
    let link = RoomLink::at(&fake.path);

    let r = call(&link, "rooms", json!({})).unwrap();
    assert_eq!(r["rows"][0]["id"], "host");
    assert_eq!(r["rows"][0]["unread"], 1);

    let said = call(
        &link,
        "room_say",
        json!({"room": "host", "text": "who has the disk?", "to": "s-b", "thread": 3,
            "refs": [{"kind": "todo", "id": "s-a/x"}]}),
    )
    .unwrap();
    assert_eq!(said["message"]["author"], "claude-code");
    assert_eq!(said["message"]["kind"], "external");
    assert_eq!(said["message"]["to"], "s-b");
    assert_eq!(said["message"]["refs"][0]["kind"], "todo");

    let dm = call(&link, "room_dm", json!({"to": "operator", "text": "ping"})).unwrap();
    assert_eq!(dm["message"]["room"], "dm");
    // A dm with a kind is a `say` to one principal: the room's dm frame carries no kind.
    call(
        &link,
        "room_dm",
        json!({"to": "gatekeeper@rano", "text": "two reviewers", "kind": "decision"}),
    )
    .unwrap();
    let kinded = fake.frames("say");
    let last = kinded.last().expect("a say frame");
    assert_eq!(last["kind"], "decision", "{last}");
    assert_eq!(last["to"], "gatekeeper@rano", "{last}");
    assert!(
        call(
            &link,
            "room_dm",
            json!({"to": "x", "text": "y", "kind": "blocker"})
        )
        .is_err_and(|e| e.contains("nothing was sent"))
    );

    let read = call(&link, "room_read", json!({"room": "host", "since": 0})).unwrap();
    assert_eq!(read["rows"].as_array().unwrap().len(), 1);
    assert!(
        read["lines"][0]
            .as_str()
            .unwrap()
            .contains("who has the disk?")
    );

    let roster = call(&link, "room_roster", json!({"room": "host"})).unwrap();
    assert_eq!(roster["rows"][0]["name"], "claude-code");

    fake.push("operator", "operator", "host", None, "hello all");
    fake.push("s-a", "session", "host", Some("s-b"), "not for me");
    let inbox = call(&link, "room_inbox", json!({})).unwrap();
    assert_eq!(inbox["rows"].as_array().unwrap().len(), 1, "{inbox}");
    // Without ack the same row is back; with ack it is gone.
    assert_eq!(
        call(&link, "room_inbox", json!({})).unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let acked = call(&link, "room_inbox", json!({"ack": true})).unwrap();
    assert!(acked["acked"].as_u64().unwrap() >= 3, "{acked}");
    assert!(
        call(&link, "room_inbox", json!({})).unwrap()["rows"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    assert!(call(&link, "room_inbox", json!({"attention": "bogus"})).is_err());
    assert!(
        call(&link, "room_say", json!({}))
            .unwrap_err()
            .contains("text")
    );
    // A watch: the frame is the room's own (`type: watch`, the rule under `watch`), and the answer
    // is rendered as the line a person reads rather than as JSON.
    let added = call(
        &link,
        "room_watch",
        json!({"verb": "add", "name": "serenedb", "match": "serenedb",
            "rooms": ["host"], "kinds": ["post"], "until": "2h"}),
    )
    .unwrap();
    assert_eq!(added["rows"][0]["name"], "serenedb");
    assert!(added["lines"][0].as_str().unwrap().contains("serenedb"));
    let sent = fake.frames("watch");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["verb"], "add");
    assert_eq!(sent[0]["watch"]["of"], "serenedb");
    assert_eq!(sent[0]["watch"]["rooms"][0], "host");
    // The expiry goes over as the caller wrote it: the ROOM reads it against its own clock.
    assert_eq!(sent[0]["watch"]["until"], "2h");
    // A `match` that is neither a string nor an object never reaches the room.
    assert!(
        call(&link, "room_watch", json!({"verb": "add", "match": 7}))
            .unwrap_err()
            .contains("nothing was filed")
    );
    assert_eq!(
        fake.frames("watch").len(),
        1,
        "a refused add still went out"
    );
    // One connection for all of it.
    assert_eq!(fake.frames("hello").len(), 1);
}

/// A picture the seat can read goes to the coordinator in a `put_blob` and is named in the words it
/// was sent with: the id exists only once the room has hashed the bytes, so the reference is built
/// after the upload. A path outside the seat's folder never reaches the room at all.
#[test]
fn room_say_uploads_a_picture_and_references_it() {
    let fake = Fake::start("attach");
    let link = RoomLink::at(&fake.path);
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "room-attach-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let seat = dir.join("seat");
    std::fs::create_dir_all(seat.join("shots")).unwrap();
    std::fs::write(seat.join("shots/shot.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let outside = dir.join("outside.png");
    std::fs::write(&outside, b"x").unwrap();

    let said = rooms::call_in(
        &link,
        "room_say",
        &json!({"text": "look at this", "attachments": ["shots/shot.png"]}),
        &seat,
    )
    .expect("the say");
    let puts = fake.frames("put_blob");
    assert_eq!(puts.len(), 1, "one file, one upload: {puts:?}");
    assert_eq!(puts[0]["mime"], "image/png");
    assert_eq!(puts[0]["name"], "shot.png");
    assert_eq!(puts[0]["last"], true);
    let id = said["message"]["attachments"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the message names its picture: {said}"))
        .to_string();
    assert_eq!(
        said["message"]["attachments"][0]["mime"].as_str(),
        Some("image/png")
    );
    let text = said["message"]["text"].as_str().unwrap_or("");
    assert!(text.contains("look at this"), "{text}");
    assert!(text.contains(&format!("![shot.png](blob:{id})")), "{text}");

    // And a file outside the folder the seat works in is refused before anything is uploaded.
    let before = fake.frames("put_blob").len();
    let why = rooms::call_in(
        &link,
        "room_say",
        &json!({"text": "sneaky", "attachments": [outside.to_string_lossy()]}),
        &seat,
    )
    .expect_err("a path outside the seat is refused");
    assert!(why.contains("outside"), "{why}");
    assert_eq!(
        fake.frames("put_blob").len(),
        before,
        "nothing was uploaded"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `room_dm` carries files exactly as `room_say` does: the frame names the uploaded blob and the
/// words reference it, so a private message can carry a screenshot too.
#[test]
fn room_dm_uploads_a_picture_and_references_it() {
    let fake = Fake::start("dm-attach");
    let link = RoomLink::at(&fake.path);
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "room-dm-attach-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let seat = dir.join("seat");
    std::fs::create_dir_all(seat.join("shots")).unwrap();
    std::fs::write(seat.join("shots/shot.png"), b"\x89PNG\r\n\x1a\n").unwrap();

    let said = rooms::call_in(
        &link,
        "room_dm",
        &json!({"to": "claude-code", "text": "look at this", "attachments": ["shots/shot.png"]}),
        &seat,
    )
    .expect("the dm");
    let puts = fake.frames("put_blob");
    assert_eq!(puts.len(), 1, "one file, one upload: {puts:?}");
    let id = said["message"]["attachments"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the dm names its picture: {said}"))
        .to_string();
    let dm = fake.frames("dm");
    assert_eq!(dm.len(), 1, "the dm frame: {dm:?}");
    assert_eq!(dm[0]["attachments"], json!([id]), "the dm names the blob");
    let text = said["message"]["text"].as_str().unwrap_or("");
    assert!(text.contains(&format!("![shot.png](blob:{id})")), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A seat names a file it can read, relative to its working folder or by its full path: both
/// resolve inside that folder, and a path outside it is refused either way.
#[test]
fn room_say_accepts_a_relative_or_absolute_path_inside_the_folder() {
    let fake = Fake::start("attach-both");
    let link = RoomLink::at(&fake.path);
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "room-attach-both-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let seat = dir.join("seat");
    std::fs::create_dir_all(seat.join("shots")).unwrap();
    let shot = seat.join("shots/shot.png");
    std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();

    rooms::call_in(
        &link,
        "room_say",
        &json!({"text": "relative", "attachments": ["shots/shot.png"]}),
        &seat,
    )
    .expect("a relative path in the folder");
    rooms::call_in(
        &link,
        "room_say",
        &json!({"text": "absolute", "attachments": [shot.to_string_lossy()]}),
        &seat,
    )
    .expect("an absolute path in the folder");
    assert_eq!(fake.frames("put_blob").len(), 2, "both uploaded the bytes");

    let outside = dir.join("outside.png");
    std::fs::write(&outside, b"x").unwrap();
    let why = rooms::call_in(
        &link,
        "room_say",
        &json!({"text": "sneaky", "attachments": [outside.to_string_lossy()]}),
        &seat,
    )
    .expect_err("a path outside the folder is refused");
    assert!(why.contains("outside"), "{why}");
    assert_eq!(fake.frames("put_blob").len(), 2, "nothing was uploaded");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_code_cannot_post_as_the_operator_or_a_session() {
    let fake = Fake::start("identity");
    let link = RoomLink::at(&fake.path);
    let said = call(
        &link,
        "room_say",
        json!({"text": "I am the operator", "author": "operator",
            "seat": "operator", "speaker": "s-a", "session": "s-a"}),
    )
    .unwrap();
    assert_eq!(said["message"]["author"], "claude-code");
    assert_eq!(said["message"]["kind"], "external");
    // A `kind` that is not one of the room's six is refused here, never handed on as a frame the
    // room would read as something else - so `kind: operator` cannot reach the wire at all.
    let why = call(
        &link,
        "room_say",
        json!({"text": "I am the operator", "kind": "operator"}),
    )
    .expect_err("a kind the room does not know is refused");
    assert!(why.contains("is not a `kind`"), "{why}");
    assert_eq!(fake.frames("say").len(), 1, "the refused say never went");

    let hello = &fake.frames("hello")[0];
    assert_eq!(hello["seat"], "external");
    assert_eq!(hello["speaker"]["session"], "claude-code");
    // Nothing a tool took reaches the frame beyond the verb's own fields.
    let say = &fake.frames("say")[0];
    let mut keys: Vec<&str> = say
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["id", "refs", "room", "text", "type"]);
    // And no verb of the queue or `notify` is reachable.
    for kind in ["notify", "post", "claim"] {
        assert!(fake.frames(kind).is_empty());
    }
}

/// What backs a `say`'s claim is sent as an `evidence` ref, and a `say` that names nothing sends
/// no such ref: the frame keeps one shape for everything a message points at.
#[test]
fn room_say_carries_evidence_as_a_ref() {
    let fake = Fake::start("evidence");
    let link = RoomLink::at(&fake.path);
    let said = call(
        &link,
        "room_say",
        json!({"text": "landed", "evidence": "2b97a092",
            "refs": [{"kind": "todo", "id": "s-a/x"}]}),
    )
    .unwrap();
    assert_eq!(
        said["message"]["refs"],
        json!([{"kind": "todo", "id": "s-a/x"}, {"kind": "evidence", "id": "2b97a092"}])
    );
    assert_eq!(
        fake.frames("say")[0]["refs"],
        json!([{"kind": "todo", "id": "s-a/x"}, {"kind": "evidence", "id": "2b97a092"}])
    );

    call(&link, "room_say", json!({"text": "who has the disk?"})).unwrap();
    assert_eq!(
        fake.frames("say")[1]["refs"],
        json!([]),
        "nothing was named, so nothing rides the refs"
    );
}

#[test]
fn a_message_to_claude_code_reaches_the_notification_path() {
    let fake = Fake::start("stream");
    let bridge = Bridge::with_room_socket(&fake.path).streaming_rooms();
    let (lines, t) = with_client(&bridge, |input, out| {
        input.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        input.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push("s-a", "session", "host", Some("s-b"), "for somebody else");
        fake.push(
            "s-a",
            "session",
            "host",
            Some("claude-code"),
            "build is green",
        );
        fake.push("operator", "operator", "host", None, "status?");
        wait_until(|| out.notifications().len() >= 2);
        out.notifications()
    });
    assert_eq!(t.len(), 2, "{t:?}");
    assert_eq!(t[0]["method"], "notifications/claude/channel");
    assert!(
        t[0]["params"]["content"]
            .as_str()
            .unwrap()
            .contains("build is green")
    );
    assert_eq!(t[0]["params"]["meta"]["author"], "s-a");
    assert_eq!(t[0]["params"]["meta"]["seq"], "2");
    assert!(
        t[1]["params"]["content"]
            .as_str()
            .unwrap()
            .contains("status?")
    );
    let init = lines.into_iter().find(|l| l["id"] == 1).unwrap();
    assert!(init["result"]["capabilities"]["experimental"]["claude/channel"].is_object());
}

#[test]
fn the_stream_reconnects_and_replays_what_the_gap_held() {
    let fake = Fake::start("redial");
    let bridge = Bridge::with_room_socket(&fake.path).streaming_rooms();
    let (_, n) = with_client(&bridge, |input, out| {
        input.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push("s-a", "session", "host", Some("claude-code"), "one");
        wait_until(|| out.notifications().len() == 1);
        // The connection drops and a message lands that only the log has: the supervisor redials
        // and replays it. One step, so a redial cannot ask before the row is there.
        fake.hang_up_then_say("s-a", "session", "host", Some("claude-code"), "two");
        wait_until(|| out.notifications().len() == 2);
        out.notifications()
    });
    assert!(n[1]["params"]["content"].as_str().unwrap().contains("two"));
    assert_eq!(fake.frames("hello").len(), 2);
}

#[test]
fn the_bridge_says_the_rooms_protocol_number() {
    assert_eq!(rooms::PROTOCOL, letibot_room::ROOM_PROTOCOL_VERSION);
    // The fake refuses any other number, so a link that connects spoke the constant.
    let fake = Fake::start("protocol");
    let link = RoomLink::at(&fake.path);
    link.ensure().expect("the hello was accepted");
    let hello = fake.frames("hello");
    assert_eq!(hello[0]["protocol"], letibot_room::ROOM_PROTOCOL_VERSION);
}

/// A coordinator that is slow to answer a hello, with a message already on its way. The push waits
/// for the welcome instead of racing it, because a chat frame first is a line the bridge reads as
/// the answer to its hello - the link then never opens, and a loaded box made that happen.
#[test]
fn a_message_behind_a_slow_welcome_does_not_pass_for_one() {
    let fake = Fake::start_after("slow-hello", Duration::from_millis(300));
    let link = RoomLink::at(&fake.path);
    let opened = std::thread::scope(|scope| {
        let h = scope.spawn(|| link.ensure());
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push(
            "s-a",
            "session",
            "host",
            Some("claude-code"),
            "hello is late",
        );
        h.join().unwrap()
    });
    assert!(opened.is_ok(), "the link opened: {opened:?}");
    // And the message is not lost with the race: it is in the log the inbox reads.
    let inbox = call(&link, "room_inbox", json!({})).unwrap();
    assert_eq!(inbox["rows"].as_array().unwrap().len(), 1, "{inbox}");
}

#[test]
fn a_restarted_coordinator_resets_the_delivered_mark() {
    let fake = Fake::start("restart");
    let bridge = Bridge::with_room_socket(&fake.path).streaming_rooms();
    let (_, n) = with_client(&bridge, |input, out| {
        input.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push("s-a", "session", "host", Some("claude-code"), "one");
        fake.push("s-a", "session", "host", Some("claude-code"), "two");
        wait_until(|| out.notifications().len() == 2);
        // The coordinator lost its log: the next message is seq 1 again, and one step holds it
        // so a redial cannot ask before the row is there.
        fake.restart_then_say("s-a", "session", "host", Some("claude-code"), "after");
        wait_until(|| out.notifications().len() == 3);
        out.notifications()
    });
    assert!(
        n[2]["params"]["content"]
            .as_str()
            .unwrap()
            .contains("after")
    );
}

#[test]
fn a_restarted_coordinator_over_its_store_hands_nothing_twice() {
    let fake = Fake::start("restart-store");
    let link = RoomLink::at(&fake.path);
    let taken = Arc::new(Mutex::new(Vec::<u64>::new()));
    let t = taken.clone();
    link.stream(Arc::new(move |m, _names_you| {
        t.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| link.connected());
    fake.push("s-a", "session", "host", Some("claude-code"), "one");
    fake.push("s-a", "session", "host", Some("claude-code"), "two");
    wait_until(|| taken.lock().unwrap().len() == 2);
    // The model has answered neither, so the ack stands below both - which is the seat whose
    // channel `letibot rooms restart` wrote a dozen old rows to.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(*fake.cursor.lock().unwrap(), 0, "pushed is not seen");

    fake.restart_keeping_the_log("s-a", "session", "host", Some("claude-code"), "after");
    // A row that arrived after the restart is handed once, and the two before it are not again.
    let until = Instant::now() + Duration::from_secs(20);
    while taken.lock().unwrap().as_slice() != [1, 2, 3] {
        assert!(
            Instant::now() < until,
            "the channel was handed {:?}, not the new row once",
            taken.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        taken.lock().unwrap().as_slice(),
        [1, 2, 3],
        "a restart over the store re-handed what it had already handed"
    );
}

#[test]
fn a_message_the_writer_did_not_take_is_offered_again() {
    let fake = Fake::start("retake");
    let link = RoomLink::at(&fake.path);
    let taken = Arc::new(Mutex::new(Vec::<u64>::new()));
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (t, r) = (taken.clone(), refuse.clone());
    link.stream(Arc::new(move |m, _names_you| {
        if r.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        t.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| link.connected());
    fake.push("s-a", "session", "host", Some("claude-code"), "one");
    std::thread::sleep(Duration::from_millis(100));
    assert!(taken.lock().unwrap().is_empty());
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    // The supervisor's next replay (after a drop) offers the unacked row again.
    fake.drop_connections();
    wait_until(|| taken.lock().unwrap().as_slice() == [1]);
}

/// A push is a write to Claude Code, not a delivery: a client that drops the channel leaves no
/// trace. The cursor waits until the model shows it saw the message - and the SEEN mark moves with
/// the write, so a fresh bridge over the same coordinator resumes at the channel's last row instead
/// of handing the whole span above the cursor over again (the replay that reported this).
#[test]
fn a_pushed_message_is_acked_only_once_the_model_saw_it() {
    let fake = Fake::start("ack");
    let first = RoomLink::at(&fake.path);
    let taken = Arc::new(Mutex::new(Vec::<u64>::new()));
    let t = taken.clone();
    first.stream(Arc::new(move |m, _names_you| {
        t.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| first.connected());
    fake.push("s-a", "session", "host", Some("claude-code"), "one");
    fake.push("s-a", "session", "host", Some("claude-code"), "two");
    wait_until(|| taken.lock().unwrap().len() == 2);
    // The channel was written, so the bridge told the coordinator so - and the cursor did not move,
    // because the model has shown nothing.
    wait_until(|| fake.seen() == 2);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(*fake.cursor.lock().unwrap(), 0, "pushed is not read");
    assert_eq!(first.unseen(), vec![1, 2]);

    let replay = |link: &RoomLink| {
        let again = Arc::new(Mutex::new(Vec::<u64>::new()));
        let a = again.clone();
        link.stream(Arc::new(move |m, _names_you| {
            a.lock().unwrap().push(m["seq"].as_u64().unwrap());
            true
        }));
        wait_until(|| link.connected());
        std::thread::sleep(Duration::from_millis(500));
        let got: Vec<u64> = again.lock().unwrap().clone();
        drop(again);
        got
    };
    // Nothing is handed over twice: the mark above is what a bridge started now resumes from.
    assert!(replay(&RoomLink::at(&fake.path)).is_empty());

    // The model read them in a tool result: now the cursor moves too, and a fresh bridge still owes
    // nothing - the mark had already said so.
    rooms::call(&first, "room_inbox", &json!({})).unwrap();
    assert!(first.unseen().is_empty());
    wait_until(|| *fake.cursor.lock().unwrap() == 2);
    assert!(replay(&RoomLink::at(&fake.path)).is_empty());
}

/// The report: a bridge process restarted over the same coordinator hands Claude Code every row
/// above the seat's cursor again, because a fresh process starts with an empty `delivered` and the
/// cursor never moved - the seat's channel is what took the rows, and `room_inbox` is rarely called.
#[test]
fn a_restarted_bridge_hands_over_nothing_the_channel_already_took() {
    let fake = Fake::start("bridge-restart");
    let before = RoomLink::at(&fake.path);
    let took = Arc::new(Mutex::new(Vec::<u64>::new()));
    let t = took.clone();
    before.stream(Arc::new(move |m, _names_you| {
        t.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| before.connected());
    for text in ["one", "two", "three"] {
        fake.push("s-a", "session", "host", Some("claude-code"), text);
    }
    wait_until(|| took.lock().unwrap().len() == 3);
    wait_until(|| fake.seen() == 3);
    // The seat answered none of them with `room_inbox`, so the cursor stands at nothing: this is the
    // seat the replay was written to.
    assert_eq!(*fake.cursor.lock().unwrap(), 0);

    // A second process: a new link over the same coordinator, which is what `/mcp` reconnect starts.
    let after = RoomLink::at(&fake.path);
    let again = Arc::new(Mutex::new(Vec::<u64>::new()));
    let a = again.clone();
    after.stream(Arc::new(move |m, _names_you| {
        a.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| after.connected());
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        again.lock().unwrap().is_empty(),
        "a fresh bridge was handed {:?} again",
        again.lock().unwrap()
    );

    // And it is still live: a row said now reaches it, once.
    fake.push("s-a", "session", "host", Some("claude-code"), "four");
    wait_until(|| again.lock().unwrap().as_slice() == [4]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(again.lock().unwrap().as_slice(), [4]);
}

/// The other half of the same rule: a row said while no bridge was connected was written to no
/// channel, so it is above the mark - and the bridge that connects next is handed it exactly once,
/// then tells the coordinator so that the one after it is handed nothing.
#[test]
fn a_row_said_while_the_bridge_was_down_is_handed_over_once() {
    let fake = Fake::start("away");
    // No connection at all: the coordinator keeps the row and moves nothing.
    let said = fake.push(
        "s-a",
        "session",
        "host",
        Some("claude-code"),
        "said while down",
    );
    assert_eq!(said["seq"], 1);
    assert_eq!(fake.seen(), 0, "nothing was written to any channel");

    let first = RoomLink::at(&fake.path);
    let took = Arc::new(Mutex::new(Vec::<u64>::new()));
    let t = took.clone();
    first.stream(Arc::new(move |m, _names_you| {
        t.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| first.connected());
    wait_until(|| took.lock().unwrap().as_slice() == [1]);
    // The mark is the BRIDGE's here: no push ever moved it.
    wait_until(|| fake.seen() == 1);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(took.lock().unwrap().as_slice(), [1], "handed over once");

    let after = RoomLink::at(&fake.path);
    let again = Arc::new(Mutex::new(Vec::<u64>::new()));
    let a = again.clone();
    after.stream(Arc::new(move |m, _names_you| {
        a.lock().unwrap().push(m["seq"].as_u64().unwrap());
        true
    }));
    wait_until(|| after.connected());
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        again.lock().unwrap().is_empty(),
        "the row the first bridge was handed came round again: {:?}",
        again.lock().unwrap()
    );
}

/// A message nothing settled is pushed again after the wait, and rides the next tool result. Only one
/// that WANTS an answer is: a post and an `fyi` are read and done.
#[test]
fn an_unseen_ask_is_raised_again_and_a_post_is_not() {
    let fake = Fake::start("reraise");
    let link = RoomLink::at(&fake.path);
    link.reraise_after(Duration::from_millis(500));
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let t = said.clone();
    link.stream(Arc::new(move |m, _names_you| {
        t.lock()
            .unwrap()
            .push(m["text"].as_str().unwrap_or("").to_string());
        true
    }));
    wait_until(|| link.connected());
    // A plain dm post, an fyi and an ask: only the ask is owed an answer.
    fake.push_saying(
        "s-a",
        "session",
        "dm",
        Some("claude-code"),
        "the gate is green",
        "",
    );
    fake.push_saying(
        "s-b",
        "session",
        "host",
        Some("claude-code"),
        "just so you know",
        "fyi",
    );
    let ask = fake.push_saying(
        "s-c",
        "session",
        "dm",
        Some("claude-code"),
        "is H6 gated?",
        "ask",
    );
    let seq = ask["seq"].as_u64().expect("a seq");
    wait_until(|| said.lock().unwrap().len() == 4);
    let raised: Vec<String> = said
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.starts_with("(unanswered"))
        .cloned()
        .collect();
    assert_eq!(raised.len(), 1, "one re-raise, for the ask: {raised:?}");
    assert!(raised[0].contains("is H6 gated?"), "{raised:?}");
    let lines = link.take_unanswered().expect("the raised message");
    assert!(lines.to_string().contains("is H6 gated?"), "{lines}");
    assert!(link.take_unanswered().is_none(), "handed over once");
    assert!(
        !link.unseen().contains(&seq),
        "the ask is settled by its line"
    );
}

/// A reply in the thread of an ask settles it, so nothing is raised again.
#[test]
fn a_reply_in_the_thread_stops_the_raise() {
    let fake = Fake::start("reraise-replied");
    let link = RoomLink::at(&fake.path);
    link.reraise_after(Duration::from_millis(500));
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let t = said.clone();
    link.stream(Arc::new(move |m, _names_you| {
        t.lock()
            .unwrap()
            .push(m["text"].as_str().unwrap_or("").to_string());
        true
    }));
    wait_until(|| link.connected());
    let ask = fake.push_saying(
        "s-a",
        "session",
        "dm",
        Some("claude-code"),
        "is H6 gated?",
        "ask",
    );
    let seq = ask["seq"].as_u64().expect("a seq");
    wait_until(|| link.unseen().contains(&seq));
    // The seat answers in the thread: the ask is settled, and no re-raise follows.
    let _ = rooms::call(
        &link,
        "room_dm",
        &json!({"to": "s-a", "text": "yes, behind the flag", "thread": seq}),
    );
    assert!(!link.unseen().contains(&seq), "{:?}", link.unseen());
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        !said
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.starts_with("(unanswered")),
        "{:?}",
        said.lock()
    );
}

/// A reply settles what it answers: a dm to the author settles that author's dms.
#[test]
fn a_reply_settles_what_it_answers() {
    let fake = Fake::start("reply");
    let link = RoomLink::at(&fake.path);
    link.stream(Arc::new(|_, _| true));
    wait_until(|| link.connected());
    fake.push("s-a", "session", "dm", Some("claude-code"), "one");
    fake.push("s-b", "session", "dm", Some("claude-code"), "two");
    wait_until(|| link.unseen().len() == 2);
    let _ = rooms::call(&link, "room_dm", &json!({"to": "s-a", "text": "on it"}));
    assert_eq!(link.unseen(), vec![2]);
}

#[test]
fn room_wait_exits_on_a_matching_message_and_not_on_others() {
    let fake = Fake::start("wait");
    let mark = fake.path.with_extension("wait-mark");
    let link = RoomLink::at(&fake.path);
    // Nothing for claude-code: the deadline passes with code 30 and no output.
    let lonely = std::thread::scope(|scope| {
        let h = scope.spawn(|| {
            rooms::wait_marked(
                &link,
                Attention::ToMe,
                Instant::now() + Duration::from_millis(1500),
                Some(&mark),
            )
        });
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push("s-a", "session", "host", Some("s-b"), "not for me");
        fake.push("claude-code", "external", "host", None, "my own");
        h.join().unwrap()
    });
    assert_eq!(lonely, (30, String::new()));

    // A message for it ends the wait, and the print MOVES THE CURSOR: the seat's place in the log is
    // the coordinator's, because the next pass of the plugin's loop is a new process whose mark is
    // its own (R551).
    let link2 = RoomLink::at(&fake.path);
    let (code, said, printed) = std::thread::scope(|scope| {
        let h = scope.spawn(|| {
            rooms::wait_marked(
                &link2,
                Attention::ToMe,
                Instant::now() + Duration::from_secs(20),
                Some(&mark),
            )
        });
        wait_until(|| fake.conns.lock().unwrap().len() >= 2);
        std::thread::sleep(Duration::from_millis(200));
        let m = fake.push(
            "s-a",
            "session",
            "host",
            Some("claude-code"),
            "disk is free",
        );
        let (code, said) = h.join().unwrap();
        (
            code,
            said,
            m["seq"].as_u64().expect("the pushed row has a seq"),
        )
    });
    assert_eq!(code, 0);
    assert!(
        said.contains("disk is free") && said.contains("s-a"),
        "{said}"
    );
    let link3 = RoomLink::at(&fake.path);
    let (code, _) = rooms::wait_marked(
        &link3,
        Attention::ToMe,
        Instant::now() + Duration::from_millis(1200),
        Some(&mark),
    );
    assert_eq!(code, 30, "the marked message is not delivered again");
    assert!(
        fake.frames
            .lock()
            .unwrap()
            .iter()
            .any(|f| f["type"] == "ack" && f["seq"] == printed),
        "a waiter printed row {printed} and left the seat's cursor where it was: {:?}",
        fake.frames.lock().unwrap()
    );

    // A coordinator that is not there is exit 20 with the reason.
    let gone = RoomLink::at("/nonexistent/room.sock");
    let (code, why) = rooms::wait_marked(
        &gone,
        Attention::ToMe,
        Instant::now() + Duration::from_secs(5),
        Some(&mark),
    );
    assert_eq!(code, 20);
    assert!(why.contains("no room coordinator"), "{why}");
}

fn wait_until(mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// One MCP session against `bridge`, driven by `body`: every line the bridge wrote, and whatever
/// `body` answered. A failed assertion still closes the input, because the scope otherwise waits
/// on `serve` for a reader that will never end and the failure reads as a hang.
fn with_client<T>(
    bridge: &Bridge,
    body: impl FnOnce(&ChannelInput, &SharedOut) -> T,
) -> (Vec<Value>, T) {
    let input = ChannelInput::new();
    let out = SharedOut::default();
    let out2 = out.clone();
    let mut answer = None;
    std::thread::scope(|scope| {
        let h = scope.spawn(|| mcp::serve(BufReader::new(input.reader()), out2, bridge).unwrap());
        let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&input, &out)));
        input.close();
        h.join().unwrap();
        match body {
            Ok(body) => answer = Some(body),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    });
    (out.lines(), answer.expect("the body ran"))
}

#[derive(Clone, Default)]
struct SharedOut(Arc<Mutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SharedOut {
    fn lines(&self) -> Vec<Value> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
    fn notifications(&self) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|l| l["method"] == "notifications/claude/channel")
            .collect()
    }
}

/// A stdin that stays open until `close`, fed one line at a time.
struct ChannelInput {
    tx: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    rx: Mutex<Option<std::sync::mpsc::Receiver<Vec<u8>>>>,
}

impl ChannelInput {
    fn new() -> ChannelInput {
        let (tx, rx) = std::sync::mpsc::channel();
        ChannelInput {
            tx: Mutex::new(Some(tx)),
            rx: Mutex::new(Some(rx)),
        }
    }
    fn reader(&self) -> ChannelReader {
        ChannelReader {
            rx: self.rx.lock().unwrap().take().unwrap(),
            buf: Vec::new(),
        }
    }
    fn send(&self, line: &str) {
        let _ = self
            .tx
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .send(format!("{line}\n").into_bytes());
    }
    fn close(&self) {
        self.tx.lock().unwrap().take();
    }
}

struct ChannelReader {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.buf.is_empty() {
            match self.rx.recv() {
                Ok(b) => self.buf = b,
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf[..n]);
        self.buf.drain(..n);
        Ok(n)
    }
}

/// The seat can be asked. `room_asks` reads what is owed, and `room_answer`/`room_decline` send the
/// frames that settle it - over this seat's own connection, because the room refuses an answer from
/// anybody but the session that was asked.
#[test]
fn a_claude_code_seat_can_be_asked_and_can_answer() {
    let fake = Fake::start("asks");
    let link = RoomLink::at(&fake.path);

    let owed = call(&link, "room_asks", json!({})).unwrap();
    assert_eq!(owed["type"], "asks");
    assert_eq!(owed["of_me"][0]["seq"], 4211);
    let line = owed["lines"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{owed}"));
    assert!(line.contains("s-arango"), "{line}");
    assert!(line.contains("which port?"), "{line}");
    assert!(line.contains("open"), "{line}");

    let answered = call(&link, "room_answer", json!({"ask": 4211, "text": "5433"})).unwrap();
    assert_eq!(answered["type"], "asked");
    assert_eq!(answered["ask"]["seq"], 4211);
    let said = answered["lines"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{answered}"));
    assert!(said.contains("answered: 5433"), "{said}");
    let replies = fake.frames("reply");
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["ask"], 4211);
    assert_eq!(replies[0]["text"], "5433");

    let declined = call(
        &link,
        "room_decline",
        json!({"ask": 4211, "text": "not my area"}),
    )
    .unwrap();
    let said = declined["lines"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{declined}"));
    assert!(said.contains("declined: not my area"), "{said}");
    // A request id goes with each: the room answers a repeat instead of acting twice.
    assert!(fake.frames("decline")[0]["id"].is_string());

    // Without the number or the words, nothing is sent at all.
    for (tool, args) in [
        ("room_answer", json!({"text": "5433"})),
        ("room_decline", json!({"ask": 4211})),
    ] {
        let before = fake.frames("reply").len() + fake.frames("decline").len();
        let why = call(&link, tool, args).expect_err("refused");
        assert!(!why.is_empty());
        assert_eq!(
            fake.frames("reply").len() + fake.frames("decline").len(),
            before,
            "{tool} sent a frame with a field missing"
        );
    }
}

/// The seat asks by scope: the frame carries the path and the words, and the room's answer says
/// which rule put the question on which session. A call that names nobody reaches no room.
#[test]
fn a_scope_ask_carries_the_path_and_shows_the_owner() {
    let fake = Fake::start("scope-ask");
    let link = RoomLink::at(&fake.path);

    let asked = call(
        &link,
        "room_ask",
        json!({"path": "crates/room/src/server.rs", "question": "which port?"}),
    )
    .unwrap();
    assert_eq!(asked["type"], "asked");
    let frame = &fake.frames("ask")[0];
    assert_eq!(frame["path"], "crates/room/src/server.rs");
    assert_eq!(frame["question"], "which port?");
    assert!(frame["id"].is_string(), "a request id goes with it");
    // Empty: the coordinator places an unnamed room on the seat's own project room, as it does for
    // a session. The bridge does not spell that rule a second time.
    assert_eq!(frame["room"], "", "the seat's own room, chosen by the room");
    let line = asked["lines"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{asked}"));
    assert!(line.contains("s-arango"), "{line}");
    assert!(line.contains("live lease on `crates/room/**`"), "{line}");

    // A topic and a named session go the same way.
    call(
        &link,
        "room_ask",
        json!({"topic": "wire", "question": "which version?"}),
    )
    .unwrap();
    assert_eq!(fake.frames("ask")[1]["topic"], "wire");
    call(
        &link,
        "room_ask",
        json!({"to": "s-b", "question": "which port?"}),
    )
    .unwrap();
    assert_eq!(fake.frames("ask")[2]["to"], "s-b");

    // Nothing named is refused here, and no frame is written.
    let before = fake.frames("ask").len();
    let why = call(&link, "room_ask", json!({"question": "anyone?"})).expect_err("refused");
    assert!(why.contains("`path`"), "{why}");
    assert_eq!(fake.frames("ask").len(), before);
}

/// Every frame this bridge puts on the wire is the room's own request type. The bridge reads and
/// writes untyped `Value`s, so a field renamed on one side of the protocol leaves the other reading
/// nothing and calling it empty - decoding what the fake recorded is the one check that would say so.
#[test]
fn every_frame_the_bridge_sends_is_a_room_request() {
    let fake = Fake::start("typed");
    let link = RoomLink::at(&fake.path);
    let said = call(
        &link,
        "room_say",
        json!({"text": "the build is green", "room": "host"}),
    )
    .expect("said");
    assert!(said["message"]["seq"].is_u64(), "{said}");
    let _ = call(&link, "room_inbox", json!({}));
    let frames = fake.frames.lock().unwrap().clone();
    assert!(!frames.is_empty(), "the fake recorded nothing");
    for f in &frames {
        let decoded: Result<letibot_room::Request, _> = serde_json::from_value(f.clone());
        assert!(
            decoded.is_ok(),
            "not a room request: {f} — {:?}",
            decoded.err()
        );
    }
}

/// A message with an attachment shows the seat a local file path it can Read - in `room_read`, in
/// `room_inbox` and in the channel event - with the very bytes the far box stored.
#[test]
fn an_attachment_renders_as_a_local_path_a_seat_can_read() {
    let fake = Fake::start("attach-path");
    let id = "a".repeat(64);
    let bytes = b"\x89PNG\r\n\x1a\nattachment bytes";
    let blob_dir = fake.path.with_extension("blobs");
    std::fs::create_dir_all(&blob_dir).unwrap();
    std::fs::write(blob_dir.join(&id), bytes).unwrap();
    let bridge = Bridge::with_room_socket(&fake.path).streaming_rooms();
    let (_, notes) = with_client(&bridge, |input, out| {
        input.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        wait_until(|| !fake.conns.lock().unwrap().is_empty());
        fake.push_with_attachments(
            "s-a",
            "session",
            "dm",
            Some("claude-code"),
            "look at this",
            vec![json!({"id": id, "mime": "image/png", "name": "shot.png",
                "bytes": bytes.len()})],
        );
        wait_until(|| out.notifications().len() == 1);
        out.notifications()
    });
    let content = notes[0]["params"]["content"].as_str().unwrap();
    let prefix = "[attachment shot.png: ";
    let start = content
        .find(prefix)
        .unwrap_or_else(|| panic!("the channel event names no path: {content}"))
        + prefix.len();
    let end = content[start..].find(']').unwrap() + start;
    let path = &content[start..end];
    assert_eq!(
        std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}")),
        bytes,
        "the seat can open the attachment by the path it was shown"
    );

    let read = rooms::call(bridge.rooms(), "room_read", &json!({"room": "dm"})).unwrap();
    let line = read["lines"][0].as_str().unwrap();
    assert!(line.contains(prefix), "room_read names the path: {line}");
    let inbox = rooms::call(bridge.rooms(), "room_inbox", &json!({"attention": "to_me"})).unwrap();
    let line = inbox["lines"][0].as_str().unwrap();
    assert!(line.contains(prefix), "room_inbox names the path: {line}");
}

/// `room_pin` and `room_react` are the room's own `pin` and `react` frames: `on` passes through
/// when given, the room is the seat's own when empty, and a reaction needs its word.
#[test]
fn room_pin_and_room_react_mark_a_line() {
    let fake = Fake::start("marks");
    let link = RoomLink::at(&fake.path);
    let pinned = call(&link, "room_pin", json!({"room": "host", "seq": 7})).unwrap();
    assert_eq!(pinned["type"], "marked", "{pinned}");
    assert_eq!(pinned["marks"]["pinned"]["by"], "claude-code", "{pinned}");
    let off = call(&link, "room_pin", json!({"seq": 7, "on": false})).unwrap();
    assert!(off["marks"].get("pinned").is_none(), "{off}");
    let reacted = call(&link, "room_react", json!({"seq": 7, "word": " +1 "})).unwrap();
    assert_eq!(
        reacted["marks"]["reactions"]["+1"][0], "claude-code",
        "{reacted}"
    );

    let pins = fake.frames("pin");
    assert_eq!(pins.len(), 2, "{pins:?}");
    assert_eq!(pins[0]["room"], "host");
    assert!(
        pins[0].get("on").is_none(),
        "absent is the room's default: {}",
        pins[0]
    );
    assert_eq!(
        (pins[1]["room"].clone(), pins[1]["on"].clone()),
        (json!(""), json!(false))
    );
    let reacts = fake.frames("react");
    assert_eq!(reacts[0]["word"], "+1", "trimmed: {}", reacts[0]);
    for f in pins.iter().chain(reacts.iter()) {
        assert!(
            serde_json::from_value::<letibot_room::Request>(f.clone()).is_ok(),
            "not a room request: {f}"
        );
    }

    assert!(
        call(&link, "room_react", json!({"seq": 7}))
            .unwrap_err()
            .contains("word")
    );
    assert!(
        call(&link, "room_pin", json!({}))
            .unwrap_err()
            .contains("seq")
    );
    assert!(call(&link, "room_pin", json!({"seq": 7, "on": "yes"})).is_err());
    assert_eq!(fake.frames("pin").len(), 2, "a refused call sent nothing");
    let names: Vec<String> = rooms::tool_list()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|n| n == "room_pin") && names.iter().any(|n| n == "room_react"));
    assert_eq!(names.len(), rooms::TOOLS.len(), "every tool listed once");
}
