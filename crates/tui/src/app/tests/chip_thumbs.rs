//! The composer's image chips as thumbnails: the bytes sent once when a chip goes in, the
//! placeholder rows above the composer box while it lives, the delete when the chip is gone, and
//! today's text chip wherever the terminal speaks no kitty graphics. The rows are ordinary text;
//! a capture of the pane shows their `PLACEHOLDER` marks, never the picture itself - the picture
//! is what a kitty terminal paints into those cells from the bytes it holds.

use super::*;
use crate::app::attachments::{FakeClipboard, Read};
use letibot_sessionlog::protocol::AttachmentKind;

/// How long the clipboard read gets to answer, as in the paste tests.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(10);

/// The cell a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// A directory of this test's own, so no case reads another's files.
fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-chip-thumb-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).expect("a temp dir");
    d
}

/// A head with a real `w`x`h` PNG pasted into the composer on a terminal that speaks kitty
/// graphics: the chip is in the ledger and the frame has run once.
fn a_pasted_picture(tag: &str, w: u32, h: u32) -> App {
    let mut a = app();
    a.set_attachments_dir(dir(tag));
    a.set_clipboard(
        FakeClipboard::one(Ok(Read::Png(letibot_transcript::testing::png(w, h)))).shared(),
    );
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED), "the press started no read");
    a.set_proto(rano::term::Proto::Kitty);
    a.screen(100, 30);
    a
}

/// Where the placeholder rows are, as screen rows.
fn placeholder_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

/// The payload of an upload's chunks: the bytes between each `ESC _ G ... ;` and its `ESC \`,
/// concatenated and base64-decoded - the picture the terminal was handed.
fn upload_payload(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut b64 = String::new();
    for chunk in text.split("\x1b_G").skip(1) {
        let body = chunk.split(';').nth(1).unwrap_or("");
        b64.push_str(body.split("\x1b\\").next().unwrap_or(""));
    }
    letibot_transcript::media::decode_base64(&b64)
}

/// The pixels a PNG says it is, read off its `IHDR`.
fn png_px(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Some((w, h))
}

/// The chip's picture goes to the terminal once, under the id the placeholders name, and its
/// rows hang above the composer box - between the box's top edge and the operator's line, the
/// one place that says whose picture it is.
#[test]
fn a_pasted_picture_goes_out_once_and_draws_above_the_box() {
    let mut a = a_pasted_picture("once", 64, 64);
    let screen = a.screen(100, 30);
    let rows = placeholder_rows(&screen);
    assert!(!rows.is_empty(), "no thumbnail:\n{}", screen.join("\n"));
    assert_eq!(
        rows.windows(2).filter(|w| w[1] != w[0] + 1).count(),
        0,
        "the strip is not contiguous: {rows:?}"
    );
    let chip_row = screen
        .iter()
        // The `attached …` notice names the chip too and sits above the strip; the composer's
        // own line is the LAST row carrying the chip's text.
        .rposition(|l| l.contains("[image 1"))
        .expect("the chip in the composer");
    // One row sits between the strip and the chip's line: the box's top edge. The strip is the
    // composer's, not the transcript's.
    assert_eq!(
        rows.last().expect("non-empty") + 2,
        chip_row,
        "the strip does not hang on the composer box: {rows:?} vs row {chip_row}"
    );

    let uploads = a.take_image_uploads();
    let (_, _, thumb) =
        crate::app::chip_pictures::chip_thumbnail(&letibot_transcript::testing::png(64, 64))
            .expect("a 64x64 PNG makes a thumbnail");
    let id = rano::term::graphics::content_id("", &thumb);
    let (cols, rws) = crate::app::chip_pictures::thumb_cells(64, 64);
    assert_eq!(uploads.len(), 2, "an upload and a placement");
    assert_eq!(
        uploads[0],
        rano::term::graphics::image_upload(id, &letibot_transcript::media::encode_base64(&thumb)),
        "the upload is a thumbnail under the chip's content id"
    );
    assert_eq!(
        uploads[1],
        rano::term::graphics::image_place(id, cols, rws),
        "the placement is the box the rows draw"
    );
    assert_eq!(rows.len(), rws as usize, "the strip draws the placed box");

    // A frame that changed nothing sends nothing: the bytes are in the terminal already.
    let _ = a.screen(100, 30);
    assert!(a.take_image_uploads().is_empty(), "the bytes went twice");
}

