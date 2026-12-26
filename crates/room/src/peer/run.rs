//! A running peer: the TCP listener a box's links arrive at, the beacons that find the others, the
//! tick that says a link is still there, and the one door everything else uses.
//!
//! It is an object rather than a thread's private state because three other things reach it - the
//! coordinator's server to ship a message, the announce loop to dial a box that appeared, and the
//! tick to end a link that went quiet - and it tells nobody anything directly: what it learns is
//! pushed into the channel [`Peer::open`] answers with, and the coordinator acts on it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::peer::announce::{self, Beacon};
use crate::peer::beacon::{
    Asked, BeaconSocket, BeaconState, Cadence, OPEN_BACKOFF_MAX_MS, Sockets, Watch,
};
use crate::peer::cookie::Cookie;
use crate::peer::frame::{BlobChunk, MAX_LINE, PEER_PROTOCOL, PeerFrame};
use crate::peer::handshake::{Answerer, Dialer, Outcome, nonce};
use crate::peer::mesh::{Link, Mesh, PeerEvent, Tick};
use crate::peer::profile::{ProjectProfile, SeatProfile};

/// How long a dial may take before the box is treated as gone.
pub const DIAL: Duration = Duration::from_secs(3);
/// How long one write to a link may block. A peer that stopped reading is a peer whose link ends,
/// and it must not stop this box's clock.
pub const WRITE: Duration = Duration::from_secs(5);
/// How long a handshake may take. A dialler and its answer are four small frames; a connection that
/// has said nothing in this long is not a box peering, and it must not buy a thread and three
/// descriptors. The link itself has no read bound - silence between two boxes is normal.
pub const HANDSHAKE: Duration = Duration::from_secs(30);
/// How long the accept loop waits after a failed accept before trying again. A failure is not a
/// queue that drains: the box is out of descriptors or the listener is broken, and either is the
/// same a tenth of a second later. The sleep is what stops the loop burning a core on it.
pub const ACCEPT_BACKOFF_MS: u64 = 200;
/// The most seats one peer may publish. A hostile box that listed thousands is a memory leak, not
/// a roster.
pub const MAX_SEATS: usize = 64;
/// The most consent rows one peer may send. Each is two names and two flags, and a table past this
/// is a box saying everything, not a table this room needs.
pub const MAX_CONSENTS: usize = 512;
/// How many events may wait for the coordinator. Past it the oldest is dropped: a mesh whose
/// reader stopped is a link to end, not memory to spend.
pub const QUEUE: usize = 1_024;
/// How often a box an operator NAMED is dialled again while its link is down. The beacon finds a
/// box that appeared; a named box is one this box already knows the address of, so the wait is only
/// about not dialling a box that is off every second.
pub const NAMED_EVERY_MS: u64 = 10_000;
/// How many refusals a box keeps to show an operator: a link is refused for one of a few reasons,
/// and a list that grew would be a log with a lock on it.
pub const REFUSALS_KEPT: usize = 8;
/// Why a box says it is going, in the `Bye` of a coordinator that is stopping. The words are the
/// SENDER's box's - the far side renders them as *that box's* (`mac1 said goodbye: its coordinator
/// is stopping`), so they may not say *this box*.
pub const STOPPING: &str = "its coordinator is stopping";
/// The `Bye` on a connection a box gives up for the one the smaller name dialled: the far side
/// waits [`SETTLE`] for that link instead of calling the box away.
pub const REPLACED: &str = "this link is replaced by the one the smaller name dialled";
/// How long a box whose link was closed as [`REPLACED`] waits for the replacement before the far
/// box is called away.
pub const SETTLE: Duration = Duration::from_secs(5);

/// What a box needs to peer. The cookie decides whether it peers at all: a coordinator with no
/// cookie file has no peer object and runs exactly as it did before.
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// This box's host half - the pinned name every one of its seat ids carries.
    pub host: String,
    pub cookie: Cookie,
    /// The port a link arrives at; 0 lets the kernel pick, which a test uses.
    pub port: u16,
    /// Where the listener binds: `0.0.0.0` on a box, loopback in a test.
    pub bind: IpAddr,
    pub group: Ipv4Addr,
    pub group_port: u16,
    /// Say who this box is on the LAN. Off is a box that dials only the peers it was told to.
    pub announce: bool,
    /// The boxes this one was TOLD about, by address: `[peering] peers` in the box's own
    /// `leticode.toml`. They are dialled at open and redialled while their link is down, so a box
    /// that names its peers needs no beacon to find them.
    pub named: Vec<SocketAddr>,
    /// How often a named peer whose link is down is dialled again. A value rather than a constant
    /// so a test does not wait ten seconds to see the second attempt.
    pub named_every_ms: u64,
    /// How the beacon loop paces itself: when it stops believing its socket, and when it says so.
    pub beacon: Cadence,
    /// How the beacon socket is made - [`Sockets::real`] on every box, a test's own for an outage.
    pub sockets: Sockets,
    pub tick: Tick,
    /// Ack each filed `Message`, and hold a line for a box until it is acked. Off only for a
    /// test's stand-in for an older box.
    pub acks: bool,
}

impl PeerConfig {
    pub fn new(host: impl Into<String>, cookie: Cookie) -> PeerConfig {
        PeerConfig {
            host: host.into(),
            cookie,
            port: 0,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            group: announce::GROUP.parse().expect("the group is a literal"),
            group_port: announce::PORT,
            announce: true,
            named: Vec::new(),
            named_every_ms: NAMED_EVERY_MS,
            beacon: Cadence::default(),
            sockets: Sockets::real(),
            tick: Tick::default(),
            acks: true,
        }
    }

    /// A box as an older build runs it: no acks either way.
    pub fn without_acks(mut self) -> PeerConfig {
        self.acks = false;
        self
    }

    pub fn with_port(mut self, port: u16) -> PeerConfig {
        self.port = port;
        self
    }

    pub fn with_bind(mut self, bind: IpAddr) -> PeerConfig {
        self.bind = bind;
        self
    }

    pub fn at_group(mut self, group: Ipv4Addr, port: u16) -> PeerConfig {
        self.group = group;
        self.group_port = port;
        self
    }

    pub fn without_announce(mut self) -> PeerConfig {
        self.announce = false;
        self
    }

    /// The boxes an operator named: dialled at open, and again whenever their link is down.
    pub fn with_named(mut self, named: Vec<SocketAddr>) -> PeerConfig {
        self.named = named;
        self
    }

    pub fn named_every(mut self, every_ms: u64) -> PeerConfig {
        self.named_every_ms = every_ms.max(1);
        self
    }

    /// Pace the beacon loop, and make its socket, in a test's own words: the failure this survives
    /// is a send no network carries, which cannot be arranged on a real one.
    pub fn with_beacon(mut self, cadence: Cadence, sockets: Sockets) -> PeerConfig {
        self.beacon = cadence;
        self.sockets = sockets;
        self
    }

    pub fn with_tick(mut self, tick: Tick) -> PeerConfig {
        self.tick = tick;
        self
    }
}

/// One live link's writing half. The socket is cloned out of the reading thread so a message does
/// not wait for the reader to come round.
type Sender = Arc<Mutex<TcpStream>>;

/// A live link, and which one of them it is. A box that reconnects makes a second link while the
/// first one's reader may still be waking from its socket, and the reader of the OLD socket must not
/// take the new link down: the generation is what tells them apart. `preferred` is the connection
/// the smaller name dialled: when both boxes dial an away one at once, this is what makes them
/// keep the same one of the two instead of each ending on the other's and shutting it.
#[derive(Clone)]
struct Live {
    generation: u64,
    preferred: bool,
    /// The far side's handshake said it acks each `Message`.
    acks: bool,
    stream: Sender,
}

