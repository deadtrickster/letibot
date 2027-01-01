//! The nag: which open row the check asks about, and when it says nothing.

use super::*;

use std::time::Instant;

/// The trigger is pending work and nothing else: a message that fires at every turn's end teaches
/// the model to clear its todos to make it stop, which is worse than no check at all.
#[test]
fn a_plan_with_nothing_open_has_nothing_to_say() {
    assert!(nag_for(&[]).is_none(), "no plan at all");
    assert!(
        nag_for(&[
            item("one", TodoStatus::Completed),
            item("two", TodoStatus::Completed),
        ])
        .is_none(),
        "a finished plan is not a finding, it is the answer"
    );
}

/// The named row is sticky: a row added elsewhere on the plan must not move the question, or
/// `open_priority`'s head would take the check to whatever was added last.
#[test]
fn the_check_keeps_asking_about_the_row_it_named() {
    let plan = vec![
        item("first", TodoStatus::Pending),
        item("second", TodoStatus::Pending),
    ];
    let (text, named) = unfinished_plan_for(&plan, &plan, None, &ChildSessions::none(), &no_jobs())
        .expect("open work");
    assert_eq!(named, "first", "the queue's head is named first");
    assert!(text.contains("first"), "{text}");

    // A row arrives AHEAD of it, which is the ordinary case: the operator's half of the
    // board is theirs to rewrite, and the model rewrites its own list at any time.
    let grown = vec![
        item("something else", TodoStatus::Pending),
        item("first", TodoStatus::Pending),
        item("second", TodoStatus::Pending),
    ];
    let (text, named) = unfinished_plan_for(
        &grown,
        &grown,
        Some(&named),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(
        named, "first",
        "the row already named is the row asked about"
    );
    assert!(
        first_bullet(&text) == Some("first — yours"),
        "the question did not wander: {text}"
    );
    // No count - it was in the text the idle clock compares, and a row moving elsewhere
    // on the plan made the same question a new notice.
    assert!(!text.contains("more open"), "{text}");
}

/// The choice moves on when the named row leaves the queue - done, or set aside by the
/// operator - and then the head of the queue is the new choice. That is the difference between
/// a sticky choice and a sticky QUESTION: the row is held only while it is still askable.
#[test]
fn the_choice_moves_on_when_the_named_row_leaves_the_queue() {
    let plan = vec![
        item("first", TodoStatus::Pending),
        item("second", TodoStatus::Pending),
    ];
    let (_, named) = unfinished_plan_for(&plan, &plan, None, &ChildSessions::none(), &no_jobs())
        .expect("open work");
    assert_eq!(named, "first");

    let first_done = vec![
        item("first", TodoStatus::Completed),
        item("second", TodoStatus::Pending),
    ];
    let (text, named) = unfinished_plan_for(
        &first_done,
        &first_done,
        Some("first"),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(named, "second", "the answered row is not a choice any more");
    assert!(text.contains("second"), "{text}");

    // A postponed row is dropped by the caller's filter, so this function is handed a plan the
    // last choice is simply not in and the head is the new choice.
    let after_a_postponement = vec![item("second", TodoStatus::Pending)];
    let (_, named) = unfinished_plan_for(
        &after_a_postponement,
        &after_a_postponement,
        Some("first"),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(named, "second");

    // And with nothing askable left there is no sentence at all.
    assert!(
        unfinished_plan_for(
            &[item("first", TodoStatus::Completed)],
            &[item("first", TodoStatus::Completed)],
            Some("first"),
            &ChildSessions::none(),
            &no_jobs(),
        )
        .is_none(),
        "a finished plan is silence, whatever the last check named"
    );
}

/// A row in progress is said to be in progress and nothing more: an argument gets answered instead
/// of the row, and an identical notice on a repeat is what the idle clock's backoff counts.
#[test]
fn a_row_marked_in_progress_is_asked_about_as_its_own_claim() {
    let plan = vec![item("the migration", TodoStatus::InProgress)];
    let (fresh, _) = unfinished_plan_for(&plan, &plan, None, &ChildSessions::none(), &no_jobs())
        .expect("open work");
    assert!(
        fresh.contains("  - the migration — yours (in progress)\n"),
        "a row already in progress at the first check: {fresh}"
    );
    let (sticky, _) = unfinished_plan_for(
        &plan,
        &plan,
        Some("the migration"),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(
        fresh, sticky,
        "a repeat is the same notice, not a restatement"
    );

    let pending = vec![item("the migration", TodoStatus::Pending)];
    let (first, _) =
        unfinished_plan_for(&pending, &pending, None, &ChildSessions::none(), &no_jobs())
            .expect("open work");
    let (repeat, _) = unfinished_plan_for(
        &pending,
        &pending,
        Some("the migration"),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert!(
        !repeat.contains("asked about this one already"),
        "the repeat does not ask to be answered as a repeat: {repeat}"
    );
    assert_eq!(first, repeat);
}

/// `in_progress` before `pending` whatever each row's position, and list order kept WITHIN a band:
/// the sort must be stable, or the operator's pending row could leapfrog the model's.
#[test]
fn the_open_work_is_queued_in_progress_first_then_not_done() {
    let todos = vec![
        item("model pending A", TodoStatus::Pending),
        item("model done", TodoStatus::Completed),
        item("model in progress", TodoStatus::InProgress),
        item("operator pending", TodoStatus::Pending),
        item("operator in progress", TodoStatus::InProgress),
    ];
    let queued: Vec<&str> = open_priority(&todos)
        .iter()
        .map(|t| t.content.as_str())
        .collect();
    assert_eq!(
        queued,
        vec![
            "model in progress",
            "operator in progress",
            "model pending A",
            "operator pending",
        ],
        "in_progress band first, then pending, list order kept inside each"
    );
    assert!(
        !queued.contains(&"model done"),
        "**a completed item is not in the queue at all**: {queued:?}"
    );
    // and the head of that queue is what the message names
    let msg = nag_for(&todos).expect("four open items is a finding");
    assert!(msg.contains("model in progress"), "{msg}");
    assert!(!msg.contains("more open"), "no count (R93.B1): {msg}");
}

/// Every serve takes the next one, which is what *one-by-one* means: deal with the head and
/// the queue's head moves on. This is the whole interaction the operator is describing, walked
/// one step at a time rather than asserted as a formula.
#[test]
fn serving_the_queue_one_by_one_walks_the_work() {
    let mut todos = vec![
        item("first", TodoStatus::Pending),
        item("second", TodoStatus::Pending),
        item("third", TodoStatus::Pending),
    ];
    for expected in ["first", "second", "third"] {
        let msg = nag_for(&todos).expect("open work");
        assert!(
            msg.contains(expected),
            "the queue serves {expected} next: {msg}"
        );
        // the model deals with it - the only way the queue advances, and the reason a model that
        // ignores the check is not nagged about the same row for ever
        let at = todos.iter().position(|t| t.content == expected).unwrap();
        todos[at].status = TodoStatus::Completed;
    }
    assert!(
        nag_for(&todos).is_none(),
        "and when the work runs out, the check is silent"
    );
}

/// One item, not a list: a list invites a model to do a little of each, which is the failure this
/// check exists to prevent. The row named is the one it marked in progress.
#[test]
fn an_open_plan_names_one_item_and_what_to_do_about_it() {
    let msg = nag_for(&[
        item("write it up", TodoStatus::Completed),
        item("wire the check", TodoStatus::InProgress),
        item("test it", TodoStatus::Pending),
    ])
    .expect("one in progress and one pending is work left open");
    // the item it was WORKING ON first, not the first open row in the list
    assert_eq!(
        first_bullet(&msg),
        Some("wire the check — yours (in progress)"),
        "the in-progress item is named first, AND whose it is: {msg}"
    );
    // and the other free row after it: nothing holds it, so it can run beside the first
    assert!(msg.contains("\n  - test it — yours"), "{msg}");
    assert!(
        !msg.contains("write it up"),
        "a completed item is not part of what is open: {msg}"
    );
    // No count, and the advice is one line - do it, or mark it done (the phrase the
    // head's fold matches).
    assert!(!msg.contains("more open"), "{msg}");
    assert!(msg.contains("Do it"), "{msg}");
    assert!(msg.contains("mark it done with `todo_write`"), "{msg}");
    assert!(msg.starts_with("[todo check]"), "the house prefix: {msg}");
}

/// With nothing started, it names the first open row first - the model has told the board nothing,
/// so the list's own order is the only thing to go on - and every other free row after it.
#[test]
fn with_nothing_in_progress_it_names_the_first_open_row() {
    let msg = nag_for(&[
        item("the first", TodoStatus::Pending),
        item("the second", TodoStatus::Pending),
        item("the third", TodoStatus::Pending),
    ])
    .expect("three open items is a finding");
    assert_eq!(first_bullet(&msg), Some("the first — yours"), "{msg}");
    assert!(msg.contains("\n  - the second — yours"), "{msg}");
    assert!(msg.contains("\n  - the third — yours"), "{msg}");
    assert!(
        !msg.contains("in progress"),
        "and it does not claim to know why this one: {msg}"
    );
}

/// A long plan names `FREE_HEADS_NAMED` free rows and counts the rest, so a wide board stays a
/// check rather than a listing.
#[test]
fn a_long_plan_names_the_cap_and_counts_the_rest() {
    let todos: Vec<TodoItem> = (0..10)
        .map(|i| item(&format!("item {i}"), TodoStatus::Pending))
        .collect();
    let msg = nag_for(&todos).expect("ten open items is a finding");
    assert_eq!(first_bullet(&msg), Some("item 0 — yours"), "{msg}");
    assert!(
        msg.contains("\n  - item 7 — yours"),
        "the cap is named: {msg}"
    );
    assert!(!msg.contains("item 8"), "past the cap is counted: {msg}");
    assert!(msg.contains("(2 more can start, not listed)"), "{msg}");
    assert!(
        !msg.contains("more open"),
        "no count of open rows (R93.B1): {msg}"
    );
}

/// A list written and finished inside the turn says nothing, which is what taking a
/// SNAPSHOT at the boundary buys: the check asks the state of the plan at the moment the
/// turn stopped, not what the model did with it on the way.
#[test]
fn a_plan_written_and_completed_says_nothing() {
    let board = TodoBoard::new(vec![]);
    board.upsert_model(&[("do the thing".into(), TodoStatus::InProgress, Vec::new())]);
    board.upsert_model(&[("do the thing".into(), TodoStatus::Completed, Vec::new())]);
    assert!(
        nag_for(&board.snapshot()).is_none(),
        "the plan as it STANDS is what is asked about"
    );
}

/// A row the OPERATOR wrote, `item`'s shape with the author changed.
fn theirs(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        by: TodoBy::Operator,
        ..item(content, status)
    }
}

/// The operator's row is named first wherever it sits on the board, ahead of the model's
/// in-progress row and ahead of the model's sticky choice.
#[test]
fn the_operators_row_added_last_is_named_ahead_of_the_models() {
    let mut plan = vec![
        item("model in progress", TodoStatus::InProgress),
        item("model pending", TodoStatus::Pending),
    ];
    let (_, named) = unfinished_plan_for(&plan, &plan, None, &ChildSessions::none(), &no_jobs())
        .expect("open work");
    assert_eq!(named, "model in progress");

    plan.push(theirs("make tier 1 green", TodoStatus::Pending));
    let (text, named) = unfinished_plan_for(
        &plan,
        &plan,
        Some(&named),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(
        named, "make tier 1 green",
        "the operator's row outranks the model's sticky choice: {text}"
    );
    assert!(text.contains("the operator's"), "{text}");
}

/// The first check after an add says who added it, and the next one names it plainly - still
/// first. A blocked operator row is not named at all: its wait is counted on the waiting line.
#[test]
fn the_first_check_after_an_operator_add_says_the_operator_added_it() {
    let plan = vec![
        item("model pending", TodoStatus::Pending),
        theirs("make tier 1 green", TodoStatus::Pending),
    ];
    let (first, named) = unfinished_plan_for(
        &plan,
        &plan,
        Some("model pending"),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert!(
        first.starts_with(
            "[todo check] The operator added the first, and none of these is done:\n  - make tier 1 green"
        ),
        "{first}"
    );
    // The rest of the notice keeps its shape: the bullet the head's fold reads, and the advice.
    assert!(
        first.contains("\n  - make tier 1 green — the operator's\n"),
        "{first}"
    );
    assert!(first.contains("`operator` field"), "{first}");

    let (later, named) = unfinished_plan_for(
        &plan,
        &plan,
        Some(&named),
        &ChildSessions::none(),
        &no_jobs(),
    )
    .expect("open work");
    assert_eq!(named, "make tier 1 green", "still first");
    assert!(!later.contains("the operator added"), "told once: {later}");
    assert!(
        later.starts_with("[todo check] Not done, and none of these waits on another:"),
        "{later}"
    );

    // Blocked: the model's row is named, and the operator's wait is counted beside it.
    let blocked = vec![
        item("model pending", TodoStatus::Pending),
        TodoItem {
            needs: vec![TodoNeed::Row {
                content: "model pending".into(),
            }],
            ..theirs("make tier 1 green", TodoStatus::Pending)
        },
    ];
    let (text, named) =
        unfinished_plan_for(&blocked, &blocked, None, &ChildSessions::none(), &no_jobs())
            .expect("open work");
    assert_eq!(
        named, "model pending",
        "a blocked row is not the next one: {text}"
    );
    assert!(!text.contains("the operator added"), "{text}");
    assert!(
        text.contains("1 row waits: 1 waiting on another row of this board."),
        "the operator's blocked row is counted, not named: {text}"
    );
}

/// A seat's once-per-change key is its PLAN; a session's is its sentence. The two clocks are one
/// type, so both halves are stated here: a package starting and ending twenty jobs rewrites what a
/// seat's notice names and moves nothing it is about.
#[test]
fn a_seat_is_asked_again_for_its_plan_moving_and_not_for_the_jobs_running_beside_it() {
    use std::time::Instant;
    let window = Duration::from_millis(200);
    let t0 = Instant::now();
    let plan = vec![item("ship the pane", TodoStatus::InProgress)];
    let none = ChildSessions::none();
    let job = |n: usize| {
        let handle = format!("j{}", 8073 + n);
        RunningJobs::none()
            .about(handle.clone(), "cargo build -p letibot-tui")
            .running(handle)
    };

    // A session: its own job appearing is a new sentence, so it is asked again at the base window.
    let mut session = TodoNagClock::with_window(window);
    session.rearm_from(&plan, t0, &none, &no_jobs());
    assert!(session.due_now(t0 + window), "the first check is due");
    session.said(nag_for(&plan), t0 + window);
    session.rearm_from(&plan, t0 + window, &none, &job(0));
    assert_eq!(
        session.due_at(),
        Some(t0 + window + window),
        "a session's sentence changed, so its window starts again"
    );

    // A seat: the same twenty jobs, the same row, and the plan is the only key there is.
    let mut seat = TodoNagClock::with_window(window).keyed_by_plan();
    seat.rearm_from(&plan, t0, &none, &no_jobs());
    assert!(seat.due_now(t0 + window), "the first check is due");
    seat.said_plan(&plan, nag_for(&plan), t0 + window);
    let ladder = t0 + window + window * 2;
    for n in 0..20 {
        let now = t0 + window + Duration::from_millis(1 + n as u64);
        seat.rearm_from(&plan, now, &none, &job(n));
        assert_eq!(
            seat.due_at(),
            Some(ladder),
            "job {n} armed nothing: an unchanged plan is said once, on the ladder"
        );
        assert!(!seat.due_now(now), "job {n} was a second check of one plan");
    }
    // And the ladder is not silence for ever: the plan is asked about again at its own interval.
    assert!(
        seat.due_now(ladder),
        "the repeat is on the clock, not on a job"
    );
}

/// The other half of the seat's once-per-plan rule, at the clock: a pass landing inside the
/// ladder's step - which is what the re-ask instant of an `external` wait is - finds the SAME plan
/// the seat has read. Measured live on 12-31: nine whole prompts in nine minutes over fourteen rows
/// that had not moved, because every doubling window of every outside wait on the board armed one.
/// Holding such a notice is only half of it: a pass that delivers nothing must not be RECORDED, or
/// the ladder doubles from the pass instead of from the last delivery, and a board that re-asks every
/// few minutes keeps the seat's standing reminder just out of reach.
#[test]
fn a_seat_pass_inside_the_ladder_finds_a_read_plan_and_does_not_spend_the_step() {
    use std::time::Instant;
    let window = Duration::from_secs(60);
    let t0 = Instant::now();
    let none = ChildSessions::none();
    let plan = vec![item("ship the pane", TodoStatus::InProgress)];
    let mut seat = TodoNagClock::with_window(window).keyed_by_plan();
    seat.rearm_from(&plan, t0, &none, &no_jobs());
    assert!(seat.due_now(t0 + window), "the first check is due");
    assert!(
        !seat.said_this_plan_already(&plan, t0 + window),
        "the first saying of a plan is not one the seat has read"
    );
    seat.said_plan(&plan, nag_for(&plan), t0 + window);
    // A re-ask instant half a step into the ladder: the plan has not moved, the seat has read it.
    assert!(
        seat.said_this_plan_already(&plan, t0 + window + window / 2),
        "an unchanged plan inside the ladder's step was delivered again"
    );
    // The ladder comes round at its step, and the seat is reminded of the same plan.
    assert!(
        !seat.said_this_plan_already(&plan, t0 + window * 3),
        "the ladder came round: an unchanged plan is said again on the clock"
    );
    seat.said_plan(&plan, nag_for(&plan), t0 + window * 3);
    // And the next step is measured from THAT delivery, not from the held pass at +1.5w: had the
    // pass been recorded, this instant would still be inside a step doubled from it.
    assert!(
        seat.said_this_plan_already(&plan, t0 + window * 4),
        "a step from the delivery is not yet the seat's turn"
    );
    assert!(
        !seat.said_this_plan_already(&plan, t0 + window * 7),
        "the ladder doubled from the pass that said nothing, not from the delivery"
    );
    // And a plan that MOVED is news inside a step: this is a once-per-change rule, not a mute.
    let grown = vec![
        item("ship the pane", TodoStatus::InProgress),
        item("and the thing after it", TodoStatus::Pending),
    ];
    assert!(
        !seat.said_this_plan_already(&grown, t0 + window * 8),
        "a plan that moved is news the seat has not read"
    );
}

/// A child's wait belongs to the row that names it: the check never offers a row another row's
/// package's turn.
#[test]
fn the_offer_names_the_rows_own_child_and_never_another_rows_package() {
    let mine = "s-1794160942473352900";
    let theirs = "s-1794160923261830176";
    let board = vec![
        TodoItem {
            needs: vec![TodoNeed::Child {
                id: theirs.to_string(),
            }],
            ..item("R161 package the excerpts", TodoStatus::InProgress)
        },
        TodoItem {
            needs: vec![TodoNeed::Child {
                id: mine.to_string(),
            }],
            ..item("R162 package the nags", TodoStatus::InProgress)
        },
    ];
    // The first package is working, so the check is silent about its row and only the second's is
    // left.
    let children = ChildSessions::none().running(theirs, child(60, Some(1), true));
    let jobs = RunningJobs::none()
        .running("j85811")
        .of_package("j85811", theirs)
        .about("j85811", "cargo test the R162 package the nags");
    let askable = the_plan_as_checked(&board, &children, &jobs);
    assert_eq!(askable.len(), 1, "one row is the check's to ask about");
    let text = unfinished_plan(&askable, &board, &children, &jobs).expect("that row is not done");

    assert!(text.contains("R162 package the nags"), "{text}");
    assert!(
        !text.contains(theirs),
        "the offer steered the row at another row's child: {text}"
    );
    assert!(
        !text.contains("attach the wait instead of answering"),
        "nothing this row may wait on is running: {text}"
    );

    // And the offer itself is not gone: a package no row claims is still one this board may
    // attach, because the row says nothing about a child of its own.
    let free = ChildSessions::none().running("s-free", child(60, Some(1), true));
    let jobs = RunningJobs::none()
        .running("j9")
        .of_package("j9", "s-free")
        .about("j9", "cargo test the R162 package the nags");
    let text = unfinished_plan(&askable, &board, &free, &jobs).expect("the row is not done");
    assert!(
        text.contains("\"child\": \"s-free\""),
        "a package nobody waits on is offered as a turn: {text}"
    );
}

/// A chain of rows that bottoms out in a working child is not a plan to fix. "NOTHING can start"
/// fired every few minutes over plans whose only root was a package that was visibly working,
/// because the row the chain went through was silent and so was never counted.
#[test]
fn a_chain_that_bottoms_out_in_a_working_child_says_nothing_can_start_nothing() {
    let board = vec![
        needs(
            "write the answer up",
            TodoStatus::Pending,
            &["collect the child's work"],
        ),
        TodoItem {
            needs: vec![TodoNeed::Child {
                id: "s-pkg".to_string(),
            }],
            ..item("collect the child's work", TodoStatus::InProgress)
        },
    ];
    let children = ChildSessions::none().running("s-pkg", child(5 * 60, Some(5), true));
    let jobs = no_jobs();
    let askable = the_plan_as_checked(&board, &children, &jobs);
    assert_eq!(
        askable.len(),
        1,
        "the row whose child is working is silent: {askable:?}"
    );
    assert_eq!(
        unfinished_plan(&askable, &board, &children, &jobs),
        None,
        "the chain ends in a child with room to breathe, so there is nothing to unblock"
    );

    // A child that has gone quiet past its room to breathe is the stuck case, and it is said.
    let stuck = ChildSessions::none().running("s-pkg", child(45 * 60, Some(45 * 60), true));
    let askable = the_plan_as_checked(&board, &stuck, &jobs);
    let said = unfinished_plan(&askable, &board, &stuck, &jobs).expect("a plan to fix, said");
    assert!(said.contains("s-pkg"), "{said}");
}

/// The reported failure. A board whose every open row waits on something that cannot be moved
/// here read as "NOTHING can start … a plan where nothing can start is a plan to fix" the moment one
/// of those waits passed its two-hour silence: a lapsed `external` wait stopped counting as a wait, so
/// a mixed board (one row on a person, one outside) fell past the parked path into the sentence that
/// tells the model to fix a plan that has nothing wrong with it.
#[test]
fn an_all_waiting_board_is_never_called_a_plan_to_fix() {
    const WAITED: u64 = 1_700_000_000_000;
    let waited_on = TodoItem {
        needs: vec![TodoNeed::External {
            what: "the etcd release".into(),
            since_ms: Some(WAITED),
        }],
        ..item("ship the release", TodoStatus::InProgress)
    };
    let on_a_person = TodoItem {
        needs: vec![TodoNeed::Operator {
            question: "which box first?".into(),
            options: vec![],
        }],
        ..item("pick the box", TodoStatus::Pending)
    };
    let board = vec![waited_on, on_a_person];
    let none = ChildSessions::none();

    // Three hours on: past the first quiet window, which is the exact moment the old code stopped
    // counting the wait as a wait.
    let jobs = RunningJobs::none().at(WAITED + 3 * 60 * 60 * 1000);
    let text = nag_with(&board, &none, &jobs).expect("the lapsed wait is asked about");
    assert!(
        !text.contains("is a plan to fix"),
        "a plan of nothing but waits is not called a plan to fix: {text}"
    );
    assert!(
        !text.contains("NOTHING can start"),
        "and not the sentence that says so: {text}"
    );
    assert!(
        text.contains("ship the release"),
        "the row is named: {text}"
    );
    assert!(
        text.contains("the etcd release"),
        "and what it waits on: {text}"
    );
    assert!(
        text.contains("over 2 hours"),
        "the window it crossed, so the words do not change every pass: {text}"
    );

    // Nothing crossed yet: the same board is simply silent, and no wake is owed to it.
    let quiet = RunningJobs::none().at(WAITED + 60 * 1000);
    assert_eq!(
        nag_with(&board, &none, &quiet),
        None,
        "a board waiting inside its window has nothing to say"
    );
}

/// The cadence: an `external` wait is asked about ONCE at two hours and then once per doubling
/// window (2 h, 6 h, 14 h), not every pass. The clock is armed for the re-ask instant; the ladder is
/// not in it, because a notice whose text carries an age reads as news every minute and re-arms the
/// ladder at its shortest step forever.
#[test]
fn an_external_wait_past_its_window_wakes_once_and_then_at_the_doubled_instant() {
    const WAITED: u64 = 1_700_000_000_000;
    let board = vec![TodoItem {
        needs: vec![TodoNeed::External {
            what: "upstream CI".into(),
            since_ms: Some(WAITED),
        }],
        ..item("land the patch", TodoStatus::InProgress)
    }];
    let none = ChildSessions::none();
    // Just past the first window: it has been asked about once.
    let just_after = RunningJobs::none().at(WAITED + 2 * 60 * 60 * 1000 + 1);
    let now = Instant::now();

    let mut clock = TodoNagClock::with_window(Duration::from_secs(60));
    clock.rearm(&board, now, &none, &just_after);
    let due = clock.due_at().expect("armed for the next window");
    let ahead = due.saturating_duration_since(now);
    assert!(
        ahead > Duration::from_secs(4 * 60 * 60 - 120)
            && ahead < Duration::from_secs(4 * 60 * 60 + 120),
        "the next re-ask is the end of the DOUBLED window, four hours off, not the 60-second ladder: \
         {ahead:?}"
    );

    // The passes in between say nothing, and do not spend the deadline.
    assert!(
        !clock.due_now(now + Duration::from_secs(60)),
        "a minute of passes is silent"
    );
    assert!(
        !clock.due_now(now + Duration::from_secs(60 * 60)),
        "an hour of passes is silent"
    );
    assert!(
        !clock.due_now(now + Duration::from_secs(3 * 60 * 60)),
        "three hours of passes are silent"
    );
    // The instant arrives, once.
    assert!(
        clock.due_now(now + Duration::from_secs(4 * 60 * 60) + Duration::from_secs(5)),
        "the doubled window's end wakes it"
    );
}

/// Waits written as prose `needs` entries that name no row (`job j11962`, an outside rsync) leave
/// a board with nothing ready. That is a wait the check cannot see end, not a plan to fix.
#[test]
fn a_wait_naming_no_row_is_a_wait_and_not_a_plan_to_fix() {
    let on_a_job = TodoItem {
        needs: vec![TodoNeed::Row {
            content: "job j11962".into(),
        }],
        ..item(
            "Redo the lab2x1 reference at gen 16384",
            TodoStatus::Pending,
        )
    };
    let on_a_copy = TodoItem {
        needs: vec![TodoNeed::Row {
            content: "external rsync lab2x1 -> ~/models/darwin-q4kxl".into(),
        }],
        ..item(
            "Compute --n-cpu-moe once the model lands",
            TodoStatus::Pending,
        )
    };
    let board = vec![on_a_job, on_a_copy];
    let text = nag_for(&board).expect("the waits that name nothing are asked about");
    assert!(!text.contains("is a plan to fix"), "{text}");
    assert!(!text.contains("NOTHING can start"), "{text}");
    assert!(text.contains("job j11962"), "the wait is named: {text}");
    assert!(
        text.contains("no such row on this board"),
        "and said as what it is: {text}"
    );
    assert!(
        text.contains("wait_on"),
        "with the act that ends it: {text}"
    );

    // And paced: once a window, not once a pass. The old clock fell back on the 60-second ladder
    // because the plan was not recognised as all-waits at all.
    let now = Instant::now();
    let mut clock = TodoNagClock::with_window(Duration::from_secs(60));
    clock.rearm(&board, now, &ChildSessions::none(), &RunningJobs::none());
    assert_eq!(
        clock.due_at(),
        Some(now + Duration::from_secs(2 * 60 * 60)),
        "a wait with no stamp is re-asked once a window, not on the ladder"
    );
    assert!(
        !clock.due_now(now + Duration::from_secs(90)),
        "the passes in between are silent"
    );
}

/// Which checks say something the model can ACT on. The two that name no act - PARKED on the
/// operator's answer, and the WAITING re-ask of a wait that reports its own ending - are said for
/// the record and open no turn; a free head and "nothing can start" both name a move on the board,
/// and their turn runs. The one predicate both doors read is pinned here, where the sentences are.
#[test]
fn only_the_parked_line_and_the_re_ask_name_no_act() {
    let none = ChildSessions::none();
    let jobs = no_jobs();

    // A plan parked on a question the operator has not answered.
    let parked = vec![TodoItem {
        needs: vec![TodoNeed::Operator {
            question: "which branch?".into(),
            options: Vec::new(),
        }],
        ..item("land the branch", TodoStatus::Pending)
    }];
    let said = unfinished_plan(&parked, &parked, &none, &jobs).expect("parked, said once");
    assert!(said.starts_with(PARKED_SAID), "{said}");
    assert!(
        check_names_no_act(&said),
        "the answer is the person's and it wakes the session itself"
    );

    // An all-waiting plan past an `external` wait's window: the re-ask.
    let t0 = 1_700_000_000_000_u64;
    let waiting = vec![TodoItem {
        needs: vec![TodoNeed::External {
            what: "the fork's CI".into(),
            since_ms: Some(t0),
        }],
        ..item("ship it once CI is green", TodoStatus::InProgress)
    }];
    let past = RunningJobs::none().at(t0 + 3 * 3_600_000);
    let said = unfinished_plan(&waiting, &waiting, &none, &past).expect("the wait is re-asked");
    assert!(said.starts_with(WAITING_SAID), "{said}");
    assert!(
        check_names_no_act(&said),
        "the re-ask asks whether something outside ended; it names no row to do"
    );

    // A free head names a row: the turn runs.
    let free = vec![item("land the branch", TodoStatus::Pending)];
    let said = unfinished_plan(&free, &free, &none, &jobs).expect("one free head");
    assert!(
        !check_names_no_act(&said),
        "a row is named to start: {said}"
    );

    // And the "nothing can start" sentence names the act of unblocking it: the turn runs.
    let blocked = vec![
        needs(
            "write the answer up",
            TodoStatus::Pending,
            &["collect the child's work"],
        ),
        TodoItem {
            needs: vec![TodoNeed::Child {
                id: "s-pkg".to_string(),
            }],
            ..item("collect the child's work", TodoStatus::InProgress)
        },
    ];
    // A child gone quiet past its room to breathe: the plan is not all waits, so it is a plan to fix.
    let stuck = ChildSessions::none().running("s-pkg", child(45 * 60, Some(45 * 60), true));
    let said = unfinished_plan(&blocked, &blocked, &stuck, &jobs).expect("a plan to fix, said");
    assert!(
        !check_names_no_act(&said),
        "a plan to fix names what to fix: {said}"
    );

    // And the sentence for a plan whose ready set is EMPTY names the act of unblocking a row:
    // going quiet there would read as "nothing to do", the one wrong reading.
    let cycle = vec![
        needs("deploy", TodoStatus::Pending, &["run the tests"]),
        needs("run the tests", TodoStatus::Pending, &["deploy"]),
    ];
    let said = unfinished_plan(&cycle, &cycle, &none, &jobs).expect("nothing can start, said");
    assert!(
        said.contains("NOTHING can start"),
        "the premise: the head-of-line sentence: {said}"
    );
    assert!(
        !check_names_no_act(&said),
        "an empty ready set names what to unblock: {said}"
    );
}

/// The first bullet of a check: the row it names first, with whose it is.
fn first_bullet(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix("  - "))
}
