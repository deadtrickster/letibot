//! The session's end of the socket: one connection per top-level session, a round trip per verb,
//! the bell delivered to a callback, and a beat run on the session's behalf.
//! The connection stays open for the session's life, or each close would be a `note_gone`.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use crate::item::Speaker;
use crate::room::Event;
use crate::server::now_ms;
use crate::wire::{ROOM_PROTOCOL_VERSION, Request, Response};

/// How long one round trip may take before the client calls the connection dead. Generous: the
/// coordinator is a local process whose longest act is a `Mutex` on an in-memory map.
/// The redial thread's first wait and its ceiling while the room is away.
const REDIAL_MIN: std::time::Duration = std::time::Duration::from_millis(250);
const REDIAL_MAX: std::time::Duration = std::time::Duration::from_secs(5);
pub const REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The client could not talk to the room. Always a sentence, because the tool that shows it to a model
/// has nowhere else to put the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError(pub String);

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClientError {}

/// What the room said when the connection opened - the numbers a client must not guess, and what the
/// room said it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    /// What this coordinator speaks, so a frame it cannot decode is refused before it is written.
    pub protocol: u16,
    pub lease_ms: u64,
    pub beat_every_ms: u64,
    pub threshold: u32,
    /// `Server::identity()`, verbatim, so a caller can print what it connected to. A reader that wants
    /// the age now asks [`Request::Room`], which carries the same sentence taken at the read.
    pub identity: String,
    /// How many events the room addressed to this session while it had no connection, and when the
    /// first of them was routed. The room keeps no log, so this is a COUNT and not a replay: a client
    /// told *you missed four* re-reads the state, which cannot be wrong.
    pub missed: u64,
    pub missed_since_ms: u64,
    /// Which coordinator start this is. A change between two connections is a restart.
    pub instance: u64,
    /// Where the seat's model stands: the newest chat `seq` its last `ack` named, as the
    /// coordinator holds it across its own restarts. A daemon that restarted seeds its own record
    /// of what it has said from this, so a line the room pushes again is dropped, not read twice.
    pub cursor: u64,
}

impl Default for Welcome {
    fn default() -> Self {
        Self {
            protocol: crate::wire::ROOM_PROTOCOL_VERSION,
            lease_ms: crate::room::DEFAULT_LEASE_MS,
            beat_every_ms: crate::room::DEFAULT_BEAT_EVERY_MS,
            threshold: crate::room::ABANDON_THRESHOLD,
            identity: String::new(),
            missed: 0,
            missed_since_ms: 0,
            instance: 0,
            cursor: 0,
        }
    }
}

/// What a client does with a pushed chat message: the message, and whether it names this reader.
pub type ChatHook = Arc<dyn Fn(&crate::chat::Message, bool) + Send + Sync>;

/// The chat hook, and the messages that arrived before there was one. A member's undelivered
/// messages arrive with its first frames, which is before a caller of `connect` can install a hook.
#[derive(Default)]
struct Chatty {
    hook: Option<ChatHook>,
    early: VecDeque<(crate::chat::Message, bool)>,
}

/// What a client does with a pushed mark: the room, the line's `seq`, and its marks as they stand.
pub type MarkHook = Arc<dyn Fn(&str, u64, &crate::chat::Marks) + Send + Sync>;

/// What a client does when the room rings it - the wake, as a callback.
pub type Wake = Arc<dyn Fn(&Event) + Send + Sync>;

struct Live {
    writer: UnixStream,
    /// Which connection this is, so a reader that outlives its connection cannot close a newer one.
    generation: u64,
}

struct Shared {
    path: PathBuf,
    speaker: Speaker,
    /// The seat's stable id and its label, as the `Hello` carries them - empty until a caller says
    /// ([`Client::with_seat`]). A client that says neither is the seat its name always was.
    seat_id: Mutex<String>,
    nick: Mutex<String>,
    /// One more connection of a seat that is already connected - a bridge and its waiter. An id is
    /// one seat, so the second connection must say it is sharing rather than claiming it again.
    share: bool,
    /// The room this client believes it is reaching. It rides on every `Hello`, including a
    /// reconnect's: a session moved to another box must not keep talking to the one it opened on.
    room: String,
    wake: Wake,
    seat: crate::chat::Seat,
    /// The chat hook and what arrived before there was one - ONE lock, because the handover is one
    /// moment: a message buffered just as a hook is installed would otherwise wait for a hook that
    /// has already looked.
    chat: Mutex<Chatty>,
    /// Set before the first dial: the `Hello` asks for mark pushes only when there is a reader.
    marks: Option<MarkHook>,
    live: Mutex<Option<Live>>,
    generation: std::sync::atomic::AtomicU64,
    /// One round trip at a time: the reply channel below is a single slot, and two calls in flight
    /// on one connection would have no way to say which reply is whose.
    call: Mutex<()>,
    waiting: Mutex<Option<Sender<Response>>>,
    welcome: Mutex<Welcome>,
    /// Why the last connection failed, for the sentence a caller shows. Cleared on a good connect.
    why: Mutex<Option<String>>,
}

