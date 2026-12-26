//! The running-children cap and the same-objective refusal (`[subagents]`).

use std::sync::Arc;

use crate::harness::admission::{Admission, Admit};
use crate::harness::children::{
    QUEUED_STOP, TaskSlot, admit_under_caps, finish_child_thread, same_objective_refusal,
};
use crate::leticode_config::{ChildLimits, WhenFull};
use letibot_tools::builtins::task::TaskStatus;

fn limits(per_tree: usize, per_daemon: usize, when_full: WhenFull) -> ChildLimits {
    ChildLimits {
        per_tree,
        per_daemon,
        when_full,
    }
}

fn done() -> TaskStatus {
    TaskStatus::Done {
        answer: "finished".into(),
        child: None,
    }
}

/// Two running children fill a tree capped at two: the third is refused by name, another tree
/// still gets a place, and the daemon cap holds across trees.
#[test]
fn the_cap_holds_per_tree_and_per_daemon() {
    let adm = Arc::new(Admission::default());
    let cap = limits(2, 3, WhenFull::Refuse);
    let a = Arc::new(TaskSlot::new("s-root"));
    let b = Arc::new(TaskSlot::new("s-root"));
    let slots = vec![
        ("s-root-sub-1".to_string(), a.clone()),
        ("s-root-sub-2".to_string(), b.clone()),
    ];
    for slot in [&a, &b] {
        match admit_under_caps(&adm, 1, cap, &slots) {
            Ok(Admit::Now(p)) => slot.hold(p),
            _ => panic!("a place under the cap"),
        }
    }
    let why = match admit_under_caps(&adm, 1, cap, &slots) {
        Err(why) => why,
        Ok(_) => panic!("a third child in a tree capped at two"),
    };
    assert!(why.contains("`[subagents] max_running` is 2"), "{why}");
    assert!(
        why.contains("s-root-sub-1") && why.contains("s-root-sub-2"),
        "{why}"
    );
    assert!(why.contains("task_result"), "{why}");

    // Another tree has its own two, and the daemon's three stop it at one.
    let other = Arc::new(TaskSlot::new("s-other"));
    match admit_under_caps(&adm, 2, cap, &[]) {
        Ok(Admit::Now(p)) => other.hold(p),
        _ => panic!("another tree has room"),
    }
    let why = match admit_under_caps(&adm, 2, cap, &[]) {
        Err(why) => why,
        Ok(_) => panic!("a fourth child in a daemon capped at three"),
    };
    assert!(why.contains("daemon_max_running` is 3"), "{why}");
    assert_eq!(adm.running(), 3);

    // An answer frees the place.
    a.settle(done());
    assert_eq!(adm.running(), 2);
    assert!(matches!(
        admit_under_caps(&adm, 1, cap, &slots),
        Ok(Admit::Now(_))
    ));
}

/// Under `queue` a spawn over the cap waits, and starts as soon as a running child answers.
#[test]
fn a_queued_spawn_starts_when_a_running_child_finishes() {
    let adm = Arc::new(Admission::default());
    let cap = limits(1, 32, WhenFull::Queue);
    let running = Arc::new(TaskSlot::new("s-root"));
    match admit_under_caps(&adm, 7, cap, &[]) {
        Ok(Admit::Now(p)) => running.hold(p),
        _ => panic!("the first child runs"),
    }
    let waiting = match admit_under_caps(&adm, 7, cap, &[]) {
        Ok(Admit::Wait(l)) => l,
        _ => panic!("the second child queues"),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let adm2 = adm.clone();
    std::thread::spawn(move || {
        let permit = adm2.admit_or_wait(7, waiting, || false);
        tx.send(permit.is_some()).expect("send");
        drop(permit);
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(400))
            .is_err(),
        "the queued child must not start while the cap is full"
    );
    running.settle(done());
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(5)),
        Ok(true),
        "the answer frees the place and the queued child takes it"
    );
}

