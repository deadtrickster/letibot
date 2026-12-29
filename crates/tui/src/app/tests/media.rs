//! STL models and video in the conversation: an attachment or a tool result renders in place as a
//! card the terminal fills from rano's canvas, a viewer popup takes its keys and mouse, and a
//! terminal with no kitty graphics gets one line naming the file, its size and its shape.

use super::*;
use rano::term::Event;

/// The placeholder a kitty terminal replaces with a slice of the rendered picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// A tiny cube, 2 mm on each side: twelve facets, the fixture every model test measures.
fn cube_stl() -> String {
    let v = [
        [0.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [2.0, 2.0, 0.0],
        [0.0, 2.0, 0.0],
        [0.0, 0.0, 2.0],
        [2.0, 0.0, 2.0],
        [2.0, 2.0, 2.0],
        [0.0, 2.0, 2.0],
    ];
    let faces = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    let mut s = String::from("solid cube\n");
    for f in faces {
        s.push_str("  facet normal 0 0 0\n    outer loop\n");
        for i in f {
            s.push_str(&format!(
                "      vertex {} {} {}\n",
                v[i][0], v[i][1], v[i][2]
            ));
        }
        s.push_str("    endloop\n  endfacet\n");
    }
    s.push_str("endsolid cube\n");
    s
}

/// The same cube as Wavefront OBJ, `v` lines and one quad/triangle per face.
fn cube_obj() -> String {
    let mut s = String::from("# cube\n");
    for (x, y, z) in [
        (0.0, 0.0, 0.0),
        (2.0, 0.0, 0.0),
        (2.0, 2.0, 0.0),
        (0.0, 2.0, 0.0),
        (0.0, 0.0, 2.0),
        (2.0, 0.0, 2.0),
        (2.0, 2.0, 2.0),
        (0.0, 2.0, 2.0),
    ] {
        s.push_str(&format!("v {x} {y} {z}\n"));
    }
    s.push_str("f 1 2 3\nf 1 3 4\nf 5 6 7\nf 5 7 8\nf 1 2 6\nf 1 6 5\n");
    s.push_str("f 2 3 7\nf 2 7 6\nf 3 4 8\nf 3 8 7\nf 4 1 5\nf 4 5 8\n");
    s
}

/// The same cube as a 3MF archive: a zip with `3D/3dmodel.model` inside.
fn cube_3mf() -> Vec<u8> {
    use std::io::Write;
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
 <resources>
  <object id="1" type="model">
   <mesh>
    <vertices>
     <vertex x="0" y="0" z="0"/><vertex x="2" y="0" z="0"/>
     <vertex x="2" y="2" z="0"/><vertex x="0" y="2" z="0"/>
     <vertex x="0" y="0" z="2"/><vertex x="2" y="0" z="2"/>
     <vertex x="2" y="2" z="2"/><vertex x="0" y="2" z="2"/>
    </vertices>
    <triangles>
     <triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="3" v3="2"/>
     <triangle v1="4" v2="5" v3="6"/><triangle v1="4" v2="6" v3="7"/>
     <triangle v1="0" v2="1" v3="5"/><triangle v1="0" v2="5" v3="4"/>
     <triangle v1="1" v2="2" v3="6"/><triangle v1="1" v2="6" v3="5"/>
     <triangle v1="2" v2="3" v3="7"/><triangle v1="2" v2="7" v3="6"/>
     <triangle v1="3" v2="0" v3="4"/><triangle v1="3" v2="4" v3="7"/>
    </triangles>
   </mesh>
  </object>
 </resources>
 <build><item objectid="1"/></build>
</model>
"#;
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file("3D/3dmodel.model", opts).unwrap();
        w.write_all(xml.as_bytes()).unwrap();
        w.finish().unwrap();
    }
    buf.into_inner()
}

/// A file in a directory of this run's own, its bytes written first: a model fixture the parser
/// reads off the disk, as the head reads an attachment's path.
fn fixture(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("letibot-tui-media-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{n}-{name}"));
    std::fs::write(&path, bytes).unwrap();
    path
}

