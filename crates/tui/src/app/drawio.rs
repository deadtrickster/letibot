//! draw.io diagrams drawn in-process: the mxGraph model written out as SVG here, rasterised by
//! resvg with the box's own fonts. No Electron export and no render service, so a draw.io card
//! needs no `[render]` config and gives the same PNG for the same source on every head.
//!
//! The converter draws the shapes diagrams are mostly made of - rectangles (square and rounded),
//! ellipses, rhombi, triangles, hexagons, parallelograms, cylinders, notes, documents, actors,
//! text, swimlanes and groups - and edges as straight, orthogonal or curved lines with arrow heads
//! and labels, clipped to the outline of whichever shape they end on. Anything else is drawn as
//! its bounding rectangle with its label. A draw.io SVG export is rasterised as it is.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::sync::{Arc, OnceLock};

use resvg::usvg;

/// The largest source taken, fence or file.
pub(crate) const MAX_SOURCE: usize = 4 << 20;
/// The largest a compressed page may inflate to.
const MAX_INFLATED: u64 = 16 << 20;
/// The most cells one page may have: past this the render is refused, not slowed.
const MAX_CELLS: usize = 5_000;
/// The longest side of the PNG, and its pixel budget.
const MAX_SIDE: f64 = 4_096.0;
const MAX_PIXELS: f64 = 12_000_000.0;
/// White space around the drawing, in diagram units.
const MARGIN: f64 = 12.0;

/// The first page's `<mxGraphModel>`, or a whole SVG export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoded {
    Model { xml: String, pages: usize },
    Svg(String),
}

/// How many pages a draw.io source has: `<diagram>` elements, escaped too when the source is an
/// SVG export carrying its model in `content`. Cheap, so a card header can say it every frame.
pub(crate) fn page_count(source: &str) -> usize {
    (source.matches("<diagram").count() + source.matches("&lt;diagram").count()).max(1)
}

/// Whether a path names a draw.io file, by the names draw.io itself writes.
pub(crate) fn is_drawio_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [
        ".drawio",
        ".drawio.xml",
        ".drawio.svg",
        ".drawio.png",
        ".dio",
    ]
    .iter()
    .any(|ext| p.ends_with(ext))
}

fn xml_options<'a>() -> roxmltree::ParsingOptions<'a> {
    roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    }
}

/// The source as draw.io stores it, decoded to the first page's model: plain `<mxGraphModel>`,
/// `<mxfile>` with plain or compressed pages, or an SVG export taken whole.
pub(crate) fn decode(source: &str) -> Result<Decoded, String> {
    let src = source.trim_start_matches('\u{feff}').trim();
    if src.len() > MAX_SOURCE {
        return Err(format!("the diagram is over {} MiB", MAX_SOURCE >> 20));
    }
    let doc = roxmltree::Document::parse_with_options(src, xml_options())
        .map_err(|e| format!("not draw.io XML: {e}"))?;
    let root = doc.root_element();
    match root.tag_name().name() {
        "mxGraphModel" => Ok(Decoded::Model {
            xml: src[root.range()].to_string(),
            pages: 1,
        }),
        "svg" => Ok(Decoded::Svg(src.to_string())),
        "mxfile" => {
            let pages: Vec<_> = root
                .children()
                .filter(|n| n.has_tag_name("diagram"))
                .collect();
            let first = pages.first().ok_or("the file has no <diagram> page")?;
            let xml = match first.children().find(|n| n.has_tag_name("mxGraphModel")) {
                Some(m) => src[m.range()].to_string(),
                None => {
                    let text: String = first
                        .children()
                        .filter(|n| n.is_text())
                        .filter_map(|n| n.text())
                        .collect();
                    inflate_page(text.trim())?
                }
            };
            Ok(Decoded::Model {
                xml,
                pages: pages.len(),
            })
        }
        other => Err(format!("`<{other}>` is not a draw.io diagram")),
    }
}

/// A compressed page: base64 of raw deflate of the URI-encoded model.
pub(crate) fn inflate_page(text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err("the first page is empty".to_string());
    }
    let b64: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if !b64
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("the first page is neither XML nor compressed".to_string());
    }
    let raw = letibot_transcript::media::decode_base64(&b64);
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(&raw[..])
        .take(MAX_INFLATED + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("the compressed page does not inflate: {e}"))?;
    if out.len() as u64 > MAX_INFLATED {
        return Err(format!("the page inflates past {} MiB", MAX_INFLATED >> 20));
    }
    let decoded = if out.first() == Some(&b'<') {
        out
    } else {
        percent_decode(&out)
    };
    String::from_utf8(decoded).map_err(|_| "the compressed page is not UTF-8".to_string())
}

fn percent_decode(b: &[u8]) -> Vec<u8> {
    fn hex(c: u8) -> Option<u8> {
        (c as char).to_digit(16).map(|d| d as u8)
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// The colours a theme gives what the diagram leaves at its default.
#[derive(Debug, Clone, Copy)]
struct Theme {
    dark: bool,
    bg: &'static str,
    fill: &'static str,
    stroke: &'static str,
    font: &'static str,
}

fn theme(name: &str) -> Theme {
    if name == "dark" {
        Theme {
            dark: true,
            bg: "#1e1e1e",
            fill: "#1e1e1e",
            stroke: "#e6e6e6",
            font: "#e6e6e6",
        }
    } else {
        Theme {
            dark: false,
            bg: "#ffffff",
            fill: "#ffffff",
            stroke: "#000000",
            font: "#000000",
        }
    }
}

/// A cell's style: the bare names (`ellipse`, `text`, `swimlane`) and the `key=value` pairs.
#[derive(Debug, Default, Clone)]
struct Style {
    names: Vec<String>,
    kv: HashMap<String, String>,
}

impl Style {
    fn parse(s: &str) -> Style {
        let mut st = Style::default();
        for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((k, v)) => {
                    st.kv.insert(k.trim().to_string(), v.trim().to_string());
                }
                None => st.names.push(part.to_string()),
            }
        }
        st
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.kv.get(k).map(String::as_str)
    }
    fn num(&self, k: &str, d: f64) -> f64 {
        self.get(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(d)
    }
    fn flag(&self, k: &str) -> bool {
        self.get(k) == Some("1")
    }
    fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }
    /// The shape a vertex draws: `shape=` wins, then the first bare name that is a shape.
    fn shape(&self) -> String {
        if let Some(s) = self.get("shape") {
            return s.trim_start_matches("mxgraph.").to_string();
        }
        self.names
            .first()
            .cloned()
            .unwrap_or_else(|| "rect".to_string())
    }
}

#[derive(Debug, Default, Clone)]
struct Geo {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    points: Vec<(f64, f64)>,
    source_point: Option<(f64, f64)>,
    target_point: Option<(f64, f64)>,
    offset: Option<(f64, f64)>,
}

#[derive(Debug, Clone)]
struct Cell {
    id: String,
    parent: Option<String>,
    value: String,
    style: Style,
    vertex: bool,
    edge: bool,
    visible: bool,
    source: Option<String>,
    target: Option<String>,
    geo: Option<Geo>,
}

fn attr_f(n: &roxmltree::Node<'_, '_>, k: &str) -> f64 {
    n.attribute(k)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn point_of(n: &roxmltree::Node<'_, '_>) -> (f64, f64) {
    (attr_f(n, "x"), attr_f(n, "y"))
}

fn parse_geo(g: roxmltree::Node<'_, '_>) -> Geo {
    let mut geo = Geo {
        x: attr_f(&g, "x"),
        y: attr_f(&g, "y"),
        w: attr_f(&g, "width"),
        h: attr_f(&g, "height"),
        ..Geo::default()
    };
    for c in g.children().filter(|c| c.is_element()) {
        match (c.tag_name().name(), c.attribute("as")) {
            ("mxPoint", Some("sourcePoint")) => geo.source_point = Some(point_of(&c)),
            ("mxPoint", Some("targetPoint")) => geo.target_point = Some(point_of(&c)),
            ("mxPoint", Some("offset")) => geo.offset = Some(point_of(&c)),
            ("Array", Some("points")) => {
                geo.points = c
                    .children()
                    .filter(|p| p.has_tag_name("mxPoint"))
                    .map(|p| point_of(&p))
                    .collect();
            }
            _ => {}
        }
    }
    geo
}

fn parse_cells(model: &str) -> Result<Vec<Cell>, String> {
    let doc = roxmltree::Document::parse_with_options(model, xml_options())
        .map_err(|e| format!("the page is not XML: {e}"))?;
    let mut cells = Vec::new();
    for n in doc.descendants().filter(|n| n.has_tag_name("mxCell")) {
        // `<object>` and `<UserObject>` wrap a cell to carry its id and label.
        let wrap = n
            .parent_element()
            .filter(|p| matches!(p.tag_name().name(), "object" | "UserObject"));
        let id = n
            .attribute("id")
            .or_else(|| wrap.and_then(|w| w.attribute("id")))
            .unwrap_or("")
            .to_string();
        let value = n
            .attribute("value")
            .or_else(|| wrap.and_then(|w| w.attribute("label")))
            .unwrap_or("")
            .to_string();
        cells.push(Cell {
            id,
            parent: n.attribute("parent").map(str::to_string),
            value,
            style: Style::parse(n.attribute("style").unwrap_or("")),
            vertex: n.attribute("vertex") == Some("1"),
            edge: n.attribute("edge") == Some("1"),
            visible: n.attribute("visible") != Some("0"),
            source: n.attribute("source").map(str::to_string),
            target: n.attribute("target").map(str::to_string),
            geo: n
                .children()
                .find(|c| c.has_tag_name("mxGeometry"))
                .map(parse_geo),
        });
        if cells.len() > MAX_CELLS {
            return Err(format!("the page has over {MAX_CELLS} cells"));
        }
    }
    Ok(cells)
}

/// The style one run of a label carries. `color` is `None` for the label's own colour, so a run
/// that only changes weight or a colour still takes the legible default.
#[derive(Debug, Clone, PartialEq, Default)]
struct RunStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    color: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct Run {
    text: String,
    st: RunStyle,
}

/// Text into the run list, joined onto the last run when the style is the same one.
fn push_run(out: &mut Vec<Run>, text: &str, st: &RunStyle) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(last) if last.st == *st => last.text.push_str(text),
        _ => out.push(Run {
            text: text.to_string(),
            st: st.clone(),
        }),
    }
}

