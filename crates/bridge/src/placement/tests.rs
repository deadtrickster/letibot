//! The bridge's half against a fake socket: what it sends, and what it does with each answer.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::mpsc;

use letibot_placement::wire::Answer;
use serde_json::{Value, json};

use super::*;

fn temp_socket(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-bridge-placement-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("box.sock")
}

/// A one-call fake service: answers `reply` to the first line and hands that line back.
fn fake(path: &Path, reply: String) -> mpsc::Receiver<Value> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        let mut w = s.try_clone().unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        let _ = tx.send(serde_json::from_str(&line).unwrap_or(Value::Null));
        w.write_all(reply.as_bytes()).unwrap();
        w.write_all(b"\n").unwrap();
    });
    rx
}

fn placed_reply() -> String {
    serde_json::to_string(&Answer {
        ok: true,
        outcome: "placed".into(),
        hold: Some("p-7".into()),
        door: Some("darwin-fork".into()),
        model: Some("darwin".into()),
        host: Some("lab1x1".into()),
        placement: Some("host:lab1x1".into()),
        rule: Some("builds-rust".into()),
        cargo_jobs: Some(12),
        why: "builds-rust: lab1x1 12 spare cores, darwin-fork 1/2 free".into(),
        ..Answer::default()
    })
    .unwrap()
}

#[test]
fn a_placed_answer_is_read_and_the_request_carries_the_seat_not_a_pin() {
    let path = temp_socket("placed");
    let sent = fake(&path, placed_reply());
    let asked = ask(
        &path,
        "/w",
        &json!({"builds": "rust"}),
        "writes-allowed",
        "lab2x1/cc-x",
    );
    let Asked::Placed(a) = asked else {
        panic!("{asked:?}")
    };
    assert_eq!(a.door.as_deref(), Some("darwin-fork"));
    let line = sent.recv().unwrap();
    assert_eq!(line["verb"], "placement.start");
    assert_eq!(line["requester"], "lab2x1/cc-x");
    assert_eq!(line["needs"], json!({"builds": "rust"}));
    for pin in ["model", "host", "vm"] {
        assert!(
            line.get(pin).is_none(),
            "a start never names `{pin}`: {line}"
        );
    }
    let brief = brief_for("do it", &a);
    assert!(brief.contains("CARGO_BUILD_JOBS=12 on lab1x1"), "{brief}");
}

