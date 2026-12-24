//! A finished subagent's line is a door to that child. The line stays what it was - one line per
//! settlement, the glance - and the click becomes the dive: `Act::Switch`, so the child's
//! conversation is on the screen and `esc` comes back up to the parent. The popup is still `alt-n`.

use super::*;

/// A PNG-shaped reference: signature, then a real IHDR carrying `w` and `h`. The bytes need not
/// decode - nothing under test decodes a PNG; the head reads the header and hands the rest to the
/// terminal, exactly as it does for a real paste.
fn png_data_ref(w: u32, h: u32) -> String {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend_from_slice(&13u32.to_be_bytes());
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&[8, 2, 0, 0, 0]);
    v.extend_from_slice(&[0, 0, 0, 0]);
    format!(
        "data:image/png;base64,{}",
        letibot_transcript::media::encode_base64(&v)
    )
}

/// The placeholder a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The operator's row as the daemon stores it: their words with the chip in them, and the
/// picture's bytes beside them as an `Image` part (protocol 50).
fn a_prompt_with_a_picture() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::appended("s.0", "user"))));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "what is this? [image 1 · png · 92 KiB]".into(),
                    },
                    UserPart::Image {
                        media_type: "image/png".into(),
                        data_ref: png_data_ref(320, 200),
                    },
                ],
            }),
        },
    )));
    a
}

/// Where `PLACEHOLDER` appears, as screen rows.
fn picture_rows_on(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

#[test]
fn a_picture_under_the_chip_is_drawn_where_the_terminal_can_fill_it() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    let rows = picture_rows_on(&screen);
    assert!(!rows.is_empty(), "no thumbnail:\n{}", screen.join("\n"));
    // Under the chip, which is on the operator's own line: the thumbnail's first row is below
    // it and the rows are contiguous.
    let words = screen
        .iter()
        .position(|l| l.contains("what is this?"))
        .expect("the operator's row");
    assert!(rows[0] > words, "the picture is above the words: {rows:?}");
    assert_eq!(
        rows.windows(2).filter(|w| w[1] != w[0] + 1).count(),
        0,
        "the rows are not contiguous: {rows:?}"
    );
    // Its own aspect, kept: 320×200 in a box half of 100 columns wide and never under 20.
    let (cols, want_rows) = rano::term::graphics::image_cells(
        Some(320),
        Some(200),
        rano::term::graphics::image_box(a.cfg.width),
    );
    assert_eq!(rows.len(), want_rows as usize, "{rows:?}");
    assert_eq!(
        cols,
        rano::term::graphics::image_box(a.cfg.width),
        "half the frame's inner width, which is what the upload placed"
    );

    // And the bytes went out, once, under the id the placeholders name.
    let uploads = a.take_image_uploads();
    // The image is the SECOND part - the chip's words are the first.
    let id = rano::term::graphics::image_id(&format!("s.0#{}1", crate::ui::render::USER_PART));
    assert_eq!(uploads.len(), 2, "an upload and a placement");
    let reference = png_data_ref(320, 200);
    assert_eq!(
        uploads[0],
        rano::term::graphics::image_upload(id, letibot_transcript::media::wire_payload(&reference)),
        "the upload is the picture's bytes under the row's id"
    );
    assert_eq!(
        uploads[1],
        rano::term::graphics::image_place(id, cols, want_rows),
        "the placement is the box the rows draw"
    );
    // And a frame that changed nothing sends nothing: the id is in the terminal already.
    let _ = a.screen(100, 30);
    assert!(a.take_image_uploads().is_empty(), "the bytes went twice");
}