/// An inline colour, kept only when it is one SVG takes: anything else leaves the label its own.
fn inline_colour(v: &str) -> Option<String> {
    let v = v.trim();
    if v.is_empty()
        || matches!(v, "none" | "transparent")
        || v.eq_ignore_ascii_case("default")
        || v.eq_ignore_ascii_case("inherit")
    {
        return None;
    }
    let hex = v.starts_with('#')
        && matches!(v.len(), 4 | 7)
        && v[1..].bytes().all(|b| b.is_ascii_hexdigit());
    let word = v.len() <= 12 && v.bytes().all(|b| b.is_ascii_alphabetic());
    (hex || word).then(|| v.to_string())
}

/// The colour a `<font color="#ff0000">` or a `<span style="color:#ff0000">` carries.
fn tag_colour(tag: &str) -> Option<String> {
    for key in ["color=", "color:"] {
        let Some(rest) = tag.split(key).nth(1) else {
            continue;
        };
        let v: String = rest
            .trim_start_matches(['"', '\''])
            .chars()
            .take_while(|c| !matches!(c, '"' | '\'' | ';' | '>' | ' ' | '\t'))
            .collect();
        if let Some(c) = inline_colour(&v) {
            return Some(c);
        }
    }
    None
}

/// The markup an HTML label is made of that marks its text, and the tags that break a line.
const STYLE_TAGS: [&str; 7] = ["b", "strong", "i", "em", "u", "font", "span"];
const BREAK_TAGS: [&str; 8] = ["br", "div", "p", "li", "tr", "h1", "h2", "h3"];

/// An HTML label as runs: `<b>`, `<i>`, `<u>` and `<font color>` mark the text they wrap, any
/// other tag is dropped, `<br>` and its fellows break the line, and entities are decoded.
/// A label's plain text, for the selection picker: the runs' text without their styles.
fn label_text(value: &str, html: bool) -> String {
    if !html {
        return value.to_string();
    }
    trim_runs(html_runs(value))
        .iter()
        .map(|r| r.text.as_str())
        .collect()
}

fn html_runs(value: &str) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut st = RunStyle::default();
    let mut stack: Vec<RunStyle> = Vec::new();
    let mut rest = value;
    while let Some(lt) = rest.find('<') {
        push_run(&mut out, &decode_entities(&rest[..lt]), &st);
        let Some(gt) = rest[lt..].find('>') else {
            push_run(&mut out, &decode_entities(&rest[lt..]), &st);
            return trim_runs(out);
        };
        let tag = &rest[lt + 1..lt + gt];
        let name: String = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/' || c == '=')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if BREAK_TAGS.contains(&name.as_str()) {
            if !out.is_empty() && !out.last().is_some_and(|r| r.text.ends_with('\n')) {
                push_run(&mut out, "\n", &st);
            }
        } else if STYLE_TAGS.contains(&name.as_str()) {
            if tag.starts_with('/') || tag.ends_with('/') {
                if let Some(p) = stack.pop() {
                    st = p;
                }
            } else {
                stack.push(st.clone());
                match name.as_str() {
                    "b" | "strong" => st.bold = true,
                    "i" | "em" => st.italic = true,
                    "u" => st.underline = true,
                    _ => {
                        if let Some(c) = tag_colour(tag) {
                            st.color = Some(c);
                        }
                    }
                }
            }
        }
        rest = &rest[lt + gt + 1..];
    }
    push_run(&mut out, &decode_entities(rest), &st);
    trim_runs(out)
}

/// The line breaks a label starts and ends with, which are markup rather than text.
fn trim_runs(mut runs: Vec<Run>) -> Vec<Run> {
    while let Some(first) = runs.first_mut() {
        first.text = first.text.trim_start_matches('\n').to_string();
        if first.text.is_empty() {
            runs.remove(0);
        } else {
            break;
        }
    }
    while let Some(last) = runs.last_mut() {
        last.text = last.text.trim_end_matches('\n').to_string();
        if last.text.is_empty() {
            runs.pop();
        } else {
            break;
        }
    }
    runs
}

/// Runs split into lines at their newlines, each line keeping the runs it was made of.
fn split_lines(runs: &[Run]) -> Vec<Vec<Run>> {
    let mut out: Vec<Vec<Run>> = Vec::new();
    let mut cur: Vec<Run> = Vec::new();
    for r in runs {
        let mut parts = r.text.split('\n').peekable();
        while let Some(part) = parts.next() {
            push_run(&mut cur, part, &r.st);
            if parts.peek().is_some() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    out.push(cur);
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail[..tail.len().min(10)].find(';') else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let name = &tail[1..semi];
        let ch = match name {
            "nbsp" => Some(' '),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// A colour as SVG takes it, or `None` for none. `default` and an unset key are the theme's;
/// `light-dark(a,b)` picks by theme. Anything else that is not a plain colour is the default.
fn colour(v: Option<&str>, default: &str, t: &Theme) -> Option<String> {
    let v = match v.map(str::trim) {
        None | Some("") | Some("default") | Some("inherit") => return Some(default.to_string()),
        Some(v) => v,
    };
    if v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Some(inner) = v
        .strip_prefix("light-dark(")
        .and_then(|r| r.strip_suffix(')'))
        && let Some((l, d)) = inner.split_once(',')
    {
        return colour(Some(if t.dark { d } else { l }), default, t);
    }
    let plain = v.starts_with('#') && v[1..].bytes().all(|b| b.is_ascii_hexdigit())
        || v.bytes().all(|b| b.is_ascii_alphabetic());
    Some(if plain {
        v.to_string()
    } else {
        default.to_string()
    })
}

/// Relative luminance of a `#rgb`/`#rrggbb` colour, when it is one.
fn luminance(c: &str) -> Option<f64> {
    let h = c.strip_prefix('#')?;
    let (r, g, b) = match h.len() {
        3 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
            (d(0)?, d(1)?, d(2)?)
        }
        6 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
            (d(0)?, d(2)?, d(4)?)
        }
        _ => return None,
    };
    Some((0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0)
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }
    fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }
}

/// Half the height of a cylinder's caps: the number the shape is drawn with, so an edge clipped
/// to the outline and the outline itself agree.
fn cylinder_cap(r: &Rect) -> f64 {
    (r.h * 0.15).min(20.0)
}

/// How far a document's bottom wave reaches up from its bottom edge, again the drawing's own.
fn document_wave(r: &Rect) -> f64 {
    r.h * 0.15
}

fn triangle_points(r: &Rect, dir: Option<&str>) -> [(f64, f64); 3] {
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    match dir {
        Some("north") => [(x, y + h), (x + w / 2.0, y), (x + w, y + h)],
        Some("south") => [(x, y), (x + w, y), (x + w / 2.0, y + h)],
        Some("west") => [(x + w, y), (x, y + h / 2.0), (x + w, y + h)],
        _ => [(x, y), (x + w, y + h / 2.0), (x, y + h)],
    }
}

fn hexagon_points(r: &Rect) -> [(f64, f64); 6] {
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let s = w * 0.25;
    [
        (x + s, y),
        (x + w - s, y),
        (x + w, y + h / 2.0),
        (x + w - s, y + h),
        (x + s, y + h),
        (x, y + h / 2.0),
    ]
}

fn parallelogram_points(r: &Rect) -> [(f64, f64); 4] {
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let s = w * 0.2;
    [(x + s, y), (x + w, y), (x + w - s, y + h), (x, y + h)]
}

fn note_points(r: &Rect) -> [(f64, f64); 5] {
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let s = 20f64.min(w / 2.0).min(h / 2.0);
    [
        (x, y),
        (x + w - s, y),
        (x + w, y + s),
        (x + w, y + h),
        (x, y + h),
    ]
}

/// The cylinder's outline as a polygon: each half-ellipse cap sampled at sixteen points, the two
/// joined by the straight sides. The shape is drawn with whole arcs, which this matches to well
/// under a pixel at the sizes a card is rasterised at.
fn cylinder_points(r: &Rect) -> Vec<(f64, f64)> {
    let e = cylinder_cap(r);
    let (cx, hw) = (r.cx(), r.w / 2.0);
    let mut out = Vec::with_capacity(38);
    for k in 0..=16 {
        let a = std::f64::consts::PI * (1.0 - k as f64 / 16.0);
        out.push((cx + hw * a.cos(), r.y + e - e * a.sin()));
    }
    out.push((r.x + r.w, r.y + r.h - e));
    for k in 0..=16 {
        let a = std::f64::consts::PI * k as f64 / 16.0;
        out.push((cx + hw * a.cos(), r.y + r.h - e + e * a.sin()));
    }
    out
}

/// The document's outline: the straight top and sides and the wave along the bottom, sampled from
/// the same two quadratics its path is drawn with.
fn document_points(r: &Rect) -> Vec<(f64, f64)> {
    let s = document_wave(r);
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let mut out = vec![(x, y), (x + w, y), (x + w, y + h - s)];
    let spans = [
        (
            (x + w, y + h - s),
            (x + w * 0.75, y + h - 2.0 * s),
            (x + w / 2.0, y + h - s),
        ),
        (
            (x + w / 2.0, y + h - s),
            (x + w * 0.25, y + h),
            (x, y + h - s),
        ),
    ];
    for (from, ctrl, to) in spans {
        for k in 1..=8 {
            let t = k as f64 / 8.0;
            let (a, mid, c) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t);
            out.push((
                a * from.0 + mid * ctrl.0 + c * to.0,
                a * from.1 + mid * ctrl.1 + c * to.1,
            ));
        }
    }
    out
}