/// An app with this session attached, ready for rows.
fn an_app() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a
}

/// A prompt carrying a file attachment: the chip in the operator's words and the `FileRef` part
/// the daemon stores beside them.
fn attach(a: &mut App, item_id: &str, path: &std::path::Path, seq: u64) {
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    shell_row(
        a,
        seq,
        item_id,
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![
                UserPart::Text {
                    text: format!("look at this [file 1 · {name} · 900 B]"),
                },
                UserPart::FileRef {
                    path: path.display().to_string(),
                    sha256: "0".repeat(64),
                },
            ],
        },
    );
}

/// A `read` round over `path`: the call, then its result row. `display_target` of the arguments
/// is the path, which is how a result row names the file it read.
fn read_round(a: &mut App, item_id: &str, path: &std::path::Path, seq: u64) {
    shell_row(
        a,
        seq,
        item_id,
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "call_0".into(),
                name: "read".into(),
                arguments: serde_json::json!({ "path": path.display().to_string() }).to_string(),
            }],
            truncated: false,
        },
    );
    shell_row(
        a,
        seq + 2,
        &format!("{item_id}.r"),
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "call_0".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: format!("{} — read", path.display()),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
}

/// Draw, tick, draw: the clock loads the card's source, renders into its canvas and presents the
/// picture, and the frame after draws the placeholder rows that carry it.
fn settle(a: &mut App, w: usize, h: usize) -> Vec<String> {
    let _ = a.screen(w, h);
    a.clock(16);
    let _ = a.screen(w, h);
    a.clock(32);
    let _ = a.screen(w, h);
    a.screen(w, h)
}

/// The rows of the screen a picture's placeholders are on.
fn placeholder_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

/// The screen as plain text, escapes gone.
fn plain(screen: &[String]) -> String {
    screen
        .iter()
        .map(|l| {
            crate::app::keyhints::cells(l)
                .into_iter()
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A kitty terminal: the protocol the card's upload and placeholder rows need.
fn kitty(a: &mut App) {
    a.set_proto(rano::term::Proto::Kitty);
}

/// The bytes the head has for the terminal since the last look, as text.
fn uploads(a: &mut App) -> Vec<String> {
    a.take_image_uploads()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

/// An STL attachment becomes a model card: kitty placeholder rows where the picture is, the two
/// status lines naming the file and the box, and one canvas present under its own id.
#[test]
fn an_stl_attachment_is_routed_to_a_model_card() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "no model placeholders on the screen:\n{text}"
    );
    assert!(
        placeholder_rows(&screen).len() <= rano::term::graphics::IMAGE_MAX_ROWS as usize,
        "the card outgrew the placeholder row table"
    );
    assert!(text.contains("cube.stl"), "{text}");
    assert!(text.contains("12 facets"), "{text}");
    assert!(text.contains("2.0 x 2.0 x 2.0 mm"), "{text}");
    let told = uploads(&mut a);
    assert!(
        told.iter().any(|u| u.contains("a=T,U=1")),
        "the canvas was never presented on placeholders: {told:?}"
    );
}

/// `.obj` and `.3mf` are models the same card draws, parsed into rano's mesh.
#[test]
fn obj_and_3mf_attachments_reach_the_same_card() {
    for (name, bytes) in [
        ("cube.obj", cube_obj().into_bytes()),
        ("cube.3mf", cube_3mf()),
    ] {
        let path = fixture(name, &bytes);
        let mut a = an_app();
        kitty(&mut a);
        attach(&mut a, "s.0", &path, 1);
        let screen = settle(&mut a, 100, 40);
        let text = plain(&screen);
        assert!(
            !placeholder_rows(&screen).is_empty(),
            "{name}: no card drawn:\n{text}"
        );
        assert!(text.contains(name), "{name}: {text}");
        assert!(text.contains("12 facets"), "{name}: {text}");
        assert!(text.contains("2.0 x 2.0 x 2.0 mm"), "{name}: {text}");
    }
}

/// A `read` of a model file is a tool result, and it gets the same card under the tool row.
#[test]
fn a_tool_result_that_read_a_model_gets_a_card() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    read_round(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 50);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "the tool result drew no model card:\n{text}"
    );
    assert!(text.contains("cube.stl"), "{text}");
    assert!(text.contains("2.0 x 2.0 x 2.0 mm"), "{text}");
}