/// A queued child that is stopped leaves the queue and settles as never started.
#[test]
fn a_queued_child_that_is_stopped_never_starts() {
    let adm = Arc::new(Admission::default());
    let cap = limits(1, 32, WhenFull::Queue);
    let _held = adm.try_admit(9, cap).expect("the running child");
    let slot = Arc::new(TaskSlot::new("s-root"));
    slot.mark_queued(true);
    let s2 = slot.clone();
    let adm2 = adm.clone();
    let waiter = std::thread::spawn(move || adm2.admit_or_wait(9, cap, || s2.was_killed()));
    slot.kill(&letibot_tools::builtins::task::StopBy::Parent);
    assert!(waiter.join().expect("join").is_none());
    let registry = letibot_sessionlog::registry::Registry::new();
    finish_child_thread(&slot, Err(QUEUED_STOP.into()), &registry);
    assert!(matches!(slot.status(), TaskStatus::Failed { ref why } if why == QUEUED_STOP));
    assert_eq!(adm.running(), 1, "the stopped child took no place");
}

/// A spawn with a running sibling's objective, up to case and spacing, is refused naming it; a
/// settled sibling or another session's child does not count.
#[test]
fn a_duplicate_objective_is_refused_naming_the_running_child() {
    let running = Arc::new(TaskSlot::new("s-root").with_objective("Count the files\nin   src."));
    let answered = Arc::new(TaskSlot::new("s-root").with_objective("write the changelog"));
    answered.settle(done());
    let theirs = Arc::new(TaskSlot::new("s-other").with_objective("fix the build"));
    let slots = vec![
        ("s-root-sub-1".to_string(), running),
        ("s-root-sub-2".to_string(), answered),
        ("s-other-sub-1".to_string(), theirs),
    ];
    let why = same_objective_refusal(&slots, "s-root", "count the files in src")
        .expect("the same objective is refused");
    assert!(why.contains("s-root-sub-1"), "{why}");
    assert!(why.contains("task_result"), "{why}");
    assert_eq!(
        same_objective_refusal(&slots, "s-root", "write the changelog"),
        None
    );
    assert_eq!(
        same_objective_refusal(&slots, "s-root", "fix the build"),
        None
    );
    assert_eq!(
        same_objective_refusal(&slots, "s-root", "count the tests"),
        None
    );
}

