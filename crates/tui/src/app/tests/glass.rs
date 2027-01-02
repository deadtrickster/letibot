//! The conversation's pictures against a terminal that keeps books: it reads the escape stream the
//! head writes, holds what it was sent, frees what an erase frees, and says whether every
//! placeholder cell on a frame has a picture behind it.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// A terminal's picture memory, as Ghostty keeps it.
#[derive(Default)]
struct FakeTerm {
    held: BTreeSet<u32>,
    placed: BTreeMap<u32, (u32, u32)>,
    transmits: usize,
    placements: usize,
}

impl FakeTerm {
    /// Draw one frame and read what the head wrote beside it.
    fn frame(&mut self, a: &mut App, (w, h): (usize, usize)) -> Vec<String> {
        let screen = a.screen(w, h);
        for bytes in a.take_image_uploads() {
            self.write(&bytes);
        }
        screen
    }

    fn write(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes)
            .replace("\x1bPtmux;", "")
            .replace("\x1b\x1b", "\x1b");
        for cmd in text.split("\x1b_G").skip(1) {
            let body = cmd.split("\x1b\\").next().unwrap_or_default();
            let head = body.split(';').next().unwrap_or_default();
            let keys: BTreeMap<&str, &str> = head
                .split(',')
                .filter_map(|kv| kv.split_once('='))
                .collect();
            let num = |k: &str| keys.get(k).and_then(|v| v.parse::<u32>().ok());
            // A later chunk of a transmission names no action.
            let (Some(action), Some(id)) = (keys.get("a"), num("i")) else {
                continue;
            };
            match *action {
                "t" => {
                    self.transmits += 1;
                    self.held.insert(id);
                }
                "p" => {
                    assert!(self.held.contains(&id), "placed a picture it never got");
                    assert_eq!(keys.get("U"), Some(&"1"), "not on placeholders: {head}");
                    self.placements += 1;
                    self.placed
                        .insert(id, (num("c").unwrap(), num("r").unwrap()));
                }
                "d" => {
                    self.placed.remove(&id);
                    if keys.get("d") == Some(&"I") {
                        self.held.remove(&id);
                    }
                }
                other => panic!("an action this head does not use: {other}"),
            }
        }
    }

    /// `CSI 2J`: Ghostty frees every picture that has no placement.
    fn erase(&mut self) {
        self.held.retain(|id| self.placed.contains_key(id));
    }

    /// Every picture the frame has cells for is held and placed, and nothing else is placed.
    fn assert_draws(&self, screen: &[String], what: &str) -> usize {
        let shown = crate::app::glass::placeholder_ids(screen);
        assert_eq!(
            shown,
            self.placed.keys().copied().collect(),
            "{what}: the cells on the frame and the placements differ"
        );
        assert!(shown.is_subset(&self.held), "{what}: placed, not held");
        shown.len()
    }
}

fn picture(w: u32, h: u32) -> TranscriptItem {
    let media = letibot_transcript::media::Media::of("shot.png", &png_header(w, h)).expect("a png");
    picture_of(media)
}

fn picture_of(media: letibot_transcript::media::Media) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: "c0".into(),
        name: "screen".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: "a screenshot".into(),
        edits: Vec::new(),
        origin: None,
        media: Some(media),
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// A picture whose row declares a very large decoded size; its bytes here are few.
fn huge(call: &str) -> TranscriptItem {
    let mut item = picture(300, 100);
    if let TranscriptItem::ToolResult { call_id, media, .. } = &mut item {
        *call_id = call.into();
        let m = media.as_mut().expect("a picture");
        (m.width, m.height) = (Some(9000), Some(3000));
    }
    item
}

fn a_kitty(proto: rano::term::Proto) -> App {
    let mut a = app();
    a.set_proto(proto);
    a
}

/// `n` operator rows, which push whatever is above them up.
fn fill(a: &mut App, seq: u64, n: u64) {
    for i in 0..n {
        let row = operator_row(&format!("filler {i}"));
        shell_row(a, seq + 2 * i, &format!("f{}", seq + i), "user", row);
    }
}

fn up(a: &mut App, term: &mut FakeTerm, size: (usize, usize)) -> Vec<String> {
    for _ in 0..200 {
        a.key(Key::PageUp);
        let screen = term.frame(a, size);
        if placeholders(&screen) > 0 {
            return screen;
        }
    }
    panic!("scrolling up never reached the picture");
}