/// The bytes the terminal is handed are a thumbnail, not the paste: a big screenshot is
/// box-sampled into the cap and the upload is smaller than the file by far.
#[test]
fn the_upload_is_bounded_to_the_thumbnail_not_the_paste() {
    let png = letibot_transcript::testing::png(1200, 900);
    let mut a = app();
    a.set_attachments_dir(dir("bound"));
    a.set_clipboard(FakeClipboard::one(Ok(Read::Png(png.clone()))).shared());
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED));
    a.set_proto(rano::term::Proto::Kitty);
    a.screen(100, 30);
    let uploads = a.take_image_uploads();
    let payload = upload_payload(&uploads[0]);
    let (w, h) = png_px(&payload).expect("the payload is a PNG");
    assert!(
        w <= 320 && h <= 160,
        "the thumbnail is {w}x{h}, past the cap"
    );
    // 4:3 inside a 2:1 cap: the height binds.
    assert_eq!((w, h), (213, 160), "the aspect was not kept");
    assert!(
        uploads[0].len() * 4 < png.len(),
        "the upload ({}) is not a thumbnail of a {}-byte paste",
        uploads[0].len(),
        png.len()
    );
}

/// Backspacing the chip takes the picture out of the terminal with it, and its rows with that.
#[test]
fn a_removed_chip_takes_its_picture_with_it() {
    let mut a = a_pasted_picture("remove", 64, 64);
    let id = {
        let _ = a.take_image_uploads();
        let (_, _, thumb) =
            crate::app::chip_pictures::chip_thumbnail(&letibot_transcript::testing::png(64, 64))
                .expect("a 64x64 PNG makes a thumbnail");
        rano::term::graphics::content_id("", &thumb)
    };
    a.key(Key::Backspace);
    assert!(a.chips.is_empty(), "the chip stayed: {:?}", a.input());
    let screen = a.screen(100, 30);
    assert!(
        placeholder_rows(&screen).is_empty(),
        "the strip outlived the chip:\n{}",
        screen.join("\n")
    );
    let uploads = a.take_image_uploads();
    assert_eq!(
        uploads,
        vec![rano::term::graphics::image_delete(id)],
        "the chip's id was not freed"
    );
}

/// A terminal that speaks no kitty graphics keeps today's behaviour exactly: the text chip, no
/// bytes, no placeholder rows.
#[test]
fn a_terminal_without_pictures_keeps_the_text_chip() {
    let mut a = app();
    a.set_attachments_dir(dir("nopics"));
    a.set_clipboard(
        FakeClipboard::one(Ok(Read::Png(letibot_transcript::testing::png(64, 64)))).shared(),
    );
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED));
    let screen = a.screen(100, 30);
    assert!(a.input().starts_with("[image 1 · png · "));
    assert!(
        placeholder_rows(&screen).is_empty(),
        "a placeholder row without a picture protocol:\n{}",
        screen.join("\n")
    );
    assert!(
        a.take_image_uploads().is_empty(),
        "bytes went to a terminal that cannot read them"
    );
}

/// Inside tmux every sequence rides its own DCS wrapper with its escapes doubled - the one way
/// a kitty sequence crosses the multiplexer at all.
#[test]
fn inside_tmux_the_thumbnail_rides_the_passthrough() {
    let mut a = a_pasted_picture("tmux", 64, 64);
    // The Kitty-era frame already queued its own unwrapped upload and placement - that
    // terminal is not tmux and a head would have flushed them by now. Drain them: everything
    // after the protocol flip is what tmux must carry.
    let _ = a.take_image_uploads();
    a.set_proto(rano::term::Proto::KittyPassthrough);
    a.screen(100, 30);
    let uploads = a.take_image_uploads();
    assert!(
        uploads.len() >= 2,
        "an upload and a placement after the protocol change"
    );
    for seq in &uploads {
        assert!(
            seq.starts_with(b"\x1bPtmux;"),
            "a sequence crossed tmux unwrapped: {seq:?}"
        );
        assert!(
            seq.windows(4).any(|w| w == b"\x1b\x1b_G"),
            "the sequence's own escapes were not doubled: {seq:?}"
        );
    }
    a.key(Key::Backspace);
    a.screen(100, 30);
    let del = a.take_image_uploads();
    assert_eq!(del.len(), 1);
    assert!(
        del[0].starts_with(b"\x1bPtmux;"),
        "the delete crossed tmux unwrapped"
    );
}

