//! Delivery at the round boundary and the turn's start: what a running turn is handed, and what waits for the next break.
//! The decision is `crate::delivery`'s and asserted there; these drive it through the steering source a turn polls.

use super::*;

use crate::delivery::{DeliveryLog, LOG};
use crate::jobwatch::TurnEnd;
use letibot_tokencore::store::{TodoBy, TodoCondition, TodoNeed, TodoStatus};
use letibot_tools::runtime::WantedNow;
use std::time::{Duration, SystemTime};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// The record's lines, parsed.
    fn records(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.0.join(LOG))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a record line is JSON"))
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The answer budget these fixtures pass. None carries a whole `answer`, so every notice keeps its
/// pointer line and the delivery rules below are measured unchanged.
const DEFAULT_INLINE: usize = crate::leticode_config::DEFAULT_SUBAGENT_ANSWER_INLINE_CHARS;

fn settled(job: &str, state: &str, arrived: SystemTime) -> JobCompletion {
    JobCompletion {
        memory: None,
        kind: BackgroundKind::Job,
        owner: "s-r79".into(),
        job: job.into(),
        command: format!("make {job}"),
        slug: None,
        state: state.into(),
        produced: 12,
        elapsed_ms: 1500,
        detail: String::new(),
        answer: String::new(),
        arrived,
        later: false,
    }
}

/// A session's watcher set - a ROOT's when `child` is false, a child's (joined to a parent's
/// tree, which is what gives it a level above) when true.
fn watchers(hub: &Arc<Hub>, child: bool) -> Arc<JobWatchers> {
    let own = JobWatchers::watching_tasks(hub, None);
    if child {
        let parent = JobWatchers::watching_tasks(&Hub::new("s-parent"), None);
        own.shares_tree(&parent)
    } else {
        own
    }
}

fn deliveries(
    w: &Arc<JobWatchers>,
    board: Vec<TodoItem>,
    dir: &Scratch,
    cap: Duration,
) -> Deliveries {
    Deliveries::new(
        Arc::clone(w),
        Some(Arc::new(TodoBoard::new(board))),
        DeliveryLog::under(&dir.0, "s-r79"),
        cap,
        "s-r79",
        DEFAULT_INLINE,
    )
}

/// [`deliveries`] for a session of its own. The room's pen is one per process and keyed by session,
/// so a test that pushes room lines under the shared `s-r79` hands them to every other test here.
fn room_deliveries(w: &Arc<JobWatchers>, dir: &Scratch, cap: Duration, sid: &str) -> Deliveries {
    Deliveries::new(
        Arc::clone(w),
        Some(Arc::new(TodoBoard::new(Vec::new()))),
        DeliveryLog::under(&dir.0, sid),
        cap,
        sid,
        DEFAULT_INLINE,
    )
}

fn steering(hub: &Arc<Hub>, d: Deliveries) -> HubSteering {
    HubSteering {
        hub: hub.clone(),
        // No host: these fixtures are about the delivery rules, not about a layer's words.
        host: None,
        trail: None,
        injected: Arc::new(Mutex::new(VecDeque::new())),
        monitors: None,
        monitor_cursor: Arc::new(AtomicUsize::new(0)),
        deliveries: Some(d),
        subagents: None,
        held: Default::default(),
        claims: Default::default(),
        stopped: Default::default(),
        stalled: Default::default(),
        on_foreign_weights: false,
        unsaved: Default::default(),
        todos: None,
        // These fixtures are about deliveries, not about the tree: a session with no parent
        // words a message `message from session `<id>`` - see `message_from_a_session`.
        parent: None,
        at_boundary: false,
        cheap: false,
        switch_ask: None,
        blobs: None,
    }
}

/// One poll at a step boundary, which is the only poll a turn's results are handed over at
/// - a poll between tokens answers nothing, which is its own test.
fn boundary(s: &mut HubSteering) -> Option<SteeringMessage> {
    s.at_a_step_boundary();
    s.try_next()
}

/// Wait until the clock is more than `window` past `since`. The product measures its own windows
/// on the wall clock, so the wait is for that clock and not for a guess at it; `window` of zero is
/// "the clock has moved at all", which is what an ordering by arrival stamp needs.
fn clock_past(since: SystemTime, window: Duration) {
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || SystemTime::now()
            .duration_since(since)
            .is_ok_and(|d| d > window)),
        "the clock never left {since:?} by more than {window:?}"
    );
}

fn row(when: Option<TodoCondition>, needs: Vec<TodoNeed>) -> TodoItem {
    TodoItem {
        content: "land the release".into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when,
        needs,
    }
}

/// A routine completion during a long turn is held, and the batch arrives as ONE note at the boundary: a child does not
/// hear every settlement at its next round: neither of two routine ones reaches it mid-turn, with both under one
/// `[meanwhile]` line and recorded as a batch of two with the times they arrived.
#[test]
fn a_routine_completion_during_a_long_turn_is_held_and_arrives_as_one_batch() {
    let dir = Scratch::new("r79-batch");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, true);
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    let mut s = steering(&hub, d.clone());

    let first = SystemTime::now() - Duration::from_secs(30);
    w.queue_for_test(settled("j1", "exited 0", first));
    assert!(
        boundary(&mut s).is_none(),
        "a routine completion interrupted a running turn"
    );
    w.queue_for_test(settled("j2", "exited 0", SystemTime::now()));
    assert!(boundary(&mut s).is_none(), "the second one did too");
    assert_eq!(w.held_count(), 2, "both are held, not dropped");
    assert!(dir.records().is_empty(), "nothing has been delivered yet");

    // The long turn ends; the next turn's start (a prompt that got there before the turn-end
    // wake) carries what was held through it.
    w.turn_ended(TurnEnd::Done);
    let note = d.at_turn_start().expect("the next turn carries the batch");
    assert!(
        note.starts_with("[meanwhile] Finished while you were working:"),
        "{note}"
    );
    assert!(
        note.contains("[job] 2 jobs you backgrounded have ended:")
            && note.contains("`j1` exited 0")
            && note.contains("`j2` exited 0"),
        "one batch, in the [job] group's own words: {note}"
    );
    assert_eq!(w.held_count(), 0, "the batch is taken once");
    assert!(d.at_turn_start().is_none(), "and not delivered twice");

    let rec = dir.records();
    assert_eq!(rec.len(), 2, "{rec:?}");
    for r in &rec {
        assert_eq!(r["rule"], "batch");
        assert_eq!(r["batch"], 2);
        assert_eq!(r["kind"], "job");
        assert_eq!(r["session"], "s-r79");
    }
    let j1 = rec.iter().find(|r| r["handle"] == "j1").unwrap();
    let first_ms = first
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert_eq!(j1["arrived_at_ms"], first_ms);
    assert!(
        j1["waited_ms"].as_u64().unwrap() >= 30_000,
        "the wait is measured from the arrival: {j1}"
    );
}

