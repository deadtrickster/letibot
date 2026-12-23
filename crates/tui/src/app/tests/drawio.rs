//! draw.io diagrams: decoding plain and compressed pages, the in-process render to PNG, the cache
//! key, the fallback line, and the picture card a ```drawio fence or a tool's .drawio file gets.

use super::*;
use crate::app::drawio::{Decoded, decode, inflate_page, page_count, render};
use crate::app::mermaid::{Kind, cache_key, cache_key_of, cache_path, width_px};
use crate::ui::transcript::mermaid::fences;
use std::sync::Arc;
use std::sync::atomic::Ordering;

const PLACEHOLDER: char = '\u{10EEEE}';
const FIXTURE: &str = include_str!("../../../tests/fixtures/drawio/fixture.drawio");
const COMPRESSED: &str = include_str!("../../../tests/fixtures/drawio/compressed.drawio");

fn unique_dir(tag: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "lb-drawio-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png_size(png: &[u8]) -> (u32, u32) {
    let (w, h) = crate::ui::render::picture_size(png);
    (w.expect("a width"), h.expect("a height"))
}

/// Decode a PNG's pixels just far enough to count the ones that are not the background.
fn non_background_pixels(png: &[u8]) -> usize {
    let pm = resvg::tiny_skia::Pixmap::decode_png(png).expect("a decodable PNG");
    let px = pm.pixels();
    let bg = px[0];
    px.iter().filter(|p| **p != bg).count()
}

fn model_of(d: Decoded) -> (String, usize) {
    match d {
        Decoded::Model { xml, pages } => (xml, pages),
        Decoded::Svg(_) => panic!("a model, not an SVG"),
    }
}

// --- decoding ---------------------------------------------------------------------------

#[test]
fn a_plain_mxfile_decodes_to_its_first_page() {
    let (xml, pages) = model_of(decode(FIXTURE).expect("decodes"));
    assert_eq!(pages, 2);
    assert!(xml.starts_with("<mxGraphModel"), "{xml}");
    assert!(xml.contains("id=\"start\""), "the first page");
    assert!(!xml.contains("Page two"), "only the first page");
}

#[test]
fn a_compressed_mxfile_decodes_to_the_same_model() {
    let (plain, _) = model_of(decode(FIXTURE).unwrap());
    let (xml, pages) = model_of(decode(COMPRESSED).expect("decodes"));
    assert_eq!(pages, 3);
    assert_eq!(xml, plain, "deflate+base64+URI decoding is lossless");
}

#[test]
fn a_bare_graph_model_is_one_page() {
    let src = r#"<mxGraphModel><root><mxCell id="0"/></root></mxGraphModel>"#;
    let (xml, pages) = model_of(decode(src).unwrap());
    assert_eq!((xml.as_str(), pages), (src, 1));
}

