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
    add_prompt_with_picture(&mut a, item_id, png, 1);
    a
}

/// The operator's row `item_id` holding `png`, appended to an app that already has its session.
fn add_prompt_with_picture(a: &mut App, item_id: &str, png: Vec<u8>, seq: u64) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::appended(item_id, "user"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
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

// ---- a picture a TOOL returned, which is the same door -------------------------------------

/// A call that read a picture, as the daemon stores it: the bytes on the row's own `media`, which
/// is where a tool result's picture lives - an operator row carries them as an `Image` part, the
/// other spelling of one thing.
fn a_tool_result_with_picture(item_id: &str, png: Vec<u8>) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    add_tool_result_with_picture(&mut a, item_id, png, 1);
    a
}

/// The same row, appended to an app that already has its session.
fn add_tool_result_with_picture(a: &mut App, item_id: &str, png: Vec<u8>, seq: u64) {
    let media = letibot_transcript::media::Media::of("shot.png", &png)
        .expect("a complete PNG is a picture");
    let line = format!(
        "/tmp/{item_id}.png — {}",
        letibot_transcript::media::Media::summary(&media)
    );
    shell_row(
        a,
        seq,
        item_id,
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: line,
            edits: Vec::new(),
            origin: None,
            media: Some(media),
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
}

/// The same, on a terminal that fills placeholders, its frame drawn and the upload taken: the
/// state the operator clicks from.
fn a_tool_picture_on_a_kitty_terminal(item_id: &str, png: Vec<u8>, w: usize, h: usize) -> App {
    let mut a = a_tool_result_with_picture(item_id, png);
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(w, h);
    let _ = a.take_image_uploads();
    a
}

/// The id a tool result's picture is uploaded and drawn under: the row's own, with no part index.
fn tool_picture_id(item_id: &str) -> u32 {
    rano::term::graphics::image_id(item_id)
}

/// The screen row of the picture `id` is, off the last frame's picture map - `None` when that
/// picture is not a door.
fn picture_row_with(a: &App, id: u32) -> Option<usize> {
    a.picture_rows
        .iter()
        .find(|(_, k)| a.picture_refs.get(*k).is_some_and(|p| p.id == id))
        .map(|(r, _)| *r)
}

/// The id the viewer has open, when what is open is a picture.
fn picture_open(a: &App) -> Option<u32> {
    a.diff_popup.as_ref().and_then(|p| match &p.body {
        PopupBody::Picture { id, .. } => Some(*id),
        _ => None,
    })
}

/// The operator's row: a `Read` that returned a picture draws its thumbnail inline in the
/// transcript, and a click on it opens the whole picture - the viewer a posted picture opens, at
/// the same fit. Read off the placement it emits, not off a drawn string.
#[test]
fn a_click_on_a_tool_results_picture_opens_the_viewer() {
    let (w, h) = (100, 26);
    let shot = (320, 200);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.pic", png_header(shot.0, shot.1), w, h);
    let screen = a.screen(w, h);
    let drawn = thumbnail_rows(&screen);
    let first = *drawn
        .first()
        .unwrap_or_else(|| panic!("no thumbnail under the tool's row:\n{}", screen.join("\n")));
    // Where the click door stopped: the thumbnail's rows are not a target of their own, so a click
    // on one went to the conversation under it and opened nothing.
    assert!(
        a.picture_rows.iter().any(|(r, _)| *r == first),
        "the tool result's picture is not a click target: rows {:?} of the frame, picture rows {:?}",
        drawn,
        a.picture_rows
    );
    a.key(Key::Click {
        x: 3,
        y: first as u16,
    });
    let screen = a.screen(w, h);
    let opened = match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(PopupBody::Picture { id, .. }) => *id,
        _ => panic!(
            "the click on the tool's picture opened no viewer:\n{}",
            screen.join("\n")
        ),
    };
    assert_eq!(
        opened,
        tool_picture_id("tool.pic"),
        "the viewer opened something other than the row's own picture"
    );
    // The box is the viewer's fit of the PANE, the same arithmetic a posted picture gets - and the
    // bytes are the row's own: a placement, not a second upload of them.
    let (pane_cols, pane_rows) = pane(&screen);
    let told = words(&mut a);
    let (cols, rows) =
        placed(&told).unwrap_or_else(|| panic!("the viewer placed no box of its own: {told:?}"));
    assert_eq!(
        (cols as u32, rows as u32),
        App::picture_cells((Some(shot.0), Some(shot.1)), pane_cols, pane_rows, None),
        "the viewer placed a box the fit did not compute"
    );
    assert!(
        told.iter().all(|b| !b.contains("a=t,")),
        "the picture's bytes were uploaded again instead of placed: {told:?}"
    );
}

