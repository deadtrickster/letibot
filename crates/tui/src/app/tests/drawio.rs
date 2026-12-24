//! draw.io diagrams: decoding plain and compressed pages, the in-process render to PNG, the cache
//! key, the fallback line, and the picture card a ```drawio fence or a tool's .drawio file gets.

use super::*;
use crate::app::drawio::{Decoded, decode, inflate_page, model_svg, page_count, render};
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

// --- what the renderer draws ------------------------------------------------------------

/// A model as the SVG document it is drawn into, for the tests that measure the picture.
fn svg_of(model: &str) -> String {
    model_svg(model, "light").expect("the model renders").0
}

/// The fixture's first page as an SVG document.
fn fixture_svg() -> String {
    let Decoded::Model { xml, .. } = decode(FIXTURE).expect("decodes") else {
        panic!("the fixture is a model");
    };
    svg_of(&xml)
}

/// The elements an edge's own line is drawn with. `stroke-linejoin` is on those and on nothing
/// else, so a shape or an arrow head is not mistaken for one.
fn edge_elements(svg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = svg;
    while let Some(at) = rest.find(r#"stroke-linejoin"#) {
        let start = rest[..at].rfind('<').expect("an element start");
        let end = at + rest[at..].find("/>").expect("an element end") + 2;
        out.push(rest[start..end].to_string());
        rest = &rest[end..];
    }
    out
}

/// The one edge line in a diagram.
fn one_edge(svg: &str) -> String {
    let els = edge_elements(svg);
    assert_eq!(els.len(), 1, "exactly one edge was expected:\n{svg}");
    els.into_iter().next().unwrap()
}

fn nums(s: &str) -> Vec<f64> {
    s.split([',', ' ', '\n'])
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>().expect("a coordinate"))
        .collect()
}

/// A polyline's points.
fn polyline_points(el: &str) -> Vec<(f64, f64)> {
    let inner = el
        .split_once(r#"points=""#)
        .expect("a points attribute")
        .1
        .split_once('"')
        .expect("a closed attribute")
        .0;
    inner
        .split_whitespace()
        .map(|p| {
            let n = nums(p);
            (n[0], n[1])
        })
        .collect()
}

/// The `d` of a path element.
fn path_d(el: &str) -> String {
    el.split_once(r#"d=""#)
        .expect("a path")
        .1
        .split_once('"')
        .expect("a closed attribute")
        .0
        .to_string()
}

/// A path's `d` as its commands and the numbers each carries.
fn path_commands(d: &str) -> Vec<(char, Vec<f64>)> {
    let mut out = Vec::new();
    let mut rest = d;
    while let Some(i) = rest.find(|c: char| c.is_ascii_alphabetic()) {
        let cmd = rest[..i + 1].chars().next().unwrap();
        let tail = &rest[i + 1..];
        let end = tail
            .find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        out.push((cmd, nums(&tail[..end])));
        rest = &rest[i + 1 + end..];
    }
    out
}

/// The points a path runs through: every `M` and `L`, and the end of every `C` and `Q`. The
/// numbers before those are control points, which sit off the curve.
fn on_curve(d: &str) -> Vec<(f64, f64)> {
    path_commands(d)
        .iter()
        .map(|(c, n)| match c {
            'C' | 'Q' => (n[n.len() - 2], n[n.len() - 1]),
            _ => (n[0], n[1]),
        })
        .collect()
}

fn near(a: (f64, f64), b: (f64, f64), eps: f64) -> bool {
    (a.0 - b.0).abs() <= eps && (a.1 - b.1).abs() <= eps
}

/// The distance from `p` to the segment `a`-`b`.
fn to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0)
    };
    ((p.0 - a.0 - dx * t).hypot(p.1 - a.1 - dy * t)).max(0.0)
}