struct Inner {
    host: String,
    acks: bool,
    cookie: Cookie,
    port: u16,
    tick: Tick,
    /// How the beacon loop paces itself, and what makes its socket - see [`Cadence`].
    beacon: Cadence,
    sockets: Sockets,
    mesh: Mutex<Mesh>,
    links: Mutex<BTreeMap<String, Live>>,
    next_generation: AtomicU64,
    dialing: Mutex<BTreeSet<String>>,
    /// Boxes whose link was closed as [`REPLACED`], with the words to say if no link comes by the
    /// deadline: still up in the mesh, waiting for the connection the smaller name dialled.
    settling: Mutex<BTreeMap<String, (u64, String)>>,
    seats: Mutex<Vec<SeatProfile>>,
    /// This box's projects, as the mesh matches a peer's seat against them: the identity is read
    /// from git by the coordinator's owner and handed in here.
    projects: Mutex<Vec<ProjectProfile>>,
    /// What was last sent to each box, so a tick sends a profile list only when it changed.
    sent: Mutex<BTreeMap<String, Vec<SeatProfile>>>,
    events: SyncSender<PeerEvent>,
    stop: AtomicBool,
    dropped: AtomicU64,
    /// What this box's own beacon is doing now, for the status read.
    beacon_state: Mutex<BeaconState>,
    /// The last few refusals, for the person reading the log and for a banner: a box that will not
    /// speak to this one is a thing an operator needs named, not a silence.
    refusals: Mutex<Vec<String>>,
    /// The boxes whose handshake this build could not finish, by address, with the peering protocol
    /// each said. A redial at the same protocol gets the same sentence, so there is none until that
    /// box says a different number - see [`Refused`].
    refused: Mutex<Refused>,
    /// What keeps a peer's seat list: called with the frame's own list BEFORE the mesh answers that
    /// it holds them, so a coordinator stopped in between does not know a seat it had admitted.
    keep_seats: Mutex<Option<SeatsSink>>,
    /// Where a peer's blob chunk goes as its frame arrives.
    on_blob: Mutex<Option<BlobSink>>,
    /// The verbs this box answers for its peers, and what each peer said it answers.
    offers: Mutex<Vec<String>>,
    offered: Mutex<BTreeMap<String, Vec<String>>>,
    on_call: Mutex<Option<CallSink>>,
    /// Calls this box sent and waits on, by id.
    pending: Mutex<BTreeMap<u64, SyncSender<String>>>,
    next_call: AtomicU64,
    /// The addresses an operator named, and how often one whose link is down is dialled again.
    named: Vec<SocketAddr>,
    named_every_ms: u64,
}

/// Where a peer's seat list is written down, the moment it arrives.
pub type SeatsSink = Arc<dyn Fn(&str, &[SeatProfile]) + Send + Sync>;

/// The peers this box gave up on, and the protocol each was refused at.
#[derive(Default)]
struct Refused {
    boxes: BTreeMap<String, Option<u16>>,
}

/// Where a blob chunk a peer sent is handled, the moment it arrives: the coordinator stores it
/// before the message frame after it is filed, so a redelivery of the line finds the bytes.
pub type BlobSink = Arc<dyn Fn(BlobChunk) + Send + Sync>;

/// What answers a peer's `Call`: `(far host, verb, body)` to the reply's body. It may block, so
/// each call runs on its own thread and the link keeps reading.
pub type CallSink = Arc<dyn Fn(&str, &str, &str) -> String + Send + Sync>;

impl Refused {
    /// Would a dial at `proto` be the refusal that is already recorded for `key`? Yes while the box
    /// says the number it was refused on: nothing of this build changed since the last attempt.
    fn still(&self, key: &str, proto: Option<u16>) -> bool {
        self.boxes.get(key).is_some_and(|was| *was == proto)
    }

    /// Record a refusal, and answer whether it is NEWS: the same box at the same protocol was
    /// already said, and saying it again every two seconds is the noise this exists to end.
    fn note(&mut self, key: &str, proto: Option<u16>) -> bool {
        let news = !self.still(key, proto);
        self.boxes.insert(key.to_string(), proto);
        news
    }

    /// The box said another protocol, so the sentence about the old one is history.
    fn forget(&mut self, key: &str) {
        self.boxes.remove(key);
    }
}

impl Inner {
    fn now(&self) -> u64 {
        letibot_metrics::now_ms()
    }

    /// Keep what the beacon loop learned about its own sends: the status read's whole view of it.
    fn note_beacon_ok(&self, now: u64) {
        let mut st = self.beacon_state.lock().expect("the beacon state lock");
        st.ok = true;
        st.failed = 0;
        st.last_error.clear();
        st.last_ok_ms = now;
    }

    fn note_beacon_error(&self, why: &str) {
        let mut st = self.beacon_state.lock().expect("the beacon state lock");
        st.ok = false;
        st.failed += 1;
        st.last_error = why.to_string();
    }

    /// A link this box would not make, said on the log and kept for whoever asks.
    fn refused(&self, why: &str) {
        eprintln!("room: {why}");
        let mut kept = self.refusals.lock().expect("the refusals lock");
        kept.push(why.to_string());
        while kept.len() > REFUSALS_KEPT {
            kept.remove(0);
        }
    }

    /// Note that a link with the box at `key` was refused at peering protocol `proto`, and say it
    /// once: a box that cannot read this build's frames is not a thing a redial repairs.
    fn refused_link(&self, key: &str, proto: Option<u16>, why: &str) {
        if self
            .refused
            .lock()
            .expect("the refused lock")
            .note(key, proto)
        {
            self.refused(why);
        }
    }

    /// Should this box be dialled at this protocol? Not while it answered the last dial with a
    /// refusal at the same one; again as soon as it says another number.
    fn may_dial(&self, key: &str, proto: Option<u16>) -> bool {
        let mut refused = self.refused.lock().expect("the refused lock");
        if refused.still(key, proto) {
            return false;
        }
        refused.forget(key);
        true
    }

    fn announce_event(&self, event: PeerEvent) {
        if self.events.try_send(event).is_err() {
            // The coordinator's reader is behind. What is lost here is a roster note; the link
            // itself and the messages on it keep working, and the next `Up` re-sends the seats.
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Write a peer's seat list down before anything here says the box holds it. The copy is taken
    /// out of the lock first: it reaches the coordinator's chat store, and that lock is not held
    /// while a link's socket is read.
    fn keep_seats(&self, host: &str, seats: &[SeatProfile]) {
        let sink = self
            .keep_seats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink(host, seats);
        }
    }

    /// Answer a peer's call on a thread of its own: a handler may block for minutes (a queued
    /// start's wait), and the link's reader must keep reading pings meanwhile.
    fn answer_call(self: &Arc<Self>, far: &str, id: u64, verb: String, body: String) {
        let sink = self
            .on_call
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let offered = self.offers.lock().expect("the offers lock").contains(&verb);
        let inner = Arc::clone(self);
        let far = far.to_string();
        let _ = std::thread::Builder::new()
            .name(format!("peer-call-{id}"))
            .spawn(move || {
                let body = match sink {
                    Some(sink) if offered => sink(&far, &verb, &body),
                    _ => String::new(),
                };
                inner.ship(&far, &PeerFrame::Reply { id, body });
            });
    }

    /// Hand one chunk a peer sent to the sink that stores it, if this box has one.
    fn keep_blob(&self, chunk: BlobChunk) {
        let sink = self
            .on_blob
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink(chunk);
        }
    }

    /// Do what one beacon round asked: the log line, a new socket, and what the room is told.
    /// Nothing here may end the loop - a box that cannot reach the LAN is still a coordinator.
    fn beacon_asked(&self, asked: Asked, socket: &mut dyn BeaconSocket, group: &str) {
        for line in asked.log {
            eprintln!("room: {line}");
        }
        if asked.reopen {
            match socket.reopen() {
                Ok(()) => eprintln!("room: the beacon socket on {group} was opened again"),
                Err(e) => {
                    eprintln!("room: opening the beacon socket on {group} again failed ({e})")
                }
            }
        }
        if let Some(why) = asked.cut {
            self.announce_event(PeerEvent::BeaconCut { why });
        }
        if asked.back {
            self.announce_event(PeerEvent::BeaconBack);
        }
    }

    /// Write one frame to one box's link. A link that cannot take it ends: a box that stopped
    /// reading a ping will not read a message either.
    fn ship(&self, host: &str, frame: &PeerFrame) -> bool {
        let at = self
            .links
            .lock()
            .expect("the links lock")
            .get(host)
            .cloned();
        let Some(live) = at else {
            return false;
        };
        self.ship_on(host, &live, frame)
    }