/// One `Esc` leaves it, and the row keeps its thumbnail where it was - the landed behaviour for a
/// posted picture, asked of a tool result's.
#[test]
fn one_esc_leaves_a_tool_results_picture_and_the_row_keeps_its_thumbnail() {
    let (w, h) = (100, 26);
    let shot = (320, 200);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.esc", png_header(shot.0, shot.1), w, h);
    let thumb = thumbnail_rows(&a.screen(w, h));
    let first = *thumb.first().expect("a thumbnail to open") as u16;
    a.key(Key::Click { x: 3, y: first });
    assert!(a.diff_popup.is_some(), "the click opened no picture");
    let _ = a.screen(w, h);
    let _ = words(&mut a);
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "one esc left the picture open");
    let told = words(&mut a);
    assert!(
        told.iter().all(|b| !b.contains("a=d,d=I")),
        "the picture's bytes were freed under the row that draws them: {told:?}"
    );
    let (cols, rows) = rano::term::graphics::image_cells(
        Some(shot.0),
        Some(shot.1),
        rano::term::graphics::image_box(a.cfg.width),
    );
    assert_eq!(
        told,
        vec![place(tool_picture_id("tool.esc"), cols, rows)],
        "the thumbnail's box was not placed again"
    );
    assert_eq!(
        thumbnail_rows(&a.screen(w, h)),
        thumb,
        "the row's picture rows moved"
    );
}

/// Two pictures, two rows, two doors: a prompt the operator posted with a picture and a call that
/// returned one. Each opens its own, and neither is the other's.
#[test]
fn a_posted_picture_and_a_tool_results_each_open_their_own() {
    let (w, h) = (100, 40);
    let shot = (SCREENSHOT.0, SCREENSHOT.1);
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    add_prompt_with_picture(&mut a, "viewer.both", png_header(shot.0, shot.1), 1);
    add_tool_result_with_picture(&mut a, "tool.both", png_header(shot.0, shot.1), 3);
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(w, h);
    let _ = a.take_image_uploads();
    let screen = a.screen(w, h);
    // Both rows are doors, each named by the id its own bytes went under.
    let (own_id, _, _, _) = crate::ui::render::user_picture_box("viewer.both", 1, a.cfg.width)
        .expect("the prompt's picture is registered");
    let tool = picture_row_with(&a, tool_picture_id("tool.both")).unwrap_or_else(|| {
        panic!(
            "the tool's picture is not a click target:\n{}",
            screen.join("\n")
        )
    });
    let own = picture_row_with(&a, own_id).unwrap_or_else(|| {
        panic!(
            "the operator's picture is not a click target:\n{}",
            screen.join("\n")
        )
    });
    a.key(Key::Click {
        x: 3,
        y: tool as u16,
    });
    assert_eq!(
        picture_open(&a),
        Some(tool_picture_id("tool.both")),
        "the click on the tool's picture opened another row's"
    );
    a.key(Key::Esc);
    let _ = a.screen(w, h);
    // And the operator's own, which is the door that already worked. The click above did not move
    // the conversation, so the row is the one the first frame drew it on.
    assert_eq!(
        picture_row_with(&a, own_id),
        Some(own),
        "the operator's picture left the frame"
    );
    a.key(Key::Click {
        x: 3,
        y: own as u16,
    });
    assert_eq!(
        picture_open(&a),
        Some(own_id),
        "the operator's picture no longer opens, or opened the tool's"
    );
}

