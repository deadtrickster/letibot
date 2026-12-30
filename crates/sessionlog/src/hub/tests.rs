use super::*;
use crate::protocol::REJECT_EXPIRED_DECISION;
use crate::testing::*;

fn attach(hub: &Hub, queue: usize) -> Attached {
    hub.attach(
        "tui",
        "dead@lab2x1",
        Caps {
            queue,
            ..Caps::default()
        },
        0,
    )
}

/// One door for a warning: `(code, detail)` is the whole of it, so a site cannot fill the
/// variant's fields a second way and two doors cannot word one fact differently.
#[test]
fn a_warning_goes_through_the_one_door() {
    let hub = Hub::new("s-warn");
    // Named rather than spelled at the call: a literal there is a code the tree's census would
    // demand a severity row for, and this one is a sentence about the door, not a wire code.
    let the_code = "some_code";
    hub.warn(the_code, "a sentence the operator reads");
    let kept = hub.retained();
    let last = kept.last().expect("the warning is on the log");
    match &last.event {
        SessionEvent::Warning {
            code,
            detail,
            compaction,
        } => {
            assert_eq!(code, "some_code");
            assert_eq!(detail, "a sentence the operator reads");
            assert!(compaction.is_none(), "a plain warning carries no report");
        }
        other => panic!("the sink published {other:?}"),
    }
}

/// The one construction the doors without a hub use, and the door with one, are one event:
/// a fan-out announce and a hub's publish cannot differ in a field nobody names.
#[test]
fn the_constructor_and_the_sink_build_one_event() {
    let hub = Hub::new("s-warn-same");
    let the_code = "same_code";
    hub.warn(the_code, "same sentence");
    assert_eq!(
        hub.retained().last().map(|e| e.event.clone()),
        Some(SessionEvent::warning(the_code, "same sentence")),
    );
}

/// A round with no calls that is followed by a nudge is not the prompt's end: only the frame
/// with `ends_turn` is, so the hub keeps saying in-flight across the round boundary.
#[test]
fn a_turn_stays_in_flight_across_rounds_until_the_ending_frame() {
    let hub = Hub::new("s-flight");
    assert!(!hub.turn_in_flight());
    hub.publish(turn_started("t1"));
    assert!(hub.turn_in_flight());
    // Round one proposed no calls; a nudge follows.
    hub.publish(turn_finished_round("t1"));
    assert!(hub.turn_in_flight(), "no calls, no ending frame yet");
    hub.publish(turn_started("t2"));
    hub.publish(turn_finished_round("t2"));
    assert!(hub.turn_in_flight());
    hub.publish(turn_started("t3"));
    hub.publish(turn_finished("t3"));
    assert!(!hub.turn_in_flight(), "the ending frame stands it down");
}

/// An interrupt that lands after a round said the prompt goes on is the prompt's end.
#[test]
fn an_interrupt_between_rounds_stands_the_turn_down() {
    let hub = Hub::new("s-flight-interrupt");
    hub.publish(turn_started("t1"));
    hub.publish(proposed("t1", "c1", "bash"));
    hub.publish(turn_finished_round("t1"));
    assert!(hub.turn_in_flight());
    hub.publish(SessionEvent::TurnInterrupted {
        turn_id: "t1".into(),
        reason: "operator".into(),
        partial_kept: true,
        park: None,
    });
    assert!(!hub.turn_in_flight());
    assert!(!hub.end_the_prompt(), "nothing left to end");
}

/// A loop that returns after a round that said the prompt goes on gets its end published once,
/// and a prompt that already ended gets none. No second `TurnFinished`, so no head bills twice.
#[test]
fn a_prompt_left_between_rounds_is_ended_once() {
    let hub = Hub::new("s-flight-end");
    hub.publish(turn_started("t1"));
    hub.publish(turn_finished_round("t1"));
    assert!(hub.turn_in_flight());
    assert!(hub.end_the_prompt());
    assert!(!hub.turn_in_flight());
    assert!(!hub.end_the_prompt(), "exactly once");
    let kinds: Vec<_> = hub
        .retained()
        .iter()
        .map(|e| e.event.kind())
        .filter(|k| k.starts_with("Turn"))
        .collect();
    assert_eq!(kinds, ["TurnStarted", "TurnFinished", "TurnEnded"]);
}

/// A multi-round prompt: one `TurnFinished` per round and one `TurnEnded`, after the last.
#[test]
fn a_multi_round_turn_ends_each_round_and_the_prompt_once() {
    let hub = Hub::new("s-rounds");
    for t in ["t1", "t2"] {
        hub.publish(turn_started(t));
        hub.publish(turn_finished_round(t));
    }
    hub.publish(turn_started("t3"));
    hub.publish(turn_finished("t3"));
    assert!(!hub.end_the_prompt(), "the last round already ended it");
    let events = hub.retained();
    let rounds = events
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::TurnFinished { .. }))
        .count();
    let ended: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TurnEnded { turn_id } => Some(turn_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(rounds, 3);
    assert_eq!(ended, ["t3"]);
    assert!(matches!(
        events.last().map(|e| &e.event),
        Some(SessionEvent::TurnEnded { .. })
    ));
}

/// The footprint is the harness's to answer and the hub's to carry. Three shapes are told
/// apart: an unregistered hub answers nothing, a registered one answers its numbers.
#[test]
fn a_hubs_census_carries_what_its_harness_holds() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hub = Hub::new("s-footprint");
    assert_eq!(hub.census().footprint, Footprint::default());
    assert!(
        !hub.footprint().over_ceiling(),
        "no ceiling was stated, which is not the same fact as inside one"
    );

    let text = std::sync::Arc::new(AtomicUsize::new(1000));
    let read = text.clone();
    hub.set_footprint(std::sync::Arc::new(move || Footprint {
        items: 3,
        items_text_bytes: read.load(Ordering::Relaxed),
        ledger_region_bytes: 4096,
        ledger_tokens: 1024,
        trail_bytes: 10,
        trail_utterances: 1,
        ceiling_bytes: 4 << 20,
    }));
    let c = hub.census();
    assert_eq!(c.footprint.items, 3);
    assert_eq!(c.footprint.items_text_bytes, 1000);
    assert_eq!(c.footprint.ledger_tokens, 1024);
    assert_eq!(c.footprint.trail_utterances, 1);
    assert_eq!(c.footprint.total(), 1000 + 4096 + 10);
    assert!(!c.footprint.over_ceiling());

    text.store(8 << 20, Ordering::Relaxed);
    let grown = hub.census().footprint;
    assert_eq!(grown.items_text_bytes, 8 << 20);
    assert!(
        grown.over_ceiling(),
        "a harness past its own ceiling must say so"
    );
    // And the rest of the census is unaffected by it: the hub's own numbers are the hub's.
    assert_eq!(grown.ceiling_bytes, 4 << 20);
}

