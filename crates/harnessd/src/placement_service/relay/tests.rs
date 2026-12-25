//! The relay over two fakes - a hub and a box - and over two real peers on loopback.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_placement::wire::Call;
use letibot_room::peer::{Cookie, PeerConfig, Tick};
use letibot_tools::remote::{Host, Hosts};
use serde_json::json;

use super::*;
use crate::placement_service::readers::tests::FakeFleet;
use crate::placement_service::readers::{Counts, Declared, Fleet, LiveDaemon};

fn start_call(requester: &str, needs: serde_json::Value) -> Call {
    Call::Start {
        worktree: "/tmp/w".into(),
        needs,
        mode: "writes-allowed".into(),
        requester: requester.into(),
        seat: Default::default(),
        sticky: None,
    }
}

/// A box whose `hosts.toml` names nobody: it is no hub.
struct Lone(FakeFleet);

impl Fleet for Lone {
    fn local(&self) -> String {
        "mac".into()
    }
    fn declared(&self) -> Declared {
        self.0.declared()
    }
    fn taken(&self, url: &str) -> Option<usize> {
        self.0.taken(url)
    }
    fn hosts(&self) -> (Hosts, PathBuf) {
        (Hosts::default(), PathBuf::from("hosts.toml"))
    }
    fn probe(&self, host: &Host) -> Result<(u64, String), String> {
        self.0.probe(host)
    }
    fn daemons(&self) -> Vec<LiveDaemon> {
        Vec::new()
    }
    fn counts(&self) -> Option<Counts> {
        None
    }
    fn live_sessions(&self, s: &[String]) -> BTreeSet<String> {
        self.0.live_sessions(s)
    }
}

/// A link to a hub that answers with its own service, or is away.
struct FakeLink {
    me: String,
    hub: Option<(String, Arc<Inner>)>,
    asked: Mutex<Vec<String>>,
}

impl Link for FakeLink {
    fn me(&self) -> String {
        self.me.clone()
    }
    fn hubs(&self) -> Vec<String> {
        self.hub.iter().map(|(h, _)| h.clone()).collect()
    }
    fn call(&self, host: &str, body: &str, _within: Duration) -> Result<String, String> {
        self.asked.lock().unwrap().push(host.to_string());
        match &self.hub {
            Some((h, inner)) if h == host => Ok(answer(inner, body)),
            _ => Err(format!("no link to {host}")),
        }
    }
}

#[test]
fn a_hub_is_a_box_whose_hosts_file_names_another_machine() {
    assert!(offers(&Inner::new(Box::new(FakeFleet::new()))));
    assert!(!offers(&Inner::new(Box::new(Lone(FakeFleet::new())))));
}

#[test]
fn a_boxs_start_is_placed_by_the_hub_and_its_hold_lives_there() {
    let hub = Arc::new(Inner::new(Box::new(FakeFleet::new())));
    let here = Inner::new(Box::new(Lone(FakeFleet::new())));
    let relay = Relay::new(
        Box::new(FakeLink {
            me: "mac".into(),
            hub: Some(("lab2x1".into(), Arc::clone(&hub))),
            asked: Mutex::new(Vec::new()),
        }),
        false,
    );
    assert_eq!(relay.hub().as_deref(), Some("lab2x1"));
    let a = relay.route(
        start_call("mac/cc-m", json!({"builds": "rust", "jobs": 20})),
        &here,
    );
    assert_eq!(a.outcome, "placed", "{a:?}");
    assert_eq!(
        a.host.as_deref(),
        Some("lab1x2"),
        "the hub's hosts placed it"
    );
    let hold = a.hold.expect("a hold");
    assert!(
        hub.queue.lock().unwrap().hold(&hold).is_some(),
        "held on the hub"
    );
    assert!(
        here.queue.lock().unwrap().hold(&hold).is_none(),
        "not on the box"
    );
    let s = relay.route(Call::Status, &here);
    assert_eq!(s.status.unwrap()["holds"][0]["holder"], json!("mac/cc-m"));
}