/// A remote session's model is on the other machine; the row's blob is on this one, and the card
/// draws from the blob store, never from the path the call named.
#[test]
fn a_remote_sessions_model_card_draws_from_the_local_store() {
    let stl = cube_stl();
    let root = fixture("blobs-root", b"").with_extension("d");
    let id = letibot_blob::Store::open(&root)
        .put(stl.as_bytes(), Default::default())
        .unwrap()
        .id;
    letibot_transcript::blob::register_root(&root);
    let mut a = an_app();
    kitty(&mut a);
    let gone = std::path::Path::new("/nonexistent-remote-checkout/cube.stl");
    read_round(&mut a, "s.0", gone, 1);
    let row = TranscriptItem::ToolResult {
        call_id: "call_0".into(),
        name: "read".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: "cube.stl — read on lab1x2".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: vec![letibot_transcript::blob::BlobRef {
            id,
            kind: "model".into(),
            mime: "model/stl".into(),
            bytes: stl.len() as u64,
            name: Some("cube.stl".into()),
            width: None,
            height: None,
            duration_ms: None,
            poster: None,
            state: None,
            origin: None,
            alt: "a 2 mm cube".into(),
            alt_by: None,
        }],
    };
    shell_row(&mut a, 5, "s.1", "tool_result", row);
    let screen = settle(&mut a, 100, 50);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "the blob drew no model card:\n{text}"
    );
    assert!(text.contains("2.0 x 2.0 x 2.0 mm"), "{text}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Where the terminal has no kitty graphics the model is ONE line: the name, the size and the
/// bounding box - and no placeholder text, no upload.
#[test]
fn the_chip_fallback_names_the_model_and_its_box() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    a.set_proto(rano::term::Proto::None);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(!text.contains(PLACEHOLDER), "{text}");
    assert!(
        uploads(&mut a).is_empty(),
        "uploaded text to a no-graphics terminal"
    );
    let line = text
        .lines()
        .find(|l| l.contains("cube.stl") && l.contains("12 facets"))
        .unwrap_or_else(|| panic!("no one-line chip for the model:\n{text}"));
    assert!(line.contains("2.0 x 2.0 x 2.0 mm"), "{line}");
    assert!(
        line.contains("2 KiB") || line.contains("KiB") || line.contains(" B"),
        "{line}"
    );
    let _ = line;
}

/// A video file is routed to a video card; without kitty graphics it is the same one-line chip
/// with the file's name and size (and the duration where ffprobe can name it).
#[test]
fn a_video_attachment_is_routed_to_a_video_chip() {
    // A file named and headed like an MP4: the routing reads the name first, which is what can be
    // proved without ffmpeg on this box.
    let mut bytes = vec![0u8; 24];
    bytes[4..8].copy_from_slice(b"ftyp");
    let path = fixture("clip.mp4", &bytes);
    let mut a = an_app();
    a.set_proto(rano::term::Proto::None);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(!text.contains(PLACEHOLDER), "{text}");
    let line = text
        .lines()
        .find(|l| l.contains("clip.mp4"))
        .unwrap_or_else(|| panic!("no chip for the video:\n{text}"));
    assert!(line.contains("KiB") || line.contains(" B"), "{line}");
}