/// A head that attaches, reconnects or resyncs is told the held counts as they stand:
/// `HeldResults` is ephemeral and said only when it changes.
#[test]
fn a_head_that_attaches_or_reconnects_is_told_the_held_counts() {
    let held = |b: &crate::cursor::Batch| -> Vec<(u64, u64, u64, u64)> {
        b.events()
            .iter()
            .filter_map(|e| match e.event {
                SessionEvent::HeldResults {
                    jobs,
                    subagents,
                    failed,
                    room,
                } => Some((jobs, subagents, failed, room)),
                _ => None,
            })
            .collect()
    };
    // A marker after each attach, so a head with nothing else queued is not left blocked
    // in `next_batch` - the missing count reads as an assertion, not a hang.
    let mark = |hub: &Hub| {
        hub.publish(SessionEvent::Warning {
            code: "interrupt_idle".into(),
            detail: String::new(),
            compaction: None,
        });
    };
    let hub = Hub::new("s-held");
    hub.publish(SessionEvent::HeldResults {
        jobs: 2,
        subagents: 1,
        failed: 0,
        room: 0,
    });

    // A head that attaches after the count was said.
    let late = attach(&hub, 64);
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&late.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(held(&b), vec![(2, 1, 0, 0)], "the late head was not told");

    // The count goes to zero while a head is away; it reconnects with a replay, which
    // scrubs the ephemeral zero, and must still be told it.
    let since = hub.snapshot().seq;
    hub.detach(&late.head_id);
    hub.publish(SessionEvent::HeldResults {
        jobs: 0,
        subagents: 0,
        failed: 0,
        room: 0,
    });
    let back = hub.attach("tui", "dead@lab2x1", Caps::default(), since);
    assert!(
        back.backlog
            .iter()
            .all(|e| !matches!(e.event, SessionEvent::HeldResults { .. })),
        "the premise: the replay scrubs the held counts"
    );
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&back.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        held(&b),
        vec![(0, 0, 0, 0)],
        "the reconnected head was not told"
    );

    // And a head that takes a resync.
    hub.request_resync(&back.head_id, "test");
    let Delivery::Resync { .. } = hub.next_batch(&back.head_id, 64) else {
        panic!("expected a resync");
    };
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&back.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        held(&b),
        vec![(0, 0, 0, 0)],
        "the resynced head was not told"
    );
}

/// A head that attaches in the middle of a named operation is told which one: the same rule
/// `HeldResults` and `ActivityChanged` follow.
#[test]
fn a_head_that_attaches_mid_operation_is_told_which_one() {
    let fills = |b: &crate::cursor::Batch| -> Vec<(String, u64, u64)> {
        b.events()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Filling {
                    what, done, total, ..
                } => Some((what.clone(), *done, *total)),
                _ => None,
            })
            .collect()
    };
    let mark = |hub: &Hub| {
        hub.publish(SessionEvent::Warning {
            code: "interrupt_idle".into(),
            detail: String::new(),
            compaction: None,
        });
    };
    let hub = Hub::new("s-filling");
    hub.publish(SessionEvent::Filling {
        what: crate::RESTORING_ROWS.into(),
        unit: "rows".into(),
        done: 0,
        total: 166,
    });

    let late = attach(&hub, 64);
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&late.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        fills(&b),
        vec![(crate::RESTORING_ROWS.to_string(), 0, 166)],
        "the head was handed an empty snapshot and not told why"
    );

    // And a finished operation is not re-announced: the restore's own last tick says
    // `166 of 166`, and a head attaching afterwards must not be told a restore still runs.
    hub.publish(SessionEvent::Filling {
        what: crate::RESTORING_ROWS.into(),
        unit: "rows".into(),
        done: 166,
        total: 166,
    });
    let after = attach(&hub, 64);
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&after.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        fills(&b),
        Vec::new(),
        "a completed fill has nothing left to say"
    );
}

/// A head that attaches inside a retry series is told the series; one that attaches after it
/// is not. The event is the row's whole value, so a replay would draw it at a count the series
/// has already passed - the `HeldResults` rule, and a live row depends on it.
#[test]
fn a_head_that_attaches_mid_series_is_told_the_series_and_a_late_one_is_not() {
    let series = |attempts: u32, ended: Option<&str>| SessionEvent::ModelRetry {
        host: "api.deepseek.com".into(),
        attempts,
        said: format!("retrying: {attempts} attempts, 429 rate limited, 41s"),
        log: vec!["10:31:22 · 429 rate limited".into()],
        ended: ended.map(str::to_string),
        gone: false,
        next_ms: None,
    };
    let rows = |b: &crate::cursor::Batch| -> Vec<u32> {
        b.events()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::ModelRetry { attempts, .. } => Some(*attempts),
                _ => None,
            })
            .collect()
    };
    let mark = |hub: &Hub| {
        hub.publish(SessionEvent::Warning {
            code: "interrupt_idle".into(),
            detail: String::new(),
            compaction: None,
        });
    };
    let hub = Hub::new("s-retrying");
    hub.publish(series(2, None));

    let late = attach(&hub, 64);
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&late.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        rows(&b),
        vec![2],
        "the head was handed a snapshot and not the series it attached inside"
    );

    // The series ends, and a head attaching afterwards is not told a call is being retried.
    hub.detach(&late.head_id);
    hub.publish(series(4, Some("answered after 5 attempts, 52s")));
    let after = attach(&hub, 64);
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&after.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(
        rows(&b),
        Vec::<u32>::new(),
        "a finished series was re-said as live"
    );

    // And a head that RESYNCS into a running series is told it, the queue being thrown away.
    hub.publish(series(6, None));
    hub.request_resync(&after.head_id, "test");
    let Delivery::Resync { .. } = hub.next_batch(&after.head_id, 64) else {
        panic!("expected a resync");
    };
    mark(&hub);
    let Delivery::Events(b) = hub.next_batch(&after.head_id, 64) else {
        panic!("expected events");
    };
    assert_eq!(rows(&b), vec![6], "the resynced head was not told");
}

#[test]
fn a_promote_request_is_recorded_with_who_and_taken_once() {
    let hub = Hub::new("s");
    let a = attach(&hub, 4);
    // A head asks, and the channel resolves its identity.
    assert_eq!(
        hub.request_promote_from(&a.head_id).as_deref(),
        Some("dead@lab2x1")
    );
    assert_eq!(hub.take_promote_request().as_deref(), Some("dead@lab2x1"));
    // Taken, not read: a second take sees nothing, so the bash wait loop cannot
    // promote the same command twice.
    assert_eq!(hub.take_promote_request(), None);
    // An unattached head resolves to no request.
    assert_eq!(hub.request_promote_from("nobody"), None);
}

