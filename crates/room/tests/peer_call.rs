//! A verb one box offers its peers, called from another over a loopback link: the answer, a verb
//! not served, and a box that went away.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerEvent, Tick};

mod support;

use support::wait_until;

fn open(host: &str) -> (Peer, Receiver<PeerEvent>) {
    Peer::open(
        PeerConfig::new(host, Cookie::of("a word only this LAN knows"))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 40))
            .without_announce(),
    )
    .expect("a peer")
}

#[test]
fn a_call_is_answered_by_the_box_that_offers_the_verb() {
    let (hub, _hub_events) = open("hubhubhubhub");
    let (lone, _lone_events) = open("boxboxboxbox");
    hub.offer(
        vec!["placement".into()],
        Arc::new(|far: &str, verb: &str, body: &str| format!("{far} {verb} {body}")),
    );
    lone.connect_at(hub.addr());
    wait_until("the box hears the hub's offer", || {
        lone.offering("placement") == vec!["hubhubhubhub".to_string()]
    });
    assert!(
        hub.offering("placement").is_empty(),
        "the box offers nothing"
    );
    let back = lone
        .call("hubhubhubhub", "placement", "{}", Duration::from_secs(10))
        .expect("an answer");
    assert_eq!(back, "boxboxboxbox placement {}");
    let not = lone
        .call("hubhubhubhub", "other", "{}", Duration::from_secs(10))
        .expect_err("a verb the hub does not offer");
    assert!(not.contains("does not serve"), "{not}");

    hub.stop();
    wait_until("the hub's offer goes with its link", || {
        lone.offering("placement").is_empty()
    });
    let away = lone
        .call("hubhubhubhub", "placement", "{}", Duration::from_secs(2))
        .expect_err("a stopped hub answers nothing");
    assert!(away.contains("hubhubhubhub"), "{away}");
    lone.stop();
}

#[test]
fn a_link_that_drops_mid_call_ends_the_wait() {
    let (hub, _hub_events) = open("hubhubhubhub");
    let (lone, _lone_events) = open("boxboxboxbox");
    hub.offer(
        vec!["placement".into()],
        Arc::new(|_: &str, _: &str, _: &str| {
            std::thread::sleep(Duration::from_secs(30));
            "late".to_string()
        }),
    );
    lone.connect_at(hub.addr());
    wait_until("the offer", || !lone.offering("placement").is_empty());
    let stopper = hub.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        stopper.stop();
    });
    let started = std::time::Instant::now();
    let err = lone
        .call("hubhubhubhub", "placement", "{}", Duration::from_secs(25))
        .expect_err("the link went");
    assert!(started.elapsed() < Duration::from_secs(20), "{err}");
    lone.stop();
}
