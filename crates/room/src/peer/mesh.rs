//! Which boxes this one is linked to, and whether each is still there.
//!
//! The liveness is the gate's tick (`harnessd/src/mergequeue/gate_tick.rs`) in the other
//! direction: a box pokes, the far side counts what it hears, and a link that misses its ticks is
//! down. Lead 66's numbers are this file's defaults - every five seconds, and down after four
//! missed - because a single late tick is a busy machine and not a gone one.
//!
//! The state is a value the socket threads feed and the clock drives, so what a link's loss does
//! can be tested without a network at all: [`Mesh::tick`] takes the time.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use crate::peer::profile::SeatProfile;

/// How often a link is poked, and how many pokes it may miss. A value rather than two constants so
/// a test watches a link for a tenth of a second instead of twenty seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    pub every_ms: u64,
    pub miss: u32,
}

impl Tick {
    pub const fn new(every_ms: u64, miss: u32) -> Tick {
        Tick { every_ms, miss }
    }

    /// The window a silent box is given before its link is called down.
    pub fn window_ms(&self) -> u64 {
        self.every_ms * u64::from(self.miss)
    }
}

impl Default for Tick {
    /// The gate's own tick: `TICK` five seconds, `MISSES` four.
    fn default() -> Tick {
        Tick {
            every_ms: 5_000,
            miss: 4,
        }
    }
}

/// What changed in the mesh, for the coordinator that has to act on it: a box arriving or leaving,
/// a new list of its seats, or a message for one of this box's seats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEvent {
    /// A link came up: `host` is reachable now, and its seats may be introduced.
    Up { host: String },
    /// A link is down, for this reason: its seats are away, and nothing is shipped to it.
    Down { host: String, why: String },
    /// The beacon socket has not worked for long enough that a box with no link says so: the room
    /// raises it with the operator once, because nothing else says a coordinator is unreachable.
    BeaconCut { why: String },
    /// The beacon is getting out again, after a `BeaconCut` was said.
    BeaconBack,
    /// What a peer's seats are on now.
    Profiles {
        host: String,
        seats: Vec<SeatProfile>,
    },
    /// A chat message for a seat on this box, over `host`'s link: the box that numbered the line
    /// is what a mark made on this copy has to name.
    Message {
        host: String,
        message: Box<crate::chat::Message>,
    },
    /// `host` handled the mark change this box shipped.
    MarkAcked {
        host: String,
        mark: crate::peer::frame::MarkRow,
    },
    /// `host` filed the line this box shipped as `author`'s `seq`.
    Acked {
        host: String,
        author: String,
        seq: u64,
    },
    /// `host` refused the line this box shipped as `author`'s `seq`, and will not file it: `why` is
    /// its own sentence. The seat that spoke the line is the only reader who can act on it, so the
    /// room tells it - a line that crossed and was thrown away is otherwise indistinguishable from
    /// one that arrived.
    Nacked {
        host: String,
        author: String,
        seq: u64,
        why: String,
    },
    /// A chat message for the ROOM both boxes hold: an announcement, which addresses no seat and so
    /// crosses as itself rather than as one line per seat here, over `host`'s link.
    Broadcast {
        host: String,
        message: Box<crate::chat::Message>,
    },
    /// A consent table a peer sent: its whole one when the link came up, or the row that changed.
    Consents(Vec<crate::peer::frame::ConsentRow>),
    /// A pin or a reaction `host` sent, on a line this box may hold.
    Mark {
        host: String,
        mark: crate::peer::frame::MarkRow,
    },
}

/// One link, as this box reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub host: String,
    /// Where its coordinator listens: from the beacon for one this box dialled, and from the
    /// handshake's own `Hello` for one that dialled here.
    pub addr: SocketAddr,
    /// Is the handshake done and the tick still being heard?
    pub up: bool,
    /// When anything last arrived from it on a link, on this box's clock.
    pub last_heard: u64,
    /// When its beacon was last heard, whether or not a link is up: an away box that still
    /// announces itself is a box with a broken link, not a box that is gone.
    pub last_beacon: u64,
    /// The ticks it has missed since then.
    pub missed: u32,
    /// What its seats are on, as its last `Profiles` said.
    pub seats: Vec<SeatProfile>,
    /// Has this link generation been told what its seats are? A reconnect is a new generation,
    /// and the far side's list is the fact the coordinator has to hear again even when it did not
    /// change - that is what puts its seats back in the roster.
    pub announced: bool,
    /// Why it is down, once it is: the sentence the operator reads.
    pub why: String,
}

impl Link {
    pub fn live(&self) -> bool {
        self.up && self.why.is_empty()
    }
}

