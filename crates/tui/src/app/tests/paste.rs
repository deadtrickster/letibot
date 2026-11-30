//! Pasting pictures and files into the composer: the clipboard, a drag-and-drop paste of paths, and
//! the chip going out with the message, plus the two refusals that keep it honest. Nothing here
//! reads the real clipboard; a test that wants a picture sets one on the fake.

use super::*;
use crate::app::attachments::{FakeClipboard, Read, chip_text};
use letibot_sessionlog::protocol::AttachmentKind;

/// How long a test gives the read a press started to answer: the real wait is under two seconds.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(10);

/// A directory of this test's own, named for the case so a rerun does not read the last one's
/// files.
fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-paste-tui-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).expect("a temp dir");
    d
}

/// A real PNG, 2×2 - `letibot_transcript::testing`'s, because a fixture that only *looks* like
/// an image is what this module's incident was made of: a header-only PNG went in as a chip, was
/// sent, was stored, and a provider refused every turn that carried it.
fn png() -> Vec<u8> {
    letibot_transcript::testing::png(2, 2)
}

/// The bytes the incident wrote - a signature, an `IHDR`, and no picture.
fn png_header_only() -> Vec<u8> {
    letibot_transcript::testing::png_header_only(640, 480)
}

/// A head with a picture on the fake clipboard AND a directory of its own to write it in. The
/// directory is not optional: without it the head writes into the operator's real paste directory,
/// which is what `set_attachments_dir` exists to stop.
fn a_picture_with_clipboard(tag: &str) -> App {
    let mut a = app();
    a.set_attachments_dir(dir(tag));
    a.set_clipboard(FakeClipboard::one(Ok(Read::Png(png()))).shared());
    a
}

/// `cmd-v` takes the picture off the clipboard and puts a chip in the composer - the key of its own,
/// because `ctrl-v` is the reader's window and one press cannot mean both. The read lands when the
/// loop collects it, which here is the test's own call.
#[test]
fn the_paste_key_takes_the_picture_off_the_clipboard() {
    let mut a = a_picture_with_clipboard("ctrl-v");
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED), "the press started no read");
    let input = a.input().to_string();
    assert!(
        input.starts_with("[image 1 · png · "),
        "no chip in the composer: {input:?}"
    );
    assert_eq!(a.chips.len(), 1, "one chip in the ledger");
    assert_eq!(a.chips[0].attachment.kind, AttachmentKind::Image);
    assert!(
        std::path::Path::new(&a.chips[0].attachment.path).is_file(),
        "the chip points at nothing: {}",
        a.chips[0].attachment.path
    );
    // The bytes on disk are the picture, not its base64 or a truncated copy.
    let written = std::fs::read(&a.chips[0].attachment.path).expect("the saved picture");
    assert_eq!(written, png());
}

/// The terminal's paste key with an image arrives as an EMPTY bracketed paste - there is no
/// text on the clipboard - and it is the same act as `cmd-v`.
#[test]
fn an_empty_paste_with_an_image_on_the_clipboard_makes_a_chip() {
    let mut a = a_picture_with_clipboard("empty-paste");
    a.key(Key::Paste(String::new()));
    assert!(a.clipboard_settled(SETTLED), "the paste started no read");
    assert_eq!(a.chips.len(), 1, "{:?}", a.input());
    assert!(
        a.input().starts_with("[image 1 · png · "),
        "{:?}",
        a.input()
    );
}

/// A clipboard that hands over a PNG header is refused, not chipped. A chip is a promise that the
/// file is a picture, and these 33 bytes are not; saying so here is the only place in the chain
/// where the person can paste again.
#[test]
fn the_paste_key_with_a_png_header_attaches_nothing_and_says_so() {
    let mut a = app();
    let where_it_would_go = dir("header-only");
    a.set_attachments_dir(where_it_would_go.clone());
    a.set_clipboard(FakeClipboard::one(Ok(Read::Png(png_header_only()))).shared());
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED), "the press started no read");
    assert!(a.chips.is_empty(), "a header was chipped: {:?}", a.input());
    assert_eq!(a.input(), "", "something went into the composer");
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("not a complete PNG"),
        "no sentence said why: {said}"
    );
    // And nothing was written either - the bytes are refused BEFORE the file, so a refused paste
    // leaves no `-1.png` for `read` to find later, which is how the incident began.
    let wrote = std::fs::read_dir(&where_it_would_go)
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(wrote, 0, "the refused bytes left a file behind");
    let _ = std::fs::remove_dir_all(&where_it_would_go);
}