/// A wake handed to the session's own reader is taken there, once, and rings no bell: a
/// subagent's settlement is its parent's news and not the worker's.
#[test]
fn a_wake_handed_to_the_own_reader_is_taken_there_and_rings_nothing() {
    use crate::registry::{Registry, SessionWiring, Work, WorkOrIdle};

    // The bell is read without blocking: `next_work` waits for ever when nothing is pending,
    // so "nothing was rung" is asked as "the worker has nothing to do as of now".
    let quiet = |r: &Registry| {
        matches!(
            r.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Idle
        )
    };

    let r = Registry::new();
    let hub = r
        .create("s-child", "", SessionWiring::default())
        .expect("the child registers");
    // Drain the create's `Open`, so the next thing off the bell is the settlement's - and
    // there must not be one.
    assert!(matches!(r.next_work(), Some(Work::Open(id)) if id == "s-child"));

    assert!(hub.wake_its_own_reader(), "a live hub takes a wake");
    assert!(
        matches!(hub.take_own_work(), OwnWork::Wake),
        "the thread that owns the session is woken by it"
    );
    assert!(
        quiet(&r),
        "and the DAEMON's worker is told nothing: this wake is not work it can do"
    );
    // The take is a take: a keeper flag would spend a turn on every pass of a loop
    // that has nothing left to read.
    hub.wake_its_own_reader();
    assert!(matches!(hub.take_own_work(), OwnWork::Wake));

    // A stop put back for its own reader: the worker can win an interrupt the parent aimed
    // at its child, and its answer to one is `interrupt_idle` - false for a child mid-turn.
    let cmd = QueuedCommand {
        head_id: DAEMON_SUBMITTER.to_string(),
        identity: DAEMON_SUBMITTER.to_string(),
        client_request_id: "job_kill-1".into(),
        at_seq: hub.head_seq(),
        enqueued_ms: 0,
        kind: CommandKind::Interrupt {
            reason: "job_kill".into(),
            by: crate::stop::StopCause::Parent,
        },
    };
    assert!(hub.give_back_to_its_own_reader(cmd));
    match hub.take_own_work() {
        OwnWork::Command(c) => assert!(
            matches!(c.kind, CommandKind::Interrupt { .. }),
            "the interrupt is back in front of the session's own reader: {c:?}"
        ),
        other => panic!("expected the interrupt back, got {other:?}"),
    }
    assert!(quiet(&r), "and still nothing for the daemon's worker");

    // And a parent's message, the second half of the same fact: a message for a child is a
    // turn the child's own reader starts, so the worker answering it would be both the
    // second writer and a lie.
    let message = QueuedCommand {
        head_id: DAEMON_SUBMITTER.to_string(),
        identity: "s-parent".into(),
        client_request_id: "task_message-1".into(),
        at_seq: hub.head_seq(),
        enqueued_ms: 0,
        kind: CommandKind::Message {
            from: "s-parent".into(),
            text: "stop and report what you have".into(),
            intent: None,
        },
    };
    assert!(hub.give_back_to_its_own_reader(message));
    match hub.take_own_work() {
        OwnWork::Command(c) => assert!(
            matches!(c.kind, CommandKind::Message { .. }),
            "the message is back in front of the session's own reader: {c:?}"
        ),
        other => panic!("expected the message back, got {other:?}"),
    }
    assert!(quiet(&r), "and still nothing for the daemon's worker");

    // The mode door too, which is what a subagent's `/mode` depends on: the point it moves is a
    // field of the harness the OWNING thread holds, so the worker answering it would move a point
    // no thread serves. At the base this answer is `false`, which is the report.
    let mode = QueuedCommand {
        head_id: DAEMON_SUBMITTER.to_string(),
        identity: "s-parent".into(),
        client_request_id: "mode-1".into(),
        at_seq: hub.head_seq(),
        enqueued_ms: 0,
        kind: CommandKind::Mode {
            name: "read-only".into(),
            consented: false,
        },
    };
    assert!(hub.give_back_to_its_own_reader(mode));
    match hub.take_own_work() {
        OwnWork::Command(c) => assert!(
            matches!(c.kind, CommandKind::Mode { .. }),
            "the mode line is back in front of the session's own reader: {c:?}"
        ),
        other => panic!("expected the mode line back, got {other:?}"),
    }
    assert!(quiet(&r), "and still nothing for the daemon's worker");

    // The door's other three words ride the same rule, the withdraw included: a seat's
    // `leticode_mode` sends one when it stops waiting, and what it closes is the ask the OWNING
    // thread opened. Each is asked by its verb, so a kind dropped from the list names itself.
    for kind in [
        CommandKind::ModeConfirm {
            name: "allow-all".into(),
            seat: String::new(),
        },
        CommandKind::ModeConsent {
            req_id: "r-1".into(),
            yes: true,
        },
        CommandKind::ModeWithdraw { ask: "r-1".into() },
    ] {
        let verb = kind.verb();
        let cmd = QueuedCommand {
            head_id: DAEMON_SUBMITTER.to_string(),
            identity: "s-parent".into(),
            client_request_id: format!("{verb}-1"),
            at_seq: hub.head_seq(),
            enqueued_ms: 0,
            kind,
        };
        assert!(
            hub.give_back_to_its_own_reader(cmd),
            "a `{verb}` command is the owning thread's, not the worker's"
        );
        assert!(
            matches!(hub.take_own_work(), OwnWork::Command(_)),
            "the `{verb}` command reaches that reader"
        );
    }
    assert!(quiet(&r), "and still nothing for the daemon's worker");

    // A prompt does not go back: it is work the daemon CAN serve, by opening the session, and
    // putting one back would take a head's own words away from it.
    let prompt = QueuedCommand {
        head_id: "h1".into(),
        identity: "dead@lab2x1".into(),
        client_request_id: "c1".into(),
        at_seq: hub.head_seq(),
        enqueued_ms: 0,
        kind: CommandKind::Prompt {
            text: "hello".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    };
    assert!(
        !hub.give_back_to_its_own_reader(prompt),
        "a prompt is not a stop and is not this door's"
    );

    // A hub that is closed has no reader to hand anything to, which is a `false`
    // rather than a promise: the settlement that prompted a wake was handed up a
    // level when this session stopped (`JobWatchers::stop`).
    hub.close();
    assert!(
        !hub.wake_its_own_reader(),
        "a closed hub has nobody to wake"
    );
    assert!(matches!(hub.take_own_work(), OwnWork::Closed));
}

/// A daemon job posted for the session's own thread is taken as a JOB and not as a wake: it owes
/// the reader a look at its queue and the model nothing. A wake was the door this used, and every
/// posted job - a head asking what the idle exit would say, the pane publisher's five-second
/// round - opened a turn with nothing in it and was metered as a delivery that delivered nothing.
#[test]
fn a_posted_job_is_taken_as_a_job_and_not_as_a_wake() {
    let hub = Hub::new("s-job");
    assert!(hub.nudge_its_own_reader(), "a live hub takes the nudge");
    assert!(
        !hub.work_pending(),
        "a job on the daemon's queue is not work the model owes"
    );
    assert!(
        matches!(hub.take_own_work(), OwnWork::Job),
        "the thread that owns the session is told to look at its queue"
    );
    // Taken once, like the wake: a second read finds nothing and the reader's own clock stands.
    assert!(
        matches!(
            hub.take_own_work_until(Some(std::time::Instant::now())),
            OwnWork::TimedOut
        ),
        "the job is taken, not kept"
    );

    // A wake outranks a job and a job is not lost behind it: the turn door is never spent on
    // bookkeeping, and bookkeeping posted before a settlement still arrives after it.
    assert!(hub.nudge_its_own_reader());
    assert!(hub.wake_its_own_reader());
    assert!(
        matches!(hub.take_own_work(), OwnWork::Wake),
        "a real wake is taken first"
    );
    assert!(
        matches!(hub.take_own_work(), OwnWork::Job),
        "and the nudge posted under it is still there"
    );

    // A closed hub has nobody to nudge - the same `false` the wake gives, because the settlement
    // behind a job was handed up a level when this session stopped.
    hub.close();
    assert!(
        !hub.nudge_its_own_reader(),
        "a closed hub has nobody to nudge"
    );
    assert!(matches!(hub.take_own_work(), OwnWork::Closed));
}

/// The nudge's whole job is to release a reader parked with no deadline, since the daemon that
/// posted the work waits on its answer. `notify_all` outside the lock is what makes that true, and
/// a flag set under the lock with no ring would leave the asker waiting for nothing.
#[test]
fn a_nudge_releases_a_reader_parked_with_no_deadline() {
    let hub = Hub::new("s-nudge-parked");
    let parked = hub.clone();
    let reader = std::thread::spawn(move || matches!(parked.take_own_work(), OwnWork::Job));
    // The reader parks before the nudge is sent; a nudge that arrived first is taken as it stands,
    // so this only orders the test, not the door.
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(hub.nudge_its_own_reader());
    assert!(
        reader.join().unwrap_or(false),
        "the parked reader came back with the job, and with nothing else"
    );
}

/// A job leaves the published activity alone: it is the daemon looking at a file, not a turn owed,
/// so a head must not show `delivery` for it.
#[test]
fn a_nudge_does_not_publish_a_delivery() {
    let hub = Hub::new("s-nudge-quiet");
    hub.set_activity_source(Arc::new(|h: &Hub| {
        let w = if h.work_pending() {
            vec![crate::activity::Waiting::Delivery]
        } else {
            Vec::new()
        };
        crate::activity::Activity::of(w)
    }));
    assert!(hub.activity().waiting_on().is_empty());
    let before = hub.retained().len();
    assert!(hub.nudge_its_own_reader());
    assert!(
        hub.activity().waiting_on().is_empty(),
        "a posted job owes nothing: {:?}",
        hub.activity()
    );
    assert_eq!(
        hub.retained().len(),
        before,
        "and the log gained no activity churn for it"
    );
}

#[test]
fn a_command_is_handed_to_its_own_reader_once() {
    let hub = Hub::new("s-own");
    let cmd = QueuedCommand {
        head_id: "h1".into(),
        identity: "dead".into(),
        client_request_id: "c-nag".into(),
        at_seq: hub.head_seq(),
        enqueued_ms: 0,
        kind: CommandKind::Slash {
            line: "nag pause".into(),
        },
    };
    assert!(hub.give_back_to_its_own_reader(cmd.clone()));
    assert!(matches!(hub.take_own_work(), OwnWork::Command(c) if c == cmd));
    assert!(
        !hub.give_back_to_its_own_reader(cmd.clone()),
        "a second hand-on of the same command is a loop and is refused"
    );
    assert!(
        hub.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Warning { code, .. } if code == "handed_on_twice"
        )),
        "and the refusal is said"
    );
    let other = QueuedCommand {
        client_request_id: "c-other".into(),
        ..cmd
    };
    assert!(
        hub.give_back_to_its_own_reader(other),
        "another command is still handed on"
    );
}

