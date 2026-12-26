//! The key hint row fits its width by whole items, in rank order, and points at the rest.

use super::*;
use crate::ui::hint_bar::{MORE_KEYS, fit_items};

#[test]
fn the_conversation_bar_drops_whole_keys_and_ends_with_the_help() {
    let a = app();
    let all = a.conversation_hint();
    let items: Vec<&str> = all.split(" · ").collect();
    let mut shots = Vec::new();
    for w in [80, 120, 200] {
        let bar = a.hint_bar(w);
        let bar = bar.trim();
        assert!(!bar.contains('…'), "{w}: {bar}");
        assert!(crate::ui::render::visible_width(bar) <= w, "{w}: {bar}");
        let said: Vec<&str> = bar.split(" · ").collect();
        if said.len() < items.len() + usize::from(said.last() == Some(&MORE_KEYS)) {
            assert_eq!(said.last(), Some(&MORE_KEYS), "{w}: {bar}");
        }
        // Every key drawn is a whole item of the ranked list, in its order.
        let shown: Vec<&str> = said.iter().copied().filter(|s| *s != MORE_KEYS).collect();
        assert_eq!(shown, items[..shown.len()].to_vec(), "{w}: {bar}");
        shots.push(format!("{w}: {bar}"));
    }
    let shot = shots.join("\n");
    assert_eq!(golden("hint-fit.txt", shot.clone()), shot);
}

#[test]
fn fitting_never_cuts_inside_an_item() {
    let tail = "ctrl-s sessions · ctrl-f find · ctrl-n clears notes";
    assert_eq!(fit_items(tail, 100, Some(MORE_KEYS)), tail);
    assert_eq!(
        fit_items(tail, 45, Some(MORE_KEYS)),
        "ctrl-s sessions · ctrl-f find · f1 all keys"
    );
    assert_eq!(fit_items(tail, 31, None), "ctrl-s sessions · ctrl-f find");
    assert_eq!(fit_items(tail, 12, Some(MORE_KEYS)), "f1 all keys");
}

#[test]
fn a_pane_that_binds_its_key_card_keeps_it_last() {
    let tail =
        "↑↓ moves · enter opens · ? keys · tab switches the queue · o the reviewer's session";
    assert_eq!(fit_items(tail, 40, None), "↑↓ moves · enter opens · ? keys");
    assert_eq!(fit_items(tail, 30, None), "↑↓ moves · ? keys");
}
