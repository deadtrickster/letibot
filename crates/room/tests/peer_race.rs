//! Two boxes that dial each other at the same moment end on one connection, the one the smaller
//! name dialled, and neither calls the other away while they settle on it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerEvent, Tick};

mod support;

const COOKIE: &str = "a word only this LAN knows";

fn open(host: &str) -> (Peer, std::sync::mpsc::Receiver<PeerEvent>) {
    Peer::open(
        PeerConfig::new(host, Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .without_announce()
            // A window no stall in this test reaches: only a closed link may call a box away.
            .with_tick(Tick::new(1_000, 60)),
    )
    .expect("a peer")
}

fn agree(a: &Peer, b: &Peer) -> bool {
    match (a.link_ends("mac1"), b.link_ends("lab2x1")) {
        (Some((a_here, a_there)), Some((b_here, b_there))) => {
            a_here == b_there && a_there == b_here
        }
        _ => false,
    }
}

#[test]
fn a_simultaneous_dial_converges_on_one_link_with_no_box_called_away() {
    let rounds = 30;
    let mut raced = 0;
    for round in 0..rounds {
        let (a, a_events) = open("lab2x1");
        let (b, b_events) = open("mac1");
        let at = |p: &Peer| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p.port());
        let (a_at, b_at) = (at(&a), at(&b));
        let go = Arc::new(Barrier::new(2));
        let dials: Vec<_> = [(a.clone(), b_at), (b.clone(), a_at)]
            .into_iter()
            .map(|(p, to)| {
                let go = Arc::clone(&go);
                std::thread::spawn(move || {
                    go.wait();
                    p.connect_at(to);
                })
            })
            .collect();
        for d in dials {
            d.join().expect("a dial");
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(a.alive("mac1") && b.alive("lab2x1") && agree(&a, &b)) {
            assert!(
                Instant::now() < deadline,
                "round {round}: no one link - lab2x1 alive {} ends {:?}, mac1 alive {} ends {:?}",
                a.alive("mac1"),
                a.link_ends("mac1"),
                b.alive("lab2x1"),
                b.link_ends("lab2x1")
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // Settled, and still the same link a moment later.
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(agree(&a, &b), "round {round}: the boxes drifted apart");
        let mut replaced = false;
        for (name, events) in [("lab2x1", &a_events), ("mac1", &b_events)] {
            let mut ups = 0;
            while let Ok(e) = events.try_recv() {
                match e {
                    PeerEvent::Down { why, .. } => {
                        panic!("round {round}: {name} called the other away: {why}")
                    }
                    PeerEvent::Up { .. } => ups += 1,
                    _ => {}
                }
            }
            replaced |= ups > 1;
        }
        raced += usize::from(replaced);
        a.stop();
        b.stop();
    }
    eprintln!("{raced} of {rounds} rounds replaced a link");
}