/// A slash verb, a mode change or a stop queued behind a prompt is taken first, on the own reader's pop
/// and the worker's alike: `/models X` is the fix for a session a dead default breaks, and a plain FIFO
/// ran the prompt on the dead model before the switch. Only prompts yield, so they keep their own order.
#[test]
fn a_slash_verb_never_waits_behind_a_prompt() {
    let cmd = |id: &str, kind: CommandKind| QueuedCommand {
        head_id: "h1".into(),
        identity: "dead".into(),
        client_request_id: id.into(),
        at_seq: 0,
        enqueued_ms: 0,
        kind,
    };
    let prompt = |id: &str| {
        cmd(
            id,
            CommandKind::Prompt {
                text: id.into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        )
    };
    let verb = || CommandKind::Slash {
        line: "models glm/glm-5.3".into(),
    };
    let queued = [
        prompt("p1"),
        cmd("slash", verb()),
        cmd(
            "mode",
            CommandKind::Mode {
                name: "writes-allowed".into(),
                consented: false,
            },
        ),
        prompt("p2"),
        cmd(
            "stop",
            CommandKind::Interrupt {
                reason: "enough".into(),
                by: crate::stop::StopCause::Person,
            },
        ),
    ];
    let taken = |hub: &Hub, pop: fn(&Hub) -> Option<QueuedCommand>| {
        queued
            .iter()
            .map(|_| pop(hub))
            .map(|c| c.expect("as many takes as submissions").client_request_id)
            .collect::<Vec<_>>()
    };
    let own: fn(&Hub) -> Option<QueuedCommand> =
        |hub: &Hub| match hub.take_own_work_until(Some(std::time::Instant::now())) {
            OwnWork::Command(c) => Some(c),
            _ => None,
        };

    let court = Hub::new("s-own-thread");
    court.owned_by_its_own_thread();
    for q in &queued {
        assert!(court.submit_daemon("dead", &q.client_request_id, q.kind.clone()));
    }
    assert_eq!(
        taken(&court, own),
        ["slash", "mode", "stop", "p1", "p2"],
        "the verbs go ahead of the prompts they were typed behind, in their own order"
    );

    // The worker's pop is the same rule: a hub it owns takes the verb first too.
    let worker = Hub::new("s-worker");
    for q in &queued {
        assert!(worker.submit_daemon("dead", &q.client_request_id, q.kind.clone()));
    }
    assert_eq!(
        taken(&worker, |h| h.try_command()),
        ["slash", "mode", "stop", "p1", "p2"]
    );

    // Nothing ahead of the verb to wait behind: the order is the one that was typed.
    let typed = Hub::new("s-typed");
    let in_order = [
        cmd(
            "stop",
            CommandKind::Interrupt {
                reason: "enough".into(),
                by: crate::stop::StopCause::Person,
            },
        ),
        cmd("slash", verb()),
        prompt("p1"),
    ];
    for q in &in_order {
        assert!(typed.submit_daemon("dead", &q.client_request_id, q.kind.clone()));
    }
    let got: Vec<String> = in_order
        .iter()
        .map(|_| own(&typed).expect("a take").client_request_id)
        .collect();
    assert_eq!(
        got,
        ["stop", "slash", "p1"],
        "no prompt ahead of any of them: the order is the one that was typed"
    );
}

/// A take-back queued behind its own prompt is taken first, between turns, and drops that prompt - the
/// steering poll always did this mid-turn, and between turns the FIFO pop ran the prompt first. Another
/// head's prompt, and one typed AFTER the take-back, are not its to drop.
#[test]
fn a_take_back_between_turns_drops_the_prompt_it_was_queued_behind() {
    let hub = Hub::new("s-take-back");
    let cmd = |head: &str, id: &str, kind: CommandKind| QueuedCommand {
        head_id: head.into(),
        identity: "dead".into(),
        client_request_id: id.into(),
        at_seq: 0,
        enqueued_ms: 0,
        kind,
    };
    let prompt = |head: &str, id: &str| {
        cmd(
            head,
            id,
            CommandKind::Prompt {
                text: id.into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        )
    };
    let queued = [
        prompt("h2", "theirs"),
        prompt("h1", "mine"),
        cmd("h1", "back", CommandKind::WithdrawPrompts),
        prompt("h1", "later"),
    ];
    // Two heads seated, since `submit` answers a head the hub has not attached.
    let h1 = attach(&hub, 8).head_id;
    let h2 = attach(&hub, 8).head_id;
    assert_ne!(h1, h2);
    let heads = [("h1", &h1), ("h2", &h2)];
    for q in &queued {
        let (_, head) = heads
            .iter()
            .find(|(name, _)| *name == q.head_id)
            .expect("a head");
        let frame = hub.submit(head.as_str(), &q.client_request_id, 0, q.kind.clone());
        assert!(
            matches!(frame, ServerFrame::Accepted { .. }),
            "{} was not accepted: {frame:?}",
            q.client_request_id
        );
    }
    match hub.take_own_work_until(Some(std::time::Instant::now())) {
        OwnWork::Command(c) => assert!(
            matches!(c.kind, CommandKind::WithdrawPrompts),
            "the take-back goes ahead of the prompt it was typed behind: {c:?}"
        ),
        other => panic!("expected the take-back, got {other:?}"),
    }
    // `mine` is gone with it; `theirs` is another head's and `later` came after the take-back.
    let left: Vec<String> = std::iter::from_fn(|| match hub.try_command() {
        Some(c) => Some(c.client_request_id),
        None => None,
    })
    .collect();
    assert_eq!(
        left,
        ["theirs", "later"],
        "only the issuing head's earlier prompts go"
    );
    assert!(!hub.work_pending(), "and the queue is empty again");
}

#[test]
fn a_head_that_was_already_attached_is_sent_the_body_it_was_promised() {
    // The fault this variant exists for. Attaching first is the whole point:
    // a head that attaches *later* was always fine, because the snapshot
    // carried the content, and that is what hid this for so long.
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(appended("s.0", "user"));
    hub.record_item(
        "s.0",
        letibot_transcript::TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "the operator's own prompt".into(),
            }],
        },
    );
    let Delivery::Events(b) = hub.next_batch(&a.head_id, 64) else {
        panic!("expected events");
    };
    let bodies: Vec<_> = b
        .events()
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::TranscriptContent { .. }))
        .collect();
    assert_eq!(
        bodies.len(),
        1,
        "the body never reached a head that was watching: {:?}",
        b.events()
            .iter()
            .map(|e| e.event.kind())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_slow_head_is_demoted_and_told_and_never_stalls_the_publisher() {
    let hub = Hub::new("s");
    let a = attach(&hub, 4);
    for i in 0..1000 {
        hub.publish(warn(&format!("w{i}")));
    }
    assert_eq!(hub.head_seq(), 1001, "publishing never blocked");
    match hub.next_batch(&a.head_id, 64) {
        Delivery::Resync {
            reason, snapshot, ..
        } => {
            assert!(reason.contains("overflow"), "{reason}");
            assert_eq!(snapshot.seq, 1001, "and it is told where it now is");
        }
        other => panic!("expected a resync, got {other:?}"),
    }
}

#[test]
fn a_late_head_gets_a_snapshot_and_then_the_very_next_event() {
    let hub = Hub::new("s");
    hub.publish(turn_started("t1"));
    hub.publish(delta("t1", "hel"));
    hub.publish(delta("t1", "lo"));
    let a = attach(&hub, 64);
    assert_eq!(
        a.snapshot.as_ref().unwrap().turn.as_ref().unwrap().text,
        "hello"
    );
    let at = a.snapshot.as_ref().unwrap().seq;
    hub.publish(delta("t1", "!"));
    let Delivery::Events(b) = hub.next_batch(&a.head_id, 64) else {
        panic!()
    };
    assert_eq!(b.events()[0].seq, at + 1, "no gap, no duplicate");
}

#[test]
fn detaching_the_last_head_does_not_stop_anything() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(turn_started("t1"));
    hub.detach(&a.head_id);
    assert_eq!(hub.attached_heads(), 0);
    for i in 0..10 {
        hub.publish(delta("t1", &format!("{i}")));
    }
    // Idle is quiet, not unwatched: the work carried on and a new head sees it.
    let b = attach(&hub, 64);
    assert_eq!(b.snapshot.unwrap().turn.unwrap().text, "0123456789");
}

