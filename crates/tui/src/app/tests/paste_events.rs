//! Pasting off the terminal's own clipboard (OSC 5522): the listing, the read it asks for, and
//! what lands. The listing's bytes are the ones a tmux 3.6 pane read on lab2x1.

use super::*;
use rano::term::{ClipRead, decode};
use std::time::{Duration, Instant};

/// Recorded: the mode report, then a paste event offering `image/png text/plain`, pw `secret`.
const RECORDED: &[u8] = include_bytes!("data/paste-5522-tmux.bin");

fn b64(b: &[u8]) -> String {
    rano::term::terminal::base64(b)
}

/// A paste event as Ghostty 1.4 writes it, for these types.
fn offer(types: &str) -> Vec<u8> {
    let list = b64(format!("{types}\n").as_bytes());
    format!(
        "\x1b]5522;type=read:status=OK:pw=b3Rw\x1b\\\
         \x1b]5522;type=read:status=DATA:mime=Lg==:pw=b3Rw;{list}\x1b\\\
         \x1b]5522;type=read:status=DONE:pw=b3Rw\x1b\\"
    )
    .into_bytes()
}

/// The answer to `read`, in the protocol's 4096-byte chunks.
fn answer(read: &ClipRead, data: &[u8]) -> Vec<u8> {
    let (id, mime) = (&read.id, b64(read.mime.as_bytes()));
    let mut out = format!("\x1b]5522;type=read:status=OK:id={id}\x1b\\").into_bytes();
    for chunk in data.chunks(4096) {
        let data = b64(chunk);
        out.extend(
            format!("\x1b]5522;type=read:status=DATA:id={id}:mime={mime};{data}\x1b\\").bytes(),
        );
    }
    out.extend(format!("\x1b]5522;type=read:status=DONE:id={id}\x1b\\").bytes());
    out
}

/// One terminal read, through the loop's own door and into the keys.
fn arrives(a: &mut App, bytes: &[u8]) {
    for k in a.route(decode(bytes)).0 {
        a.key(k);
    }
}

fn one_read(a: &mut App) -> ClipRead {
    let mut reads = a.take_clip_reads();
    assert_eq!(reads.len(), 1, "one read for one paste: {reads:?}");
    reads.remove(0)
}

/// A head whose pictures go to a directory of the test process's own.
fn head() -> App {
    app()
}

#[test]
fn a_recorded_listing_with_a_picture_is_read_with_its_password_and_becomes_a_chip() {
    let mut a = head();
    arrives(&mut a, RECORDED);
    let read = one_read(&mut a);
    assert_eq!(read.mime, "image/png");
    assert_eq!(read.pw.as_deref(), Some("c2VjcmV0"));
    assert_eq!(a.input(), "", "nothing of the listing was typed");
    let png = letibot_transcript::testing::png(200, 200);
    arrives(&mut a, &answer(&read, &png));
    assert!(
        a.input().starts_with("[image 1 · png · "),
        "{:?}",
        a.input()
    );
    let saved = std::fs::read(&a.chips[0].attachment.path).expect("the saved picture");
    assert_eq!(saved, png);
    assert!(a.clipboard_job.is_none(), "this box's clipboard was read");
}

/// The answer arrives over many reads of the terminal, and what is typed meanwhile is typed.
#[test]
fn a_picture_in_chunks_is_reassembled_while_the_person_types() {
    let mut a = head();
    arrives(&mut a, &offer("image/tiff image/jpeg image/png text/html"));
    let read = one_read(&mut a);
    assert_eq!(read.mime, "image/png", "PNG before JPEG");
    // A header, 300 KB of noise a decoder skips past, and the end: many chunks, still a whole PNG.
    let png = letibot_transcript::testing::png(700, 700);
    let bytes = answer(&read, &png);
    let mut packets: Vec<&[u8]> = Vec::new();
    let mut rest = &bytes[..];
    while let Some(at) = rest.windows(2).position(|w| w == b"\x1b\\") {
        packets.push(&rest[..at + 2]);
        rest = &rest[at + 2..];
    }
    let last = packets.pop().expect("the end");
    for p in packets {
        arrives(&mut a, p);
    }
    arrives(&mut a, b"hi");
    assert_eq!(a.input(), "hi");
    arrives(&mut a, last);
    assert!(
        a.input().starts_with("hi [image 1 · png · "),
        "{:?}",
        a.input()
    );
    let saved = std::fs::read(&a.chips[0].attachment.path).expect("the saved picture");
    assert_eq!(saved, png);
}