/// No head a test builds can name the operator's paste directory: `App::new` starts with
/// `session_id: ""`, so an unnamed file lands as `-1.png` in the operator's own directory, and a
/// session that reads it is dead for good. `set_attachments_dir` is the guard.
#[test]
fn a_test_build_cannot_name_the_operators_attachment_directory() {
    let operators = crate::app::panes::head_runtime_dir().join("attachments");
    let mine = crate::app::attachments::attachments_dir();
    assert_ne!(mine, operators, "a test build resolved the operator's own");
    assert!(
        !mine.starts_with(crate::app::panes::head_runtime_dir()),
        "a test build resolved something inside the operator's runtime directory: {}",
        mine.display()
    );
    // And the head a test builds without saying anything lands there too, not on the operator's.
    let a = app();
    assert!(
        a.attachments_dir.is_none(),
        "the default is the helper's answer, not a field a test had to remember to set"
    );
}

/// ctrl-v is the window whatever the clipboard holds: the picture is `cmd-v`'s, and the key that
/// opens a row never reads the clipboard.
#[test]
fn ctrl_v_with_an_image_on_the_clipboard_still_opens_the_payload_window() {
    let mut a = a_picture_with_clipboard("ctrl-v-window");
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
    bang_rows(&mut a, 2, "i1", "! cat the-log", &long);
    a.screen(100, 30);
    a.key(Key::CtrlV);
    assert!(
        a.payload_sel.is_some(),
        "the key stopped opening a long result's window"
    );
    assert!(
        a.chips.is_empty(),
        "ctrl-v attached a picture instead of opening the row: {:?}",
        a.input()
    );
}

/// ctrl-v with TEXT on the clipboard is the window it always was, and a press with the window open
/// closes it. Neither press reads the clipboard: the key never did, and the read it never started
/// cannot say anything later.
#[test]
fn ctrl_v_with_text_on_the_clipboard_opens_the_window_and_a_second_press_closes_it() {
    let mut a = app();
    a.set_clipboard(FakeClipboard::one(Ok(Read::Text)).shared());
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
    bang_rows(&mut a, 2, "i1", "! cat the-log", &long);
    a.screen(100, 30);
    a.key(Key::CtrlV);
    assert!(a.payload_sel.is_some(), "ctrl-v did not open the window");
    assert!(a.clipboard_job.is_none(), "ctrl-v read the clipboard");
    a.key(Key::CtrlV);
    assert!(
        a.payload_sel.is_none(),
        "the press did not close the window"
    );
    assert!(
        a.clipboard_job.is_none(),
        "the closing press read the clipboard"
    );
    a.poll_clipboard();
    assert_eq!(a.said, 0, "ctrl-v said something: {:?}", a.notice);
    assert!(a.chips.is_empty(), "{:?}", a.input());
}

/// A picture that becomes readable 600 ms after the press - three reads with nothing on the
/// clipboard, then the bytes - is attached by ONE press, which keeps asking until it is there.
#[test]
fn one_press_attaches_a_picture_that_becomes_readable_600ms_later() {
    let mut a = app();
    let where_it_goes = dir("late");
    a.set_attachments_dir(where_it_goes.clone());
    let clipboard = FakeClipboard::over(vec![
        Ok(Read::Empty),
        Ok(Read::Empty),
        Ok(Read::Empty),
        Ok(Read::Png(png())),
    ])
    .shared();
    a.set_clipboard(std::sync::Arc::clone(&clipboard));
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED), "the press started no read");
    assert_eq!(
        clipboard.reads(),
        4,
        "the press did not keep asking until the picture was there"
    );
    assert_eq!(a.chips.len(), 1, "nothing was attached: {:?}", a.input());
    assert!(
        a.input().starts_with("[image 1 · png · "),
        "{:?}",
        a.input()
    );
    assert_eq!(a.said, 1, "one sentence for one press: {:?}", a.notice);
    assert!(
        a.notice
            .as_deref()
            .unwrap_or_default()
            .starts_with("attached [image 1"),
        "{:?}",
        a.notice
    );
    assert!(a.clipboard_job.is_none(), "the read was collected");
    let _ = std::fs::remove_dir_all(&where_it_goes);
}