#[test]
fn a_resume_is_scrubbed_and_the_count_travels_with_it() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    let from = hub.head_seq();
    hub.publish(requested("r1", "rm -rf /"));
    hub.publish(progress("t1"));
    hub.publish(answered("r1", "deny"));
    hub.detach(&a.head_id);

    let b = hub.attach("tui", "dead@lab2x1", Caps::default(), from);
    assert!(
        !b.backlog
            .iter()
            .any(|e| matches!(e.event, SessionEvent::DecisionRequested { .. })),
        "a resumed head must not be re-asked a settled question"
    );
    assert_eq!(b.scrubbed.settled_decisions, 1);
    assert_eq!(b.scrubbed.prompt_progress, 1);
}

#[test]
fn answering_a_settled_decision_is_refused_rather_than_held() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(requested("r1", "rm -rf /"));
    hub.publish(answered("r1", "deny"));
    let f = hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Permission {
                option_id: "allow".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    assert!(matches!(
        f,
        ServerFrame::Rejected { ref reason, .. } if reason == REJECT_UNKNOWN_DECISION
    ));
}

/// Only a chat head's answer is bounded: it relays people who may not hold an owner's token, and
/// one that does not declare the owner's feature counts as such. Any other head is the operator's.
#[test]
fn only_a_chat_heads_answer_without_the_owner_feature_is_bounded() {
    let hub = Hub::new("s");
    let tui = attach(&hub, 64);
    let chat = hub.attach(
        crate::peer::CHAT_HEAD_KIND,
        "librechat:kid",
        Caps::default(),
        0,
    );
    let owner = hub.attach(
        crate::peer::CHAT_HEAD_KIND,
        "librechat:dead",
        Caps {
            features: vec![crate::protocol::FEATURE_OWNER_TOKEN.to_string()],
            ..Caps::default()
        },
        0,
    );
    for r in ["r1", "r2", "r3"] {
        hub.publish(requested(r, "rm -rf /"));
    }
    let answer = |head: &str, req: &str| {
        hub.submit(
            head,
            format!("c-{req}"),
            0,
            CommandKind::Answer {
                req_id: req.into(),
                reply: Reply::Permission {
                    option_id: "allow_always".into(),
                    pattern: Some("*".into()),
                    note: None,
                    bounded: false,
                },
            },
        )
    };
    for (head, req) in [(&tui, "r1"), (&chat, "r2"), (&owner, "r3")] {
        assert!(matches!(
            answer(&head.head_id, req),
            ServerFrame::Accepted { .. }
        ));
    }
    let bounded = |cmd: QueuedCommand| match cmd.kind {
        CommandKind::Answer {
            reply: Reply::Permission { bounded, .. },
            ..
        } => bounded,
        other => panic!("not an answer: {other:?}"),
    };
    assert!(!bounded(hub.try_command().unwrap()), "the TUI's answer");
    assert!(
        bounded(hub.try_command().unwrap()),
        "the chat head's answer"
    );
    assert!(
        !bounded(hub.try_command().unwrap()),
        "the owner's chat head"
    );
}

