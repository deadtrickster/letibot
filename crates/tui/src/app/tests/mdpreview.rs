//! A markdown file a call read: the card the conversation draws for it, the click that opens it
//! whole, and the payload that stays exactly what it was.
//!
//! The document in the tests is the row's own payload - `read`'s numbered lines - and never a file
//! on disk: the feature adds no read of the disk, so a test that wrote one would measure something
//! else. The ignored shot harness is the one exception: it draws a real file, the one named by
//! `LETIBOT_SHOT_DOC`.

use super::*;

/// A payload as `read` writes it: `   123| the line`, one per line of the document.
fn numbered(body: &str) -> String {
    numbered_from(1, body)
}

/// The same, for a `read` that started partway into the document.
fn numbered_from(offset: usize, body: &str) -> String {
    body.lines()
        .enumerate()
        .map(|(i, l)| format!("{:>6}| {l}\n", i + offset))
        .collect()
}

/// A document with the shape the report's README had: a heading, prose, a fenced block, prose, a
/// second fenced block, a list. Its lines, for the offsets the tests read from: 1 the title, 5 the
/// second heading, 7 to 9 the first block (its closing fence on 9), 11 `Publish:`, 13 to 15 the
/// second block, 17 and 18 the list.
const DOC: &str = "# artifactd\n\nIntro prose.\n\n## Quick start\n\n```sh\ngo build -o ~/bin/artifactd\n```\n\nPublish:\n\n```sh\nartifactd publish report.html\n```\n\n- one\n- two\n";

/// The document's own lines from `offset` on - what a `read` that started there answers with.
fn from_line(offset: usize, doc: &str) -> String {
    doc.lines()
        .skip(offset.saturating_sub(1))
        .collect::<Vec<_>>()
        .join("\n")
}

/// An app whose one `read` of `name` answered `body`, with the assistant row that made the call -
/// which is where the row's display target comes from.
fn read_row(name: &str, body: &str) -> App {
    read_row_at(1, name, body, None)
}