/// Whether a point lies on the outline of a shape drawn at `x`,`y`,`w`,`h`: the shape's own edge,
/// not the box drawn around it. The outlines are written out again here on purpose - the test
/// says where draw.io puts an outline, not what this renderer happens to compute.
fn on_shape_outline(shape: &str, r: (f64, f64, f64, f64), p: (f64, f64)) -> bool {
    let (x, y, w, h) = r;
    let (cx, cy, hw, hh) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
    let on_ring = |pts: &[(f64, f64)]| {
        (0..pts.len()).any(|i| to_segment(p, pts[i], pts[(i + 1) % pts.len()]) < 0.3)
    };
    match shape {
        "rect" => on_ring(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)]),
        "ellipse" => (((p.0 - cx) / hw).powi(2) + ((p.1 - cy) / hh).powi(2) - 1.0).abs() < 0.02,
        "rhombus" => ((p.0 - cx).abs() / hw + (p.1 - cy).abs() / hh - 1.0).abs() < 0.02,
        "triangle" => on_ring(&[(x, y), (x + w, cy), (x, y + h)]),
        "hexagon" => {
            let s = w * 0.25;
            on_ring(&[
                (x + s, y),
                (x + w - s, y),
                (x + w, cy),
                (x + w - s, y + h),
                (x + s, y + h),
                (x, cy),
            ])
        }
        "parallelogram" => {
            let s = w * 0.2;
            on_ring(&[(x + s, y), (x + w, y), (x + w - s, y + h), (x, y + h)])
        }
        "note" => {
            let s = 20.0f64.min(w / 2.0).min(h / 2.0);
            on_ring(&[
                (x, y),
                (x + w - s, y),
                (x + w, y + s),
                (x + w, y + h),
                (x, y + h),
            ])
        }
        "cylinder" | "cylinder3" | "datastore" => {
            // Two half-ellipses of `e` over the half-width, joined by the two sides.
            let e = (h * 0.15).min(20.0);
            let side = (p.0 - x).abs() < 0.3 || (p.0 - (x + w)).abs() < 0.3;
            let within = p.1 > y + e - 0.3 && p.1 < y + h - e + 0.3;
            let cap = |cy: f64| (((p.0 - cx) / hw).powi(2) + ((p.1 - cy) / e).powi(2) - 1.0).abs();
            (side && within)
                || (p.1 < cy && cap(y + e) < 0.02)
                || (p.1 > cy && cap(y + h - e) < 0.02)
        }
        "document" => {
            let s = h * 0.15;
            let straight = to_segment(p, (x, y), (x + w, y)).min(
                to_segment(p, (x + w, y), (x + w, y + h - s)).min(to_segment(
                    p,
                    (x, y),
                    (x, y + h - s),
                )),
            ) < 0.3;
            // The wave: two quadratics, right to left along the bottom.
            let quad = |from: (f64, f64), ctrl: (f64, f64), to: (f64, f64)| {
                let at = |t: f64| {
                    let (a, m, c) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t);
                    (
                        a * from.0 + m * ctrl.0 + c * to.0,
                        a * from.1 + m * ctrl.1 + c * to.1,
                    )
                };
                (0..60).any(|k| to_segment(p, at(k as f64 / 60.0), at((k + 1) as f64 / 60.0)) < 0.3)
            };
            straight
                || quad(
                    (x + w, y + h - s),
                    (x + w * 0.75, y + h - 2.0 * s),
                    (cx, y + h - s),
                )
                || quad((cx, y + h - s), (x + w * 0.25, y + h), (x, y + h - s))
        }
        _ => panic!("no outline written for {shape}"),
    }
}

/// The box every shape in the outline test is drawn in, and the four points an edge is aimed at:
/// the corners of that box, which is exactly where the outline and the box part company.
const SHAPE_BOX: (f64, f64, f64, f64) = (200.0, 100.0, 120.0, 90.0);

/// One shape and one edge aimed at `aim`, so the edge's own end is the shape's outline.
fn edge_aimed_at(shape: &str, aim: (f64, f64)) -> Vec<(f64, f64)> {
    let model = format!(
        r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="v" style="{shape};html=1;" vertex="1" parent="1"><mxGeometry x="{}" y="{}" width="{}" height="{}" as="geometry"/></mxCell><mxCell id="e" style="html=1;endArrow=none;" edge="1" parent="1" source="v"><mxGeometry relative="1" as="geometry"><mxPoint x="{ax}" y="{ay}" as="targetPoint"/></mxGeometry></mxCell></root></mxGraphModel>"#,
        SHAPE_BOX.0,
        SHAPE_BOX.1,
        SHAPE_BOX.2,
        SHAPE_BOX.3,
        ax = aim.0,
        ay = aim.1
    );
    polyline_points(&one_edge(&svg_of(&model)))
}