    /// Write one frame on one particular link: a replaced link's socket is shut, so the write
    /// fails rather than reaching the link that replaced it.
    fn ship_on(&self, host: &str, live: &Live, frame: &PeerFrame) -> bool {
        let Ok(mut stream) = live.stream.lock() else {
            return false;
        };
        let mut line = frame.line();
        line.push('\n');
        match stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.flush())
        {
            Ok(()) => true,
            Err(e) => {
                drop(stream);
                self.unlinked(
                    host,
                    live.generation,
                    &format!("writing to {host} failed ({e})"),
                );
                false
            }
        }
    }

    /// The one place a link becomes live: the socket is filed for writing, the mesh says so, and
    /// this box says what its seats are on. A link the far side also dialled at the same moment is
    /// resolved by `preferred`: both boxes keep the connection the smaller name dialled.
    #[cfg(test)]
    fn linked(&self, host: &str, addr: SocketAddr, stream: TcpStream) -> u64 {
        self.linked_by(host, addr, stream, true, true)
            .expect("a preferred link is never refused")
    }

    fn linked_by(
        &self,
        host: &str,
        addr: SocketAddr,
        stream: TcpStream,
        preferred: bool,
        acks: bool,
    ) -> Option<u64> {
        let now = self.now();
        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst);
        // The preferred check and the insert are one critical section: checked apart, a
        // non-preferred link could pass its check, the preferred one land, and the non-preferred
        // one then replace it - this box on one socket and the far box on the other.
        let previous = {
            let mut links = self.links.lock().expect("the links lock");
            // Checked under the lock `stop` takes after setting the flag: a handshake that ends
            // after the stop must not leave a link a stopped box never closes.
            if self.stop.load(Ordering::SeqCst) {
                drop(links);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return None;
            }
            if let Some(existing) = links.get(host)
                && existing.preferred
                && !preferred
            {
                eprintln!(
                    "room: {host} link #{} stays, the one the smaller name dialled; another \
                     connection was refused",
                    existing.generation
                );
                drop(links);
                say_replaced(&stream);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return None;
            }
            links.insert(
                host.to_string(),
                Live {
                    generation,
                    preferred,
                    acks,
                    stream: Arc::new(Mutex::new(stream)),
                },
            )
        };
        // The link this one REPLACES is shut down here, and that is the whole of this box's
        // descriptor budget: a box that reconnects while its old socket is still open (both ends
        // dial at once, and a reconnect is the same race) leaves the old reader blocked on a
        // socket nobody closes. Its two clones and its thread stayed for the life of the
        // coordinator - 53 rounds of `EMFILE, left the link unread` in the Mac's log.
        let settled = self
            .settling
            .lock()
            .expect("the settling lock")
            .remove(host)
            .is_some();
        let previous_live = previous.is_some() || settled;
        // Which socket each box keeps after a race is what two boxes can disagree on: said here so
        // both logs name the generations.
        if let Some(previous) = &previous {
            eprintln!(
                "room: {host} link #{} replaced by #{generation} (preferred: {} -> {preferred})",
                previous.generation, previous.preferred
            );
        }
        if let Some(previous) = previous
            && let Ok(old) = previous.stream.lock()
        {
            // Only the race's loser is told to wait: a like-for-like replacement promises nothing.
            if preferred && !previous.preferred {
                say_replaced(&old);
            }
            let _ = old.shutdown(std::net::Shutdown::Both);
        }
        // A replaced link is a new socket too: what was written on the old one may not have been
        // read, so it is announced like a first link and the room ships what is still owed.
        let event = self
            .mesh
            .lock()
            .expect("the mesh lock")
            .up(host, addr, now)
            .or_else(|| {
                previous_live.then(|| PeerEvent::Up {
                    host: host.to_string(),
                })
            });
        // The seats go out on every new link, before the `Up` is announced: a box that has just
        // heard of this one should be able to introduce the seats in the same breath.
        let seats = self.seats.lock().expect("the seats lock").clone();
        self.sent
            .lock()
            .expect("the sent lock")
            .insert(host.to_string(), seats.clone());
        self.ship(host, &PeerFrame::Profiles { seats });
        let verbs = self.offers.lock().expect("the offers lock").clone();
        if !verbs.is_empty() {
            self.ship(host, &PeerFrame::Offers { verbs });
        }
        if let Some(event) = event {
            self.announce_event(event);
            // And what the FAR box holds, said again: after a `Down` the last list it sent is all
            // this box knows, and a reconnect whose list did not change would otherwise never mark
            // its seats here again.
            let known = self.mesh.lock().expect("the mesh lock").known_seats(host);
            if !known.is_empty() {
                self.announce_event(PeerEvent::Profiles {
                    host: host.to_string(),
                    seats: known,
                });
            }
        }
        generation.into()
    }

    /// Drop whatever link is filed under `host`, shutting its socket, and mark the box away. A box
    /// that restarted on another port has no link under the old one any more.
    fn drop_link(&self, host: &str, why: &str) {
        let live = self.links.lock().expect("the links lock").remove(host);
        if let Some(live) = live
            && let Ok(stream) = live.stream.lock()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.sent.lock().expect("the sent lock").remove(host);
        let event = self.mesh.lock().expect("the mesh lock").down(host, why);
        if let Some(event) = event {
            self.announce_event(event);
        }
    }

    /// A beacon from another box: it says where that box's coordinator listens, and a box that
    /// restarted on another port is not the link filed under the old one. The old socket may still
    /// look alive for a tick window; keeping it would ship a held line into nothing.
    fn saw_beacon(&self, host: &str, addr: SocketAddr, now: u64) {
        let old = {
            let mut mesh = self.mesh.lock().expect("the mesh lock");
            let old = mesh
                .link(host)
                .map(|l| l.addr.port())
                .filter(|port| *port != addr.port());
            mesh.touching(host, addr, now);
            old
        };
        let Some(old) = old else { return };
        let why = format!(
            "{host} is on port {} now (it was {old}) - its old link is dropped",
            addr.port()
        );
        eprintln!("room: {why}");
        self.drop_link(host, &why);
    }

    /// A link ended. `generation` is the link that ended: one that has since been replaced by a
    /// reconnect says nothing, because the box is not away - it came back.
    fn unlinked(&self, host: &str, generation: u64, why: &str) {
        self.unlinked_as(host, generation, why, false);
    }

    /// `replaced` is a link the far box closed as [`REPLACED`]: its preferred link is on the way,
    /// so the box stays up for [`SETTLE`] and is called away only if that link never comes.
    fn unlinked_as(&self, host: &str, generation: u64, why: &str, replaced: bool) {
        {
            let mut links = self.links.lock().expect("the links lock");
            match links.get(host) {
                Some(live) if live.generation == generation => {
                    links.remove(host);
                    if replaced && !self.stop.load(Ordering::SeqCst) {
                        eprintln!(
                            "room: {host} link #{generation} was replaced on the far side; waiting \
                             for its link"
                        );
                        let deadline = self.now().saturating_add(SETTLE.as_millis() as u64);
                        self.settling
                            .lock()
                            .expect("the settling lock")
                            .insert(host.to_string(), (deadline, why.to_string()));
                        return;
                    }
                }
                Some(live) => {
                    eprintln!(
                        "room: {host} link #{generation} ended ({why}); link #{} stays",
                        live.generation
                    );
                    return;
                }
                None => {}
            }
        }
        self.sent.lock().expect("the sent lock").remove(host);
        let event = self.mesh.lock().expect("the mesh lock").down(host, why);
        if let Some(event) = event {
            self.announce_event(event);
        }
    }
}

/// The link to one box as it is now. Frames shipped through it go over that one socket in order,
/// and none go once it is replaced, so a later frame never overtakes an earlier one.
pub struct LinkWriter {
    inner: Arc<Inner>,
    host: String,
    live: Live,
}

impl LinkWriter {
    /// `false` is *not sent*: the link died or was replaced, and nothing after this should go.
    pub fn ship(&self, frame: PeerFrame) -> bool {
        self.inner.ship_on(&self.host, &self.live, &frame)
    }

    /// Do both ends of this link ack messages?
    pub fn acks(&self) -> bool {
        self.inner.acks && self.live.acks
    }
}

/// This box's peering, as everything outside it holds it.
#[derive(Clone)]
pub struct Peer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("host", &self.inner.host)
            .field("port", &self.inner.port)
            .finish()
    }
}

impl Peer {
    /// Bind the link listener, start the three threads - accept, tick, announce - and answer with
    /// the peer and the one channel it says anything on.
    pub fn open(cfg: PeerConfig) -> std::io::Result<(Peer, Receiver<PeerEvent>)> {
        // Before the listener, because everything that follows spends descriptors.
        if let Some((was, now)) = raise_fd_limit() {
            eprintln!(
                "room: file descriptors raised from {} to {}, the hard limit - a link is \
                 {LINK_FDS} and every session on this box is one more",
                fd_words(was),
                fd_words(now)
            );
        }
        let listener = TcpListener::bind(SocketAddr::new(cfg.bind, cfg.port))?;
        let port = listener.local_addr()?.port();
        let (tx, rx) = sync_channel(QUEUE.max(1));
        let peer = Peer {
            inner: Arc::new(Inner {
                host: cfg.host,
                acks: cfg.acks,
                cookie: cfg.cookie,
                port,
                tick: cfg.tick,
                beacon: cfg.beacon,
                sockets: cfg.sockets,
                mesh: Mutex::new(Mesh::new(cfg.tick)),
                links: Mutex::new(BTreeMap::new()),
                next_generation: AtomicU64::new(1),
                dialing: Mutex::new(BTreeSet::new()),
                settling: Mutex::new(BTreeMap::new()),
                seats: Mutex::new(Vec::new()),
                projects: Mutex::new(Vec::new()),
                sent: Mutex::new(BTreeMap::new()),
                events: tx,
                stop: AtomicBool::new(false),
                dropped: AtomicU64::new(0),
                beacon_state: Mutex::new(BeaconState::default()),
                refusals: Mutex::new(Vec::new()),
                refused: Mutex::new(Refused::default()),
                keep_seats: Mutex::new(None),
                on_blob: Mutex::new(None),
                offers: Mutex::new(Vec::new()),
                offered: Mutex::new(BTreeMap::new()),
                on_call: Mutex::new(None),
                pending: Mutex::new(BTreeMap::new()),
                next_call: AtomicU64::new(1),
                named: cfg.named,
                named_every_ms: cfg.named_every_ms,
            }),
        };
        peer.spawn_accept(listener);
        peer.spawn_tick();
        if cfg.announce {
            peer.spawn_announce(cfg.group, cfg.group_port);
        }
        peer.spawn_named();
        Ok((peer, rx))
    }

