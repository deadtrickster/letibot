//! The picture viewer: the popup a thumbnail opens into, read whole. Three things the operator's
//! first look at a pasted screenshot found: a picture larger than its pane, a press for every layer
//! hidden under it, and a thumbnail blank afterwards.

use super::*;

/// The placeholder a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The operator's screenshot in the shape he pasted it, 16:10, at a tenth of its width: the cell
/// box is cut from the shape (`rano::term::graphics::image_cells`), and the fixture stays small.
const SCREENSHOT: (u32, u32) = (320, 200);

/// The operator's row as the daemon stores it: their words with the chip in them, and the picture
/// beside them as an `Image` part. The row's id is this file's own: the registry the renderer reads
/// a row's picture from is one map for the whole process, so two tests naming a row alike mix them.
fn a_prompt_with_a_picture() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("viewer.0", "user"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "viewer.0".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "what is this? [image 1 · png · 250 KiB]".into(),
                    },
                    UserPart::Image {
                        media_type: "image/png".into(),
                        data_ref: format!(
                            "data:image/png;base64,{}",
                            letibot_transcript::media::encode_base64(&png_header(
                                SCREENSHOT.0,
                                SCREENSHOT.1,
                            ))
                        ),
                    },
                ],
            }),
        },
    )));
    a
}

/// A terminal that draws pictures, its frame drawn and the thumbnail's upload taken: the state
/// the operator clicks from.
fn a_kitty_terminal_with_the_screenshot(w: usize, h: usize) -> App {
    let mut a = a_prompt_with_a_picture();
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(w, h);
    let _ = a.take_image_uploads();
    a
}

/// The rows the screen draws a picture's placeholders on, top to bottom.
fn thumbnail_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

/// Open the picture by a click on its thumbnail, as the operator did, and return the frame after.
fn click_the_thumbnail(a: &mut App, w: usize, h: usize) -> Vec<String> {
    let screen = a.screen(w, h);
    let first = *thumbnail_rows(&screen)
        .first()
        .unwrap_or_else(|| panic!("no thumbnail on the screen:\n{}", screen.join("\n")));
    a.key(Key::Click {
        x: 3,
        y: first as u16,
    });
    let screen = a.screen(w, h);
    assert!(
        matches!(
            a.diff_popup.as_ref().map(|p| &p.body),
            Some(crate::app::diff_popup::PopupBody::Picture { .. })
        ),
        "the click opened no picture:\n{}",
        screen.join("\n")
    );
    screen
}

/// The viewer's pane, read off its own edges: the columns between the two the body sits in from
/// each side, and the rows between the edges.
fn pane(screen: &[String]) -> (usize, usize) {
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .expect("the popup's top edge");
    let bottom = top
        + screen[top..]
            .iter()
            .position(|l| l.contains('╰'))
            .expect("the popup's bottom edge");
    let edge: Vec<char> = screen[top].chars().collect();
    let left = edge.iter().position(|c| *c == '╭').unwrap();
    let right = edge.iter().rposition(|c| *c == '╮').unwrap();
    (right - left - 3, bottom - top - 1)
}