/// A ROOT's watcher set rung through a real registry's bell, with its hub adopted - so a test can
/// ask the worker's own question, *is there a wake for this session?*
fn rung_watchers() -> (
    Arc<Hub>,
    Arc<JobWatchers>,
    Arc<letibot_sessionlog::registry::Registry>,
) {
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry.new_hub("s-r79".to_string());
    registry
        .adopt(
            hub.clone(),
            "s-r79".to_string(),
            letibot_sessionlog::registry::SessionWiring {
                model: "m".into(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: "/".into(),
            },
            None,
        )
        .expect("adopted");
    let w = JobWatchers::watching_tasks(&hub, Some(Arc::clone(registry.bell())));
    (hub, w, registry)
}

fn woken(registry: &letibot_sessionlog::registry::Registry) -> bool {
    matches!(
        registry.next_work_until(Some(std::time::Instant::now())),
        letibot_sessionlog::registry::WorkOrIdle::Work(
            letibot_sessionlog::registry::Work::Woken(id)
        ) if id == "s-r79"
    )
}

/// Mid-turn a routine result is still held; the turn's END wakes the session for it, and the wake hands it over as one
/// batch under the turn-end heading. Holding is for a RUNNING turn only: the round boundary still holds without
/// interrupting, the turn end rings the wake when something is held, and `between_turns` delivers it as `turn_end`.
#[test]
fn the_end_of_a_turn_with_results_held_wakes_the_session_for_them() {
    let dir = Scratch::new("r79-turn-end");
    let (hub, w, registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    let mut s = steering(&hub, d.clone());

    w.turn_ended(TurnEnd::Done);
    assert!(!woken(&registry), "a turn that held nothing wakes nothing");

    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    assert!(boundary(&mut s).is_none(), "mid-turn it is still held");
    assert_eq!(w.held_count(), 1);
    assert!(!woken(&registry), "and holding it rang nothing");

    w.turn_ended(TurnEnd::Done);
    assert!(woken(&registry), "the turn ended with a result held");

    let b = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    assert_eq!(
        b.parts.len(),
        2,
        "the heading and the one held result, and nothing said at once: {:?}",
        b.parts
    );
    let batch = b.batch().expect("the held result is delivered");
    assert!(
        batch.starts_with("[meanwhile] Finished while you were working:")
            && batch.contains("`j1` exited 0"),
        "{batch}"
    );
    assert_eq!(w.held_count(), 0);
    let rec = dir.records();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0]["rule"], "turn_end");
}

/// Between turns the line is the turn's end: what arrived before it is the batch under its heading, and what arrived
/// after it while the session was idle is an ordinary notice with no heading, recorded as `idle`. Several held results
/// are ONE batch.
#[test]
fn an_idle_arrival_is_an_ordinary_notice_and_the_held_ones_are_one_batch() {
    let dir = Scratch::new("r79-idle");
    let (_hub, w, _registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));

    w.hold(vec![
        settled("j1", "exited 0", SystemTime::now()),
        settled("j2", "exited 0", SystemTime::now()),
    ]);
    w.turn_ended(TurnEnd::Done);
    // The idle arrival is one the turn clock puts AFTER the turn, and a coarse clock can stamp
    // both in one tick.
    clock_past(
        w.last_turn_ended().expect("the turn just ended"),
        Duration::ZERO,
    );
    w.queue_for_test(settled("j3", "exited 0", SystemTime::now()));

    let b = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    // The two held results arrived first, so they are said first - under the one heading - and the
    // idle arrival is the ordinary notice after them.
    let batch = b.batch().expect("the two held");
    assert!(
        batch.starts_with("[meanwhile] Finished while you were working:")
            && batch.contains("`j1`")
            && batch.contains("`j2`")
            && !batch.contains("`j3`"),
        "{batch}"
    );
    let idle = b.parts.last().expect("the idle arrival is said").text();
    assert!(
        idle.starts_with("[job] ") && idle.contains("`j3`"),
        "{idle}"
    );
    assert!(!idle.contains("`j1`") && !idle.contains("[meanwhile]"));
    let rules: Vec<(String, String, u64)> = dir
        .records()
        .iter()
        .map(|r| {
            (
                r["handle"].as_str().unwrap().into(),
                r["rule"].as_str().unwrap().into(),
                r["batch"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rules,
        [
            ("j3".into(), "idle".into(), 1),
            ("j1".into(), "turn_end".into(), 2),
            ("j2".into(), "turn_end".into(), 2),
        ]
    );
}

/// The `HeldResults` events the hub has been handed, in order, as `(jobs, subagents, failed)`.
fn held_said(hub: &Hub) -> Vec<(u64, u64, u64)> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match e.event {
            letibot_sessionlog::SessionEvent::HeldResults {
                jobs,
                subagents,
                failed,
                ..
            } => Some((jobs, subagents, failed)),
            _ => None,
        })
        .collect()
}

/// The held set is said on the hub every time it changes, by kind and failures, and only then: a job and a failed
/// subagent held at a round boundary say `(1, 1, 1)`, a boundary that changes nothing says nothing, and delivering it
/// says `(0, 0, 0)`.
#[test]
fn the_held_counts_are_said_on_the_hub_when_they_change() {
    let dir = Scratch::new("r79-held-said");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    let mut s = steering(&hub, d.clone());

    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    w.queue_for_test(JobCompletion {
        kind: BackgroundKind::Subagent,
        ..settled("s-child", "failed", SystemTime::now())
    });
    assert!(
        boundary(&mut s).is_none(),
        "both are routine, so both are held"
    );
    assert_eq!(held_said(&hub), [(1, 1, 1)]);

    assert!(boundary(&mut s).is_none());
    assert_eq!(
        held_said(&hub),
        [(1, 1, 1)],
        "a boundary that changed nothing said nothing"
    );

    w.turn_ended(TurnEnd::Done);
    let b = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    assert!(b.batch().is_some());
    assert_eq!(held_said(&hub), [(1, 1, 1), (0, 0, 0)]);
}

/// A `when: job` row's job is delivered at once - to a ROOT too, at the round boundary of the
/// turn that is running. Otherwise a root hears nothing mid-turn: every settlement waits for the
/// turn to end and then costs a wake turn. A routine one beside it stays held.
#[test]
fn a_when_job_rows_job_is_delivered_at_once() {
    let dir = Scratch::new("r79-when");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = vec![row(
        Some(TodoCondition::Job {
            handle: "j12".into(),
        }),
        Vec::new(),
    )];
    let mut s = steering(&hub, deliveries(&w, board, &dir, Duration::from_secs(600)));

    w.queue_for_test(settled("j12", "exited 0", SystemTime::now()));
    w.queue_for_test(settled("j13", "exited 0", SystemTime::now()));
    let got = boundary(&mut s).expect("the plan waits on j12");
    assert!(
        got.text
            .starts_with("[job] a job you backgrounded has ended:")
            && got.text.contains("`j12`")
            && !got.text.contains("`j13`"),
        "{}",
        got.text
    );
    assert!(!got.from_operator && !got.urgent);
    assert_eq!(w.held_count(), 1, "j13 is nobody's dependency and waits");
    let rec = dir.records();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0]["rule"], "immediate:when_job");
    assert_eq!(rec[0]["batch"], 1);
}

/// The failure of a needed job is immediate - named by the slug the row used - and recorded
/// as a broken dependency rather than as a need met.
#[test]
fn the_failure_of_a_needed_job_is_immediate() {
    let dir = Scratch::new("r79-failed");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = vec![row(
        None,
        vec![TodoNeed::Job {
            handle: "release-build".into(),
        }],
    )];
    let mut s = steering(&hub, deliveries(&w, board, &dir, Duration::from_secs(600)));

    let mut c = settled("j40", "exited 101", SystemTime::now());
    c.slug = Some("release-build".into());
    w.queue_for_test(c);
    let got = boundary(&mut s).expect("a broken dependency stops the work");
    assert!(
        got.text.contains("`release-build · j40` exited 101"),
        "{}",
        got.text
    );
    assert_eq!(dir.records()[0]["rule"], "immediate:dependency_failed");
}