/// The same prompt with the picture named by blob id: the head reads it from this box's store and
/// sends the terminal the same bytes.
#[test]
fn a_blob_picture_is_read_from_the_local_store() {
    let reference = png_data_ref(320, 200);
    let bytes = letibot_transcript::media::decode_base64(letibot_transcript::media::wire_payload(
        &reference,
    ));
    let root = std::env::temp_dir().join(format!("tui-blob-picture-{}", std::process::id()));
    let id = letibot_blob::Store::open(&root)
        .put(&bytes, Default::default())
        .unwrap()
        .id;
    letibot_transcript::blob::register_root(&root);
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::appended("s.0", "user"))));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "what is this? [image 1 · png · 92 KiB]".into(),
                    },
                    UserPart::Image {
                        media_type: "image/png".into(),
                        data_ref: letibot_transcript::blob::data_ref_of(&id),
                    },
                ],
            }),
        },
    )));
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    assert!(
        !picture_rows_on(&screen).is_empty(),
        "no thumbnail:\n{}",
        screen.join("\n")
    );
    let uploads = a.take_image_uploads();
    let pid = rano::term::graphics::image_id(&format!("s.0#{}1", crate::ui::render::USER_PART));
    assert_eq!(
        uploads[0],
        rano::term::graphics::image_upload(
            pid,
            letibot_transcript::media::wire_payload(&reference)
        ),
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_terminal_without_pictures_draws_the_chip_alone() {
    let mut a = a_prompt_with_a_picture();
    // Nothing decided: no protocol, which is what a test, a pipe and Terminal.app all are.
    let screen = a.screen(100, 30);
    assert!(
        screen.iter().any(|l| l.contains("what is this?")),
        "{}",
        screen.join("\n")
    );
    assert_eq!(
        screen
            .iter()
            .filter(|l| l.contains("[image 1 · png · 92 KiB]"))
            .count(),
        1,
        "the chip is the picture, once"
    );
    assert!(
        picture_rows_on(&screen).is_empty(),
        "placeholders on a terminal that cannot fill them:\n{}",
        screen.join("\n")
    );
    assert!(a.take_image_uploads().is_empty(), "bytes were sent anyway");
}

#[test]
fn enter_opens_the_picture_larger_and_esc_gives_it_back() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    a.screen(100, 30);
    let _ = a.take_image_uploads();
    // Enter on an empty composer, over a picture the frame drew.
    assert_eq!(a.editor.text(), "");
    assert!(!a.picture_rows.is_empty(), "no picture on the screen");
    a.key(Key::Enter);
    let open = a.screen(100, 30).join("\n");
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(crate::app::diff_popup::PopupBody::Picture { .. })
        ),
        "enter opened no picture:\n{open}"
    );
    // Larger than the thumbnail: the box the popup places is wider than half the frame, and
    // the bytes are the same picture under the same id - a placement, not a second upload.
    let uploads = a.take_image_uploads();
    assert_eq!(uploads.len(), 1, "one placement: {uploads:?}");
    let placed = String::from_utf8_lossy(&uploads[0]).to_string();
    let cols: u32 = placed
        .split("c=")
        .nth(1)
        .and_then(|r| r.split(',').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let thumb = rano::term::graphics::image_box(a.cfg.width);
    assert!(
        cols > thumb,
        "the picture opened at {cols} columns, no wider than the {thumb} it was already drawn at: {placed}"
    );
    assert!(
        String::from_utf8_lossy(&uploads[0]).contains("a=p"),
        "the picture was uploaded again rather than placed: {:?}",
        String::from_utf8_lossy(&uploads[0])
    );
    // Esc closes it, and the picture goes back where the conversation draws it: nothing is freed
    // under the row that still shows it (see `tests::picture_viewer`).
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the picture open");
    let after = a.take_image_uploads();
    assert!(
        after
            .iter()
            .any(|b| String::from_utf8_lossy(b).contains("a=p,U=1")),
        "the thumbnail's box was not placed again: {after:?}"
    );
    assert!(
        after
            .iter()
            .all(|b| !String::from_utf8_lossy(b).contains("a=d,d=I")),
        "the picture's bytes were freed under the row that draws them: {after:?}"
    );
}