/// A clipboard with nothing this head can take, for the whole wait, gets exactly ONE sentence -
/// naming what it held, so the next press is an informed one.
#[test]
fn a_clipboard_unreadable_for_the_whole_wait_gets_one_sentence_naming_it() {
    let mut a = app();
    a.set_attachments_dir(dir("unreadable"));
    let clipboard = FakeClipboard::one(Ok(Read::Picture("public.jpeg-2000".into()))).shared();
    a.set_clipboard(std::sync::Arc::clone(&clipboard));
    a.key(Key::Paste(String::new()));
    assert!(a.clipboard_settled(SETTLED), "the paste started no read");
    assert!(a.chips.is_empty(), "{:?}", a.input());
    assert_eq!(
        a.said, 1,
        "exactly one sentence for one press, and it was {:?}",
        a.notice
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("public.jpeg-2000"),
        "the sentence does not name what the clipboard held: {said}"
    );
    assert!(
        clipboard.reads() >= 2,
        "one read is not a wait: {} reads",
        clipboard.reads()
    );
    // And the loop that collects it does not say it a second time.
    for _ in 0..3 {
        a.poll_clipboard();
    }
    assert_eq!(a.said, 1, "said again by the loop: {:?}", a.notice);
    assert!(a.clipboard_job.is_none());
}

/// A second press while the first is still being answered is the same press: one read, one chip,
/// one sentence - not a second reader against the same clipboard.
#[test]
fn a_second_press_while_the_first_is_being_answered_is_the_same_press() {
    let mut a = app();
    let where_it_goes = dir("twice");
    a.set_attachments_dir(where_it_goes.clone());
    let clipboard = FakeClipboard::one(Ok(Read::Png(png())))
        .stalling(std::time::Duration::from_millis(300))
        .shared();
    a.set_clipboard(std::sync::Arc::clone(&clipboard));
    a.key(Key::PasteImage);
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED), "the press started no read");
    assert_eq!(clipboard.reads(), 1, "two readers were started");
    assert_eq!(a.chips.len(), 1, "{:?}", a.input());
    assert_eq!(a.said, 1, "{:?}", a.notice);
    let _ = std::fs::remove_dir_all(&where_it_goes);
}

/// Text on the clipboard is news from one door only. An empty bracketed paste is the terminal
/// saying there is no text, so text found there is said; a `cmd-v` the terminal FORWARDED as a key
/// keeps quiet, because the terminal's own paste is the answer there.
#[test]
fn text_on_the_clipboard_is_named_by_an_empty_paste_and_not_by_the_forwarded_key() {
    let mut a = app();
    a.set_clipboard(FakeClipboard::one(Ok(Read::Text)).shared());
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED));
    assert_eq!(
        a.said, 0,
        "the forwarded key spoke about text: {:?}",
        a.notice
    );
    a.key(Key::Paste(String::new()));
    assert!(a.clipboard_settled(SETTLED));
    assert_eq!(
        a.said, 1,
        "the empty paste said nothing about the text it found: {:?}",
        a.notice
    );
    assert!(
        a.notice.as_deref().unwrap_or_default().contains("text"),
        "{:?}",
        a.notice
    );
    assert!(a.chips.is_empty());
}