#[test]
fn garbage_is_refused_with_a_reason() {
    assert!(
        decode("not xml at all")
            .unwrap_err()
            .contains("not draw.io XML")
    );
    assert!(
        decode("<html/>")
            .unwrap_err()
            .contains("not a draw.io diagram")
    );
    assert!(decode("<mxfile/>").unwrap_err().contains("no <diagram>"));
    assert!(inflate_page("@@@").is_err());
    assert!(
        decode(r#"<mxfile><diagram>AAAA</diagram></mxfile>"#).is_err(),
        "a page that does not inflate to a model"
    );
}

#[test]
fn page_count_reads_plain_and_escaped_diagrams() {
    assert_eq!(page_count(FIXTURE), 2);
    assert_eq!(page_count(COMPRESSED), 3);
    assert_eq!(
        page_count("<svg content=\"&lt;mxfile&gt;&lt;diagram/&gt;\"/>"),
        1
    );
    assert_eq!(page_count("<mxGraphModel/>"), 1);
}

#[test]
fn drawio_paths_are_known_by_their_names() {
    for p in [
        "a.drawio",
        "b/c.DRAWIO",
        "x.drawio.svg",
        "x.drawio.png",
        "x.drawio.xml",
    ] {
        assert!(crate::app::drawio::is_drawio_path(p), "{p}");
    }
    for p in ["a.svg", "drawio.md", "a.xml"] {
        assert!(!crate::app::drawio::is_drawio_path(p), "{p}");
    }
}

// --- render -------------------------------------------------------------------------------

#[test]
fn the_fixture_renders_to_a_png_at_the_card_width() {
    let png = render(FIXTURE, "light", 960).expect("renders");
    let (w, h) = png_size(&png);
    assert_eq!(w, 960, "rendered at the asked width");
    // The fixture is ~664×364 units with its margin: the shape is kept.
    assert!(h > 400 && h < 700, "{w}×{h}");
    assert!(
        non_background_pixels(&png) > 10_000,
        "shapes, edges and labels drew"
    );
}

#[test]
fn light_and_dark_render_differently_and_both_draw() {
    let light = render(FIXTURE, "light", 480).unwrap();
    let dark = render(FIXTURE, "dark", 480).unwrap();
    assert_ne!(light, dark);
    assert!(non_background_pixels(&dark) > 2_000);
}

#[test]
fn the_compressed_fixture_renders_the_same_picture() {
    assert_eq!(
        render(COMPRESSED, "light", 480).unwrap(),
        render(FIXTURE, "light", 480).unwrap()
    );
}

#[test]
fn an_svg_export_is_rasterised_as_it_is() {
    let svg = r##"<?xml version="1.0"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" content="&lt;mxfile&gt;&lt;diagram/&gt;&lt;/mxfile&gt;"><rect x="10" y="10" width="180" height="80" fill="#dae8fc" stroke="#000"/></svg>"##;
    let png = render(svg, "dark", 400).expect("renders");
    assert_eq!(png_size(&png), (400, 200));
    assert!(non_background_pixels(&png) > 10_000);
}

#[test]
fn an_svg_export_draws_its_text_fallback_not_its_html() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60"><switch><foreignObject width="100%" height="100%" requiredFeatures="http://www.w3.org/TR/SVG11/feature#Extensibility"><div xmlns="http://www.w3.org/1999/xhtml">Label</div></foreignObject><text x="100" y="40" font-size="30" text-anchor="middle">Label</text></switch></svg>"##;
    let png = render(svg, "light", 200).expect("renders");
    assert!(non_background_pixels(&png) > 100, "the fallback text drew");
}

#[test]
fn an_empty_diagram_is_a_reason_not_a_blank_picture() {
    let src =
        r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/></root></mxGraphModel>"#;
    assert_eq!(
        render(src, "light", 400).unwrap_err(),
        "the diagram is empty"
    );
}

#[test]
fn a_huge_diagram_is_bounded_in_pixels() {
    let src = r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="a" vertex="1" parent="1"><mxGeometry x="0" y="0" width="100" height="200000" as="geometry"/></mxCell></root></mxGraphModel>"#;
    let (w, h) = png_size(&render(src, "light", 1600).unwrap());
    assert!(h <= 4_096 && w >= 1, "{w}×{h}");
}

