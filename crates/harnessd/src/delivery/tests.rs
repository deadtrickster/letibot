//! The delivery decision, asserted without a session: [`decide`] over [`Facts`], [`facts_of`]
//! over a board, and the record [`DeliveryLog`] writes.

use super::*;

use letibot_tokencore::store::TodoBy;

fn done(job: &str, kind: BackgroundKind, state: &str) -> JobCompletion {
    JobCompletion {
        memory: None,
        kind,
        owner: "s-me".into(),
        job: job.into(),
        command: if kind == BackgroundKind::Job {
            "cargo build".into()
        } else {
            String::new()
        },
        slug: None,
        state: state.into(),
        produced: 0,
        elapsed_ms: 0,
        detail: String::new(),
        answer: String::new(),
        arrived: SystemTime::UNIX_EPOCH,
        later: false,
    }
}

fn row(content: &str, when: Option<TodoCondition>, needs: Vec<TodoNeed>) -> TodoItem {
    TodoItem {
        content: content.into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when,
        needs,
        priority: None,
        raised_by: None,
    }
}

/// The table, row by row: a routine result is held, everything the work waits on
/// (a monitor, an emergency) is immediate, and a failure is immediate only when
/// something depends on it.
#[test]
fn the_decision_holds_routine_results_and_delivers_what_the_work_waits_on() {
    let routine = Facts::routine(ResultKind::Job);
    assert_eq!(decide(&routine), Delivery::Held);
    assert_eq!(
        decide(&Facts::routine(ResultKind::Child)),
        Delivery::Held,
        "a child nobody waits on is held like a job"
    );
    assert_eq!(
        decide(&Facts {
            failed: true,
            ..routine
        }),
        Delivery::Held,
        "a failure NOTHING depends on is not an emergency"
    );
    assert_eq!(
        decide(&Facts::routine(ResultKind::Monitor)),
        Delivery::Immediate(Why::Monitor)
    );
    assert_eq!(
        decide(&Facts {
            emergency: true,
            ..routine
        }),
        Delivery::Immediate(Why::Emergency)
    );
    assert_eq!(
        decide(&Facts {
            when_row: true,
            ..routine
        }),
        Delivery::Immediate(Why::WhenJob)
    );
    assert_eq!(
        decide(&Facts {
            needed: true,
            ..routine
        }),
        Delivery::Immediate(Why::Needed)
    );
    assert_eq!(
        decide(&Facts {
            wanted: Some(WantedNow::Awaited),
            ..routine
        }),
        Delivery::Immediate(Why::Awaited)
    );
    assert_eq!(
        decide(&Facts {
            wanted: Some(WantedNow::WakeNow),
            ..routine
        }),
        Delivery::Immediate(Why::WakeNow)
    );
    for depends in [
        Facts {
            when_row: true,
            failed: true,
            ..routine
        },
        Facts {
            needed: true,
            failed: true,
            ..routine
        },
        Facts {
            wanted: Some(WantedNow::Awaited),
            failed: true,
            ..routine
        },
    ] {
        assert_eq!(
            decide(&depends),
            Delivery::Immediate(Why::DependencyFailed),
            "{depends:?}"
        );
    }
    assert_eq!(
        decide(&Facts {
            wanted: Some(WantedNow::WakeNow),
            failed: true,
            ..routine
        }),
        Delivery::Immediate(Why::WakeNow),
        "`wake: now` is timing, not a dependency"
    );
}

/// The parked handle: nothing was asked and nothing on the board names it, but the session's last
/// ENDED turn left it running, so its ending is not held. It is the LAST arm: an asked reason keeps
/// its own word, and a `wake: "later"` - a model that said it does not need waking - still holds.
#[test]
fn a_handle_the_last_ended_turn_left_running_is_said_at_once() {
    let parked = Facts {
        ended_over: true,
        ..Facts::routine(ResultKind::Job)
    };
    assert_eq!(decide(&parked), Delivery::Immediate(Why::HeldChild));
    assert_eq!(
        decide(&Facts {
            wanted: Some(WantedNow::WakeLater),
            ..parked
        }),
        Delivery::Held,
        "a session that said it does not need waking is not woken by this rule"
    );
    assert_eq!(
        decide(&Facts {
            wanted: Some(WantedNow::WakeNow),
            ..parked
        }),
        Delivery::Immediate(Why::WakeNow),
        "the asked reason keeps its own word, not the parked one"
    );
    assert_eq!(
        decide(&Facts {
            kind: ResultKind::Monitor,
            ..parked
        }),
        Delivery::Immediate(Why::Monitor),
        "a monitor is a monitor whatever the turn ended over"
    );
    assert_eq!(
        decide(&Facts::routine(ResultKind::Job)),
        Delivery::Held,
        "and the ordinary result is untouched"
    );
}