/// Under tmux every kitty sequence travels in its own DCS wrapper, and no wrapper may reach the
/// megabyte the multiplexer's input buffer drops. Both are rano's transport; the card presents
/// through it, so the picture a card uploads is wrapped whole and per sequence.
#[test]
fn tmux_wrapping_keeps_every_dcs_under_a_megabyte() {
    use rano::term::Proto;
    use rano::term::canvas::{Canvas, Options};
    // A large, incompressible canvas, so the frame is many chunks and not one.
    let mut c = Canvas::new(Options {
        id: 7,
        compress: false,
        ..Options::default()
    });
    c.layout(80, 30, Some((10, 20)));
    assert!(c.width() * c.height() * 3 > 4096 * 4);
    for (i, b) in c.pixels_mut().iter_mut().enumerate() {
        *b = (i * 37 + i / 7) as u8;
    }
    let wrapped = c.present(Proto::KittyPassthrough);
    let text = String::from_utf8_lossy(&wrapped);
    let wrappers: Vec<&str> = text.split("\x1bPtmux;").skip(1).collect();
    assert!(
        wrappers.len() > 1,
        "one DCS for the whole frame: {} bytes",
        wrapped.len()
    );
    for w in &wrappers {
        let body = w.split("\x1b\\").next().unwrap_or(w);
        assert!(
            body.len() < 1024 * 1024,
            "a DCS wrapper is {} bytes, past the megabyte tmux drops",
            body.len()
        );
        assert!(
            !body.contains("\x1b_G") || body.contains("\x1b\x1b_G"),
            "a kitty sequence escaped the wrapper"
        );
    }
    // Every kitty sequence is inside a wrapper: strip the wrappers and nothing kitty is left.
    let mut outside = String::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("\x1bPtmux;") {
        outside.push_str(&rest[..start]);
        let after = &rest[start + "\x1bPtmux;".len()..];
        let end = after
            .find("\x1b\\")
            .map(|i| start + "\x1bPtmux;".len() + i + 2)
            .unwrap_or(rest.len());
        rest = &rest[end..];
    }
    outside.push_str(rest);
    assert!(
        !outside.contains("\x1b_G"),
        "a kitty sequence escaped the wrapper: {outside:?}"
    );
    // And a kitty (non-tmux) terminal gets the same sequences unwrapped.
    let plain = c.present(Proto::Kitty);
    assert!(String::from_utf8_lossy(&plain).starts_with("\x1b_Ga=T,U=1"));
}

/// The tmux cap through the actual app: the STL card's upload is wrapped when the head is in
/// passthrough mode, and every DCS it writes is under the cap.
#[test]
fn the_stl_card_upload_is_wrapped_for_tmux() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    a.set_proto(rano::term::Proto::KittyPassthrough);
    attach(&mut a, "s.0", &path, 1);
    let _ = settle(&mut a, 100, 40);
    let told = uploads(&mut a);
    let present = told
        .iter()
        .find(|u| u.contains("a=T,U=1"))
        .unwrap_or_else(|| panic!("no present: {told:?}"));
    assert!(
        present.contains("\x1bPtmux;"),
        "the card's present went out bare under tmux"
    );
    for w in present.split("\x1bPtmux;").skip(1) {
        let body = w.split("\x1b\\").next().unwrap_or(w);
        assert!(
            body.len() < 1024 * 1024,
            "a DCS wrapper is {} bytes",
            body.len()
        );
    }
}

/// Clicking the model card opens the viewer popup, and the viewer's own keys turn the model: the
/// stroke changes the picture the head presents and the popup takes the keyboard until Esc.
#[test]
fn the_model_viewer_opens_on_the_card_and_takes_its_keys() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let first = *placeholder_rows(&screen).first().expect("a card");
    a.key(Key::Click {
        x: 4,
        y: first as u16,
    });
    assert!(
        a.diff_popup.is_some(),
        "the click opened no viewer:\n{}",
        screen.join("\n")
    );
    // First frame of the popup: blank rows for the cursor placement, and a picture presented
    // at the cursor (`esc 7` move, then the kitty sequence).
    let _ = a.screen(100, 40);
    let _ = uploads(&mut a);
    a.clock(48);
    let _ = a.screen(100, 40);
    let popup = uploads(&mut a);
    let before = popup
        .iter()
        .find(|u| u.contains("a=T,p=1") && u.contains("\x1b7"))
        .or_else(|| popup.iter().find(|u| u.contains("a=T,p=1")))
        .unwrap_or_else(|| panic!("the viewer presented nothing: {popup:?}"))
        .clone();
    // An arrow turns the model: the next present carries a different picture.
    let turned = a.route(vec![Event::Key(rano::term::KeyEvent::plain(
        rano::term::KeyCode::Left,
    ))]);
    assert!(
        turned.0.is_empty(),
        "the key leaked to the composer: {:?}",
        turned.0
    );
    a.clock(64);
    let _ = a.screen(100, 40);
    let after = uploads(&mut a);
    let changed = after
        .iter()
        .find(|u| u.contains("a=T,p=1"))
        .expect("no present after the arrow");
    assert_ne!(before, *changed, "the arrow did not turn the model");
    // `q` closes the viewer.
    let _ = a.route(vec![Event::Key(rano::term::KeyEvent::char('q'))]);
    assert!(a.diff_popup.is_none(), "q did not close the viewer");
    let _ = a.screen(100, 40);
    let _ = uploads(&mut a);
}