/// The closed outline a polygonal shape is drawn from, or `None` for a shape whose outline is its
/// bounding box. Drawing and edge clipping take their points here, so they cannot drift apart.
fn outline_points(shape: &str, r: &Rect, dir: Option<&str>) -> Option<Vec<(f64, f64)>> {
    Some(match shape {
        "triangle" => triangle_points(r, dir).to_vec(),
        "hexagon" => hexagon_points(r).to_vec(),
        "parallelogram" => parallelogram_points(r).to_vec(),
        "note" => note_points(r).to_vec(),
        "cylinder" | "cylinder3" | "datastore" => cylinder_points(r),
        "document" => document_points(r),
        _ => return None,
    })
}

/// Where the ray from `c` toward `p` first meets a closed polygon, if it meets one at all.
fn ray_exit(c: (f64, f64), p: (f64, f64), poly: &[(f64, f64)]) -> Option<(f64, f64)> {
    let (dx, dy) = (p.0 - c.0, p.1 - c.1);
    let mut best: Option<f64> = None;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let den = dx * ey - dy * ex;
        if den.abs() < 1e-12 {
            continue;
        }
        let (qx, qy) = (a.0 - c.0, a.1 - c.1);
        let t = (qx * ey - qy * ex) / den;
        let u = (qx * dy - qy * dx) / den;
        if t > 0.0 && (0.0..=1.0).contains(&u) && best.is_none_or(|bt| t < bt) {
            best = Some(t);
        }
    }
    best.map(|t| (c.0 + dx * t, c.1 + dy * t))
}

/// Where the line from a shape's centre toward `p` leaves its outline. The rounded shapes are
/// solved directly, a polygonal one is clipped to the points it is drawn from, and the cylinder
/// and the document to a sampling of the arcs they are drawn with; every other shape is its box.
/// Clipping to the box alone leaves an edge ending in the corner a shape does not fill.
fn perimeter(r: &Rect, shape: &str, dir: Option<&str>, p: (f64, f64)) -> (f64, f64) {
    let (cx, cy) = (r.cx(), r.cy());
    let (dx, dy) = (p.0 - cx, p.1 - cy);
    let (hw, hh) = (r.w / 2.0, r.h / 2.0);
    if (dx == 0.0 && dy == 0.0) || hw <= 0.0 || hh <= 0.0 {
        return (cx, cy);
    }
    if let Some(poly) = outline_points(shape, r, dir)
        && let Some(q) = ray_exit((cx, cy), p, &poly)
    {
        return q;
    }
    let t = match shape {
        "ellipse" | "doubleEllipse" | "cloud" => {
            1.0 / ((dx / hw).powi(2) + (dy / hh).powi(2)).sqrt()
        }
        "rhombus" => 1.0 / (dx.abs() / hw + dy.abs() / hh),
        _ => {
            let tx = if dx == 0.0 {
                f64::INFINITY
            } else {
                hw / dx.abs()
            };
            let ty = if dy == 0.0 {
                f64::INFINITY
            } else {
                hh / dy.abs()
            };
            tx.min(ty)
        }
    };
    (cx + dx * t, cy + dy * t)
}

/// One end of an edge: the vertex it is attached to, and the outline an edge ending here is
/// clipped to.
#[derive(Debug, Clone)]
struct End {
    r: Rect,
    shape: String,
    /// The `direction` a triangle points, which decides which outline to clip to.
    dir: Option<String>,
}

impl End {
    fn of(m: &Model<'_>, c: &Cell) -> Option<End> {
        let r = m.bounds(c)?;
        Some(End {
            r,
            shape: c.style.shape(),
            dir: c.style.get("direction").map(str::to_string),
        })
    }

    fn outline(&self, p: (f64, f64)) -> (f64, f64) {
        perimeter(&self.r, &self.shape, self.dir.as_deref(), p)
    }

    /// The point on the side of the box that faces `dir`, an axis direction.
    fn side(&self, dir: (f64, f64)) -> (f64, f64) {
        if dir.0 > 0.0 {
            (self.r.x + self.r.w, self.r.cy())
        } else if dir.0 < 0.0 {
            (self.r.x, self.r.cy())
        } else if dir.1 > 0.0 {
            (self.r.cx(), self.r.y + self.r.h)
        } else {
            (self.r.cx(), self.r.y)
        }
    }

    /// Which side of the box a fixed `exitX`/`entryY` point sits on, as the outward direction
    /// an edge leaves or enters along: the axis the point is furthest from the centre on.
    fn outward(&self, p: (f64, f64)) -> (f64, f64) {
        let fx = (p.0 - self.r.cx()) / (self.r.w / 2.0).max(1e-9);
        let fy = (p.1 - self.r.cy()) / (self.r.h / 2.0).max(1e-9);
        if fx.abs() >= fy.abs() {
            (if fx >= 0.0 { 1.0 } else { -1.0 }, 0.0)
        } else {
            (0.0, if fy >= 0.0 { 1.0 } else { -1.0 })
        }
    }
}

struct Bounds {
    min: (f64, f64),
    max: (f64, f64),
    any: bool,
}

impl Bounds {
    fn add(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.min = (self.min.0.min(x), self.min.1.min(y));
        self.max = (self.max.0.max(x), self.max.1.max(y));
        self.any = true;
    }
    fn rect(&mut self, r: &Rect) {
        self.add(r.x, r.y);
        self.add(r.x + r.w, r.y + r.h);
    }
}

struct Model<'a> {
    cells: &'a [Cell],
    by_id: HashMap<&'a str, usize>,
    t: Theme,
}

impl<'a> Model<'a> {
    fn cell(&self, id: Option<&str>) -> Option<&'a Cell> {
        id.and_then(|i| self.by_id.get(i)).map(|&k| &self.cells[k])
    }

    /// The absolute origin a cell's geometry is relative to: its vertex ancestors' positions.
    fn origin(&self, c: &Cell) -> (f64, f64) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut at = self.cell(c.parent.as_deref());
        let mut depth = 0;
        while let Some(p) = at {
            depth += 1;
            if depth > 64 {
                break;
            }
            if p.vertex
                && let Some(g) = &p.geo
            {
                x += g.x;
                y += g.y;
            }
            at = self.cell(p.parent.as_deref());
        }
        (x, y)
    }

    fn bounds(&self, c: &Cell) -> Option<Rect> {
        let g = c.geo.as_ref()?;
        let (ox, oy) = self.origin(c);
        Some(Rect {
            x: ox + g.x,
            y: oy + g.y,
            w: g.w.max(0.0),
            h: g.h.max(0.0),
        })
    }

    fn visible(&self, c: &Cell) -> bool {
        let mut at = Some(c);
        let mut depth = 0;
        while let Some(p) = at {
            depth += 1;
            if !p.visible || depth > 64 {
                return p.visible;
            }
            at = self.cell(p.parent.as_deref());
        }
        true
    }
}

/// An edge's polyline in absolute units.
fn edge_points(m: &Model<'_>, e: &Cell) -> Option<Vec<(f64, f64)>> {
    let g = e.geo.clone().unwrap_or_default();
    let (ox, oy) = m.origin(e);
    let way: Vec<(f64, f64)> = g.points.iter().map(|p| (p.0 + ox, p.1 + oy)).collect();
    let src = m
        .cell(e.source.as_deref())
        .filter(|c| c.vertex)
        .and_then(|c| End::of(m, c));
    let dst = m
        .cell(e.target.as_deref())
        .filter(|c| c.vertex)
        .and_then(|c| End::of(m, c));
    let fixed = |r: &Rect, kx: &str, ky: &str| -> Option<(f64, f64)> {
        let fx = e.style.get(kx)?.parse::<f64>().ok()?;
        let fy = e.style.get(ky)?.parse::<f64>().ok()?;
        Some((r.x + fx * r.w, r.y + fy * r.h))
    };
    let s_fixed = src.as_ref().and_then(|en| fixed(&en.r, "exitX", "exitY"));
    let t_fixed = dst.as_ref().and_then(|en| fixed(&en.r, "entryX", "entryY"));
    let s_ref = s_fixed
        .or_else(|| src.as_ref().map(|en| (en.r.cx(), en.r.cy())))
        .or(g.source_point.map(|p| (p.0 + ox, p.1 + oy)))?;
    let t_ref = t_fixed
        .or_else(|| dst.as_ref().map(|en| (en.r.cx(), en.r.cy())))
        .or(g.target_point.map(|p| (p.0 + ox, p.1 + oy)))?;
    let style = e.style.get("edgeStyle").unwrap_or("");
    let orthogonal = !style.is_empty() && style != "none";
    if orthogonal && way.is_empty() {
        return Some(orthogonal_route(
            src.as_ref(),
            dst.as_ref(),
            s_fixed,
            t_fixed,
            s_ref,
            t_ref,
        ));
    }
    let first = way.first().copied().unwrap_or(t_ref);
    let last = way.last().copied().unwrap_or(s_ref);
    let start = s_fixed
        .or_else(|| src.as_ref().map(|en| en.outline(first)))
        .unwrap_or(s_ref);
    let end = t_fixed
        .or_else(|| dst.as_ref().map(|en| en.outline(last)))
        .unwrap_or(t_ref);
    let mut pts = vec![start];
    pts.extend(way);
    pts.push(end);
    Some(pts)
}