/// Every box this coordinator knows of: linked, dialling, or remembered as away.
#[derive(Debug, Clone)]
pub struct Mesh {
    tick: Tick,
    links: BTreeMap<String, Link>,
}

impl Mesh {
    pub fn new(tick: Tick) -> Mesh {
        Mesh {
            tick,
            links: BTreeMap::new(),
        }
    }

    pub fn tick(&self) -> Tick {
        self.tick
    }

    /// A box this one has heard of and has no link to: it is in the mesh as away from the first
    /// moment, so a roster says *that box is not answering* rather than omitting it silently.
    pub fn touching(&mut self, host: &str, addr: SocketAddr, now: u64) -> &Link {
        let entry = self.links.entry(host.to_string()).or_insert(Link {
            host: host.to_string(),
            addr,
            up: false,
            last_heard: now,
            last_beacon: now,
            missed: 0,
            seats: Vec::new(),
            announced: false,
            why: String::new(),
        });
        entry.addr = addr;
        entry.last_beacon = now;
        entry
    }

    /// The line for `host`, made if this is the first this box has heard of it: a box that dialled
    /// here is one nobody announced, and a link that arrived is still a link.
    fn entry(&mut self, host: &str, addr: SocketAddr, now: u64) -> &mut Link {
        let link = self.links.entry(host.to_string()).or_insert(Link {
            host: host.to_string(),
            addr,
            up: false,
            last_heard: now,
            last_beacon: 0,
            missed: 0,
            seats: Vec::new(),
            announced: false,
            why: String::new(),
        });
        if !addr.ip().is_unspecified() {
            link.addr = addr;
        }
        link
    }

    /// The link is up: the handshake's two proofs held. Said twice for one link, it changes
    /// nothing and returns nothing, so a reconnecting socket is not a second arrival.
    pub fn up(&mut self, host: &str, addr: SocketAddr, now: u64) -> Option<PeerEvent> {
        let link = self.entry(host, addr, now);
        link.addr = addr;
        link.last_heard = now;
        link.missed = 0;
        link.why.clear();
        if link.up {
            return None;
        }
        link.up = true;
        // A new generation has been told nothing yet, so its seat list is news again.
        link.announced = false;
        Some(PeerEvent::Up {
            host: host.to_string(),
        })
    }

    /// Anything at all arrived from `host`: the tick, a message, a profile list. Only a live link
    /// counts - a box is made live by a handshake, never by a frame arriving on a socket the tick
    /// already ended.
    pub fn heard(&mut self, host: &str, now: u64) -> Option<PeerEvent> {
        let link = self.links.get_mut(host)?;
        if !link.up {
            return None;
        }
        link.last_heard = now;
        link.missed = 0;
        None
    }

    /// A box's list of seats as its last frame said them. An unchanged list says nothing - except
    /// on a link that has just come back, where it is the one fact that marks the seats here
    /// again: a roster that heard nothing after a `Down` keeps them away for ever.
    pub fn seats_of(&mut self, host: &str, seats: Vec<SeatProfile>) -> Option<PeerEvent> {
        let link = self.links.get_mut(host)?;
        if link.seats == seats && link.announced {
            return None;
        }
        link.seats = seats.clone();
        link.announced = true;
        Some(PeerEvent::Profiles {
            host: host.to_string(),
            seats,
        })
    }

    /// What `host`'s seats were the last time it said, whether or not its link is up now: a link
    /// coming back re-announces this, so the coordinator marks them here again.
    pub fn known_seats(&self, host: &str) -> Vec<SeatProfile> {
        self.links
            .get(host)
            .map(|l| l.seats.clone())
            .unwrap_or_default()
    }

    /// Every seat of every box this one knows of, with whether its box was up when this was read:
    /// the roster's half of the mesh, where an away box keeps its seats and loses only their
    /// `connected`.
    pub fn seats_with_state(&self) -> Vec<(SeatProfile, bool)> {
        self.links
            .values()
            .flat_map(|l| l.seats.iter().cloned().map(move |s| (s, l.live())))
            .collect()
    }

    /// The link is down, by a reason the operator reads. A link already down says nothing twice,
    /// and keeps the reason it first gave: the second sentence is a consequence of the first, and
    /// the cause is what a person needs.
    pub fn down(&mut self, host: &str, why: &str) -> Option<PeerEvent> {
        let link = self.links.get_mut(host)?;
        if !link.up {
            if link.why.is_empty() {
                link.why = why.to_string();
            }
            return None;
        }
        link.up = false;
        link.missed = self.tick.miss;
        link.why = why.to_string();
        Some(PeerEvent::Down {
            host: host.to_string(),
            why: why.to_string(),
        })
    }