/// The facts are read off the board as it is: an open row's `when` and `needs`
/// name a job by its id or its name and a child by its handle; a finished row
/// depends on nothing.
#[test]
fn the_facts_are_the_open_rows_that_name_the_handle() {
    let mut job = done("j12", BackgroundKind::Job, "exited 0");
    job.slug = Some("release-build".into());
    let child = done("s-1-sub-1", BackgroundKind::Subagent, "failed");

    let rows = vec![
        row(
            "ship it",
            None,
            vec![TodoNeed::Job {
                handle: "release-build".into(),
            }],
        ),
        row(
            "read the survey",
            None,
            vec![TodoNeed::Child {
                id: "s-1-sub-1".into(),
            }],
        ),
    ];
    let f = facts_of(&job, &rows, None);
    assert!(f.needed && !f.when_row && !f.failed, "{f:?}");
    let f = facts_of(&child, &rows, None);
    assert!(f.needed && f.failed, "{f:?}");
    assert_eq!(decide(&f), Delivery::Immediate(Why::DependencyFailed));

    let when = vec![row(
        "after the build",
        Some(TodoCondition::Job {
            handle: "j12".into(),
        }),
        Vec::new(),
    )];
    assert!(facts_of(&job, &when, None).when_row);

    let finished = vec![TodoItem {
        status: TodoStatus::Completed,
        ..rows[0].clone()
    }];
    assert_eq!(
        decide(&facts_of(&job, &finished, None)),
        Delivery::Held,
        "a finished row waits on nothing"
    );
    assert!(failed(&done(
        "j1",
        BackgroundKind::Job,
        "killed by job_kill"
    )));
    assert!(!failed(&done("j1", BackgroundKind::Job, "exited 0")));
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{tag}-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        }
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A monitor firing is immediate and recorded as one, with when it fired and when
/// it was told.
#[test]
fn a_monitor_firing_is_recorded_as_immediate() {
    let dir = scratch("delivery-monitor");
    let log = DeliveryLog::under(&dir, "s-me");
    let fired_at = UNIX_EPOCH + Duration::from_secs(1_000);
    let told = UNIX_EPOCH + Duration::from_secs(1_002);
    log.firings(
        &[letibot_tools::exec::monitor::Firing {
            name: "port-open".into(),
            watch: "port 8080".into(),
            declared_by: "s-me".into(),
            fired: letibot_tools::exec::monitor::Fired::Fired {
                why: "it answered".into(),
                at: fired_at,
                after: Duration::from_secs(2),
            },
            at: fired_at,
        }],
        told,
    );
    let text = std::fs::read_to_string(dir.join(LOG)).unwrap();
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(v["kind"], "monitor");
    assert_eq!(v["rule"], "immediate:monitor");
    assert_eq!(v["arrived_at_ms"], 1_000_000);
    assert_eq!(v["delivered_at_ms"], 1_002_000);
    assert_eq!(v["waited_ms"], 2_000);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The turn-end heading says what is true, and the rules are told apart in the record. A
/// result held through a turn is delivered the moment that turn ends and the heading says
/// the model was working
#[test]
fn the_turn_end_heading_and_the_rule_words() {
    // One heading whatever the rule and the count: no holding policy, no cap, no
    // "them/they" for one. Which rule delivered a batch is the record's.
    for (n, rule) in [
        (1, Rule::TurnEnd),
        (3, Rule::TurnEnd),
        (2, Rule::Batch),
        (2, Rule::Starvation),
    ] {
        assert_eq!(
            meanwhile_heading(n, rule, Duration::from_secs(600)),
            "[meanwhile] Finished while you were working:"
        );
    }
    assert_eq!(Rule::TurnEnd.word(), "turn_end");
    assert_eq!(Rule::Idle.word(), "idle");
    assert_eq!(Rule::Batch.word(), "batch");
    assert_eq!(Rule::Starvation.word(), "starvation");
}

/// The one queue's order: what a session is owed is sorted by when it arrived, and the room's lines
/// keep the order the room's reader queued them in among themselves. A result at the same instant as
/// a line cannot reorder the lines around it.
#[test]
fn everything_held_is_in_arrival_order() {
    let t = |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
    let line = |seq: u64, ms: u64| RoomLine {
        seq,
        stands_for: Vec::new(),
        room: "host".into(),
        line: format!("#{seq}"),
        arrived: t(ms),
        passing: true,
        held: true,
    };
    let all = in_arrival_order(
        vec![line(2, 300), line(3, 500)],
        vec![done("j1", BackgroundKind::Job, "exited 0")],
    );
    // The fixture's result is stamped at the epoch, so it sorts first; what this pins is that the
    // room's two lines keep their own order around it.
    let room: Vec<u64> = all.iter().filter_map(|h| h.room().map(|r| r.seq)).collect();
    assert_eq!(room, vec![2, 3]);
    assert_eq!(all.iter().filter(|h| h.room().is_none()).count(), 1);
    // And a line that arrived first is first.
    let mut earlier = done("j2", BackgroundKind::Job, "exited 0");
    earlier.arrived = t(100);
    let all = in_arrival_order(vec![line(1, 200)], vec![earlier]);
    assert!(matches!(all[0], Held::Result(_)), "{all:?}");
    assert_eq!(all[1].room().map(|r| r.seq), Some(1));
    // A room line and a room queue event together keep the queue's order, which is arrival's.
    let event = RoomLine {
        seq: 0,
        stands_for: Vec::new(),
        room: String::new(),
        line: "[room] an event".into(),
        arrived: t(150),
        passing: false,
        held: false,
    };
    let all = in_arrival_order(vec![event, line(4, 160)], Vec::new());
    assert_eq!(all.len(), 2);
    assert!(matches!(all[0], Held::Room(_)) && matches!(all[1], Held::Room(_)));
}