/// `wake: "now"` is immediate, and so is a result the model asked for with a wait after it
/// had been held - the sort re-reads what is held against what is wanted now.
#[test]
fn wake_now_and_a_wait_are_immediate() {
    let dir = Scratch::new("r79-now");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let mut s = steering(
        &hub,
        deliveries(&w, Vec::new(), &dir, Duration::from_secs(600)),
    );

    w.want_now("j5", WantedNow::WakeNow);
    w.queue_for_test(settled("j5", "exited 0", SystemTime::now()));
    let got = boundary(&mut s).expect("wake: now");
    assert!(got.text.contains("`j5`"), "{}", got.text);

    w.queue_for_test(settled("j6", "exited 0", SystemTime::now()));
    assert!(boundary(&mut s).is_none(), "j6 is routine and held");
    w.want_now("j6", WantedNow::Awaited);
    let got = boundary(&mut s).expect("a job_wait on a held result promotes it");
    assert!(got.text.contains("`j6`"), "{}", got.text);
    assert_eq!(w.held_count(), 0);

    let rules: Vec<String> = dir
        .records()
        .iter()
        .map(|r| r["rule"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(rules, ["immediate:wake_now", "immediate:awaited"]);
}

/// The sort runs at a step boundary, not on every streamed delta: what a turn may
/// deliver is read from the whole board and taken out of the held set, so a poll between tokens
/// answers nothing and the boundary the engine marks is where the result comes in - once.
#[test]
fn a_result_waits_for_the_step_boundary_and_not_for_a_token() {
    let dir = Scratch::new("r79-boundary");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let mut s = steering(
        &hub,
        deliveries(&w, Vec::new(), &dir, Duration::from_secs(600)),
    );

    w.want_now("j9", WantedNow::WakeNow);
    w.queue_for_test(settled("j9", "exited 0", SystemTime::now()));
    assert!(
        s.try_next().is_none(),
        "a poll between tokens delivered a result, which is the whole board read per token"
    );
    assert!(w.pending(), "it is still the queue's: nothing was taken");
    assert!(dir.records().is_empty(), "and nothing was recorded");

    s.at_a_step_boundary();
    let got = s.try_next().expect("the boundary hands over an immediate");
    assert!(got.text.contains("`j9`"), "{}", got.text);
    assert!(s.try_next().is_none(), "one boundary, one handover");
    assert_eq!(dir.records().len(), 1, "{:?}", dir.records());
}

/// The starvation cap: a turn running with a result held past the (here shortened) cap gets
/// the batch at its next round boundary anyway, as one note - and not before.
#[test]
fn the_starvation_cap_releases_the_batch_mid_turn() {
    let dir = Scratch::new("r79-cap");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let cap = Duration::from_millis(300);
    let mut s = steering(&hub, deliveries(&w, Vec::new(), &dir, cap));

    w.queue_for_test(settled("j7", "exited 0", SystemTime::now()));
    w.queue_for_test(settled("j8", "exited 1", SystemTime::now()));
    let queued_at = SystemTime::now();
    assert!(
        boundary(&mut s).is_none(),
        "inside the cap, nothing comes in"
    );
    // The cap is measured from the arrival, which is stamped before `queued_at`.
    clock_past(queued_at, cap);
    let got = boundary(&mut s).expect("past the cap, the batch is released");
    assert!(
        got.text
            .starts_with("[meanwhile] Finished while you were working:"),
        "{}",
        got.text
    );
    assert!(
        got.text.contains("`j7`") && got.text.contains("`j8`"),
        "{}",
        got.text
    );
    assert!(boundary(&mut s).is_none(), "one note, once");
    let rec = dir.records();
    assert_eq!(rec.len(), 2);
    assert!(
        rec.iter()
            .all(|r| r["rule"] == "starvation" && r["batch"] == 2),
        "{rec:?}"
    );
}

/// A held batch with a row waiting on it says the plan line and a head that does not deny
/// it, so it never says "nothing in your plan was waiting on it" over a line naming the row
/// that was.
#[test]
fn a_held_batch_never_denies_the_plan_line_under_it() {
    let board = waiting_board();
    let text = meanwhile_notice(
        vec![settled("j12", "exited 0", SystemTime::UNIX_EPOCH)],
        "s-r79",
        crate::delivery::Rule::Batch,
        crate::delivery::HELD_RESULTS_CAP,
        &board,
        DEFAULT_INLINE,
    );
    assert!(
        text.contains("Waiting on this: \"make tier 1 green\""),
        "the row that waited on it is named: {text}"
    );
    assert!(
        !text.to_lowercase().contains("nothing in your plan"),
        "a head that says the plan was not waiting contradicts the line under it: {text}"
    );
}

/// The batch's own words are pinned for the head: `[meanwhile] …` and then the `[job]` group
/// exactly as `completion_notice` writes it, so the head's compact job rows parse it. Written to
/// the head's fixture and compared byte for byte, as `job_notice_*.txt` are.
#[test]
fn the_meanwhile_notice_is_the_heads_fixture() {
    let batch = vec![
        JobCompletion {
            slug: Some("release-build".into()),
            command: "cargo build --release".into(),
            produced: 1008,
            elapsed_ms: 174_000,
            ..settled("j1042", "exited 0", SystemTime::UNIX_EPOCH)
        },
        JobCompletion {
            command: "cargo test -p letibot-tui".into(),
            produced: 0,
            elapsed_ms: 4_400,
            ..settled("j1043", "exited 101", SystemTime::UNIX_EPOCH)
        },
    ];
    // Both headings the head is handed: the batch that rode a turn started for another reason, and the batch delivered
    // the moment the turn it was held through ended.
    for (rule, fixture) in [
        (crate::delivery::Rule::Batch, "job_notice_meanwhile.txt"),
        (
            crate::delivery::Rule::TurnEnd,
            "job_notice_meanwhile_turn_end.txt",
        ),
    ] {
        let text = meanwhile_notice(
            batch.clone(),
            "s-r79",
            rule,
            crate::delivery::HELD_RESULTS_CAP,
            &[],
            DEFAULT_INLINE,
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tui/src/app/tests/fixtures")
            .join(fixture);
        if std::env::var_os("LETIBOT_BLESS_JOB_NOTICE").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        let pinned = std::fs::read_to_string(&path).expect("the head's fixture exists");
        assert_eq!(
            text, pinned,
            "the [meanwhile] notice changed; regenerate the head's fixture {fixture} with \
             LETIBOT_BLESS_JOB_NOTICE=1 and update the head's parser with it"
        );
    }
}

/// The pg-noop board for the grace tests: the operator's row and the model's CRITERION row, both
/// attached with `wait_on` to the gate job `j12`, and one row that waits on nothing.
fn waiting_board() -> Vec<TodoItem> {
    let wait = || {
        vec![TodoNeed::Job {
            handle: "j12".into(),
        }]
    };
    vec![
        TodoItem {
            content: "make tier 1 green".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Operator,
            when: None,
            needs: wait(),
        },
        TodoItem {
            content: "CRITERION, NOT A TASK — stays open until the gate is green".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: wait(),
        },
        TodoItem {
            content: "write the notes".into(),
            status: TodoStatus::Completed,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
        },
    ]
}

/// What the end-of-turn check may ask about, read the way `Harness::running_jobs` reads it.
fn askable(board: &[TodoItem], w: &JobWatchers, cap: Duration, now: SystemTime) -> Vec<String> {
    let jobs = graced_endings(
        letibot_tools::builtins::todo::RunningJobs::none(),
        board,
        w,
        cap,
        now,
    );
    crate::sessions::the_plan_as_checked(
        board,
        &letibot_tools::builtins::todo::ChildSessions::none(),
        &jobs,
    )
    .into_iter()
    .map(|r| r.content)
    .collect()
}

/// The grace after a wait ends, step by step: quiet until the model has READ the completion and finished a turn after
/// the one it arrived in. Ended and still queued is quiet, delivered at a round boundary and then that turn ends is
/// quiet, and the NEXT turn ends is askable. The fact guarded is the delivery, not a timer.
#[test]
fn a_wait_ons_grace_lasts_until_the_turn_after_the_completion_was_read() {
    let dir = Scratch::new("grace-steps");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = waiting_board();
    let cap = Duration::from_secs(600);
    let mut s = steering(&hub, deliveries(&w, board.clone(), &dir, cap));
    assert_eq!(
        askable(&board, &w, cap, SystemTime::now()).len(),
        2,
        "before the job ends nothing is graced (the running-job quiet is the harness's other read)"
    );

    // 1. The job ends; its completion is queued and not yet read.
    w.queue_for_test(settled("j12", "exited 0", SystemTime::now()));
    assert!(
        askable(&board, &w, cap, SystemTime::now()).is_empty(),
        "ended but undelivered: both waiting rows are quiet"
    );

    // 2. Delivered at the running turn's round boundary, and that turn ends.
    let got = boundary(&mut s).expect("a needed job is immediate");
    assert!(got.text.contains("`j12` exited 0"), "{}", got.text);
    assert!(
        askable(&board, &w, cap, SystemTime::now()).is_empty(),
        "delivered mid-turn: quiet"
    );
    w.turn_ended(TurnEnd::Done);
    assert!(
        askable(&board, &w, cap, SystemTime::now()).is_empty(),
        "at the end of the delivering turn the model has only just read it: still quiet"
    );

    // 3. The next turn ends without the rows being moved: they are the check's again.
    w.turn_ended(TurnEnd::Done);
    assert_eq!(
        askable(&board, &w, cap, SystemTime::now()),
        vec![
            "make tier 1 green".to_string(),
            "CRITERION, NOT A TASK — stays open until the gate is green".to_string()
        ],
        "a whole turn after the read, the rows are askable"
    );
}

/// A result HELD for the boundary is undelivered too, and quiet - and so is a completion delivered as
/// a wake's own turn start, until the turn after it. The held queue is the other place an ended job
/// can sit unread.
#[test]
fn a_held_or_wake_delivered_completion_is_graced_the_same_way() {
    let dir = Scratch::new("grace-held");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = waiting_board();
    let cap = Duration::from_secs(600);
    let d = deliveries(&w, board.clone(), &dir, cap);
    w.hold(vec![settled("j12", "exited 0", SystemTime::now())]);
    assert!(
        askable(&board, &w, cap, SystemTime::now()).is_empty(),
        "held, not delivered: quiet"
    );
    // Delivered as the opening of the next turn the model takes (the batch rides in with it).
    let note = d.at_turn_start().expect("the batch");
    assert!(note.contains("`j12` exited 0"), "{note}");
    w.turn_ended(TurnEnd::Done);
    assert!(
        askable(&board, &w, cap, SystemTime::now()).is_empty(),
        "the turn it opened has ended: still quiet"
    );
    w.turn_ended(TurnEnd::Done);
    assert_eq!(askable(&board, &w, cap, SystemTime::now()).len(), 2);
}

/// The backstop: a grace cannot outlive the starvation cap, so a completion never delivered cannot silence a row for
/// ever. Measured from the ending, and the idle clock is armed for the moment it runs out, since a model that went idle
/// takes no turn that would re-arm it.
#[test]
fn the_grace_has_a_backstop_and_the_clock_is_armed_for_it() {
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = waiting_board();
    let cap = crate::delivery::HELD_RESULTS_CAP;
    let ended = SystemTime::now() - Duration::from_secs(4 * 60);
    w.queue_for_test(settled("j12", "exited 0", ended));
    let now = SystemTime::now();
    assert!(askable(&board, &w, cap, now).is_empty(), "four minutes in");

    // The clock: nothing askable, so it is armed for the backstop's end - about six minutes out.
    let jobs = graced_endings(
        letibot_tools::builtins::todo::RunningJobs::none(),
        &board,
        &w,
        cap,
        now,
    );
    let t0 = std::time::Instant::now();
    let mut clock = crate::sessions::TodoNagClock::with_window(Duration::from_secs(60));
    clock.rearm(
        &board,
        t0,
        &letibot_tools::builtins::todo::ChildSessions::none(),
        &jobs,
    );
    let due = clock.due_at().expect("a deadline for the grace's end");
    let left = due - t0;
    assert!(
        left > Duration::from_secs(5 * 60) && left <= Duration::from_secs(6 * 60),
        "armed for the backstop: {left:?}"
    );

    // Past the cap, still undelivered: askable.
    assert_eq!(
        askable(&board, &w, cap, ended + cap + Duration::from_secs(1)).len(),
        2,
        "the backstop releases an undelivered ending"
    );

    // And a read completion is released by it too, without a second turn end.
    let w2 = watchers(&hub, false);
    w2.read_now(&[settled("j12", "exited 0", ended)]);
    assert!(askable(&board, &w2, cap, now).is_empty());
    assert_eq!(
        askable(&board, &w2, cap, ended + cap + Duration::from_secs(1)).len(),
        2
    );
}

/// The completion names the rows that wait on it, on both halves of the board, and says nothing when none do: the
/// gate's completion does not arrive while the row attached to it stays `in_progress`. A DONE row is not named, since
/// it owes nothing.
#[test]
fn the_completion_names_the_rows_waiting_on_it() {
    let board = waiting_board();
    let job = settled("j12", "exited 0", SystemTime::UNIX_EPOCH);
    let said = completion_notices(vec![job.clone()], "s-r79", &board, DEFAULT_INLINE).join("\n\n");
    assert!(
        said.ends_with(
            "\nWaiting on this: \"make tier 1 green\" (the operator's), \"CRITERION, NOT A TASK — \
             stays open until the gate is green\" (yours) — no longer waiting now that it has \
             ended; update them with `todo_write`."
        ),
        "{said}"
    );
    // The head still reads it: the job card parses, and the line survives the fold.
    assert!(said.starts_with("[job] a job you backgrounded has ended:"));

    // Nobody waits on j13: not a word.
    let other = settled("j13", "exited 0", SystemTime::UNIX_EPOCH);
    let plain = completion_notices(vec![other], "s-r79", &board, DEFAULT_INLINE).join("\n\n");
    assert!(!plain.contains("Waiting on"), "{plain}");

    // A subagent, by its session id, with a long row cut like the check cuts it.
    let long = "x".repeat(120);
    let rows = vec![TodoItem {
        content: long.clone(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs: vec![TodoNeed::Child {
            id: "s-r79-sub-2".into(),
        }],
    }];
    let child = JobCompletion {
        kind: BackgroundKind::Subagent,
        job: "s-r79-sub-2".into(),
        command: String::new(),
        state: "done".into(),
        detail: "all green".into(),
        ..settled("s-r79-sub-2", "done", SystemTime::UNIX_EPOCH)
    };
    let said = completion_notices(vec![child], "s-r79", &rows, DEFAULT_INLINE).join("\n\n");
    let want = format!(
        "\nWaiting on this: \"{}…\" (yours) — update it with `todo_write` now that it has \
         finished.",
        "x".repeat(79)
    );
    assert!(said.ends_with(&want), "{said}");

    // Two completions in one group: each row says which handle it waits on.
    let two = completion_notices(
        vec![job, settled("j14", "exited 0", SystemTime::UNIX_EPOCH)],
        "s-r79",
        &board,
        DEFAULT_INLINE,
    )
    .join("\n\n");
    assert!(
        two.contains("\nWaiting on these: \"make tier 1 green\" (the operator's, on `j12`)"),
        "{two}"
    );
    assert!(
        two.ends_with("no longer waiting now that they have ended; update them with `todo_write`."),
        "{two}"
    );
}

/// The settlement's row is where its job waits end: stored, the rows it names are off the job,
/// so the sweep has nothing left to say about it later. A row that never went in frees nothing.
#[test]
fn a_delivered_settlement_resolves_its_waits_in_the_same_row() {
    let dir = Scratch::new("waits-at-delivery");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, false);
    let board = Arc::new(TodoBoard::new(waiting_board()));
    let d = Deliveries::new(
        Arc::clone(&w),
        Some(Arc::clone(&board)),
        DeliveryLog::under(&dir.0, "s-r79"),
        Duration::from_secs(600),
        "s-r79",
        DEFAULT_INLINE,
    );
    let job_waits = || {
        board
            .snapshot()
            .iter()
            .filter(|r| r.needs.iter().any(|n| matches!(n, TodoNeed::Job { .. })))
            .count()
    };

    // Taken and put back: the turn did not open, so the waits stand.
    w.hold(vec![settled("j12", "exited 0", SystemTime::now())]);
    let now = d.at_turn_start_unread();
    d.put_back(now);
    assert_eq!(job_waits(), 2);

    let now = d.at_turn_start_unread();
    let text = now.text();
    assert!(text.contains("`j12` exited 0"), "{text}");
    assert!(
        text.contains("\"make tier 1 green\" (the operator's)")
            && text.contains("no longer waiting now that it has ended"),
        "the wait's end is in the settlement itself: {text}"
    );
    d.stored(&now);
    assert_eq!(job_waits(), 0, "resolved as the row was stored");
    d.read(&now);
    assert!(
        board
            .resolve_job_waits(|h| Some(format!("{h} ended")))
            .is_empty(),
        "the sweep finds nothing to note about j12"
    );
}

/// A `when: job` firing is not delayed by the grace: the grace is for the CHECK, which must not ask about a row before
/// the model has digested the ending, while a condition firing is the news itself. A row that both waits on `j12` and
/// fires on it would otherwise hear its condition a turn late.
#[test]
fn a_when_job_firing_is_not_held_back_by_the_grace() {
    let mut row = waiting_board().remove(1);
    row.when = Some(TodoCondition::Job {
        handle: "j12".into(),
    });
    let rows = vec![row];
    let graced = letibot_tools::builtins::todo::RunningJobs::none()
        .digesting("j12", Duration::from_secs(300));
    let due = due_rows(
        &rows,
        &letibot_tools::builtins::todo::ChildSessions::none(),
        &graced,
        |_| JobFate::Unknown,
    );
    assert_eq!(due.len(), 1, "the condition fires with the completion");
}

/// A want does not outlive the delivery of its result, by any door: the `wanted` map was cleared only on IMMEDIATE
/// delivery, so a want recorded while the result was held, and then handed over in the batch, stayed for the session's
/// life.
#[test]
fn a_want_is_forgotten_when_its_result_is_delivered_in_a_batch_or_already_was() {
    let dir = Scratch::new("r79-wanted");
    let hub = Hub::new("s-r79");
    let w = watchers(&hub, true);
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    let mut s = steering(&hub, d.clone());

    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    assert!(boundary(&mut s).is_none(), "a routine completion is held");
    assert_eq!(w.held_count(), 1);
    // Wanted only now, while it is held - and then handed over at once, because a want recorded
    // against a held result promotes it.
    w.want_now("j1", WantedNow::Awaited);
    let now = d.between_turns(|_| false, crate::delivery::Rule::Batch);
    assert!(now.text().contains("`j1`"), "{:?}", now.parts);
    assert_eq!(
        w.wanted("j1"),
        None,
        "the batch delivered it and the want stayed"
    );

    // A want for a result the model has already been handed is not recorded at all.
    w.want_now("j1", WantedNow::WakeNow);
    assert_eq!(
        w.wanted("j1"),
        None,
        "a want for a delivered result was kept"
    );
}

/// A batch put back is results the model was never told, and nothing rings for it again: its ring was spent by the turn that could not say it, and a stopped or failed turn takes its wake back.
/// Putting it back must ring, or the session sits on `waiting on: delivery`.
#[test]
fn a_batch_put_back_rings_the_session_that_owes_it() {
    use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};

    let dir = Scratch::new("r79-put-back");
    let registry = Registry::new();
    let hub = registry
        .create("s-r79", "", SessionWiring::default())
        .expect("the session is in the registry");
    // The create rang an Open; the next ring is the one this test is about.
    assert!(matches!(registry.next_work(), Some(Work::Open(_))));
    let w = JobWatchers::watching_tasks(&hub, Some(Arc::clone(registry.bell())));
    let d = Deliveries::new(
        Arc::clone(&w),
        None,
        DeliveryLog::under(&dir.0, "s-r79"),
        Duration::from_secs(600),
        "s-r79",
        DEFAULT_INLINE,
    );

    d.put_back(crate::harness::deliveries::HeldNow {
        parts: Vec::new(),
        told: vec![crate::delivery::Held::Result(settled(
            "j1",
            "exited 0",
            SystemTime::now(),
        ))],
        ack: 0,
        cheap: false,
    });
    assert_eq!(w.held_count(), 1, "the result was not held again");
    // And the door's turn ends as the refused one did: a stopped turn takes back a SETTLEMENT's
    // wake, and this is not one - nothing queues a second copy of what is held.
    w.turn_ended(TurnEnd::Interrupted);

    assert!(
        matches!(
            registry.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Work(Work::Woken(id)) if id == "s-r79"
        ),
        "nothing rings for the results this session still owes"
    );
}

/// The room's half of the same rule: a door that took a room line and could not open a turn hands
/// it back unacked and rings. The line's bell was spent by that turn, so otherwise nothing would
/// start it and a head would read `waiting on: delivery` on a session that stays idle.
#[test]
fn a_room_line_put_back_rings_the_session_that_owes_it() {
    use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};

    let dir = Scratch::new("r187-room-put-back");
    let registry = Registry::new();
    let hub = registry
        .create("s-r187-idle", "", SessionWiring::default())
        .expect("the session is in the registry");
    // The create rang an Open; the next ring is the one this test is about.
    assert!(matches!(registry.next_work(), Some(Work::Open(_))));
    let w = JobWatchers::watching_tasks(&hub, Some(Arc::clone(registry.bell())));
    let d = Deliveries::new(
        Arc::clone(&w),
        None,
        DeliveryLog::under(&dir.0, "s-r187-idle"),
        Duration::from_secs(600),
        "s-r187-idle",
        DEFAULT_INLINE,
    );
    // The pen a take would have emptied: the hand-back is the only line in it.
    let _ = crate::room::wake::hold("s-r187-idle");

    d.put_back(crate::harness::deliveries::HeldNow {
        parts: Vec::new(),
        told: vec![crate::delivery::Held::Room(crate::delivery::RoomLine {
            seq: 7,
            stands_for: Vec::new(),
            room: "host".into(),
            line: "#7 a line no turn has read".into(),
            arrived: SystemTime::now(),
            passing: false,
            held: false,
            no_turn: false,
        })],
        ack: 7,
        cheap: false,
    });
    assert_eq!(
        crate::room::wake::waiting("s-r187-idle"),
        1,
        "the line did not go back in the pen"
    );
    assert_eq!(w.held_count(), 0, "no result was invented from a room line");
    // The refused turn ends as one does; a stopped turn takes back a SETTLEMENT's wake.
    w.turn_ended(TurnEnd::Interrupted);

    assert!(
        matches!(
            registry.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Work(Work::Woken(id)) if id == "s-r187-idle"
        ),
        "nothing rings for the room line this session still owes"
    );
    // And it is still unseen: a hand-back acks nothing, so the turn that says it moves the mark.
    let took = crate::room::wake::hold("s-r187-idle");
    assert_eq!(took.text().len(), 1);
    assert_eq!(took.seqs, vec![7]);
}

/// A peer's passing-by line, queued and ringing nothing, then a line that mentions
/// the session. ONE door takes both, in the order they arrived, so the trigger never arrives before
/// the line it follows.
#[test]
fn a_passing_line_then_a_mention_is_one_delivery_in_seq_order() {
    use letibot_room::chat::Reach;
    let dir = Scratch::new("r187-order");
    let hub = Hub::new("s-r187-order");
    let w = watchers(&hub, false);
    let d = room_deliveries(&w, &dir, Duration::from_secs(600), "s-r187-order");
    let mut s = steering(&hub, d.clone());

    crate::room::wake::push_chat(
        "s-r187-order",
        1307,
        Reach::Passing,
        "#1307 [project] from s-peer (session) to all, passing by\n> the gate is red".into(),
    );
    crate::room::wake::push_chat(
        "s-r187-order",
        1309,
        Reach::Addressed,
        "#1309 [project] from s-peer (session) to @you\n> look at this".into(),
    );
    assert_eq!(crate::room::wake::waiting("s-r187-order"), 2);

    let got = boundary(&mut s).expect("the mention rings, and the door says both");
    let first = got.text.find("#1307").expect("#1307 is said");
    let second = got.text.find("#1309").expect("#1309 is said");
    assert!(
        first < second,
        "the trigger arrived before the line it follows: {}",
        got.text
    );
    assert_eq!(
        crate::room::wake::waiting("s-r187-order"),
        0,
        "one door, one take"
    );
    assert!(!got.urgent && !got.from_operator, "a room line is neither");
}

/// A job that ended between two room lines is said between them: one queue, so the order is the
/// arrivals' and not the door's.
#[test]
fn a_job_that_ended_between_two_room_lines_is_said_between_them() {
    use letibot_room::chat::Reach;
    let dir = Scratch::new("r187-between");
    let hub = Hub::new("s-r187-between");
    let w = watchers(&hub, false);
    let d = room_deliveries(&w, &dir, Duration::from_secs(600), "s-r187-between");
    let mut s = steering(&hub, d.clone());

    crate::room::wake::push_chat(
        "s-r187-between",
        1,
        Reach::Passing,
        "#1 the first line".into(),
    );
    let after_first = SystemTime::now();
    // `wake: "now"` so the door has an immediate to say at this boundary, not one to hold.
    w.want_now("j1", WantedNow::WakeNow);
    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    // The order asserted below is by arrival stamp, and a coarse clock can stamp two calls alike.
    clock_past(after_first, Duration::ZERO);
    crate::room::wake::push_chat(
        "s-r187-between",
        2,
        Reach::Passing,
        "#2 the second line".into(),
    );

    let got = boundary(&mut s).expect("the boundary says all three");
    let text = &got.text;
    let a = text.find("#1 the first line").expect("the first line");
    let b = text.find("`j1`").expect("the job");
    let c = text.find("#2 the second line").expect("the second line");
    assert!(a < b && b < c, "not in arrival order: {text}");
}

/// A room line that arrives while a turn runs is said at the turn's next poll, and a held result the
/// starvation cap releases at that same poll is said with it - in arrival order, under the one
/// `[meanwhile]` heading.
#[test]
fn a_room_line_arriving_after_a_held_result_is_said_after_it_when_the_cap_releases_it() {
    use letibot_room::chat::Reach;
    let dir = Scratch::new("r187-cap");
    let hub = Hub::new("s-r187-cap");
    let w = watchers(&hub, false);
    let cap = Duration::from_millis(300);
    let d = room_deliveries(&w, &dir, cap, "s-r187-cap");
    let mut s = steering(&hub, d.clone());

    w.queue_for_test(settled("j7", "exited 0", SystemTime::now()));
    let queued_at = SystemTime::now();
    assert!(
        boundary(&mut s).is_none(),
        "inside the cap, nothing comes in"
    );
    // The cap is measured from the arrival, which is stamped before `queued_at`.
    clock_past(queued_at, cap);
    crate::room::wake::push_chat(
        "s-r187-cap",
        9,
        Reach::Passing,
        "#9 line after the job".into(),
    );

    let got = boundary(&mut s).expect("past the cap, the batch is released");
    let text = &got.text;
    let heading = text.find("[meanwhile]").expect("the heading");
    let job = text.find("`j7`").expect("the job");
    let room = text.find("#9 line after the job").expect("the room's line");
    assert!(heading < job && job < room, "not in arrival order: {text}");
    assert_eq!(crate::room::wake::waiting("s-r187-cap"), 0);
}

/// The room's lines are not held by the boundary: one that arrives with no result to say is said at
/// the next poll of a running turn, which is what keeps a long turn hearing its room.
#[test]
fn a_room_line_alone_reaches_a_running_turn_without_waiting_for_a_boundary() {
    use letibot_room::chat::Reach;
    let dir = Scratch::new("r187-poll");
    let hub = Hub::new("s-r187-poll");
    let w = watchers(&hub, false);
    let d = room_deliveries(&w, &dir, Duration::from_secs(600), "s-r187-poll");
    let mut s = steering(&hub, d.clone());

    crate::room::wake::push_chat("s-r187-poll", 4, Reach::Addressed, "#4 for you".into());
    let got = s
        .try_next()
        .expect("a poll that is not a boundary still says the room");
    assert!(got.text.contains("#4 for you"), "{}", got.text);
}

/// A line nothing rang for is held until the quiet window passes, then said as one digest turn:
/// the idle pass's ring opens it, the door says every line in arrival order, and nothing rings
/// before the window is out. A passing line to an idle session never waits for ever.
#[test]
fn three_held_passing_lines_are_one_digest_turn_after_the_quiet_window() {
    use letibot_room::chat::Reach;
    use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};

    let dir = Scratch::new("r203-digest");
    let registry = Registry::new();
    let hub = registry
        .create("s-r203-digest", "", SessionWiring::default())
        .expect("the session is in the registry");
    // The create rang an Open; what this test reads is the ring the digest makes.
    assert!(matches!(registry.next_work(), Some(Work::Open(_))));
    let w = JobWatchers::watching_tasks(&hub, Some(Arc::clone(registry.bell())));
    let d = room_deliveries(&w, &dir, Duration::from_secs(600), "s-r203-digest");
    let _ = crate::room::wake::hold("s-r203-digest");

    let quiet = Duration::from_millis(120);
    for (seq, said) in [(1u64, "#1 the gate is red"), (2, "#2 a peer speaks")] {
        crate::room::wake::push_chat_in(
            "s-r203-digest",
            "project/aaaaaaaaaaaa",
            seq,
            Reach::Passing,
            said.into(),
            true,
            false,
        );
    }
    // The same message queued twice - the live push and a reconnect's replay - is one line, and
    // the third is a different message of the same shape.
    crate::room::wake::push_chat_in(
        "s-r203-digest",
        "project/aaaaaaaaaaaa",
        2,
        Reach::Passing,
        "#2 a peer speaks".into(),
        true,
        false,
    );
    crate::room::wake::push_chat_in(
        "s-r203-digest",
        "host",
        3,
        Reach::Passing,
        "#3 the host says so".into(),
        true,
        false,
    );
    assert_eq!(
        crate::room::wake::waiting("s-r203-digest"),
        3,
        "a message pushed twice is one line"
    );
    // The quiet window is measured from the last line's own stamp, which is before this one.
    let pushed_at = SystemTime::now();

    // Nothing rings before the window is out: the pen is holding, not owed.
    assert!(!crate::room::wake::due_digest(
        "s-r203-digest",
        quiet,
        SystemTime::now()
    ));
    assert!(
        matches!(
            registry.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Idle
        ),
        "a held passing line rang a turn before its window"
    );

    // The window passes: the clock says ring, once, and the ring is a turn of this session's.
    clock_past(pushed_at, quiet);
    assert!(crate::room::wake::due_digest(
        "s-r203-digest",
        quiet,
        SystemTime::now()
    ));
    assert!(
        !crate::room::wake::due_digest("s-r203-digest", quiet, SystemTime::now()),
        "one quiet window rings once however often the pass runs"
    );
    registry.bell().ring_wake("s-r203-digest");
    assert!(
        matches!(
            registry.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Work(Work::Woken(id)) if id == "s-r203-digest"
        ),
        "the digest rang nothing"
    );

    // The turn that ring opened: ONE heading, then all three in the order they arrived.
    let now = d.at_turn_start_unread();
    let text = now.text();
    assert!(
        text.starts_with("[meanwhile] 3 room messages while you were idle:"),
        "{text}"
    );
    let first = text.find("#1 the gate is red").expect("the first line");
    let second = text.find("#2 a peer speaks").expect("the second line");
    let third = text.find("#3 the host says so").expect("the third line");
    assert!(
        first < second && second < third,
        "not in arrival order: {text}"
    );
    assert_eq!(
        text.matches("[meanwhile]").count(),
        1,
        "one heading for the batch: {text}"
    );
    assert_eq!(
        text.matches("#2 a peer speaks").count(),
        1,
        "a message queued twice was said twice: {text}"
    );
    d.read(&now);
    assert_eq!(crate::room::wake::waiting("s-r203-digest"), 0, "one take");
    let _ = crate::room::wake::hold("s-r203-digest");
}

