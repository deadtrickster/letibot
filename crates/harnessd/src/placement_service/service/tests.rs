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
    // The seat default is the TEST's answer. A box whose files say `vm` would take the warm tap
    // lab1x2 has and answer `vm:lab1x2`, and that is a fact about the box, not about this call.
    let inner = Inner::new(Box::new(FakeFleet::new())).with_seat_default(|_| SeatDefault::Host);
    let svc = Service::start_with(&path, inner, None).unwrap();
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
    assert!(
        a.why.contains("[seat] default"),
        "the file's word is said, not silently applied: {}",
        a.why
    );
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

/// The other half of the same call: a headless start whose `[seat] default` says `vm` takes the
/// warm tap the fleet has. This is the gap closing - `vm_ready` used to be filled only to decline,
/// so the service answered `host:` for every seat and the file's word never reached the ladder.
#[test]
fn a_vm_seat_takes_the_warm_tap_the_fleet_has() {
    let path = temp_socket("vm-seat");
    let inner = Inner::new(Box::new(FakeFleet::new())).with_seat_default(|_| SeatDefault::Vm);
    let _svc = Service::start_with(&path, inner, None).unwrap();
    let a = ask(
        &path,
        &start_call("lab2x1/cc-a", json!({"builds": "rust", "jobs": 20})),
    );
    assert!(a.ok, "{a:?}");
    assert_eq!(a.host.as_deref(), Some("lab1x2"));
    assert_eq!(a.placement.as_deref(), Some("vm:lab1x2"), "{a:?}");
    assert!(
        !a.why.contains("firecode tap") && !a.why.contains("[seat] default"),
        "nothing ran out and nothing fell back: {:?}",
        a.why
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

// --- the log's rows, qwen4, moves and the restart report (P5-P7) ---

use std::sync::{Arc, Mutex as StdMutex};

use crate::placement_service::brain::{Asked, Brain};
use crate::placement_service::journal::MemJournal;

struct FakeBrain {
    answers: StdMutex<Vec<Result<String, Asked>>>,
    asked: StdMutex<Vec<String>>,
}

impl Brain for Arc<FakeBrain> {
    fn ask(&self, _: &str, user: &str) -> Result<String, Asked> {
        self.asked.lock().unwrap().push(user.to_string());
        let mut a = self.answers.lock().unwrap();
        if a.is_empty() {
            Err(Asked::Failed("no more answers".into()))
        } else {
            a.remove(0)
        }
    }
}

#[derive(Default)]
struct Heard(StdMutex<Vec<(String, String)>>);

impl Tell for Arc<Heard> {
    fn tell(&self, to: &str, line: &str) {
        self.0.lock().unwrap().push((to.into(), line.into()));
    }
}

/// lab1x1 and lab1x2 with the same spare cores: a rust start is a close call between them.
fn even_fleet() -> FakeFleet {
    let mut f = FakeFleet::new();
    f.probes
        .insert("lab1x1".into(), Ok((32, "4.0 4.0 4.0".into())));
    f.probes
        .insert("lab1x2".into(), Ok((32, "8.0 8.0 8.0".into())));
    f
}

struct Rig {
    path: PathBuf,
    svc: Service,
    journal: Arc<MemJournal>,
    brain: Arc<FakeBrain>,
    heard: Arc<Heard>,
}

fn rig(tag: &str, fleet: FakeFleet, answers: Vec<Result<String, Asked>>) -> Rig {
    let path = temp_socket(tag);
    let journal = Arc::new(MemJournal::default());
    let brain = Arc::new(FakeBrain {
        answers: StdMutex::new(answers),
        asked: StdMutex::new(Vec::new()),
    });
    let heard = Arc::new(Heard::default());
    let inner = Inner::new(Box::new(fleet))
        .with_journal(Box::new(Arc::clone(&journal)))
        .with_brain(Some(Box::new(Arc::clone(&brain))))
        .with_tell(Box::new(Arc::clone(&heard)))
        .with_holds_file(path.with_extension("holds.json"));
    let svc = Service::start_with(&path, inner, None).unwrap();
    Rig {
        path,
        svc,
        journal,
        brain,
        heard,
    }
}

fn rust_start() -> Call {
    start_call("lab2x1/cc-a", json!({"builds": "rust", "jobs": 8}))
}

#[test]
fn qwen4_picks_the_close_call_and_the_start_row_keeps_its_line_and_the_ladders_pick() {
    let r = rig("qwen4", even_fleet(), vec![Ok("darwin lab1x2".into())]);
    let a = ask(&r.path, &rust_start());
    assert_eq!(a.outcome, "placed", "{a:?}");
    assert_eq!(a.decided_by.as_deref(), Some("qwen4"), "{a:?}");
    assert_eq!(a.host.as_deref(), Some("lab1x2"));
    let prompt = r.brain.asked.lock().unwrap()[0].clone();
    assert!(prompt.contains("Needs: builds rust (8 jobs)."), "{prompt}");
    assert!(
        prompt.contains("| lab1x1 |") && prompt.contains("| lab1x2 |"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("cc-a") && !prompt.contains("192.168"),
        "{prompt}"
    );
    let hold = a.hold.unwrap();
    assert!(
        ask(
            &r.path,
            &Call::Started {
                hold,
                session: "s-q".into()
            }
        )
        .ok
    );
    let rows = r.journal.rows.lock().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "start");
    assert_eq!(rows[0]["key"], json!(MemJournal::key_of("s-q")));
    assert_eq!(rows[0]["decided_by"], "qwen4");
    assert_eq!(rows[0]["brain"], "darwin lab1x2");
    assert_eq!(
        rows[0]["ladder"],
        json!({"door": "darwin", "host": "lab1x1"})
    );
    assert_eq!(rows[0]["host"], "lab1x2");
    drop(r.svc);
}

#[test]
fn an_off_list_or_absent_brain_leaves_rule_nines_winner_and_says_why() {
    let r = rig(
        "offlist",
        even_fleet(),
        vec![
            Ok("mia lab1x2".into()),
            Err(Asked::Timeout),
            Err(Asked::Timeout),
        ],
    );
    let a = ask(&r.path, &rust_start());
    assert_eq!(a.decided_by.as_deref(), Some("default"), "{a:?}");
    assert_eq!(a.host.as_deref(), Some("lab1x1"));
    ask(
        &r.path,
        &Call::Started {
            hold: a.hold.unwrap(),
            session: "s-1".into(),
        },
    );
    let b = ask(
        &r.path,
        &start_call("lab2x1/cc-b", json!({"builds": "rust", "jobs": 8})),
    );
    assert_eq!(b.decided_by.as_deref(), Some("default"), "{b:?}");
    ask(
        &r.path,
        &Call::Started {
            hold: b.hold.unwrap(),
            session: "s-2".into(),
        },
    );
    let rows = r.journal.rows.lock().unwrap().clone();
    assert_eq!(rows[0]["brain"], "qwen4_off_list: mia lab1x2");
    assert_eq!(rows[1]["brain"], "qwen4_unavailable");
    assert_eq!(
        r.brain.asked.lock().unwrap().len(),
        3,
        "one retry on a timeout"
    );
}

#[test]
fn qwen4_off_for_a_class_is_not_asked_and_rearm_turns_it_back() {
    let r = rig("gateoff", even_fleet(), vec![]);
    let seed = |key: &str, ts: u64, fail: &str| {
        vec![
            json!({"kind": "start", "ts_ms": ts, "key": key, "need": "build", "door": "darwin",
                   "host": "lab1x2", "decided_by": "qwen4",
                   "ladder": {"door": "darwin", "host": "lab1x1"}}),
            json!({"kind": "outcome", "ts_ms": ts + 1, "key": key, "door": "darwin",
                   "fail": fail}),
        ]
    };
    let mut rows = seed("a", 1, "wall");
    rows.extend(seed("b", 3, "failed"));
    *r.journal.seeded.lock().unwrap() = rows;
    r.svc.inner.relearn();
    let a = ask(&r.path, &rust_start());
    assert_eq!(a.decided_by.as_deref(), Some("default"));
    assert!(
        r.brain.asked.lock().unwrap().is_empty(),
        "not asked while off"
    );
    let heard = r.heard.0.lock().unwrap().clone();
    assert!(
        heard
            .iter()
            .any(|(to, l)| to == "operator" && l.contains("qwen4 off for `build`")),
        "{heard:?}"
    );
    let s = ask(&r.path, &Call::Status);
    assert!(s.status.unwrap()["qwen4_off"]["build"].is_string());
    assert!(
        ask(
            &r.path,
            &Call::Rearm {
                need: "build".into()
            }
        )
        .ok
    );
    assert_eq!(
        ask(
            &r.path,
            &Call::Rearm {
                need: "build".into()
            }
        )
        .outcome,
        "refused"
    );
}

#[test]
fn a_move_is_a_proposal_whose_binding_releases_the_old_seat_and_writes_a_move_row() {
    let r = rig("move", FakeFleet::new(), vec![]);
    let a = ask(&r.path, &start_call("lab2x1/cc-a", json!({})));
    assert_eq!(a.door.as_deref(), Some("darwin"), "{a:?}");
    ask(
        &r.path,
        &Call::Started {
            hold: a.hold.clone().unwrap(),
            session: "s-m".into(),
        },
    );
    let same = ask(
        &r.path,
        &Call::Move {
            session: "s-m".into(),
            needs: json!({}),
            requester: "lab2x1/cc-a".into(),
        },
    );
    assert_eq!(same.outcome, "stays", "{same:?}");
    let m = ask(
        &r.path,
        &Call::Move {
            session: "s-m".into(),
            needs: json!({"window": "500k"}),
            requester: "lab2x1/cc-a".into(),
        },
    );
    assert_eq!(m.outcome, "placed", "{m:?}");
    assert_eq!(m.door.as_deref(), Some("deepseek41"));
    assert!(m.line.starts_with("move s-m to deepseek41"), "{}", m.line);
    let moved = m.hold.unwrap();
    assert!(
        ask(
            &r.path,
            &Call::Started {
                hold: moved.clone(),
                session: "s-m".into()
            }
        )
        .ok
    );
    let q = r.svc.inner.lock();
    assert_eq!(q.bound_to("s-m").unwrap().id, moved);
    assert!(
        q.hold(a.hold.as_deref().unwrap()).is_none(),
        "the old seat is free"
    );
    drop(q);
    let rows = r.journal.rows.lock().unwrap().clone();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["kind"], "move");
    assert_eq!(rows[1]["from_door"], "darwin");
    assert_eq!(rows[1]["door"], "deepseek41");
}

#[test]
fn a_restarted_service_holds_the_seats_that_came_back_and_says_which_did_not() {
    let path = temp_socket("restart");
    let holds = path.with_extension("holds.json");
    let fleet = FakeFleet::new();
    let live = Arc::clone(&fleet.live);
    let inner = Inner::new(Box::new(fleet)).with_holds_file(holds.clone());
    let svc = Service::start_with(&path, inner, None).unwrap();
    for (who, s) in [("lab2x1/cc-a", "s-back"), ("lab2x1/cc-b", "s-gone")] {
        let a = ask(&path, &start_call(who, json!({})));
        ask(
            &path,
            &Call::Started {
                hold: a.hold.unwrap(),
                session: s.into(),
            },
        );
    }
    drop(svc);
    live.lock().unwrap().insert("s-back".into());
    let mut fleet = FakeFleet::new();
    fleet.live = Arc::clone(&live);
    let heard = Arc::new(Heard::default());
    let inner = Inner::new(Box::new(fleet))
        .with_holds_file(holds)
        .with_tell(Box::new(Arc::clone(&heard)));
    let svc = Service::start_with(&path, inner, None).unwrap();
    assert_eq!(svc.inner.lock().sessions(), vec!["s-back".to_string()]);
    let heard = heard.0.lock().unwrap().clone();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0].0, "operator");
    assert!(
        heard[0]
            .1
            .contains("1 came back, 1 did not: s-gone (darwin"),
        "{}",
        heard[0].1
    );
}