#[test]
fn a_refusal_is_said_by_the_services_own_words() {
    let path = temp_socket("refused");
    let _sent = fake(
        &path,
        serde_json::to_string(&Answer::refused(
            "no door in /c/providers.toml has a 1024k window",
        ))
        .unwrap(),
    );
    match ask(&path, "/w", &json!({"window": "1m"}), "writes-allowed", "s") {
        Asked::Refused(why) => assert!(why.contains("/c/providers.toml"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_socket_is_away_and_names_where_it_looked() {
    let path = temp_socket("away");
    match ask(&path, "/w", &json!({}), "writes-allowed", "s") {
        Asked::Away(said) => {
            assert!(said.contains(&path.display().to_string()), "{said}");
            assert!(said.contains("as it would without `needs`"), "{said}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_answer_this_bridge_cannot_read_is_away_not_an_error() {
    let path = temp_socket("garbage");
    let _sent = fake(&path, "{\"ok\":true,\"outcome\":\"teleported\"}".into());
    assert!(matches!(
        ask(&path, "/w", &json!({}), "writes-allowed", "s"),
        Asked::Away(_)
    ));
    let path = temp_socket("garbage2");
    let _sent = fake(&path, "not json".into());
    assert!(matches!(
        ask(&path, "/w", &json!({}), "writes-allowed", "s"),
        Asked::Away(_)
    ));
}

#[test]
fn a_queued_answer_keeps_its_hold() {
    let path = temp_socket("queued");
    let reply = serde_json::to_string(&Answer {
        ok: true,
        outcome: "queued".into(),
        hold: Some("p-2".into()),
        position: Some(1),
        why: "no 512k seat free".into(),
        ..Answer::default()
    })
    .unwrap();
    let _sent = fake(&path, reply);
    match ask(
        &path,
        "/w",
        &json!({"window": "512k"}),
        "writes-allowed",
        "s",
    ) {
        Asked::Queued(a) => assert_eq!(a.hold.as_deref(), Some("p-2")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_warning_is_added_beside_any_already_there() {
    let mut v = json!({"session": "s-1"});
    warn(&mut v, AWAY, "first");
    warn(&mut v, PINNED, "second");
    assert_eq!(v["warnings"][0]["code"], AWAY);
    assert_eq!(v["warnings"][1]["code"], PINNED);
}

/// A fake service for several calls, one connection each: the answers in order, then silence.
fn fake_many(path: &Path, replies: Vec<String>) -> mpsc::Receiver<Value> {
    let listener = UnixListener::bind(path).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((s, _)) = listener.accept() else {
                return;
            };
            let mut w = s.try_clone().unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            let _ = tx.send(serde_json::from_str(&line).unwrap_or(Value::Null));
            w.write_all(reply.as_bytes()).unwrap();
            w.write_all(b"\n").unwrap();
        }
    });
    rx
}

fn a_seat(tag: &str) -> crate::seat::Seat {
    use std::collections::HashMap;
    use std::sync::Mutex;
    let dir = std::env::temp_dir().join(format!(
        "letibot-bridge-placement-seat-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    letibot_tokencore::store::Store::open(&path).expect("the store");
    crate::seat::Seat::new("cc@t", "cc@t", path, Arc::new(Mutex::new(HashMap::new())))
}

fn answer(outcome: &str, line: &str) -> String {
    serde_json::to_string(&Answer {
        ok: outcome != "gone",
        outcome: outcome.into(),
        hold: Some("p-2".into()),
        door: (outcome == "placed").then(|| "mia".to_string()),
        line: line.into(),
        why: line.into(),
        ..Answer::default()
    })
    .unwrap()
}

#[test]
fn a_queued_row_waits_on_its_hold_until_the_follower_frees_it() {
    use letibot_tokencore::store::TodoNeed;
    let seat = a_seat("follow");
    let words = row_words("p-2", "build the thing\nmore lines");
    assert_eq!(words, "start p-2: build the thing");
    seat.placement_queued("p-2", &words, 1);
    assert!(matches!(
        &seat.rows()[0].needs[..],
        [TodoNeed::Placement { id, position: 1, .. }] if id == "p-2"
    ));
    let path = temp_socket("follow");
    let sent = fake_many(
        &path,
        vec![
            answer("queued", "queued #1: mia 3/3"),
            answer("placed", "mia, tools on this box"),
            answer("placed", "mia, tools on this box"),
            answer("ok", ""),
        ],
    );
    follow_on(
        &seat,
        &path,
        "p-2",
        Duration::from_millis(20),
        Duration::ZERO,
    );
    assert!(
        seat.rows()[0].needs.is_empty(),
        "placed frees the row's wait"
    );
    let verbs: Vec<String> = sent
        .try_iter()
        .map(|v| v["verb"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        verbs,
        [
            "placement.wait",
            "placement.wait",
            "placement.wait",
            "placement.cancel"
        ],
        "a placed hold nobody starts is kept, then given back"
    );
}

#[test]
fn a_started_hold_moves_the_row_onto_the_child() {
    use letibot_tokencore::store::TodoNeed;
    let seat = a_seat("started");
    seat.placement_queued("p-3", "start p-3: x", 2);
    seat.placement_started("p-3", "s-9");
    assert_eq!(
        seat.rows()[0].needs,
        vec![TodoNeed::Child { id: "s-9".into() }]
    );
}

#[test]
fn a_service_that_goes_away_frees_the_row_and_says_so() {
    let seat = a_seat("away");
    seat.placement_queued("p-4", "start p-4: x", 1);
    let path = temp_socket("follow-away");
    follow_on(
        &seat,
        &path,
        "p-4",
        Duration::from_millis(20),
        Duration::from_secs(1),
    );
    assert!(seat.rows()[0].needs.is_empty());
}