/// The bytes the head has for the terminal since the last look, as the text they spell.
fn words(a: &mut App) -> Vec<String> {
    a.take_image_uploads()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

/// The last placement among `told`, as `(columns, rows)`: the box the terminal scales the
/// picture into, and the one its placeholder rows are a window on.
fn placed(told: &[String]) -> Option<(usize, usize)> {
    let last = told.iter().rev().find(|w| w.contains("a=p,U=1"))?;
    let n = |key: &str| last.split(key).nth(1)?.split(',').next()?.parse().ok();
    Some((n("c=")?, n("r=")?))
}

/// The columns of the picture a row draws: its placeholders, the first row's.
fn drawn_columns(screen: &[String]) -> usize {
    screen
        .iter()
        .find(|l| l.contains(PLACEHOLDER))
        .map(|l| l.matches(PLACEHOLDER).count())
        .unwrap_or(0)
}

/// Whether a box of `cols` by `rows` cells keeps a `w` by `h` picture's shape to within a cell: a
/// cell is twice as tall as it is wide, so `cols` stands to `2·rows` as `w` stands to `h`.
fn keeps_shape(cols: usize, rows: usize, w: u32, h: u32) -> bool {
    let (c, r, w, h) = (cols as i64, rows as i64, w as i64, h as i64);
    (c * h - 2 * r * w).abs() <= (2 * w).max(h)
}

/// The operator's screenshot is taller in cells than the pane: placed at the width-only box, the
/// pane's bottom edge cut it. Fitted, the box is inside the pane both ways and as tall as it, the
/// whole of it is on the screen, its shape kept to within a cell, and its edge offers no paging.
#[test]
fn a_picture_taller_than_the_pane_is_fitted_to_it() {
    let (w, h) = (100, 26);
    let mut a = a_kitty_terminal_with_the_screenshot(w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let (cols, rows) = placed(&words(&mut a)).expect("the picture was not placed");
    assert!(
        cols <= pane_cols && rows <= pane_rows,
        "the picture was placed {cols}×{rows} in a pane {pane_cols}×{pane_rows}"
    );
    assert_eq!(
        thumbnail_rows(&screen).len(),
        rows,
        "the pane cut the picture:\n{}",
        screen.join("\n")
    );
    assert_eq!(
        rows, pane_rows,
        "a picture taller than the pane is left smaller than the pane holds"
    );
    assert!(
        keeps_shape(cols, rows, SCREENSHOT.0, SCREENSHOT.1),
        "{cols}×{rows} cells is not a {}×{} picture's shape",
        SCREENSHOT.0,
        SCREENSHOT.1
    );
    // A fitted picture has nothing to page through, and its edge says only how to leave it.
    let edge = screen
        .iter()
        .skip_while(|l| !l.contains('╭'))
        .find(|l| l.contains('╰'))
        .expect("the popup's bottom edge");
    assert!(
        edge.contains("esc closes") && !edge.contains("pgup"),
        "the picture's edge offers paging: {edge}"
    );
}

/// A pane narrower than the twenty columns rano's box floors at took the floor and ran past its
/// own edge: the pane's width is the box's.
#[test]
fn a_pane_narrower_than_the_floor_is_the_box() {
    let (w, h) = (22, 30);
    let mut a = a_kitty_terminal_with_the_screenshot(w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, _) = pane(&screen);
    assert!(
        drawn_columns(&screen) <= pane_cols,
        "the picture is drawn {} columns wide in a pane {pane_cols} columns wide:\n{}",
        drawn_columns(&screen),
        screen.join("\n")
    );
}

/// The fit on its own numbers: rano's box while the height has room, as many columns as the height
/// leaves once it has not, the pane over rano's twenty-column floor, and rano's guess for a picture
/// whose header gave no size.
#[test]
fn picture_cells_is_ranos_box_narrowed_to_the_pane() {
    let shot = (Some(320), Some(200));
    assert_eq!(App::picture_cells(shot, 92, 30), (73, 23));
    assert_eq!(App::picture_cells(shot, 92, 18), (57, 18));
    assert_eq!(App::picture_cells(shot, 18, 30), (18, 6));
    assert_eq!(App::picture_cells(shot, 92, 0), (0, 0));
    assert_eq!(App::picture_cells((None, None), 92, 30), (73, 21));
    assert_eq!(App::picture_cells((None, None), 92, 6), (20, 6));
}

/// The fit follows the pane. A shorter terminal under an open viewer fits the picture again: laid
/// out for the height it had, the box stayed and the pane's edge cut it.
#[test]
fn a_shorter_terminal_fits_the_open_picture_again() {
    let mut a = a_kitty_terminal_with_the_screenshot(100, 40);
    let _ = click_the_thumbnail(&mut a, 100, 40);
    let _ = words(&mut a);
    let screen = a.screen(100, 20);
    let (_, pane_rows) = pane(&screen);
    let (_, rows) = placed(&words(&mut a)).expect("a shorter pane placed the picture again");
    assert!(
        rows <= pane_rows,
        "the picture stayed {rows} rows in a pane {pane_rows} rows tall"
    );
}

/// A wider one: the thumbnail's own re-placement on a width change would put the viewer's picture
/// back at its thumbnail's box under the viewer's rows. The viewer holds the picture while it is
/// open, and nothing is said for it.
#[test]
fn a_wider_terminal_leaves_the_viewers_picture_to_the_viewer() {
    let mut a = a_kitty_terminal_with_the_screenshot(100, 26);
    let _ = click_the_thumbnail(&mut a, 100, 26);
    let _ = words(&mut a);
    let _ = a.screen(120, 26);
    let (_, cols, rows, _) = crate::ui::render::user_picture_box("viewer.0", 1, a.cfg.width)
        .expect("the row's picture is registered");
    let thumb = format!("c={cols},r={rows},");
    let told = words(&mut a);
    assert!(
        told.iter().all(|b| !b.contains(&thumb)),
        "the thumbnail's box was placed under the viewer: {told:?}"
    );
}
