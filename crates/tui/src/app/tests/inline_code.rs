//! A backtick in a card, picker or pane's text is its MARK, not its text: the span between a pair
//! is drawn as code and the ticks are gone (audit MEDIUM: a reader saw the ticks).

use super::*;

/// The `/status` pane's own sentences carry inline code (`/verbosity`, `/notes restore`): drawn as
/// code, and no tick of its own left in the frame.
#[test]
fn a_panes_text_draws_its_inline_code_and_drops_the_backticks() {
    let mut a = app();
    a.session_id = "s1".into();
    a.cfg.width = 100;
    a.cfg.color = true;
    let _ = a.open_surface(Surface::Stats);
    let frame = a.screen(100, 40);
    let text = frame.join("\n");
    assert!(
        !text.contains('`'),
        "the stats pane still draws a backtick:\n{text}"
    );
    assert!(
        text.contains("\x1b[2;36m/verbosity") || text.contains("\x1b[36m/verbosity"),
        "`/verbosity` is drawn as plain words, not code:\n{text}"
    );
}

/// The daemon's own warning comes with backticks in it, and `/notes` draws that sentence too: the
/// text passes the same door as any other, so the reader sees code and not punctuation.
#[test]
fn a_warnings_sentence_draws_its_inline_code_and_drops_the_backticks() {
    let mut a = app();
    a.session_id = "s1".into();
    a.cfg.width = 100;
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Warning {
            code: "gh_token_absent".into(),
            detail: "this seat carries no `GITHUB_TOKEN`: run `gh auth login`".into(),
            compaction: None,
        },
    )));
    let listed = a.notes_lines().join("\n");
    assert!(
        !listed.contains('`'),
        "the notes list still draws a backtick:\n{listed}"
    );
    assert!(
        listed.contains("GITHUB_TOKEN") && listed.contains("gh auth login"),
        "the warning's words are read as text, ticks or no ticks:\n{listed}"
    );
}