#[test]
fn a_click_on_the_thumbnail_opens_the_same_picture() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    let y = *picture_rows_on(&screen).first().expect("a thumbnail row");
    a.key(Key::Click { x: 3, y: y as u16 });
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(crate::app::diff_popup::PopupBody::Picture { .. })
        ),
        "the click opened nothing"
    );
}

/// The frame's own record decides what a click opens - a row of the operator's words is not a
/// picture's row, so a click there still falls through to the conversation.
#[test]
fn the_operators_words_are_not_the_picture() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    let words = screen
        .iter()
        .position(|l| l.contains("what is this?"))
        .expect("the operator's row");
    a.key(Key::Click {
        x: 3,
        y: words as u16,
    });
    assert!(
        a.diff_popup.is_none(),
        "a click on the operator's words opened the picture"
    );
}

/// A picture behind tmux crosses as the wrapped form: a kitty sequence inside a multiplexer goes as
/// a DCS payload with its escapes doubled, and an unwrapped one is swallowed with nothing said.
/// `Proto::wrap` is the one place that decides, and every upload this head makes passes through it.
#[test]
fn behind_tmux_a_picture_is_uploaded_as_the_wrapped_form() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::KittyPassthrough);
    let screen = a.screen(100, 30);
    assert!(
        !picture_rows_on(&screen).is_empty(),
        "the placeholders are ordinary text and cross tmux as they are"
    );
    let uploads = a.take_image_uploads();
    assert_eq!(uploads.len(), 2);
    for cmd in &uploads {
        assert!(
            cmd.starts_with(b"\x1bPtmux;") && cmd.ends_with(b"\x1b\\"),
            "not the wrapped form: {:?}",
            String::from_utf8_lossy(cmd)
        );
    }
}

/// The same prompt with the picture twice: two parts, so the row draws two thumbnails.
fn a_prompt_with_two_pictures() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::appended("s.0", "user"))));
    let picture = || UserPart::Image {
        media_type: "image/png".into(),
        data_ref: png_data_ref(320, 200),
    };
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "and these two?".into(),
                    },
                    picture(),
                    picture(),
                ],
            }),
        },
    )));
    a
}

/// Copy the rows `from..=to` the way the operator does: a press at the first column of `from`, a
/// drag across the frame to `to`, and the button up - which is the copy, through `clipboard_out`
/// (OSC 52). `None` when nothing reached the clipboard at all.
fn copy_rows(a: &mut App, from: usize, to: usize) -> Option<String> {
    a.press_at(0, from as u16);
    a.drag_to(60, to as u16);
    a.release();
    a.clipboard_out.clone()
}

/// The marks the protocol uses to say which row of a picture a placeholder is - a cell of them is
/// part of the noise a copy used to carry, never a word.
fn placeholder_marks(copied: &str) -> usize {
    copied
        .chars()
        .filter(|c| ('\u{0300}'..='\u{036F}').contains(c))
        .count()
}

/// Copying a conversation is the operator's other door onto a picture, and what a kitty terminal
/// is handed to fill is the graphics protocol's placeholder cells. A copy carries `[image N]`
/// instead - on one line, N counting the pictures the copy meets - and the words around it as they were.
#[test]
fn a_copied_conversation_names_its_picture_and_carries_no_placeholder_cells() {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    a.set_features(rano::term::Features::ALL);
    let screen = a.screen(100, 30);
    let rows = picture_rows_on(&screen);
    assert!(!rows.is_empty(), "no thumbnail:\n{}", screen.join("\n"));
    let words = screen
        .iter()
        .position(|l| l.contains("what is this?"))
        .expect("the operator's row");
    let copied = copy_rows(&mut a, words, *rows.last().unwrap()).expect("the selection was copied");
    assert_eq!(
        copied.matches("[image 1]").count(),
        1,
        "one picture, one line of the copy: {copied:?}"
    );
    assert!(
        !copied.contains(PLACEHOLDER),
        "the placeholder cells survived: {copied:?}"
    );
    assert_eq!(
        placeholder_marks(&copied),
        0,
        "the row marks survived: {copied:?}"
    );
    assert!(
        copied.contains("what is this?"),
        "the operator's own words are kept: {copied:?}"
    );
    // The picture's own rows are the one line, and it is the last of the copy; the picture takes
    // several rows on the glass.
    assert!(rows.len() > 1, "the premise: a picture of several rows");
    assert_eq!(
        copied.lines().last(),
        Some("[image 1]"),
        "the picture is one line, after the words: {copied:?}"
    );
}