#[test]
fn too_many_cells_are_refused() {
    let mut src = String::from(r#"<mxGraphModel><root><mxCell id="0"/>"#);
    for i in 0..6_000 {
        src.push_str(&format!(r#"<mxCell id="c{i}" parent="0"/>"#));
    }
    src.push_str("</root></mxGraphModel>");
    assert!(render(&src, "light", 400).unwrap_err().contains("cells"));
}

#[test]
fn the_drawio_cache_key_is_its_own_and_covers_source_theme_and_width() {
    let k = cache_key_of(Kind::Drawio, FIXTURE, "light", 960);
    assert_ne!(k, cache_key(FIXTURE, "light", 960), "never a mermaid key");
    assert_eq!(k, cache_key_of(Kind::Drawio, FIXTURE, "light", 960));
    assert_ne!(k, cache_key_of(Kind::Drawio, FIXTURE, "dark", 960));
    assert_ne!(k, cache_key_of(Kind::Drawio, FIXTURE, "light", 961));
    assert_ne!(k, cache_key_of(Kind::Drawio, COMPRESSED, "light", 960));
    assert_eq!(
        cache_key_of(Kind::Mermaid, "graph TD", "light", 1),
        cache_key("graph TD", "light", 1)
    );
}

// --- the transcript -----------------------------------------------------------------------

fn fence(src: &str) -> String {
    format!("here:\n```drawio\n{}\n```\nafter\n", src.trim())
}

fn app_with_reply(text: &str) -> App {
    let mut a = app();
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
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a.mermaid.cache_dir = unique_dir("cache");
    a
}

fn with_pictures(a: &mut App) {
    a.set_proto(rano::term::Proto::Kitty);
    let _ = a.screen(100, 30);
}

fn settle(a: &mut App) {
    for _ in 0..2_000 {
        a.clock(1_000);
        if !a.mermaid_busy() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the drawio render never settled");
}

fn placeholder_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains(PLACEHOLDER))
        .map(|(y, _)| y)
        .collect()
}

#[test]
fn a_drawio_fence_is_found_as_a_drawio_diagram() {
    let fs = fences(&fence(FIXTURE));
    assert_eq!(fs.len(), 1);
    assert_eq!(fs[0].kind, Kind::Drawio);
    assert!(fs[0].closed);
    let both = fences("```mermaid\ngraph TD\n```\n```draw.io\n<mxfile/>\n```\n");
    assert_eq!(
        both.iter().map(|f| (f.index, f.kind)).collect::<Vec<_>>(),
        vec![(0, Kind::Mermaid), (1, Kind::Drawio)]
    );
}

#[test]
fn a_drawio_fence_renders_in_process_without_render_config() {
    let mut a = app_with_reply(&fence(COMPRESSED));
    with_pictures(&mut a);
    settle(&mut a);
    let held = a
        .mermaid
        .held("s.0", 0)
        .expect("the picture landed")
        .clone();
    assert_eq!(
        held.px.0,
        width_px(a.cfg.width),
        "rendered at the card width"
    );
    let screen = a.screen(100, 40);
    let joined = screen.join("\n");
    assert!(!placeholder_rows(&screen).is_empty(), "{joined}");
    assert!(
        screen.iter().any(|l| l.contains("drawio")
            && l.contains("page 1 of 3")
            && l.contains("click to open")),
        "the header names the kind and the page:\n{joined}"
    );
    assert!(
        !joined.contains("mxfile"),
        "the source is replaced:\n{joined}"
    );
    // Cached under the drawio key, so the next head renders nothing.
    let ck = cache_key_of(
        Kind::Drawio,
        &fences(&fence(COMPRESSED))[0].source(),
        crate::app::mermaid::theme_of(a.cfg.light),
        held.px.0,
    );
    assert!(cache_path(&a.mermaid.cache_dir, &ck).is_file());
    // The same placement path as mermaid: an upload and a placement, once.
    let ups = a.take_image_uploads();
    assert_eq!(ups.len(), 2, "an upload and a placement");
    let place = String::from_utf8_lossy(&ups[1]).to_string();
    assert!(place.contains("U=1"), "{place}");
    assert!(place.contains(&format!("i={}", held.id)), "{place}");
}

#[test]
fn a_cached_drawio_picture_needs_no_render() {
    let mut a = app_with_reply(&fence(FIXTURE));
    with_pictures(&mut a);
    let src = fences(&fence(FIXTURE))[0].source();
    let theme = crate::app::mermaid::theme_of(a.cfg.light);
    let ck = cache_key_of(Kind::Drawio, &src, theme, width_px(a.cfg.width));
    std::fs::write(
        cache_path(&a.mermaid.cache_dir, &ck),
        letibot_transcript::testing::png(30, 20),
    )
    .unwrap();
    a.mermaid.drawio_reader = Some(Arc::new(|_| panic!("the cache was not read first")));
    settle(&mut a);
    assert_eq!(a.mermaid.held("s.0", 0).map(|h| h.px), Some((30, 20)));
}

#[test]
fn a_broken_drawio_fence_keeps_its_source_and_says_why() {
    let mut a = app_with_reply("```drawio\n<mxfile><diagram>%%%</diagram></mxfile>\n```\n");
    with_pictures(&mut a);
    settle(&mut a);
    let screen = a.screen(100, 40);
    let joined = screen.join("\n");
    assert!(joined.contains("<mxfile>"), "the source stays:\n{joined}");
    assert!(
        screen
            .iter()
            .any(|l| l.contains("drawio · ") && l.contains("neither XML nor compressed")),
        "{joined}"
    );
    assert!(placeholder_rows(&screen).is_empty());
}

#[test]
fn a_terminal_without_pictures_keeps_the_drawio_source_and_says_why() {
    let mut a = app_with_reply(&fence(FIXTURE));
    let _ = a.screen(100, 40);
    settle(&mut a);
    assert!(a.mermaid.held("s.0", 0).is_none(), "nothing rendered");
    let screen = a.screen(100, 60);
    let joined = screen.join("\n");
    assert!(
        joined.contains("drawio · this terminal draws no pictures"),
        "{joined}"
    );
}

#[test]
fn a_slow_drawio_render_times_out_with_a_reason() {
    let mut a = app_with_reply(&fence(FIXTURE));
    with_pictures(&mut a);
    a.mermaid.drawio_reader = Some(Arc::new(|_| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        Err("late".into())
    }));
    a.clock(1_000);
    assert!(a.mermaid_busy());
    a.clock(1_000 + crate::app::mermaid::TIMEOUT_MS);
    assert_eq!(a.mermaid.failed("s.0", 0), Some("the renderer timed out"));
}

/// A tool that read a .drawio file: its row carries the same card, keyed by the result row.
#[test]
fn a_drawio_file_a_tool_read_gets_a_picture_card() {
    let dir = unique_dir("file");
    let path = dir.join("flow.drawio");
    std::fs::write(&path, FIXTURE).unwrap();
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.mermaid.cache_dir = unique_dir("cache");
    let args = serde_json::json!({ "path": path.display().to_string() }).to_string();
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: "reading".into(),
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
        2,
        "s.1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "1| <mxfile>".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
        },
    );
    with_pictures(&mut a);
    settle(&mut a);
    assert!(a.mermaid.held("s.1", 0).is_some(), "the file rendered");
    let screen = a.screen(100, 60);
    let joined = screen.join("\n");
    assert!(
        screen
            .iter()
            .any(|l| l.contains("drawio · flow.drawio · page 1 of 2")),
        "{joined}"
    );
    assert!(!placeholder_rows(&screen).is_empty(), "{joined}");
    assert!(
        !a.mermaid_rows.is_empty(),
        "the card's rows are clickable like a fence's"
    );
}