/// A row still waiting for its body sits above the picture's while a turn streams under both. The
/// picture is sent on its first frame and stays placed through every frame of the stream.
#[test]
fn a_picture_above_the_live_area_stays_placed_while_a_turn_streams() {
    for proto in [
        rano::term::Proto::Kitty,
        rano::term::Proto::KittyPassthrough,
    ] {
        for size in [(80, 60), (200, 60)] {
            let mut a = a_kitty(proto);
            let mut term = FakeTerm::default();
            a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
            a.apply(ServerFrame::Event(env(
                2,
                testing::appended("late", "user"),
            )));
            shell_row(&mut a, 3, "shot", "tool_result", picture(300, 100));
            for i in 0..50 {
                let line = format!("line {i} of the reply\n\n");
                a.apply(ServerFrame::Event(env(
                    10 + i,
                    testing::delta("t1", if i % 5 == 0 { &line } else { "word " }),
                )));
                let screen = term.frame(&mut a, size);
                let n = term.assert_draws(&screen, &format!("{size:?} frame {i}"));
                assert_eq!(n, 1, "{size:?} frame {i}: {screen:#?}");
            }
            assert_eq!(
                (term.transmits, term.placements),
                (1, 1),
                "{size:?}: a stream that kept the picture on screen wrote it again"
            );
        }
    }
}

/// Scrolled off, the placement goes and the bytes stay; scrolled back, the cells at their new rows
/// get a placement again and no byte is sent twice. The frames after it change other rows only.
#[test]
fn a_picture_scrolled_away_and_back_is_placed_again_and_not_sent_again() {
    for size in [(80, 40), (200, 40)] {
        let mut a = a_kitty(rano::term::Proto::Kitty);
        let mut term = FakeTerm::default();
        shell_row(&mut a, 1, "shot", "tool_result", picture(300, 100));
        let screen = term.frame(&mut a, size);
        assert_eq!(term.assert_draws(&screen, "first"), 1);

        fill(&mut a, 10, 60);
        let screen = term.frame(&mut a, size);
        assert_eq!(placeholders(&screen), 0, "the fixture did not scroll it");
        assert_eq!(term.assert_draws(&screen, "scrolled off"), 0);
        assert_eq!(term.held.len(), 1, "the bytes went with the placement");

        let screen = up(&mut a, &mut term, size);
        assert_eq!(term.assert_draws(&screen, "scrolled back"), 1);
        assert_eq!((term.transmits, term.placements), (1, 2), "{size:?}");

        // A partial redraw: a turn streams under the view, and the picture's rows do not change.
        a.apply(ServerFrame::Event(env(500, testing::turn_started("t1"))));
        for i in 0..10 {
            a.apply(ServerFrame::Event(env(
                501 + i,
                testing::delta("t1", "word "),
            )));
            let screen = term.frame(&mut a, size);
            assert_eq!(term.assert_draws(&screen, "partial redraw"), 1);
        }
        assert_eq!((term.transmits, term.placements), (1, 2), "{size:?}");
    }
}

/// Rows that enter above the ones already drawn, and a list whose rows all changed id at the same
/// length, are pictures like any other.
#[test]
fn a_picture_spliced_in_above_or_renamed_is_sent() {
    let size = (100, 60);
    let mut a = a_kitty(rano::term::Proto::Kitty);
    let mut term = FakeTerm::default();
    fill(&mut a, 1, 3);
    term.frame(&mut a, size);

    let mut row = a.items[0].clone();
    row.item_id = "older".into();
    row.kind = "tool_result".into();
    row.item = Some(picture(300, 100));
    a.items.insert(0, row);
    a.invalidate_history();
    let screen = term.frame(&mut a, size);
    assert_eq!(term.assert_draws(&screen, "spliced"), 1, "{screen:#?}");

    a.items[0].item_id = "forked".into();
    a.invalidate_history();
    let screen = term.frame(&mut a, size);
    assert_eq!(term.assert_draws(&screen, "renamed"), 1, "{screen:#?}");
    assert_eq!(term.transmits, 2, "a new id is a new picture");
}

