//! Quiet waits are COUNTED, not listed.
//!
//! A seat with a plan whose rows mostly wait used to read its whole waiting list, with the
//! full steering sentence per row, at EVERY check — the multi-KB notice the operator's rule of
//! 2026-12-31 names. The rows that need the model (a broken edge, an ending that has not
//! reached it, a child that has gone quiet, a cycle of row-to-row waits) are still named in
//! full; a wait that ends by itself becomes one count line that says the same facts at one
//! line.

use super::*;

fn on_operator(content: &str, question: &str) -> TodoItem {
    TodoItem {
        needs: vec![TodoNeed::Operator {
            question: question.into(),
            options: vec![],
        }],
        ..item(content, TodoStatus::Pending)
    }
}

fn on_job(content: &str, handle: &str) -> TodoItem {
    TodoItem {
        needs: vec![TodoNeed::Job {
            handle: handle.into(),
        }],
        ..item(content, TodoStatus::Pending)
    }
}

/// A free row, and five quiet waits behind it. The free head is asked about; the waits are
/// ONE count line — the question text, the child id and the handles are not repeated, because
/// nothing in them is the model's to act on while the wait holds.
#[test]
fn quiet_waits_are_one_count_line_and_not_a_full_list() {
    const NOW: u64 = 1_700_000_000_000;
    let plan = vec![
        item("write the notes", TodoStatus::Pending),
        on_operator("pick the box", "which box first?"),
        waiting_on_a_child("merge the review", "s-1-sub-2"),
        on_job("ship it", "j9"),
        TodoItem {
            needs: vec![TodoNeed::Monitor {
                name: "nightly".into(),
            }],
            ..item("see the nightly", TodoStatus::Pending)
        },
        TodoItem {
            needs: vec![TodoNeed::External {
                what: "the store on the other box".into(),
                since_ms: Some(NOW - 10 * 60 * 1000),
            }],
            ..item("read the store", TodoStatus::Pending)
        },
    ];
    let parked = ChildSessions::none().running("s-1-sub-2", child(45 * 60, Some(40 * 60), false));
    let jobs = RunningJobs::none()
        .running("j9")
        .watching("nightly")
        .at(NOW);
    let msg = nag_with(&plan, &parked, &jobs).expect("the free row is asked about");
    assert!(msg.contains("  - write the notes"), "{msg}");
    assert!(
        msg.contains(
            "5 rows wait: 1 waiting on the operator, 1 waiting on a child that is still \
             running, 1 waiting on a job that is still running, 1 waiting on a monitor still \
             watching, 1 outside letibot."
        ),
        "{msg}"
    );
    // The rows themselves are not repeated while their waits hold.
    assert!(!msg.contains("which box first?"), "{msg}");
    assert!(!msg.contains("s-1-sub-2"), "{msg}");
    assert!(!msg.contains("`j9`"), "{msg}");
    assert!(!msg.contains("nightly"), "{msg}");
    assert!(!msg.contains("the store on the other box"), "{msg}");
    assert!(!msg.contains("task_message"), "{msg}");
    assert!(!msg.contains("Keep going"), "{msg}");
}

/// The rows the model can act on are still said in full: an edge that names nothing, an
/// ending that has not reached it, a child running long and quiet. Nothing is left over to
/// count once those are named.
#[test]
fn a_broken_edge_an_ended_wait_and_a_stalled_child_are_named_in_full() {
    let plan = vec![
        item("write the notes", TodoStatus::Pending),
        needs("tidy up", TodoStatus::Pending, &["no such row"]),
        on_job("land it", "j123"),
        waiting_on_a_child("merge the review", "s-1-sub-2"),
    ];
    let stalled = ChildSessions::none().running("s-1-sub-2", child(45 * 60, Some(40 * 60), true));
    let jobs = RunningJobs::none().digesting("j123", Duration::from_secs(540));
    let msg = nag_with(&plan, &stalled, &jobs).expect("the free row is asked about");
    assert!(
        msg.contains("`tidy up` waits on `no such row` (no such row on this board)"),
        "{msg}"
    );
    assert!(msg.contains("`j123`, which has ended"), "{msg}");
    assert!(
        msg.contains("the child `s-1-sub-2`, running 45 minutes"),
        "{msg}"
    );
    assert!(msg.contains("check whether it is stuck"), "{msg}");
    // Every blocked row here needs the model: there is nothing left to count.
    assert!(!msg.contains("rows wait:"), "{msg}");
}

/// Row-to-row waits that close a cycle never end by themselves, and re-wording or dropping
/// an edge is the model's act — so the cycle's rows are named even when the rest is counted.
#[test]
fn a_cycle_of_row_waits_is_named_even_when_the_rest_is_counted() {
    let plan = vec![
        needs("deploy", TodoStatus::Pending, &["run the tests"]),
        needs("run the tests", TodoStatus::Pending, &["deploy"]),
        on_operator("pick the box", "which box first?"),
        item("write the notes", TodoStatus::Pending),
    ];
    let msg = nag_for(&plan).expect("one row can start");
    assert!(
        msg.contains("`deploy` waits on `run the tests` (still open)"),
        "{msg}"
    );
    assert!(
        msg.contains("`run the tests` waits on `deploy` (still open)"),
        "{msg}"
    );
    assert!(
        msg.contains("1 row waits: 1 waiting on the operator."),
        "{msg}"
    );
    assert!(!msg.contains("which box first?"), "{msg}");
}

/// The nothing-can-start card keeps the same split: the repairable row is named, the quiet
/// waits are counted, and the card still says plainly that the plan is one to fix.
#[test]
fn a_plan_nothing_can_start_counts_the_quiet_waits_and_names_the_repairable() {
    let plan = vec![
        needs("tidy up", TodoStatus::Pending, &["no such row"]),
        on_operator("pick the box", "which box first?"),
        waiting_on_a_child("merge the review", "s-1-sub-2"),
    ];
    let parked = ChildSessions::none().running("s-1-sub-2", child(45 * 60, Some(40 * 60), false));
    let msg = nag_with(&plan, &parked, &no_jobs()).expect("nothing can start is a finding");
    assert!(
        msg.starts_with("[todo check] this turn is finished and NOTHING can start"),
        "{msg}"
    );
    assert!(
        msg.contains("`tidy up` waits on `no such row` (no such row on this board)"),
        "{msg}"
    );
    assert!(
        msg.contains(
            "2 rows wait: 1 waiting on the operator, 1 waiting on a child that is \
                      still running."
        ),
        "{msg}"
    );
    assert!(!msg.contains("which box first?"), "{msg}");
    assert!(!msg.contains("s-1-sub-2"), "{msg}");
    assert!(msg.contains("A plan where nothing can start"), "{msg}");
}