/// A model whose name says nothing - no extension at all - is routed by its bytes, as the doc's
/// rule says.
#[test]
fn an_unnamed_stl_is_routed_by_its_bytes() {
    let path = fixture("cube", cube_stl().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "the bytes were not sniffed for a model:\n{text}"
    );
    assert!(text.contains("12 facets"), "{text}");
}

/// A Go source file that embeds a client script. Two of the script's lines start the way an OBJ
/// statement does, which is how a 39 KiB `server.go` became a mesh card whose chip printed
/// `the OBJ has no faces` (2026-12-29).
const GO_WITH_OBJ_LINES: &str = r#"package server

import "net/http"

const script = "
var v = 1;
f (1)
v 0 0 0
f 1 2 3
"

func handler(w http.ResponseWriter, r *http.Request) {
	w.Write([]byte(script))
}
"#;

/// The OBJ guess reads the file as a whole: a `v ` line and an `f ` line somewhere in loose text
/// is not a mesh, and the real cube still is.
#[test]
fn the_obj_guess_reads_the_whole_file_not_one_line_of_it() {
    use crate::app::media::{MediaKind, ModelFormat, kind_of, looks_like_obj};
    assert!(!looks_like_obj(GO_WITH_OBJ_LINES.as_bytes()));
    assert!(looks_like_obj(cube_obj().as_bytes()));
    // A name that says nothing leaves the bytes to answer, and they answer for the cube.
    assert_eq!(
        kind_of("0-mesh", Some(cube_obj().as_bytes())),
        Some(MediaKind::Model(ModelFormat::Obj))
    );
    assert_eq!(kind_of("0-cube", Some(GO_WITH_OBJ_LINES.as_bytes())), None);
    // A name that claims source answers for it whatever the bytes say.
    assert_eq!(kind_of("server.go", Some(cube_obj().as_bytes())), None);
    assert_eq!(kind_of("notes.md", Some(cube_stl().as_bytes())), None);
}