/// A dropped client closes its socket, which is the whole of *the close is a fact*: dropping the writer
/// is not enough, because the reader thread holds a second descriptor and the claim would survive the
/// lease. `shutdown` acts on the socket, so the blocked `read` returns and `note_gone` runs at once.
impl Drop for Shared {
    fn drop(&mut self) {
        if let Ok(live) = self.live.get_mut()
            && let Some(live) = live.take()
        {
            let _ = live.writer.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// A session's connection to the room.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Shared>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("path", &self.inner.path)
            .field("session", &self.inner.speaker.session)
            .finish()
    }
}

impl Client {
    /// Connect and say `hello`; a room that is not there is the error, with the path in it. `wake` runs
    /// on the reader thread, so it must not block - it is what keeps the connection alive.
    pub fn connect(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        wake: Wake,
    ) -> Result<Client, ClientError> {
        Self::connect_named(path, speaker, crate::lease::host_key(), wake)
    }

    /// Connect to a room by NAME. The server refuses a `Hello` that names another room with both names
    /// in the sentence, so a test (or a client moved between boxes) can say the wrong one and be told.
    pub fn connect_named(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        wake: Wake,
    ) -> Result<Client, ClientError> {
        Self::connect_as(path, speaker, room, crate::chat::Seat::Session, wake)
    }

    /// [`Client::connect_named`] in a given seat: the operator's (speaker `operator`, which sees
    /// every room) or an external's, which is scoped by the room name it is given.
    pub fn connect_as(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        seat: crate::chat::Seat,
        wake: Wake,
    ) -> Result<Client, ClientError> {
        Self::build(path, speaker, room, seat, wake).dial()
    }

    /// [`Client::connect_as`] for a seat that knows what it is: its stable id ([`crate::SeatId`])
    /// and the label it is drawn by. The two go on the `Hello` itself, and every reconnect after it.
    pub fn connect_seated(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        seat: crate::chat::Seat,
        id: impl Into<String>,
        nick: impl Into<String>,
        wake: Wake,
    ) -> Result<Client, ClientError> {
        let client = Self::build(path, speaker, room, seat, wake);
        client.with_seat(id, nick);
        client.dial()
    }

    /// One more connection of a seat another connection already holds, saying so: the `Hello`'s
    /// `share`. A second bridge of one Claude Code session is this - and so is a bridge's waiter.
    pub fn connect_shared(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        seat: crate::chat::Seat,
        id: impl Into<String>,
        wake: Wake,
    ) -> Result<Client, ClientError> {
        let client = Self::build(path, speaker, room, seat, wake);
        client.with_seat(id, "");
        let mut shared = client;
        Arc::get_mut(&mut shared.inner)
            .expect("the only reference")
            .share = true;
        shared.dial()
    }

    /// [`Client::connect_as`] that also hears every pin and reaction that moves on a line it may
    /// see, made by anybody but this connection.
    pub fn connect_marked(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        seat: crate::chat::Seat,
        wake: Wake,
        marks: MarkHook,
    ) -> Result<Client, ClientError> {
        let mut client = Self::build(path, speaker, room, seat, wake);
        Arc::get_mut(&mut client.inner)
            .expect("the only reference")
            .marks = Some(marks);
        client.dial()
    }

    /// The client, before it has dialled: what a caller sets its seat on.
    fn build(
        path: impl Into<PathBuf>,
        speaker: Speaker,
        room: impl Into<String>,
        seat: crate::chat::Seat,
        wake: Wake,
    ) -> Client {
        Client {
            inner: Arc::new(Shared {
                path: path.into(),
                speaker,
                room: room.into(),
                wake,
                seat,
                chat: Mutex::new(Chatty::default()),
                marks: None,
                live: Mutex::new(None),
                seat_id: Mutex::new(String::new()),
                nick: Mutex::new(String::new()),
                share: false,
                generation: std::sync::atomic::AtomicU64::new(0),
                call: Mutex::new(()),
                waiting: Mutex::new(None),
                welcome: Mutex::new(Welcome::default()),
                why: Mutex::new(None),
            }),
        }
    }