#[test]
fn a_jpeg_is_taken_when_there_is_no_png_and_saved_as_one() {
    let mut a = head();
    arrives(&mut a, &offer("text/plain image/jpeg"));
    let read = one_read(&mut a);
    assert_eq!(read.mime, "image/jpeg");
    arrives(
        &mut a,
        &answer(&read, &letibot_transcript::testing::jpeg(8, 8)),
    );
    assert!(
        a.input().starts_with("[image 1 · jpeg · "),
        "{:?}",
        a.input()
    );
    assert!(a.chips[0].attachment.path.ends_with(".jpg"));
}

/// Text is the paste it always was, and an Enter pressed before it arrived waits behind it.
#[test]
fn text_goes_the_paste_way_and_what_was_typed_after_it_stays_after_it() {
    let mut a = head();
    arrives(&mut a, &offer("text/plain text/html"));
    let read = one_read(&mut a);
    assert_eq!(read.mime, "text/plain");
    arrives(&mut a, b"!");
    assert_eq!(a.input(), "", "the key overtook the paste");
    arrives(&mut a, &answer(&read, "one\ntwo \x1b[201~é".as_bytes()));
    assert_eq!(a.input(), "one\ntwo  [201~é!");
    assert!(a.chips.is_empty());
}

#[test]
fn two_pastes_in_a_row_land_in_their_order() {
    let mut a = head();
    arrives(&mut a, &offer("text/plain"));
    let first = one_read(&mut a);
    arrives(&mut a, b" ");
    arrives(&mut a, &offer("text/plain"));
    assert!(a.take_clip_reads().is_empty(), "one read at a time");
    arrives(&mut a, &answer(&first, b"first"));
    let second = one_read(&mut a);
    assert_ne!(first.id, second.id);
    arrives(&mut a, &answer(&second, b"second"));
    assert_eq!(a.input(), "first second");
}

/// A card's field takes text: the picture beside it is not dropped into the composer behind it.
#[test]
fn a_field_that_takes_text_is_given_the_text() {
    let mut a = head();
    a.key(Key::CtrlF);
    assert!(a.find.is_some(), "the premise: the find bar is open");
    arrives(&mut a, &offer("image/png text/plain"));
    let read = one_read(&mut a);
    assert_eq!(read.mime, "text/plain");
    arrives(&mut a, &answer(&read, b"needle"));
    assert_eq!(a.find.as_ref().expect("open").query, "needle");
    assert_eq!(a.input(), "");
}

#[test]
fn a_refusal_a_silence_and_a_flood_each_say_so_and_let_the_keys_go() {
    let mut a = head();
    arrives(&mut a, &offer("text/plain"));
    let read = one_read(&mut a);
    arrives(&mut a, b"x");
    let refused = format!("\x1b]5522;type=read:status=EPERM:id={}\x1b\\", read.id);
    arrives(&mut a, refused.as_bytes());
    assert_eq!(a.input(), "x");
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("EPERM"), "{said}");

    arrives(&mut a, &offer("text/plain"));
    let read = one_read(&mut a);
    arrives(&mut a, b"y");
    let later = Instant::now() + Duration::from_secs(4);
    for e in a.follow_paste_events(Vec::new(), later) {
        if let Some(k) = crate::app::key_of(e) {
            a.key(k);
        }
    }
    assert_eq!(a.input(), "xy");
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("stopped sending"), "{said}");
    // The late answer is nobody's.
    arrives(&mut a, &answer(&read, b"late"));
    assert_eq!(a.input(), "xy");

    arrives(&mut a, &offer("image/png"));
    let read = one_read(&mut a);
    let chunk = vec![0u8; 1024 * 1024];
    let packet = |status: &str, data: &[u8]| {
        rano::term::Event::Clipboard(rano::term::ClipPacket {
            status: match status {
                "DATA" => rano::term::ClipStatus::Data,
                _ => rano::term::ClipStatus::Done,
            },
            mime: Some("image/png".into()),
            pw: None,
            id: Some(read.id.clone()),
            primary: false,
            data: data.to_vec(),
        })
    };
    for _ in 0..33 {
        a.route(vec![packet("DATA", &chunk)]);
    }
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("more than 32.0 MiB"), "{said}");
    a.route(vec![packet("DONE", b"")]);
    assert!(a.chips.is_empty());
}