/// A note by its kind - an `fyi`, an `announce` - is never a turn of its own: it is not on the quiet
/// window's clock, so an idle session is not woken for it however long it waits. The next turn owed
/// for another reason says it under the one `[meanwhile]` heading, in arrival order.
#[test]
fn an_announcement_waits_for_the_next_turn_and_never_rings_the_digest() {
    use letibot_room::chat::Reach;
    use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};

    let dir = Scratch::new("announce-waits");
    let registry = Registry::new();
    let hub = registry
        .create("s-announce-waits", "", SessionWiring::default())
        .expect("the session is in the registry");
    // The create rang an Open; what this test reads is the ring the digest does not make.
    assert!(matches!(registry.next_work(), Some(Work::Open(_))));
    let w = JobWatchers::watching_tasks(&hub, Some(Arc::clone(registry.bell())));
    let d = room_deliveries(&w, &dir, Duration::from_secs(600), "s-announce-waits");
    let _ = crate::room::wake::hold("s-announce-waits");

    let quiet = Duration::from_millis(120);
    crate::room::wake::push_chat_in(
        "s-announce-waits",
        "host",
        1,
        Reach::Passing,
        "#1 [host] from s-peer (session) to all, announce, passing by\n> the box restarts at six"
            .into(),
        true,
        true,
    );
    let pushed_at = SystemTime::now();
    // Past the quiet window a held passing line is due a digest turn of its own. A note by its kind
    // is not: it asks nothing of its reader and waits for a turn somebody else's line starts.
    clock_past(pushed_at, quiet);
    assert!(
        !crate::room::wake::due_digest("s-announce-waits", quiet, SystemTime::now()),
        "an announcement was due a digest turn of its own"
    );
    assert!(
        matches!(
            registry.next_work_until(Some(std::time::Instant::now())),
            WorkOrIdle::Idle
        ),
        "an announcement rang the idle digest"
    );

    // The next real turn: a dm to the session. The announcement is said with it under the one
    // `[meanwhile]` heading, and it arrived first, so it is said first.
    crate::room::wake::push_chat_in(
        "s-announce-waits",
        "dm",
        2,
        Reach::Dm,
        "#2 [dm] from s-peer (session) to dm\n> who has the disk?".into(),
        false,
        false,
    );
    let now = d.at_turn_start_unread();
    let text = now.text();
    assert!(
        text.starts_with("[meanwhile] 1 room message while you were idle:"),
        "{text}"
    );
    let note = text
        .find("the box restarts at six")
        .unwrap_or_else(|| panic!("the announcement was not said at the next turn: {text}"));
    let dm = text
        .find("who has the disk?")
        .unwrap_or_else(|| panic!("the dm that rang was not said: {text}"));
    assert!(note < dm, "not in arrival order: {text}");
    assert!(!now.cheap, "a dm with the note made a cheap turn");
    d.read(&now);
    assert_eq!(
        crate::room::wake::waiting("s-announce-waits"),
        0,
        "one take"
    );
}