    /// The clock's round: count the ticks each live link has missed, and end the ones that have
    /// missed too many. `now` is this box's clock in milliseconds.
    pub fn tick_round(&mut self, now: u64) -> Vec<PeerEvent> {
        let tick = self.tick;
        let mut out = Vec::new();
        for link in self.links.values_mut() {
            if !link.up {
                continue;
            }
            let late = now.saturating_sub(link.last_heard) / tick.every_ms.max(1);
            link.missed = u32::try_from(late).unwrap_or(u32::MAX);
            if link.missed >= tick.miss {
                link.up = false;
                let why = format!(
                    "{} missed {} ticks of {}ms and is away; it is back when it is heard again",
                    link.host, link.missed, tick.every_ms
                );
                link.why = why.clone();
                out.push(PeerEvent::Down {
                    host: link.host.clone(),
                    why,
                });
            }
        }
        out
    }

    /// Every box this coordinator has a live link to, in name order.
    pub fn live(&self) -> Vec<String> {
        self.links
            .values()
            .filter(|l| l.live())
            .map(|l| l.host.clone())
            .collect()
    }

    /// Every box it knows of whose link is not live: *that box's seats are away*.
    pub fn away(&self) -> Vec<String> {
        self.links
            .values()
            .filter(|l| !l.live())
            .map(|l| l.host.clone())
            .collect()
    }

    pub fn alive(&self, host: &str) -> bool {
        self.links.get(host).is_some_and(Link::live)
    }

    pub fn link(&self, host: &str) -> Option<&Link> {
        self.links.get(host)
    }

    /// Every box this box knows of, for the status read: linked, away, or only heard on the LAN.
    pub fn rows(&self) -> Vec<Link> {
        self.links.values().cloned().collect()
    }

    /// The box holding a live link at `addr`, if any. A box an operator NAMED is redialled by its
    /// address, and the name it answers with is the handshake's: this is how the redial knows the
    /// link it would make is already up, rather than making a second one every round.
    pub fn holder_of(&self, addr: SocketAddr) -> Option<&str> {
        self.links
            .values()
            .find(|l| l.live() && l.addr == addr)
            .map(|l| l.host.as_str())
    }

    pub fn hosts(&self) -> Vec<String> {
        self.links.keys().cloned().collect()
    }

    /// Every seat a live peer holds, by its id: the mesh's half of the roster.
    pub fn seats(&self) -> Vec<SeatProfile> {
        self.links
            .values()
            .filter(|l| l.live())
            .flat_map(|l| l.seats.iter().cloned())
            .collect()
    }

    /// The seat with this id, when a live peer holds it: what a message's `to` is routed by.
    pub fn seat(&self, id: &str) -> Option<SeatProfile> {
        self.links
            .values()
            .filter(|l| l.live())
            .flat_map(|l| l.seats.iter())
            .find(|s| s.id == id)
            .cloned()
    }

    /// Does a live peer hold this seat? The host half of an id is what a message goes by, and a
    /// box that is away holds nothing that can be delivered.
    pub fn holds(&self, id: &str) -> bool {
        self.seat(id).is_some()
    }