    pub fn host(&self) -> &str {
        &self.inner.host
    }

    /// What to do with a peer's seat list as its frame arrives, before the mesh is told it holds
    /// them: the coordinator keeps the list in its store, so nothing depends on the event behind it
    /// being drained before the process stops.
    pub fn on_seats(&self, sink: SeatsSink) {
        *self
            .inner
            .keep_seats
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// What to do with a blob chunk as its frame arrives, before the message that names it: the
    /// coordinator stores the bytes there, so the line it files can keep its attachment.
    pub fn on_blob(&self, sink: BlobSink) {
        *self.inner.on_blob.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// Answer `verbs` for the peers, through `sink`, and tell every live link so. An empty list
    /// stops offering.
    pub fn offer(&self, verbs: Vec<String>, sink: CallSink) {
        *self.inner.on_call.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        *self.inner.offers.lock().expect("the offers lock") = verbs.clone();
        let hosts: Vec<String> = self
            .inner
            .links
            .lock()
            .expect("the links lock")
            .keys()
            .cloned()
            .collect();
        for host in hosts {
            self.inner.ship(
                &host,
                &PeerFrame::Offers {
                    verbs: verbs.clone(),
                },
            );
        }
    }

    /// The live peers that said they answer `verb`, by name.
    pub fn offering(&self, verb: &str) -> Vec<String> {
        let offered = self.inner.offered.lock().expect("the offered lock").clone();
        offered
            .into_iter()
            .filter(|(h, verbs)| verbs.iter().any(|v| v == verb) && self.alive(h))
            .map(|(h, _)| h)
            .collect()
    }

    /// Send `verb` to `host` and wait for its reply. An error is the far box away, the link gone
    /// before it answered, `within` passing, or the verb not served there (an empty reply).
    pub fn call(
        &self,
        host: &str,
        verb: &str,
        body: &str,
        within: Duration,
    ) -> Result<String, String> {
        let id = self.inner.next_call.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = sync_channel(1);
        self.inner
            .pending
            .lock()
            .expect("the pending lock")
            .insert(id, tx);
        let forget = || {
            self.inner
                .pending
                .lock()
                .expect("the pending lock")
                .remove(&id);
        };
        let frame = PeerFrame::Call {
            id,
            verb: verb.to_string(),
            body: body.to_string(),
        };
        if !self.ship(host, frame) {
            forget();
            return Err(format!("no link to {host}"));
        }
        let deadline = std::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                forget();
                return Err(format!(
                    "{host} did not answer `{verb}` within {}s",
                    within.as_secs()
                ));
            }
            // Short slices, so a link that drops mid-call is noticed rather than waited out.
            match rx.recv_timeout(left.min(Duration::from_millis(250))) {
                Ok(body) if body.is_empty() => {
                    return Err(format!("{host} does not serve `{verb}`"));
                }
                Ok(body) => return Ok(body),
                Err(_) if !self.alive(host) => {
                    forget();
                    return Err(format!("the link to {host} went down before it answered"));
                }
                Err(_) => {}
            }
        }
    }

    /// The TCP port links arrive at: what a beacon carries, and what a peer must be told.
    pub fn port(&self) -> u16 {
        self.inner.port
    }

    /// Every box this box knows of, linked or away: what `letibot rooms status` prints.
    pub fn links(&self) -> Vec<Link> {
        self.inner.mesh.lock().expect("the mesh lock").rows()
    }

    /// What this box's own beacon is doing, for the same status read.
    pub fn beacon_state(&self) -> BeaconState {
        self.inner
            .beacon_state
            .lock()
            .expect("the beacon state lock")
            .clone()
    }

    pub fn tick(&self) -> Tick {
        self.inner.tick
    }

