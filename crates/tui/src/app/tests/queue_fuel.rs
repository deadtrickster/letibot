//! The queue pane's layer against the feed a busy repository really hands it. The operator's pane
//! stopped drawing and said it had *run out of fuel/time (5 ms of its 50000000 fuel budget)*. His
//! queue, read-only from the store on 2026-11-30, is the fixture: 269 finished reviews and 159
//! finished landings under six live ones. The layer spent its whole budget parsing a feed that was a
//! megabyte - almost all of it finished rows it was not going to draw - and the pane printed the
//! budget in place of what the engine said.

use super::*;
use crate::app::queue_pane::HOOK;
use letibot_sessionlog::event::{
    MergeGateOutcome, QueueMerge, QueueMove, QueueReview, QueueSnapshot, TargetHealthView,
};

/// rano gives one call this much fuel (`rano::plugin::HOOK_FUEL`), and no wall clock at all.
const BUDGET: u64 = 50_000_000;

/// What the layer may spend on the operator's queue and still leave a pane a key can move: three
/// fifths of its budget. The rest is the margin for a guest rebuilt against another SDK and for a day
/// with more live work than his.
const CEILING: u64 = BUDGET * 3 / 5;

/// The finished rows his queue holds: 269 reviews and 159 landings.
const FINISHED: usize = 428;

/// The cut the feed puts on a row's prose when nobody is reading that row - the words, and the
/// number of characters, are the head's promise to the layer and both are pinned here.
const CUT: &str = "(cut at 200 characters)";

/// Prose of about `bytes`, different per `seed` - a brief, an evidence or a gate's output.
fn prose(seed: usize, bytes: usize) -> String {
    const WORDS: [&str; 12] = [
        "the", "reviewer", "read", "the", "branch", "and", "its", "gate", "ran", "green", "on",
        "main",
    ];
    let mut out = String::new();
    let mut n = seed as u64;
    while out.len() < bytes {
        n = n
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let w = WORDS[((n >> 33) % WORDS.len() as u64) as usize];
        if out.len() % 72 < 8 && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(w);
        out.push(' ');
    }
    out
}

/// One finished review as the store holds them: a brief of some kilobytes, evidence under it.
fn done_review(i: usize, state: &str, brief: usize, evidence: usize) -> QueueReview {
    let mut r = queue_review_row(&format!("r-{i:03}"), state);
    r.brief = prose(i, brief);
    r.evidence = prose(i + 7, evidence);
    r.created_ms = 1_000 + i as u64 * 10_000;
    r.state_ms = 2_000 + i as u64 * 10_000;
    r
}

/// One finished landing as the store holds them: `steps` gate steps of `step` bytes each.
fn done_merge(i: usize, state: &str, steps: usize, step: usize) -> QueueMerge {
    let mut m = queue_merge_row(&format!("m-{i:03}"), state);
    m.gate_steps = (0..steps)
        .map(|s| {
            gate_step(
                &format!("sh scripts/step-{s}.sh"),
                MergeGateOutcome::Passed,
                &prose(i * 13 + s, step),
                1_234,
            )
        })
        .collect();
    m.created_ms = 1_000 + i as u64 * 10_000;
    m.state_ms = 2_000 + i as u64 * 10_000;
    m
}

