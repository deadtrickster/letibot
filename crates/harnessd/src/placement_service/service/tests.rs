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
    assert_eq!(
        svc.inner.state.lock().unwrap().holds[&hold]
            .session
            .as_deref(),
        Some("s-1")
    );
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
fn placed_holds_count_against_the_door_until_their_session_closes() {
    let path = temp_socket("holds");
    let _svc = Service::start(&path, Box::new(FakeFleet::new()), None).unwrap();
    let mut holds = Vec::new();
    for i in 0..4 {
        let a = ask(&path, &start_call("r", json!({"window": "512k"})));
        assert_eq!(a.door.as_deref(), Some("deepseek41"), "start {i}: {a:?}");
        let hold = a.hold.unwrap();
        ask(
            &path,
            &Call::Started {
                hold: hold.clone(),
                session: format!("s-{i}"),
            },
        );
        holds.push(hold);
    }
    let full = ask(&path, &start_call("r", json!({"window": "512k"})));
    assert!(!full.ok && full.why.contains("deepseek41 4/4"), "{full:?}");
    ask(
        &path,
        &Call::Closed {
            session: "s-0".into(),
        },
    );
    let a = ask(&path, &start_call("r", json!({"window": "512k"})));
    assert_eq!(
        a.outcome, "placed",
        "a closed session frees its seat: {a:?}"
    );
}

#[test]
fn the_sweep_lapses_an_unbound_hold_and_one_whose_session_is_gone() {
    let fleet = FakeFleet::new();
    fleet.live.lock().unwrap().insert("s-live".into());
    let inner = Inner::new(Box::new(fleet));
    let a = inner.handle(start_call("r", json!({})));
    let b = inner.handle(start_call("r", json!({})));
    let c = inner.handle(start_call("r", json!({})));
    inner.handle(Call::Started {
        hold: b.hold.clone().unwrap(),
        session: "s-live".into(),
    });
    inner.handle(Call::Started {
        hold: c.hold.clone().unwrap(),
        session: "s-gone".into(),
    });
    inner.sweep(now_ms());
    let left: Vec<String> = inner.state.lock().unwrap().holds.keys().cloned().collect();
    assert_eq!(left, vec![a.hold.clone().unwrap(), b.hold.clone().unwrap()]);
    inner.sweep(now_ms() + LEASE_GRACE_MS + 1);
    let left: Vec<String> = inner.state.lock().unwrap().holds.keys().cloned().collect();
    assert_eq!(left, vec![b.hold.unwrap()], "unbound past the grace lapses");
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