/// How far an orthogonal edge stands off a shape before it turns around it.
const ELBOW: f64 = 20.0;

fn dot(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.0 + a.1 * b.1
}

fn length(a: (f64, f64)) -> f64 {
    (a.0 * a.0 + a.1 * a.1).sqrt()
}

/// Whether the segment `a`-`b` meets the box, by the slab test: an elbow's run that crosses a box
/// is drawn over it, which is the thing routing around a shape is for.
fn segment_hits_rect(a: (f64, f64), b: (f64, f64), r: &Rect) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    let slabs = [
        (-dx, a.0 - r.x),
        (dx, r.x + r.w - a.0),
        (-dy, a.1 - r.y),
        (dy, r.y + r.h - a.1),
    ];
    for (p, q) in slabs {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// A route without points on top of each other or in a straight line: the turns an edge makes,
/// which is what a rounded corner and an arrow head are put on.
fn tidy_route(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for p in pts {
        if out
            .last()
            .is_none_or(|l| length((p.0 - l.0, p.1 - l.1)) >= 0.05)
        {
            out.push(*p);
        }
    }
    let mut keep = vec![true; out.len()];
    for i in 1..out.len().saturating_sub(1) {
        let (d1, d2) = (
            (out[i].0 - out[i - 1].0, out[i].1 - out[i - 1].1),
            (out[i + 1].0 - out[i].0, out[i + 1].1 - out[i].1),
        );
        let l = length(d1) * length(d2);
        if l > 0.0 && (d1.0 * d2.1 - d1.1 * d2.0).abs() / l < 1e-6 {
            keep[i] = false;
        }
    }
    out.into_iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(p, _)| p)
        .collect()
}

/// A candidate elbow: how many of its runs cut a shape, how long it is, and the route it turns on.
struct Elbow {
    hits: usize,
    len: f64,
    pts: Vec<(f64, f64)>,
}

/// An elbow route between two shapes when the edge has no waypoints: out of the exit side, across,
/// and into the entry side. The crossing is the midpoint where that clears both boxes; where it
/// would run one through, the route is taken around them instead, the way draw.io's orthogonal
/// style routes once the exit and entry sides are known.
fn orthogonal_route(
    src: Option<&End>,
    dst: Option<&End>,
    s_fixed: Option<(f64, f64)>,
    t_fixed: Option<(f64, f64)>,
    s_ref: (f64, f64),
    t_ref: (f64, f64),
) -> Vec<(f64, f64)> {
    let (dx, dy) = (t_ref.0 - s_ref.0, t_ref.1 - s_ref.1);
    // Which way the boxes lie of each other decides the sides used when the style names none.
    let horizontal = match (src, dst) {
        (Some(a), Some(b)) => {
            let apart_x = a.r.x + a.r.w < b.r.x || b.r.x + b.r.w < a.r.x;
            let apart_y = a.r.y + a.r.h < b.r.y || b.r.y + b.r.h < a.r.y;
            apart_x && (!apart_y || dx.abs() >= dy.abs())
        }
        _ => dx.abs() >= dy.abs(),
    };
    let (dirs, dirt) = if horizontal {
        if dx >= 0.0 {
            ((1.0, 0.0), (-1.0, 0.0))
        } else {
            ((-1.0, 0.0), (1.0, 0.0))
        }
    } else if dy >= 0.0 {
        ((0.0, 1.0), (0.0, -1.0))
    } else {
        ((0.0, -1.0), (0.0, 1.0))
    };
    // A fixed exit or entry point is on a side of the box, and the edge leaves or enters square to
    // that side rather than square to wherever the other end happens to be.
    let (start, dirs) = match (s_fixed, src) {
        (Some(p), Some(en)) => (p, en.outward(p)),
        (Some(p), None) => (p, dirs),
        (None, Some(en)) => (en.side(dirs), dirs),
        (None, None) => (s_ref, dirs),
    };
    let (end, dirt) = match (t_fixed, dst) {
        (Some(p), Some(en)) => (p, en.outward(p)),
        (Some(p), None) => (p, dirt),
        (None, Some(en)) => (en.side(dirt), dirt),
        (None, None) => (t_ref, dirt),
    };
    let stub = (length((dx, dy)) / 4.0).clamp(8.0, ELBOW);
    let a = (start.0 + dirs.0 * stub, start.1 + dirs.1 * stub);
    let b = (end.0 + dirt.0 * stub, end.1 + dirt.1 * stub);
    // How far clear of both boxes a run has to be to miss them.
    let (lo_x, hi_x) = (
        src.into_iter()
            .chain(dst)
            .map(|en| en.r.x)
            .chain([a.0, b.0, s_ref.0, t_ref.0])
            .fold(f64::INFINITY, f64::min)
            - stub,
        src.into_iter()
            .chain(dst)
            .map(|en| en.r.x + en.r.w)
            .chain([a.0, b.0, s_ref.0, t_ref.0])
            .fold(f64::NEG_INFINITY, f64::max)
            + stub,
    );
    let (lo_y, hi_y) = (
        src.into_iter()
            .chain(dst)
            .map(|en| en.r.y)
            .chain([a.1, b.1, s_ref.1, t_ref.1])
            .fold(f64::INFINITY, f64::min)
            - stub,
        src.into_iter()
            .chain(dst)
            .map(|en| en.r.y + en.r.h)
            .chain([a.1, b.1, s_ref.1, t_ref.1])
            .fold(f64::NEG_INFINITY, f64::max)
            + stub,
    );
    // The crossing at the midpoint first, so the plain case still looks like draw.io's; then the
    // two Ls; then the crossings clear of both boxes. The first of those that misses the shapes
    // and is shortest wins, ties going to the earlier.
    let mut cands: Vec<Vec<(f64, f64)>> = Vec::new();
    for m in [(a.0 + b.0) / 2.0, lo_x, hi_x] {
        cands.push(vec![a, (m, a.1), (m, b.1), b]);
    }
    for m in [(a.1 + b.1) / 2.0, lo_y, hi_y] {
        cands.push(vec![a, (a.0, m), (b.0, m), b]);
    }
    cands.push(vec![a, (b.0, a.1), b]);
    cands.push(vec![a, (a.0, b.1), b]);
    let boxes: Vec<Rect> = src
        .into_iter()
        .chain(dst)
        .map(|en| Rect {
            x: en.r.x - 2.0,
            y: en.r.y - 2.0,
            w: en.r.w + 4.0,
            h: en.r.h + 4.0,
        })
        .collect();
    let mut best: Option<Elbow> = None;
    for c in cands {
        let d1 = (c[1].0 - a.0, c[1].1 - a.1);
        let d2 = (b.0 - c[c.len() - 2].0, b.1 - c[c.len() - 2].1);
        if dot(d1, dirs) < -1e-9 || dot(d2, dirt) > 1e-9 {
            continue;
        }
        let hits = c
            .windows(2)
            .filter(|w| boxes.iter().any(|r| segment_hits_rect(w[0], w[1], r)))
            .count();
        let len: f64 = c
            .windows(2)
            .map(|w| length((w[1].0 - w[0].0, w[1].1 - w[0].1)))
            .sum();
        if best.as_ref().is_none_or(|e| (hits, len) < (e.hits, e.len)) {
            best = Some(Elbow { hits, len, pts: c });
        }
    }
    let middle = best.map(|e| e.pts).unwrap_or_else(|| vec![a, b]);
    let mut route = vec![start];
    route.extend(middle);
    route.push(end);
    tidy_route(&route)
}

/// The point a fraction of the way along a polyline, by length.
fn along(pts: &[(f64, f64)], frac: f64) -> (f64, f64) {
    let lens: Vec<f64> = pts
        .windows(2)
        .map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt())
        .collect();
    let total: f64 = lens.iter().sum();
    if total <= 0.0 {
        return pts.first().copied().unwrap_or((0.0, 0.0));
    }
    let mut left = total * frac.clamp(0.0, 1.0);
    for (i, l) in lens.iter().enumerate() {
        if left <= *l && *l > 0.0 {
            let k = left / l;
            let (a, b) = (pts[i], pts[i + 1]);
            return (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k);
        }
        left -= l;
    }
    *pts.last().expect("non-empty")
}

struct Label<'a> {
    text: &'a str,
    style: &'a Style,
    /// The box the text is laid out in.
    area: Rect,
    /// A fill behind the text, for edge labels.
    backdrop: Option<String>,
    /// The fill under the text, for picking a legible default font colour.
    under: Option<String>,
}