/// The operator's queue on 2026-11-30, by count and by the size of its long fields: 6 reviews
/// still waiting, 269 finished (191 withdrawn, 75 approved, 3 rejected), 159 finished landings (84
/// moved, 38 withdrawn, 37 landed with a seven-step gate), 30 targets, the last 60 moves.
fn the_operators_queue() -> QueueSnapshot {
    let mut reviews: Vec<QueueReview> = (0..6)
        .map(|i| {
            let mut r = queue_review_row(&format!("live-{i}"), "waiting");
            r.evidence = prose(i, 2_000);
            r
        })
        .collect();
    let mut done: Vec<QueueReview> = Vec::new();
    done.extend((0..191).map(|i| done_review(i, "withdrawn", 4_400, 3_300)));
    done.extend((191..266).map(|i| done_review(i, "approved", 4_400, 3_300)));
    done.extend((266..269).map(|i| done_review(i, "rejected", 4_400, 7_800)));
    reviews.extend(done);

    let mut merges: Vec<QueueMerge> = Vec::new();
    merges.extend((0..84).map(|i| done_merge(i, "moved", 1, 200)));
    merges.extend((84..122).map(|i| done_merge(i, "withdrawn", 1, 200)));
    merges.extend((122..159).map(|i| done_merge(i, "landed", 7, 2_100)));

    let targets: Vec<TargetHealthView> = (0..30)
        .map(|i| {
            let (state, steps, step) = match i {
                0..=16 => ("blocked", 1, 120),
                17..=25 => ("green", 3, 1_500),
                26..=28 => ("gating", 1, 30),
                _ => ("red", 2, 2_100),
            };
            TargetHealthView {
                repository: "/home/dead/Projects/letibot/letibot".into(),
                target: format!("main-{i}"),
                sha: "0123456789abcdef".into(),
                state: state.into(),
                checked_ms: 60_000,
                evidence: prose(i, 120),
                gate_steps: (0..steps)
                    .map(|s| {
                        gate_step(
                            &format!("cargo build {s}"),
                            MergeGateOutcome::Passed,
                            &prose(i * 3 + s, step),
                            2_000,
                        )
                    })
                    .collect(),
                running_gate: None,
            }
        })
        .collect();

    let recent: Vec<QueueMove> = (0..60)
        .map(|i| QueueMove {
            queue: "review".into(),
            entry_id: format!("r-{i:03}"),
            repository: "/home/dead/Projects/letibot/letibot".into(),
            from: Some("reviewing".into()),
            to: "approved".into(),
            at_ms: 60_000 - i as u64 * 1_000,
            by: "lab/4242/1".into(),
            why: format!("the reviewer's verdict, {i}"),
        })
        .collect();

    let mut q = queues(reviews, merges);
    q.targets = targets;
    q.recent = recent;
    q
}

/// A head holding `snapshot`, the queue pane open, and the production host behind it: the binary's
/// own layers through the real engine, as the operator's head has them.
fn a_head_with(snapshot: QueueSnapshot) -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = 62_500;
    a.apply(queue_frame(snapshot));
    a.queues_got_ms = 62_500;
    a.command("queue");
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::build(
        "s1",
        &std::env::temp_dir(),
    ));
    a
}

/// What the queue's layer burned on its last call.
fn burned(a: &App) -> u64 {
    a.sessions_host
        .borrow()
        .as_ref()
        .and_then(|h| h.burned("b-queue"))
        .expect("the queue layer answered something")
}

/// His line, and what the pane must do instead: draw. The history is folded, as it is when the pane
/// opens, so none of the 428 finished rows is on the frame - and before 2026-11-30 the feed carried
/// about 970 KB of them (MEASURED: 1 046 122 bytes, the whole budget spent, `trapped: error while
/// executing at wasm backtrace:` in fourteen frames of the JSON parser), which is why the pane said
/// it had run out in five milliseconds. It had. His thirty targets are thirty lines of chrome before
/// the first row, so the pane is read at a height that leaves room for both.
#[test]
fn the_operators_queue_draws_inside_its_fuel_ceiling() {
    let mut a = a_head_with(the_operators_queue());
    let feed = serde_json::to_string(&a.queue_feed())
        .expect("the feed is JSON")
        .len();
    assert!(
        feed < 200_000,
        "the feed is {feed} bytes; the layer's whole budget parses about 320 KB of this shape: {feed}"
    );
    let screen = a.screen(120, 120).join("\n");
    let spent = burned(&a);
    eprintln!("queue layer, history folded: feed {feed} bytes, fuel {spent}");
    assert!(
        screen.contains("agent/live-0"),
        "the live row is drawn, not a sentence about fuel:\n{screen}"
    );
    assert!(
        !screen.contains("did not draw the pane"),
        "nothing failed, so nothing is said:\n{screen}"
    );
    assert!(
        screen.contains(&format!("finished: {FINISHED} rows")),
        "and the fold still says how many left the queues:\n{screen}"
    );
    assert!(
        spent < CEILING,
        "the layer spent {spent} of its {BUDGET} on this queue; {CEILING} is the ceiling"
    );
}

