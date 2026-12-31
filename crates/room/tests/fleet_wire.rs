//! The fleet bump's wire, captured as bytes.
//!
//! The risk a room-protocol bump leaves behind is not this build — it is the daemon still running
//! at nineteen on another box, which has to read these bytes and carry on. So the files under
//! `tests/wire_golden/v20/` are what this build actually writes on a link, and the tests below
//! re-run one exchange and compare against them. `fleet.rs` proves the same claim live between two
//! daemons of THIS build; a golden is the half no single machine can prove.
//!
//! What is pinned:
//! - `fleet-crossing.jsonl` — the `broadcast` frames a line said in `fleet` crosses a link as,
//!   including the answer's `thread_fleet`. A reader at nineteen names neither `fleet_id` nor
//!   `thread_fleet`, and `Message` denies no unknown field, so it decodes the line and drops both.
//! - `who-note.jsonl` — the `who` answer a member gets, carrying `note`. A client at nineteen has
//!   no `note` on `Response::Who`, so it decodes the rows and drops it.
//!
//! What a box at nineteen then does with a `broadcast` naming a room it has never heard of is not
//! re-proved here: that is this build's own path for any room that is not its own — refused by name
//! with a `nack`, the link left up (`Server::remote_line_refusal`). `fleet` is simply a room a
//! nineteen build has not got.
//!
//! Only the wall clock is normalised: `"ts":N` and every `"..._ms":N` become `<ts>`. A decode puts
//! those back to `0`, which is what reading a stamped line at any instant means anyway.
//!
//! Recapture with `UPDATE_FIXTURES=1 cargo test -p letibot-room --test fleet_wire`.

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_room::client::Client;
use letibot_room::peer::handshake::{Dialer, nonce};
use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerFrame};
use letibot_room::server::Server;
use letibot_room::{
    Event, FLEET_ROOM, Request, Response, Room, SayKind, Seat, Speaker, room_name,
};

const COOKIE: &str = "a word only this LAN knows";
/// The root line, said in `fleet` by a seat of this box.
const ROOT: &str = "the 4080 on xmg1 is off the bus again";
/// The answer to it, which is what puts `thread_fleet` on the wire.
const REPLY: &str = "re-enumerating the bus now";

static NEXT: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "lb-fleet-wire-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&p).expect("a scratch directory");
    p
}

/// One box of the mesh: its coordinator and the link it owns.
struct Coord {
    dir: PathBuf,
    server: Server,
    peer: Peer,
}

impl Coord {
    fn open(tag: &str) -> Self {
        let dir = scratch(tag);
        let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a coordinator");
        server.with_seat_host("lab1");
        let (peer, events) = Peer::open(
            PeerConfig::new("lab1", Cookie::of(COOKIE))
                .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .named_every(50)
                .without_announce(),
        )
        .expect("a peer");
        server.with_peer(peer.clone(), events);
        Self { dir, server, peer }
    }

    /// A top-level session with no tree rows and no project, which is a member of `fleet`.
    fn seat(&self, id: &str) -> Client {
        let wake = Arc::new(|_: &Event| {});
        Client::connect_as(
            self.server.path(),
            Speaker::top_level(id),
            room_name(&self.server.name(), ""),
            Seat::Session,
            wake,
        )
        .unwrap_or_else(|e| panic!("`{id}` must connect: {e}"))
    }

