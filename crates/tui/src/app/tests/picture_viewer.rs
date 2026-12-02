//! The picture viewer: the popup a thumbnail opens into, read whole. Three things the operator's
//! first look at a pasted screenshot found: a picture larger than its pane, a press for every layer
//! hidden under it, and a thumbnail blank afterwards.

use super::*;
use crate::app::diff_popup::PopupBody;

/// The placeholder a kitty terminal replaces with a slice of the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The operator's screenshot in the shape he pasted it, 16:10, at a tenth of its width: the cell
/// box is cut from the shape (`rano::term::graphics::image_cells`), and the fixture stays small.
const SCREENSHOT: (u32, u32) = (320, 200);

/// The operator's row as the daemon stores it, under `item_id`, holding `png`: their words with the
/// chip in them, and the picture beside them as an `Image` part. The id is the caller's because the
/// registry the renderer reads a row's picture from is one map for the whole process: two tests
/// naming a row alike mix their pictures.
fn a_prompt_with_picture(item_id: &str, png: Vec<u8>) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended(item_id, "user"),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: item_id.into(),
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
                            letibot_transcript::media::encode_base64(&png)
                        ),
                    },
                ],
            }),
        },
    )));
    a
}

fn a_prompt_with_a_picture() -> App {
    a_prompt_with_picture("viewer.0", png_header(SCREENSHOT.0, SCREENSHOT.1))
}

/// A terminal that draws pictures, its frame drawn and the thumbnail's upload taken: the state
/// the operator clicks from.
fn a_kitty_terminal(item_id: &str, png: Vec<u8>, w: usize, h: usize) -> App {
    let mut a = a_prompt_with_picture(item_id, png);
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(w, h);
    let _ = a.take_image_uploads();
    a
}

fn a_kitty_terminal_with_the_screenshot(w: usize, h: usize) -> App {
    a_kitty_terminal("viewer.0", png_header(SCREENSHOT.0, SCREENSHOT.1), w, h)
}