#[test]
fn a_second_heads_prompt_is_queued_not_rejected_and_says_who() {
    let hub = Hub::new("s");
    let a = hub.attach("tui", "alice", Caps::default(), 0);
    let b = hub.attach("remote", "bob", Caps::default(), 0);
    hub.publish(turn_started("t1"));
    let f = hub.submit(
        &b.head_id,
        "c9",
        1, // deliberately stale
        CommandKind::Prompt {
            text: "also check the logs".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    );
    let ServerFrame::Accepted { note, .. } = f else {
        panic!("a prompt from a second head must not be rejected")
    };
    assert!(note.contains("queued"), "{note}");

    // Both heads see it, and who did it.
    let Delivery::Events(batch) = hub.next_batch(&a.head_id, 64) else {
        panic!()
    };
    let issued = batch
        .events()
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::CommandIssued {
                identity, command, ..
            } => Some((identity.clone(), command.clone())),
            _ => None,
        })
        .expect("the queuing is announced");
    assert_eq!(issued, ("bob".to_string(), "prompt".to_string()));

    let cmd = hub.try_command().unwrap();
    assert_eq!(cmd.identity, "bob");
}

#[test]
fn a_read_only_head_cannot_answer() {
    let hub = Hub::new("s");
    let a = hub.attach(
        "flowy",
        "room:general",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
        0,
    );
    hub.publish(requested("r1", "rm -rf /"));
    let f = hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Permission {
                option_id: "allow".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    assert!(matches!(f, ServerFrame::Rejected { ref reason, .. } if reason == REJECT_READ_ONLY));
}

#[test]
fn a_read_only_head_cannot_write_a_drivers_rows() {
    let hub = Hub::new("s");
    let rows = vec![crate::event::TodoState {
        content: "rebase".into(),
        status: crate::event::TodoStatus::Pending,
    }];
    let watcher = hub.attach(
        "remote",
        "mcp",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
        0,
    );
    let f = hub.submit(
        &watcher.head_id,
        "c1",
        0,
        CommandKind::DriverTodos {
            from: "cc@rano".into(),
            rows: rows.clone(),
        },
    );
    assert!(matches!(f, ServerFrame::Rejected { ref reason, .. } if reason == REJECT_READ_ONLY));
    let driver = attach(&hub, 64);
    let f = hub.submit(
        &driver.head_id,
        "c2",
        0,
        CommandKind::DriverTodos {
            from: "cc@rano".into(),
            rows,
        },
    );
    assert!(matches!(f, ServerFrame::Accepted { .. }), "{f:?}");
}

#[test]
fn a_question_answer_settles_the_same_request_a_permission_would() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(asked(
        "r1",
        "which approach?",
        &["rebuild first", "patch in place"],
        "both work and they differ in cost",
    ));
    let f = hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Question(
                crate::question::QuestionAnswer::choosing(1).with_note("only on CUDA"),
            ),
        },
    );
    match f {
        ServerFrame::Accepted { note, .. } => assert_eq!(note, "question answered"),
        other => panic!("expected acceptance, got {other:?}"),
    }
}

/// The deadlock this seam exists to avoid, as a test: with a sink installed the answer must
/// not also be on the command queue.
#[test]
fn an_answer_reaches_the_sink_and_never_the_queue() {
    struct Recorder(Mutex<Vec<(String, String, String)>>);
    impl AnswerSink for Recorder {
        fn answer(&self, req_id: &str, identity: &str, reply: &Reply) -> bool {
            self.0.lock().unwrap().push((
                req_id.to_string(),
                identity.to_string(),
                reply.as_str().to_string(),
            ));
            true
        }
        fn cancel(&self, _why: &str) {}
        fn describe(&self) -> String {
            "recorder".into()
        }
    }
    let hub = Hub::new("s");
    let sink = Arc::new(Recorder(Mutex::new(Vec::new())));
    hub.set_answer_sink(sink.clone());
    let a = hub.attach("tui", "alice", Caps::default(), 0);
    hub.publish(requested("r1", "write src/main.rs"));

    let f = hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Permission {
                option_id: "allow".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    assert!(matches!(f, ServerFrame::Accepted { .. }), "{f:?}");
    assert_eq!(
        sink.0.lock().unwrap().as_slice(),
        [(
            "r1".to_string(),
            "alice".to_string(),
            "permission".to_string()
        )],
        "the answer must reach whoever is blocked on it, with who said it"
    );
    assert!(
        hub.try_command().is_none(),
        "an answer must not also be queued: the worker that would drain it is the \
             thread waiting for it"
    );
    // And the announcement still happens, because a second head has to see that
    // somebody answered.
    let Delivery::Events(batch) = hub.next_batch(&a.head_id, 64) else {
        panic!()
    };
    assert!(
        batch.events().iter().any(|e| matches!(
            &e.event,
            SessionEvent::CommandIssued { command, .. } if command == "answer"
        )),
        "the answer is still announced on the log"
    );
}

/// Without a sink nothing changes: the command queues, which is what a daemon
/// with no adjudication does and what every other test here drives.
#[test]
fn with_no_sink_an_answer_queues_exactly_as_it_did() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(requested("r1", "rm -rf /"));
    hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Permission {
                option_id: "allow".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    let cmd = hub.try_command().expect("queued as before");
    assert!(matches!(cmd.kind, CommandKind::Answer { .. }));
}

/// A question's answer may not settle a permission: both types exist so a free-form
/// sentence cannot land where a policy engine reads a grant, where it would validate
/// against an empty ladder and be accepted.
#[test]
fn the_two_answer_vocabularies_do_not_cross() {
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(requested("r1", "write src/main.rs"));
    hub.publish(asked("r2", "which?", &["a", "b"], "stuck"));

    let f = hub.submit(
        &a.head_id,
        "c1",
        0,
        CommandKind::Answer {
            req_id: "r1".into(),
            reply: Reply::Question(crate::question::QuestionAnswer::free("go ahead")),
        },
    );
    assert!(
        matches!(f, ServerFrame::Rejected { ref reason, .. } if reason.contains("permission")),
        "{f:?}"
    );

    let f = hub.submit(
        &a.head_id,
        "c2",
        0,
        CommandKind::Answer {
            req_id: "r2".into(),
            reply: Reply::Permission {
                option_id: "allow".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
        },
    );
    assert!(
        matches!(f, ServerFrame::Rejected { ref reason, .. } if reason.contains("question")),
        "{f:?}"
    );
}

#[test]
fn a_malformed_question_answer_leaves_the_question_open() {
    // An answer that does not conform is refused HERE, before anything acts on it:
    // accepting it would leave a settled decision behind an unanswered question.
    let hub = Hub::new("s");
    let a = attach(&hub, 64);
    hub.publish(asked(
        "r1",
        "which approach?",
        &["rebuild first", "patch in place"],
        "both work",
    ));
    for bad in [
        crate::question::QuestionAnswer::default(),
        crate::question::QuestionAnswer::choosing(9),
        crate::question::QuestionAnswer {
            note: Some("hmm".into()),
            ..Default::default()
        },
    ] {
        let f = hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::Answer {
                req_id: "r1".into(),
                reply: Reply::Question(bad.clone()),
            },
        );
        match f {
            ServerFrame::Rejected { reason, .. } => {
                assert!(
                    reason.starts_with(crate::question::REJECT_MALFORMED_ANSWER),
                    "{reason}"
                );
                assert!(reason.contains("still open"), "{reason}");
            }
            other => panic!("{bad:?} was accepted: {other:?}"),
        }
    }
    // And it really is still open, so the person can be asked again.
    assert!(
        hub.snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id == "r1"),
        "the question must survive a malformed answer"
    );
}