fn font_family(style: &Style) -> String {
    let named: String = style
        .get("fontFamily")
        .unwrap_or("Helvetica")
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '<' | '>' | '&' | ';'))
        .collect();
    format!("'{named}', Helvetica, Arial, 'Liberation Sans', 'DejaVu Sans', sans-serif")
}

/// Runs wrapped to a width by an average glyph width, the same measure `split_lines` and
/// `html_runs` leave the label in: draw.io wraps a label with `whiteSpace=wrap` to its shape, and
/// a run that changes style in the middle of a sentence must not end the line there.
fn wrap_runs(line: &[Run], width: f64, size: f64) -> Vec<Vec<Run>> {
    let per = ((width / (size * 0.55)).floor() as usize).max(4);
    let mut out: Vec<Vec<Run>> = Vec::new();
    let mut cur: Vec<Run> = Vec::new();
    let mut n = 0usize;
    for run in line {
        // A word keeps the space that follows it, so a run boundary neither eats one nor adds one.
        for word in run.text.split_inclusive(' ') {
            let w = word.chars().count();
            if w == 0 {
                continue;
            }
            if n > 0 && n + w >= per {
                trim_tail(&mut cur);
                out.push(std::mem::take(&mut cur));
                n = 0;
            }
            // A wrapped line does not open with the space the previous one broke on.
            if n == 0 && word.chars().all(|c| c == ' ') {
                continue;
            }
            push_run(&mut cur, word, &run.st);
            n += w;
        }
    }
    trim_tail(&mut cur);
    out.push(cur);
    out
}

/// Drop the spaces a wrapped line ended on, and the runs they left behind.
fn trim_tail(line: &mut Vec<Run>) {
    while let Some(last) = line.last_mut() {
        let kept = last.text.trim_end();
        last.text.truncate(kept.len());
        if !last.text.is_empty() {
            break;
        }
        line.pop();
    }
}