    /// Where a peer on this host would dial this one, for a test and for a box with one interface.
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.inner.port)
    }

    /// What this box's seats are on, which every live link is told when it changes.
    pub fn publish(&self, seats: Vec<SeatProfile>) {
        let mut mine = self.inner.seats.lock().expect("the seats lock");
        if *mine == seats {
            return;
        }
        *mine = seats;
    }

    pub fn seats(&self) -> Vec<SeatProfile> {
        self.inner.seats.lock().expect("the seats lock").clone()
    }

    /// What this box's projects are, by repository identity: what a peer's seat is matched against
    /// before anybody is introduced.
    pub fn publish_projects(&self, projects: Vec<ProjectProfile>) {
        let mut mine = self.inner.projects.lock().expect("the projects lock");
        if *mine == projects {
            return;
        }
        *mine = projects;
    }

    /// The project here that is the repository `identity` names, when this box has one and it has
    /// not opted out of being introduced.
    pub fn project_of(&self, identity: &str) -> Option<ProjectProfile> {
        self.inner
            .projects
            .lock()
            .expect("the projects lock")
            .iter()
            .find(|p| p.introduce && !p.identity.is_empty() && p.identity.as_str() == identity)
            .cloned()
    }

    /// Every project this box published, whatever its `introduce` says: what a room is matched
    /// against when the question is which rooms a link may write into rather than who is told.
    pub fn projects(&self) -> Vec<ProjectProfile> {
        self.inner
            .projects
            .lock()
            .expect("the projects lock")
            .clone()
    }

    /// What `host` last said its seats were, linked or away: the list its own link carried.
    pub fn announced_by(&self, host: &str) -> Vec<SeatProfile> {
        self.inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .known_seats(host)
    }

    /// Every seat a live peer holds: the mesh's half of a roster.
    pub fn peer_seats(&self) -> Vec<SeatProfile> {
        self.inner.mesh.lock().expect("the mesh lock").seats()
    }

    /// Every seat of every box this one knows of, each with whether its box is linked now: what a
    /// roster draws, where an away box's seats stay in the list and lose only their being here.
    pub fn seats_with_state(&self) -> Vec<(SeatProfile, bool)> {
        self.inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .seats_with_state()
    }

    /// The seat with this id, on the box that holds it - and only while that box is linked.
    pub fn seat(&self, id: &str) -> Option<SeatProfile> {
        self.inner.mesh.lock().expect("the mesh lock").seat(id)
    }

    pub fn holds(&self, id: &str) -> bool {
        self.seat(id).is_some()
    }

    pub fn alive(&self, host: &str) -> bool {
        self.inner.mesh.lock().expect("the mesh lock").alive(host)
    }

    /// The current link's two ends, this box's then the far box's: two boxes agree on a link when
    /// each one's pair is the other's reversed.
    pub fn link_ends(&self, host: &str) -> Option<(SocketAddr, SocketAddr)> {
        let live = self
            .inner
            .links
            .lock()
            .expect("the links lock")
            .get(host)
            .cloned()?;
        let stream = live.stream.lock().ok()?;
        Some((stream.local_addr().ok()?, stream.peer_addr().ok()?))
    }

    /// The link to `host` as it is now, when it is up.
    pub fn link_writer(&self, host: &str) -> Option<LinkWriter> {
        if !self.alive(host) {
            return None;
        }
        let live = self
            .inner
            .links
            .lock()
            .expect("the links lock")
            .get(host)
            .cloned()?;
        Some(LinkWriter {
            inner: Arc::clone(&self.inner),
            host: host.to_string(),
            live,
        })
    }

    /// Do this box and `host`'s live link both ack messages? Without it a line counts as delivered
    /// once written, as an older box expects.
    pub fn acks(&self, host: &str) -> bool {
        self.inner.acks
            && self
                .inner
                .links
                .lock()
                .expect("the links lock")
                .get(host)
                .is_some_and(|l| l.acks)
    }

    /// Has `host` said what its seats are - the announcement its coordinator makes as it comes up?
    /// `alive` is the socket, and a coordinator that is restarting holds one open for a moment
    /// before it says anything. Until this is true the far side cannot answer whether a seat id of
    /// its own is real, which is the difference between *nobody* and *not answering*.
    pub fn announced(&self, host: &str) -> bool {
        self.inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .link(host)
            .is_some_and(|l| l.announced)
    }

    /// Why `host` is away, in the words the operator reads - the far side's own for a `Bye`.
    pub fn why(&self, host: &str) -> String {
        self.inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .link(host)
            .map(|l| l.why.clone())
            .unwrap_or_default()
    }

    /// The hosts whose links are up, and the ones known and not answering.
    pub fn up(&self) -> Vec<String> {
        self.inner.mesh.lock().expect("the mesh lock").live()
    }

    pub fn away(&self) -> Vec<String> {
        self.inner.mesh.lock().expect("the mesh lock").away()
    }

    /// Send one frame to one box, if its link is up. `false` is *nothing was sent*: no link, or a
    /// link that just died trying.
    pub fn ship(&self, host: &str, frame: PeerFrame) -> bool {
        if !self.alive(host) {
            return false;
        }
        self.inner.ship(host, &frame)
    }

    /// Dial a box this one was told about - by a beacon, or by an operator who named it.
    pub fn connect_at(&self, addr: SocketAddr) {
        if self.inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            if let Err(e) = dial(&inner, addr, None) {
                eprintln!("room: dialling {addr} failed ({e})");
            }
        });
    }

    /// The clock's round, for a test that must not wait twenty seconds for a link to be called
    /// away. The thread does this on its own every tick.
    pub fn tick_once(&self) -> Vec<PeerEvent> {
        let now = self.inner.now();
        let mut out = Vec::new();
        // A box whose replacement link never came is away after all.
        let lapsed: Vec<(String, String)> = {
            let mut settling = self.inner.settling.lock().expect("the settling lock");
            let lapsed: Vec<String> = settling
                .iter()
                .filter(|(_, (deadline, _))| now >= *deadline)
                .map(|(host, _)| host.clone())
                .collect();
            lapsed
                .into_iter()
                .filter_map(|h| settling.remove(&h).map(|(_, why)| (h, why)))
                .collect()
        };
        for (host, why) in lapsed {
            let linked = self
                .inner
                .links
                .lock()
                .expect("the links lock")
                .contains_key(&host);
            if !linked
                && let Some(event) = self
                    .inner
                    .mesh
                    .lock()
                    .expect("the mesh lock")
                    .down(&host, &why)
            {
                out.push(event);
            }
        }
        for host in self.up() {
            self.inner.ship(&host, &PeerFrame::Ping { at: now });
            let seats = self.inner.seats.lock().expect("the seats lock").clone();
            let stale = self
                .inner
                .sent
                .lock()
                .expect("the sent lock")
                .get(&host)
                .is_none_or(|sent| *sent != seats);
            if stale {
                self.inner
                    .sent
                    .lock()
                    .expect("the sent lock")
                    .insert(host.clone(), seats.clone());
                self.inner.ship(&host, &PeerFrame::Profiles { seats });
            }
        }
        let down = self
            .inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .tick_round(now);
        for event in down {
            if let PeerEvent::Down { host, .. } = &event {
                // The socket goes too: a reader still blocked on a box the tick called away would
                // hold a descriptor and a thread for as long as the far side is silent.
                let live = self
                    .inner
                    .links
                    .lock()
                    .expect("the links lock")
                    .remove(host);
                if let Some(live) = live
                    && let Ok(stream) = live.stream.lock()
                {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                self.inner.sent.lock().expect("the sent lock").remove(host);
            }
            out.push(event);
        }
        out
    }

    /// Stop announcing, stop dialling, and close every link. A stopped peer says nothing to
    /// anybody and takes nothing; the coordinator is going away.
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let links: Vec<(String, Live)> = self
            .inner
            .links
            .lock()
            .expect("the links lock")
            .iter()
            .map(|(h, live)| (h.clone(), live.clone()))
            .collect();
        for (host, live) in links {
            if let Ok(mut stream) = live.stream.lock() {
                let mut line = PeerFrame::Bye {
                    why: STOPPING.to_string(),
                }
                .line();
                line.push('\n');
                let _ = stream.write_all(line.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            self.inner
                .unlinked(&host, live.generation, "this box stopped peering");
        }
    }

    /// How many events were dropped for want of a reader - a number a mesh pane can say.
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// The last few links this box would not make, in the words the operator reads: a wrong
    /// cookie, a protocol neither side speaks. Newest last, oldest dropped.
    pub fn refusals(&self) -> Vec<String> {
        self.inner
            .refusals
            .lock()
            .expect("the refusals lock")
            .clone()
    }

    fn spawn_accept(&self, listener: TcpListener) {
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            let mut said = false;
            for stream in listener.incoming() {
                if inner.stop.load(Ordering::SeqCst) {
                    break;
                }
                let stream = match stream {
                    Ok(stream) => {
                        said = false;
                        stream
                    }
                    Err(e) => {
                        // An accept that fails fails AT ONCE - a box out of descriptors will not
                        // have one a microsecond later - so this loop waits the round out
                        // instead of spinning on it, and says the fact once per episode: a link
                        // is three descriptors and the Mac started this process at 256.
                        if !said {
                            said = true;
                            eprintln!(
                                "room: this box cannot take a link ({e}); trying again every \
                                 {ACCEPT_BACKOFF_MS} ms"
                            );
                        }
                        std::thread::sleep(Duration::from_millis(ACCEPT_BACKOFF_MS));
                        continue;
                    }
                };
                let inner = Arc::clone(&inner);
                std::thread::spawn(move || {
                    if let Err(e) = run_link(&inner, stream, Dialed::In) {
                        eprintln!("room: a box that dialled this one left the link unread ({e})");
                    }
                });
            }
        });
    }

    fn spawn_tick(&self) {
        let peer = self.clone();
        let every = self.inner.tick.every_ms.max(50);
        std::thread::spawn(move || {
            while !peer.inner.stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(every));
                if peer.inner.stop.load(Ordering::SeqCst) {
                    break;
                }
                for event in peer.tick_once() {
                    peer.inner.announce_event(event);
                }
            }
        });
    }

    /// Say this box is here, every `every_ms`, and survive a socket that cannot: a box started
    /// before its network is up keeps a datagram socket the kernel never routes, and a coordinator
    /// cut off in silence is worse than a noisy log. This loop never ends: an open that fails is
    /// tried again on a backoff capped at half a minute, and a LAN whose interfaces changed has its
    /// socket bound again - macOS keeps sending without an error after a sleep, to nobody.
    fn spawn_announce(&self, group: Ipv4Addr, port: u16) {
        let peer = self.clone();
        let cadence = self.inner.beacon;
        let sockets = self.inner.sockets.clone();
        std::thread::spawn(move || {
            let group_name = group.to_string();
            let beacon = Beacon::new(peer.host(), peer.port());
            let probe_every = cadence
                .every_ms
                .saturating_mul(5)
                .max(cadence.every_ms)
                .max(1);
            let mut wait_open = cadence.every_ms.max(1);
            let mut open_said: Option<String> = None;
            let mut socket: Option<Box<dyn BeaconSocket>> = None;
            // The interface signature the socket was opened under, and the last change already said.
            let mut applied: Option<String> = None;
            let mut said_sig: Option<String> = None;
            let mut watch = Watch::new(cadence);
            let mut due = 0u64;
            let mut next_probe = 0u64;
            while !peer.inner.stop.load(Ordering::SeqCst) {
                let now = peer.inner.now();
                if socket.is_none() {
                    match sockets.open(group, port) {
                        Ok(fresh) => {
                            if let Some(why) = open_said.take() {
                                eprintln!(
                                    "room: the beacon socket on {group_name} is open again (it \
                                     failed with {why})"
                                );
                            }
                            applied = fresh.signature();
                            said_sig = None;
                            socket = Some(fresh);
                            due = 0;
                            next_probe = now.saturating_add(probe_every);
                            wait_open = cadence.every_ms.max(1);
                        }
                        Err(e) => {
                            let why = e.to_string();
                            peer.inner.note_beacon_error(&why);
                            if open_said.as_deref() != Some(why.as_str()) {
                                eprintln!(
                                    "room: this box cannot open a beacon socket on {group_name} \
                                     ({why}) - trying again every {wait_open} ms up to \
                                     {OPEN_BACKOFF_MAX_MS} ms"
                                );
                                open_said = Some(why);
                            }
                            let until = now.saturating_add(wait_open);
                            wait_open = wait_open.saturating_mul(2).min(OPEN_BACKOFF_MAX_MS);
                            nap(&peer.inner.stop, until.saturating_sub(peer.inner.now()));
                            continue;
                        }
                    }
                }
                let Some(sock) = socket.as_mut() else {
                    continue;
                };
                // A LAN whose addresses changed is a LAN this socket was not bound for.
                if now >= next_probe {
                    next_probe = now.saturating_add(probe_every);
                    if let Some(observed) = sock.signature()
                        && applied.as_deref() != Some(observed.as_str())
                    {
                        match sock.reopen() {
                            Ok(()) => {
                                eprintln!(
                                    "room: the LAN interfaces changed ({}) - the beacon socket on \
                                     {group_name} was opened again",
                                    changed_words(applied.as_deref(), &observed)
                                );
                                applied = Some(observed);
                                said_sig = None;
                            }
                            Err(e) => {
                                let why = format!(
                                    "the LAN interfaces changed ({}) but opening the beacon \
                                     socket on {group_name} again failed ({e}); trying again in \
                                     {probe_every} ms",
                                    changed_words(applied.as_deref(), &observed)
                                );
                                if said_sig.as_deref() != Some(observed.as_str()) {
                                    eprintln!("room: {why}");
                                    said_sig = Some(observed);
                                }
                            }
                        }
                    }
                }
                let now = peer.inner.now();
                if now >= due {
                    due = now.saturating_add(cadence.every_ms);
                    let linked = peer.up().len();
                    let said = sock.announce(&beacon);
                    match &said {
                        Ok(_) => peer.inner.note_beacon_ok(now),
                        Err(e) => peer.inner.note_beacon_error(&e.to_string()),
                    }
                    let asked = match &said {
                        Ok(_) => watch.sent(now, &group_name),
                        Err(e) => watch.failed(now, &group_name, &e.to_string(), linked),
                    };
                    peer.inner.beacon_asked(asked, &mut **sock, &group_name);
                }
                let heard = match sock.hear() {
                    Ok(Some((beacon, from))) => Some((beacon, from)),
                    Ok(None) => None,
                    Err(e) => {
                        // A socket that cannot be read from is the same outage as one that cannot
                        // send, and only a new socket ends either.
                        let why = format!("reading it: {e}");
                        let now = peer.inner.now();
                        peer.inner.note_beacon_error(&why);
                        let asked = watch.failed(now, &group_name, &why, peer.up().len());
                        peer.inner.beacon_asked(asked, &mut **sock, &group_name);
                        // A read that fails at once would spin this loop: wait out the beat.
                        let rest = due.saturating_sub(now).clamp(50, cadence.every_ms.max(50));
                        nap(&peer.inner.stop, rest);
                        None
                    }
                };
                let Some((beacon, from)) = heard else {
                    continue;
                };
                if beacon.host == peer.host() {
                    continue;
                }
                let addr = beacon.at(from);
                peer.inner.saw_beacon(&beacon.host, addr, peer.inner.now());
                if peer.alive(&beacon.host) {
                    continue;
                }
                // A box whose handshake failed at this protocol is not dialled again at it: the next
                // dial gets the same sentence, and the operator was told once. Its beacon saying
                // another number is the one thing that makes this box worth dialling again.
                if !peer.inner.may_dial(&beacon.host, beacon.proto) {
                    continue;
                }
                // One dial at a time per box: beacons arrive every two seconds, and a box that is
                // refusing the cookie would otherwise be dialled for ever. A box that is away is
                // dialled on every beacon from it, whichever name is smaller: both may dial at
                // once, and `linked_by` keeps the connection the smaller name dialled on both
                // boxes rather than each ending on the other's.
                if !peer
                    .inner
                    .dialing
                    .lock()
                    .expect("the dialing lock")
                    .insert(beacon.host.clone())
                {
                    continue;
                }
                let inner = Arc::clone(&peer.inner);
                let host = beacon.host.clone();
                std::thread::spawn(move || {
                    if let Err(e) = dial(&inner, addr, Some(&host)) {
                        eprintln!("room: dialling {host} at {addr} failed ({e})");
                    }
                    inner
                        .dialing
                        .lock()
                        .expect("the dialing lock")
                        .remove(&host);
                });
            }
        });
    }

    /// Dial the boxes an operator NAMED, and keep doing it while their link is down. This is the
    /// half of peering that does not need a beacon at all: a box whose `[peering] peers` names the
    /// address of the other has it before anything is heard on the LAN, and a beacon that cannot
    /// get out (a Mac whose Local Network permission was never granted) costs it nothing.
    ///
    /// It is a thread of its own rather than a round of the announce loop: a box that names its
    /// peers keeps dialling them even while the beacon is failing or being opened again.
    fn spawn_named(&self) {
        if self.inner.named.is_empty() {
            return;
        }
        let peer = self.clone();
        std::thread::spawn(move || {
            while !peer.inner.stop.load(Ordering::SeqCst) {
                peer.dial_named();
                // The wait is the flag's, so a stop does not sit out ten seconds in a sleeping
                // thread nobody joins.
                let until = peer.inner.now().saturating_add(peer.inner.named_every_ms);
                while !peer.inner.stop.load(Ordering::SeqCst) && peer.inner.now() < until {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }

    /// One round: every named address with no live link is dialled, once. `holder_of` is what makes
    /// a link already up not dialled again - the name it is filed under is the handshake's, so an
    /// operator does not have to know it.
    fn dial_named(&self) {
        for addr in self.inner.named.clone() {
            let up = self
                .inner
                .mesh
                .lock()
                .expect("the mesh lock")
                .holder_of(addr)
                .is_some();
            if up {
                continue;
            }
            let key = addr.to_string();
            if !self
                .inner
                .dialing
                .lock()
                .expect("the dialing lock")
                .insert(key.clone())
            {
                continue;
            }
            let inner = Arc::clone(&self.inner);
            std::thread::spawn(move || {
                // A named box's handshake is keyed by its address: the operator named no name, and
                // the refusal a wrong cookie earns names the address that would not answer. Only a
                // dial that FAILS to connect is said here - the handshake says its own refusal,
                // once - and it is said once per run, because this thread tries every ten seconds
                // and a box that is off is not news ten seconds later.
                if let Err(e) = dial(&inner, addr, None) {
                    inner.refused_link(
                        &key,
                        None,
                        &format!("dialling the named peer at {addr} failed ({e})"),
                    );
                }
                inner.dialing.lock().expect("the dialing lock").remove(&key);
            });
        }
    }
}

/// Which end of a link this is: the box that dialled, or the box that was dialled.
enum Dialed {
    In,
    Out(SocketAddr, Option<String>),
}

/// What one live link costs its box: the accepted (or dialled) socket, and the reader's and the
/// writer's clones of it. A session's own connection is one more, and so is every job's.
pub const LINK_FDS: u64 = 3;

/// Raise this process's soft descriptor limit to its hard one, answering `(was, now)` when that
/// changed anything. The soft limit is the one that matters and it is not the one a person thinks
/// about: launchd starts a Mac's coordinator at 256, the hard limit there is thousands, and a box
/// that ran out answered `EMFILE` on every link it accepted and could not say why.
pub fn raise_fd_limit() -> Option<(libc::rlim_t, libc::rlim_t)> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a live rlimit this call fills in; RLIMIT_NOFILE is a constant of the
    // platform and the call writes nothing else.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return None;
    }
    let was = lim.rlim_cur;
    if lim.rlim_cur >= lim.rlim_max {
        return None;
    }
    let ask = libc::rlimit {
        rlim_cur: lim.rlim_max,
        rlim_max: lim.rlim_max,
    };
    // SAFETY: as above. An unprivileged process may raise its soft limit up to the hard one, and a
    // refusal leaves the limit where it was - so a `None` here is the truth.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &ask) } != 0 {
        return None;
    }
    // Read it back rather than assume what the kernel accepted.
    let mut after = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: as above.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut after) } != 0
        || after.rlim_cur <= lim.rlim_cur
    {
        return None;
    }
    Some((was, after.rlim_cur))
}