    fn wait_link(&self, host: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.peer.alive(host) {
            assert!(Instant::now() < deadline, "{host} never came up");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Coord {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A second box that links and reads whatever its coordinator sends it, saying nothing back.
struct FakeBox {
    reader: BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
    /// Bytes read but not yet a whole line: a read's own deadline can land mid-frame.
    buffered: String,
}

impl FakeBox {
    fn up(at: SocketAddr, host: &str, cookie: &Cookie) -> FakeBox {
        let stream = std::net::TcpStream::connect_timeout(&at, Duration::from_secs(3))
            .expect("the far box's listener");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a read timeout");
        let mut reader = BufReader::new(stream.try_clone().expect("a reader"));
        let mut writer = stream;
        let mut state = Dialer::new(host, 0, nonce().expect("a nonce"));
        let mut say = |frame: &PeerFrame| {
            let mut line = frame.line();
            line.push('\n');
            writer.write_all(line.as_bytes()).expect("a frame");
            writer.flush().expect("a flush");
        };
        say(&state.hello());
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("an answer");
            let frame =
                PeerFrame::of(line.trim_end()).unwrap_or_else(|| panic!("a frame: {line:?}"));
            let step = state.on(&frame, cookie);
            if let Some(answer) = &step.say {
                say(answer);
            }
            if step.is_up() {
                return FakeBox {
                    reader,
                    writer,
                    buffered: String::new(),
                };
            }
            assert!(step.why().is_none(), "the handshake was refused: {step:?}");
        }
    }

    /// The next `want` frames whose word is `word`, as the raw line the link carried — the bytes the
    /// golden pins, not a re-serialisation of the parsed frame. Other frames are skipped: a box
    /// pings whether or not anybody listens.
    fn raw_until(&mut self, word: &str, want: usize, ms: u64) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut got: Vec<String> = Vec::new();
        while got.len() < want {
            if let Some(at) = self.buffered.find('\n') {
                let line: String = self.buffered.drain(..=at).collect();
                let raw = line.trim_end();
                if let Some(frame) = PeerFrame::of(raw) {
                    if frame.word() == word {
                        got.push(raw.to_string());
                        // A box that files a line says so, so the sender stops holding it.
                        if let PeerFrame::Broadcast { message } = &frame {
                            self.say(&PeerFrame::Ack {
                                author: message.author.clone(),
                                seq: message.seq,
                            });
                        }
                    }
                }
                continue;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                panic!(
                    "only {} `{word}` frame(s) crossed in {ms} ms; got {got:?}",
                    got.len()
                );
            };
            self.reader.get_ref().set_read_timeout(Some(left)).ok();
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => panic!(
                    "the link closed after {} `{word}` frame(s); got {got:?}",
                    got.len()
                ),
                // A read that timed out mid-frame still owns the bytes it took.
                Ok(_) | Err(_) => self.buffered.push_str(&line),
            }
        }
        got
    }

    /// One frame back over the link.
    fn say(&mut self, frame: &PeerFrame) {
        let mut line = frame.line();
        line.push('\n');
        let _ = self.writer.write_all(line.as_bytes());
        let _ = self.writer.flush();
    }
}

fn say_in_fleet(who: &Client, id: &str, text: &str, thread: Option<u64>) -> Response {
    who.request(&Request::Say {
        id: id.into(),
        room: FLEET_ROOM.into(),
        text: text.into(),
        to: None,
        thread,
        refs: vec![],
        attachments: vec![],
        kind: SayKind::Announce,
    })
    .expect("an answer")
}

/// Say a root and an answer to it in `fleet`, and take what the link carried plus the `who` answer
/// the speaker got. Both are stamped; the callers normalise.
fn fleet_exchange() -> (Vec<String>, String) {
    let here = Coord::open("crossing");
    let mut far = FakeBox::up(here.peer.addr(), "lab2", &Cookie::of(COOKIE));
    here.wait_link("lab2");
    let me = here.seat("s-asker");
    let root = match say_in_fleet(&me, "root", ROOT, None) {
        Response::Said { message, .. } => message,
        other => panic!("the root is filed: {other:?}"),
    };
    let answer = say_in_fleet(&me, "answer", REPLY, Some(root.seq));
    assert!(
        matches!(answer, Response::Said { .. }),
        "the answer is filed: {answer:?}"
    );
    let who = me
        .request(&Request::Who { all: false })
        .expect("an answer");
    assert!(matches!(who, Response::Who { .. }), "who: {who:?}");
    let crossed = far.raw_until("broadcast", 2, 8_000);
    (
        crossed,
        serde_json::to_string(&who).expect("the who answer serialises"),
    )
}

/// The wall clock out of a captured line: every `"ts":N` and every `"..._ms":N` becomes `<ts>`.
/// Only a key position is read, and only a number follows, so prose is left alone.
fn stamp(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('"') {
        out.push_str(&rest[..=open]);
        rest = &rest[open + 1..];
        let Some(close) = rest.find('"') else {
            out.push_str(rest);
            return out;
        };
        let key = &rest[..close];
        out.push_str(&rest[..=close]);
        rest = &rest[close + 1..];
        let clock = key == "ts" || key.ends_with("_ms");
        if clock && rest.starts_with(':') {
            out.push(':');
            rest = &rest[1..];
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 {
                out.push_str("<ts>");
                rest = &rest[digits..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The other direction, for a decode: a stamped line reads as one stamped at the epoch.
fn unstamp(line: &str) -> String {
    line.replace("<ts>", "0")
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/wire_golden/v20")
}

/// Compare captured bytes against the checked-in ones, or write them when asked to.
fn check_or_write(name: &str, text: &str) {
    let path = golden_dir().join(name);
    if std::env::var("UPDATE_FIXTURES").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(golden_dir()).expect("the golden directory");
        std::fs::write(&path, text).expect("the golden is written");
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|why| {
        panic!(
            "{} is not there ({why}). Recapture the wire with \
             `UPDATE_FIXTURES=1 cargo test -p letibot-room --test fleet_wire`.",
            path.display()
        )
    });
    assert_eq!(
        want, text,
        "what this build writes on a link is not what is checked in at {}",
        path.display()
    );
}

#[test]
fn the_fleet_crossing_is_the_captured_v20_bytes() {
    let (crossed, who) = fleet_exchange();
    let lines = crossed
        .iter()
        .map(|line| format!("{}\n", stamp(line)))
        .collect::<String>();
    check_or_write("fleet-crossing.jsonl", &lines);
    check_or_write("who-note.jsonl", &format!("{}\n", stamp(&who)));
}

/// A build at nineteen reading what twenty sent. `fleet_id` and `thread_fleet` are the two keys the
/// bump added to a crossed line, `Message` denies no unknown field, and the reader names neither —
/// which is the whole compatibility claim, tested against bytes rather than against a daemon of this
/// build that knows better.
#[test]
fn a_box_at_nineteen_reads_the_captured_crossing_and_drops_what_twenty_added() {
    let (crossed, _) = fleet_exchange();
    assert_eq!(crossed.len(), 2, "the root and its answer cross");

    // Twenty's own reader sees the new keys on both lines, and the answer's on the root's id.
    let lines: Vec<serde_json::Value> = crossed
        .iter()
        .map(|line| serde_json::from_str(&unstamp(line)).expect("a frame twenty writes"))
        .collect();
    for line in &lines {
        assert_eq!(line["type"].as_str(), Some("broadcast"));
        assert_eq!(line["message"]["room"].as_str(), Some(FLEET_ROOM));
        assert!(
            line["message"]["fleet_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("lab1#") && id.contains('#')),
            "a fleet line carries the fleet it belongs to: {line}"
        );
    }
    let root_id = lines[0]["message"]["fleet_id"]
        .as_str()
        .expect("the root carries its fleet id");
    assert_eq!(lines[1]["message"]["thread_fleet"].as_str(), Some(root_id));
    assert!(
        lines[0]["message"].get("thread_fleet").is_none(),
        "a root threads nothing: {root_id}"
    );

    // Nineteen's reader, which names neither key.
    #[derive(serde::Deserialize)]
    struct NineteenLine {
        seq: u64,
        room: String,
        author: String,
        kind: Seat,
        #[serde(default)]
        thread: Option<u64>,
        text: String,
    }
    #[derive(serde::Deserialize)]
    struct NineteenBroadcast {
        #[serde(rename = "type")]
        word: String,
        message: NineteenLine,
    }
    let old: Vec<NineteenBroadcast> = crossed
        .iter()
        .map(|line| {
            serde_json::from_str(&unstamp(line)).expect("a box at nineteen decodes a v20 line")
        })
        .collect();
    assert_eq!(old[0].word, "broadcast");
    assert_eq!(old[0].message.room, FLEET_ROOM);
    assert_eq!(old[0].message.seq, 1);
    assert!(
        old[0].message.author.contains("s-asker"),
        "the line keeps the seat that said it: {}",
        old[0].message.author
    );
    assert_eq!(old[0].message.text, ROOT);
    assert_eq!(old[1].message.text, REPLY);
    assert_eq!(old[1].message.kind, Seat::Session);
    assert_eq!(old[1].message.thread, Some(1), "the thread survives");
}

/// The other half of the bump: `who` answers a `note`, and a client at nineteen has no such field.
#[test]
fn a_client_at_nineteen_reads_the_captured_who_and_drops_the_note() {
    let (_, who) = fleet_exchange();
    check_or_write("who-note.jsonl", &format!("{}\n", stamp(&who)));

    // Twenty reads its own sentence back.
    let answer = serde_json::from_str::<serde_json::Value>(&unstamp(&who)).expect("the who answer");
    let note = answer["note"].as_str().expect("the fleet sentence is there");
    assert!(
        note.starts_with("fleet:"),
        "the note is about the fleet room: {note}"
    );

    // Nineteen's shape: the same answer with no `note`, which is what a client built before the bump
    // holds. `Response` denies no unknown field, so it decodes and the sentence is dropped.
    #[derive(serde::Deserialize, Debug)]
    struct NineteenWho {
        rows: Vec<serde_json::Value>,
        you: String,
        /// Empty for a fleet of one, which is what `skip_serializing_if` means to a reader that
        /// has no default for it: the field is absent, not empty.
        #[serde(default)]
        boxes: Vec<String>,
    }
    let old: NineteenWho =
        serde_json::from_str(&unstamp(&who)).expect("a client at nineteen decodes a v20 who");
    assert!(old.you.contains("s-asker"), "the reader knows itself: {old:?}");
    assert!(
        !old.rows.is_empty(),
        "the roster crossed: {}",
        serde_json::to_string(&old.rows).unwrap()
    );
    assert!(
        old.boxes.iter().all(|b| b == "lab1"),
        "the boxes named are this one's: {:?}",
        old.boxes
    );
}