/// A wake the session's reader has taken is no longer owed: the published activity says so,
/// or a head shows `delivery` long after the reply ended.
#[test]
fn a_taken_wake_is_not_left_published_as_delivery() {
    let hub = Hub::new("s-wake");
    hub.set_activity_source(Arc::new(|h: &Hub| {
        let w = if h.work_pending() {
            vec![crate::activity::Waiting::Delivery]
        } else {
            Vec::new()
        };
        crate::activity::Activity::of(w)
    }));
    assert!(hub.wake_its_own_reader());
    assert!(
        hub.activity()
            .waiting_on()
            .contains(&crate::activity::Waiting::Delivery),
        "a rung wake is owed work: {:?}",
        hub.activity()
    );
    assert!(matches!(hub.take_own_work(), OwnWork::Wake));
    assert!(
        hub.activity().waiting_on().is_empty(),
        "the taken wake is still published: {:?}",
        hub.activity()
    );
}

/// Two refreshes do not overtake each other: the one that READ the queue non-empty cannot publish
/// its `Busy(Delivery)` after the thread that took the command published `Quiet`. `court_activity`'s
/// `a_command_that_starts_no_turn_leaves_the_session_quiet` is this race lost one run in thirty -
/// the last ActivityChanged of the run was `Busy { waiting_on: [Delivery] }` over an empty queue,
/// and the hub said the session owed a turn nobody owed.
#[test]
fn a_stale_activity_read_cannot_land_after_the_newer_one() {
    let hub = Hub::new("s-activity-race");
    let (computed, first_read) = std::sync::mpsc::channel::<()>();
    let (published, first_published) = std::sync::mpsc::channel::<()>();
    let published = std::sync::Mutex::new(published);
    let first_published = std::sync::Mutex::new(first_published);
    let first = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let first = std::sync::Arc::clone(&first);
    hub.set_activity_source(Arc::new(move |_h: &Hub| {
        // The reader that runs first reads a queue with a command in it, and is held there until
        // the other refresh has done its work. Under the guard that wait times out - the other one
        // cannot start until this one has published - and the value it publishes is then the older
        // one, which the other one corrects.
        if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = computed.send(());
            let _ = first_published
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recv_timeout(std::time::Duration::from_millis(200));
            crate::activity::Activity::of(vec![crate::activity::Waiting::Delivery])
        } else {
            let _ = published.lock().unwrap_or_else(|e| e.into_inner()).send(());
            crate::activity::Activity::Quiet
        }
    }));

    let other = Arc::clone(&hub);
    let racer = std::thread::spawn(move || other.refresh_activity());
    first_read
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the first reader is in its source");
    let _ = hub.refresh_activity();
    let _ = racer.join();

    assert_eq!(
        hub.activity(),
        crate::activity::Activity::Quiet,
        "the newer reading is the one published, whatever order the two threads ran in"
    );
    // And one ActivityChanged of each kind went out, the Quiet last: a head never ends on Delivery.
    let said: Vec<crate::activity::Activity> = hub
        .retained()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::ActivityChanged { activity } => Some(activity),
            _ => None,
        })
        .collect();
    assert_eq!(
        said.last(),
        Some(&crate::activity::Activity::Quiet),
        "the last word a head heard about activity: {said:?}"
    );
}

#[test]
fn an_open_card_is_pending_typed_and_a_childs_names_the_child() {
    use letibot_transcript::pending::{Pending, PendingKind};
    let hub = Hub::new("s");
    hub.publish(requested("r1", "rm -rf /"));
    let mut child = requested("r2", "cargo test");
    if let SessionEvent::DecisionRequested { subagent, kind, .. } = &mut child {
        *kind = "question".into();
        *subagent = Some(crate::event::SubagentAsk {
            handle: "s-sub-1".into(),
            task: "run it".into(),
            root: "s".into(),
            ..Default::default()
        });
    }
    hub.publish(child);
    assert_eq!(
        hub.pending(),
        vec![
            Pending::new(PendingKind::Approval, "s", "r1"),
            Pending::new(PendingKind::Question, "s-sub-1", "r2"),
        ]
    );
    hub.publish(answered("r1", "deny"));
    assert_eq!(hub.pending().len(), 1, "a settled card is not pending");
}

/// A call id repeats by round, so a call's decision is only one that settled after the mark taken
/// before it ran: an earlier round's approval of the same id is not this call's.
#[test]
fn a_calls_decision_is_one_settled_after_the_mark() {
    let hub = Hub::new("s");
    assert_eq!(hub.last_settled(), None);
    hub.publish(requested("r1", "rm -rf /"));
    hub.publish(answered("r1", "allow"));
    let call = |hub: &Hub| {
        hub.lock()
            .view
            .settled_decisions()
            .last()
            .and_then(|d| d.call_id.clone())
            .expect("the fixture names a call")
    };
    let id = call(&hub);
    assert_eq!(
        hub.settled_after(None, &id).map(|d| d.req_id),
        Some("r1".into())
    );

    let mark = hub.last_settled();
    assert_eq!(mark.as_deref(), Some("r1"));
    assert_eq!(
        hub.settled_after(mark.as_deref(), &id),
        None,
        "the last round's decision was taken for this one"
    );
    hub.publish(requested("r2", "rm -rf /"));
    hub.publish(answered("r2", "deny"));
    assert_eq!(
        hub.settled_after(mark.as_deref(), &id).map(|d| d.req_id),
        Some("r2".into())
    );
    assert_eq!(hub.settled_after(mark.as_deref(), "other"), None);
}

/// A subagent's card is raised on the session that has the head and settles there, and the call it
/// names is the CHILD's: the same id as this session's own call is not this call's decision, so a
/// row keyed on the id alone would wear the child's approval.
#[test]
fn a_subagents_decision_with_this_call_id_is_not_this_sessions() {
    let hub = Hub::new("s");
    let mut child = requested("r-child", "cargo test in the child");
    if let SessionEvent::DecisionRequested { subagent, .. } = &mut child {
        *subagent = Some(crate::event::SubagentAsk {
            handle: "s-sub-1".into(),
            task: "run it".into(),
            root: "s".into(),
            ..Default::default()
        });
    }
    hub.publish(child);
    hub.publish(answered("r-child", "allow"));
    let settled = hub.snapshot().settled_decisions;
    assert_eq!(
        settled[0].session.as_deref(),
        Some("s-sub-1"),
        "the settled record does not say whose call it was: {settled:?}"
    );
    // Both cards name call `c1` (the fixture's), so only the session half tells them apart.
    assert_eq!(
        hub.settled_after(None, "c1"),
        None,
        "the child's approval was taken for this session's call"
    );

    hub.publish(requested("r-own", "rm -rf /"));
    hub.publish(answered("r-own", "deny"));
    let own = hub
        .settled_after(None, "c1")
        .expect("this session's own decision");
    assert_eq!(own.req_id, "r-own");
    assert_eq!(own.session, None, "this session's own call names no child");
}

