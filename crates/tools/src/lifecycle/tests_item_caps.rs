//! A package's own bounds, each stated as a number and nothing else: how many items it carries,
//! how long past its first one it may be handed another, and how long its silence may run before
//! the operator is told. Pure, so every one is proved with no daemon, no store and no clock.

use super::*;

const HOUR: i64 = 60 * 60 * 1000;

/// The cap is three and not four: a package is one reviewable branch, and a fourth item is a second
/// package wearing the first one's branch.
#[test]
fn a_package_takes_its_first_three_items() {
    let now = 10 * HOUR;
    assert_eq!(item_refusal(0, None, now), None);
    assert_eq!(item_refusal(0, Some(now), now), None);
    assert_eq!(item_refusal(1, Some(now - HOUR), now), None);
    assert_eq!(
        item_refusal(PACKAGE_ITEM_CAP - 1, Some(now - HOUR), now),
        None,
        "the last item it is allowed is not refused"
    );
}

#[test]
fn a_fourth_item_is_refused_and_says_the_way_out() {
    let now = 10 * HOUR;
    assert_eq!(
        item_refusal(PACKAGE_ITEM_CAP, Some(now - HOUR), now),
        Some(ItemRefusal::Full {
            carried: PACKAGE_ITEM_CAP
        })
    );
    let words = ItemRefusal::Full {
        carried: PACKAGE_ITEM_CAP,
    }
    .words();
    assert!(
        words.contains(&format!("carries {PACKAGE_ITEM_CAP} items")),
        "the refusal states the rule: {words}"
    );
    assert!(
        words.contains("package of its own"),
        "a refusal with no way out is a question asked back: {words}"
    );
}

/// The window is the other half of the rule: an hour and a half of one-item packages is not what
/// the operator asked for either, so a package whose first item is past it takes nothing more.
#[test]
fn a_package_past_its_window_refuses_the_next_item_however_few_it_has() {
    let now = 10 * HOUR;
    assert_eq!(
        item_refusal(1, Some(now - PACKAGE_ITEM_WINDOW_MS), now),
        Some(ItemRefusal::PastWindow {
            since_ms: PACKAGE_ITEM_WINDOW_MS,
        })
    );
    let words = ItemRefusal::PastWindow {
        since_ms: PACKAGE_ITEM_WINDOW_MS,
    }
    .words();
    assert!(words.contains("past its first item"), "{words}");
    assert!(
        words.contains(&human_millis(PACKAGE_ITEM_WINDOW_MS as u64)),
        "the refusal names the window it crossed: {words}"
    );
}

#[test]
fn the_last_moment_inside_the_window_is_inside_it() {
    let now = 10 * HOUR;
    assert_eq!(
        item_refusal(1, Some(now - (PACKAGE_ITEM_WINDOW_MS - 1)), now),
        None
    );
}

/// A package this door has never handed an item is not a package that has carried three: it takes
/// this one, and this one is what starts its clock.
#[test]
fn a_package_with_no_recorded_first_item_takes_the_item_and_starts_its_clock() {
    assert_eq!(item_refusal(0, None, 10 * HOUR), None);
}

/// The cap first, because it is the more specific fact: a package that is both full and old is
/// full, and telling its sender about the window invites a fifth item once the sender decides the
/// window is bogus.
#[test]
fn the_cap_is_judged_before_the_window() {
    let now = 10 * HOUR;
    assert_eq!(
        item_refusal(PACKAGE_ITEM_CAP, Some(now - 5 * HOUR), now),
        Some(ItemRefusal::Full {
            carried: PACKAGE_ITEM_CAP
        })
    );
}

// ---------------------------------------------------------------- the silence alert

/// The threshold inclusive: a package that reaches three hours of silence is told about at the
/// instant it reaches it, which is what makes the alert's own clock predictable.
#[test]
fn a_package_silent_three_hours_is_a_stall() {
    let now = 10 * HOUR;
    let stall =
        stall_of(Some(now - PACKAGE_SILENCE_ALERT_MS), None, now).expect("three hours is due");
    assert_eq!(stall.silent_ms(), PACKAGE_SILENCE_ALERT_MS);
    assert_eq!(
        stall.due_ms, now,
        "it came due at this reading's own instant"
    );
}