/// Render a file to a PNG for a person to look at: `LETIBOT_DRAWIO_IN`, `LETIBOT_DRAWIO_PNG`,
/// `LETIBOT_DRAWIO_THEME`. Run with `--ignored`.
#[test]
#[ignore]
fn render_the_file_named_by_the_environment() {
    let (Some(src), Some(out)) = (
        std::env::var_os("LETIBOT_DRAWIO_IN"),
        std::env::var_os("LETIBOT_DRAWIO_PNG"),
    ) else {
        return;
    };
    let theme = std::env::var("LETIBOT_DRAWIO_THEME").unwrap_or_else(|_| "light".into());
    let text = std::fs::read_to_string(src).unwrap();
    std::fs::write(out, render(&text, &theme, 1200).unwrap()).unwrap();
}

/// Write the frames a ```drawio reply draws, with pictures and without, for a person to look at:
/// `LETIBOT_DRAWIO_FRAMES` names the directory. Run with `--ignored`.
#[test]
#[ignore]
fn write_the_frames_a_drawio_reply_draws() {
    let Some(dir) = std::env::var_os("LETIBOT_DRAWIO_FRAMES") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let text = format!("The flow, as a diagram:\n{}", fence(COMPRESSED));
    let mut a = app_with_reply(&text);
    with_pictures(&mut a);
    settle(&mut a);
    std::fs::write(dir.join("pictures.ansi"), a.screen(100, 40).join("\r\n")).unwrap();
    let mut b = app_with_reply(&text);
    let _ = b.screen(100, 40);
    settle(&mut b);
    std::fs::write(dir.join("no-pictures.ansi"), b.screen(100, 40).join("\r\n")).unwrap();
}