/// A descriptor limit in the words a person reads: the hard limit of a Mac is `unlimited`, and the
/// number behind it is not what anybody wants in a log line. `rlim_t` itself, because it is `u64`
/// here and a cast from it would be one clippy refuses as useless on the platform it is equal on.
pub fn fd_words(n: libc::rlim_t) -> String {
    if n == libc::RLIM_INFINITY {
        "unlimited".to_string()
    } else {
        n.to_string()
    }
}

/// Dial one box and run the link until it ends. `host` is the name its beacon gave, when a beacon
/// is what asked for the dial: it is what the refusal names, and the address is what stops the
/// redial.
fn dial(inner: &Arc<Inner>, addr: SocketAddr, host: Option<&str>) -> std::io::Result<()> {
    let stream = TcpStream::connect_timeout(&addr, DIAL)?;
    run_link(inner, stream, Dialed::Out(addr, host.map(str::to_string)))
}

/// The link's whole life: the handshake, then every frame until the far side goes.
fn run_link(inner: &Arc<Inner>, stream: TcpStream, how: Dialed) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE))?;
    // The handshake is bounded and the link is not: a box that dials and then says nothing used to
    // hold a thread and three descriptors for the life of the coordinator, and a port that has
    // gone quiet is a connection, not a link. Cleared below, because an idle link is a link.
    stream.set_read_timeout(Some(HANDSHAKE))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream.try_clone()?;
    let by_us = matches!(how, Dialed::Out(..));
    let up = match how {
        Dialed::In => answer_handshake(inner, &mut reader, &mut writer)?,
        Dialed::Out(addr, host) => dial_handshake(inner, &mut reader, &mut writer, addr, host)?,
    };
    // A live link has no read bound: two boxes with nothing to say to each other are the normal
    // state, and the tick's window is what calls one away.
    stream.set_read_timeout(None)?;
    let Some((far, addr, acks)) = up else {
        return Ok(());
    };
    // The connection the smaller name dialled wins when both dialled an away box at once: both
    // ends know the rule from the two names and the same connection, so both keep it.
    let preferred = announce::dials(&inner.host, &far) == by_us;
    let Some(generation) = inner.linked_by(&far, addr, stream, preferred, acks) else {
        return Ok(());
    };
    let (why, replaced) = read_loop(inner, &mut reader, &far);
    inner.unlinked_as(&far, generation, &why, replaced);
    Ok(())
}