/// Two pictures are two lines, numbered in the order the copy meets them.
#[test]
fn two_copied_pictures_are_numbered_in_the_order_the_copy_meets_them() {
    let mut a = a_prompt_with_two_pictures();
    a.set_proto(rano::term::Proto::Kitty);
    a.set_features(rano::term::Features::ALL);
    let screen = a.screen(100, 40);
    let rows = picture_rows_on(&screen);
    assert!(rows.len() > 2, "two thumbnails:\n{}", screen.join("\n"));
    let words = screen
        .iter()
        .position(|l| l.contains("and these two?"))
        .expect("the operator's row");
    let copied = copy_rows(&mut a, words, *rows.last().unwrap()).expect("the selection was copied");
    let first = copied.find("[image 1]").expect("the first picture");
    let second = copied.find("[image 2]").expect("the second picture");
    assert!(first < second, "the order the copy met them: {copied:?}");
    assert_eq!(copied.matches("[image 1]").count(), 1, "{copied:?}");
    assert_eq!(copied.matches("[image 2]").count(), 1, "{copied:?}");
    assert!(!copied.contains(PLACEHOLDER), "{copied:?}");
    assert_eq!(placeholder_marks(&copied), 0, "{copied:?}");
}

/// A conversation with no picture copies exactly as it did: the rows' own text, the blank line
/// between two paragraphs kept, and not one character added.
#[test]
fn a_text_only_conversation_copies_as_it_always_did() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("r.1", "assistant"),
    )));
    a.record_item(
        "r.1",
        TranscriptItem::Assistant {
            text: "first paragraph.\n\nsecond paragraph.".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a.set_features(rano::term::Features::ALL);
    let screen = a.screen(100, 20);
    let first = screen
        .iter()
        .position(|l| l.contains("first paragraph."))
        .expect("the reply");
    let last = screen
        .iter()
        .position(|l| l.contains("second paragraph."))
        .expect("the reply's second paragraph");
    assert_eq!(last, first + 2, "the premise: a blank row between them");
    let copied = copy_rows(&mut a, first, last).expect("the selection was copied");
    assert_eq!(copied, "first paragraph.\n\nsecond paragraph.");
}

/// An operator's prompt with a picture, then a tool result whose picture the rung can hide.
fn a_prompt_and_a_results_picture() -> App {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    let media = letibot_transcript::media::Media::of("shot.png", &png_header(8, 4)).expect("a png");
    a.apply(ServerFrame::Event(env(
        3,
        testing::appended("r.img", "tool_result"),
    )));
    a.record_item(
        "r.img",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "image/png 8×4".into(),
            edits: Vec::new(),
            origin: None,
            media: Some(media),
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a
}

/// What the visibility rung hid adds nothing to a copy - not a line, and not a number: the
/// operator's own picture stays `[image 1]` at the rung that drops the model's working.
#[test]
fn a_picture_the_visibility_rung_hides_adds_nothing_to_a_copy() {
    let mut a = a_prompt_and_a_results_picture();
    a.set_features(rano::term::Features::ALL);
    let height = 60;
    let showing = a.screen(100, height);
    assert!(
        placeholders(&showing) > 1,
        "the premise: both pictures are drawn at the rung that keeps the working:\n{}",
        showing.join("\n")
    );
    let copied = copy_rows(&mut a, 0, height - 1).expect("the selection was copied");
    assert!(copied.contains("[image 1]"), "{copied:?}");
    assert!(
        copied.contains("[image 2]"),
        "the second picture while it is drawn: {copied:?}"
    );
    a.drop_selection();
    a.visibility = Visibility::of(Profile::CONVERSATION);
    let hidden = a.screen(100, height);
    assert!(
        placeholders(&hidden) > 0 && placeholders(&hidden) < placeholders(&showing),
        "the rung hid one picture and not the other:\n{}",
        hidden.join("\n")
    );
    let copied = copy_rows(&mut a, 0, height - 1).expect("the selection was copied");
    assert!(
        copied.contains("[image 1]"),
        "the operator's picture still copies: {copied:?}"
    );
    assert!(
        !copied.contains("[image 2]"),
        "a picture the frame does not draw was named: {copied:?}"
    );
    assert!(!copied.contains(PLACEHOLDER), "{copied:?}");
    assert_eq!(placeholder_marks(&copied), 0, "{copied:?}");
}
/// A tool result with a picture, as the daemon stores it: the media beside the call's prose.
fn a_tool_result_with_a_picture() -> (App, String) {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    let media = letibot_transcript::media::Media::of("page.png", &png_header(320, 200))
        .expect("a complete PNG is a picture");
    let summary = format!(
        "image/png 320×200 · {} KiB · ctrl-v opens it",
        media.bytes / 1024
    );
    shell_row(
        &mut a,
        1,
        "tool.page",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "screen".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "url: http://127.0.0.1:8788/a/1\ntitle: A page\nimage/png 320×200".into(),
            edits: Vec::new(),
            origin: None,
            media: Some(media),
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    (a, summary)
}

/// The picture a tool result carries is drawn the same way through tmux's passthrough as it is on
/// a direct kitty terminal: the same placeholder rows, the same id, and a click on a row opens
/// the viewer. Only the bytes' transport differs (`Proto::wrap`).
#[test]
fn an_image_tool_result_under_tmux_is_drawn_inline_like_a_direct_kitty_terminal() {
    let (mut a, summary) = a_tool_result_with_a_picture();
    a.set_proto(rano::term::Proto::KittyPassthrough);
    let screen = a.screen(100, 30);
    let rows = picture_rows_on(&screen);
    assert!(
        !rows.is_empty(),
        "no placeholder cells under tmux:\n{}",
        screen.join("\n")
    );
    assert!(
        !screen.iter().any(|l| l.contains(&summary)),
        "the summary line is still drawn over the picture:\n{}",
        screen.join("\n")
    );

    let (mut direct, _) = a_tool_result_with_a_picture();
    direct.set_proto(rano::term::Proto::Kitty);
    assert_eq!(
        screen,
        direct.screen(100, 30),
        "the rows under tmux differ from a direct kitty terminal"
    );

    a.key(Key::Click {
        x: 3,
        y: rows[0] as u16,
    });
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(crate::app::diff_popup::PopupBody::Picture { .. })
        ),
        "the click on the picture's row opened no viewer"
    );
}

/// A terminal with no graphics protocol at all keeps the text fallback: one summary line and the
/// key that opens the picture whole.
#[test]
fn a_terminal_without_graphics_still_draws_the_summary_line() {
    let (mut a, summary) = a_tool_result_with_a_picture();
    let screen = a.screen(100, 30);
    assert!(
        picture_rows_on(&screen).is_empty(),
        "placeholder cells on a terminal that cannot fill them:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        screen.iter().filter(|l| l.contains(&summary)).count(),
        1,
        "the picture is not one summary line:\n{}",
        screen.join("\n")
    );
    a.key(Key::CtrlV);
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(crate::app::diff_popup::PopupBody::Picture { .. })
        ),
        "ctrl-v did not open the picture"
    );
}