/// Two chips draw their blocks side by side on the same rows, and the same file pasted twice
/// is one upload the terminal makes two pictures of.
#[test]
fn two_chips_share_the_rows_and_a_repeated_file_shares_the_bytes() {
    let mut a = app();
    a.set_attachments_dir(dir("two"));
    let png = letibot_transcript::testing::png(64, 64);
    a.set_clipboard(
        FakeClipboard::over(vec![Ok(Read::Png(png.clone())), Ok(Read::Png(png.clone()))]).shared(),
    );
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED));
    a.key(Key::PasteImage);
    assert!(a.clipboard_settled(SETTLED));
    assert_eq!(a.chips.len(), 2, "{:?}", a.input());
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    let rows = placeholder_rows(&screen);
    assert!(!rows.is_empty(), "no thumbnails:\n{}", screen.join("\n"));
    // Two blocks on the strip's first row: each block closes with its own SGR reset, so two
    // resets means two blocks side by side. (The row's placeholder characters are not one clean
    // run: the row mark is a diacritic on the first cell.)
    let first = &screen[rows[0]];
    assert_eq!(
        first.matches("\x1b[39m\x1b[59m").count(),
        2,
        "the two chips are not two blocks on one row: {first:?}"
    );
    let uploads = a.take_image_uploads();
    assert_eq!(
        uploads.len(),
        2,
        "the same file went once - an upload and a placement"
    );
    // Losing one chip keeps the picture: the other block still names the id.
    a.key(Key::Backspace);
    a.screen(100, 30);
    assert!(
        a.take_image_uploads().is_empty(),
        "the shared id was freed while a chip still draws it"
    );
}

/// A file that announces itself as a PNG and holds no picture is the text chip it always was,
/// and the head does not read it again every frame.
#[test]
fn a_picture_that_does_not_decode_stays_text() {
    let d = dir("broken");
    let path = d.join("not-a-picture.png");
    std::fs::write(
        &path,
        letibot_transcript::testing::png_header_only(640, 480),
    )
    .unwrap();
    let mut a = app();
    a.set_attachments_dir(d);
    a.key(Key::Paste(path.display().to_string()));
    assert_eq!(a.chips.len(), 1, "{:?}", a.input());
    assert_eq!(a.chips[0].attachment.kind, AttachmentKind::Image);
    a.set_proto(rano::term::Proto::Kitty);
    let screen = a.screen(100, 30);
    assert!(
        placeholder_rows(&screen).is_empty(),
        "a thumbnail was drawn for bytes that do not decode"
    );
    assert!(a.take_image_uploads().is_empty());
    // And the attempt is not repeated: the chip is remembered as one that has no thumbnail.
    let _ = a.screen(100, 30);
    assert!(a.take_image_uploads().is_empty());
}

/// The pane look at 80 and 200 columns. A capture shows the placeholder MARKS and never the
/// picture - a kitty terminal paints the image into those cells from the bytes it holds, and no
/// text capture carries that. With `CHIP_THUMB_DUMP=1` the frames print, which is as close to
/// looking at the pane as a headless test reaches.
#[test]
fn the_strip_at_80_and_200_columns() {
    for w in [80usize, 200] {
        let mut a = app();
        a.set_attachments_dir(dir(&format!("look-{w}")));
        a.set_clipboard(
            FakeClipboard::one(Ok(Read::Png(letibot_transcript::testing::png(320, 200)))).shared(),
        );
        a.key(Key::PasteImage);
        assert!(a.clipboard_settled(SETTLED));
        a.set_proto(rano::term::Proto::Kitty);
        let screen = a.screen(w, 24);
        let rows = placeholder_rows(&screen);
        assert!(
            !rows.is_empty(),
            "no strip at {w} columns:\n{}",
            screen.join("\n")
        );
        assert_eq!(rows.len(), 4, "the box is four rows tall at {w}: {rows:?}");
        if std::env::var("CHIP_THUMB_DUMP").is_ok() {
            for line in &screen {
                println!("{line}");
            }
            println!("=== {w} columns, {} rows ===", screen.len());
        }
    }
}