/// Sleep `ms` unless this peer is stopped first, in small steps so a stop is not held behind a
/// backoff the loop is sitting out.
fn nap(stop: &AtomicBool, ms: u64) {
    let mut left = ms;
    while left > 0 && !stop.load(Ordering::SeqCst) {
        let step = left.min(50);
        std::thread::sleep(Duration::from_millis(step));
        left -= step;
    }
}

/// What an interface change reads like in a log line.
fn changed_words(before: Option<&str>, after: &str) -> String {
    match before {
        Some(before) => format!("{before} -> {after}"),
        None => after.to_string(),
    }
}

/// The protocol a handshake frame declares, when it declares one.
fn frame_proto(frame: &PeerFrame) -> Option<u16> {
    match frame {
        PeerFrame::Hello { proto, .. }
        | PeerFrame::Challenge { proto, .. }
        | PeerFrame::Ready { proto, .. } => Some(*proto),
        _ => None,
    }
}

/// The sentence for a handshake answered with a frame this build cannot read: the far side speaks
/// another peering protocol, and WHICH of the two is older is not knowable from here.
fn unreadable_sentence(label: &str, said: &str) -> String {
    format!(
        "{label} answered this box's peering handshake with a frame this build does not know \
         ({said}), so the two boxes speak different peering protocols and nothing was linked. This \
         box speaks peering protocol {PEER_PROTOCOL}; upgrade the older box's letibot (the release \
         archive, or `cargo build --release --bins` in a checkout)"
    )
}

fn answer_handshake(
    inner: &Arc<Inner>,
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
) -> std::io::Result<Option<(String, SocketAddr, bool)>> {
    let mut state = Answerer::new(&inner.host, inner.port, nonce()?).acking(inner.acks);
    let mut claimed: Option<(String, u16)> = None;
    let mut acks = false;
    let mut theirs: Option<u16> = None;
    loop {
        let frame = match read_handshake_frame(reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(None),
            // A box that said nothing in the bound is not a box that refused this one.
            Err(HandshakeErr::Quiet(e)) => return Err(e),
            Err(HandshakeErr::Unreadable(said)) => {
                let key = key_of(writer, claimed.as_ref().map(|(h, _)| h.as_str()));
                let label = claimed
                    .as_ref()
                    .map(|(h, _)| h.clone())
                    .unwrap_or_else(|| key.clone());
                inner.refused_link(&key, theirs, &unreadable_sentence(&label, &said));
                return Ok(None);
            }
        };
        if let PeerFrame::Hello {
            host,
            port,
            acks: theirs_ack,
            ..
        } = &frame
        {
            claimed = Some((host.clone(), *port));
            acks = *theirs_ack;
        }
        theirs = frame_proto(&frame).or(theirs);
        let step = state.on(&frame, &inner.cookie);
        // A stopped box says no `Ready`: the dialer would file a link nobody here keeps.
        if step.is_up() && inner.stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if let Some(say) = &step.say {
            write_frame(writer, say)?;
        }
        match step.outcome {
            Outcome::More => {}
            Outcome::Refused(why) => {
                let key = key_of(writer, claimed.as_ref().map(|(h, _)| h.as_str()));
                inner.refused_link(&key, theirs, &why);
                return Ok(None);
            }
            Outcome::Up { .. } => {
                let from = writer.peer_addr()?;
                let Some((host, port)) = claimed.clone() else {
                    return Err(std::io::Error::other("a link came up with no name for it"));
                };
                let addr = SocketAddr::new(from.ip(), port);
                return Ok(Some((host, addr, acks)));
            }
        }
    }
}

/// What stops a box being dialled again: its address, which is the one thing both the beacon and
/// the failed handshake know. The host name is for the sentence a person reads.
fn key_of(writer: &TcpStream, host: Option<&str>) -> String {
    match host {
        Some(host) => host.to_string(),
        None => writer
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "a box with no address".to_string()),
    }
}

fn dial_handshake(
    inner: &Arc<Inner>,
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
    addr: SocketAddr,
    host: Option<String>,
) -> std::io::Result<Option<(String, SocketAddr, bool)>> {
    let mut state = Dialer::new(&inner.host, inner.port, nonce()?).acking(inner.acks);
    let mut acks = false;
    write_frame(writer, &state.hello())?;
    // The key the announce loop checks is the beacon's host, so a beacon's dial keys by that and a
    // peer an operator named keys by its address.
    let key = host.clone().unwrap_or_else(|| addr.to_string());
    let mut theirs: Option<u16> = None;
    loop {
        let frame = match read_handshake_frame(reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(None),
            // Silence is not a refusal: this box may dial the address again next round.
            Err(HandshakeErr::Quiet(e)) => return Err(e),
            Err(HandshakeErr::Unreadable(said)) => {
                inner.refused_link(&key, theirs, &unreadable_sentence(&key, &said));
                return Ok(None);
            }
        };
        theirs = frame_proto(&frame).or(theirs);
        if let PeerFrame::Ready { acks: a, .. } = &frame {
            acks = *a;
        }
        let step = state.on(&frame, &inner.cookie);
        if let Some(say) = &step.say {
            write_frame(writer, say)?;
        }
        match step.outcome {
            Outcome::More => {}
            Outcome::Refused(why) => {
                inner.refused_link(&key, theirs, &why);
                return Ok(None);
            }
            Outcome::Up { host, .. } => return Ok(Some((host, addr, acks))),
        }
    }
}

