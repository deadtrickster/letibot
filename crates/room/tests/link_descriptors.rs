//! A link a second one replaces gives its descriptors back: a replaced connection whose reader is
//! still blocked on a socket nobody closed never gives its descriptor back, so the coordinator
//! runs out. One process holds both boxes, so one descriptor table sees both ends.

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

/// One link between the two boxes is ONE connection, and this process holds both of its ends: three
/// descriptors an end (the socket, a reader's clone and a writer's), so six.
const ONE_LINK: usize = 3 * 2;

/// Wait until both boxes name the other as linked and this process holds no more than one link's
/// descriptors. `what` names the half of the story a failure is in, so the message says which.
fn until_one_link(a: &Peer, b: &Peer, base: usize, what: &str) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = open_fds();
        if a.alive("lab2") && b.alive("lab1") && now <= base + ONE_LINK {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: {base} descriptors before any dial, {now} now, and linked = ({}, {}). \
             One link is {ONE_LINK} descriptors with both ends in this process, and a replaced \
             link must give its own back: {:?} {:?}",
            a.alive("lab2"),
            b.alive("lab1"),
            a.refusals(),
            b.refusals()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One box dials another, then the other dials back: the second link replaces the first on both
/// sides, and the replaced connection gives its descriptors back. The dials are SEQUENTIAL on
/// purpose: which connection survives a double dial is the wire's race, not this test's to assert.
#[test]
fn a_link_a_second_one_replaces_gives_its_descriptors_back() {
    let a = peer("lab1");
    let b = peer("lab2");
    let base = open_fds();

    // The first link, from one box: what a box that has just heard of another makes.
    a.0.connect_at(b.0.addr());
    let first = until_one_link(&a.0, &b.0, base, "the first link came up");
    assert!(
        first <= base + ONE_LINK,
        "one live link and nothing else: {base} descriptors before the dial, {first} after"
    );

    // The second: the other box dials, and each side replaces the connection it was holding.
    b.0.connect_at(a.0.addr());
    let second = until_one_link(&a.0, &b.0, base, "the second link replaced the first");
    assert!(
        second <= base + ONE_LINK,
        "the replaced link's reader gave its socket back: {base} descriptors before the first \
         dial, {second} with the second link up"
    );
    a.0.stop();
    b.0.stop();
}
