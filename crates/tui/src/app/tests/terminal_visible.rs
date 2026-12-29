//! The head's word about whether the person is looking at this window, which the daemon turns
//! into priority. Two terminal reports say it and they disagree by design: `?1004` focus says
//! which window has the keyboard, mode 2033 says whether the surface is on screen at all
//! (Ghostty's is occlusion — a covered or minimised window says so while holding the keyboard).
//! The rule is the conjunction: hidden if either has said its negative, and a terminal that
//! never speaks 2033 keeps the focus rule it always had. The drawn `priority ` mark reads the
//! same answer (`priority_mark.rs`).
//!
//! These drive `Key::Visibility` directly; the bytes that make it are
//! `focus_reports_and_the_background_reply_are_keys_not_text` in `keys/input.rs`, and the mode is
//! switched on by rano (`Features::visibility`, `tests/visibility_2033.rs` there).

use super::*;

/// A window that has the keyboard but is behind another one: batch. This is the case focus
/// alone cannot see, and the reason the mode is asked for.
#[test]
fn a_covered_window_is_hidden_while_it_holds_the_keyboard() {
    let mut a = app();
    assert_eq!(
        a.key(Key::FocusIn),
        Some(Action::HeadVisibility { visible: true })
    );
    assert_eq!(
        a.key(Key::Visibility { visible: false }),
        Some(Action::HeadVisibility { visible: false }),
        "the terminal says its surface is not on screen; the keyboard does not outvote that"
    );
    assert!(!a.head_visible());
}

/// The other order, and the other half of the conjunction: `potentially_visible` is not
/// `focused`. A window that is on screen but does not have the keyboard is still falling
/// towards batch on the daemon's grace, and a report that arrived after the focus-out must not
/// pull it back up.
#[test]
fn a_visible_surface_does_not_undo_a_focus_out() {
    let mut a = app();
    assert_eq!(
        a.key(Key::FocusIn),
        Some(Action::HeadVisibility { visible: true })
    );
    assert_eq!(
        a.key(Key::FocusOut),
        Some(Action::HeadVisibility { visible: false })
    );
    assert_eq!(
        a.key(Key::Visibility { visible: true }),
        Some(Action::HeadVisibility { visible: false }),
        "a surface that is on screen without the keyboard is not the person attending this head"
    );
    assert!(!a.head_visible());
    // Both positive again, in the order a tab switch arrives them.
    assert_eq!(
        a.key(Key::FocusIn),
        Some(Action::HeadVisibility { visible: true }),
        "coming back to a window the terminal never hid is visible again"
    );
    assert!(a.head_visible());
}

/// No 2033 report ever arrives — wezterm, tmux, a pipe, a replay — and the rule is exactly the
/// one it was before the mode existed.
#[test]
fn with_no_visibility_report_focus_is_the_rule_it_was() {
    let mut a = app();
    assert!(
        a.head_visible(),
        "no report of any kind is attended: a notification goes to somebody known to be away"
    );
    assert_eq!(
        a.key(Key::FocusOut),
        Some(Action::HeadVisibility { visible: false })
    );
    assert!(!a.head_visible());
    assert_eq!(
        a.key(Key::FocusIn),
        Some(Action::HeadVisibility { visible: true })
    );
    assert!(a.head_visible());
}

/// A `potentially_visible` that arrives with focus unknown says nothing about the keyboard, so
/// it hides nothing — and focus going out afterwards is still the fact that decides.
#[test]
fn a_visible_report_with_no_focus_report_yet_leaves_focus_to_decide() {
    let mut a = app();
    assert_eq!(
        a.key(Key::Visibility { visible: true }),
        Some(Action::HeadVisibility { visible: true })
    );
    assert!(a.head_visible());
    assert_eq!(
        a.key(Key::FocusOut),
        Some(Action::HeadVisibility { visible: false })
    );
    assert!(!a.head_visible());
}