    pub fn forget(&mut self, host: &str) {
        self.links.remove(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::profile::RepoIdentity;
    use std::net::{IpAddr, Ipv4Addr};

    fn an_addr(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    fn a_seat(id: &str) -> SeatProfile {
        SeatProfile::new(
            id,
            &RepoIdentity::of("1a2b3c4d5e6f", "git@github.com:deadtrickster/letibot.git"),
            "main",
            "landing",
        )
    }

    #[test]
    fn four_missed_ticks_make_a_link_away_and_hearing_it_brings_it_back() {
        let tick = Tick::new(100, 4);
        let mut mesh = Mesh::new(tick);
        mesh.touching("mac", an_addr(47101), 0);
        // Nothing is up before the handshake, and a box that was never up is away, not unknown.
        assert_eq!(mesh.away(), vec!["mac".to_string()]);
        assert_eq!(
            mesh.up("mac", an_addr(47101), 0),
            Some(PeerEvent::Up {
                host: "mac".to_string()
            })
        );
        assert!(mesh.alive("mac") && mesh.away().is_empty());
        // A second `up` for one link is not a second arrival.
        assert_eq!(mesh.up("mac", an_addr(47101), 0), None);

        // One tick late, then two, then three: still up. A busy box is not a gone one.
        for now in [100u64, 200, 300] {
            assert!(mesh.tick_round(now).is_empty(), "at {now}");
            assert!(mesh.alive("mac"));
        }
        // The fourth interval it said nothing is the one that marks it away - and says so once.
        let events = mesh.tick_round(400);
        assert_eq!(events.len(), 1);
        let PeerEvent::Down { host, why } = &events[0] else {
            panic!("a down event");
        };
        assert_eq!(host, "mac");
        assert!(why.contains("4 ticks"), "{why}");
        assert!(!mesh.alive("mac"));
        assert_eq!(mesh.away(), vec!["mac".to_string()]);
        assert!(
            mesh.tick_round(500).is_empty(),
            "a link already down says nothing"
        );

        // A frame on a link the tick ended does not resurrect it: only a handshake does. The list
        // it carried is kept - an away box keeps its seats - and the seat is still not deliverable.
        assert!(mesh.seats_of("mac", vec![a_seat("mac/s-1")]).is_some());
        mesh.heard("mac", 600);
        assert!(!mesh.alive("mac"), "a frame is not a link");
        assert!(mesh.seat("mac/s-1").is_none(), "an away box holds nothing");
        // A new handshake makes it live again, and its seats are back in the roster.
        mesh.up("mac", an_addr(47101), 600);
        assert!(mesh.alive("mac"));
        assert_eq!(mesh.seat("mac/s-1"), Some(a_seat("mac/s-1")));
    }

    #[test]
    fn a_link_coming_back_says_its_unchanged_seats_again() {
        let mut mesh = Mesh::new(Tick::new(100, 4));
        let at = an_addr(47101);
        let seats = vec![a_seat("mac/s-1"), a_seat("mac/cc-9")];
        mesh.up("mac", at, 0);
        assert_eq!(
            mesh.seats_of("mac", seats.clone()),
            Some(PeerEvent::Profiles {
                host: "mac".to_string(),
                seats: seats.clone()
            })
        );
        // While the link stays up the same list is not news.
        assert_eq!(mesh.seats_of("mac", seats.clone()), None);
        // Away, and back with the very same list: the seats are announced again, because nobody
        // here has been told they are still held since the link went.
        assert!(matches!(
            mesh.tick_round(500).as_slice(),
            [PeerEvent::Down { .. }]
        ));
        assert_eq!(
            mesh.seats_with_state(),
            seats
                .iter()
                .cloned()
                .map(|s| (s, false))
                .collect::<Vec<_>>(),
            "an away box keeps its seats and loses only their being here"
        );
        mesh.up("mac", at, 600);
        assert_eq!(mesh.known_seats("mac"), seats);
        assert_eq!(
            mesh.seats_of("mac", seats.clone()),
            Some(PeerEvent::Profiles {
                host: "mac".to_string(),
                seats: seats.clone()
            }),
            "a reconnect generation re-says a list that did not change"
        );
        // And once said, it is quiet again.
        assert_eq!(mesh.seats_of("mac", seats), None);
        assert!(mesh.seats_with_state().iter().all(|(_, up)| *up));
    }

    #[test]
    fn a_live_boxs_seats_are_the_meshs_and_nothing_of_an_away_boxs() {
        let mut mesh = Mesh::new(Tick::new(100, 4));
        let (a, b) = (an_addr(1), an_addr(2));
        mesh.touching("mac", b, 0);
        mesh.touching("lab3", a, 0);
        mesh.up("mac", b, 0);
        mesh.up("lab3", a, 0);
        assert_eq!(mesh.live(), vec!["lab3".to_string(), "mac".to_string()]);
        // Same repository on both boxes: two seats, one identity - that is what an introduction
        // matches on.
        mesh.seats_of("mac", vec![a_seat("mac/s-1")]);
        mesh.seats_of("lab3", vec![a_seat("lab3/cc-9")]);
        let seats = mesh.seats();
        assert_eq!(seats.len(), 2);
        assert!(mesh.holds("mac/s-1") && mesh.holds("lab3/cc-9"));
        assert!(!mesh.holds("lab3/cc-nope"));
        assert_eq!(seats[0].identity(), seats[1].identity());
        // The same list again is not a change, so nothing is re-sent or re-introduced.
        assert_eq!(mesh.seats_of("mac", vec![a_seat("mac/s-1")]), None);
        assert_eq!(mesh.known_seats("lab3"), vec![a_seat("lab3/cc-9")]);
        // A box that is forgotten is not in the roster and holds nothing.
        mesh.forget("lab3");
        assert_eq!(mesh.hosts(), vec!["mac".to_string()]);
        assert!(!mesh.holds("lab3/cc-9"));
    }
}