fn draw_label(svg: &mut String, b: &mut Bounds, l: &Label<'_>, t: &Theme) {
    let st = l.style;
    let runs = if st.get("html") == Some("1") {
        html_runs(l.text)
    } else {
        vec![Run {
            text: l.text.to_string(),
            st: RunStyle::default(),
        }]
    };
    if runs.iter().all(|r| r.text.trim().is_empty()) || st.get("noLabel") == Some("1") {
        return;
    }
    let size = st.num("fontSize", 12.0).clamp(1.0, 200.0);
    let spacing = st.num("spacing", 2.0);
    let mut area = l.area;
    // A label put outside its shape: draw.io's `labelPosition` and `verticalLabelPosition`.
    let mut valign = st.get("verticalAlign").unwrap_or("middle").to_string();
    let mut align = st.get("align").unwrap_or("center").to_string();
    match st.get("verticalLabelPosition") {
        Some("bottom") => {
            area.y += area.h;
            valign = "top".into();
        }
        Some("top") => {
            area.y -= area.h;
            valign = "bottom".into();
        }
        _ => {}
    }
    match st.get("labelPosition") {
        Some("right") => {
            area.x += area.w;
            align = "left".into();
        }
        Some("left") => {
            area.x -= area.w;
            align = "right".into();
        }
        _ => {}
    }
    let wrapped = st.get("whiteSpace") == Some("wrap") && area.w > 0.0;
    let lines = if wrapped {
        split_lines(&runs)
            .iter()
            .flat_map(|ln| wrap_runs(ln, area.w - 2.0 * spacing, size))
            .collect()
    } else {
        split_lines(&runs)
    };
    let lh = size * 1.2;
    let block = lh * lines.len() as f64;
    let top = match valign.as_str() {
        "top" => area.y + spacing,
        "bottom" => area.y + area.h - spacing - block,
        _ => area.y + area.h / 2.0 - block / 2.0,
    };
    let (x, anchor) = match align.as_str() {
        "left" => (area.x + spacing, "start"),
        "right" => (area.x + area.w - spacing, "end"),
        _ => (area.x + area.w / 2.0, "middle"),
    };
    let widest = lines
        .iter()
        .map(|ln| ln.iter().map(|r| r.text.chars().count()).sum::<usize>())
        .max()
        .unwrap_or(0) as f64
        * size
        * 0.55;
    let left = match anchor {
        "start" => x,
        "end" => x - widest,
        _ => x - widest / 2.0,
    };
    b.add(left, top);
    b.add(left + widest, top + block);
    let font = match st.get("fontColor") {
        Some(v) if !matches!(v, "default" | "") => colour(Some(v), t.font, t),
        _ => {
            let under = l
                .backdrop
                .as_deref()
                .or(l.under.as_deref())
                .and_then(luminance);
            Some(match under {
                Some(lum) if lum > 0.55 => "#000000".to_string(),
                Some(_) => "#ffffff".to_string(),
                None => t.font.to_string(),
            })
        }
    };
    let Some(font) = font else { return };
    if let Some(bg) = &l.backdrop {
        let _ = write!(
            svg,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{}"/>"#,
            left - 2.0,
            top,
            widest + 4.0,
            block,
            esc(bg)
        );
    }
    // The cell's own `fontStyle` is the default every run starts from; the markup inside the label
    // adds to it, it does not replace it.
    let fs = st.num("fontStyle", 0.0) as u32;
    let base = RunStyle {
        bold: fs & 1 != 0,
        italic: fs & 2 != 0,
        underline: fs & 4 != 0,
        color: None,
    };
    let _ = write!(
        svg,
        r#"<text font-family="{}" font-size="{size:.1}" fill="{}" text-anchor="{anchor}">"#,
        esc(&font_family(st)),
        esc(&font),
    );
    for (i, line) in lines.iter().enumerate() {
        let y = top + i as f64 * lh + lh / 2.0 + size * 0.35;
        let mut at_line_start = true;
        for run in line {
            if run.text.is_empty() {
                continue;
            }
            let _ = write!(
                svg,
                r#"<tspan{}{}{}{}{}>"#,
                if at_line_start {
                    format!(r#" x="{x:.1}" y="{y:.1}""#)
                } else {
                    String::new()
                },
                if base.bold || run.st.bold {
                    r#" font-weight="bold""#
                } else {
                    ""
                },
                if base.italic || run.st.italic {
                    r#" font-style="italic""#
                } else {
                    ""
                },
                if base.underline || run.st.underline {
                    r#" text-decoration="underline""#
                } else {
                    ""
                },
                match &run.st.color {
                    Some(c) => format!(r#" fill="{}""#, esc(c)),
                    None => String::new(),
                },
            );
            svg.push_str(&esc(&run.text));
            svg.push_str("</tspan>");
            at_line_start = false;
        }
    }
    svg.push_str("</text>");
}

/// The paint attributes a shape's style gives: fill, stroke, width, dashes, opacity.
fn paint(st: &Style, t: &Theme, fill_default: &str) -> (Option<String>, String) {
    let fill = colour(st.get("fillColor"), fill_default, t);
    let stroke = colour(st.get("strokeColor"), t.stroke, t);
    let sw = st.num("strokeWidth", 1.0).clamp(0.0, 50.0);
    let mut a = format!(
        r#" fill="{}" stroke="{}" stroke-width="{sw:.2}""#,
        esc(fill.as_deref().unwrap_or("none")),
        esc(stroke.as_deref().unwrap_or("none")),
    );
    if st.flag("dashed") {
        let pat = st.get("dashPattern").unwrap_or("3 3");
        let dash: Vec<String> = pat
            .split_whitespace()
            .filter_map(|v| v.parse::<f64>().ok())
            .map(|v| format!("{:.1}", v * sw.max(1.0)))
            .collect();
        if !dash.is_empty() {
            let _ = write!(a, r#" stroke-dasharray="{}""#, dash.join(" "));
        }
    }
    let op = st.num("opacity", 100.0).clamp(0.0, 100.0);
    if op < 100.0 {
        let _ = write!(a, r#" opacity="{:.2}""#, op / 100.0);
    }
    (fill, a)
}

fn polygon(svg: &mut String, pts: &[(f64, f64)], a: &str) {
    let p: Vec<String> = pts.iter().map(|(x, y)| format!("{x:.1},{y:.1}")).collect();
    let _ = write!(svg, r#"<polygon points="{}"{a}/>"#, p.join(" "));
}

/// One vertex's shape, then its label.
fn draw_vertex(svg: &mut String, b: &mut Bounds, m: &Model<'_>, c: &Cell, r: Rect) {
    let st = &c.style;
    let t = &m.t;
    let shape = st.shape();
    // An embedded picture is not drawn: its label stays, where draw.io puts it.
    let text_only = st.has("text")
        || shape == "text"
        || st.has("edgeLabel")
        || st.has("image")
        || shape == "image";
    let group = st.has("group") || shape == "group";
    b.rect(&r);
    let rot = st.num("rotation", 0.0);
    if rot != 0.0 {
        let _ = write!(
            svg,
            r#"<g transform="rotate({rot:.1} {:.1} {:.1})">"#,
            r.cx(),
            r.cy()
        );
    }
    let fill_default = if text_only { "none" } else { t.fill };
    let st_eff;
    let st = if text_only && st.get("strokeColor").is_none() {
        let mut s = st.clone();
        s.kv.insert("strokeColor".into(), "none".into());
        st_eff = s;
        &st_eff
    } else {
        st
    };
    let (fill, a) = paint(st, t, fill_default);
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let mut label_area = r;
    if !group && !text_only {
        match shape.as_str() {
            "ellipse" | "doubleEllipse" | "cloud" => {
                let _ = write!(
                    svg,
                    r#"<ellipse cx="{:.1}" cy="{:.1}" rx="{:.1}" ry="{:.1}"{a}/>"#,
                    r.cx(),
                    r.cy(),
                    w / 2.0,
                    h / 2.0
                );
                if shape == "doubleEllipse" {
                    let _ = write!(
                        svg,
                        r#"<ellipse cx="{:.1}" cy="{:.1}" rx="{:.1}" ry="{:.1}" fill="none"{}/>"#,
                        r.cx(),
                        r.cy(),
                        (w / 2.0 - 4.0).max(0.0),
                        (h / 2.0 - 4.0).max(0.0),
                        &a[a.find(" stroke=").unwrap_or(0)..]
                    );
                }
            }
            "rhombus" => polygon(
                svg,
                &[
                    (x + w / 2.0, y),
                    (x + w, y + h / 2.0),
                    (x + w / 2.0, y + h),
                    (x, y + h / 2.0),
                ],
                &a,
            ),
            "triangle" => polygon(svg, &triangle_points(&r, st.get("direction")), &a),
            "hexagon" => polygon(svg, &hexagon_points(&r), &a),
            "parallelogram" => polygon(svg, &parallelogram_points(&r), &a),
            "cylinder" | "cylinder3" | "datastore" => {
                let e = cylinder_cap(&r);
                let _ = write!(
                    svg,
                    r#"<path d="M{x:.1},{:.1} A{:.1},{e:.1} 0 0 1 {:.1},{:.1} L{:.1},{:.1} A{:.1},{e:.1} 0 0 1 {x:.1},{:.1} Z"{a}/>"#,
                    y + e,
                    w / 2.0,
                    x + w,
                    y + e,
                    x + w,
                    y + h - e,
                    w / 2.0,
                    y + h - e,
                );
                let _ = write!(
                    svg,
                    r#"<path d="M{x:.1},{:.1} A{:.1},{e:.1} 0 0 0 {:.1},{:.1}" fill="none"{}/>"#,
                    y + e,
                    w / 2.0,
                    x + w,
                    y + e,
                    &a[a.find(" stroke=").unwrap_or(0)..]
                );
                label_area.y += e;
                label_area.h -= e;
            }
            "note" => polygon(svg, &note_points(&r), &a),
            "document" => {
                let s = document_wave(&r);
                let _ = write!(
                    svg,
                    r#"<path d="M{x:.1},{y:.1} L{:.1},{y:.1} L{:.1},{:.1} Q{:.1},{:.1} {:.1},{:.1} Q{:.1},{:.1} {x:.1},{:.1} Z"{a}/>"#,
                    x + w,
                    x + w,
                    y + h - s,
                    x + w * 0.75,
                    y + h - 2.0 * s,
                    x + w / 2.0,
                    y + h - s,
                    x + w * 0.25,
                    y + h,
                    y + h - s,
                );
            }
            "process" => {
                let _ = write!(
                    svg,
                    r#"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}"{a}/>"#
                );
                let s = w * 0.1;
                let _ = write!(
                    svg,
                    r#"<path d="M{:.1},{y:.1} V{:.1} M{:.1},{y:.1} V{:.1}" fill="none"{}/>"#,
                    x + s,
                    y + h,
                    x + w - s,
                    y + h,
                    &a[a.find(" stroke=").unwrap_or(0)..]
                );
            }
            "actor" | "umlActor" => {
                let head = (w.min(h) * 0.25).max(1.0);
                let sa = &a[a.find(" stroke=").unwrap_or(0)..];
                let cx = r.cx();
                let _ = write!(
                    svg,
                    r#"<circle cx="{cx:.1}" cy="{:.1}" r="{:.1}"{a}/><path d="M{cx:.1},{:.1} V{:.1} M{x:.1},{:.1} H{:.1} M{x:.1},{:.1} L{cx:.1},{:.1} L{:.1},{:.1}" fill="none"{sa}/>"#,
                    y + head / 2.0,
                    head / 2.0,
                    y + head,
                    y + h * 0.65,
                    y + h * 0.35,
                    x + w,
                    y + h,
                    y + h * 0.65,
                    x + w,
                    y + h,
                );
                if st.get("verticalLabelPosition").is_none() {
                    label_area.y += h;
                    label_area.h = 14.0;
                }
            }
            "line" => {
                let sa = &a[a.find(" stroke=").unwrap_or(0)..];
                let _ = write!(
                    svg,
                    r#"<path d="M{x:.1},{:.1} H{:.1}" fill="none"{sa}/>"#,
                    r.cy(),
                    x + w
                );
            }
            "swimlane" | "table" => {
                let size = st.num("startSize", 26.0).clamp(0.0, h.max(w));
                let horizontal = st.get("horizontal") != Some("0");
                let body = colour(st.get("swimlaneFillColor"), "none", t);
                let _ = write!(
                    svg,
                    r#"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" fill="{}"{}/>"#,
                    esc(body.as_deref().unwrap_or("none")),
                    &a[a.find(" stroke=").unwrap_or(0)..]
                );
                let head = if horizontal {
                    Rect { x, y, w, h: size }
                } else {
                    Rect { x, y, w: size, h }
                };
                let _ = write!(
                    svg,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}"{a}/>"#,
                    head.x, head.y, head.w, head.h
                );
                label_area = head;
            }
            _ => {
                let rounded = st.flag("rounded") || st.has("rounded");
                let rx = if rounded {
                    if st.flag("absoluteArcSize") {
                        st.num("arcSize", 20.0) / 2.0
                    } else {
                        w.min(h) * st.num("arcSize", 15.0) / 100.0
                    }
                } else {
                    0.0
                };
                let _ = write!(
                    svg,
                    r#"<rect x="{x:.1}" y="{y:.1}" width="{w:.1}" height="{h:.1}" rx="{rx:.1}"{a}/>"#
                );
            }
        }
    }
    let lbl = Label {
        text: &c.value,
        style: st,
        area: label_area,
        backdrop: colour(st.get("labelBackgroundColor"), "none", t).filter(|c| c != "none"),
        under: if text_only { None } else { fill },
    };
    draw_label(svg, b, &lbl, t);
    if rot != 0.0 {
        svg.push_str("</g>");
    }
}

/// An arrow head's look: draw.io's marker name, whether it is filled, and its size.
struct Head<'a> {
    kind: &'a str,
    filled: bool,
    size: f64,
}

/// An arrow head at `tip`, pointing along `from -> tip`.
fn arrow(
    svg: &mut String,
    head: Head<'_>,
    from: (f64, f64),
    tip: (f64, f64),
    stroke: &str,
    sw: f64,
) {
    let Head { kind, filled, size } = head;
    let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.0 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy, ux);
    let k = size / 6.0;
    let (l, hw) = (10.0 * k + sw, 4.0 * k + sw * 0.5);
    let back = (tip.0 - ux * l, tip.1 - uy * l);
    let fill = if filled { stroke } else { "none" };
    let stroke = esc(stroke);
    let fill = esc(fill);
    match kind {
        "oval" => {
            let _ = write!(
                svg,
                r#"<circle cx="{:.1}" cy="{:.1}" r="{:.1}" fill="{fill}" stroke="{stroke}" stroke-width="{sw:.2}"/>"#,
                tip.0 - ux * hw,
                tip.1 - uy * hw,
                hw
            );
        }
        "diamond" | "diamondThin" => {
            let mid = (tip.0 - ux * l / 2.0, tip.1 - uy * l / 2.0);
            let _ = write!(
                svg,
                r#"<polygon points="{:.1},{:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{:.1}" fill="{fill}" stroke="{stroke}" stroke-width="{sw:.2}"/>"#,
                tip.0,
                tip.1,
                mid.0 + nx * hw,
                mid.1 + ny * hw,
                back.0,
                back.1,
                mid.0 - nx * hw,
                mid.1 - ny * hw
            );
        }
        "open" | "openThin" | "openAsync" => {
            let _ = write!(
                svg,
                r#"<polyline points="{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}" fill="none" stroke="{stroke}" stroke-width="{sw:.2}"/>"#,
                back.0 + nx * hw,
                back.1 + ny * hw,
                tip.0,
                tip.1,
                back.0 - nx * hw,
                back.1 - ny * hw
            );
        }
        _ => {
            let _ = write!(
                svg,
                r#"<polygon points="{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}" fill="{fill}" stroke="{stroke}" stroke-width="{sw:.2}"/>"#,
                tip.0,
                tip.1,
                back.0 + nx * hw,
                back.1 + ny * hw,
                back.0 - nx * hw,
                back.1 - ny * hw
            );
        }
    }
}

/// The radius a rounded edge takes its bends on, in diagram units.
const CORNER: f64 = 10.0;

/// The line an edge is drawn with: straight segments, or a path when the style asks for a curve
/// or for rounded corners.
enum Line {
    Poly(Vec<(f64, f64)>),
    Path(String),
}

/// What an edge is stroked with, and the two things that go with it: the point each arrow head
/// points back to, which for a curve is the control point at that end rather than the previous
/// waypoint, and the control points, which a curve can reach past its own endpoints.
struct Drawn {
    line: Line,
    heads: ((f64, f64), (f64, f64)),
    bulge: Vec<(f64, f64)>,
}

/// An edge's line: `pts` shortened at the ends by the heads that sit there, then drawn as
/// segments, or as a chain of cubics through the waypoints when `curved` - each span's tangent is
/// the direction of the neighbour on its side, so the curve runs through every waypoint smoothly -
/// or with every bend taken on an arc of `radius` when the edge is rounded.
fn edge_line(
    pts: &[(f64, f64)],
    curved: bool,
    radius: f64,
    trim_start: f64,
    trim_end: f64,
) -> Drawn {
    let n = pts.len();
    if n < 2 {
        return Drawn {
            line: Line::Poly(pts.to_vec()),
            heads: ((0.0, 0.0), (0.0, 0.0)),
            bulge: Vec::new(),
        };
    }
    let trim_to = |from: (f64, f64), to: (f64, f64), by: f64| -> (f64, f64) {
        let d = (to.0 - from.0, to.1 - from.1);
        let l = length(d);
        if l <= by * 1.5 {
            return to;
        }
        (to.0 - d.0 / l * by, to.1 - d.1 / l * by)
    };
    let mut p = pts.to_vec();
    p[0] = trim_to(p[1], p[0], trim_start);
    p[n - 1] = trim_to(p[n - 2], p[n - 1], trim_end);
    let straight = (pts[1], pts[n - 2]);
    if curved {
        let mut d = format!("M{:.1},{:.1}", p[0].0, p[0].1);
        let mut extra = Vec::new();
        let mut start_from = p[0];
        let mut end_from = p[n - 1];
        for i in 0..n - 1 {
            let (p0, p1, p2, p3) = (
                p[i.saturating_sub(1)],
                p[i],
                p[i + 1],
                p[(i + 2).min(n - 1)],
            );
            let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
            let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
            if i == 0 {
                start_from = c1;
            }
            end_from = c2;
            extra.extend([c1, c2]);
            let _ = write!(
                d,
                " C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
                c1.0, c1.1, c2.0, c2.1, p2.0, p2.1
            );
        }
        return Drawn {
            line: Line::Path(d),
            heads: (start_from, end_from),
            bulge: extra,
        };
    }
    if radius > 0.0 && n > 2 {
        let mut d = format!("M{:.1},{:.1}", p[0].0, p[0].1);
        let mut extra = Vec::new();
        for i in 1..n - 1 {
            let (a, c, e) = (p[i - 1], p[i], p[i + 1]);
            let (d_in, d_out) = ((a.0 - c.0, a.1 - c.1), (e.0 - c.0, e.1 - c.1));
            let (l_in, l_out) = (length(d_in), length(d_out));
            if l_in <= 0.0 || l_out <= 0.0 {
                let _ = write!(d, " L{:.1},{:.1}", c.0, c.1);
                continue;
            }
            // A bend shorter than the radius on either side takes the whole span it has.
            let r = radius.min(l_in / 2.0).min(l_out / 2.0);
            let _ = write!(
                d,
                " L{:.1},{:.1} Q{:.1},{:.1} {:.1},{:.1}",
                c.0 + d_in.0 / l_in * r,
                c.1 + d_in.1 / l_in * r,
                c.0,
                c.1,
                c.0 + d_out.0 / l_out * r,
                c.1 + d_out.1 / l_out * r
            );
            extra.push(c);
        }
        let _ = write!(d, " L{:.1},{:.1}", p[n - 1].0, p[n - 1].1);
        return Drawn {
            line: Line::Path(d),
            heads: straight,
            bulge: extra,
        };
    }
    Drawn {
        line: Line::Poly(p),
        heads: straight,
        bulge: Vec::new(),
    }
}

fn draw_edge(svg: &mut String, b: &mut Bounds, m: &Model<'_>, e: &Cell, pts: &[(f64, f64)]) {
    let st = &e.style;
    let t = &m.t;
    let Some(stroke) = colour(st.get("strokeColor"), t.stroke, t) else {
        return;
    };
    let sw = st.num("strokeWidth", 1.0).clamp(0.0, 50.0);
    let end_kind = st.get("endArrow").unwrap_or("classic");
    let start_kind = st.get("startArrow").unwrap_or("none");
    let n = pts.len();
    let end_size = st.num("endSize", 6.0).clamp(1.0, 60.0);
    let start_size = st.num("startSize", 6.0).clamp(1.0, 60.0);
    // The line stops short of a head so its stroke does not show past the tip.
    let drawn = edge_line(
        pts,
        st.flag("curved"),
        if st.flag("rounded") { CORNER } else { 0.0 },
        if start_kind != "none" {
            start_size * 0.8
        } else {
            0.0
        },
        if end_kind != "none" {
            end_size * 0.8
        } else {
            0.0
        },
    );
    for p in pts.iter().chain(drawn.bulge.iter()) {
        b.add(p.0, p.1);
    }
    let mut a = format!(
        r#" fill="none" stroke="{}" stroke-width="{sw:.2}" stroke-linejoin="round""#,
        esc(&stroke)
    );
    if st.flag("dashed") {
        let _ = write!(
            a,
            r#" stroke-dasharray="{:.1} {:.1}""#,
            3.0 * sw.max(1.0),
            3.0 * sw.max(1.0)
        );
    }
    let op = st.num("opacity", 100.0).clamp(0.0, 100.0);
    if op < 100.0 {
        let _ = write!(a, r#" opacity="{:.2}""#, op / 100.0);
    }
    match &drawn.line {
        Line::Poly(p) => {
            let s: Vec<String> = p.iter().map(|(x, y)| format!("{x:.1},{y:.1}")).collect();
            let _ = write!(svg, r#"<polyline points="{}"{a}/>"#, s.join(" "));
        }
        Line::Path(d) => {
            let _ = write!(svg, r#"<path d="{d}"{a}/>"#);
        }
    }
    if n >= 2 {
        if end_kind != "none" {
            arrow(
                svg,
                Head {
                    kind: end_kind,
                    filled: st.get("endFill") != Some("0"),
                    size: end_size,
                },
                drawn.heads.1,
                pts[n - 1],
                &stroke,
                sw,
            );
        }
        if start_kind != "none" {
            arrow(
                svg,
                Head {
                    kind: start_kind,
                    filled: st.get("startFill") != Some("0"),
                    size: start_size,
                },
                drawn.heads.0,
                pts[0],
                &stroke,
                sw,
            );
        }
    }
    if !e.value.is_empty() {
        let mid = along(pts, 0.5);
        let (dx, dy) = e.geo.as_ref().and_then(|g| g.offset).unwrap_or((0.0, 0.0));
        draw_edge_label(svg, b, &e.value, st, (mid.0 + dx, mid.1 + dy), t);
    }
}

fn draw_edge_label(
    svg: &mut String,
    b: &mut Bounds,
    text: &str,
    st: &Style,
    at: (f64, f64),
    t: &Theme,
) {
    let backdrop = match st.get("labelBackgroundColor") {
        None => Some(t.bg.to_string()),
        Some(v) => colour(Some(v), t.bg, t),
    };
    let lbl = Label {
        text,
        style: st,
        area: Rect {
            x: at.0,
            y: at.1,
            w: 0.0,
            h: 0.0,
        },
        backdrop,
        under: None,
    };
    draw_label(svg, b, &lbl, t);
}

/// The model as an SVG document and its size in diagram units.
pub(crate) fn model_svg(model: &str, theme_name: &str) -> Result<(String, f64, f64), String> {
    model_svg_marked(model, theme_name, None)
}

fn model_svg_marked(
    model: &str,
    theme_name: &str,
    marks: Option<&Marks>,
) -> Result<(String, f64, f64), String> {
    let mut cells = parse_cells(model)?;
    if let Some(mk) = marks {
        for c in &mut cells {
            let on = mk.ticked.contains(&c.id);
            let here = mk.cursor.as_deref() == Some(c.id.as_str());
            if !on && !here {
                continue;
            }
            let colour = if on { MARK_TICK } else { MARK_CURSOR };
            c.style.kv.insert("strokeColor".into(), colour.into());
            c.style.kv.insert("strokeWidth".into(), "4".into());
            if here {
                c.style.kv.insert("dashed".into(), "1".into());
            }
        }
    }
    let by_id: HashMap<&str, usize> = cells
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.id.is_empty())
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();
    let m = Model {
        cells: &cells,
        by_id,
        t: theme(theme_name),
    };
    let mut body = String::new();
    let mut b = Bounds {
        min: (f64::INFINITY, f64::INFINITY),
        max: (f64::NEG_INFINITY, f64::NEG_INFINITY),
        any: false,
    };
    let mut lines: HashMap<&str, Vec<(f64, f64)>> = HashMap::new();
    for c in cells.iter().filter(|c| c.edge) {
        if let Some(p) = edge_points(&m, c) {
            lines.insert(c.id.as_str(), p);
        }
    }
    for c in &cells {
        if !m.visible(c) {
            continue;
        }
        if c.edge {
            if let Some(p) = lines.get(c.id.as_str()) {
                draw_edge(&mut body, &mut b, &m, c, p);
            }
            continue;
        }
        if !c.vertex {
            continue;
        }
        // A label riding an edge: its x is a position along the edge, from -1 to 1.
        if let Some(parent) = m.cell(c.parent.as_deref()).filter(|p| p.edge) {
            let Some(pts) = lines.get(parent.id.as_str()) else {
                continue;
            };
            let g = c.geo.clone().unwrap_or_default();
            let at = along(pts, (g.x + 1.0) / 2.0);
            let (dx, dy) = g.offset.unwrap_or((0.0, 0.0));
            draw_edge_label(
                &mut body,
                &mut b,
                &c.value,
                &c.style,
                (at.0 + dx, at.1 + dy),
                &m.t,
            );
            continue;
        }
        if let Some(r) = m.bounds(c) {
            draw_vertex(&mut body, &mut b, &m, c, r);
        }
    }
    if !b.any {
        return Err("the diagram is empty".to_string());
    }
    if let Some(mk) = marks {
        for (id, n) in &mk.numbers {
            let Some(c) = m.cell(Some(id.as_str())) else {
                continue;
            };
            let at = if c.edge {
                lines.get(c.id.as_str()).map(|p| along(p, 0.5))
            } else {
                m.bounds(c).map(|r| (r.x, r.y))
            };
            if let Some((x, y)) = at {
                badge(&mut body, x, y, *n);
            }
        }
    }
    let (x0, y0) = (b.min.0 - MARGIN, b.min.1 - MARGIN);
    let (w, h) = (
        (b.max.0 - b.min.0 + 2.0 * MARGIN).max(1.0),
        (b.max.1 - b.min.1 + 2.0 * MARGIN).max(1.0),
    );
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.1}" height="{h:.1}" viewBox="{x0:.1} {y0:.1} {w:.1} {h:.1}"><rect x="{x0:.1}" y="{y0:.1}" width="{w:.1}" height="{h:.1}" fill="{}"/>{body}</svg>"#,
        m.t.bg
    );
    Ok((svg, w, h))
}

/// The outline a ticked cell is drawn with, and the one under the picker's cursor.
const MARK_TICK: &str = "#e8590c";
const MARK_CURSOR: &str = "#1c7ed6";

/// What the picker marks on a re-render: ticked cells, the cursor's cell, and each listed cell's
/// number at its corner (an edge's at its middle).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Marks {
    pub(crate) ticked: Vec<String>,
    pub(crate) cursor: Option<String>,
    pub(crate) numbers: Vec<(String, usize)>,
}

/// A small numbered tag, drawn last so no shape covers it.
fn badge(svg: &mut String, x: f64, y: f64, n: usize) {
    let text = n.to_string();
    let w = 6.0 + 6.5 * text.len() as f64;
    let _ = write!(
        svg,
        r##"<rect x="{:.1}" y="{:.1}" width="{w:.1}" height="14" rx="3" fill="{MARK_CURSOR}"/><text x="{:.1}" y="{:.1}" font-size="11" font-family="Helvetica, Arial, 'Liberation Sans', 'DejaVu Sans', sans-serif" fill="#ffffff" text-anchor="middle">{text}</text>"##,
        x - 2.0,
        y - 2.0,
        x - 2.0 + w / 2.0,
        y + 9.0,
    );
}

/// One cell a person can point at: a vertex, an edge, or a label riding an edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelCell {
    pub(crate) id: String,
    pub(crate) edge: bool,
    pub(crate) edge_label: bool,
    pub(crate) label: String,
    pub(crate) source: Option<String>,
    pub(crate) target: Option<String>,
}