/// A second load of a skill still queued is collapsed into the first, and says so.
#[test]
fn a_second_load_of_a_queued_skill_is_collapsed() {
    let hub = Hub::new("s");
    let a = hub.attach("tui", "operator", Caps::default(), 0);
    let load = |then: &str| CommandKind::LoadSkill {
        name: "pane-screenshot".into(),
        then: then.into(),
    };
    hub.submit(&a.head_id, "c1", 0, load(""));
    let f = hub.submit(&a.head_id, "c2", 0, load(""));
    assert!(
        matches!(f, ServerFrame::Accepted { ref note, .. } if note.contains("collapsed")),
        "{f:?}"
    );
    // The operator's own words after the name are a different request, and still queue.
    hub.submit(&a.head_id, "c3", 0, load("look at pane 2"));
    let mut loads = 0;
    while let Some(c) = hub.try_command() {
        loads += usize::from(matches!(c.kind, CommandKind::LoadSkill { .. }));
    }
    assert_eq!(loads, 2);
}

/// A pane flooding a head that is not reading drops its own oldest bytes, never a fact frame:
/// the `Settings` pushed before the flood is still delivered, once, as its latest value.
#[test]
fn a_flooding_pane_never_evicts_a_settings_frame() {
    use crate::protocol::{ServerFrame, SettingRow};
    let settings = |v: &str| ServerFrame::Settings {
        rows: vec![SettingRow {
            key: "model".into(),
            value: v.into(),
            source: String::new(),
            editable: String::new(),
            choices: vec![],
            tools: vec![],
        }],
    };
    let hub = Hub::new("side-facts");
    let head = hub.attach("h", "tui", Caps::default(), 0).head_id;
    hub.push_frame(settings("glm/glm-5.3"));
    hub.push_frame(settings("deepseek/deepseek-flash"));
    for i in 0..(MAX_SIDE + 50) {
        hub.push_frame(ServerFrame::TermOutput {
            pane: 1,
            bytes: format!("{i}").into_bytes(),
        });
    }
    let Delivery::Frames(frames) = hub.next_batch(&head, 256) else {
        panic!("the side channel first");
    };
    assert_eq!(frames.len(), MAX_SIDE);
    let facts: Vec<&ServerFrame> = frames
        .iter()
        .filter(|f| matches!(f, ServerFrame::Settings { .. }))
        .collect();
    assert_eq!(facts, vec![&settings("deepseek/deepseek-flash")]);
}

/// A waiter that let a card's deadline pass: it takes no answer any more, and it says why.
struct Expired;

impl AnswerSink for Expired {
    fn answer(&self, _req_id: &str, _identity: &str, _reply: &Reply) -> bool {
        false
    }
    fn cancel(&self, _why: &str) {}
    fn describe(&self) -> String {
        "a waiter whose deadline passed".into()
    }
    fn expired(&self, req_id: &str) -> Option<String> {
        (req_id == "r1").then(|| format!("{REJECT_EXPIRED_DECISION} at 12:00:00 UTC"))
    }
}

fn allow(req_id: &str) -> CommandKind {
    CommandKind::Answer {
        req_id: req_id.into(),
        reply: Reply::Permission {
            option_id: "allow".into(),
            pattern: None,
            note: None,
            bounded: false,
        },
    }
}

/// An answer is handed to whoever waits on it BEFORE it is announced, and the waiter's own word
/// decides: one that reached nobody is refused to the head with the waiter's sentence, not
/// accepted and dropped. Before, `Accepted` was built first and the sink's `false` was ignored.
#[test]
fn an_answer_the_waiter_refuses_is_refused_to_the_head_and_never_announced() {
    let hub = Hub::new("s");
    hub.set_answer_sink(Arc::new(Expired));
    let a = attach(&hub, 64);
    // The card is still open on the view: the close is on its way and has not landed.
    hub.publish(requested("r1", "rm -rf /"));
    let f = hub.submit(&a.head_id, "c1", 0, allow("r1"));
    assert!(
        matches!(&f, ServerFrame::Rejected { reason, .. }
            if reason == &format!("{REJECT_EXPIRED_DECISION} at 12:00:00 UTC")),
        "{f:?}"
    );
    // Nothing was said on the log, and nothing was queued: nobody was waiting to drain it.
    let Delivery::Events(batch) = hub.next_batch(&a.head_id, 64) else {
        panic!()
    };
    assert!(
        batch
            .events()
            .iter()
            .all(|e| !matches!(&e.event, SessionEvent::CommandIssued { .. })),
        "a refused answer was announced as made: {:?}",
        batch.events()
    );
    assert!(
        hub.try_command().is_none(),
        "an answer nobody took must not sit on the queue the waiter would have drained"
    );
}

/// A decision the view no longer holds is refused with the waiter's own sentence when the waiter
/// let it expire, and with the hub's plain words for any other id.
#[test]
fn an_answer_to_an_expired_decision_is_refused_with_what_the_waiter_said() {
    let hub = Hub::new("s");
    hub.set_answer_sink(Arc::new(Expired));
    let a = attach(&hub, 64);
    hub.publish(requested("r1", "rm -rf /"));
    hub.publish(answered("r1", "deny"));
    let f = hub.submit(&a.head_id, "c1", 0, allow("r1"));
    assert!(
        matches!(&f, ServerFrame::Rejected { reason, .. }
            if reason == &format!("{REJECT_EXPIRED_DECISION} at 12:00:00 UTC")),
        "{f:?}"
    );
    let f = hub.submit(&a.head_id, "c2", 0, allow("r9"));
    assert!(
        matches!(&f, ServerFrame::Rejected { reason, .. } if reason == REJECT_UNKNOWN_DECISION),
        "an id nobody here ever waited on: {f:?}"
    );
}

/// A queued stop comes back with the CAUSE the door stated, not with a reading of the id it was
/// submitted under: a session being stopped has to stop its own children with the act that stopped
/// it, and an id is not a fact about who acted (a head's own id is `h1-7`, and `job_kill` is one tag
/// for a person and a parent alike).
#[test]
fn a_queued_interrupt_comes_back_with_the_cause_the_door_stated() {
    let hub = Hub::new("s-stopped");
    assert!(hub.submit_daemon(
        "daemon",
        "daemon_close-shortid",
        CommandKind::Interrupt {
            reason: "the daemon closed your session".into(),
            by: crate::stop::StopCause::DaemonClose,
        },
    ));
    let (reason, by) = hub.take_queued_interrupt().expect("the stop is queued");
    assert_eq!(reason, "the daemon closed your session");
    assert_eq!(
        by,
        crate::stop::StopCause::DaemonClose,
        "the cause travels with the interrupt, and it is what the stopped session's subtree is \
         stopped with"
    );
    // A stop the daemon submitted carries its cause, not a head id, so `DAEMON_SUBMITTER` cannot
    // be mistaken for a head.
    assert!(hub.take_queued_interrupt().is_none(), "a take is a take");
}