/// A picture whose bytes are not on this box yet has cells and nothing to send. It is sent on the
/// frame that finds them.
#[test]
fn a_picture_whose_bytes_land_late_is_sent_when_they_do() {
    let size = (100, 40);
    let png = png_header(300, 100);
    let root = std::env::temp_dir().join(format!("tui-late-picture-{}", std::process::id()));
    let elsewhere = root.join("elsewhere");
    let blob = letibot_blob::Store::open(&elsewhere)
        .put(&png, Default::default())
        .unwrap()
        .id;
    let here = root.join("here");
    letibot_transcript::blob::register_root(&here);
    let mut media = letibot_transcript::media::Media::of("shot.png", &png).expect("a png");
    media.data_ref = String::new();
    media.blob = Some(blob);

    let mut a = a_kitty(rano::term::Proto::Kitty);
    let mut term = FakeTerm::default();
    shell_row(&mut a, 1, "shot", "tool_result", picture_of(media));
    let screen = term.frame(&mut a, size);
    assert!(placeholders(&screen) > 0, "no cells: {screen:#?}");
    assert_eq!(term.transmits, 0, "there was nothing to send");

    letibot_blob::Store::open(&here)
        .put(&png, Default::default())
        .unwrap();
    let screen = term.frame(&mut a, size);
    assert_eq!(term.assert_draws(&screen, "the bytes landed"), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// A resize erases the screen, which frees a picture that is off it: scrolled back to, it is sent
/// again. One that is on the screen keeps its bytes and is placed at the new box.
#[test]
fn a_resize_keeps_the_picture_on_screen_and_resends_the_one_that_was_off_it() {
    let mut a = a_kitty(rano::term::Proto::Kitty);
    let mut term = FakeTerm::default();
    shell_row(&mut a, 1, "shot", "tool_result", picture(300, 100));
    let screen = term.frame(&mut a, (100, 40));
    term.assert_draws(&screen, "first");

    term.erase();
    let screen = term.frame(&mut a, (80, 40));
    assert_eq!(term.assert_draws(&screen, "resized"), 1);
    assert_eq!((term.transmits, term.placements), (1, 2));

    fill(&mut a, 10, 60);
    term.frame(&mut a, (80, 40));
    term.erase();
    term.frame(&mut a, (100, 40));
    assert!(term.held.is_empty(), "the erase frees what is not placed");
    let screen = up(&mut a, &mut term, (100, 40));
    assert_eq!(term.assert_draws(&screen, "back after a resize"), 1);
    assert_eq!(term.transmits, 2);
}

/// Ctrl-L is what a person presses at a wrong screen, so it sends what the frame shows again - to
/// a terminal that may hold nothing, which is a tmux client that has just attached.
#[test]
fn ctrl_l_sends_the_pictures_on_screen_again() {
    let size = (100, 40);
    let mut a = a_kitty(rano::term::Proto::KittyPassthrough);
    shell_row(&mut a, 1, "shot", "tool_result", picture(300, 100));
    FakeTerm::default().frame(&mut a, size);

    let mut other = FakeTerm::default();
    a.key(Key::CtrlL);
    assert!(a.take_repaint());
    let screen = other.frame(&mut a, size);
    assert_eq!(other.assert_draws(&screen, "after ctrl-l"), 1);
}

/// Two pictures past what the head lets a terminal hold: the one off the screen is freed by the
/// head, not by the terminal behind its back, and is sent again when it is scrolled to.
#[test]
fn a_picture_freed_for_room_is_sent_again_when_it_is_shown() {
    let size = (100, 40);
    let mut a = a_kitty(rano::term::Proto::Kitty);
    let mut term = FakeTerm::default();
    shell_row(&mut a, 1, "one", "tool_result", huge("c0"));
    term.frame(&mut a, size);
    fill(&mut a, 10, 60);
    term.frame(&mut a, size);
    let two = huge("c1");
    shell_row(&mut a, 300, "two", "tool_result", two);
    let screen = term.frame(&mut a, size);
    let shown = term.assert_draws(&screen, "the second");
    assert_eq!(shown, 1, "{screen:#?}");
    assert_eq!(term.held.len(), 1, "both are held, past the bound");

    fill(&mut a, 400, 60);
    term.frame(&mut a, size);
    let screen = up(&mut a, &mut term, size);
    assert_eq!(term.assert_draws(&screen, "the second again"), 1);
    assert_eq!(term.transmits, 2, "the second was never freed");
    // Past the second, up to the first.
    loop {
        a.key(Key::PageUp);
        if placeholders(&term.frame(&mut a, size)) == 0 {
            break;
        }
    }
    let screen = up(&mut a, &mut term, size);
    assert_eq!(term.assert_draws(&screen, "the first again"), 1);
    assert_eq!(term.transmits, 3);
}

/// The id is the foreground in force at the cell, whatever else shares its escape or its line.
#[test]
fn placeholder_ids_are_read_off_the_foreground() {
    let cell = '\u{10EEEE}';
    let frame = vec![
        format!("\x1b[1;38;2;0;1;2;58;2;0;0;1m{cell}{cell}\x1b[39m \x1b[38;2;0;0;9m{cell}\x1b[0m"),
        format!("\x1b[38;2;7;7;7mwords\x1b[0m{cell}"),
        format!("\x1b[38;2;0;0;5m\x1b[48;5;3m\x1b[2K{cell}"),
    ];
    let ids: Vec<u32> = crate::app::glass::placeholder_ids(&frame)
        .into_iter()
        .collect();
    assert_eq!(ids, vec![5, 9, 258]);
}