/// A session with a store of its own, opened the way a daemon's child is: a `Hub` the registry
/// knows, and a session id nothing else in this file uses (the room's pen is one per process).
fn harness_on(dir: &Scratch, sid: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = sid.into();
    cfg.vocab_gguf = None;
    cfg.store = Some(dir.0.join("sessions.db"));
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(sid);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    Harness::open_with_registry(&parts, cfg, hub, None, None, registry).expect("the session opens")
}

/// The take is where an ending stops being owed; the store's `delivered` follows once the turn's row
/// is persisted. MEASURED 2026-12-02: a resume fork under a wake re-armed from that store, and one
/// batch of five was said twice. Two builds with no turn between them, and a third ending that is new.
#[test]
fn a_taken_batch_is_told_before_the_row_that_stores_it() {
    let dir = Scratch::new("r79-taken");
    let sid = "s-r79-taken";
    let h = harness_on(&dir, sid);
    ended_in_the_store(&h, &dir.0.join("sessions.db"), sid, "j51", "first-end");
    ended_in_the_store(&h, &dir.0.join("sessions.db"), sid, "j52", "second-end");
    let w = h.job_watchers().expect("a watcher set").clone();
    w.queue_for_test(done_job(sid, "j51", "first-end"));
    w.queue_for_test(done_job(sid, "j52", "second-end"));

    let first = h.batch_riding_in().expect("the door takes them");
    assert_eq!(first.told.len(), 2, "the batch is two: {}", first.text());
    assert!(
        !w.pending() && w.held_count() == 0,
        "the take empties what it took"
    );
    // The seam: nothing is in a persisted row yet, so the store still offers both as undelivered.
    assert_eq!(
        h.rearm_owed_settlements(),
        0,
        "a door rebuilding from the store queued what this door has already taken"
    );
    let second = h.batch_riding_in().expect("a second build");
    assert!(
        second.is_empty(),
        "the same handles were taken twice: {}",
        second.text()
    );

    // And a genuine new ending is still owed: the mark above is about what was TAKEN, not a lid.
    ended_in_the_store(&h, &dir.0.join("sessions.db"), sid, "j53", "third-end");
    assert_eq!(h.rearm_owed_settlements(), 1, "a new ending is owed");
    let third = h.batch_riding_in().expect("the new ending is said");
    assert_eq!(third.told.len(), 1, "only the new one: {}", third.text());
    assert!(
        third.text().contains("j53")
            && !third.text().contains("j51")
            && !third.text().contains("j52"),
        "{}",
        third.text()
    );
}

