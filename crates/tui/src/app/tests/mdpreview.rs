//! A markdown file a call read: the card the conversation draws for it, the click that opens it
//! whole, and the payload that stays exactly what it was.
//!
//! The document here is the row's own payload - `read`'s numbered lines - and never a file on disk:
//! the feature adds no read of the disk, so a test that wrote one would measure something else.

use super::*;

/// A payload as `read` writes it: `   123| the line`, one per line of the document.
fn numbered(body: &str) -> String {
    body.lines()
        .enumerate()
        .map(|(i, l)| format!("{:>6}| {l}\n", i + 1))
        .collect()
}

/// An app whose one `read` of `name` answered `body`, with the assistant row that made the call -
/// which is where the row's display target comes from.
fn read_row(name: &str, body: &str) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: format!("{{\"path\": \"{name}\"}}"),
            }],
            truncated: false,
        },
    );
    shell_row(
        &mut a,
        3,
        "s.1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: numbered(body),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a
}

/// The card's header row, found by its glyph: the payload lines below it carry the file's own `#`,
/// so a row is the header only if it is the glyph's.
fn card_header(screen: &[String]) -> Option<usize> {
    screen
        .iter()
        .position(|l| l.contains(crate::ui::transcript::markdown_card::GLYPH))
}

/// The conversation's rows this frame, for a comparison that does not include the status row's own
/// clock.
fn conversation_rows(a: &mut App) -> Vec<String> {
    let screen = a.screen(100, 40);
    let rect = a
        .hits
        .iter()
        .find(|h| h.target == crate::app::Target::Conversation)
        .map(|h| h.rect)
        .expect("the conversation is drawn");
    screen[rect.y..rect.y + rect.h].to_vec()
}

/// A markdown file's card: the header names the file and its line count, the excerpt is rendered by
/// the markdown engine an assistant reply is drawn with, and the payload under it is still the text.
#[test]
fn a_read_of_a_markdown_file_draws_its_first_lines_over_a_payload_that_keeps_the_text() {
    let mut a = read_row(
        "notes.md",
        "# The title\n\nProse with **weight**.\n\n- one\n- two\n",
    );
    let screen = a.screen(100, 40);
    let joined = screen.join("\n");
    let at = card_header(&screen).unwrap_or_else(|| panic!("no card on the screen:\n{joined}"));
    let header = &screen[at];
    assert!(
        header.contains("notes.md"),
        "the header names the file: {header:?}"
    );
    assert!(header.contains("6 lines"), "and its line count: {header:?}");
    // Rendered, not quoted: the excerpt's rows carry no line-number gutter (the payload's do), the
    // bold run is drawn as its own text, and the list wears the renderer's bullets.
    assert!(
        screen.iter().skip(at).any(|l| l.trim() == "# The title"),
        "the heading is drawn without the payload's gutter:\n{joined}"
    );
    assert!(
        screen
            .iter()
            .skip(at)
            .any(|l| l.contains("Prose with weight.")),
        "the prose is drawn without its marks:\n{joined}"
    );
    assert!(
        screen
            .iter()
            .skip(at)
            .any(|l| l.contains("one") && !l.contains('|')),
        "the list is drawn as a list:\n{joined}"
    );
    // And the payload is exactly what it was: the row's own card, with its gutter, above the card.
    assert!(
        joined.contains("| # The title"),
        "the payload's own line is still drawn:\n{joined}"
    );
}

/// A click on the card opens the document whole through rano's renderer, over the conversation, and
/// Esc gives the screen back with the row where the frame drew it.
#[test]
fn a_click_on_the_card_opens_rano_markdown_and_esc_leaves_the_row_where_it_was() {
    let mut a = read_row(
        "notes.md",
        "# The title\n\nprose with a **word**\n\nlast line\n",
    );
    let before = conversation_rows(&mut a);
    let at = card_header(&a.screen(100, 40)).expect("the card's header");
    assert_eq!(
        a.key(Key::Click {
            x: 10,
            y: at as u16
        }),
        None
    );
    match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Preview { path, lines, text }) => {
            assert_eq!(path, "notes.md");
            assert_eq!(*lines, 5);
            assert!(
                text.contains("# The title\n\nprose"),
                "the document whole: {text:?}"
            );
        }
        other => panic!("the click opened no preview: {other:?}"),
    }
    let open = a.screen(100, 40);
    let joined = open.join("\n");
    assert!(
        open.iter()
            .any(|l| l.contains('╭') && l.contains("notes.md")),
        "the popup's edge names the file:\n{joined}"
    );
    assert!(
        open.iter().any(|l| l.contains("rendered by rano")),
        "and says who rendered it:\n{joined}"
    );
    assert!(
        open.iter().any(|l| l.contains("prose with a word")),
        "the document is drawn as prose, not as its source:\n{joined}"
    );
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the preview open");
    assert_eq!(conversation_rows(&mut a), before, "the row moved");
}

/// A payload that is not a preview is nobody's: no card, and a click on it opens no preview.
#[test]
fn a_click_on_a_plain_text_payload_opens_nothing() {
    let mut a = read_row("notes.txt", "first line\nsecond line\n");
    let screen = a.screen(100, 40);
    let joined = screen.join("\n");
    assert!(
        card_header(&screen).is_none(),
        "a text file drew a document card:\n{joined}"
    );
    let top = a
        .hits
        .iter()
        .find(|h| h.target == crate::app::Target::Conversation)
        .map(|h| h.rect.y)
        .expect("the conversation is drawn");
    for y in top..top + 8 {
        a.key(Key::Click { x: 10, y: y as u16 });
        assert!(
            a.diff_popup.is_none(),
            "a click on row {y} opened something: {:?}",
            a.diff_popup.as_ref().map(|p| &p.body)
        );
    }
}

/// A read cut inside a fenced block is a finished payload, not a reply still arriving: the card
/// draws the lines it has and closes the fence instead of saying it is still writing.
#[test]
fn a_read_payload_cut_inside_a_fence_draws_its_fenced_lines_and_no_still_writing() {
    let mut body = String::from("# Skill\n\nintro\n\n```bash\n");
    for i in 1..=20 {
        body.push_str(&format!("echo {i}\n"));
    }
    body.push_str("```\n");
    let mut a = read_row("SKILL.md", &body);
    let screen = a.screen(100, 40);
    let joined = screen.join("\n");
    let at = card_header(&screen).unwrap_or_else(|| panic!("no card on the screen:\n{joined}"));
    let card = screen[at..].join("\n");
    assert!(
        card.contains("│ echo 1"),
        "the fence's own lines are drawn:\n{card}"
    );
    assert!(
        !card.contains("still writing"),
        "a finished read was drawn as still arriving:\n{card}"
    );
}

/// A row that carries no markdown renders exactly the rows it rendered before there was a card: the
/// golden strings below are the base's own, and the point of the test is that they did not move.
#[test]
fn a_read_of_a_text_file_renders_the_rows_it_did_before() {
    let item = TranscriptItem::ToolResult {
        call_id: "c1".into(),
        name: "read".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: numbered("first line\nsecond line\n"),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    let rows = item_rows(false, item);
    assert_eq!(
        rows,
        vec![
            "  ▾ Read (c1) · ok · 2 lines".to_string(),
            "         1| first line".to_string(),
            "         2| second line".to_string(),
        ],
        "a non-preview row's rendering moved"
    );
}