    /// Dial, say `hello`, and start the redial thread.
    fn dial(self) -> Result<Client, ClientError> {
        self.open()?;
        self.spawn_redial();
        Ok(self)
    }

    /// Say the seat this client is, before it connects: its stable id ([`crate::SeatId`]) and the
    /// label it is drawn by. Both ride every `Hello`, including a reconnect's - which is the whole
    /// point of the id: a bridge that reconnects under a new name is still the same seat, and what it
    /// missed is still its own. A client that says neither is the seat its name always was.
    pub fn with_seat(&self, id: impl Into<String>, nick: impl Into<String>) {
        *self.inner.seat_id.lock().expect("the seat lock") = id.into();
        *self.inner.nick.lock().expect("the nick lock") = nick.into();
    }

    /// Reopen a dropped connection in the background, backing off while the room is away, so pushed
    /// chat and events resume after a coordinator restart without waiting for the next request. The
    /// thread holds a `Weak` and ends with the client.
    fn spawn_redial(&self) {
        let weak = Arc::downgrade(&self.inner);
        let spawned = std::thread::Builder::new()
            .name(format!("room-redial-{}", self.inner.speaker.session))
            .spawn(move || {
                let mut delay = REDIAL_MIN;
                loop {
                    std::thread::sleep(delay);
                    let Some(me) = weak.upgrade().map(Client::from_shared) else {
                        return;
                    };
                    let _one = me.inner.call.lock().expect("the call lock");
                    if me.connected() || me.open().is_ok() {
                        delay = REDIAL_MIN;
                    } else {
                        delay = (delay * 2).min(REDIAL_MAX);
                    }
                }
            });
        if let Err(e) = spawned {
            eprintln!("room: the redial thread did not start: {e}");
        }
    }

    /// Hear pushed chat. Replaces any earlier hook, and hands it what arrived before this call:
    /// the first frames on a reconnected member's socket are the messages it missed.
    ///
    /// The hook is installed only once the early frames are all handed over, so the reader cannot
    /// pass it a newer frame while older ones are still being replayed. A frame that arrives during
    /// the replay joins the queue and goes in the next round. Called outside the lock, as the
    /// reader calls it.
    pub fn on_chat(&self, hook: ChatHook) {
        loop {
            let early: Vec<(crate::chat::Message, bool)> = {
                let mut slot = self.inner.chat.lock().expect("the chat lock");
                if slot.early.is_empty() {
                    slot.hook = Some(Arc::clone(&hook));
                    return;
                }
                // A replaced hook is not called meanwhile: what arrives now queues for this one.
                slot.hook = None;
                slot.early.drain(..).collect()
            };
            for (message, names_you) in early {
                hook(&message, names_you);
            }
        }
    }