/// A `read` round over a source file is not a model card and prints no parser error: the `.go`
/// name says what the file is, so its bytes are never read for media.
#[test]
fn a_read_round_over_a_source_file_is_never_a_model_card() {
    let path = fixture("server.go", GO_WITH_OBJ_LINES.as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    read_round(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(
        a.media_cards.cards.is_empty(),
        "a Go file became a media card:\n{text}"
    );
    assert!(
        !text.contains("OBJ"),
        "a parser's words reached the row:\n{text}"
    );
}

/// The same file as an attachment: the `FileRef` route is gated by its name too.
#[test]
fn a_source_attachment_is_never_sniffed_as_a_model() {
    let path = fixture("handler.py", GO_WITH_OBJ_LINES.as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let _ = settle(&mut a, 100, 40);
    assert!(
        a.media_cards.cards.is_empty(),
        "a Python file became a card"
    );
}

/// A real OBJ whose name says nothing is still detected by its bytes.
#[test]
fn an_unnamed_obj_is_routed_by_its_bytes() {
    let path = fixture("mesh", cube_obj().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "the OBJ bytes were not sniffed:\n{text}"
    );
    assert!(text.contains("12 facets"), "{text}");
}

/// Vertices with a face that refers past them: OBJ statements through and through, so the guess
/// takes it, and nothing the parser can build.
const FACELESS_OBJ: &str = "# faceless\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 9 9 9\n";

/// A file that claims `.obj` and will not parse owns that news: the chip says why.
#[test]
fn a_broken_obj_that_claims_its_name_shows_the_parser_error() {
    let path = fixture("broken.obj", FACELESS_OBJ.as_bytes());
    let mut a = an_app();
    a.set_proto(rano::term::Proto::None);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    let line = text
        .lines()
        .find(|l| l.contains("the OBJ has no faces"))
        .unwrap_or_else(|| panic!("no chip naming why the claimed OBJ failed:\n{text}"));
    assert!(line.contains("broken.obj"), "{line}");
    assert!(line.contains('▣'), "a claimed model lost its glyph: {line}");
}

/// The same bytes under a name that says nothing are a guess, and a guess that failed is an
/// ordinary file chip: the name and the size, no model glyph and none of the parser's words.
#[test]
fn a_failed_byte_guess_is_an_ordinary_file_chip() {
    let path = fixture("guess", FACELESS_OBJ.as_bytes());
    let mut a = an_app();
    a.set_proto(rano::term::Proto::None);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    // The card exists and failed: what it must not do is tell the reader about a mesh.
    assert!(
        a.media_cards
            .cards
            .values()
            .next()
            .is_some_and(|c| c.failed.is_some()),
        "the bytes were not guessed as a model at all:\n{text}"
    );
    let line = text
        .lines()
        .find(|l| l.contains("guess") && !l.contains("[file"))
        .unwrap_or_else(|| panic!("no chip for the guessed file:\n{text}"));
    assert!(line.contains('·'), "not a chip line: {line}");
    assert!(line.contains(" B"), "the chip lost its size: {line}");
    assert!(
        !line.contains("OBJ"),
        "a guess printed a parser's words: {line}"
    );
    assert!(
        !line.contains('▣'),
        "a file that is not a model wears its glyph: {line}"
    );
}

/// The rendered STL picture is a snapshot: the same mesh and view produce the same pixels.
#[test]
fn the_stl_card_render_is_a_snapshot() {
    let path = fixture("cube.stl", cube_stl().as_bytes());
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let _ = settle(&mut a, 100, 40);
    let card = a.media_cards.cards.values().next().expect("the card");
    let canvas = card.picture().expect("the canvas");
    let px = canvas.pixels();
    assert!(!px.is_empty());
    assert!(
        px.iter().any(|b| *b > 0),
        "the model rendered nothing but the background colour"
    );
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in px {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    assert_eq!(
        (canvas.width(), canvas.height(), h),
        (480, 320, 0x413c_28ac_1ce2_0099),
        "the STL snapshot moved: {h:#018x}"
    );
}

/// One frame of the 10 fps clip this test writes. The head's clock, which is the player's only
/// clock, is walked this far at a time while the decoder works: the player is due for a frame at
/// every step, so the wait is on the decoder and not on the clock having moved yet.
const CLIP_FRAME_MS: u64 = 100;

/// The key of the media viewer the open popup holds — the viewer's canvas is named after it.
fn the_viewer_key(a: &App) -> crate::app::media::MediaKey {
    match &a.diff_popup.as_ref().expect("a popup is open").body {
        crate::app::diff_popup::PopupBody::Media { key } => key.clone(),
        other => panic!("the popup is not a media viewer: {other:?}"),
    }
}

/// The uploads the viewer's own canvas sent since the last look. Its image id is what tells that
/// picture from the card's placeholder picture, which is another canvas under another id.
fn the_viewer_uploads(a: &mut App, key: &crate::app::media::MediaKey) -> Vec<String> {
    let id = format!("i={},", crate::app::media::viewer_id(key));
    uploads(a).into_iter().filter(|u| u.contains(&id)).collect()
}

/// The distinct pictures the viewer has sent, waiting for the one that is not the canvas it laid
/// out when it opened: a frame the decoder delivered. The player is paced by `App`'s clock, which
/// a test drives by hand, while the decoder is a real ffmpeg process on the box's own clock — so
/// the clock steps one frame interval of the clip at a time and the deadline is on the real
/// condition, the picture moving, rather than on a fixed pair of ticks the decoder may or may not
/// have won.
fn until_the_viewer_shows_a_frame(
    a: &mut App,
    key: &crate::app::media::MediaKey,
    w: usize,
    h: usize,
) -> Vec<String> {
    use std::time::{Duration, Instant};
    let mut seen: Vec<String> = Vec::new();
    let mut now = a.now_ms + CLIP_FRAME_MS;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        a.clock(now);
        let _ = a.screen(w, h);
        for upload in the_viewer_uploads(a, key) {
            if !seen.contains(&upload) {
                seen.push(upload);
            }
        }
        if seen.len() > 1 {
            return seen;
        }
        match &a.media_viewer {
            Some(v) => {
                if let Some(crate::app::media::Viewer::Video { player }) = &v.view
                    && let Some(why) = player.message()
                {
                    panic!("the player stopped before it showed a frame: {why}");
                }
            }
            None => panic!("the viewer closed while it was still waiting for a frame"),
        }
        assert!(
            Instant::now() < deadline,
            "in 30 s the viewer sent one picture only — the canvas it laid out, before any frame \
             was decoded: {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
        now += CLIP_FRAME_MS;
    }
}

/// A 1-second video, generated with ffmpeg where the box has it: the card draws its first frame
/// and the viewer plays it, the space bar pauses it. Without ffmpeg/ffprobe the test skips loudly.
#[test]
fn a_video_plays_in_the_viewer() {
    let (ffmpeg, ffprobe) = (
        rano::media::video::which("ffmpeg"),
        rano::media::video::which("ffprobe"),
    );
    if ffmpeg.is_none() || ffprobe.is_none() {
        // A box with no decoder is not a box where this failed: `present` names the tool that is
        // missing and says this is not a pass, and turns it into one for a run that demands it.
        let what = match (ffmpeg.is_some(), ffprobe.is_some()) {
            (false, false) => "ffmpeg and ffprobe on PATH",
            (false, true) => "ffmpeg on PATH",
            _ => "ffprobe on PATH",
        };
        letibot_tokencore::apparatus::present(what, false);
        return;
    }
    let ffmpeg = ffmpeg.expect("both were just checked");
    let path = fixture("clip.mp4", b"");
    let ok = std::process::Command::new(ffmpeg)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=1:size=160x120:rate=10",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        panic!("ffmpeg could not generate the 1-second fixture");
    }
    let mut a = an_app();
    kitty(&mut a);
    attach(&mut a, "s.0", &path, 1);
    let screen = settle(&mut a, 100, 40);
    let text = plain(&screen);
    assert!(
        !placeholder_rows(&screen).is_empty(),
        "the video card drew no frame:\n{text}"
    );
    assert!(text.contains("clip.mp4"), "{text}");
    assert!(text.contains("0:01") || text.contains("0:00"), "{text}");
    // Click the card: the player opens, space pauses it.
    let first = *placeholder_rows(&screen).first().expect("a card");
    a.key(Key::Click {
        x: 4,
        y: first as u16,
    });
    assert!(a.diff_popup.is_some(), "the click opened no player");
    let key = the_viewer_key(&a);
    // The frame that records where the viewer's picture goes: the clock after it lays the canvas
    // out, restarts the decoder at that size and starts the wait for the first frame.
    let _ = a.screen(100, 40);
    let shown = until_the_viewer_shows_a_frame(&mut a, &key, 100, 40);
    assert!(
        shown.len() > 1,
        "the viewer presented one picture only, never a decoded frame: {shown:?}"
    );
    let _ = a.route(vec![Event::Key(rano::term::KeyEvent::char(' '))]);
    assert!(
        matches!(
            &a.media_viewer.as_ref().expect("the player is still open").view,
            Some(crate::app::media::Viewer::Video { player }) if !player.playing()
        ),
        "space did not pause the player"
    );
    let _ = a.route(vec![Event::Key(rano::term::KeyEvent::char('q'))]);
    assert!(a.diff_popup.is_none(), "q did not close the player");
}