/// An edge does not stop at the box drawn around a shape: it stops on the shape. The aim is a
/// corner of the box, where every non-rectangular outline is furthest inside it.
#[test]
fn an_edge_ends_on_the_outline_of_the_shape_it_reaches() {
    let (x, y, w, h) = SHAPE_BOX;
    let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)];
    for shape in [
        "rect",
        "ellipse",
        "rhombus",
        "triangle",
        "hexagon",
        "parallelogram",
        "note",
        "cylinder",
        "cylinder3",
        "datastore",
        "document",
    ] {
        for aim in corners {
            let pts = edge_aimed_at(shape, aim);
            assert!(
                on_shape_outline(shape, SHAPE_BOX, pts[0]),
                "{shape}: an edge aimed at ({}, {}) ends at {:?}, which is not on the outline",
                aim.0,
                aim.1,
                pts[0]
            );
        }
    }
}

/// The fixture's "Process the request" → "DB" edge. `db` is a `cylinder3` inside the `Storage`
/// swimlane, so its box is the lane's origin plus its own geometry: 480+60, 120+50.
#[test]
fn the_fixtures_edge_into_the_cylinder_ends_on_the_cylinders_side() {
    let svg = fixture_svg();
    let (x, y, w, h): (f64, f64, f64, f64) = (540.0, 170.0, 80.0, 90.0);
    let cap = (h * 0.15).min(20.0);
    // The one edge that starts on the work box's right side, at x = 260 + 140, and the open arrow
    // head drawn at its end: the line stops short by the head's length, so the tip is what lands
    // on the outline.
    let line = edge_elements(&svg)
        .into_iter()
        .find(|el| {
            let p = polyline_points(el);
            (p[0].0 - 400.0).abs() < 0.5 && p[0].1 > y && p[0].1 < y + h
        })
        .expect("the edge into the cylinder");
    let after = &svg[svg.find(&line).expect("the edge in the document") + line.len()..];
    let head = &after[..after.find("/>").expect("the arrow head") + 2];
    let tip = *polyline_points(head)
        .get(1)
        .expect("an open head is three points, the tip in the middle");
    let on_a_side = (tip.0 - x).abs() < 0.5 || (tip.0 - (x + w)).abs() < 0.5;
    assert!(
        on_a_side && tip.1 > y + cap && tip.1 < y + h - cap,
        "the arrow tip is at ({:.1}, {:.1}); the cylinder's sides run at x = {x} and {:.1}, between {:.1} and {:.1}",
        tip.0,
        tip.1,
        x + w,
        y + cap,
        y + h - cap
    );
}

/// Two boxes and the waypoints the curved and rounded tests send an edge through.
fn four_point_edge(style: &str) -> String {
    format!(
        r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="a" style="" vertex="1" parent="1"><mxGeometry x="40" y="40" width="100" height="60" as="geometry"/></mxCell><mxCell id="b" style="" vertex="1" parent="1"><mxGeometry x="300" y="240" width="100" height="60" as="geometry"/></mxCell><mxCell id="e" style="{style}" edge="1" parent="1" source="a" target="b"><mxGeometry relative="1" as="geometry"><Array as="points"><mxPoint x="240" y="70"/><mxPoint x="240" y="270"/></Array></mxGeometry></mxCell></root></mxGraphModel>"#
    )
}