/// A push is the work arriving, so it resets the clock the same way a turn does: a package that
/// pushed an hour ago is not silent, whatever it last said.
#[test]
fn a_push_is_work_and_resets_the_silence_clock() {
    let now = 10 * HOUR;
    assert_eq!(stall_of(Some(now - 5 * HOUR), Some(now - HOUR), now), None);
}

#[test]
fn a_silence_shorter_than_the_threshold_says_nothing() {
    let now = 10 * HOUR;
    assert_eq!(
        stall_of(Some(now - 2 * HOUR), Some(now - 3 * HOUR), now),
        None
    );
}

/// Nothing is known about a package with no turn and no push in the records, which is not the same
/// as a package that has had neither for three hours: the first is a reading that has not happened.
#[test]
fn a_package_with_no_turn_and_no_push_has_no_clock_to_run() {
    assert_eq!(stall_of(None, None, 10 * HOUR), None);
}

/// `due_ms` is what a sender keys its one notice on, so it must not move while the silence goes on:
/// the same episode read an hour later is the same alert, and a pass that runs again in a minute
/// says nothing.
#[test]
fn the_alert_is_keyed_on_the_instant_it_came_due() {
    let last = 4 * HOUR;
    let first = stall_of(Some(last), None, last + PACKAGE_SILENCE_ALERT_MS).expect("due");
    let later = stall_of(Some(last), None, last + 4 * HOUR).expect("still silent");
    assert_eq!(first.due_ms, later.due_ms);
    assert!(
        later.silent_ms() > first.silent_ms(),
        "the silence grows while the instant it came due does not"
    );
}

/// The line says WHICH of the two has not happened: a package that pushed and went quiet is a
/// finished job nobody was told about, and a package that never pushed is a stalled one. "silent"
/// alone cannot tell the two apart, and only one of them wants a person.
#[test]
fn the_words_name_which_half_has_not_happened() {
    let now = 10 * HOUR;
    let stalled = stall_of(Some(now - 4 * HOUR), None, now).expect("four hours is due");
    let words = stalled.words();
    assert!(words.contains("silent for 4h00m"), "{words}");
    assert!(words.contains("no turn for 4h00m"), "{words}");
    assert!(
        words.contains("no push this side can read"),
        "{words}: an absent push is said as no record, never as never pushed"
    );

    let finished = stall_of(Some(now - 4 * HOUR), Some(now - 3 * HOUR), now).expect("due");
    let words = finished.words();
    assert!(words.contains("nothing pushed for 3h00m"), "{words}");
}

/// The hard bound is said to the seat that started the package an hour before it falls, so a close
/// is never the first anyone hears of it - and an owner whose instant has already gone by is answered
/// too, because the reaper left it open with something running and that is worth knowing.
#[test]
fn a_package_at_its_hard_bound_is_named_an_hour_ahead() {
    let day = PACKAGE_HARD_TTL_MS;
    let opened = 10 * day;
    let at = opened + day;
    assert_eq!(
        closing_soon(opened, Some(day), false, at - 2 * HOUR),
        None,
        "two hours off is not news yet"
    );
    assert_eq!(
        closing_soon(opened, Some(day), false, at - HOUR),
        Some(ClosingSoon {
            closes_at: at,
            in_ms: HOUR,
            ttl_ms: day
        }),
        "the lead is an hour, to the minute"
    );
    assert_eq!(
        closing_soon(opened, Some(day), false, at + HOUR),
        Some(ClosingSoon {
            closes_at: at,
            in_ms: -HOUR,
            ttl_ms: day
        }),
        "a bound spent while something ran went unsaid"
    );
}

/// What answers `None`: a standing owner, which the bound does not apply to and so has no instant
/// to warn about, and an owner with no hard TTL at all - a session, which is the operator's to end.
#[test]
fn an_owner_the_bound_does_not_apply_to_has_nothing_to_warn_about() {
    let day = PACKAGE_HARD_TTL_MS;
    let at = 10 * day + day;
    assert_eq!(closing_soon(10 * day, Some(day), true, at), None);
    assert_eq!(closing_soon(10 * day, None, false, at), None);
}
