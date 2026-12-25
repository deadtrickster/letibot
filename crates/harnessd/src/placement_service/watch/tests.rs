//! The watchers on hand-built snapshots: a line per change, said once, nothing moved.

use letibot_placement::{Door, HostState, Needs, Offer, Queue, Request, Snapshot};
use serde_json::json;

use super::*;
use crate::placement_service::journal::Learned;

fn door(name: &str, pool: &str, window: u64, taken: Option<usize>) -> Door {
    Door {
        name: name.into(),
        model: name.into(),
        pool: pool.into(),
        window: Some(window),
        cap: Some(2),
        taken,
        price: Some(0.0),
        ..Door::default()
    }
}

fn snap() -> Snapshot {
    let mut lab1x2 = HostState {
        name: "lab1x2".into(),
        cores: Some(24),
        spare: Some(20.0),
        probe: Probe::Ok,
        ..HostState::default()
    };
    lab1x2.flags = vec!["build".into()];
    lab1x2.rust = true;
    Snapshot {
        local: "lab2x1".into(),
        doors: vec![
            door("darwin", "http://d", 262_144, Some(0)),
            door("mia", "http://m", 500_000, Some(0)),
        ],
        hosts: vec![lab1x2],
        default_door: Some("darwin".into()),
        fallback: vec!["mia".into()],
        ..Snapshot::default()
    }
}

fn bound(q: &mut Queue, s: &Snapshot, needs: serde_json::Value, session: &str) -> String {
    let req = Request {
        needs: Needs::parse(&needs).unwrap(),
        requester: "lab2x1/cc-a".into(),
        ..Request::default()
    };
    let Offer::Placed { hold, .. } = q.offer(s, req, 10).0 else {
        panic!("placed")
    };
    q.bind(&hold, session);
    hold
}

fn key(s: &str) -> Option<String> {
    Some(format!("k-{s}"))
}

fn lines(ev: &[Event]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            Event::Told { line, .. } => Some(line.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_wall_proposes_the_bigger_door_with_a_free_seat_once() {
    let s = snap();
    let mut q = Queue::new();
    bound(&mut q, &s, json!({}), "s-1");
    let mut l = Learned::default();
    let mut w = Watch::default();
    assert!(w.beat(&q.fold(s.clone()), &q, &l, &key).is_empty());
    l.last_bad
        .insert("k-s-1".into(), (20, "wall".into(), "darwin".into()));
    let said = lines(&w.beat(&q.fold(s.clone()), &q, &l, &key));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("s-1 hit the context wall on darwin (256k)"),
        "{}",
        said[0]
    );
    assert!(
        said[0].contains("mia has a 488k window and a free seat"),
        "{}",
        said[0]
    );
    assert!(
        w.beat(&q.fold(s.clone()), &q, &l, &key).is_empty(),
        "said once"
    );
    l.last_bad
        .insert("k-s-1".into(), (5, "wall".into(), "darwin".into()));
    let mut w = Watch::default();
    assert!(
        w.beat(&q.fold(s), &q, &l, &key).is_empty(),
        "a wall before the placement is not this session's"
    );
}

#[test]
fn a_stall_is_told_with_its_evidence_and_never_a_kill() {
    let mut s = snap();
    s.doors[1].taken = Some(2);
    let mut q = Queue::new();
    bound(&mut q, &s, json!({}), "s-1");
    let mut l = Learned::default();
    l.last_bad
        .insert("k-s-1".into(), (20, "stalled".into(), "darwin".into()));
    let said = lines(&Watch::default().beat(&q.fold(s.clone()), &q, &l, &key));
    assert!(said[0].contains("wandering on darwin"), "{}", said[0]);
    assert!(said[0].contains("No bigger door now"), "{}", said[0]);
    assert!(said[0].contains("Never killed"), "{}", said[0]);
}

#[test]
fn a_door_that_stops_answering_is_told_once_with_its_fallback_and_again_when_back() {
    let s = snap();
    let mut q = Queue::new();
    bound(&mut q, &s, json!({}), "s-1");
    let l = Learned::default();
    let mut w = Watch::default();
    assert!(w.beat(&q.fold(s.clone()), &q, &l, &key).is_empty());
    let mut down = s.clone();
    down.doors[0].taken = None;
    let said = lines(&w.beat(&q.fold(down.clone()), &q, &l, &key));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("darwin stopped answering"), "{}", said[0]);
    assert!(said[0].contains("moves to mia (2 free)"), "{}", said[0]);
    assert!(w.beat(&q.fold(down), &q, &l, &key).is_empty());
    let said = lines(&w.beat(&q.fold(s), &q, &l, &key));
    assert_eq!(said, vec!["s-1: darwin answers again".to_string()]);
}

#[test]
fn a_host_down_tells_its_sessions_and_the_operator_and_moves_nothing() {
    let s = snap();
    let mut q = Queue::new();
    bound(&mut q, &s, json!({"builds": "rust"}), "s-1");
    let l = Learned::default();
    let mut w = Watch::default();
    assert!(w.beat(&q.fold(s.clone()), &q, &l, &key).is_empty());
    let mut down = s.clone();
    down.hosts[0].probe = Probe::Failed("ssh: no route".into());
    let ev = w.beat(&q.fold(down), &q, &l, &key);
    let said = lines(&ev);
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said[0].contains("host lab1x2 stopped answering its probe"),
        "{}",
        said[0]
    );
    assert!(said[0].contains("nothing was moved"), "{}", said[0]);
    assert!(matches!(&ev[1], Event::Told { requester, .. } if requester == OPERATOR));
    assert_eq!(q.bound_to("s-1").unwrap().holder, "lab2x1/cc-a");
}
