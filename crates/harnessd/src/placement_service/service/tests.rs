//! The service on a socket of its own, over the fake fleet: a real client, real lines.

use std::path::PathBuf;
use std::time::Duration;

use letibot_placement::wire::{Answer, Call, call};
use serde_json::json;

use super::*;
use crate::placement_service::readers::tests::FakeFleet;

pub(crate) fn temp_socket(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-placement-{tag}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("box.sock")
}

pub(crate) fn start_call(requester: &str, needs: serde_json::Value) -> Call {
    Call::Start {
        worktree: "/tmp/w".into(),
        needs,
        mode: "writes-allowed".into(),
        requester: requester.into(),
        seat: Default::default(),
        sticky: None,
    }
}

fn ask(path: &std::path::Path, c: &Call) -> Answer {
    call(path, c, Duration::from_secs(5)).expect("the service answers")
}

#[test]
fn a_start_is_placed_over_the_socket_and_its_hold_is_shown() {
    let path = temp_socket("placed");
    let svc = Service::start(&path, Box::new(FakeFleet::new()), None).unwrap();
    let a = ask(
        &path,
        &start_call("lab2x1/cc-a", json!({"builds": "rust", "jobs": 20})),
    );
    assert!(a.ok, "{a:?}");
    assert_eq!(a.outcome, "placed");
    assert_eq!(a.host.as_deref(), Some("lab1x2"));
    assert_eq!(a.placement.as_deref(), Some("host:lab1x2"));
    assert_eq!(a.rule.as_deref(), Some("builds-rust"), "{a:?}");
    assert_eq!(a.cargo_jobs, Some(28));
    let hold = a.hold.clone().expect("a hold");
    let s = ask(&path, &Call::Status);
    let holds = &s.status.as_ref().unwrap()["holds"];
    assert_eq!(holds[0]["hold"], json!(hold));
    assert_eq!(holds[0]["holder"], json!("lab2x1/cc-a"));
    let b = ask(
        &path,
        &Call::Started {
            hold: hold.clone(),
            session: "s-1".into(),
        },
    );
    assert!(b.ok);
    assert_eq!(svc.inner.lock().sessions(), vec!["s-1".to_string()]);
}

#[test]
fn a_bad_need_or_unknown_host_is_refused_by_name() {
    let path = temp_socket("refused");
    let _svc = Service::start(&path, Box::new(FakeFleet::new()), None).unwrap();
    let a = ask(&path, &start_call("r", json!({"modle": "x"})));
    assert_eq!(a.outcome, "refused");
    assert!(a.why.contains("`needs.modle` is not a need"), "{}", a.why);
    let a = ask(&path, &start_call("r", json!({"host": {"only": ["lab9"]}})));
    assert!(
        a.why.contains("fixtures/hosts.toml has no such host"),
        "{}",
        a.why
    );
    let a = ask(&path, &start_call("", json!({})));
    assert!(a.why.contains("names its requester"), "{}", a.why);
}