/// A click on a row that is not a picture opens no viewer: the tool's own header line, and a call
/// that returned prose.
#[test]
fn a_click_that_is_not_a_picture_opens_no_viewer() {
    let (w, h) = (100, 30);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.prose", png_header(320, 200), w, h);
    let screen = a.screen(w, h);
    let header = screen
        .iter()
        .position(|l| l.contains("Read"))
        .unwrap_or_else(|| panic!("no tool row:\n{}", screen.join("\n")));
    let payload = screen
        .iter()
        .position(|l| l.contains("/tmp/tool.prose.png"))
        .unwrap_or_else(|| panic!("no payload line under the card:\n{}", screen.join("\n")));
    let picture = *thumbnail_rows(&screen).first().expect("a thumbnail");
    assert!(
        !a.picture_rows
            .iter()
            .any(|(r, _)| *r == header || *r == payload),
        "the tool's own header or payload is a picture target: {:?}",
        a.picture_rows
    );
    assert!(
        header < picture && payload < picture,
        "the card should be above the picture: header {header}, payload {payload}, picture {picture}"
    );
    for y in [header, payload] {
        a.key(Key::Click { x: 3, y: y as u16 });
        assert!(
            a.diff_popup.is_none(),
            "a click on line {y} of the tool's card opened the viewer"
        );
    }
    // A call that returned prose: no picture on the row, so nothing opens it whole.
    let mut prose = app();
    prose.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut prose,
        1,
        "tool.plain",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "$ ls\ncrates\nscripts\n".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    prose.set_proto(rano::term::Proto::Kitty);
    let screen = prose.screen(w, h);
    let line = screen
        .iter()
        .position(|l| l.contains("Ran"))
        .unwrap_or_else(|| panic!("no bash row:\n{}", screen.join("\n")));
    assert!(
        prose.picture_rows.is_empty(),
        "a row with no picture is a picture target: {:?}",
        prose.picture_rows
    );
    prose.key(Key::Click {
        x: 3,
        y: line as u16,
    });
    assert!(
        !matches!(
            prose.diff_popup.as_ref().map(|p| &p.body),
            Some(PopupBody::Picture { .. })
        ),
        "a click on a call that returned prose opened a viewer"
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
    assert_eq!(App::picture_cells(shot, 92, 30, None), (92, 29));
    assert_eq!(App::picture_cells(shot, 92, 18, None), (57, 18));
    assert_eq!(App::picture_cells(shot, 18, 30, None), (18, 6));
    assert_eq!(App::picture_cells(shot, 92, 0, None), (0, 0));
    // A header with no size: rano's ten columns to three rows, over the pane.
    assert_eq!(App::picture_cells((None, None), 92, 30, None), (92, 27));
    assert_eq!(App::picture_cells((None, None), 92, 6, None), (20, 6));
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
        App::picture_cells((Some(shot.0), Some(shot.1)), pane_cols, pane_rows, None),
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
        App::picture_cells((Some(shot.0), Some(shot.1)), pane_cols, pane_rows, None),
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
            blobs: Vec::new(),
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
        source: None,
        whole: false,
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
        source: None,
        whole: false,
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

// ---- the pane's keys, the leave card, and the one scaling key --------------------------------

/// The operator's own path on a Mac (mac1 #4335/#4336), with a picture a `screen` call returned:
/// a click opens it, ONE esc leaves it, and ctrl-c twice asks whether to leave with nothing of the
/// pane left armed. The card owns the arrows and Enter, and no pane comes back over the question.
#[test]
fn the_leave_card_owns_the_keys_after_a_picture_was_opened_and_left() {
    let (w, h) = (100, 30);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.leave", png_header(320, 200), w, h);
    let first = *thumbnail_rows(&a.screen(w, h))
        .first()
        .expect("a thumbnail on the screen");
    a.key(Key::Click {
        x: 3,
        y: first as u16,
    });
    assert_eq!(
        picture_open(&a),
        Some(tool_picture_id("tool.leave")),
        "the click on the screen tool's picture opened no viewer"
    );
    let _ = a.screen(w, h);
    a.key(Key::Esc);
    assert!(
        a.diff_popup.is_none(),
        "leaving the picture took more than one esc"
    );
    let _ = a.screen(w, h);
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    let screen = a.screen(w, h);
    assert!(a.quit_card, "ctrl-c twice opened no leave card");
    assert!(
        a.diff_popup.is_none(),
        "the leave card came up with the picture pane:\n{}",
        screen.join("\n")
    );
    // The arrows are the card's, and so is Enter: it answers the card and opens nothing.
    a.key(Key::Down);
    assert_eq!(a.quit_sel, 1, "the arrow did not move the card's mark");
    a.key(Key::Up);
    assert_eq!(a.quit_sel, 0, "the arrow did not move the card's mark back");
    let answered = a.key(Key::Enter);
    assert!(
        a.diff_popup.is_none(),
        "enter over the leave card opened a pane instead of answering it:\n{}",
        a.screen(w, h).join("\n")
    );
    assert!(
        matches!(answered, Some(Action::Quit)),
        "enter did not answer the leave card: {answered:?}"
    );
    assert!(!a.quit_card, "the card is still up after its own answer");
}

/// A pane and the leave card up together - a state the keys no longer build, since Enter and a
/// click behind a card are the card's - and the card still takes its keys back from the pane in
/// front: arrows, Esc, and the pane is left where it was.
#[test]
fn the_leave_card_takes_its_keys_back_from_a_pane_in_front() {
    let (w, h) = (100, 30);
    let mut a = a_kitty_terminal_with_the_screenshot(w, h);
    let _ = click_the_thumbnail(&mut a, w, h);
    a.quit_card = true;
    let _ = a.screen(w, h);
    a.key(Key::Down);
    assert_eq!(
        a.quit_sel, 1,
        "the pane in front took the card's arrow, so the card's mark never moved"
    );
    a.key(Key::Esc);
    assert!(!a.quit_card, "the pane in front took the card's esc");
    assert!(
        a.diff_popup.is_some(),
        "esc said 'staying' and threw the picture the reader had away"
    );
    // And the picture is the reader's again: the next esc leaves it.
    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "the picture no longer closes");
}

/// A click on a thumbnail behind a card is nobody's: what the person sees there is the card, and
/// the row under it opening a pane is a pane over a question they were asked.
#[test]
fn a_click_on_a_thumbnail_behind_a_card_opens_no_pane() {
    let (w, h) = (100, 40);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.behind", png_header(320, 200), w, h);
    let _ = a.screen(w, h);
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card, "ctrl-c twice opened no leave card");
    let screen = a.screen(w, h);
    let first = *thumbnail_rows(&screen)
        .first()
        .unwrap_or_else(|| panic!("no thumbnail behind the card:\n{}", screen.join("\n")));
    a.key(Key::Click {
        x: 3,
        y: first as u16,
    });
    assert!(
        a.diff_popup.is_none(),
        "a click behind the leave card opened the picture pane"
    );
    assert!(
        a.quit_card,
        "the click answered the card it was not aimed at"
    );
}