/// The operators own frame, 3726×812, as the bytes a fixture can afford: its IHDR and no pixels.
/// `testing::png` stores pixels uncompressed, so the real one is 12 MB, and a picture that size is
/// a row this head lets go - the box is cut from the header alone, which is what is under test.
fn the_operators_screenshot() -> Vec<u8> {
    letibot_transcript::testing::png_header_only(3726, 812)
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

/// Where a picture is DRAWN on a frame, read off its own placeholders: the screen row and column of
/// the first one, and the box it fills. The rows carry the placeholder id's truecolor, so the
/// columns are counted on the cells and not on the bytes.
fn drawn_box(screen: &[String]) -> Option<(usize, usize, usize, usize)> {
    let (row, line) = screen
        .iter()
        .enumerate()
        .find(|(_, l)| l.contains(PLACEHOLDER))?;
    let cells = crate::app::keyhints::cells(line);
    let col = cells.iter().position(|c| *c == PLACEHOLDER)?;
    let cols = cells.iter().filter(|c| **c == PLACEHOLDER).count();
    let rows = screen.iter().filter(|l| l.contains(PLACEHOLDER)).count();
    Some((row, col, cols, rows))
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

/// The fit on its own numbers: the pane's width at the picture's shape, as many columns as the
/// pane's height leaves once the shape is taller than that, a pane narrower than the box, and
/// rano's guess for a picture whose header gave no size.
#[test]
fn picture_cells_is_the_panes_box_and_not_the_thumbnails() {
    let shot = (Some(320), Some(200));
    // 92 columns and 30 rows: the pane's width, and the 29 rows 16:10 takes at it. The thumbnail's
    // own box at the same frame is rano's 46 - half of it - so the two are not one number.
    assert_eq!(App::picture_cells(shot, 92, 30), (92, 29));
    assert_eq!(App::picture_cells(shot, 92, 18), (57, 18));
    assert_eq!(App::picture_cells(shot, 18, 30), (18, 6));
    assert_eq!(App::picture_cells(shot, 92, 0), (0, 0));
    // A header with no size: rano's ten columns to three rows, over the pane.
    assert_eq!(App::picture_cells((None, None), 92, 30), (92, 27));
    assert_eq!(App::picture_cells((None, None), 92, 6), (20, 6));
}

/// The operator's own picture, 3726×812, in a pane wider than the eighty columns `image_box` cuts a
/// thumbnail at: the viewer draws the PANE's box - the width it has and the rows the shape takes at
/// it - and not the thumbnail's, which is what it drew (an 80×9 box in the corner of a 180-column
/// pane, the size the conversation already showed the picture).
#[test]
fn a_wide_panes_viewer_fills_it_instead_of_the_thumbnails_box() {
    let (w, h) = (180, 50);
    let shot = (3726, 812);
    let mut a = a_kitty_terminal("viewer.wide", the_operators_screenshot(), w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let told = words(&mut a);
    // At the thumbnail's own box nothing is placed: that is the box the terminal already holds, and
    // a viewer that computes it says nothing and leaves the picture the size it was.
    let (cols, rows) =
        placed(&told).unwrap_or_else(|| panic!("the viewer placed no box of its own: {told:?}"));
    assert_eq!(
        (cols as u32, rows as u32),
        App::picture_cells((Some(shot.0), Some(shot.1)), pane_cols, pane_rows),
        "the viewer placed a box the fit did not compute"
    );
    assert_eq!(cols, pane_cols, "the viewer left the pane's width unused");
    assert!(
        rows <= pane_rows,
        "the picture was placed {cols}×{rows} in a pane {pane_cols}×{pane_rows}"
    );
    assert!(
        keeps_shape(cols, rows, shot.0, shot.1),
        "{cols}×{rows} cells is not a {}×{} picture's shape",
        shot.0,
        shot.1
    );
    // What the frame DREW is that box, not a smaller one inside it.
    let (_, _, drawn_cols, drawn) = drawn_box(&screen).expect("no picture on the frame");
    assert_eq!(
        (drawn_cols, drawn),
        (cols, rows),
        "the rows draw {drawn_cols}×{drawn} placeholders for a {cols}×{rows} placement"
    );
    // And not the thumbnail's box, which is the box this viewer used to draw.
    let (_, tcols, trows, _) = crate::ui::render::user_picture_box("viewer.wide", 1, a.cfg.width)
        .expect("the row's picture is registered");
    assert_ne!(
        (cols, rows),
        (tcols as usize, trows as usize),
        "the viewer drew the thumbnail's own box ({tcols}×{trows}), not the pane's"
    );
}

/// A picture whose pixels are SMALLER than the pane's cells still fills the box: a cell's size in
/// pixels is not a number this head has, so opening a picture is seeing it as large as the pane
/// holds, not at the card's span it came from.
#[test]
fn a_small_pictures_viewer_fills_the_box_and_not_the_cards_span() {
    let (w, h) = (180, 50);
    let shot = (400, 100);
    let mut a = a_kitty_terminal("viewer.small", png_header(shot.0, shot.1), w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let told = words(&mut a);
    let (cols, rows) =
        placed(&told).unwrap_or_else(|| panic!("the viewer placed no box of its own: {told:?}"));
    assert_eq!(
        (cols as u32, rows as u32),
        App::picture_cells((Some(shot.0), Some(shot.1)), pane_cols, pane_rows),
        "the viewer placed a box the fit did not compute"
    );
    assert_eq!(
        cols, pane_cols,
        "a small picture did not fill the pane's width"
    );
    let (_, _, drawn_cols, drawn) = drawn_box(&screen).expect("no picture on the frame");
    assert_eq!((drawn_cols, drawn), (cols, rows));
    let (_, tcols, trows, _) = crate::ui::render::user_picture_box("viewer.small", 1, a.cfg.width)
        .expect("the row's picture is registered");
    assert!(
        cols > tcols as usize && rows > trows as usize,
        "the viewer is {cols}×{rows} where the card's own box is {tcols}×{trows}"
    );
}

/// The viewer's origin is the viewer's: the picture's first placeholder is the popup's first body
/// row and two cells in from its left edge, never the card's row and column in the conversation it
/// was opened from.
#[test]
fn the_viewers_picture_stands_at_the_viewers_origin_and_not_the_cards() {
    let (w, h) = (180, 50);
    let mut a = a_kitty_terminal("viewer.origin", the_operators_screenshot(), w, h);
    let card = a.screen(w, h);
    assert!(
        drawn_box(&card).is_some(),
        "no thumbnail to open:\n{}",
        card.join("\n")
    );
    let screen = click_the_thumbnail(&mut a, w, h);
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .expect("the popup's top edge");
    let bottom = top
        + screen[top..]
            .iter()
            .position(|l| l.contains('╰'))
            .expect("the popup's bottom edge");
    let left = crate::app::keyhints::cells(&screen[top])
        .iter()
        .position(|c| *c == '╭')
        .expect("the popup's left edge");
    let (row, col, _, rows) = drawn_box(&screen).expect("no picture on the frame");
    assert_eq!(
        (row, col),
        (top + 1, left + 2),
        "the picture stands at {row},{col}: not the viewer's first body row ({}) two cells in ({})",
        top + 1,
        left + 2
    );
    // One picture on the frame and not two: the conversation under the viewer is not drawn, so the
    // card the picture was opened from is not a block of placeholders of its own.
    let blocks = thumbnail_rows(&screen)
        .windows(2)
        .filter(|w| w[1] != w[0] + 1)
        .count();
    assert_eq!(blocks, 0, "a second picture is on the frame");
    assert!(
        row + rows <= bottom,
        "the picture runs past the viewer's bottom edge: {row}+{rows} in a popup ending {bottom}"
    );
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

/// A settled result longer than the screen, under the picture: what `ctrl-v` opens a window on.
fn a_long_result_under(a: &mut App) {
    shell_row(
        a,
        3,
        "s.t1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: (0..80).map(|i| format!("LINE-{i}\n")).collect(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
        },
    );
}

/// What the conversation had open, as one value a test can hold on to: the payload window and the
/// page it was on, the popup, a lift, a held view, and whether the view follows the stream.
type Open = (
    Option<String>,
    usize,
    bool,
    Option<crate::app::visibility::Show>,
    bool,
    bool,
);

fn what_was_open(a: &App) -> Open {
    (
        a.payload_sel.clone(),
        a.payload_page,
        a.diff_popup.is_some(),
        a.lift,
        a.hold,
        a.following(),
    )
}

/// Press Esc until the popup and anything under it are gone, a frame after each as the head draws
/// it: how many presses that took is the answer.
fn escs_to_leave(a: &mut App, w: usize, h: usize) -> usize {
    let mut presses = 0;
    while (a.diff_popup.is_some() || a.payload_sel.is_some()) && presses < 12 {
        a.key(Key::Esc);
        presses += 1;
        let _ = a.screen(w, h);
    }
    presses
}

/// A picture opened over a payload window. The popup is the whole rectangle, so the window under
/// it was not on the screen, and leaving took two presses: the picture, then a window that looked
/// already closed. One press leaves both, and the conversation is as it was before ctrl-v.
#[test]
fn one_esc_leaves_the_picture_and_the_window_under_it() {
    let (w, h) = (100, 50);
    let mut a = a_prompt_with_a_picture();
    a_long_result_under(&mut a);
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(w, h);
    let _ = a.take_image_uploads();
    let before = what_was_open(&a);
    a.key(Key::CtrlV);
    assert!(a.payload_window_open(), "ctrl-v opened no window");
    let _ = a.screen(w, h);
    a.key(Key::Enter);
    assert!(
        a.diff_popup.is_some(),
        "enter opened no picture over the window"
    );
    let _ = a.screen(w, h);
    assert_eq!(
        escs_to_leave(&mut a, w, h),
        1,
        "leaving the picture took more than one esc"
    );
    assert_eq!(
        what_was_open(&a),
        before,
        "the conversation is not as it was before ctrl-v"
    );
}

/// A selection made before the viewer opened is under the viewer too, and took the first press:
/// the picture stayed. The press that leaves the picture leaves it, and the selection is the
/// conversation's own again once the picture is gone.
#[test]
fn a_selection_under_the_viewer_does_not_take_the_first_esc() {
    let (w, h) = (100, 30);
    let mut a = a_kitty_terminal_with_the_screenshot(w, h);
    let first = *thumbnail_rows(&a.screen(w, h))
        .first()
        .expect("a thumbnail on the screen") as u16;
    // A selection with its hold released: a drag, then ctrl-p.
    a.key(Key::Press { x: 3, y: first });
    a.key(Key::Drag { x: 6, y: first });
    a.key(Key::Release { x: 6, y: first });
    a.key(Key::CtrlP);
    assert!(
        a.selection.is_some() && !a.hold,
        "no selection standing: {:?}, hold {}",
        a.selection,
        a.hold
    );
    a.key(Key::Enter);
    assert!(a.diff_popup.is_some(), "enter opened no picture");
    a.key(Key::Esc);
    assert!(
        a.diff_popup.is_none(),
        "the first esc was spent on the selection under the picture"
    );
    assert!(
        a.selection.is_some(),
        "the selection was not the reader's to keep"
    );
}

/// The bytes that place image `id` in a `cols` by `rows` box, as this head writes them.
fn place(id: u32, cols: u32, rows: u32) -> String {
    String::from_utf8_lossy(
        &rano::term::Proto::Kitty.wrap(&rano::term::graphics::image_place(id, cols, rows)),
    )
    .into_owned()
}

/// The bytes that free image `id`, as this head writes them.
fn free(id: u32) -> String {
    String::from_utf8_lossy(&rano::term::Proto::Kitty.wrap(&rano::term::graphics::image_delete(id)))
        .into_owned()
}

/// Closing the viewer leaves the picture in the terminal under the row it came from. The close
/// deleted the picture's bytes - bytes the thumbnail still drew - so the row was blank space, and
/// opening it again placed a picture the terminal no longer held.
#[test]
fn closing_the_viewer_leaves_the_rows_picture_where_it_was() {
    let (w, h) = (100, 30);
    let mut a = a_kitty_terminal_with_the_screenshot(w, h);
    let thumb = thumbnail_rows(&a.screen(w, h));
    assert!(!thumb.is_empty(), "no thumbnail to open");
    let _ = click_the_thumbnail(&mut a, w, h);
    let _ = words(&mut a);
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the picture open");
    let told = words(&mut a);
    assert!(
        told.iter().all(|b| !b.contains("a=d,d=I")),
        "the picture's bytes were freed under the row that draws them: {told:?}"
    );
    let (id, cols, rows, _) =
        crate::ui::render::user_picture_box("viewer.0", 1, a.cfg.width).expect("the row's picture");
    assert_eq!(
        told,
        vec![place(id, cols, rows)],
        "the thumbnail's box was not placed again"
    );
    // The row draws what it drew, and the viewer opens from it again: a placement, never an upload.
    assert_eq!(
        thumbnail_rows(&a.screen(w, h)),
        thumb,
        "the row's picture rows moved"
    );
    a.key(Key::Enter);
    assert!(a.diff_popup.is_some(), "the row's picture no longer opens");
    let _ = a.screen(w, h);
    let again = words(&mut a);
    assert!(
        again.len() == 1 && again[0].contains("a=p,U=1") && !again[0].contains("a=t,"),
        "opening the picture again was not a placement: {again:?}"
    );
}

/// A picture the chat rows placed and the viewer never adopted - a room's - goes back the same
/// way: what decides is the id a row still draws, adopted or not.
#[test]
fn a_rooms_picture_goes_back_to_its_row_too() {
    let (w, h) = (100, 30);
    let mut a = app();
    a.set_proto(rano::term::Proto::Kitty);
    let id = rano::term::graphics::image_id("blob:3");
    a.images_sent.insert(id, (Some(320), Some(200)));
    a.open_popup(PopupBody::Picture {
        id,
        png: "eA==".into(),
        media_type: "image/png".into(),
        px: (Some(320), Some(200)),
        bytes: 1,
    });
    let _ = a.screen(w, h);
    let told = words(&mut a);
    assert!(
        told.iter().any(|b| b.contains("a=t,")),
        "a picture the book does not hold is uploaded: {told:?}"
    );
    a.key(Key::Esc);
    let (cols, rows) = rano::term::graphics::image_cells(
        Some(320),
        Some(200),
        rano::term::graphics::image_box(a.cfg.width),
    );
    assert_eq!(
        words(&mut a),
        vec![place(id, cols, rows)],
        "the room's picture was not placed back at its row's box"
    );
}

/// A picture no row draws is still the viewer's to free: once the view that asked for its bytes
/// is gone, they are memory with no owner.
#[test]
fn a_picture_no_row_draws_is_freed_when_the_viewer_closes() {
    let (w, h) = (100, 30);
    let mut a = app();
    a.set_proto(rano::term::Proto::Kitty);
    a.open_popup(PopupBody::Picture {
        id: 7,
        png: "eA==".into(),
        media_type: "image/png".into(),
        px: (Some(320), Some(200)),
        bytes: 1,
    });
    let _ = a.screen(w, h);
    let _ = words(&mut a);
    a.key(Key::Esc);
    assert_eq!(
        words(&mut a),
        vec![free(7)],
        "a picture no row draws was not freed"
    );
}