#[test]
fn with_the_hub_away_the_box_decides_on_its_own_files() {
    let here = Inner::new(Box::new(Lone(FakeFleet::new())));
    let link = FakeLink {
        me: "mac".into(),
        hub: Some((
            "lab2x1".into(),
            Arc::new(Inner::new(Box::new(FakeFleet::new()))),
        )),
        asked: Mutex::new(Vec::new()),
    };
    // The hub is listed but the call to it fails: the link dropped mid-way.
    struct Dropped(FakeLink);
    impl Link for Dropped {
        fn me(&self) -> String {
            self.0.me()
        }
        fn hubs(&self) -> Vec<String> {
            self.0.hubs()
        }
        fn call(&self, host: &str, _: &str, _: Duration) -> Result<String, String> {
            Err(format!("the link to {host} went down before it answered"))
        }
    }
    let relay = Relay::new(Box::new(Dropped(link)), false);
    let a = relay.route(start_call("mac/cc-m", json!({})), &here);
    assert_eq!(a.outcome, "placed", "{a:?}");
    let hold = a.hold.expect("a hold");
    assert!(
        here.queue.lock().unwrap().hold(&hold).is_some(),
        "held here"
    );
    assert!(
        relay.said.lock().unwrap().contains("hub lab2x1 away"),
        "said once"
    );
    // No hub linked at all: decided here too.
    let none = Relay::new(
        Box::new(FakeLink {
            me: "mac".into(),
            hub: None,
            asked: Mutex::new(Vec::new()),
        }),
        false,
    );
    assert_eq!(
        none.route(start_call("mac/cc-m", json!({})), &here).outcome,
        "placed"
    );
}

#[test]
fn of_two_hubs_the_smaller_name_decides() {
    let hub = Arc::new(Inner::new(Box::new(FakeFleet::new())));
    let link = FakeLink {
        me: "lab9".into(),
        hub: Some(("lab2x1".into(), Arc::clone(&hub))),
        asked: Mutex::new(Vec::new()),
    };
    assert_eq!(
        Relay::new(Box::new(link), true).hub().as_deref(),
        Some("lab2x1")
    );
    let link = FakeLink {
        me: "lab0".into(),
        hub: Some(("lab2x1".into(), hub)),
        asked: Mutex::new(Vec::new()),
    };
    let relay = Relay::new(Box::new(link), true);
    assert_eq!(relay.hub(), None, "this box is the smaller hub");
}

#[test]
fn a_start_crosses_a_real_peer_link_to_the_hub() {
    let open = |host: &str| {
        letibot_room::peer::Peer::open(
            PeerConfig::new(host, Cookie::of("a word only this LAN knows"))
                .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_tick(Tick::new(60, 40))
                .without_announce(),
        )
        .expect("a peer")
    };
    let (hub_peer, _he) = open("lab2x1");
    let (box_peer, _be) = open("mac");
    let hub = Arc::new(Inner::new(Box::new(FakeFleet::new())));
    let hub_relay = attach(&hub, hub_peer.clone());
    assert_eq!(hub_relay.hub(), None, "the hub decides for itself");
    let here = Arc::new(Inner::new(Box::new(Lone(FakeFleet::new()))));
    let relay = attach(&here, box_peer.clone());
    box_peer.connect_at(hub_peer.addr());
    let deadline = Instant::now() + Duration::from_secs(30);
    while relay.hub().is_none() {
        assert!(Instant::now() < deadline, "the hub's offer never came");
        std::thread::sleep(Duration::from_millis(20));
    }
    let a = relay.route(start_call("mac/cc-m", json!({})), &here);
    assert_eq!(a.outcome, "placed", "{a:?}");
    let hold = a.hold.expect("a hold");
    assert!(
        hub.queue.lock().unwrap().hold(&hold).is_some(),
        "held on the hub"
    );

    hub_peer.stop();
    let deadline = Instant::now() + Duration::from_secs(30);
    while relay.hub().is_some() {
        assert!(
            Instant::now() < deadline,
            "the hub's offer outlived its link"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let b = relay.route(start_call("mac/cc-m", json!({})), &here);
    assert_eq!(b.outcome, "placed");
    assert!(here.queue.lock().unwrap().hold(&b.hold.unwrap()).is_some());
    box_peer.stop();
}
