//! The `priority <word>` mark says only what `auto` would not have claimed, in a dim role.

use super::*;

/// The mark the status row draws for a pinned priority, if any: its words and its role.
fn priority_mark(a: &App) -> Option<(String, rano::style::Role)> {
    a.transients()
        .into_iter()
        .find(|(text, _, _)| text.starts_with("priority "))
        .map(|(text, role, _)| (text, role))
}

#[test]
fn the_priority_mark_is_drawn_only_where_it_differs_from_the_auto_claim() {
    // A focused terminal is what `auto` reads as interactive, so pinning the same says nothing.
    let mut a = app();
    a.priority_word = Some("interactive".into());
    a.focused = Some(true);
    assert_eq!(priority_mark(&a), None);

    // A terminal that has not yet reported focus counts as looking, as the daemon reads it.
    a.focused = None;
    assert_eq!(priority_mark(&a), None, "unknown focus is still a look");

    // The operator asking for the batch queue while somebody is looking is a move, and it is dim.
    a.priority_word = Some("background".into());
    a.focused = Some(true);
    assert_eq!(
        priority_mark(&a),
        Some(("priority background".to_string(), rano::style::Role::Faint))
    );

    // Unfocused, `auto` claims the batch queue already: a background pin says nothing.
    a.focused = Some(false);
    assert_eq!(priority_mark(&a), None);

    // And the front queue asked for while nobody is looking is the other move.
    a.priority_word = Some("interactive".into());
    assert_eq!(
        priority_mark(&a),
        Some(("priority interactive".to_string(), rano::style::Role::Faint))
    );

    // Mode 2033 says the surface is covered while it still holds the keyboard: that is the batch
    // queue too, so a background pin says nothing and the interactive pin is the move. This is
    // the case `?1004` cannot see, and the reason the mark reads the combined answer.
    a.priority_word = Some("background".into());
    a.focused = Some(true);
    a.terminal_visible = Some(false);
    assert_eq!(priority_mark(&a), None, "a covered window is batch already");
    a.priority_word = Some("interactive".into());
    assert_eq!(
        priority_mark(&a),
        Some(("priority interactive".to_string(), rano::style::Role::Faint)),
        "the terminal said its surface is off screen; the auto rule reads that as batch"
    );

    // A surface the terminal says is on screen does not outvote a focus-out: still batch.
    a.priority_word = Some("background".into());
    a.terminal_visible = Some(true);
    a.focused = Some(false);
    assert_eq!(
        priority_mark(&a),
        None,
        "on screen without the keyboard is not a look"
    );

    // `auto` itself is never a mark, whatever the focus says.
    a.priority_word = None;
    assert_eq!(priority_mark(&a), None);
    a.priority_word = Some("auto".into());
    assert_eq!(priority_mark(&a), None, "a word the rule has no claim for");
}