/// `curved=1` is a curve, not a polyline: the route is drawn as cubic segments that run through
/// the clipped ends and every waypoint, and join without a kink.
#[test]
fn a_curved_edge_is_drawn_as_a_smooth_curve_through_its_points() {
    let svg = svg_of(&four_point_edge(
        "curved=1;html=1;endArrow=none;edgeStyle=none;",
    ));
    let el = one_edge(&svg);
    assert!(
        el.starts_with(r#"<path d="M"#),
        "a curved edge is a path: {el}"
    );
    let d = path_d(&el);
    let cmds = path_commands(&d);
    assert_eq!(cmds[0].0, 'M', "{d}");
    assert_eq!(cmds.len(), 4, "one cubic per span between four points: {d}");
    assert!(
        cmds[1..].iter().all(|(c, _)| *c == 'C'),
        "cubic segments, not lines: {d}"
    );
    let on = on_curve(&d);
    assert!(
        near(on[1], (240.0, 70.0), 0.2),
        "the first waypoint: {on:?}"
    );
    assert!(near(on[2], (240.0, 270.0), 0.2), "the second: {on:?}");
    // Every join between two cubics is smooth: the control points on either side of the shared
    // point, and the point itself, are in one line.
    for i in 1..cmds.len() - 1 {
        let (_, n) = &cmds[i];
        let (_, next) = &cmds[i + 1];
        let (p, out_c, in_c) = ((n[4], n[5]), (n[2], n[3]), (next[0], next[1]));
        let cross = (out_c.0 - p.0) * (in_c.1 - p.1) - (out_c.1 - p.1) * (in_c.0 - p.0);
        assert!(
            cross.abs() < 0.5,
            "the curve kinks at ({:.1}, {:.1}): {d}",
            p.0,
            p.1
        );
    }
    // The same edge without `curved=1` is still the straight-line route it always was.
    let straight = one_edge(&svg_of(&four_point_edge(
        "html=1;endArrow=none;edgeStyle=none;",
    )));
    assert!(
        straight.starts_with(r#"<polyline points=""#),
        "an uncurved edge stays a polyline: {straight}"
    );
}

/// `rounded=1` on an edge takes each bend on an arc instead of a corner: the bend is the arc's
/// control point, and the arc meets the two spans within its radius of it.
#[test]
fn a_rounded_edge_takes_its_bends_on_an_arc() {
    let svg = svg_of(&four_point_edge(
        "edgeStyle=orthogonalEdgeStyle;rounded=1;html=1;endArrow=none;",
    ));
    let d = path_d(&one_edge(&svg));
    let cmds = path_commands(&d);
    let arcs: Vec<&Vec<f64>> = cmds
        .iter()
        .filter(|(c, _)| *c == 'Q')
        .map(|(_, n)| n)
        .collect();
    assert_eq!(arcs.len(), 2, "one arc at each bend: {d}");
    for (arc, bend) in arcs.iter().zip([(240.0, 70.0), (240.0, 270.0)]) {
        assert!(
            near((arc[0], arc[1]), bend, 0.2),
            "the arc's control point should be the bend {bend:?}: {d}"
        );
        let r = (arc[2] - bend.0).hypot(arc[3] - bend.1);
        assert!(
            r > 0.0 && r <= 10.05,
            "the arc meets the span {:.1} from the bend, over the 10 it is allowed: {d}",
            r
        );
    }
    let sharp = one_edge(&svg_of(&four_point_edge(
        "edgeStyle=orthogonalEdgeStyle;html=1;endArrow=none;",
    )));
    assert!(
        sharp.starts_with(r#"<polyline points=""#),
        "an unrounded edge keeps its corners: {sharp}"
    );
}

/// Two boxes and the edge between them, for the elbow tests: the source is above-left of the
/// target, so an elbow that leaves one side and enters another has to choose which way round.
fn elbow_model(style: &str) -> String {
    format!(
        r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="a" style="" vertex="1" parent="1"><mxGeometry x="100" y="100" width="80" height="60" as="geometry"/></mxCell><mxCell id="b" style="" vertex="1" parent="1"><mxGeometry x="300" y="200" width="80" height="60" as="geometry"/></mxCell><mxCell id="e" style="{style}" edge="1" parent="1" source="a" target="b"><mxGeometry relative="1" as="geometry"/></mxCell></root></mxGraphModel>"#
    )
}

/// Whether the middle of the segment `a`-`b` is inside the box `r`. A box shrunk by a unit: an
/// edge that leaves a side square on touches the boundary and is not inside it.
fn through(a: (f64, f64), b: (f64, f64), r: (f64, f64, f64, f64)) -> bool {
    let (x, y, w, h) = (r.0 + 1.0, r.1 + 1.0, r.2 - 2.0, r.3 - 2.0);
    let mut t = 0.05;
    while t < 1.0 {
        let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        if p.0 > x && p.0 < x + w && p.1 > y && p.1 < y + h {
            return true;
        }
        t += 0.05;
    }
    false
}

/// An elbow edge that is told which sides to leave and enter goes round the boxes. Both ends here
/// are the west sides, so the route has to get outside the source's own box to reach the target.
#[test]
fn an_elbow_edge_goes_round_a_box_it_was_told_to_leave_from_its_far_side() {
    let src = (100.0, 100.0, 80.0, 60.0);
    let dst = (300.0, 200.0, 80.0, 60.0);
    let pts = polyline_points(&one_edge(&svg_of(&elbow_model(
        "edgeStyle=orthogonalEdgeStyle;exitX=0;exitY=0.5;entryX=0;entryY=0.5;endArrow=none;html=1",
    ))));
    assert!(
        near(pts[0], (100.0, 130.0), 0.05),
        "the edge should leave the exit side, not the box: {pts:?}"
    );
    assert!(
        near(*pts.last().unwrap(), (300.0, 230.0), 0.05),
        "the edge should arrive at the entry side: {pts:?}"
    );
    assert!(
        pts[1].0 < 100.0,
        "leaving the west side, the first step should go west, away from the target: {pts:?}"
    );
    for w in pts.windows(2) {
        for r in [src, dst] {
            assert!(
                !through(w[0], w[1], r),
                "the run {:?}-{:?} cuts through the box at ({}, {})",
                w[0],
                w[1],
                r.0,
                r.1
            );
        }
    }
}

/// The plain elbow, with no exit or entry to honour, still crosses between the two boxes at the
/// midpoint of their facing sides - what every diagram drawn before this relied on.
#[test]
fn a_plain_elbow_still_crosses_at_the_midpoint() {
    let pts = polyline_points(&one_edge(&svg_of(&elbow_model(
        "edgeStyle=orthogonalEdgeStyle;html=1;endArrow=none;",
    ))));
    assert_eq!(
        pts,
        vec![
            (180.0, 130.0),
            (240.0, 130.0),
            (240.0, 230.0),
            (300.0, 230.0)
        ],
        "the elbow should leave the east side and enter the west, turning halfway"
    );
}

/// `html=1` text is not written out as markup: the tags style the run they wrap, and nothing else.
#[test]
fn inline_html_in_a_label_styles_the_run_it_wraps() {
    let model = r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="v" value="&lt;b&gt;Bold&lt;/b&gt; plain &lt;i&gt;slanted&lt;/i&gt; &lt;u&gt;underlined&lt;/u&gt; &lt;font color=&quot;#ff0000&quot;&gt;red&lt;/font&gt; end" style="html=1;align=left;" vertex="1" parent="1"><mxGeometry x="40" y="40" width="400" height="60" as="geometry"/></mxCell></root></mxGraphModel>"#;
    let svg = svg_of(model);
    for want in [
        r#"font-weight="bold">Bold</tspan>"#,
        r#"> plain </tspan>"#,
        r#"font-style="italic">slanted</tspan>"#,
        r#"text-decoration="underline">underlined</tspan>"#,
        r##"fill="#ff0000">red</tspan>"##,
        r#"> end</tspan>"#,
    ] {
        assert!(svg.contains(want), "the label should hold {want}:\n{svg}");
    }
    assert!(!svg.contains("&lt;b&gt;"), "the markup is not drawn: {svg}");
    // The fixture's `<b>Process</b> the request`: the bold stops where the tag does.
    let fx = fixture_svg();
    assert!(
        fx.contains(r#"font-weight="bold">Process</tspan>"#),
        "the fixture's bold run: {fx}"
    );
    assert!(
        fx.contains(r#"font-weight="bold">Process</tspan><tspan> the request</tspan>"#),
        "the rest of the fixture's label is not bold: {fx}"
    );
}

/// The cell's own `fontStyle` is what the runs start from: markup adds to it and takes nothing off.
#[test]
fn the_cells_font_style_is_the_default_the_runs_start_from() {
    let model = r#"<mxGraphModel><root><mxCell id="0"/><mxCell id="1" parent="0"/><mxCell id="v" value="&lt;i&gt;both&lt;/i&gt; tail" style="html=1;fontStyle=1;align=left;" vertex="1" parent="1"><mxGeometry x="40" y="40" width="400" height="60" as="geometry"/></mxCell></root></mxGraphModel>"#;
    let svg = svg_of(model);
    assert!(
        svg.contains(r#"font-weight="bold" font-style="italic">both</tspan>"#),
        "the italic run keeps the cell's bold:\n{svg}"
    );
    assert!(
        svg.contains(r#"font-weight="bold"> tail</tspan>"#),
        "the text after it is still bold:\n{svg}"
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
            blobs: Vec::new(),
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