/// The one thing the parked word changes about WHEN: the last turn ENDED over `j1`, a LATER turn is
/// running when `j1` lands, and the ending is said at that turn's next round instead of held to its
/// end. At base this fixture returns nothing at the boundary and the result waits for the turn or
/// the cap - the live record's 40 `starvation` lines (median 610 s, max 1863 s) are this shape.
#[test]
fn a_job_the_last_turn_ended_over_is_said_at_the_next_round_of_the_turn_running() {
    let dir = Scratch::new("held-child-round");
    let (hub, w, _registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    // Turn one ends with `j1` still running: the word the child's answer door gives it.
    w.turn_ended(TurnEnd::Done);
    w.ended_turn_over(&["j1".to_string()]);
    // A second turn is running by the time the job lands.
    let mut s = steering(&hub, d.clone());
    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    let got = boundary(&mut s).expect("the ending reached the running turn's next round");
    assert!(got.text.contains("`j1` exited 0"), "{}", got.text);
    let rec = dir.records();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0]["rule"], "immediate:held_child", "{rec:?}");
    assert_eq!(w.held_count(), 0, "nothing of it is left held");
}

/// The shape the report was about, pinned as the product behaves. A parked child with NO head
/// attached is rung by its own settlement (`SettlementQueue::push`, the base's own ring - green at
/// base, as the live record's 20 `idle` lines at median 0 s agree) and told the ending at once.
/// What this branch adds is the WORD: the record says `held_child`, not `idle`.
#[test]
fn a_parked_child_is_rung_by_its_own_settlement_and_told_at_once() {
    let dir = Scratch::new("held-child-wake");
    let (_hub, w, registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    // The turn ends with `j1` still running: the word `run_to_completion` gives at the answer.
    w.turn_ended(TurnEnd::Done);
    w.ended_turn_over(&["j1".to_string()]);
    // The job ends on this session's own side: queued AND rung, as a watcher's settlement is.
    w.settle_here(settled("j1", "exited 0", SystemTime::now()));
    assert!(
        woken(&registry),
        "a parked child's job ended and nothing was rung for it"
    );
    // The wake's door says it at once, and the record says the reason was the parked turn.
    let now = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    assert!(now.text().contains("`j1` exited 0"), "{}", now.text());
    let rec = dir.records();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0]["rule"], "immediate:held_child", "{rec:?}");
}