/// The same, for a `read` that started at document line `offset`; `limit` is what the call asked
/// for, which is the second number in the row's target. The payload is what such a call returned:
/// the document's lines FROM that line, numbered with their own numbers.
fn read_row_at(offset: usize, name: &str, doc: &str, limit: Option<usize>) -> App {
    let args = match limit {
        Some(n) => format!("{{\"path\": \"{name}\", \"offset\": {offset}, \"limit\": {n}}}"),
        None if offset > 1 => format!("{{\"path\": \"{name}\", \"offset\": {offset}}}"),
        None => format!("{{\"path\": \"{name}\"}}"),
    };
    let mut a = app();
    // A call with a limit answers with its window, not with the rest of the file.
    let body = from_line(offset, doc);
    let body = match limit {
        Some(n) => body.lines().take(n).collect::<Vec<_>>().join("\n"),
        None => body,
    };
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
                arguments: args,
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
            payload: numbered_from(offset, &body),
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

/// The card's own rows: the header and the excerpt under it, which is the block of rows the glyph
/// starts and the first empty row ends.
fn card_rows(screen: &[String]) -> Vec<String> {
    let at = card_header(screen).expect("the card's header row");
    let mut end = at + 1;
    while end < screen.len() && !screen[end].trim().is_empty() {
        end += 1;
    }
    screen[at..end].to_vec()
}

/// A row outside the code rail is prose; a row inside it is a fenced line.
fn prose(rows: &[String], text: &str) -> bool {
    rows.iter().any(|l| !l.contains('│') && l.trim() == text)
}

/// A popup row with the frame's own rails taken off - one at each end, so the code rail that is
/// still there is the document's, and prose wearing it is not prose.
fn popup_inner(line: &str) -> String {
    let line = line.trim();
    let line = line.strip_prefix('│').unwrap_or(line);
    let line = line.strip_suffix('│').unwrap_or(line);
    line.to_string()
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

/// A `read` that starts on the line a fenced block ENDS on: the payload's first line is that
/// block's closing fence, and a lexer with no memory of what came before reads it as an opener -
/// so every heading, paragraph and list under it comes out as raw markdown inside one code block.
/// What the operator saw on 12-30 was `read artifactd/README.md 20 115` drawing its own source.
/// The card renders the document, not the fence: the prose is prose and the block under it is a
/// block, at every width the head is used at.
#[test]
fn a_read_starting_on_a_fences_closing_line_draws_the_document_as_markdown() {
    for width in [80usize, 120, 200] {
        let mut a = read_row_at(9, "README.md", DOC, Some(115));
        let screen = a.screen(width, 40);
        let card = card_rows(&screen);
        let joined = card.join("\n");
        assert!(
            !joined.contains("```"),
            "the card drew a fence marker as text, so the document under it was read as code (w{width}):\n{joined}"
        );
        assert!(
            card.iter()
                .any(|l| l.contains("│ artifactd publish report.html")),
            "the fenced command under the cut is drawn as a code block (w{width}):\n{joined}"
        );
        assert!(
            prose(&card, "Publish:"),
            "the prose after the block is drawn as prose, not inside the rail (w{width}):\n{joined}"
        );
        assert!(
            card.iter().any(|l| l.contains("· one")),
            "and the list still wears its bullets (w{width}):\n{joined}"
        );
    }
}

/// The other reading of the same line: a `read` that starts ON a fence that OPENS a block keeps
/// that block. An opening fence names its language, which a closing one may not, so this line is
/// not a guess and the card must not swallow it.
#[test]
fn a_read_starting_on_a_fences_opening_line_keeps_its_code_block() {
    let mut a = read_row_at(7, "README.md", DOC, Some(115));
    let screen = a.screen(120, 40);
    let card = card_rows(&screen);
    let joined = card.join("\n");
    assert!(
        card.iter()
            .any(|l| l.contains("│ go build -o ~/bin/artifactd")),
        "the block that opens on the first line is drawn as a code block:\n{joined}"
    );
    assert!(
        !joined.contains("```"),
        "and its marker is structure, not text:\n{joined}"
    );
    assert!(
        prose(&card, "Publish:"),
        "with the prose after it outside the rail:\n{joined}"
    );
}

/// A whole document, read from its first line, is drawn the way a reply is: its headings, its
/// prose and its fenced block as a block. The report asked whether this case still renders; this
/// is the answer, pinned at the widths the head is used at. The card shows twelve source lines, so
/// the list at the end of DOC is not on the screen and not asserted.
#[test]
fn a_read_of_a_whole_markdown_file_draws_headings_prose_code_and_list() {
    for width in [80usize, 120, 200] {
        let mut a = read_row("README.md", DOC);
        let screen = a.screen(width, 40);
        let card = card_rows(&screen);
        let joined = card.join("\n");
        assert!(
            card.iter().any(|l| l.trim() == "# artifactd"),
            "the heading is drawn (w{width}):\n{joined}"
        );
        assert!(
            prose(&card, "Intro prose."),
            "the prose is drawn as prose (w{width}):\n{joined}"
        );
        assert!(
            card.iter()
                .any(|l| l.contains("│ go build -o ~/bin/artifactd")),
            "the fenced block is drawn as a code block (w{width}):\n{joined}"
        );
        assert!(
            !joined.contains("```"),
            "no fence marker reaches the screen as text (w{width}):\n{joined}"
        );
    }
}

/// The popup the card opens renders the same document the same way: a read that started inside a
/// fenced block still shows its prose and its blocks, not its source.
#[test]
fn a_card_opened_on_a_read_that_started_mid_fence_shows_the_document_as_markdown() {
    let mut a = read_row_at(9, "README.md", DOC, Some(115));
    let at = card_header(&a.screen(120, 40)).expect("the card's header");
    a.key(Key::Click {
        x: 10,
        y: at as u16,
    });
    assert!(a.diff_popup.is_some(), "the card opened nothing");
    let screen = a.screen(120, 40);
    // The popup's own rows: between its edges, so the row behind it - whose payload carries the
    // fence marker as text, and correctly so - is not what is being read.
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .expect("the popup's top edge");
    let bottom = screen
        .iter()
        .rposition(|l| l.contains('╰'))
        .expect("the popup's bottom edge");
    let popup = screen[top..=bottom].join("\n");
    assert!(
        !popup.contains("```"),
        "the preview drew a fence marker as text:\n{popup}"
    );
    assert!(
        popup.contains("│ artifactd publish report.html"),
        "the preview draws the fenced command as a code block:\n{popup}"
    );
    assert!(
        screen[top..=bottom]
            .iter()
            .any(|l| popup_inner(l).trim() == "Publish:"),
        "and the prose above it as prose:\n{popup}"
    );
}

/// The document the shot harness draws, and the path its row shows. The harness is run by hand
/// against the file a report named, so it is told where that file is rather than guessing a path
/// inside this repository, and the shown path need not be the one on the machine that draws it.
fn shot_doc() -> Option<(String, String)> {
    let doc = std::env::var_os("LETIBOT_SHOT_DOC")?;
    let text = std::fs::read_to_string(&doc)
        .unwrap_or_else(|e| panic!("LETIBOT_SHOT_DOC={doc:?} is not readable: {e}"));
    let shown =
        std::env::var("LETIBOT_SHOT_PATH").unwrap_or_else(|_| doc.to_string_lossy().into_owned());
    Some((shown, text))
}

/// The frames the 12-30 report was judged by, written as ANSI for a pane screenshot:
/// `LETIBOT_SHOT_DOC=/path/to/README.md LETIBOT_SHOTS_DIR=/path cargo test -p letibot-tui --lib
/// mdpreview_shots -- --ignored` writes one file per scene per size
/// (`mdpreview-<scene>-<w>x<h>.ansi`) - the file read whole, and read from line 20, the closing
/// fence of its `Quick start` block. Ignored by default: it asserts nothing, and a gate that ran it
/// would pass a test that proved nothing.
#[test]
#[ignore]
fn mdpreview_shots() {
    let Some(dir) = std::env::var_os("LETIBOT_SHOTS_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let Some((shown, doc)) = shot_doc() else {
        eprintln!("mdpreview_shots: LETIBOT_SHOT_DOC is not set; wrote nothing");
        return;
    };
    assert!(
        from_line(20, &doc).starts_with("```"),
        "line 20 of the reported file is no longer a bare fence: the shot scene moved"
    );
    for (scene, offset, limit) in [("whole", 1usize, None), ("mid-fence", 20usize, Some(115))] {
        for (w, h) in [(80usize, 24usize), (120, 40), (200, 60)] {
            let mut a = read_row_at(offset, &shown, &doc, limit);
            a.cfg.color = true;
            let frame = a.screen(w, h).join("\n");
            std::fs::write(dir.join(format!("mdpreview-{scene}-{w}x{h}.ansi")), frame)
                .expect("the frame");
        }
    }
}