/// The history unfolded is the feed at its largest: every finished row the budget carries is drawn,
/// each with its detail - about 117 000 fuel a row, on top of about 149 a byte of feed parsed (both
/// MEASURED on this queue). Still inside the ceiling, and honest about how many it was given. The
/// fold row comes after the rows it counts, so the pane is read tall enough to reach it.
#[test]
fn the_unfolded_history_of_the_operators_queue_draws_inside_the_same_ceiling() {
    let mut a = a_head_with(the_operators_queue());
    a.queue_folds.insert("finished".to_string(), true);
    let screen = a.screen(120, 170).join("\n");
    let spent = burned(&a);
    eprintln!(
        "queue layer, history open: feed {} bytes, fuel {spent}",
        serde_json::to_string(&a.queue_feed()).unwrap().len()
    );
    assert!(
        screen.contains(&format!("finished: {FINISHED} rows (the last ")),
        "the fold is open and says how many rows it was given:\n{screen}"
    );
    assert!(
        !screen.contains("did not draw the pane"),
        "nothing failed, so nothing is said:\n{screen}"
    );
    assert!(
        spent < CEILING,
        "the layer spent {spent} of its {BUDGET} with the history open; {CEILING} is the ceiling"
    );
}

/// Whole prose is owed to one row: the entry the person is reading, whose detail is the only one
/// the host ever shows - and it is carried wherever it sits in the history, beyond the newest rows the
/// finished budget takes. Every other row - live or finished - carries the head of its prose, which is
/// all the layer draws under it (its first line), and that is the cut that keeps a busy queue inside
/// the layer's budget.
#[test]
fn only_the_entry_being_read_travels_whole() {
    let mut a = a_head_with(the_operators_queue());
    a.queue_open = Some("r-000".to_string());
    let feed = a.queue_feed();
    let row = |id: &str| {
        feed["reviews"]
            .as_array()
            .expect("the reviews")
            .iter()
            .find(|r| r["id"] == id)
            .cloned()
            .unwrap_or_else(|| {
                panic!(
                    "the feed carries {id}: it carries {}",
                    feed["reviews"].as_array().map(Vec::len).unwrap_or(0)
                )
            })
    };
    let open = row("r-000");
    // A finished row the budget DID carry - the newest are the ones it takes - and a live one.
    let other = feed["reviews"]
        .as_array()
        .expect("the reviews")
        .iter()
        .find(|r| {
            r["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("r-") && id != "r-000")
        })
        .cloned()
        .expect("the finished budget carries the newest finished rows");
    let live = row("live-0");
    let brief = |r: &serde_json::Value| r["brief"].as_str().expect("a brief").to_string();
    assert!(
        brief(&open).chars().count() >= 4_400,
        "the entry being read carries its brief whole: {}",
        brief(&open).chars().count()
    );
    assert!(
        brief(&other).contains(CUT),
        "a finished row nobody is reading carries a head of its brief: {}",
        brief(&other).chars().count()
    );
    assert!(
        live["evidence"]
            .as_str()
            .expect("the evidence")
            .contains(CUT),
        "and so does a live one: {}",
        live["evidence"]
            .as_str()
            .expect("the evidence")
            .chars()
            .count()
    );
    assert!(
        live["id"] == "live-0" && live["live"] == true,
        "the row is still itself, and still live: {live}"
    );
}

/// A queue too big for the guest's arena - three thousand reviews in it right now - is refused by the
/// guest's own allocator before anything runs. That is a failure with the engine's words on it, not a
/// spent budget, and the pane says exactly what happened: nothing may call this *ran out of fuel*.
#[test]
fn a_queue_too_big_for_the_arena_is_said_in_the_engines_words_and_not_as_fuel() {
    let reviews: Vec<QueueReview> = (0..3_000)
        .map(|i| {
            let mut r = queue_review_row(&format!("live-{i}"), "waiting");
            r.evidence = prose(i, 2_000);
            r
        })
        .collect();
    let mut a = a_head_with(queues(reviews, Vec::new()));
    let screen = a.screen(120, 30).join("\n");
    assert!(
        screen.contains("could not draw it (`rano_alloc`"),
        "the pane's one row leads with the engine's words:\n{screen}"
    );
    let owed = a
        .sessions_host
        .borrow()
        .as_ref()
        .and_then(|h| h.why(HOOK))
        .expect("the pane owes the reason");
    assert!(
        owed.contains(
            "could not draw it (`rano_alloc` answered a negative offset), so it was not drawn"
        ),
        "the whole sentence is the engine's: {owed}"
    );
    assert!(
        !owed.contains("fuel budget"),
        "nothing ran out of fuel, so nothing says it did: {owed}"
    );
    assert_eq!(
        burned(&a),
        0,
        "a call that never ran the guest burned nothing"
    );
}
