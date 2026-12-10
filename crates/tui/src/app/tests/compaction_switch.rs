//! A fold is the SESSION's and not the head's: `compacting`, its clock and its why, and a
//! compaction announced but not yet running. A child's `compacting` warning set them, and only
//! the child's own `compacted`/`reseated`/failure - or a daemon replacement - cleared them, so a
//! `Hello` that moved the head to another session carried a fold into a view that was not folding
//! (mac1 #4458: one arangodb child compacting, and `Compacting` drawn in every view, the main
//! session included).
//!
//! A session this head has not been watching answers from its OWN record, because a head hears
//! only the session it is seated in: a fold announced in the snapshot is drawn, and a fold
//! reported there is not - the last word of the family wins, which is what a bounded ring of
//! warnings can be trusted for.

use super::*;

/// The daemon's announcement, as `harness::wall` writes it: the fold's why, which the progress
/// line's click reads.
const ANNOUNCED: &str = "938065 of 999999 deepseek tokens resident, leaving less than the 32000 the \
                         next turn needs — compacting now";
/// The report that ends it.
const REPORTED: &str = "compacted: 938065 → 41000 tokens resident, kept 12 item(s) verbatim";

/// A session in a fold, as its own record has it: the announcement published and nothing since.
fn folding(id: &str) -> std::sync::Arc<Hub> {
    let hub = Hub::new(id);
    hub.publish(SessionEvent::Warning {
        code: "compacting".into(),
        detail: ANNOUNCED.into(),
        compaction: None,
    });
    hub
}

/// The two sessions a switch is between: the main one, and a child of it.
fn a_child_and_its_parent() -> Vec<SessionBrief> {
    let mut child = brief("s-child", "child", true);
    child.parent_session_id = Some("s".into());
    vec![brief("s", "main", false), child]
}

/// Whether a fold is on the screen at all - the status row's word, which is what the operator saw
/// on every view.
fn drawn_folding(a: &mut App) -> bool {
    a.screen(120, 30).iter().any(|r| r.contains("Compacting"))
}

/// The child announced a fold while this head was watching it. The operator then picks the main
/// session, which is not folding anything: its view must not go on saying `Compacting`.
#[test]
fn a_childs_fold_is_not_carried_into_the_session_the_head_switches_to() {
    let child = Hub::new("s-child");
    let att = child.attach("tui", "test", Caps::default(), 0);
    let mut a = app();
    a.apply(hello(
        "s-child",
        a_child_and_its_parent(),
        Hub::new("s-child").snapshot(),
    ));
    child.publish(SessionEvent::Warning {
        code: "compacting".into(),
        detail: ANNOUNCED.into(),
        compaction: None,
    });
    child.publish(SessionEvent::Warning {
        code: "compaction_pending".into(),
        detail: "waiting on the summary turn".into(),
        compaction: None,
    });
    feed(&mut a, &child, &att.head_id);
    assert!(
        a.compacting.is_some(),
        "the premise: the child's announcement was taken as this head's state"
    );
    assert!(
        drawn_folding(&mut a),
        "the premise: the child's fold is drawn"
    );

    // The switch: the main session's own snapshot, which says nothing about a fold.
    a.apply(hello(
        "s",
        a_child_and_its_parent(),
        Hub::new("s").snapshot(),
    ));
    assert!(
        a.compacting.is_none(),
        "the child's fold followed the head into a session that is not folding: {:?}",
        a.compacting
    );
    assert_eq!(a.compacting_since, 0, "the fold's clock came along");
    assert!(
        a.compacting_why.is_none(),
        "the child's reason is now this session's: {:?}",
        a.compacting_why
    );
    assert!(
        a.compaction_pending.is_none(),
        "a compaction waiting in the child is drawn as waiting here"
    );
    assert!(
        !drawn_folding(&mut a),
        "the main session says `Compacting`:\n{}",
        a.screen(120, 30).join("\n")
    );
}

/// A head that has never watched the child still draws the child's fold, because the child's own
/// snapshot carries the announcement - and stops drawing it when that record says the fold was
/// reported, which is the half a remembered state cannot know.
#[test]
fn a_fold_is_drawn_from_the_sessions_own_snapshot() {
    let mut a = app();
    a.apply(hello(
        "s",
        a_child_and_its_parent(),
        Hub::new("s").snapshot(),
    ));
    assert!(a.compacting.is_none(), "the premise: nothing is folding");

    // Switching to the child, whose record says it is in a fold - and this head was elsewhere
    // when it started, so the snapshot is the only thing that can tell it.
    a.apply(hello(
        "s-child",
        a_child_and_its_parent(),
        folding("s-child").snapshot(),
    ));
    assert!(
        a.compacting.is_some(),
        "a session in a fold says nothing when the head arrives"
    );
    assert_eq!(
        a.compacting_why.as_deref(),
        Some(ANNOUNCED),
        "the fold's why is the child's own sentence"
    );
    assert!(
        drawn_folding(&mut a),
        "the child's fold is not drawn:\n{}",
        a.screen(120, 30).join("\n")
    );

    // And a session whose record holds the announcement AND its report is a session that
    // finished folding: the last word of the family decides, so a stale announcement cannot
    // resurrect a fold that ended while this head was in another session.
    let reported = folding("s-child");
    reported.publish(SessionEvent::Warning {
        code: "compacted".into(),
        detail: REPORTED.into(),
        compaction: None,
    });
    let mut b = app();
    b.apply(hello(
        "s",
        a_child_and_its_parent(),
        Hub::new("s").snapshot(),
    ));
    b.apply(hello(
        "s-child",
        a_child_and_its_parent(),
        reported.snapshot(),
    ));
    assert!(
        b.compacting.is_none() && b.compacting_why.is_none(),
        "a reported fold was drawn as a running one: {:?}",
        b.compacting
    );
}

/// A `Hello` for the SAME session is a re-attach, and the fold this head has been watching is
/// still its own: a reset keyed on "a Hello" would take the line down under a running fold.
#[test]
fn a_hello_for_the_same_session_keeps_its_fold() {
    let hub = Hub::new("s");
    let att = hub.attach("tui", "test", Caps::default(), 0);
    let mut a = app();
    a.apply(hello(
        "s",
        a_child_and_its_parent(),
        Hub::new("s").snapshot(),
    ));
    // The head's clock, so the fold's own start is a number this test can see move or stay.
    a.clock(4_000);
    hub.publish(SessionEvent::Warning {
        code: "compacting".into(),
        detail: ANNOUNCED.into(),
        compaction: None,
    });
    feed(&mut a, &hub, &att.head_id);
    assert!(a.compacting.is_some(), "the premise: a fold is running");
    assert_eq!(a.compacting_since, 4_000, "the premise: the fold's clock");

    // A re-attach on the same session, with a snapshot that says nothing about a fold - the
    // head that was there knows better than a bounded ring of warnings.
    a.apply(hello(
        "s",
        a_child_and_its_parent(),
        Hub::new("s").snapshot(),
    ));
    assert!(
        a.compacting.is_some(),
        "a re-attach took a running fold's line down"
    );
    assert_eq!(
        a.compacting_why.as_deref(),
        Some(ANNOUNCED),
        "the fold lost the reason it was running"
    );
    assert_eq!(a.compacting_since, 4_000, "the fold's clock restarted");
    assert!(drawn_folding(&mut a), "the fold's line went with the Hello");
}