#[test]
fn a_clipboard_with_nothing_to_take_is_named_and_not_read() {
    for (types, said) in [
        ("image/tiff", "a picture as image/tiff"),
        ("application/pdf", "application/pdf, not a picture"),
        ("", "the clipboard is empty"),
    ] {
        let mut a = head();
        arrives(&mut a, &offer(types));
        assert!(a.take_clip_reads().is_empty(), "{types}");
        let notice = a.notice.clone().unwrap_or_default();
        assert!(notice.contains(said), "{types}: {notice}");
    }
}

/// A terminal without the protocol still sends the empty paste, and that still reads this box -
/// saying, when tmux is what stands between, what would change it.
#[test]
fn an_empty_paste_is_what_it_was_and_names_the_tmux_option_in_the_way() {
    use crate::app::attachments::FakeClipboard;
    for focus_off in [false, true] {
        let mut a = head();
        a.set_features(rano::term::Features {
            tmux_focus_off: focus_off,
            ..Default::default()
        });
        a.set_clipboard(FakeClipboard::one(Err("no clipboard reader".into())).shared());
        arrives(&mut a, b"\x1b[200~\x1b[201~");
        assert!(a.clipboard_settled(Duration::from_secs(10)));
        let said = a.notice.clone().unwrap_or_default();
        assert!(said.starts_with("no clipboard reader"), "{said}");
        assert_eq!(said.contains("focus-events on"), focus_off, "{said}");
    }
}

/// A `!term` program is sent the text as the bracketed paste a terminal would have sent it, in
/// front of the Enter pressed while it was on its way.
#[test]
fn a_program_in_a_pane_gets_the_bracketed_paste_ahead_of_the_enter_after_it() {
    let mut a = head();
    let _ = a.screen(80, 24);
    typed(&mut a, "!term mc");
    a.key(Key::Enter).expect("the pane opens");
    assert!(a.pane_open());
    a.route(decode(&offer("image/png text/plain")));
    assert!(a.pane_bytes(Vec::new()).is_empty());
    let read = one_read(&mut a);
    assert_eq!(read.mime, "text/plain", "a program takes no chip");
    a.route(decode(b"\r"));
    assert!(a.pane_bytes(b"\r".to_vec()).is_empty(), "held");
    a.route(decode(&answer(&read, b"ls")));
    assert_eq!(a.pane_bytes(Vec::new()), b"\x1b[200~ls\x1b[201~\r");
    a.route(decode(b"q"));
    assert_eq!(a.pane_bytes(b"q".to_vec()), b"q");
}

/// A listing that lost its end does not swallow the answer to the read before it.
#[test]
fn a_listing_cut_off_halfway_does_not_lose_the_read_in_flight() {
    let mut a = head();
    arrives(&mut a, &offer("text/plain"));
    let read = one_read(&mut a);
    arrives(&mut a, b"\x1b]5522;type=read:status=OK:pw=b3Rw\x1b\\");
    arrives(&mut a, &answer(&read, b"words"));
    assert_eq!(a.input(), "words");
}