/// The first page's name and its cells, in document order. The two root cells (no parent, and
/// the default layer) are not things a person points at.
pub(crate) fn select_cells(source: &str) -> Result<(Option<String>, Vec<SelCell>), String> {
    let xml = match decode(source)? {
        Decoded::Model { xml, .. } => xml,
        Decoded::Svg(_) => return Err("an SVG export has no cells to select".to_string()),
    };
    let name = roxmltree::Document::parse_with_options(
        source.trim_start_matches('\u{feff}').trim(),
        xml_options(),
    )
    .ok()
    .and_then(|d| {
        d.descendants()
            .find(|n| n.has_tag_name("diagram"))
            .and_then(|n| n.attribute("name"))
            .map(str::to_string)
    });
    let cells = parse_cells(&xml)?;
    let by_id: HashMap<&str, &Cell> = cells.iter().map(|c| (c.id.as_str(), c)).collect();
    let out = cells
        .iter()
        .filter(|c| !c.id.is_empty() && (c.vertex || c.edge))
        .map(|c| SelCell {
            id: c.id.clone(),
            edge: c.edge,
            edge_label: c
                .parent
                .as_deref()
                .and_then(|p| by_id.get(p))
                .is_some_and(|p| p.edge),
            label: label_text(&c.value, c.style.get("html") == Some("1"))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            source: c.source.clone(),
            target: c.target.clone(),
        })
        .collect();
    Ok((name, out))
}