/// Everything after the handshake: the tick, a box's seats, and the messages addressed here.
fn read_loop(inner: &Arc<Inner>, reader: &mut BufReader<TcpStream>, far: &str) -> (String, bool) {
    loop {
        let frame = match read_frame(reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => return (format!("{far} closed the link"), false),
            Err(e) => return (format!("reading from {far} failed ({e})"), false),
        };
        inner
            .mesh
            .lock()
            .expect("the mesh lock")
            .heard(far, inner.now());
        match frame {
            PeerFrame::Ping { .. } => {}
            PeerFrame::Profiles { mut seats } => {
                if seats.len() > MAX_SEATS {
                    seats.truncate(MAX_SEATS);
                }
                // Written down first, because the mesh's copy is memory: a coordinator stopped
                // between this frame and the event's turn would forget a seat it had admitted, and
                // answer a dm to it as nobody once it came back.
                inner.keep_seats(far, &seats);
                let event = inner
                    .mesh
                    .lock()
                    .expect("the mesh lock")
                    .seats_of(far, seats);
                if let Some(event) = event {
                    inner.announce_event(event);
                }
            }
            PeerFrame::Message { message } => {
                inner.announce_event(PeerEvent::Message {
                    host: far.to_string(),
                    message: Box::new(message),
                });
            }
            PeerFrame::MarkAck { mark } => {
                inner.announce_event(PeerEvent::MarkAcked {
                    host: far.to_string(),
                    mark,
                });
            }
            PeerFrame::Ack { author, seq } => {
                inner.announce_event(PeerEvent::Acked {
                    host: far.to_string(),
                    author,
                    seq,
                });
            }
            PeerFrame::Blob {
                id,
                name,
                mime,
                bytes,
                offset,
                data,
            } => {
                inner.keep_blob(BlobChunk {
                    id,
                    name,
                    mime,
                    bytes,
                    offset,
                    data: crate::blob::decode_base64(&data),
                });
            }
            PeerFrame::Broadcast { message } => {
                inner.announce_event(PeerEvent::Broadcast {
                    host: far.to_string(),
                    message: Box::new(message),
                });
            }
            PeerFrame::Consents { mut rows } => {
                if rows.len() > MAX_CONSENTS {
                    rows.truncate(MAX_CONSENTS);
                }
                inner.announce_event(PeerEvent::Consents(rows));
            }
            PeerFrame::Mark { mark } => {
                inner.announce_event(PeerEvent::Mark {
                    host: far.to_string(),
                    mark,
                });
            }
            PeerFrame::Offers { verbs } => {
                inner
                    .offered
                    .lock()
                    .expect("the offered lock")
                    .insert(far.to_string(), verbs);
            }
            PeerFrame::Call { id, verb, body } => inner.answer_call(far, id, verb, body),
            PeerFrame::Reply { id, body } => {
                let waiter = inner.pending.lock().expect("the pending lock").remove(&id);
                if let Some(tx) = waiter {
                    let _ = tx.try_send(body);
                }
            }
            PeerFrame::Bye { why } => {
                let replaced = why == REPLACED;
                return (format!("{far} said goodbye: {why}"), replaced);
            }
            PeerFrame::Hello { .. }
            | PeerFrame::Challenge { .. }
            | PeerFrame::Proved { .. }
            | PeerFrame::Ready { .. }
            | PeerFrame::Refused { .. } => {
                return (
                    format!("{far} sent a handshake frame on a link that was up"),
                    false,
                );
            }
        }
    }
}

/// Tell the far side this connection is given up for the preferred one, best effort.
fn say_replaced(stream: &TcpStream) {
    let mut line = PeerFrame::Bye {
        why: REPLACED.to_string(),
    }
    .line();
    line.push('\n');
    let mut w = stream;
    let _ = w.write_all(line.as_bytes());
    let _ = w.flush();
}

fn write_frame(writer: &mut TcpStream, frame: &PeerFrame) -> std::io::Result<()> {
    let mut line = frame.line();
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// Why a handshake did not finish. A box that says nothing inside [`HANDSHAKE`] is not a box that
/// speaks another protocol: silence ends this connection, while a refusal is remembered and stops
/// this box dialling that address again for as long as the two sides disagree.
enum HandshakeErr {
    /// Nothing arrived inside the bound: an address with no box at it, or one still loading.
    Quiet(std::io::Error),
    /// A line this build cannot read, which IS another peering protocol.
    Unreadable(String),
}

/// One line as a frame, for a handshake: a line this build cannot read is a REFUSAL and not a skip.
/// Before a link is up there is nothing but a handshake that could have sent it, so a frame this
/// build does not know is the far side speaking another peering protocol - which is what an old
/// coordinator answers a newer box with, and what used to become a dial every two seconds.
fn read_handshake_frame(
    reader: &mut BufReader<TcpStream>,
) -> Result<Option<PeerFrame>, HandshakeErr> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => HandshakeErr::Quiet(e),
        _ => HandshakeErr::Unreadable(format!("reading the handshake failed ({e})")),
    })?;
    if n == 0 {
        return Ok(None);
    }
    match PeerFrame::of(line.trim_end()) {
        Some(frame) => Ok(Some(frame)),
        None => Err(HandshakeErr::Unreadable(
            line.trim_end().chars().take(80).collect(),
        )),
    }
}

/// One line as a frame. `Ok(None)` is a clean end; a line this build does not know is said and
/// skipped, because [`PeerFrame::of`]'s own rule is that an unknown word is a newer peer's and a
/// link that failed to read one line keeps reading.
fn read_frame(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<PeerFrame>> {
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        if line.len() > MAX_LINE {
            return Err(std::io::Error::other(
                "a frame longer than any this build sends",
            ));
        }
        match PeerFrame::of(line.trim_end()) {
            Some(frame) => return Ok(Some(frame)),
            None => eprintln!(
                "room: a peer sent a frame this build does not know; skipped it and kept the link"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_is_a_host_a_cookie_and_the_gates_own_tick() {
        let cfg = PeerConfig::new("lab2x1", Cookie::of("a word for this lan"));
        assert_eq!(cfg.host, "lab2x1");
        assert!(cfg.announce);
        assert_eq!(cfg.group.to_string(), announce::GROUP);
        assert_eq!(cfg.group_port, announce::PORT);
        assert_eq!(cfg.tick, Tick::new(5_000, 4));
        assert_eq!(cfg.tick.window_ms(), 20_000);
        let quiet = cfg.clone().without_announce().with_port(47100);
        assert!(!quiet.announce);
        assert_eq!(quiet.port, 47100);
    }

    /// A peer this box gave up on is dialled again only when it says ANOTHER protocol: the answer a
    /// redial gets is the same sentence, and the loop it caused was thousands of them.
    #[test]
    fn a_refused_peer_is_not_dialled_at_the_protocol_it_refused_at() {
        let mut refused = Refused::default();
        assert!(!refused.still("mac1", None), "nothing was refused yet");
        assert!(refused.note("mac1", Some(4)), "the first refusal is news");
        assert!(
            !refused.note("mac1", Some(4)),
            "the same box at the same protocol is not"
        );
        assert!(refused.still("mac1", Some(4)), "so it is not dialled at 4");
        assert!(
            !refused.still("mac1", Some(5)),
            "another protocol is another question"
        );
        assert!(refused.note("mac1", Some(5)), "and a new sentence");
        // A box that said nothing (a build older than the beacon's field) is a number of its own.
        let mut silent = Refused::default();
        assert!(silent.note("mac2", None));
        assert!(silent.still("mac2", None));
        assert!(!silent.still("mac2", Some(PEER_PROTOCOL)));
    }

    /// A box that peers on loopback, for the tests that need a listener of their own.
    fn a_peer() -> Peer {
        Peer::open(
            PeerConfig::new("lab2x1", Cookie::of("a word for this lan"))
                .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_tick(Tick::new(60_000, 4))
                .without_announce(),
        )
        .expect("a peer")
        .0
    }

    /// The link a second one replaces is SHUT DOWN, which is what lets its reader end. Its reader
    /// holds two clones of that socket and never returns while the socket stays open, so a box
    /// that reconnects keeps three descriptors and a thread for the life of the coordinator - the
    /// Mac ran out of descriptors that way (53 rounds of `EMFILE, left the link unread`).
    #[test]
    fn a_link_a_second_one_replaces_is_shut_down() {
        use std::io::Read;

        let peer = a_peer();
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .expect("a listener");
        let at = listener.local_addr().expect("an address");
        // The far side keeps BOTH sockets open, as a box that reconnects does: it never closed the
        // connection the replacement stands for.
        let mut far = TcpStream::connect(at).expect("a dial");
        let (first, from) = listener.accept().expect("a connection");
        let _second_far = TcpStream::connect(at).expect("a dial");
        let (second, _) = listener.accept().expect("a connection");
        far.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("a read bound");
        peer.inner.linked("lab1", from, first);
        peer.inner.linked("lab1", from, second);

        // What the box sent as it filed the first link is in the socket; past it is the end.
        let mut buf = [0u8; 256];
        let mut ended = false;
        for _ in 0..8 {
            match far.read(&mut buf) {
                Ok(0) => {
                    ended = true;
                    break;
                }
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("the replaced link's socket is still open after 2 s: {e}"),
            }
        }
        assert!(ended, "the replaced link's socket was shut down");
        peer.stop();
    }

    /// The soft descriptor limit is the one that binds and nothing raises it for a process a
    /// manager starts: this asks once, and asks again to show that the second call does nothing.
    #[test]
    fn the_descriptor_limit_is_raised_to_the_hard_one_and_only_once() {
        let first = raise_fd_limit();
        assert_eq!(
            raise_fd_limit(),
            None,
            "the soft limit is the hard one now, so there is nothing left to do"
        );
        if let Some((was, now)) = first {
            assert!(now > was, "raised from {was} to {now}");
        }
        assert_eq!(fd_words(256), "256");
        assert_eq!(
            fd_words(libc::RLIM_INFINITY),
            "unlimited",
            "a Mac's hard limit is not a number a person can read"
        );
    }
}