/// Several jobs the last turn ended over: ONE round boundary says them all, each with its own
/// record and the same reason, and every handle is spent by the saying - so a later result for one
/// of them is an ordinary held batch rather than a second promotion.
#[test]
fn every_job_the_last_turn_ended_over_is_said_once() {
    let dir = Scratch::new("held-child-several");
    let (hub, w, _registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    w.turn_ended(TurnEnd::Done);
    w.ended_turn_over(&["j1".into(), "j2".into(), "j3".into()]);
    let mut s = steering(&hub, d.clone());
    for j in ["j1", "j2", "j3"] {
        w.queue_for_test(settled(j, "exited 0", SystemTime::now()));
    }
    let got = boundary(&mut s).expect("all three reached the same round");
    for j in ["j1", "j2", "j3"] {
        assert!(got.text.contains(&format!("`{j}`")), "{}", got.text);
    }
    let rec = dir.records();
    assert_eq!(rec.len(), 3, "{rec:?}");
    assert!(
        rec.iter().all(|r| r["rule"] == "immediate:held_child"),
        "{rec:?}"
    );
    assert!(
        !(w.ended_over("j1") || w.ended_over("j2") || w.ended_over("j3")),
        "a handle is spent by being said"
    );
    // A second result for one of them finds nothing promoting it: the ordinary holding is back.
    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    assert!(
        boundary(&mut s).is_none(),
        "the spent handle was promoted a second time"
    );
    assert_eq!(w.held_count(), 1, "it is held, not dropped");
}

/// The guard beside it: a session whose last turn ended over NOTHING gets the ordinary holding, so
/// the parked promotion cannot leak into a working turn - the whole reason holding exists. A turn
/// that ends over nothing clears a name left from the turn before, which is what the set is for.
#[test]
fn a_session_that_did_not_end_its_turn_over_the_job_still_batches_it() {
    let dir = Scratch::new("held-child-mid");
    let (hub, w, _registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    let mut s = steering(&hub, d.clone());
    w.ended_turn_over(&["j1".to_string()]);
    w.ended_turn_over(&[]);
    assert!(
        !w.ended_over("j1"),
        "a turn ending over nothing clears the set"
    );
    w.queue_for_test(settled("j1", "exited 0", SystemTime::now()));
    assert!(
        boundary(&mut s).is_none(),
        "a routine result interrupted a working turn"
    );
    assert_eq!(w.held_count(), 1, "it is held, not dropped");
    w.turn_ended(TurnEnd::Done);
    let now = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    let batch = now.batch().expect("the held result is delivered");
    assert!(batch.contains("`j1` exited 0"), "{batch}");
    let rec = dir.records();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0]["rule"], "turn_end", "{rec:?}");
}