#[test]
fn placed_holds_count_against_the_door_and_a_queued_start_is_released_by_a_close() {
    let path = temp_socket("holds");
    let svc = Service::start(&path, Box::new(FakeFleet::new()), None).unwrap();
    for i in 0..4 {
        let a = ask(&path, &start_call("A", json!({"window": "512k"})));
        assert_eq!(a.door.as_deref(), Some("deepseek41"), "start {i}: {a:?}");
        let hold = a.hold.unwrap();
        ask(
            &path,
            &Call::Started {
                hold,
                session: format!("s-{i}"),
            },
        );
    }
    let q = ask(&path, &start_call("B", json!({"window": "512k"})));
    assert_eq!(q.outcome, "queued", "{q:?}");
    assert_eq!(q.position, Some(1));
    assert!(q.line.contains("deepseek41 4/4"), "{}", q.line);
    let hold = q.hold.clone().unwrap();
    let waiter = {
        let path = path.clone();
        let hold = hold.clone();
        std::thread::spawn(move || {
            call(
                &path,
                &Call::Wait {
                    hold,
                    timeout_ms: 20_000,
                },
                Duration::from_secs(30),
            )
            .unwrap()
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    ask(
        &path,
        &Call::Closed {
            session: "s-0".into(),
        },
    );
    let placed = waiter.join().unwrap();
    assert_eq!(
        placed.outcome, "placed",
        "the wait returns the seat: {placed:?}"
    );
    assert_eq!(placed.hold.as_deref(), Some(hold.as_str()));
    assert_eq!(placed.door.as_deref(), Some("deepseek41"));
    drop(svc);
}

#[test]
fn two_requesters_on_one_door_take_turns_through_the_service() {
    let fleet = FakeFleet::new();
    for s in ["a0", "a1", "a2", "a3"] {
        fleet.live.lock().unwrap().insert(format!("s-{s}"));
    }
    let live = std::sync::Arc::clone(&fleet.live);
    let inner = Inner::new(Box::new(fleet));
    for i in 0..4 {
        let a = inner.handle(start_call("A", json!({"window": "512k"})));
        inner.handle(Call::Started {
            hold: a.hold.unwrap(),
            session: format!("s-a{i}"),
        });
    }
    let a4 = inner.handle(start_call("A", json!({"window": "512k"})));
    let b1 = inner.handle(start_call("B", json!({"window": "512k"})));
    assert_eq!(
        (a4.outcome.as_str(), b1.outcome.as_str()),
        ("queued", "queued")
    );
    // A session ends on its own: the beat sees it gone and the seat is B's, who holds none.
    live.lock().unwrap().remove("s-a0");
    let ev = inner.tick(now_ms());
    assert_eq!(
        ev,
        vec![Event::Granted {
            hold: b1.hold.clone().unwrap(),
            requester: "B".into()
        }]
    );
    let st = inner.handle(Call::Status);
    let holds = st.status.unwrap()["holds"].clone();
    let queued: Vec<&serde_json::Value> = holds
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["state"] == "queued")
        .collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["holder"], "A");
}

#[test]
fn a_wait_on_a_cancelled_hold_says_how_it_ended() {
    let inner = Inner::new(Box::new(FakeFleet::new()));
    let a = inner.handle(start_call("r", json!({})));
    let hold = a.hold.unwrap();
    inner.handle(Call::Cancel { hold: hold.clone() });
    let w = inner.handle(Call::Wait {
        hold,
        timeout_ms: 10,
    });
    assert_eq!(w.outcome, "gone");
    assert!(w.why.contains("cancelled by its requester"), "{}", w.why);
}

#[test]
fn a_second_service_on_the_fleet_lease_is_refused() {
    let path = temp_socket("lease");
    let lease = path.with_extension("lock");
    let _one = Service::start(&path, Box::new(FakeFleet::new()), Some(lease.clone())).unwrap();
    let other = path.with_file_name("box2.sock");
    let e = match Service::start(&other, Box::new(FakeFleet::new()), Some(lease)) {
        Ok(_) => panic!("two services on one lease"),
        Err(e) => e,
    };
    assert!(e.contains("one service per fleet"), "{e}");
}

#[test]
fn a_line_that_is_not_a_call_is_answered_not_dropped() {
    use std::io::{BufRead, BufReader, Write};
    let path = temp_socket("garbage");
    let _svc = Service::start(&path, Box::new(FakeFleet::new()), None).unwrap();
    let mut s = std::os::unix::net::UnixStream::connect(&path).unwrap();
    s.write_all(b"{\"verb\":\"placement.launch\"}\n").unwrap();
    let mut back = String::new();
    BufReader::new(s).read_line(&mut back).unwrap();
    let a: Answer = serde_json::from_str(&back).unwrap();
    assert!(!a.ok && a.why.contains("not a placement call"), "{a:?}");
}