    pub fn session(&self) -> &str {
        &self.inner.speaker.session
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    pub fn welcome(&self) -> Welcome {
        self.inner.welcome.lock().expect("the welcome lock").clone()
    }

    /// Is the connection up right now? A `false` here is not an error - the next call reconnects.
    pub fn connected(&self) -> bool {
        self.inner.live.lock().expect("the live lock").is_some()
    }

    /// How many connections this client has opened, the first included: it moves by one on every
    /// reconnect, which is when [`Client::welcome`] says a new room's answer.
    pub fn generation(&self) -> u64 {
        self.inner
            .generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A `Client` over a shared state the reader thread has already upgraded - the reader keeps a
    /// [`std::sync::Weak`], so it is never the owner that keeps a dropped connection open.
    fn from_shared(inner: Arc<Shared>) -> Client {
        Client { inner }
    }

    /// What the last connection missed, and forget it: `(count, first_ms)` from the `Welcome`. Taking
    /// rather than reading makes one gap one sentence - a caller reporting the same number on every poll
    /// would say the room had gone quiet again every second.
    pub fn take_missed(&self) -> (u64, u64) {
        let mut w = self.inner.welcome.lock().expect("the welcome lock");
        let out = (w.missed, w.missed_since_ms);
        w.missed = 0;
        w.missed_since_ms = 0;
        out
    }

    /// One verb, one reply. A failed connection is re-opened and the frame sent again, which is safe
    /// because the wire is idempotent: a repeat is answered from the replay window, not acted twice.
    pub fn request(&self, request: &Request) -> Result<Response, ClientError> {
        let _one_at_a_time = self.inner.call.lock().expect("the call lock");
        if !self.connected() {
            self.open()?;
        }
        if let Some(why) = crate::wire::frame_refusal(self.welcome().protocol, request.frame()) {
            return Err(ClientError(why));
        }
        let (tx, rx): (Sender<Response>, Receiver<Response>) = mpsc::channel();
        *self.inner.waiting.lock().expect("the waiting lock") = Some(tx);
        let mut written = self.write(request);
        if written.is_err() {
            // The connection died under us: open a fresh one and send once more. The wire's replay
            // window makes a repeated frame safe.
            self.drop_connection("a write failed");
            written = self.open().and_then(|()| self.write(request));
        }
        let reply = match written {
            Ok(()) => rx.recv_timeout(REPLY_TIMEOUT).map_err(|_| {
                ClientError(format!(
                    "the room at {} did not answer in {}s",
                    self.inner.path.display(),
                    REPLY_TIMEOUT.as_secs()
                ))
            }),
            Err(e) => Err(e),
        };
        *self.inner.waiting.lock().expect("the waiting lock") = None;
        match reply {
            Ok(r) => Ok(r),
            Err(e) => {
                self.drop_connection(&e.0);
                Err(e)
            }
        }
    }

    /// Start beating for this session until the returned [`Beat`] is dropped. It knows nothing about
    /// turns, only about *while this is held, say I am working*.
    pub fn start_beating(&self) -> Beat {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let me = self.clone();
        let flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name(format!("room-beat-{}", self.inner.speaker.session))
            .spawn(move || {
                let welcome = me.welcome();
                // A third of the lease, or the room's own number, whichever is sooner: a client that
                // beats every five seconds against a five-second lease loses its item between ticks.
                let every = welcome.beat_every_ms.min(welcome.lease_ms / 3).max(250);
                loop {
                    // Sleep first: a turn that begins by claiming an item must not beat before it
                    // holds anything, and the claim's own `beat_ms` is already `now`.
                    let (lock, cv) = &*flag;
                    let guard = lock.lock().expect("the beat flag");
                    let (guard, _) = cv
                        .wait_timeout(guard, std::time::Duration::from_millis(every))
                        .expect("the beat flag");
                    if *guard {
                        break;
                    }
                    drop(guard);
                    // Read, then beat. An item claimed during the turn is on this list; a remembered
                    // list would miss it and the lease would take it back.
                    let Ok(Response::Holding { rows, .. }) =
                        me.request(&Request::Holding { session: None })
                    else {
                        continue;
                    };
                    for row in rows {
                        let _ = me.request(&Request::Beat {
                            id: format!("beat-{}-{}", row.item, now_ms()),
                            item: row.item,
                        });
                    }
                }
            })
            .ok();
        Beat { stop, handle }
    }

    fn open(&self) -> Result<(), ClientError> {
        let stream = UnixStream::connect(&self.inner.path).map_err(|e| {
            ClientError(format!(
                "there is no room coordinator at {} ({e}) — the room is a daemon of its own, \
                 started with `harnessd --room`",
                self.inner.path.display()
            ))
        })?;
        let mut reader =
            BufReader::new(stream.try_clone().map_err(|e| ClientError(e.to_string()))?);
        let mut writer = stream;
        // A handshake that cannot hang its caller: `connect` runs inside `Harness::open`, so a
        // coordinator that is up but wedged would block every session open on this box for ever.
        // Past two seconds the session gets its sentence and opens without a room.
        let _ = writer.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let _ = writer.set_write_timeout(Some(std::time::Duration::from_secs(2)));
        let hello = Request::Hello {
            protocol: ROOM_PROTOCOL_VERSION,
            speaker: self.inner.speaker.clone(),
            room: self.inner.room.clone(),
            seat: self.inner.seat,
            token: operator_token(&self.inner.path),
            share: self.inner.share,
            family: None,
            id: self.inner.seat_id.lock().expect("the seat lock").clone(),
            nick: self.inner.nick.lock().expect("the nick lock").clone(),
            marks: self.inner.marks.is_some(),
        };
        write_frame(&mut writer, &hello)?;
        let first = read_frame(&mut reader)
            .map_err(|e| ClientError(format!("reading from the room: {e}")))?
            .ok_or_else(|| {
                ClientError(format!(
                    "the room at {} closed the connection before saying `hello`",
                    self.inner.path.display()
                ))
            })?;
        match first {
            Response::Welcome {
                protocol,
                lease_ms,
                beat_every_ms,
                threshold,
                identity,
                missed,
                missed_since_ms,
                instance,
                cursor,
                ..
            } => {
                *self.inner.welcome.lock().expect("the welcome lock") = Welcome {
                    protocol,
                    lease_ms,
                    beat_every_ms,
                    threshold,
                    identity,
                    missed,
                    missed_since_ms,
                    instance,
                    cursor,
                };
            }
            Response::Refused { why, .. } => {
                return Err(ClientError(format!(
                    "the room refused `{}`: {why}",
                    self.inner.speaker
                )));
            }
            Response::Bye { why } => {
                // An older coordinator's refusal says only "upgrade", so the command is added.
                let hint = crate::wire::upgrade_hint(&why)
                    .filter(|h| !why.contains(h))
                    .map(|h| format!(" - {h}"))
                    .unwrap_or_default();
                return Err(ClientError(format!(
                    "the room closed the connection: {why}{hint}"
                )));
            }
            other => {
                return Err(ClientError(format!(
                    "the room answered `hello` with {other:?}"
                )));
            }
        }
        // The timeout was the HANDSHAKE's and it goes back now: socket options belong to the socket,
        // so leaving it on would make the reader wake with `WouldBlock` every two seconds and read
        // that as a closed connection - a client that disconnects itself twice a minute.
        let _ = writer.set_read_timeout(None);
        let _ = writer.set_write_timeout(None);
        let generation = self
            .inner
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let weak = Arc::downgrade(&self.inner);
        let reader_thread = std::thread::Builder::new()
            .name(format!("room-read-{}", self.inner.speaker.session))
            .spawn(move || {
                // A `Weak`, and the READ comes before the upgrade: a strong reference held across
                // `read_frame` makes the blocked thread an owner, so `drop(client)` cannot run
                // `Shared::drop` and the claim waits out the lease instead of being given back.
                loop {
                    let frame = match read_frame(&mut reader) {
                        Ok(frame) => frame,
                        Err(e) => {
                            // A read that timed out is not a connection that closed: the socket has no
                            // read timeout after the handshake, so this is belt and braces.
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) {
                                // Nothing was read, so nothing is dispatched - but a client that is
                                // GONE is still a reason to stop, or this re-reads for ever on a
                                // socket somebody else put a timeout on.
                                if weak.strong_count() == 0 {
                                    break;
                                }
                                continue;
                            }
                            if let Some(me) = weak.upgrade().map(Client::from_shared) {
                                me.drop_generation(generation, &e.to_string());
                            }
                            break;
                        }
                    };
                    // Now the strong reference, for as long as dispatching one frame takes. Gone means
                    // the client was dropped while this thread was blocked, which is the case the
                    // whole design is for: nothing is left to tell.
                    let Some(me) = weak.upgrade().map(Client::from_shared) else {
                        break;
                    };
                    match frame {
                        Some(Response::Event { event }) => (me.inner.wake)(&event),
                        Some(Response::Chat { message, names_you }) => {
                            // One lock for the handover, and the hook is called OUTSIDE it: a hook
                            // that asked the room something would otherwise wait on this lock.
                            let hook = {
                                let mut slot = me.inner.chat.lock().expect("the chat lock");
                                match slot.hook.clone() {
                                    Some(hook) => Some(hook),
                                    None => {
                                        slot.early.push_back((message.clone(), names_you));
                                        while slot.early.len() > crate::server::MAX_PENDING {
                                            slot.early.pop_front();
                                        }
                                        None
                                    }
                                }
                            };
                            if let Some(hook) = hook {
                                hook(&message, names_you);
                            }
                        }
                        // A push, never a reply: it must not take the slot a request waits on.
                        Some(Response::MarkMoved { room, seq, marks }) => {
                            if let Some(hook) = me.inner.marks.as_ref() {
                                hook(&room, seq, &marks);
                            }
                        }
                        Some(Response::Bye { why }) => {
                            me.drop_generation(generation, &why);
                            break;
                        }
                        Some(other) => {
                            let slot = me.inner.waiting.lock().expect("the waiting lock");
                            if let Some(tx) = slot.as_ref() {
                                let _ = tx.send(other);
                            }
                        }
                        None => {
                            me.drop_generation(generation, "the room closed the connection");
                            break;
                        }
                    }
                }
            })
            .map_err(|e| ClientError(e.to_string()))?;
        *self.inner.why.lock().expect("the why lock") = None;
        *self.inner.live.lock().expect("the live lock") = Some(Live { writer, generation });
        // The reader's handle is dropped on purpose: the thread ends when the socket does, and a
        // join here would be a turn's end waiting for a connection the caller has given up on.
        let _ = reader_thread;
        Ok(())
    }

    fn write(&self, request: &Request) -> Result<(), ClientError> {
        let mut live = self.inner.live.lock().expect("the live lock");
        match live.as_mut() {
            Some(l) => write_frame(&mut l.writer, request),
            None => Err(ClientError("the room connection is not open".to_string())),
        }
    }

    fn drop_generation(&self, generation: u64, why: &str) {
        let mut live = self.inner.live.lock().expect("the live lock");
        if live.as_ref().is_some_and(|l| l.generation == generation) {
            live.take();
            *self.inner.why.lock().expect("the why lock") = Some(why.to_string());
        }
    }

    fn drop_connection(&self, why: &str) {
        let mut live = self.inner.live.lock().expect("the live lock");
        if live.take().is_some() {
            *self.inner.why.lock().expect("the why lock") = Some(why.to_string());
        }
    }

    /// Why the last connection ended, when one has - the sentence a caller adds to a refusal.
    pub fn last_failure(&self) -> Option<String> {
        self.inner.why.lock().expect("the why lock").clone()
    }
}

/// The beat, for as long as it is held. Dropping it stops the beating at once: the turn that started
/// it has ended, and the lease should start counting from the last beat.
#[derive(Debug)]
pub struct Beat {
    stop: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Beat {
    /// Stop beating without waiting for the thread.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        let (lock, cv) = &*self.stop;
        *lock.lock().expect("the beat flag") = true;
        cv.notify_all();
        // Not joined on purpose: the thread's next act after waking is to look at the flag and leave,
        // and joining would make a turn's end wait for a socket round trip nobody cares about.
        self.handle.take();
    }
}

/// The operator's token, read from beside the socket it belongs to. `None` when there is no file:
/// the room then refuses the seat with a sentence naming the path, which is a better answer than
/// this end guessing. A confined tool cannot read it - the boundary hides the coordinator's files.
fn operator_token(socket: &Path) -> Option<String> {
    let path = crate::operator_token_path(socket);
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_frame(w: &mut impl Write, request: &Request) -> Result<(), ClientError> {
    let mut line = serde_json::to_string(request).map_err(|e| ClientError(e.to_string()))?;
    line.push('\n');
    w.write_all(line.as_bytes())
        .and_then(|()| w.flush())
        .map_err(|e| ClientError(format!("writing to the room: {e}")))
}

/// The longest line read from the coordinator. Its answers are pages, not trees, so a line past
/// this is a coordinator that is wrong, and the client must not hold it.
pub const MAX_RESPONSE_BYTES: usize = 64 << 20;

fn read_frame(reader: &mut BufReader<UnixStream>) -> std::io::Result<Option<Response>> {
    read_frame_within(reader, MAX_RESPONSE_BYTES)
}

fn read_frame_within(reader: &mut impl BufRead, limit: usize) -> std::io::Result<Option<Response>> {
    use std::io::Read;
    let mut line = Vec::new();
    let window = limit as u64 + 1;
    let n = reader.take(window).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') && n as u64 == window {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the room sent a line longer than {limit} bytes with no newline"),
        ));
    }
    let line = String::from_utf8_lossy(&line);
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(line)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coordinator_line_past_the_limit_is_an_error_not_a_buffer() {
        let frame = serde_json::to_string(&Response::Bye { why: "x".into() }).unwrap();
        let at = format!("{frame}\n");
        let got = read_frame_within(&mut at.as_bytes(), frame.len() + 1).unwrap();
        assert!(matches!(got, Some(Response::Bye { .. })));
        let endless = vec![b'x'; 4096];
        let e = read_frame_within(&mut &endless[..], 1024).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    }
}