/// An ATTACH is not a delivery, and this is the twin of
/// [`a_parked_child_is_rung_by_its_own_settlement_and_told_at_once`] with a head attached: the same
/// one wake, the same one notice, the same rule word. The door appends `HeadAttached` and hands a
/// snapshot; it rings no wake, drains no queue, and so has nothing to change about when a parked
/// child's ending is said. (A head that ENTERS a child and gets a turn is a prompt, not a delivery.)
#[test]
fn an_attach_rings_no_wake_and_delivers_nothing_for_a_parked_child() {
    let dir = Scratch::new("held-child-attach");
    let (hub, w, registry) = rung_watchers();
    let d = deliveries(&w, Vec::new(), &dir, Duration::from_secs(600));
    w.turn_ended(TurnEnd::Done);
    w.ended_turn_over(&["j1".to_string()]);
    // A head attaches while the child is parked: an event on the record, not a wake or a delivery.
    let _head = hub.attach(
        "tui",
        "test",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    assert!(!woken(&registry), "the ATTACH door rang no wake");
    assert!(
        dir.records().is_empty(),
        "the ATTACH door delivered nothing"
    );
    assert_eq!(w.held_count(), 0, "and it took nothing from the queue");
    // The job ends: still one wake, still the parked child's own rule, head or no head.
    w.settle_here(settled("j1", "exited 0", SystemTime::now()));
    assert!(woken(&registry), "the job's ending rang the parked child");
    let now = d.between_turns(|_| false, crate::delivery::Rule::TurnEnd);
    assert!(now.text().contains("`j1` exited 0"), "{}", now.text());
    let rec = dir.records();
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0]["rule"], "immediate:held_child", "{rec:?}");
}