/// Poll a fact another thread produces, with a bound: a spawn that never wakes is the thing these
/// tests are about, and it must fail rather than hang the suite.
fn wait_until(what: &str, fact: impl Fn() -> bool) {
    for _ in 0..600 {
        if fact() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{what} never happened");
}

/// A raise is the operator's answer to the spawns already waiting, and the queue is the order they
/// asked in: the place goes to whoever asked first, whoever the wake reaches first.
#[test]
fn a_raise_admits_the_waiting_in_the_order_they_asked() {
    let cap = limits(1, 32, WhenFull::Queue);
    let adm = Arc::new(Admission::default());
    adm.open_tree(1, true, Some(1));
    let admitted: Arc<std::sync::Mutex<Vec<&'static str>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    // The first child holds its place until the operator raises the cap, so the two after it are
    // parked when the raise lands - no timing in this test but the scheduler's own.
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let mut held = Some(held_rx);
    let mut threads = Vec::new();
    for (name, holds) in [("first", true), ("second", false), ("third", false)] {
        let (spawner, told, gate) = (adm.clone(), admitted.clone(), held.take());
        threads.push(std::thread::spawn(move || {
            let place = spawner
                .admit_or_wait(1, cap, || false)
                .expect("the wait ends with a place, not with a stop");
            told.lock().unwrap().push(name);
            if holds {
                // The child runs until the operator's raise lands, which is what frees its place.
                let _ = gate.expect("the first child is the one that holds").recv();
            }
            drop(place);
        }));
        // One at a time, so the queue's order is the order this test asked in: the first takes the
        // only place, and the two after it register and stay there.
        let want = threads.len() - 1;
        wait_until("the spawn reaches the queue", || {
            if want == 0 {
                adm.snapshot(1).0 == 1
            } else {
                adm.snapshot(1).2 == want
            }
        });
    }
    assert_eq!(adm.snapshot(1).2, 2, "two spawns wait for the one place");
    // A raise of one place, so one waiter at a time is admitted: two places opened at once admit
    // both, and the order they report in is the scheduler's, not the queue's. A waiter names itself
    // before it frees its place, so the next one in is always named after it.
    adm.set_cap(1, Some(2));
    wait_until("the raise admits a waiter", || {
        admitted.lock().unwrap().len() >= 2
    });
    // Freed only now: with the first place free as well, two places would open at once again.
    held_tx.send(()).unwrap();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(
        *admitted.lock().unwrap(),
        vec!["first", "second", "third"],
        "the places a raise opened went to the two that asked first"
    );
}

/// A lowering is not a stop order: the children already running keep their places, and the new
/// number is what the NEXT spawn meets - quoted as this session's, not the daemon's.
#[test]
fn a_lowering_leaves_the_running_children_and_stops_the_next_spawn() {
    let cap = limits(1, 32, WhenFull::Refuse);
    let adm = Arc::new(Admission::default());
    adm.open_tree(1, true, Some(3));
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(adm.try_admit(1, cap).expect("the cap holds three"));
    }
    adm.set_cap(1, Some(2));
    assert_eq!(
        adm.snapshot(1).0,
        3,
        "the children already running keep their places"
    );
    let why = adm
        .try_admit(1, cap)
        .expect_err("the next spawn waits under the new number")
        .which();
    assert!(why.contains("`[subagents] max_running` is 2"), "{why}");
    assert!(
        why.contains("/subagents"),
        "the sentence says whose number the spawn met: {why}"
    );
    assert!(
        !why.contains("daemon_max_running"),
        "the daemon's cap is not what filled: {why}"
    );
    drop(held);
    wait_until("the places come back", || adm.snapshot(1).0 == 0);
    adm.try_admit(1, cap)
        .expect("under two there is room again");
}

/// `/subagents default` puts the config's number back, and the refusal stops naming a session's cap.
#[test]
fn a_cleared_cap_puts_the_configs_number_back() {
    let cap = limits(1, 32, WhenFull::Refuse);
    let adm = Arc::new(Admission::default());
    adm.open_tree(1, true, Some(2));
    let held = (
        adm.try_admit(1, cap).expect("two under the session's cap"),
        adm.try_admit(1, cap).expect("two under the session's cap"),
    );
    adm.set_cap(1, None);
    let why = adm
        .try_admit(1, cap)
        .expect_err("the config's one is in force again")
        .which();
    assert!(why.contains("`[subagents] max_running` is 1"), "{why}");
    assert!(
        !why.contains("/subagents"),
        "no session's number is in force now: {why}"
    );
    drop(held);
}

/// One session's cap is its own tree's: moving it here does not widen the tree next to it.
#[test]
fn a_cap_moves_one_tree_and_not_another() {
    let cap = limits(1, 32, WhenFull::Refuse);
    let adm = Arc::new(Admission::default());
    adm.open_tree(1, true, Some(1));
    adm.open_tree(2, true, None);
    let a = adm
        .try_admit(1, cap)
        .expect("one place, this session's cap");
    let c = adm
        .try_admit(2, cap)
        .expect("the other tree's own one place");
    let why = adm
        .try_admit(2, cap)
        .expect_err("the other tree keeps the config's number")
        .which();
    assert!(why.contains("`[subagents] max_running` is 1"), "{why}");
    adm.set_cap(1, Some(2));
    let b = adm
        .try_admit(1, cap)
        .expect("the raise is in force for its own tree");
    assert_eq!(adm.cap_of(2), None, "the other tree has no override");
    assert_eq!(adm.snapshot(1).0, 2);
    assert_eq!(adm.snapshot(2).0, 1);
    drop((a, b, c));
}