/// [`render`] with the picker's marks drawn in.
pub(crate) fn render_marked(
    source: &str,
    theme_name: &str,
    width: u32,
    marks: &Marks,
) -> Result<Vec<u8>, String> {
    match decode(source)? {
        Decoded::Svg(svg) => rasterise(&strip_foreign_objects(&svg), width, Some("#ffffff")),
        Decoded::Model { xml, .. } => {
            let (svg, _, _) = model_svg_marked(&xml, theme_name, Some(marks))?;
            rasterise(&svg, width, None)
        }
    }
}

/// A draw.io export with its HTML labels taken out: each sits in a `<switch>` before a plain
/// `<text>` fallback, and resvg picks the HTML, which it cannot draw.
fn strip_foreign_objects(svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(at) = rest.find("<foreignObject") {
        out.push_str(&rest[..at]);
        match rest[at..].find("</foreignObject>") {
            Some(end) => rest = &rest[at + end + "</foreignObject>".len()..],
            None => {
                rest = &rest[at..];
                break;
            }
        }
    }
    out.push_str(rest);
    // The export's note to viewers that skip the HTML, which is now every label it has.
    out.replace("Viewer does not support full SVG 1.1", "")
}

/// The box's fonts, loaded once per process: the resolver, the face count and the family every
/// unknown name falls back to. usvg's last resort is the serif family, so both generic families
/// are pointed at one sans face that exists here - a label in a family the box lacks still draws.
struct Fonts {
    resolver: usvg::FontdbResolver,
    faces: usize,
    family: String,
}

fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        let names: Vec<String> = db
            .faces()
            .flat_map(|f| f.families.iter().map(|(n, _)| n.clone()))
            .collect();
        let family = [
            "Helvetica",
            "Arial",
            "Liberation Sans",
            "Nimbus Sans",
            "Noto Sans",
            "DejaVu Sans",
        ]
        .iter()
        .find(|n| names.iter().any(|f| f == *n))
        .map(|n| n.to_string())
        .or_else(|| names.first().cloned())
        .unwrap_or_else(|| "sans-serif".to_string());
        db.set_sans_serif_family(family.clone());
        db.set_serif_family(family.clone());
        let faces = db.len();
        let db = Arc::new(db);
        Fonts {
            resolver: usvg::FontdbResolver::new(move || db),
            faces,
            family,
        }
    })
}

/// The scale a drawing of `w`×`h` units is rasterised at for a card `width` pixels wide, kept
/// under the side and pixel budgets.
fn scale_for(w: f64, h: f64, width: u32) -> f64 {
    let mut s = (width.max(1) as f64 / w).clamp(0.25, 3.0);
    s = s.min(MAX_SIDE / w).min(MAX_SIDE / h);
    if w * h * s * s > MAX_PIXELS {
        s = (MAX_PIXELS / (w * h)).sqrt();
    }
    s
}

/// An SVG rasterised to PNG at the card's width, on `bg` when given.
fn rasterise(svg: &str, width: u32, bg: Option<&str>) -> Result<Vec<u8>, String> {
    let fonts = fonts();
    let opt = usvg::Options {
        font_family: fonts.family.clone(),
        ..usvg::Options::default()
    };
    let resolvers = usvg::Resolvers {
        font: &fonts.resolver,
        ..usvg::Resolvers::default()
    };
    let tree = usvg::Tree::from_str(svg, &opt, &resolvers)
        .map_err(|e| format!("the SVG does not parse: {e}"))?;
    if fonts.faces == 0 && tree.root().has_children() && svg.contains("<text") {
        return Err("no fonts on this box to draw the labels with".to_string());
    }
    let size = tree.size();
    let s = scale_for(size.width() as f64, size.height() as f64, width);
    let pw = (size.width() as f64 * s).ceil().max(1.0) as u32;
    let ph = (size.height() as f64 * s).ceil().max(1.0) as u32;
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| format!("no {pw}×{ph} canvas"))?;
    if let Some(bg) = bg {
        let v = u32::from_str_radix(bg.trim_start_matches('#'), 16).unwrap_or(0xffffff);
        pixmap.fill(resvg::tiny_skia::Color::from_rgba8(
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
            255,
        ));
    }
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(s as f32, s as f32),
        &mut pixmap.as_mut(),
    );
    pixmap
        .encode_png()
        .map_err(|e| format!("the PNG did not encode: {e}"))
}

/// A draw.io source - fence or file text - as a PNG about `width` pixels wide. An SVG export is
/// drawn on white, the page it was made for; a model takes the theme's colours where it sets none.
pub(crate) fn render(source: &str, theme_name: &str, width: u32) -> Result<Vec<u8>, String> {
    match decode(source)? {
        Decoded::Svg(svg) => rasterise(&strip_foreign_objects(&svg), width, Some("#ffffff")),
        Decoded::Model { xml, .. } => {
            let (svg, _, _) = model_svg(&xml, theme_name)?;
            rasterise(&svg, width, None)
        }
    }
}
