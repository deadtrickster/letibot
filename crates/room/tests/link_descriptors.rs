//! A link a second one replaces gives its descriptors back.
//!
//! One process holds both boxes, so one descriptor table holds both ends of every socket - which
//! is what makes this measurable at all. The Mac's `rooms.log` said `a box that dialled this one
//! left the link unread (Too many open files)` 53 times: descriptors ran out in the coordinator,
//! and every one of them was a link whose reader was still blocked on a socket nobody closed.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerEvent, Tick};

const COOKIE: &str = "a word only this LAN knows";

/// A box that peers on loopback and announces nothing: the test dials, as `peering.rs` does. The
/// events are the coordinator's to act on, which this test is not.
fn peer(host: &str) -> (Peer, Receiver<PeerEvent>) {
    Peer::open(
        PeerConfig::new(host, Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60_000, 4))
            .without_announce(),
    )
    .expect("a peer")
}

/// How many descriptors this process holds. `/proc/self/fd` on Linux, `/dev/fd` on macOS; the
/// listing's own handle is in both counts, so the two readings are comparable.
fn open_fds() -> usize {
    for dir in ["/proc/self/fd", "/dev/fd"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            return entries.count();
        }
    }
    panic!("no descriptor table this test can read: it measures one");
}

/// Two boxes dial each other - which is what two coordinators do when each has just heard the
/// other - so two links stand between them for a moment and the second replaces the first. A
/// live link costs three descriptors (the socket and a reader's and a writer's clone), so the two
/// live links are six; the replaced one costs nothing once its reader has ended.
#[test]
fn a_link_a_second_one_replaces_gives_its_descriptors_back() {
    let a = peer("lab1");
    let b = peer("lab2");
    let base = open_fds();

    a.0.connect_at(b.0.addr());
    b.0.connect_at(a.0.addr());

    let deadline = Instant::now() + Duration::from_secs(10);
    let now = loop {
        let now = open_fds();
        if a.0.alive("lab2") && b.0.alive("lab1") && now <= base + 6 {
            break now;
        }
        assert!(
            Instant::now() < deadline,
            "no more than two links: {base} descriptors before the dials, {now} after, and \
             linked = ({}, {}). A replaced link's reader is still holding its socket: {:?} {:?}",
            a.0.alive("lab2"),
            b.0.alive("lab1"),
            a.0.refusals(),
            b.0.refusals()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        now <= base + 6,
        "six descriptors for two live links, and nothing for the replaced ones: {base} then {now}"
    );
    a.0.stop();
    b.0.stop();
}