/// A bracketed paste that is exactly a file path becomes a chip - the drag-and-drop door.
#[test]
fn a_pasted_path_is_a_chip_and_not_text() {
    let d = dir("one-path");
    let p = d.join("report.csv");
    std::fs::write(&p, "region,total\nemea,3\n").unwrap();
    let mut a = app();
    a.key(Key::Paste(p.display().to_string()));
    assert_eq!(a.chips.len(), 1, "{:?}", a.input());
    let input = a.input().to_string();
    assert!(input.starts_with("[file 1 · report.csv · "), "{input:?}");
    assert!(
        !input.contains(&p.display().to_string()),
        "the path was inserted as text as well: {input:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Several files at once, with an escaped space - what dragging three files into a terminal
/// pastes.
#[test]
fn a_paste_of_several_paths_makes_several_chips() {
    let d = dir("several");
    let one = d.join("one file.txt");
    let two = d.join("shot.png");
    std::fs::write(&one, "hello").unwrap();
    std::fs::write(&two, png()).unwrap();
    let pasted = format!(
        "{} {}",
        one.display().to_string().replace(' ', "\\ "),
        two.display()
    );
    let mut a = app();
    a.key(Key::Paste(pasted));
    assert_eq!(a.chips.len(), 2, "{:?}", a.input());
    assert_eq!(a.chips[0].attachment.kind, AttachmentKind::File);
    assert_eq!(a.chips[1].attachment.kind, AttachmentKind::Image);
    assert!(
        a.input().contains("[file 1 · one file.txt · "),
        "{:?}",
        a.input()
    );
    assert!(a.input().contains("[image 2 · png · "), "{:?}", a.input());
    let _ = std::fs::remove_dir_all(&d);
}

/// A paste that is not files stays text - the rule that keeps a sentence from being rewritten.
#[test]
fn a_paste_of_words_is_still_words() {
    let mut a = app();
    a.key(Key::Paste("what does README.md say about retries?".into()));
    assert!(a.chips.is_empty(), "{:?}", a.input());
    assert_eq!(a.input(), "what does README.md say about retries?");
}

/// Backspace takes the chip whole, one press, and leaves the sentence around it.
#[test]
fn backspace_deletes_a_chip_as_one_unit() {
    let d = dir("backspace");
    let p = d.join("notes.txt");
    std::fs::write(&p, "some notes").unwrap();
    let mut a = app();
    typed(&mut a, "read this ");
    a.key(Key::Paste(p.display().to_string()));
    assert!(
        a.input().ends_with("[file 1 · notes.txt · 10 B] "),
        "{:?}",
        a.input()
    );
    a.key(Key::Backspace);
    assert_eq!(a.input(), "read this", "the chip did not go in one press");
    assert!(a.chips.is_empty(), "the ledger kept a chip the text lost");
    let _ = std::fs::remove_dir_all(&d);
}

/// Enter sends the words WITH the attachments, and the words keep the chip the operator saw.
#[test]
fn the_prompt_is_sent_with_its_attachments() {
    let d = dir("send");
    let p = d.join("shot.png");
    std::fs::write(&p, png()).unwrap();
    let mut a = app();
    typed(&mut a, "what is in this picture?");
    a.key(Key::Paste(p.display().to_string()));
    let Some(Action::Prompt(prompt)) = a.key(Key::Enter) else {
        panic!("enter did not send: {:?}", a.input())
    };
    assert_eq!(prompt.attachments.len(), 1, "{prompt:?}");
    assert_eq!(prompt.attachments[0].kind, AttachmentKind::Image);
    assert!(
        prompt.text.contains("what is in this picture?"),
        "the operator's words are not in the message: {prompt}"
    );
    assert!(
        prompt.text.contains("[image 1 · png · "),
        "the chip the person saw is not in what they sent: {prompt}"
    );
    assert!(a.chips.is_empty(), "the ledger outlived the send");
    let _ = std::fs::remove_dir_all(&d);
}

/// A chip whose file is gone is refused, and the line is kept. Nothing is sent empty, and
/// nothing is sent as though the picture had gone with it.
#[test]
fn a_chip_whose_file_vanished_is_refused_and_nothing_is_sent() {
    let d = dir("gone");
    let p = d.join("vanishing.png");
    std::fs::write(&p, png()).unwrap();
    let mut a = app();
    typed(&mut a, "look at this");
    a.key(Key::Paste(p.display().to_string()));
    let before = a.input().to_string();
    assert!(before.contains("[image 1 · png · "), "{before:?}");
    std::fs::remove_file(&p).unwrap();
    a.chips[0].attachment.path = p.display().to_string();
    assert_eq!(a.key(Key::Enter), None, "a dead chip was sent anyway");
    assert_eq!(a.input(), before, "the operator's line was lost");
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("is gone"), "no sentence said why: {said}");
    let _ = std::fs::remove_dir_all(&d);
}

/// The user row in the transcript shows the chips - the operator's own words, with the chip in
/// them, and no second marker for the part beside it and no bytes.
#[test]
fn the_transcript_row_draws_the_chips_and_not_the_bytes() {
    let mut a = app();
    let chip = chip_text(
        1,
        &letibot_sessionlog::Attachment {
            kind: AttachmentKind::Image,
            path: "/tmp/shot.png".into(),
            media_type: "image/png".into(),
            bytes_len: 94_208,
            name: "shot.png".into(),
        },
    );
    a.apply(ServerFrame::Event(env(1, testing::appended("i1", "user"))));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "i1".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: format!("what is this? {chip}"),
                    },
                    UserPart::Image {
                        media_type: "image/png".into(),
                        data_ref: "data:image/png;base64,AAAA".into(),
                    },
                ],
            }),
        },
    )));
    let frame = a.screen(100, 30).join("\n");
    assert!(frame.contains("what is this?"), "{frame}");
    assert!(frame.contains(&chip), "the chip is not on the row: {frame}");
    assert!(
        !frame.contains("[image image/png]"),
        "the row named the picture twice, in two shapes: {frame}"
    );
    assert!(!frame.contains("base64"), "the row drew the bytes: {frame}");
}