/// The operator's picture - a `screen` call's, taller than the pane's height at the pane's width -
/// is drawn in a box the pane holds both ways and keeps its shape: the fit is what a picture opens
/// at, and it is the pane's and not the card's.
#[test]
fn a_screen_tools_picture_fits_the_pane_and_keeps_its_shape() {
    let (w, h) = (100, 30);
    let (px, py) = (320, 200);
    let mut a = a_tool_picture_on_a_kitty_terminal("tool.shot", png_header(px, py), w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let (cols, rows) = placed(&words(&mut a)).expect("the viewer placed no box");
    assert!(
        cols <= pane_cols && rows <= pane_rows,
        "the picture was placed {cols}×{rows} in a pane {pane_cols}×{pane_rows}"
    );
    assert!(
        keeps_shape(cols, rows, px, py),
        "{cols}×{rows} cells is not a {px}×{py} picture's shape"
    );
    assert_eq!(
        (cols as u32, rows as u32),
        App::picture_cells((Some(px), Some(py)), pane_cols, pane_rows, None),
        "the hand's fit and the frame's disagree"
    );
}

/// `n` asks for the size the transcript draws the picture at, and `n` again for the pane's fit:
/// the one scaling this head has. The edge names the key, and what pressing it gives.
#[test]
fn n_toggles_between_the_panes_fit_and_the_size_the_transcript_draws() {
    let (w, h) = (180, 50);
    let (px, py) = (3726, 812);
    let mut a = a_kitty_terminal("viewer.n", the_operators_screenshot(), w, h);
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let fit = App::picture_cells((Some(px), Some(py)), pane_cols, pane_rows, None);
    assert_eq!(
        placed(&words(&mut a)),
        Some((fit.0 as usize, fit.1 as usize)),
        "the picture did not open at the pane's fit"
    );
    assert!(
        edge_of(&screen).contains("n native"),
        "the pane's hint line does not offer `n`: {}",
        edge_of(&screen)
    );
    a.key(Key::Char('n'));
    let screen = a.screen(w, h);
    let told = words(&mut a);
    let (cols, rows) = placed(&told).expect("`n` placed no box");
    assert_eq!(
        (cols as u32, rows as u32),
        App::inline_cells((Some(px), Some(py)), a.cfg.width),
        "`n` did not draw the size the transcript draws it at"
    );
    assert!(
        cols <= pane_cols && rows <= pane_rows,
        "`n` left the pane: {cols}×{rows} in {pane_cols}×{pane_rows}"
    );
    assert!(
        keeps_shape(cols, rows, px, py),
        "{cols}×{rows} cells is not a {px}×{py} picture's shape"
    );
    assert_eq!(
        thumbnail_rows(&screen).len(),
        rows,
        "the frame drew no picture at the box `n` asked for"
    );
    assert!(
        edge_of(&screen).contains("n fit"),
        "the hint line does not name the way back: {}",
        edge_of(&screen)
    );
    // And back again: `n` is a toggle, not a one-way door.
    a.key(Key::Char('n'));
    let _ = a.screen(w, h);
    assert_eq!(
        placed(&words(&mut a)),
        Some((fit.0 as usize, fit.1 as usize)),
        "`n` twice did not come back to the pane's fit"
    );
}

/// The last placement written AT THE CURSOR among `told`, as `(columns, rows)`: a placement with no
/// `U=1`, which the terminal draws where the caret is rather than where the placeholders are. See
/// [`App::sync_picture_fixed`].
fn placed_at_cursor(told: &[String]) -> Option<(usize, usize)> {
    let last = told
        .iter()
        .rev()
        .find(|w| w.contains("a=p,") && !w.contains("U=1"))?;
    let n = |key: &str| last.split(key).nth(1)?.split(',').next()?.parse().ok();
    Some((n("c=")?, n("r=")?))
}

/// The screen cell the popup draws its first body row in: one below the top edge - a picture's
/// layout has no note - and two columns in from the left, which is where a body row starts. The
/// cell a cursor placement is aimed at.
fn popup_body_cell(screen: &[String]) -> (usize, usize) {
    let top = screen
        .iter()
        .position(|l| l.contains('╭'))
        .expect("the popup's top edge");
    let left = screen[top].chars().position(|c| c == '╭').unwrap();
    (top + 1, left + 2)
}

/// Whether a box of `cols` by `rows` cells of `cw` by `ch` device pixels keeps a `w` by `h`
/// picture's shape to within a cell: `cols·cw` stands to `rows·ch` as `w` stands to `h`.
fn keeps_shape_at(cols: usize, rows: usize, w: u32, h: u32, cell: (u32, u32)) -> bool {
    let (c, r, cw, ch) = (cols as i64, rows as i64, cell.0 as i64, cell.1 as i64);
    let (w, h) = (w as i64, h as i64);
    (c * cw * h - r * ch * w).abs() <= (cw * h).max(ch * w)
}

/// The reader's Retina case, at his own numbers: 1287×909 in a Ghostty pane whose cell the terminal
/// said is 16×34 device pixels. The fit is the PANE's box at the picture's shape - 136 columns and
/// 46 rows - and that is taller than the row-mark table rano places pictures on, which is thirty
/// marks of the two hundred and ninety-seven the protocol names. So there are no placeholders for
/// it, and the bytes place it AT THE CURSOR at the cell the frame drew its blank box in, scaled to
/// that box, with nothing about `U=1`. Before this the picture was cut to the table: 85×30 cells,
/// about a third of the pane, and the same number whatever the pane's width was.
#[test]
fn a_picture_taller_than_the_row_table_is_placed_at_the_cursor() {
    let (w, h) = (140, 48);
    let (px, py) = (1287, 909);
    let cell = (16, 34);
    let mut a = a_kitty_terminal("viewer.r478", png_header(px, py), w, h);
    a.set_cell_px(Some(cell));
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let told = words(&mut a);
    let (cols, rows) = placed_at_cursor(&told).expect("the viewer placed no box at the cursor");
    assert_eq!(
        (cols as u32, rows as u32),
        App::picture_cells((Some(px), Some(py)), pane_cols, pane_rows, Some(cell)),
        "the viewer placed a box the pane's fit did not compute"
    );
    assert!(
        rows > rano::term::graphics::IMAGE_MAX_ROWS as usize,
        "the box is {rows} rows, which is the row table and not the pane's {pane_rows}",
    );
    assert!(
        cols <= pane_cols && rows <= pane_rows,
        "the picture was placed {cols}×{rows} in a pane {pane_cols}×{pane_rows}"
    );
    assert!(
        keeps_shape_at(cols, rows, px, py, cell),
        "{cols}×{rows} cells of {cell:?} px is not a {px}×{py} picture's shape"
    );
    // Nothing was placed on placeholders, and the frame drew none: a box past the table has no
    // marks to be a window on.
    assert!(
        placed(&told).is_none(),
        "the picture was placed on placeholders: {told:?}"
    );
    assert_eq!(
        drawn_columns(&screen),
        0,
        "the frame drew placeholders for a box it cannot reach:\n{}",
        screen.join("\n")
    );
    // The cursor goes to the cell the blank box starts in, and the head is told to put the caret
    // back where the frame parked it.
    let (br, bc) = popup_body_cell(&screen);
    assert!(
        told.iter()
            .any(|t| t.contains(&format!("\x1b[{};{}H", br + 1, bc + 1))),
        "the placement is not aimed at the popup's body cell ({br},{bc}): {told:?}"
    );
    assert!(
        a.take_picture_caret(),
        "the head was never told the caret belongs back"
    );
}

/// `n` where the terminal has named its cell: one pixel of the glass per pixel of the picture,
/// 1287×909 at a 16×34 cell is 81×27 cells. That is SMALLER than the pane's fit at the picture's
/// shape, which is the point of the key - and the box the table reaches, so this one goes back to
/// being drawn on the frame's placeholders. `n` again takes the pane's fit back: the view went from
/// the placeholder path to the cursor one and must not remember the placement it made there as
/// still current, or the second press says nothing and the picture stays at 81×27.
#[test]
fn n_is_the_pictures_own_pixels_where_the_terminal_named_its_cell() {
    let (w, h) = (140, 48);
    let (px, py) = (1287, 909);
    let cell = (16, 34);
    let mut a = a_kitty_terminal("viewer.r478n", png_header(px, py), w, h);
    a.set_cell_px(Some(cell));
    let screen = click_the_thumbnail(&mut a, w, h);
    let (pane_cols, pane_rows) = pane(&screen);
    let fit = App::picture_cells((Some(px), Some(py)), pane_cols, pane_rows, Some(cell));
    a.key(Key::Char('n'));
    let screen = a.screen(w, h);
    let told = words(&mut a);
    let (cols, rows) = placed(&told).expect("`n` placed no box");
    assert_eq!(
        (cols, rows),
        (81, 27),
        "`n` is not one pixel of the glass per pixel of the picture"
    );
    assert_ne!(
        (cols, rows),
        (fit.0 as usize, fit.1 as usize),
        "`n` drew the fit and changed nothing"
    );
    assert!(edge_of(&screen).contains("n fit"), "{}", edge_of(&screen));
    a.key(Key::Char('n'));
    let _ = a.screen(w, h);
    let told = words(&mut a);
    assert_eq!(
        placed_at_cursor(&told),
        Some((fit.0 as usize, fit.1 as usize)),
        "`n` twice did not put the pane's fit back at the cursor: {told:?}"
    );
}

/// The arithmetic on its own numbers. The row table is not the box any more: a pane whose fit needs
/// more rows than it has asks the pane for them, and the twice-as-tall assumption a terminal that
/// never answered leaves in place is the one this head always made. A native box needs both the
/// cell and the room for it - a 1:1 picture cut off is not a picture at 1:1.
#[test]
fn the_fit_is_the_panes_rows_and_a_native_box_needs_a_cell_and_the_room() {
    let shot = (Some(1287), Some(909));
    let cell = (16, 34);
    // 136 columns of 16 px stand 2176 px, which at 1287x909 takes 46 rows of 34 px: past the thirty
    // the table has. A pane of 50 rows holds that; one of 40 does not, and gives the columns its
    // own rows leave instead.
    assert_eq!(App::picture_cells(shot, 136, 50, Some(cell)), (136, 46));
    assert_eq!(App::picture_cells(shot, 136, 40, Some(cell)), (120, 40));
    // The same pane with nothing reported: the cell this head assumed, which needs 49 rows and so
    // takes the cursor path too.
    assert_eq!(App::picture_cells(shot, 136, 50, None), (136, 49));
    // One pixel of the glass per pixel of the picture, and no more than the pane holds.
    assert_eq!(App::native_cells(shot, 136, 50, Some(cell)), Some((81, 27)));
    assert_eq!(App::native_cells(shot, 136, 50, None), None);
    assert_eq!(App::native_cells(shot, 60, 50, Some(cell)), None);
    assert_eq!(App::native_cells((None, None), 136, 50, Some(cell)), None);
}

/// Which boxes the placeholder path reaches: the table's own thirty rows in a kitty protocol, one
/// more row in nothing at all - and never in a terminal that has no cursor placement to fall back
/// on, where rano's own clamp is the only box there is.
#[test]
fn the_row_table_reaches_its_own_rows_and_no_more() {
    let mut a = app();
    a.set_proto(rano::term::Proto::Kitty);
    assert!(!a.picture_at_cursor(rano::term::graphics::IMAGE_MAX_ROWS));
    assert!(a.picture_at_cursor(rano::term::graphics::IMAGE_MAX_ROWS + 1));
    a.set_proto(rano::term::Proto::Iterm);
    assert!(!a.picture_at_cursor(rano::term::graphics::IMAGE_MAX_ROWS + 1));
}

/// The picture pane's bottom edge, which is where its keys are named.
fn edge_of(screen: &[String]) -> String {
    screen
        .iter()
        .skip_while(|l| !l.contains('╭'))
        .find(|l| l.contains('╰'))
        .cloned()
        .unwrap_or_default()
}
