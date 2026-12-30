//! Every pane says its keys ONCE: the hint bar under the frame is the one hint line a pane has, so
//! a pane neither draws a second copy in its own words nor a title that names the same keys again
//! (audit MEDIUM: a pane said its keys twice, in two vocabularies).

use super::*;

/// The words a pane must not say its keys in, each a second copy of the bar's. A frame that carries
/// one of them says the same keys twice.
const OLD_WORDS: &[&str] = &[
    "esc closes this",
    "arrows move",
    "↑↓ moves (or click a row)",
    "esc goes back to the list",
    "enter switches to it",
    "esc leaves it alone",
    "enter opens its file, s hands it to the session",
];

/// The panes whose frame draws the hint bar: every surface a reader reaches by name and can open on
/// an empty session.
const PANES: &[Surface] = &[
    Surface::Todos,
    Surface::Skills,
    Surface::Standing,
    Surface::Subagents,
    Surface::Jobs,
    Surface::Monitors,
    Surface::Queue,
    Surface::Picker,
    Surface::Rooms,
    Surface::Config,
    Surface::Help,
    Surface::Stats,
    Surface::Keys,
];

/// The one row of `frame` that opens with the pane's own hint words: the bar is centred, and a
/// narrow frame cuts the rest of it, so the first letters are what names it.
fn bar_rows(frame: &[String], hint: &str) -> Vec<String> {
    let lead: String = hint.trim().chars().take(14).collect();
    frame
        .iter()
        .filter(|r| r.contains(&lead))
        .map(|r| r.trim().to_string())
        .collect()
}

#[test]
fn a_panes_keys_are_drawn_once_and_in_the_hint_bars_words() {
    for s in PANES {
        let mut a = app();
        a.session_id = "s1".into();
        a.cfg.width = 100;
        let _ = a.open_surface(*s);
        let frame = a.screen(100, 28);
        let hint = a.surface_hint(*s);
        assert!(!hint.is_empty(), "{s:?}: the pane has no hint words");
        let bars = bar_rows(&frame, &hint);
        assert_eq!(
            bars.len(),
            1,
            "{s:?}: the bar is ONE row, and the pane says its keys {bars:?}"
        );
        let lead: String = hint.trim().chars().take(14).collect();
        for row in &frame {
            let row = row.trim();
            if row.contains(&lead) {
                continue;
            }
            for old in OLD_WORDS {
                assert!(
                    !row.contains(old),
                    "{s:?}: a second copy of the bar's keys, in other words: {row:?}"
                );
            }
        }
    }
}

/// A pane's title is a title: the keys are the bar's to name, so the count the title exists for
/// stands alone.
#[test]
fn the_skills_title_counts_without_naming_the_keys() {
    let mut a = app();
    a.session_id = "s1".into();
    a.cfg.width = 100;
    let _ = a.open_surface(Surface::Skills);
    let frame = a.screen(100, 28).join("\n");
    assert!(
        frame.contains("skills — 0 this box can hand you"),
        "the title's count is gone:\n{frame}"
    );
    assert!(
        !frame.contains("enter opens its file"),
        "the title names the pane's keys:\n{frame}"
    );
}
