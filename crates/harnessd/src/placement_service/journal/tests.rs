//! The service's rows and what it learns back from the day files.

use std::os::unix::fs::PermissionsExt;

use letibot_placement::{Needs, Placed, Request};
use serde_json::{Value, json};

use super::*;

fn outcome(ts: u64, key: &str, door: &str, tps: f64, fail: Option<&str>) -> Value {
    json!({"kind": "outcome", "ts_ms": ts, "key": key, "door": door, "decode_tps": tps,
           "fail": fail})
}

fn start(ts: u64, key: &str, door: &str, need: &str, by: &str, ladder: Option<&str>) -> Value {
    json!({"kind": "start", "ts_ms": ts, "key": key, "door": door, "host": "lab2x1",
           "need": need, "decided_by": by,
           "ladder": ladder.map(|d| json!({"door": d, "host": "lab2x1"}))})
}

#[test]
fn a_door_is_believed_after_enough_turns_and_an_abort_is_not_its_fault() {
    let mut rows = Vec::new();
    for i in 0..4 {
        rows.push(outcome(i, "k", "mia", 40.0, Some("failed")));
    }
    rows.push(outcome(5, "k", "mia", 20.0, Some("aborted")));
    let l = learn(&rows);
    assert_eq!(l.doors["mia"].fail_rate, None, "four turns are not enough");
    assert_eq!(l.doors["mia"].tps, Some(36.0));
    rows.push(outcome(6, "k", "mia", 40.0, None));
    let l = learn(&rows);
    assert_eq!(l.doors["mia"].turns, 5, "the abort is not counted");
    assert_eq!(l.doors["mia"].fail_rate, Some(0.8));
    assert_eq!(l.doors["mia"].wall_rate, Some(0.0));
}

#[test]
fn a_need_class_is_joined_from_the_start_row_and_a_start_ends_at_its_next_turn() {
    let mut rows = vec![start(1, "a", "mia", "window", "ladder", None)];
    for i in 0..5 {
        rows.push(outcome(10 + i, "a", "mia", 30.0, Some("wall")));
    }
    rows.push(start(20, "b", "mia", "plain", "qwen4", Some("deepseek41")));
    rows.push(outcome(21, "b", "mia", 30.0, None));
    let l = learn(&rows);
    assert_eq!(
        l.by_need[&("mia".to_string(), "window".to_string())].wall_rate,
        Some(1.0)
    );
    assert_eq!(l.starts[0].ended.as_deref(), Some("wall"));
    assert_eq!(l.starts[1].ended.as_deref(), Some("ok"));
    assert_eq!(
        l.starts[1].ladder,
        Some(("deepseek41".into(), "lab2x1".into()))
    );
    assert_eq!(l.last_bad["a"], (14, "wall".to_string(), "mia".to_string()));
    let mut snap = letibot_placement::Snapshot::default();
    snap.doors.push(letibot_placement::Door {
        name: "mia".into(),
        ..Default::default()
    });
    l.apply(&mut snap);
    assert_eq!(snap.doors[0].fail_by_need["window"], 1.0);
    assert_eq!(snap.doors[0].tps, Some(30.0));
}

fn dir(tag: &str) -> std::path::PathBuf {
    let d = letibot_testenv::temp_dir().join(format!(
        "letibot-pjournal-{tag}-{}-{}",
        std::process::id(),
        crate::placement::now_ms()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn placed() -> (Placed, Request) {
    let req = Request {
        needs: Needs::parse(&json!({"builds": "rust"})).unwrap(),
        requester: "lab2x1/cc-a".into(),
        ..Request::default()
    };
    let p = Placed {
        door: "darwin-fork".into(),
        model: "darwin".into(),
        pool: "http://192.168.1.79:8084".into(),
        host: Some("lab1x2".into()),
        vm: None,
        rule: letibot_placement::Rule::Default,
        decided_by: letibot_placement::DecidedBy::Qwen4,
        why: "x".into(),
        candidates: vec![
            letibot_placement::Candidate {
                door: "darwin-fork".into(),
                host: Some("lab1x1".into()),
            },
            letibot_placement::Candidate {
                door: "darwin-fork".into(),
                host: Some("lab1x2".into()),
            },
        ],
        cargo_jobs: Some(8),
        ladder_pick: Some(letibot_placement::Candidate {
            door: "darwin-fork".into(),
            host: Some("lab1x1".into()),
        }),
        brain: Some("darwin-fork lab1x2".into()),
    };
    (p, req)
}

#[test]
fn a_start_row_names_hosts_by_name_and_holds_no_session_or_address() {
    let d = dir("row");
    let j = LogJournal::at("a".repeat(64), d.join("placement"));
    let (p, req) = placed();
    j.write(
        "start",
        "s-1792687430252160872",
        start_fields(&p, &req, "lab2x1", 1200),
    );
    let rows = j.rows();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r["kind"], "start");
    assert_eq!(r["key"], json!(j.key("s-1792687430252160872").unwrap()));
    assert_eq!(r["host"], "lab1x2");
    assert_eq!(r["need"], "build");
    assert_eq!(r["decided_by"], "qwen4");
    assert_eq!(r["ladder"]["host"], "lab1x1");
    assert_eq!(r["brain"], "darwin-fork lab1x2");
    assert_eq!(r["candidates"][0]["host"], "lab1x1");
    let text = r.to_string();
    assert!(!text.contains("s-1792687430252160872"), "{text}");
    assert!(
        !text.contains("192.168"),
        "the pool's address stays out: {text}"
    );
    assert!(!text.contains('/'), "no path, no url, no seat id: {text}");
    let file = std::fs::read_dir(d.join("placement"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn a_move_row_says_where_from_and_yesterday_is_read_back_compressed() {
    let d = dir("days");
    let now = crate::placement::now_ms();
    let log = crate::placement::Log::new("b".repeat(64), d.clone());
    log.write_at(
        "outcome",
        "s-1",
        now - 86_400_000,
        crate::placement::fields(&[("door", json!("mia")), ("fail", json!("wall"))]),
    )
    .unwrap();
    let (p, req) = placed();
    let mut from = p.clone();
    from.door = "mia".into();
    from.host = None;
    log.write_at(
        "move",
        "s-1",
        now,
        move_fields(&from, &p, &req, "lab2x1", 0),
    )
    .unwrap();
    assert!(
        std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".jsonl.zst")),
        "yesterday closed when today first wrote"
    );
    let rows = read_days(&d, now);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["kind"], "outcome");
    assert_eq!(rows[1]["from_door"], "mia");
    assert_eq!(rows[1]["from_host"], "lab2x1");
    assert_eq!(rows[1]["door"], "darwin-fork");
}
